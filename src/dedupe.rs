use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};

use crate::catalog::{self, Catalog, Decision, Photo, Review, relative_path};
use crate::scan::{self, Plan};

pub const TRASH: &str = ".photo-manager-quarantine";

#[derive(Serialize, Deserialize)]
struct Entry {
    keep: String,
    duplicate: String,
    content_blake3: String,
    bytes: u64,
}

impl Entry {
    fn folder(&self) -> String {
        format!(
            "{}-{}",
            catalog::photo_id(&self.duplicate),
            self.content_blake3
        )
    }
}

#[derive(Clone, Copy, PartialEq, clap::ValueEnum)]
pub enum Action {
    Report,
    Quarantine,
    Restore,
    Purge,
}

pub fn digest(path: &Path) -> Result<String> {
    let mut hash = blake3::Hasher::new();
    hash.update_reader(File::open(path)?)?;
    Ok(hash.finalize().to_hex().to_string())
}

fn candidates(catalog: &Catalog, review: &Review) -> Vec<Entry> {
    let mut groups: BTreeMap<&str, Vec<&Photo>> = BTreeMap::new();
    for photo in &catalog.photos {
        groups.entry(&photo.content_blake3).or_default().push(photo);
    }
    let mut result = vec![];
    for mut copies in groups.into_values().filter(|v| v.len() > 1) {
        copies.sort_by_key(|p| {
            (
                match review.decision(p) {
                    Decision::Keep => 0,
                    Decision::Pending => 1,
                    Decision::Reject => 2,
                },
                p.path.matches('/').count(),
                &p.path,
            )
        });
        for p in &copies[1..] {
            result.push(Entry {
                keep: copies[0].path.clone(),
                duplicate: p.path.clone(),
                content_blake3: p.content_blake3.clone(),
                bytes: p.stamp.bytes,
            });
        }
    }
    result
}

fn checked(root: &Path, path: &Path) -> Result<PathBuf> {
    let mut current = root.to_owned();
    for segment in path.strip_prefix(root)? {
        current.push(segment);
        let meta = fs::symlink_metadata(&current)?;
        ensure!(
            !meta.is_symlink(),
            "symlinks are not allowed in cleanup paths"
        );
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            ensure!(
                meta.file_attributes() & 0x400 == 0,
                "reparse point in cleanup path"
            );
        }
    }
    ensure!(current.canonicalize()?.starts_with(root), "outside library");
    Ok(current)
}

fn verify(root: &Path, path: &Path, entry: &Entry) -> Result<()> {
    checked(root, path)?;
    ensure!(
        path.is_file()
            && fs::metadata(path)?.len() == entry.bytes
            && digest(path)? == entry.content_blake3,
        "changed file, stopping: {}",
        path.display()
    );
    Ok(())
}

fn quarantine(plan: &Plan, entries: &[Entry]) -> Result<()> {
    let trash = plan.root.join(TRASH);
    fs::create_dir_all(&trash)?;
    checked(&plan.root, &trash)?;
    for entry in entries {
        let src = plan.root.join(relative_path(&entry.duplicate)?);
        let keep = plan.root.join(relative_path(&entry.keep)?);
        let folder = trash.join(entry.folder());
        ensure!(
            src != keep && !folder.try_exists()?,
            "duplicate already quarantined or invalid path"
        );
        verify(&plan.root, &keep, entry)?;
        verify(&plan.root, &src, entry)?;
        fs::create_dir(&folder)?;
        catalog::write_json(&folder.join("entry.json"), entry, true)?;
        let dest = folder.join("photo.bin");
        if let Err(error) = fs::rename(&src, &dest) {
            if src.try_exists()? && !dest.try_exists()? {
                fs::remove_file(folder.join("entry.json"))?;
                fs::remove_dir(&folder)?;
            }
            return Err(error.into());
        }
        verify(&plan.root, &keep, entry)?;
        eprintln!("Quarantined {}", entry.duplicate);
    }
    Ok(())
}

fn recover(plan: &Plan, purge: bool) -> Result<()> {
    let trash = plan.root.join(TRASH);
    checked(&plan.root, &trash)?;
    for folder in fs::read_dir(&trash)? {
        let dir = folder?.path();
        checked(&plan.root, &dir)?;
        if !dir.is_dir() {
            continue;
        }
        let info = dir.join("entry.json");
        checked(&plan.root, &info)?;
        let entry: Entry = catalog::read_json(&info)?.context("missing quarantine manifest")?;
        ensure!(
            catalog::is_digest(&entry.content_blake3) && dir == trash.join(entry.folder()),
            "invalid quarantine manifest"
        );
        let file = dir.join("photo.bin");
        let original = plan.root.join(relative_path(&entry.duplicate)?);
        let keep = plan.root.join(relative_path(&entry.keep)?);
        ensure!(
            !original.starts_with(&trash)
                && !keep.starts_with(&trash)
                && original != keep
                && crate::photo::supported(&original)
                && crate::photo::supported(&keep),
            "invalid original path"
        );
        verify(&plan.root, &file, &entry)?;
        if purge {
            verify(&plan.root, &keep, &entry)?;
            fs::remove_file(&file)?;
        } else {
            checked(
                &plan.root,
                original.parent().context("missing original parent")?,
            )?;
            let mut src = File::open(&file)?;
            let mut output = File::create_new(&original)
                .context("restore refuses to overwrite an existing file")?;
            std::io::copy(&mut src, &mut output)?;
            output.set_modified(src.metadata()?.modified()?)?;
            output.sync_all()?;
            drop(output);
            drop(src);
            verify(&plan.root, &original, &entry)?;
            fs::remove_file(&file)?;
        }
        fs::remove_file(info)?;
        fs::remove_dir(dir)?;
        eprintln!(
            "{} {}",
            if purge { "Purged" } else { "Restored" },
            entry.duplicate
        );
    }
    Ok(())
}

pub fn report(plan: &Plan, catalog: &Catalog) -> Result<serde_json::Value> {
    let entries = candidates(catalog, &Review::read(&plan.state.join("review.json"))?);
    let trash = plan.root.join(TRASH);
    let has_trash = trash.try_exists()? && fs::read_dir(trash)?.next().is_some();
    Ok(serde_json::json!({
        "recoverable_bytes":entries.iter().map(|e|e.bytes).sum::<u64>(),
        "token":token(catalog,&entries)?,"duplicates":entries,"has_trash":has_trash
    }))
}

fn token(catalog: &Catalog, entries: &[Entry]) -> Result<String> {
    Ok(
        blake3::hash(&serde_json::to_vec(&(&catalog.scanned_at, entries))?)
            .to_hex()
            .to_string(),
    )
}

pub fn run(
    plan: &Plan,
    action: Action,
    confirm_delete: bool,
    expected: Option<&str>,
) -> Result<()> {
    ensure!(
        action != Action::Purge || confirm_delete,
        "purge requires --confirm-delete"
    );
    let lock = catalog::lock_file(&plan.state.join("scan.lock"))?;
    lock.try_lock().context("library busy")?;
    if matches!(action, Action::Restore | Action::Purge) {
        // Recovery must work after an interrupted scan or a failed rename.
        if action == Action::Restore && plan.marker_path().try_exists()? {
            fs::remove_file(plan.marker_path())?;
        }
        recover(plan, action == Action::Purge)?;
        if action == Action::Purge {
            return Ok(());
        }
    } else {
        let catalog = plan
            .catalog_for_review()?
            .context("scan this folder before deduplication")?;
        let review = Review::read(&plan.state.join("review.json"))?;
        let entries = candidates(&catalog, &review);
        if let Some(expected) = expected {
            ensure!(
                token(&catalog, &entries)? == expected,
                "清单已变化，请重新核对。"
            );
        } else {
            serde_json::to_writer_pretty(std::io::stdout().lock(), &report(plan, &catalog)?)?;
            println!();
        }
        if action == Action::Report || entries.is_empty() {
            return Ok(());
        }
        fs::remove_file(plan.marker_path())?;
        quarantine(plan, &entries)?;
    }
    let settings = Catalog::read(&plan.catalog_path())?
        .context("rescan required")?
        .settings;
    drop(lock);
    if settings.model.is_none() {
        scan::run(
            plan,
            &scan::Options {
                rank_unique: settings.rank_unique,
                recursive: settings.recursive,
                threshold: settings.threshold,
                window_seconds: settings.window_seconds,
                jobs: 4,
                model: None,
                rebuild: false,
            },
        )?;
    } else {
        eprintln!("Rescan with the original ONNX model before reopening.");
    }
    Ok(())
}
