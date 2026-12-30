#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")] // hide console window on Windows in release

use std::fmt::Display;
use std::path::PathBuf;
use std::time::Instant;

use anyhow::{Context, Result};
use clap::Parser;
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use tracing_appender::rolling::Rotation;
use tracing_subscriber::prelude::*;
use tracing_subscriber::{EnvFilter, reload};

use crate::player_data::ExportSettings;

mod admin;
mod app;
mod background;
mod capture;
mod decoder;
#[cfg(any(windows, test))]
mod elevated;
mod fight;
mod follow;
mod game;
mod good;
mod live;
mod monitor;
mod parts;
mod player_data;
mod quiet;
#[cfg(test)]
mod session;
mod stream;
mod tally;
mod theater;
mod today;
mod turn;
mod update;
mod wish;

const APP_ID: &str = "Irminsul";

#[derive(Clone, Copy, Debug)]
pub enum ConfirmationType {
    Initial,
    Update,
}

#[derive(Clone, Debug)]
pub enum State {
    Starting,
    CheckingForUpdate,
    WaitingForUpdateConfirmation(String),
    Updating,
    /// `needs_caps` is set when the update dropped the packet capture
    /// permissions the user had granted, and they need to be re-granted.
    Updated {
        needs_caps: bool,
    },
    CheckingForData,
    WaitingForDownloadConfirmation(ConfirmationType),
    Downloading,
    Main,
}

#[derive(Debug)]
pub enum Message {
    UpdateAcknowledged,
    UpdateCanceled,
    DownloadAcknowledged,
    StartCapture,
    StopCapture,
    RecordFights(bool),
    ExportGenshinOptimizer(ExportSettings, oneshot::Sender<Result<String>>),
}

#[derive(Clone, Debug)]
pub struct DataUpdated {
    achievements_updated: Option<Instant>,
    characters_updated: Option<Instant>,
    items_updated: Option<Instant>,
}

impl DataUpdated {
    pub fn new() -> Self {
        Self {
            achievements_updated: None,
            characters_updated: None,
            items_updated: None,
        }
    }
}

impl Default for DataUpdated {
    fn default() -> Self {
        Self::new()
    }
}

/// The fights, as the window tells about them.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Fights {
    #[default]
    Off,
    /// The game has not named the team yet: it does after a login.
    Waits,
    Records,
    /// This version of the game calls everything by other numbers.
    Lost,
}

#[derive(Clone, Debug)]
pub struct AppState {
    state: State,
    capturing: bool,
    /// Another program listens to the game, so this one does not.
    taken: bool,
    fights: Fights,
    /// Since the start.
    fights_saved: usize,
    updated: DataUpdated,
}

impl AppState {
    fn new() -> Self {
        AppState {
            state: State::Starting,
            capturing: false,
            taken: false,
            fights: Fights::Off,
            fights_saved: 0,
            updated: DataUpdated::new(),
        }
    }
}

#[derive(Parser, Debug)]
#[command(version, about, long_about = None)]
struct Args {
    #[arg(long, default_value_t = false)]
    no_admin: bool,

    #[arg(
        long = "capture-backend",
        value_enum,
        default_value_t = capture::DEFAULT_CAPTURE_BACKEND_TYPE
    )]
    capture_backend: capture::BackendType,

    /// Unattended mode (genshin-lab): capture starts by itself and the stash is
    /// saved to this folder after every login. No update check.
    #[arg(long = "export-dir")]
    export_dir: Option<PathBuf>,

    /// With --export-dir: no window and no admin rights (Npcap lets everybody capture
    /// unless told otherwise). Works while the dashboard keeps asking for it.
    #[arg(long, requires = "export_dir")]
    headless: bool,

    /// --headless for a PC without Npcap: asks Windows for admin rights and leaves, a copy with
    /// the rights works. The file says how long: the control file of the dashboard.
    #[arg(long = "without-npcap", value_name = "CONTROL_FILE")]
    without_npcap: Option<PathBuf>,

    /// Who may read the stash; given by --without-npcap to its copy.
    #[arg(long, hide = true, requires = "without_npcap")]
    reader: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, Default)]
pub enum TracingLevel {
    #[default]
    Default,
    VerboseInfo,
    VerboseDebug,
    VerboseTrace,
}

impl Display for TracingLevel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TracingLevel::Default => write!(f, "Default"),
            TracingLevel::VerboseInfo => write!(f, "Verbose Info"),
            TracingLevel::VerboseDebug => write!(f, "Verbose Debug"),
            TracingLevel::VerboseTrace => write!(f, "Verbose Trace"),
        }
    }
}

impl TracingLevel {
    fn get_filter(&self) -> &'static str {
        match self {
            TracingLevel::Default => {
                if cfg!(debug_assertions) {
                    "info"
                } else {
                    "warn,irminsul=info"
                }
            }
            TracingLevel::VerboseInfo => "info",
            TracingLevel::VerboseDebug => "debug",
            TracingLevel::VerboseTrace => "trace",
        }
    }
}

struct ReloadHandle(reload::Handle<EnvFilter, tracing_subscriber::Registry>);

impl ReloadHandle {
    pub fn set_filter(&mut self, filter: &str) {
        if let Err(e) = self.0.reload(filter) {
            tracing::warn!("Failed to set tracing filter to \"{filter}\": {e}");
        }
        tracing::info!("Set tracing filter to \"{filter}\"");
    }
}

fn main() -> eframe::Result {
    let args = Args::parse();

    // Before anything is written: an elevated copy has its own folder, also for the log.
    #[cfg(windows)]
    if let Some(control) = &args.without_npcap {
        std::process::exit(elevated::run(control, args.reader.as_deref()));
    }

    let (_guard, reload_handle) = tracing_init(&log_dir().unwrap()).unwrap();

    if args.headless
        && let Some(dir) = args.export_dir
    {
        if let Err(e) = background::run(dir, args.capture_backend, reload_handle) {
            tracing::error!("background export: {e:#}");
        }
        return Ok(());
    }

    if !args.no_admin {
        #[cfg(any(windows, unix))]
        admin::ensure_admin();
    }

    let capture_backend = args.capture_backend;
    let export_dir = args.export_dir;

    let background_image_size = [1600., 1000.];

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size(background_image_size.map(|v| v * 0.5))
            .with_resizable(false)
            .with_decorations(false)
            .with_icon(
                // NOTE: Adding an icon is optional
                eframe::icon_data::from_png_bytes(&include_bytes!("../assets/icon-256.png")[..])
                    .expect("Failed to load icon"),
            ),
        persist_window: false,
        ..Default::default()
    };
    eframe::run_native(
        "Irminsul",
        native_options,
        Box::new(move |cc| {
            Ok(Box::new(app::IrminsulApp::new(
                cc,
                reload_handle,
                capture_backend,
                export_dir,
            )))
        }),
    )
}

fn log_dir() -> Result<PathBuf> {
    let mut dir = eframe::storage_dir(APP_ID).context("Storage dir not found")?;
    dir.push("log");
    println!("Log folder: {}", dir.display());
    Ok(dir)
}

/// Where the window writes the fights. The dashboard looks for them here.
fn fights_dir() -> Result<PathBuf> {
    let mut dir = eframe::storage_dir(APP_ID).context("Storage dir not found")?;
    dir.push("fights");
    Ok(dir)
}

fn open_log_dir() -> Result<()> {
    let dir = log_dir()?;
    open::that(dir)?;
    Ok(())
}

fn tracing_init(
    dir: &std::path::Path,
) -> Result<(tracing_appender::non_blocking::WorkerGuard, ReloadHandle)> {
    let appender = tracing_appender::rolling::Builder::new()
        .filename_prefix(quiet::LOG_PREFIX)
        .rotation(Rotation::DAILY)
        .max_log_files(7)
        .build(dir)?;
    let (non_blocking_appender, guard) =
        tracing_appender::non_blocking(quiet::Limited::daily(appender, dir.to_path_buf()));

    let filter = EnvFilter::new(TracingLevel::default().get_filter());
    let (filter, reload_handle) = reload::Layer::new(filter);
    let writer = tracing_subscriber::fmt::layer()
        .with_writer(non_blocking_appender)
        .with_ansi(false);
    tracing_subscriber::registry()
        .with(filter)
        .with(writer)
        .init();
    tracing::info!("Tracing initialized and logging to file.");

    Ok((guard, ReloadHandle(reload_handle)))
}
