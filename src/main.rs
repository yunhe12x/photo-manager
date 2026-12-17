mod agent;
mod catalog;
mod cluster;
mod dedupe;
mod inference;
mod library;
mod photo;
mod ranking;
mod scan;
mod server;

use std::io;
use std::path::PathBuf;

use anyhow::{Context, Result, ensure};
use catalog::{Catalog, ExportFormat, Review};
use clap::{Args, Parser, Subcommand};
use inference::{Backend, InferenceConfig};
use scan::{DEFAULT_THRESHOLD, DEFAULT_WINDOW_SECONDS, Plan};

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Start the local library chooser (also the default when double-clicked).
    Start {
        /// Open this directory in the desktop library on launch.
        directory: Option<PathBuf>,
        #[arg(long)]
        no_open: bool,
    },
    /// Report identical copies. Changes require an explicit action.
    Dedupe {
        #[command(flatten)]
        plan: PlanArgs,
        #[arg(long,value_enum,default_value_t=dedupe::Action::Report)]
        action: dedupe::Action,
        /// Required for permanently removing verified quarantined copies.
        #[arg(long)]
        confirm_delete: bool,
    },
    /// Serve the indexed collection to an MCP client over stdio.
    Mcp {
        #[command(flatten)]
        plan: PlanArgs,
        /// Allow saving stars and review decisions (never file operations).
        #[arg(long)]
        allow_write: bool,
    },
    /// Copy selected originals into a new directory outside the library.
    Copy {
        #[command(flatten)]
        plan: PlanArgs,
        #[command(flatten)]
        filter: library::Filter,
        #[arg(long)]
        output: PathBuf,
    },
    /// Scan a shoot directory, build previews, and group visually related photos.
    Scan {
        #[command(flatten)]
        plan: PlanArgs,
        #[command(flatten)]
        options: ScanArgs,
    },
    /// Compare and rate photos in a local browser window.
    Review {
        #[command(flatten)]
        plan: PlanArgs,
        #[command(flatten)]
        options: ScanArgs,
        /// Rescan before opening the review interface.
        #[arg(long)]
        refresh: bool,
        /// Print the localhost review URL without opening a browser.
        #[arg(long)]
        no_open: bool,
        /// Loopback port (0 selects a free port).
        #[arg(long, default_value_t = 0)]
        port: u16,
    },
    /// Export the library as CSV, JSON or a list of relative paths.
    Export {
        #[command(flatten)]
        plan: PlanArgs,
        #[arg(long, value_enum, default_value_t = ExportFormat::Csv)]
        format: ExportFormat,
        #[command(flatten)]
        filter: library::Filter,
        /// Write atomically to this file. Default is stdout.
        #[arg(long)]
        output: Option<PathBuf>,
    },
}

#[derive(Args)]
struct PlanArgs {
    /// Path to a shoot directory (including a mounted share or UNC path).
    directory: PathBuf,
    /// Store catalog, review, and caches here. Defaults to <directory>/.photo-manager.
    #[arg(long)]
    state_dir: Option<PathBuf>,
    /// Use the same per-user database directory as the desktop library chooser.
    #[arg(long, conflicts_with = "state_dir")]
    local: bool,
}

impl PlanArgs {
    fn open(&self) -> Result<Plan> {
        Plan::open(&self.directory, Some(&self.records()?))
    }
    fn records(&self) -> Result<PathBuf> {
        if self.local {
            return scan::local_state(&self.directory);
        }
        Ok(self
            .state_dir
            .clone()
            .unwrap_or_else(|| self.directory.join(catalog::STATE_DIR)))
    }
}

#[derive(Args)]
struct ScanArgs {
    /// Include subdirectories in this shoot.
    #[arg(long)]
    recursive: bool,
    /// Base scene similarity (0.65–0.99, default 0.82).
    #[arg(long)]
    threshold: Option<f32>,
    /// Time in seconds within which close shots receive a similarity allowance (default 180).
    #[arg(long, value_parser = clap::value_parser!(u32).range(0..=86_400))]
    window_seconds: Option<u32>,
    /// Maximum parallel decode workers (default up to 8).
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..=64))]
    jobs: Option<u32>,
    /// Decode photos again instead of reusing the feature cache.
    #[arg(long)]
    rebuild: bool,
    /// Local ONNX model for image embeddings, with float32 [N,3,224,224] input.
    #[arg(long, env = "PHOTO_MANAGER_MODEL")]
    model: Option<PathBuf>,
    /// Native ONNX Runtime library file. Alternatively set ORT_DYLIB_PATH.
    #[arg(long, requires = "model")]
    runtime: Option<PathBuf>,
    /// Model output to use for the embedding.
    #[arg(long, requires = "model", value_parser = clap::builder::NonEmptyStringValueParser::new())]
    embedding_output: Option<String>,
    /// ONNX execution provider. Auto tries supported hardware and then CPU.
    #[arg(long, value_enum, requires = "model")]
    backend: Option<Backend>,
    /// DXGI, CUDA or MIGraphX device index (default 0).
    #[arg(long, requires = "model", value_parser = clap::value_parser!(i32).range(0..))]
    device_id: Option<i32>,
}

impl ScanArgs {
    fn requests_scan(&self) -> bool {
        self.recursive
            || self.threshold.is_some()
            || self.window_seconds.is_some()
            || self.jobs.is_some()
            || self.rebuild
            || self.model.is_some()
    }

    fn options(self, rank_unique: bool) -> Result<scan::Options> {
        let threshold = self.threshold.unwrap_or(DEFAULT_THRESHOLD);
        ensure!(
            (0.65..=0.99).contains(&threshold),
            "--threshold must be between 0.65 and 0.99"
        );
        Ok(scan::Options {
            rank_unique,
            recursive: self.recursive || rank_unique,
            threshold,
            window_seconds: self.window_seconds.unwrap_or(DEFAULT_WINDOW_SECONDS),
            jobs: self.jobs.map_or_else(
                || std::thread::available_parallelism().map_or(1, |jobs| jobs.get().min(8)),
                |jobs| jobs as usize,
            ),
            rebuild: self.rebuild,
            model: self.model.map(|model| InferenceConfig {
                model,
                runtime: self.runtime,
                output: self.embedding_output,
                backend: self.backend.unwrap_or_default(),
                device_id: self.device_id.unwrap_or_default(),
            }),
        })
    }
}

fn main() -> Result<()> {
    match Cli::parse().command.unwrap_or(Command::Start {
        no_open: false,
        directory: None,
    }) {
        Command::Start { no_open, directory } => {
            let directory = directory.map(std::path::absolute).transpose()?;
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?
                .block_on(server::serve(None, 0, !no_open, directory))?;
        }
        Command::Mcp { plan, allow_write } => agent::serve(plan.open()?, allow_write)?,
        Command::Dedupe {
            plan,
            action,
            confirm_delete,
        } => dedupe::run(&plan.open()?, action, confirm_delete, None)?,
        Command::Copy {
            plan,
            filter,
            output,
        } => {
            let plan = plan.open()?;
            let inventory = plan
                .catalog_for_review()?
                .context("scan this directory first")?;
            library::index(&plan.state, &inventory)?;
            let review = Review::read(&plan.state.join("review.json"))?;
            let rows = library::select(&plan.state, &inventory, &review, &filter)?;
            library::copy_selection(&plan, &inventory, &rows, &output)?;
        }
        Command::Scan { plan, options } => {
            scan::run(&plan.open()?, &options.options(plan.local)?)?;
        }
        Command::Review {
            plan,
            options,
            refresh,
            no_open,
            port,
        } => {
            let rank_unique = plan.local;
            let plan = plan.open()?;
            let existing = if refresh || options.requests_scan() {
                None
            } else {
                plan.catalog_for_review()?
            };
            let catalog = match existing {
                Some(catalog) => catalog,
                None => scan::run(&plan, &options.options(rank_unique)?)?,
            };
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?
                .block_on(server::serve(Some((plan, catalog)), port, !no_open, None))?;
        }
        Command::Export {
            plan,
            format,
            filter,
            output,
        } => {
            let records = plan.records()?;
            let inventory = Catalog::read(&records.join("catalog.json"))?
                .context("catalog is missing, scan the plan first")?;
            let review = Review::read(&records.join("review.json"))?;
            if !records.join("library.sqlite3").exists() {
                library::index(&records, &inventory)?;
            }
            let rows = library::select(&records, &inventory, &review, &filter)?;
            if let Some(path) = output {
                ensure!(
                    !path.exists(),
                    "export destination already exists: {}",
                    path.display()
                );
                let parent = path
                    .parent()
                    .filter(|parent| !parent.as_os_str().is_empty())
                    .unwrap_or_else(|| std::path::Path::new("."));
                let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
                catalog::export(&inventory, &rows, format, temporary.as_file_mut())?;
                temporary.as_file().sync_all()?;
                temporary.persist_noclobber(path)?;
            } else {
                catalog::export(&inventory, &rows, format, io::stdout().lock())?;
            }
        }
    }
    Ok(())
}
