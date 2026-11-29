use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result, ensure};
use chrono::{SecondsFormat, Utc};
use clap::ValueEnum;
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::ranking::{Ranking, RankingView};

pub const SCHEMA_VERSION: u32 = 1;
pub const STATE_DIR: &str = ".photo-manager";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct FileStamp {
    pub bytes: u64,
    pub modified_seconds: i64,
    pub modified_subsec_nanos: u32,
}

impl FileStamp {
    pub fn read(metadata: &fs::Metadata) -> Result<Self> {
        let modified = metadata.modified()?;
        let modified_ns = match modified.duration_since(UNIX_EPOCH) {
            Ok(duration) => duration.as_nanos() as i128,
            Err(error) => -(error.duration().as_nanos() as i128),
        };
        Ok(Self {
            bytes: metadata.len(),
            modified_seconds: modified_ns
                .div_euclid(1_000_000_000)
                .try_into()
                .context("file timestamp outside supported range")?,
            modified_subsec_nanos: modified_ns.rem_euclid(1_000_000_000) as u32,
        })
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TimeSource {
    Exif,
    Filename,
    Modified,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CaptureTime {
    pub value: String,
    pub source: TimeSource,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct PhotoMetadata {
    pub captured_at: Option<CaptureTime>,
    pub camera: Option<String>,
    pub iso: Option<u32>,
    pub aperture: Option<f32>,
    pub exposure_seconds: Option<f32>,
    pub focal_length_mm: Option<f32>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PhotoFormat {
    Jpeg,
    Png,
    Webp,
    Tiff,
}

impl PhotoFormat {
    pub fn browser_mime(self) -> Option<&'static str> {
        match self {
            Self::Jpeg => Some("image/jpeg"),
            Self::Png => Some("image/png"),
            Self::Webp => Some("image/webp"),
            Self::Tiff => None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Photo {
    pub id: String,
    pub path: String,
    pub content_blake3: String,
    pub stamp: FileStamp,
    pub format: PhotoFormat,
    pub width: u32,
    pub height: u32,
    pub metadata: PhotoMetadata,
    pub sharpness: f32,
    pub clipped_fraction: f32,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct GroupMember {
    pub photo_id: String,
    pub similarity_to_reference: f32,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SceneGroup {
    pub id: String,
    pub reference_id: String,
    pub recommended_id: String,
    pub members: Vec<GroupMember>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Issue {
    pub path: String,
    pub message: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ModelInfo {
    pub content_blake3: String,
    pub output: String,
    pub backend: String,
    pub runtime_version: String,
    pub device_id: Option<i32>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct GroupSettings {
    pub algorithm: String,
    pub threshold: f32,
    pub window_seconds: u32,
    pub recursive: bool,
    pub model: Option<ModelInfo>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Catalog {
    pub schema_version: u32,
    pub plan: String,
    pub scanned_at: String,
    pub settings: GroupSettings,
    pub photos: Vec<Photo>,
    pub groups: Vec<SceneGroup>,
    pub issues: Vec<Issue>,
}

impl Catalog {
    pub fn read(path: &Path) -> Result<Option<Self>> {
        let Some(catalog) = read_json::<Self>(path)? else {
            return Ok(None);
        };
        check_version(catalog.schema_version, path)?;
        let mut ids = HashSet::new();
        let mut paths = HashSet::new();
        for photo in &catalog.photos {
            relative_path(&photo.path)?;
            ensure!(
                photo.id == photo_id(&photo.path),
                "invalid ID for {}",
                photo.path
            );
            ensure!(
                is_digest(&photo.content_blake3),
                "invalid digest for {}",
                photo.path
            );
            ensure!(
                ids.insert(&photo.id) && paths.insert(&photo.path),
                "duplicate catalog photo"
            );
        }
        let mut members = HashSet::new();
        let mut groups = HashSet::new();
        for group in &catalog.groups {
            ensure!(groups.insert(&group.id), "duplicate scene group");
            ensure!(
                group
                    .members
                    .iter()
                    .any(|member| member.photo_id == group.reference_id)
                    && group
                        .members
                        .iter()
                        .any(|member| member.photo_id == group.recommended_id),
                "scene group is missing its reference or recommendation"
            );
            for member in &group.members {
                ensure!(
                    ids.contains(&member.photo_id) && members.insert(&member.photo_id),
                    "invalid scene group membership"
                );
            }
        }
        ensure!(
            members.len() == ids.len(),
            "catalog contains photos without a scene group"
        );
        Ok(Some(catalog))
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize, ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Keep,
    Reject,
    #[default]
    Pending,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct ReviewEntry {
    decision: Decision,
    content_blake3: String,
    updated_at: String,
}

#[derive(Deserialize, Serialize)]
pub struct Review {
    schema_version: u32,
    decisions: BTreeMap<String, ReviewEntry>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub rankings: BTreeMap<String, Ranking>,
}

impl Review {
    pub fn read(path: &Path) -> Result<Self> {
        let review = read_json::<Self>(path)?.unwrap_or_else(|| Self {
            schema_version: SCHEMA_VERSION,
            decisions: BTreeMap::new(),
            rankings: BTreeMap::new(),
        });
        check_version(review.schema_version, path)?;
        Ok(review)
    }

    pub fn decision(&self, photo: &Photo) -> Decision {
        self.decisions
            .get(&photo.path)
            .filter(|entry| entry.content_blake3 == photo.content_blake3)
            .map_or(Decision::Pending, |entry| entry.decision)
    }

    pub fn update(state_dir: &Path, photo: &Photo, decision: Decision) -> Result<()> {
        Self::edit(state_dir, |review| {
            if decision == Decision::Pending {
                review.decisions.remove(&photo.path);
            } else {
                review.decisions.insert(
                    photo.path.clone(),
                    ReviewEntry {
                        decision,
                        content_blake3: photo.content_blake3.clone(),
                        updated_at: now(),
                    },
                );
            }
            Some(())
        })?;
        Ok(())
    }

    pub fn ranking(&self, group_id: &str, eligible: &[&Photo]) -> RankingView {
        self.rankings.get(group_id).map_or_else(
            || Ranking::default().view(eligible),
            |ranking| ranking.view(eligible),
        )
    }

    pub fn edit<T>(
        state_dir: &Path,
        change: impl FnOnce(&mut Self) -> Option<T>,
    ) -> Result<Option<T>> {
        let lock = lock_file(&state_dir.join("review.lock"))?;
        lock.lock()?;
        let path = state_dir.join("review.json");
        let mut review = Self::read(&path)?;
        let result = change(&mut review);
        if result.is_some() {
            write_json(&path, &review, true)?;
        }
        Ok(result)
    }
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum ExportFormat {
    Csv,
    Json,
}

#[derive(Serialize)]
struct ExportRow<'a> {
    path: &'a str,
    decision: Decision,
    group_id: &'a str,
    content_blake3: &'a str,
    captured_at: Option<&'a str>,
    scene_rank: Option<usize>,
}

#[derive(Serialize)]
struct Export<'a> {
    schema_version: u32,
    plan: &'a str,
    photos: Vec<ExportRow<'a>>,
}

pub fn export(
    catalog: &Catalog,
    review: &Review,
    filter: Option<Decision>,
    format: ExportFormat,
    writer: impl Write,
) -> Result<()> {
    let groups: HashMap<_, _> = catalog
        .groups
        .iter()
        .flat_map(|group| {
            group
                .members
                .iter()
                .map(|member| (member.photo_id.as_str(), group.id.as_str()))
        })
        .collect();
    let photos_by_id: HashMap<_, _> = catalog
        .photos
        .iter()
        .map(|photo| (photo.id.as_str(), photo))
        .collect();
    let mut ranks = HashMap::new();
    for group in &catalog.groups {
        let eligible: Vec<_> = group
            .members
            .iter()
            .map(|member| photos_by_id[member.photo_id.as_str()])
            .filter(|photo| review.decision(photo) != Decision::Reject)
            .collect();
        let ranking = review.ranking(&group.id, &eligible);
        if ranking.pair.is_none() {
            ranks.extend(
                ranking
                    .order
                    .into_iter()
                    .enumerate()
                    .map(|(index, id)| (id, index + 1)),
            );
        }
    }
    let rows = catalog.photos.iter().filter_map(|photo| {
        let decision = review.decision(photo);
        if filter.is_some_and(|filter| filter != decision) {
            return None;
        }
        Some(ExportRow {
            path: &photo.path,
            decision,
            group_id: groups[photo.id.as_str()],
            content_blake3: &photo.content_blake3,
            captured_at: photo
                .metadata
                .captured_at
                .as_ref()
                .map(|time| time.value.as_str()),
            scene_rank: ranks.get(&photo.id).copied(),
        })
    });
    match format {
        ExportFormat::Csv => {
            let mut csv = csv::WriterBuilder::new()
                .has_headers(false)
                .from_writer(writer);
            csv.write_record([
                "path",
                "decision",
                "group_id",
                "content_blake3",
                "captured_at",
                "scene_rank",
            ])?;
            for row in rows {
                // An explicit relative prefix also makes names beginning with '=' safe in spreadsheets.
                let path = format!("./{}", row.path);
                csv.serialize(ExportRow { path: &path, ..row })?;
            }
            csv.flush()?;
        }
        ExportFormat::Json => serde_json::to_writer_pretty(
            writer,
            &Export {
                schema_version: SCHEMA_VERSION,
                plan: &catalog.plan,
                photos: rows.collect(),
            },
        )?,
    }
    Ok(())
}

pub fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

pub fn path_string(path: &Path) -> Result<String> {
    let segments = path
        .iter()
        .map(|segment| segment.to_str().context("non-UTF-8 filename"));
    let path = segments.collect::<Result<Vec<_>>>()?.join("/");
    relative_path(&path)?;
    Ok(path)
}

pub fn relative_path(path: &str) -> Result<PathBuf> {
    let mut relative = PathBuf::new();
    for segment in path.split('/') {
        ensure!(
            !segment.is_empty()
                && segment != "."
                && segment != ".."
                && !segment
                    .chars()
                    .any(|character| character.is_control() || "\\:*?\"<>|".contains(character)),
            "invalid portable relative path: {path}"
        );
        relative.push(segment);
    }
    Ok(relative)
}

pub fn photo_id(relative: &str) -> String {
    blake3::hash(relative.as_bytes()).to_hex().as_str()[..32].to_owned()
}

pub fn is_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub fn preview_path(state: &Path, photo: &Photo, thumbnail: bool) -> PathBuf {
    let size = if thumbnail { "thumb" } else { "preview" };
    state.join("cache").join("previews").join(format!(
        "{}-{}-{}.jpg",
        photo.id, photo.content_blake3, size
    ))
}

pub fn open_current_photo(root: &Path, photo: &Photo) -> Result<File> {
    let path = root.join(relative_path(&photo.path)?);
    let resolved = path.canonicalize().context("photo no longer accessible")?;
    ensure!(
        resolved.starts_with(root),
        "photo now resolves outside the plan"
    );
    let file = File::open(resolved)?;
    ensure!(
        FileStamp::read(&file.metadata()?)? == photo.stamp,
        "photo changed on disk, rescan the plan"
    );
    Ok(file)
}

pub fn check_version(version: u32, path: &Path) -> Result<()> {
    ensure!(
        version == SCHEMA_VERSION,
        "{} uses unsupported schema version {version}",
        path.display()
    );
    Ok(())
}

pub fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("opening {}", path.display())),
    };
    serde_json::from_reader(BufReader::new(file))
        .with_context(|| format!("reading {}", path.display()))
        .map(Some)
}

pub fn write_json(path: &Path, value: &impl Serialize, pretty: bool) -> Result<()> {
    atomic_write(path, |writer| {
        if pretty {
            serde_json::to_writer_pretty(&mut *writer, value)?;
        } else {
            serde_json::to_writer(&mut *writer, value)?;
        }
        writer.write_all(b"\n")?;
        Ok(())
    })
}

pub fn atomic_write(
    path: &Path,
    write: impl FnOnce(&mut BufWriter<&File>) -> Result<()>,
) -> Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let temporary = tempfile::NamedTempFile::new_in(parent)
        .with_context(|| format!("writing {}", path.display()))?;
    {
        let mut writer = BufWriter::new(temporary.as_file());
        write(&mut writer)?;
        writer.flush()?;
    }
    temporary.as_file().sync_all()?;
    temporary
        .persist(path)
        .with_context(|| format!("replacing {}", path.display()))?;
    #[cfg(unix)]
    File::open(parent)?.sync_all()?;
    Ok(())
}

pub fn lock_file(path: &Path) -> Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .with_context(|| format!("opening lock {}", path.display()))
}

pub fn stamp_datetime(stamp: FileStamp) -> Option<chrono::DateTime<Utc>> {
    chrono::DateTime::from_timestamp(stamp.modified_seconds, stamp.modified_subsec_nanos)
}
