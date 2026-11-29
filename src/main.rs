mod catalog;
mod cluster;
mod inference;
mod photo;
mod ranking;
mod scan;
mod server;

use std::io;
use std::path::PathBuf;

use anyhow::{Context, Result, ensure};
use catalog::{Catalog, Decision, ExportFormat, Review};
use clap::{Args, Parser, Subcommand};
use inference::{Backend, InferenceConfig};
use scan::{DEFAULT_THRESHOLD, DEFAULT_WINDOW_SECONDS, Plan};

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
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
    /// Export the catalog's review decisions as CSV or JSON.
    Export {
        #[command(flatten)]
        plan: PlanArgs,
        #[arg(long, value_enum, default_value_t = ExportFormat::Csv)]
        format: ExportFormat,
        /// Include only photos with this review decision. Default is all photos.
        #[arg(long, value_enum)]
        decision: Option<Decision>,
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
}

impl PlanArgs {
    fn open(&self) -> Result<Plan> {
        Plan::open(&self.directory, self.state_dir.as_deref())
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

    fn options(self) -> Result<scan::Options> {
        let threshold = self.threshold.unwrap_or(DEFAULT_THRESHOLD);
        ensure!(
            (0.65..=0.99).contains(&threshold),
            "--threshold must be between 0.65 and 0.99"
        );
        Ok(scan::Options {
            recursive: self.recursive,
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
    match Cli::parse().command {
        Command::Scan { plan, options } => {
            scan::run(&plan.open()?, &options.options()?)?;
        }
        Command::Review {
            plan,
            options,
            refresh,
            no_open,
            port,
        } => {
            let plan = plan.open()?;
            let existing = if refresh || options.requests_scan() {
                None
            } else {
                plan.catalog_for_review()?
            };
            let catalog = match existing {
                Some(catalog) => catalog,
                None => scan::run(&plan, &options.options()?)?,
            };
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?
                .block_on(server::serve(plan, catalog, port, !no_open))?;
        }
        Command::Export {
            plan,
            format,
            decision,
            output,
        } => {
            let records = plan
                .state_dir
                .unwrap_or_else(|| plan.directory.join(catalog::STATE_DIR));
            let inventory = Catalog::read(&records.join("catalog.json"))?
                .context("catalog is missing, scan the plan first")?;
            let review = Review::read(&records.join("review.json"))?;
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
                catalog::export(
                    &inventory,
                    &review,
                    decision,
                    format,
                    temporary.as_file_mut(),
                )?;
                temporary.as_file().sync_all()?;
                temporary.persist_noclobber(path)?;
            } else {
                catalog::export(&inventory, &review, decision, format, io::stdout().lock())?;
            }
        }
    }
    Ok(())
}
