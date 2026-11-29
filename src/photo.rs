use std::fs::File;
use std::io::{BufWriter, Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, FixedOffset, NaiveDateTime, SecondsFormat, TimeZone};
use exif::{Exif, In, Tag, Value};
use image::codecs::jpeg::JpegEncoder;
use image::imageops::{FilterType, resize};
use image::metadata::Orientation;
use image::{DynamicImage, GrayImage, ImageDecoder, ImageFormat, ImageReader, Rgb, RgbImage};
use jpeg_decoder::{Decoder, PixelFormat};
use serde::{Deserialize, Serialize};

use crate::catalog::{
    CaptureTime, FileStamp, Photo, PhotoFormat, PhotoMetadata, TimeSource, photo_id, preview_path,
    stamp_datetime,
};

const MAX_COMPRESSED_BYTES: u64 = 256 * 1024 * 1024;
const MAX_PIXELS: u64 = 120_000_000;
const PREVIEW_EDGE: u32 = 1024;
const THUMB_EDGE: u32 = 256;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Descriptor {
    pub phash: u64,
    pub dhash: u64,
    pub layout: Vec<f32>,
    pub color: Vec<f32>,
    /// Milliseconds in the camera's wall time, for comparison across nearby shots.
    pub order_time_ms: Option<i64>,
    pub embedding: Option<Vec<f32>>,
}

impl Descriptor {
    pub fn valid(&self, embedding_size: Option<usize>) -> bool {
        self.layout.len() == 64
            && self.color.len() == 64
            && self.embedding.as_ref().map(Vec::len) == embedding_size
    }
}

pub struct Source {
    pub absolute: PathBuf,
    pub relative: String,
    pub stamp: FileStamp,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct IndexedPhoto {
    pub photo: Photo,
    pub descriptor: Descriptor,
}

pub struct PreparedPhoto {
    pub indexed: IndexedPhoto,
    pub model_input: Option<Vec<f32>>,
}

struct Decoded {
    pixels: RgbImage,
    dimensions: (u32, u32),
    format: PhotoFormat,
    exif: Option<Exif>,
}

pub fn supported(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "jpg" | "jpeg" | "png" | "webp" | "tif" | "tiff"
            )
        })
}

pub fn prepare(
    root: &Path,
    state_dir: &Path,
    source: &Source,
    model: bool,
) -> Result<PreparedPhoto> {
    let resolved = source.absolute.canonicalize()?;
    ensure!(resolved.starts_with(root), "file resolves outside the plan");
    ensure!(
        source.stamp.bytes <= MAX_COMPRESSED_BYTES,
        "file exceeds 256 MiB decode limit"
    );
    let mut file = File::open(resolved)?;
    ensure!(
        file.metadata()?.is_file(),
        "source is no longer a regular file"
    );
    let mut bytes = Vec::with_capacity(source.stamp.bytes as usize);
    (&mut file)
        .take(MAX_COMPRESSED_BYTES + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 == source.stamp.bytes
            && FileStamp::read(&file.metadata()?)? == source.stamp,
        "file changed during scan"
    );

    let decoded = decode(&bytes)?;
    let (metadata, order_time_ms) = metadata(decoded.exif.as_ref(), &source.relative, source.stamp);
    let gray = image::imageops::grayscale(&decoded.pixels);
    let (sharpness, clipped_fraction) = quality(&gray);
    let descriptor = descriptor(&decoded.pixels, &gray, order_time_ms);
    let photo = Photo {
        id: photo_id(&source.relative),
        path: source.relative.clone(),
        content_blake3: blake3::hash(&bytes).to_hex().to_string(),
        stamp: source.stamp,
        format: decoded.format,
        width: decoded.dimensions.0,
        height: decoded.dimensions.1,
        metadata,
        sharpness,
        clipped_fraction,
    };
    let model_input = model.then(|| model_pixels(&decoded.pixels));
    write_preview(
        &preview_path(state_dir, &photo, true),
        &fit(&decoded.pixels, THUMB_EDGE),
        78,
    )?;
    write_preview(&preview_path(state_dir, &photo, false), &decoded.pixels, 86)?;
    Ok(PreparedPhoto {
        indexed: IndexedPhoto { photo, descriptor },
        model_input,
    })
}

fn decode(bytes: &[u8]) -> Result<Decoded> {
    let format = image::guess_format(bytes).context("unrecognized image header")?;
    if format == ImageFormat::Jpeg
        && let Ok(decoded) = decode_jpeg(bytes)
    {
        return Ok(decoded);
    }
    let photo_format = match format {
        ImageFormat::Jpeg => PhotoFormat::Jpeg,
        ImageFormat::Png => PhotoFormat::Png,
        ImageFormat::WebP => PhotoFormat::Webp,
        ImageFormat::Tiff => PhotoFormat::Tiff,
        _ => bail!("unsupported image format: {format:?}"),
    };
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_PIXELS * 8);
    reader.limits(limits);
    let mut decoder = reader.into_decoder()?;
    let dimensions = decoder.dimensions();
    check_dimensions(dimensions)?;
    let exif = decoder.exif_metadata().ok().flatten().and_then(read_exif);
    let image = DynamicImage::from_decoder(decoder)?;
    let mut reduced = image.thumbnail(PREVIEW_EDGE, PREVIEW_EDGE);
    let rotation = orientation(exif.as_ref());
    reduced.apply_orientation(rotation);
    let pixels = if reduced.color().has_alpha() {
        let rgba = reduced.to_rgba8();
        RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
            let [r, g, b, a] = rgba.get_pixel(x, y).0;
            let blend = |channel| {
                ((u16::from(channel) * u16::from(a) + 235 * (255 - u16::from(a))) / 255) as u8
            };
            Rgb([blend(r), blend(g), blend(b)])
        })
    } else {
        reduced.into_rgb8()
    };
    Ok(Decoded {
        pixels,
        dimensions: oriented_dimensions(dimensions, rotation),
        format: photo_format,
        exif,
    })
}

fn decode_jpeg(bytes: &[u8]) -> Result<Decoded> {
    let mut decoder = Decoder::new(Cursor::new(bytes));
    decoder.set_max_decoding_buffer_size(MAX_PIXELS as usize * 4);
    decoder.read_info()?;
    let info = decoder.info().context("missing JPEG dimensions")?;
    let dimensions = (u32::from(info.width), u32::from(info.height));
    check_dimensions(dimensions)?;
    ensure!(
        matches!(info.pixel_format, PixelFormat::L8 | PixelFormat::RGB24),
        "unusual JPEG color format"
    );
    let requested = scaled_size(dimensions, PREVIEW_EDGE);
    decoder.scale(requested.0 as u16, requested.1 as u16)?;
    let raw = decoder.decode()?;
    let scaled = decoder.info().context("missing scaled JPEG dimensions")?;
    let (width, height) = (u32::from(scaled.width), u32::from(scaled.height));
    let mut image = if scaled.pixel_format == PixelFormat::L8 {
        DynamicImage::ImageLuma8(
            GrayImage::from_raw(width, height, raw).context("invalid JPEG luma buffer")?,
        )
    } else {
        DynamicImage::ImageRgb8(
            RgbImage::from_raw(width, height, raw).context("invalid JPEG RGB buffer")?,
        )
    };
    let exif = decoder
        .exif_data()
        .and_then(|data| read_exif(data.to_vec()));
    let rotation = orientation(exif.as_ref());
    image.apply_orientation(rotation);
    let pixels = fit(&image.into_rgb8(), PREVIEW_EDGE);
    Ok(Decoded {
        pixels,
        dimensions: oriented_dimensions(dimensions, rotation),
        format: PhotoFormat::Jpeg,
        exif,
    })
}

fn check_dimensions((width, height): (u32, u32)) -> Result<()> {
    ensure!(
        width > 0 && height > 0 && u64::from(width) * u64::from(height) <= MAX_PIXELS,
        "image exceeds 120-megapixel decode limit or has zero dimensions"
    );
    Ok(())
}

fn read_exif(data: Vec<u8>) -> Option<Exif> {
    exif::Reader::new().read_raw(data).ok()
}

fn orientation(exif: Option<&Exif>) -> Orientation {
    exif.and_then(|exif| exif.get_field(Tag::Orientation, In::PRIMARY))
        .and_then(|field| field.value.get_uint(0))
        .and_then(|value| u8::try_from(value).ok())
        .and_then(Orientation::from_exif)
        .unwrap_or(Orientation::NoTransforms)
}

fn oriented_dimensions((width, height): (u32, u32), orientation: Orientation) -> (u32, u32) {
    use Orientation::{Rotate90, Rotate90FlipH, Rotate270, Rotate270FlipH};
    if matches!(
        orientation,
        Rotate90 | Rotate90FlipH | Rotate270 | Rotate270FlipH
    ) {
        (height, width)
    } else {
        (width, height)
    }
}

fn scaled_size((width, height): (u32, u32), edge: u32) -> (u32, u32) {
    let longest = width.max(height);
    if longest <= edge {
        return (width, height);
    }
    let scale = |length| ((u64::from(length) * u64::from(edge) / u64::from(longest)) as u32).max(1);
    (scale(width), scale(height))
}

fn fit(image: &RgbImage, edge: u32) -> RgbImage {
    let (width, height) = scaled_size(image.dimensions(), edge);
    if (width, height) == image.dimensions() {
        return image.clone();
    }
    resize(image, width, height, FilterType::Triangle)
}

fn write_preview(path: &Path, image: &RgbImage, quality: u8) -> Result<()> {
    let parent = path.parent().context("preview path has no parent")?;
    let temp = tempfile::NamedTempFile::new_in(parent)?;
    let mut writer = BufWriter::new(temp.as_file());
    JpegEncoder::new_with_quality(&mut writer, quality).encode_image(image)?;
    writer.flush()?;
    drop(writer);
    temp.persist(path)?;
    Ok(())
}

fn metadata(exif: Option<&Exif>, path: &str, stamp: FileStamp) -> (PhotoMetadata, Option<i64>) {
    let value = |tag| exif?.get_field(tag, In::PRIMARY).map(|field| &field.value);
    let ascii = |tag| match value(tag)? {
        Value::Ascii(items) => std::str::from_utf8(items.first()?).ok().map(str::trim),
        _ => None,
    };
    let rational = |tag| match value(tag)? {
        Value::Rational(items) => {
            let item = items.first()?;
            (item.denom != 0).then(|| item.to_f64() as f32)
        }
        _ => None,
    };
    let mut order_time_ms = None;
    let time = ascii(Tag::DateTimeOriginal)
        .and_then(|date| NaiveDateTime::parse_from_str(date, "%Y:%m:%d %H:%M:%S").ok())
        .map(|mut date| {
            if let Some(subseconds) =
                ascii(Tag::SubSecTimeOriginal).and_then(fractional_nanoseconds)
            {
                date += chrono::TimeDelta::nanoseconds(i64::from(subseconds));
            }
            order_time_ms = Some(date.and_utc().timestamp_millis());
            let date_with_offset = ascii(Tag::OffsetTimeOriginal)
                .and_then(parse_offset)
                .and_then(|offset| offset.from_local_datetime(&date).single());
            let value = date_with_offset.map_or_else(
                || date.format("%Y-%m-%dT%H:%M:%S%.f").to_string(),
                |date| date.to_rfc3339_opts(SecondsFormat::AutoSi, true),
            );
            CaptureTime {
                value,
                source: TimeSource::Exif,
            }
        })
        .or_else(|| {
            filename_time(path).map(|date| {
                order_time_ms = Some(date.and_utc().timestamp_millis());
                CaptureTime {
                    value: date.format("%Y-%m-%dT%H:%M:%S").to_string(),
                    source: TimeSource::Filename,
                }
            })
        })
        .or_else(|| {
            stamp_datetime(stamp).map(|date| CaptureTime {
                value: date.to_rfc3339_opts(SecondsFormat::Millis, true),
                source: TimeSource::Modified,
            })
        });
    (
        PhotoMetadata {
            captured_at: time,
            camera: ascii(Tag::Model)
                .filter(|model| !model.is_empty())
                .map(|model| model.chars().take(128).collect()),
            iso: value(Tag::PhotographicSensitivity).and_then(|value| value.get_uint(0)),
            aperture: rational(Tag::FNumber),
            exposure_seconds: rational(Tag::ExposureTime),
            focal_length_mm: rational(Tag::FocalLength),
        },
        order_time_ms,
    )
}

fn parse_offset(offset: &str) -> Option<FixedOffset> {
    let date = format!("2000-01-01T00:00:00{offset}");
    DateTime::parse_from_rfc3339(&date)
        .ok()
        .map(|date| *date.offset())
}

fn fractional_nanoseconds(value: &str) -> Option<u32> {
    let digits: String = value.chars().take(9).collect();
    let fraction: u32 = digits.parse().ok()?;
    Some(fraction * 10_u32.pow(9 - digits.len() as u32))
}

fn filename_time(path: &str) -> Option<NaiveDateTime> {
    let name = path.rsplit('/').next()?;
    let bytes = name.as_bytes();
    for start in 0..bytes.len().saturating_sub(13) {
        if !bytes[start..].starts_with(b"20") && !bytes[start..].starts_with(b"19") {
            continue;
        }
        for (length, format) in [
            (14, "%Y%m%d%H%M%S"),
            (15, "%Y%m%d_%H%M%S"),
            (15, "%Y%m%d-%H%M%S"),
            (19, "%Y-%m-%d_%H-%M-%S"),
            (19, "%Y-%m-%dT%H-%M-%S"),
        ] {
            if let Some(value) = name.get(start..start + length)
                && let Ok(date) = NaiveDateTime::parse_from_str(value, format)
            {
                return Some(date);
            }
        }
    }
    None
}

fn quality(gray: &GrayImage) -> (f32, f32) {
    let (width, height) = scaled_size(gray.dimensions(), 256);
    let small = resize(gray, width, height, FilterType::Triangle);
    let clipped = small
        .as_raw()
        .iter()
        .filter(|value| **value <= 4 || **value >= 251)
        .count() as f32;
    let mut energy = 0.0;
    for y in 1..height.saturating_sub(1) {
        for x in 1..width.saturating_sub(1) {
            let at = |x, y| f32::from(small.get_pixel(x, y).0[0]);
            let laplace =
                4.0 * at(x, y) - at(x - 1, y) - at(x + 1, y) - at(x, y - 1) - at(x, y + 1);
            energy += laplace * laplace;
        }
    }
    let interior = width.saturating_sub(2) * height.saturating_sub(2);
    (
        energy / interior.max(1) as f32,
        clipped / (width * height) as f32,
    )
}

fn descriptor(rgb: &RgbImage, gray: &GrayImage, order_time_ms: Option<i64>) -> Descriptor {
    let sample = resize(gray, 32, 32, FilterType::Triangle);
    let layout = resize(&sample, 8, 8, FilterType::Triangle)
        .as_raw()
        .iter()
        .map(|value| f32::from(*value) / 255.0)
        .collect();
    let gradient = resize(&sample, 9, 8, FilterType::Triangle);
    let mut dhash = 0;
    for y in 0..8 {
        for x in 0..8 {
            dhash = (dhash << 1)
                | u64::from(gradient.get_pixel(x, y).0[0] > gradient.get_pixel(x + 1, y).0[0]);
        }
    }

    let color_sample = resize(rgb, 32, 32, FilterType::Triangle);
    let mut color = vec![0.0_f32; 64];
    for Rgb([r, g, b]) in color_sample.pixels() {
        let index = usize::from(r >> 6) * 16 + usize::from(g >> 6) * 4 + usize::from(b >> 6);
        color[index] += 1.0 / 1024.0;
    }
    color.iter_mut().for_each(|bin| *bin = bin.sqrt());
    Descriptor {
        phash: phash(&sample),
        dhash,
        layout,
        color,
        order_time_ms,
        embedding: None,
    }
}

fn phash(gray: &GrayImage) -> u64 {
    static BASIS: OnceLock<[[f32; 32]; 8]> = OnceLock::new();
    let basis = BASIS.get_or_init(|| {
        std::array::from_fn(|frequency| {
            std::array::from_fn(|pixel| {
                (std::f32::consts::PI * (pixel as f32 + 0.5) * frequency as f32 / 32.0).cos()
            })
        })
    });
    let mut horizontal = [[0.0; 8]; 32];
    for (pixels, output) in gray
        .as_raw()
        .as_chunks::<32>()
        .0
        .iter()
        .zip(&mut horizontal)
    {
        for (kernel, coefficient) in basis.iter().zip(output) {
            *coefficient = pixels
                .iter()
                .zip(kernel)
                .map(|(pixel, weight)| f32::from(*pixel) * weight)
                .sum();
        }
    }
    let mut coefficients = [0.0_f32; 64];
    for (row, kernel) in coefficients.as_chunks_mut::<8>().0.iter_mut().zip(basis) {
        for (frequency, coefficient) in row.iter_mut().enumerate() {
            *coefficient = horizontal
                .iter()
                .zip(kernel)
                .map(|(values, weight)| values[frequency] * weight)
                .sum();
        }
    }
    let mut sorted = coefficients;
    let (_, median, _) = sorted[1..].select_nth_unstable_by(31, f32::total_cmp);
    coefficients[1..]
        .iter()
        .fold(0, |hash, value| (hash << 1) | u64::from(*value > *median))
}

fn model_pixels(image: &RgbImage) -> Vec<f32> {
    const EDGE: u32 = 224;
    const PLANE: usize = (EDGE * EDGE) as usize;
    const MEAN: [f32; 3] = [0.485, 0.456, 0.406];
    const STD: [f32; 3] = [0.229, 0.224, 0.225];
    let longest = image.width().max(image.height());
    let model_size =
        |side| ((u64::from(side) * u64::from(EDGE) / u64::from(longest)) as u32).max(1);
    let (width, height) = (model_size(image.width()), model_size(image.height()));
    let small = resize(image, width, height, FilterType::Triangle);
    let offset_x = (EDGE - width) / 2;
    let offset_y = (EDGE - height) / 2;
    let mut tensor = vec![0.0; 3 * PLANE];
    for (x, y, pixel) in small.enumerate_pixels() {
        let offset = ((y + offset_y) * EDGE + x + offset_x) as usize;
        for channel in 0..3 {
            tensor[channel * PLANE + offset] =
                (f32::from(pixel.0[channel]) / 255.0 - MEAN[channel]) / STD[channel];
        }
    }
    tensor
}
