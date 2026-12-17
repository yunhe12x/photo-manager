use std::collections::{HashMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use crate::catalog::{Catalog, Decision, Photo, Review, now, open_current_photo, relative_path};
use crate::scan::Plan;

const DATABASE: &str = "library.sqlite3";

fn open(state: &Path) -> Result<Connection> {
    let db = Connection::open(state.join(DATABASE))?;
    db.busy_timeout(std::time::Duration::from_secs(10))?;
    ensure!(
        db.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))? <= 1,
        "unsupported library version"
    );
    Ok(db)
}

// Locations are a replaceable snapshot. Content ratings outlive renames,
// missing network folders and even periods with no indexed copy.
pub fn index(state: &Path, catalog: &Catalog) -> Result<()> {
    let mut db = open(state)?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    tx.execute_batch("
        CREATE TABLE IF NOT EXISTS assets(
            digest TEXT PRIMARY KEY, stars INTEGER NOT NULL DEFAULT 0 CHECK(stars BETWEEN 0 AND 5),
            rated_at TEXT
        );
        CREATE TABLE IF NOT EXISTS files(
            id TEXT PRIMARY KEY, path TEXT UNIQUE NOT NULL, digest TEXT NOT NULL REFERENCES assets(digest),
            bytes INTEGER NOT NULL, width INTEGER, height INTEGER, captured_at TEXT,
            camera TEXT, group_id TEXT NOT NULL, sharpness REAL, clipped_fraction REAL
        );
        CREATE INDEX IF NOT EXISTS by_digest ON files(digest);
        CREATE INDEX IF NOT EXISTS by_date ON files(captured_at);
        CREATE INDEX IF NOT EXISTS by_stars ON assets(stars);
        CREATE TABLE IF NOT EXISTS snapshot(scanned_at TEXT PRIMARY KEY);
        PRAGMA user_version=1;
    ")?;
    if !tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM snapshot WHERE scanned_at=?1)",
        [&catalog.scanned_at],
        |row| row.get::<_, bool>(0),
    )? {
        tx.execute_batch("DELETE FROM files; DELETE FROM snapshot;")?;
        let groups: HashMap<_, _> = catalog
            .groups
            .iter()
            .flat_map(|g| g.members.iter().map(|m| (&m.photo_id, &g.id)))
            .collect();
        let mut asset = tx.prepare("INSERT OR IGNORE INTO assets(digest) VALUES (?)")?;
        let mut file = tx.prepare("INSERT INTO files VALUES (?,?,?,?,?,?,?,?,?,?,?)")?;
        for p in &catalog.photos {
            asset.execute([&p.content_blake3])?;
            file.execute(params![
                p.id,
                p.path,
                p.content_blake3,
                p.stamp.bytes,
                p.width,
                p.height,
                p.metadata.captured_at.as_ref().map(|t| &t.value),
                p.metadata.camera,
                groups[&p.id],
                p.sharpness,
                p.clipped_fraction
            ])?;
        }
        tx.execute("INSERT INTO snapshot VALUES (?)", [&catalog.scanned_at])?;
    }
    tx.commit()?;
    Ok(())
}

pub fn ratings(state: &Path) -> Result<HashMap<String, u8>> {
    let db = open(state)?;
    let mut q = db.prepare("SELECT digest,stars FROM assets WHERE stars>0")?;
    Ok(q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

pub fn rate(plan: &Plan, photo: &Photo, stars: u8) -> Result<()> {
    ensure!(stars <= 5, "stars must be 0..5");
    open_current_photo(&plan.root, photo)?;
    let db = open(&plan.state)?;
    ensure!(
        db.execute(
            "UPDATE assets SET stars=?1,rated_at=?2 WHERE digest=?3
        AND EXISTS (SELECT 1 FROM files WHERE id=?4 AND digest=?3)",
            params![stars, now(), photo.content_blake3, photo.id]
        )? == 1,
        "stale photo, reopen the library"
    );
    Ok(())
}

#[derive(Default, clap::Args, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Filter {
    #[arg(long, value_enum)]
    pub decision: Option<Decision>,
    /// Match a substring of the relative path, camera or capture date.
    #[arg(long)]
    pub q: Option<String>,
    #[arg(long,value_parser=clap::value_parser!(u8).range(0..=5))]
    pub min_stars: Option<u8>,
    /// Only include files that have another identical copy.
    #[arg(long)]
    pub duplicates: bool,
    /// One matching file per content hash.
    #[arg(long)]
    pub unique: bool,
    /// Only include the first N places in completed scene rankings.
    #[arg(long,value_parser=clap::value_parser!(u32).range(1..))]
    pub top: Option<u32>,
}

#[derive(Serialize)]
pub struct Row<'a> {
    pub path: &'a str,
    pub decision: Decision,
    pub group_id: &'a str,
    pub content_blake3: &'a str,
    pub captured_at: Option<&'a str>,
    pub scene_rank: Option<usize>,
    pub stars: u8,
    pub copies: usize,
    pub id: &'a str,
    pub scene_score: Option<u32>,
    pub width: u32,
    pub height: u32,
    pub camera: Option<&'a str>,
    pub sharpness: f32,
    pub clipped_fraction: f32,
}

pub fn select<'a>(
    state: &Path,
    catalog: &'a Catalog,
    review: &Review,
    filter: &Filter,
) -> Result<Vec<Row<'a>>> {
    let photos: HashMap<_, _> = catalog.photos.iter().map(|p| (p.id.as_str(), p)).collect();
    let mut groups = HashMap::new();
    let mut ranks = HashMap::new();
    for g in &catalog.groups {
        for m in &g.members {
            groups.insert(&m.photo_id, g.id.as_str());
        }
        let eligible = review.eligible(
            g.members.iter().map(|m| photos[m.photo_id.as_str()]),
            catalog.settings.rank_unique,
        );
        let ranking = review.ranking(&g.id, &eligible);
        if ranking.pair.is_none() {
            let n = ranking.order.len();
            for (i, id) in ranking.order.into_iter().enumerate() {
                let score = (n > 1).then(|| ((100 * (n - 1 - i) + (n - 1) / 2) / (n - 1)) as u32);
                let key = if catalog.settings.rank_unique {
                    photos[id.as_str()].content_blake3.clone()
                } else {
                    id
                };
                ranks.insert(key, (i + 1, score));
            }
        }
    }
    let mut db = open(state)?;
    let tx = db.transaction()?;
    ensure!(
        tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM snapshot WHERE scanned_at=?)",
            [&catalog.scanned_at],
            |r| r.get::<_, bool>(0)
        )?,
        "catalog was refreshed; please reopen the library"
    );
    let mut query = tx.prepare(
        "SELECT f.id, a.stars, count(*) OVER(PARTITION BY f.digest)
        FROM files f JOIN assets a USING(digest) WHERE a.stars >= ?1 ORDER BY f.path",
    )?;
    let mut matches = query.query([filter.min_stars.unwrap_or_default()])?;
    let mut rows = vec![];
    let mut seen = HashSet::new();
    let search = filter.q.as_deref().unwrap_or("").trim().to_lowercase();
    while let Some(row) = matches.next()? {
        let id: String = row.get(0)?;
        let p = photos
            .get(id.as_str())
            .context("stale library, please reopen")?;
        let copies: usize = row.get(2)?;
        let decision = review.decision(p);
        let captured_at = p.metadata.captured_at.as_ref().map(|t| t.value.as_str());
        let camera = p.metadata.camera.as_deref();
        let rank = if decision == Decision::Reject {
            None
        } else if catalog.settings.rank_unique {
            ranks.get(&p.content_blake3)
        } else {
            ranks.get(&p.id)
        };
        if filter.decision.is_some_and(|d| d != decision)
            || filter.duplicates && copies < 2
            || filter
                .top
                .is_some_and(|n| rank.is_none_or(|r| r.0 > n as usize))
            || !search.is_empty()
                && ![Some(&*p.path), camera, captured_at]
                    .into_iter()
                    .flatten()
                    .any(|s| s.to_lowercase().contains(&search))
            || filter.unique && !seen.insert(&p.content_blake3)
        {
            continue;
        }
        rows.push(Row {
            path: &p.path,
            decision,
            group_id: groups[&p.id],
            content_blake3: &p.content_blake3,
            captured_at,
            scene_rank: rank.map(|r| r.0),
            stars: row.get(1)?,
            copies,
            id: &p.id,
            scene_score: rank.and_then(|r| r.1),
            width: p.width,
            height: p.height,
            camera,
            sharpness: p.sharpness,
            clipped_fraction: p.clipped_fraction,
        });
    }
    Ok(rows)
}

pub fn copy_selection(
    plan: &Plan,
    catalog: &Catalog,
    rows: &[Row<'_>],
    destination: &Path,
) -> Result<()> {
    use std::fs;
    ensure!(
        !destination.try_exists()?,
        "destination must be a new folder"
    );
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()?;
    ensure!(
        !parent.starts_with(&plan.root),
        "choose a destination outside the library"
    );
    let tmp = tempfile::tempdir_in(&parent)?;
    let photos: HashMap<_, _> = catalog.photos.iter().map(|p| (p.id.as_str(), p)).collect();
    for row in rows {
        let mut source = open_current_photo(&plan.root, photos[row.id])?;
        let target = tmp.path().join(relative_path(row.path)?);
        fs::create_dir_all(target.parent().unwrap())?;
        let mut output = fs::File::create_new(&target)?;
        std::io::copy(&mut source, &mut output)?;
        output.sync_all()?;
        drop(output);
        ensure!(
            crate::dedupe::digest(&target)? == row.content_blake3,
            "copy verification failed"
        );
    }
    ensure!(!destination.try_exists()?, "destination exists");
    fs::rename(tmp.path(), destination)?;
    Ok(())
}
