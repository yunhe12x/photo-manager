use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, ensure};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use walkdir::WalkDir;

use crate::catalog::{
    Catalog, FileStamp, GroupSettings, Issue, ModelInfo, SCHEMA_VERSION, STATE_DIR, lock_file, now,
    path_string, preview_path, read_json, write_json,
};
use crate::cluster;
use crate::inference::{Engine, InferenceConfig};
use crate::photo::{self, IndexedPhoto, Source};

pub const DEFAULT_THRESHOLD: f32 = 0.82;
pub const DEFAULT_WINDOW_SECONDS: u32 = 180;
const CACHE_VERSION: u32 = 1;

pub fn home() -> Result<PathBuf> {
    let env = |key| std::env::var_os(key).map(PathBuf::from);
    let base = if cfg!(windows) {
        env("LOCALAPPDATA")
    } else if cfg!(target_os = "macos") {
        env("HOME").map(|p| p.join("Library/Application Support"))
    } else {
        env("XDG_DATA_HOME").or_else(|| env("HOME").map(|p| p.join(".local/share")))
    };
    Ok(base
        .context("missing user data directory")?
        .join("PhotoManager"))
}

pub fn local_state(root: &Path) -> Result<PathBuf> {
    let path = std::path::absolute(root)?;
    let mut key = path
        .components()
        .collect::<PathBuf>()
        .to_string_lossy()
        .into_owned();
    if cfg!(windows) {
        key = key.replace('/', "\\").to_lowercase();
    }
    Ok(home()?
        .join("libraries")
        .join(crate::catalog::photo_id(&key)))
}

pub struct Options {
    pub rank_unique: bool,
    pub recursive: bool,
    pub threshold: f32,
    pub window_seconds: u32,
    pub jobs: usize,
    pub rebuild: bool,
    pub model: Option<InferenceConfig>,
}

#[derive(Clone)]
pub struct Plan {
    pub root: PathBuf,
    pub state: PathBuf,
}

impl Plan {
    pub fn open(root: &Path, state: Option<&Path>) -> Result<Self> {
        let root = root
            .canonicalize()
            .with_context(|| format!("opening plan directory {}", root.display()))?;
        ensure!(root.is_dir(), "plan must be a directory");
        let state = state
            .map(Path::to_owned)
            .unwrap_or_else(|| root.join(STATE_DIR));
        let state = std::path::absolute(state)?;
        ensure!(
            state != root,
            "the state directory must be separate from the plan root"
        );
        Ok(Self { root, state })
    }

    pub fn catalog_path(&self) -> PathBuf {
        self.state.join("catalog.json")
    }

    pub fn marker_path(&self) -> PathBuf {
        self.state.join("cache/source.json")
    }

    pub fn catalog_for_review(&self) -> Result<Option<Catalog>> {
        let Some(catalog) = Catalog::read(&self.catalog_path())? else {
            return Ok(None);
        };
        Ok(self.is_current(&catalog)?.then_some(catalog))
    }

    pub fn is_current(&self, catalog: &Catalog) -> Result<bool> {
        let marker = read_json::<SourceMarker>(&self.marker_path())?;
        Ok(marker.is_some_and(|marker| {
            marker.root == self.root.to_string_lossy() && marker.scanned_at == catalog.scanned_at
        }))
    }
}

#[derive(Deserialize, Serialize)]
struct SourceMarker {
    root: String,
    scanned_at: String,
}

#[derive(Deserialize, Serialize)]
struct Cache {
    version: u32,
    root: String,
    model: Option<ModelInfo>,
    entries: BTreeMap<String, IndexedPhoto>,
}

pub fn run(plan: &Plan, options: &Options) -> Result<Catalog> {
    run_with_progress(plan, options, |_| {})
}

pub fn run_with_progress(
    plan: &Plan,
    options: &Options,
    progress: impl Fn(String),
) -> Result<Catalog> {
    let total = Instant::now();
    fs::create_dir_all(&plan.state)
        .with_context(|| format!("creating {}", plan.state.display()))?;
    let canonical_state = plan.state.canonicalize()?;
    ensure!(
        canonical_state != plan.root,
        "the state directory must be separate from the plan root"
    );
    let lock = lock_file(&plan.state.join("scan.lock"))?;
    lock.try_lock()
        .context("could not lock the state directory for scanning")?;
    fs::create_dir_all(plan.state.join("cache/previews"))?;

    progress("正在读取目录和子目录…".into());
    let (sources, mut issues) = discover(plan, &canonical_state, options.recursive);
    progress(format!(
        "已发现 {} 个图片文件，正在读取预览…",
        sources.len()
    ));
    ensure!(
        !issues.iter().any(|i| i.path == "."),
        "cannot enumerate photo directory"
    );
    let mut engine = options.model.as_ref().map(Engine::new).transpose()?;
    let model = engine.as_ref().map(|engine| engine.info.clone());
    let embedding_size = engine.as_ref().map(|engine| engine.embedding_size);
    let cache_path = plan.state.join("cache/features.json");
    let mut cached = if options.rebuild {
        BTreeMap::new()
    } else {
        match read_json::<Cache>(&cache_path) {
            Ok(Some(cache))
                if cache.version == CACHE_VERSION
                    && cache.root == plan.root.to_string_lossy()
                    && cache.model == model =>
            {
                cache.entries
            }
            Ok(_) => BTreeMap::new(),
            Err(error) => {
                eprintln!("Rebuilding the feature cache ({error:#}).");
                BTreeMap::new()
            }
        }
    };
    let scope = if options.recursive {
        "recursive"
    } else {
        "single directory"
    };
    let backend = model
        .as_ref()
        .map_or("visual features on CPU", |model| model.backend.as_str());
    eprintln!(
        "Scanning {} files ({scope}, {backend}, {} workers).",
        sources.len(),
        options.jobs
    );
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(options.jobs)
        .build()?;
    let mut indexed = Vec::with_capacity(sources.len());
    let mut reused = 0;
    let mut processed = 0;
    let mut progress_at = 128;
    let chunk_size = 32.max(engine.as_ref().map_or(1, |engine| engine.batch_size));

    for chunk in sources.chunks(chunk_size) {
        let mut missing = Vec::new();
        for source in chunk {
            let existing = cached.remove(&source.relative).filter(|entry| {
                entry.photo.path == source.relative
                    && entry.photo.stamp == source.stamp
                    && entry.photo.width > 0
                    && entry.photo.height > 0
                    && entry.photo.id == crate::catalog::photo_id(&source.relative)
                    && crate::catalog::is_digest(&entry.photo.content_blake3)
                    && entry.descriptor.valid(embedding_size)
                    && preview_path(&plan.state, &entry.photo, true).is_file()
                    && preview_path(&plan.state, &entry.photo, false).is_file()
            });
            if let Some(existing) = existing {
                indexed.push(existing);
                reused += 1;
            } else {
                missing.push(source);
            }
        }
        let results: Vec<_> = pool.install(|| {
            missing
                .par_iter()
                .map(|source| photo::prepare(&plan.root, &plan.state, source, model.is_some()))
                .collect()
        });
        let mut inputs = Vec::new();
        let first_index = indexed.len();
        for (source, result) in missing.iter().zip(results) {
            match result {
                Ok(prepared) => {
                    if let Some(input) = prepared.model_input {
                        inputs.push(input);
                    }
                    indexed.push(prepared.indexed);
                }
                Err(error) => issues.push(Issue {
                    path: source.relative.clone(),
                    message: format!("{error:#}"),
                }),
            }
        }
        if let Some(engine) = &mut engine {
            let mut photos = indexed[first_index..].iter_mut();
            for batch in inputs.chunks(engine.batch_size) {
                for embedding in engine.run(batch).context("extracting photo embeddings")? {
                    photos
                        .next()
                        .context("inference returned too many embeddings")?
                        .descriptor
                        .embedding = Some(embedding);
                }
            }
            ensure!(
                photos.next().is_none(),
                "inference returned too few embeddings"
            );
        }
        processed += chunk.len();
        progress(format!(
            "已扫描 {processed} / {}，复用 {reused} 份缓存。",
            sources.len()
        ));
        if processed >= progress_at && processed < sources.len() {
            eprintln!(
                "Scanned {processed}/{} ({reused} reused, {:.1}s).",
                sources.len(),
                total.elapsed().as_secs_f64()
            );
            progress_at += 128;
        }
    }

    progress("正在分组并保存图库索引…".into());
    ensure!(
        !indexed.is_empty() || issues.is_empty() || !plan.catalog_path().exists(),
        "no images could be opened; keeping the previous catalog"
    );
    indexed.sort_by(|a, b| a.photo.path.cmp(&b.photo.path));
    issues.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.message.cmp(&b.message)));
    let groups = cluster::group(&indexed, options.threshold, options.window_seconds);
    let catalog = Catalog {
        schema_version: SCHEMA_VERSION,
        plan: plan.root.file_name().map_or_else(
            || "Photos".to_owned(),
            |name| name.to_string_lossy().into_owned(),
        ),
        scanned_at: now(),
        settings: GroupSettings {
            rank_unique: options.rank_unique,
            algorithm: cluster::ALGORITHM.to_owned(),
            threshold: options.threshold,
            window_seconds: options.window_seconds,
            recursive: options.recursive,
            model: model.clone(),
        },
        photos: indexed.iter().map(|entry| entry.photo.clone()).collect(),
        groups,
        issues,
    };
    let source_root = plan.root.to_string_lossy().into_owned();
    write_json(
        &cache_path,
        &Cache {
            version: CACHE_VERSION,
            root: source_root.clone(),
            model,
            entries: indexed
                .into_iter()
                .map(|entry| (entry.photo.path.clone(), entry))
                .collect(),
        },
        false,
    )?;
    if let Some(previous) = Catalog::read(&plan.catalog_path())? {
        crate::catalog::Review::follow_moves(&plan.state, &previous, &catalog)?;
    }
    write_json(&plan.catalog_path(), &catalog, true)?;
    crate::library::index(&plan.state, &catalog)?;
    write_json(
        &plan.marker_path(),
        &SourceMarker {
            root: source_root,
            scanned_at: catalog.scanned_at.clone(),
        },
        false,
    )?;
    let multiple = catalog
        .groups
        .iter()
        .filter(|group| group.members.len() > 1)
        .count();
    eprintln!(
        "Indexed {} photos in {:.2}s. {} multi-photo groups, {} singletons, {} problems, {reused} reused.",
        catalog.photos.len(),
        total.elapsed().as_secs_f64(),
        multiple,
        catalog.groups.len() - multiple,
        catalog.issues.len()
    );
    eprintln!("Catalog at {}", plan.catalog_path().display());
    Ok(catalog)
}

fn discover(plan: &Plan, state: &Path, recursive: bool) -> (Vec<Source>, Vec<Issue>) {
    let mut sources = Vec::new();
    let mut issues = Vec::new();
    let depth = if recursive { usize::MAX } else { 1 };
    let entries = WalkDir::new(&plan.root)
        .follow_links(false)
        .max_depth(depth)
        .into_iter()
        .filter_entry(|entry| {
            entry.depth() == 0
                || (entry.file_name() != STATE_DIR
                    && entry.file_name() != crate::dedupe::TRASH
                    && entry.path() != state
                    && !entry.path_is_symlink())
        });
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                let path = error
                    .path()
                    .and_then(|path| path.strip_prefix(&plan.root).ok())
                    .map_or_else(
                        || ".".to_owned(),
                        |path| path.to_string_lossy().into_owned(),
                    );
                issues.push(Issue {
                    path,
                    message: error.io_error().map_or_else(
                        || "directory enumeration failed".to_owned(),
                        ToString::to_string,
                    ),
                });
                continue;
            }
        };
        if !entry.file_type().is_file() || !photo::supported(entry.path()) {
            continue;
        }
        let relative = entry
            .path()
            .strip_prefix(&plan.root)
            .expect("entry is within walk root");
        let source = (|| -> Result<Source> {
            let stamp = FileStamp::read(&entry.metadata()?)?;
            Ok(Source {
                absolute: entry.path().to_owned(),
                relative: path_string(relative)?,
                stamp,
            })
        })();
        match source {
            Ok(source) => sources.push(source),
            Err(error) => issues.push(Issue {
                path: relative.to_string_lossy().into_owned(),
                message: format!("{error:#}"),
            }),
        }
    }
    sources.sort_by(|a, b| a.relative.cmp(&b.relative));
    (sources, issues)
}
