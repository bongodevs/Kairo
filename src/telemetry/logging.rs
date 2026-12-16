use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::fmt::time::ChronoLocal;
use tracing_subscriber::prelude::*;
use tracing_subscriber::{EnvFilter, Layer, Registry, fmt};

use crate::config::{LogFileConfig, LogFormat, LoggingConfig};
use crate::stats::CountingLayer;

const TIME_FORMAT: &str = "%H:%M:%S";
const LOG_FILE_NAME: &str = "kairo.log";

const APP_TARGETS: &[&str] = &["kairo", "kairo_core", "kairo_filter", "kairo_sources", "songbird"];
const DEFAULT_SUPPRESSIONS: &[(&str, &str)] =
    &[("symphonia_format_isomp4::demuxer", "error"), ("symphonia_core::formats::probe", "error")];

pub fn init(cfg: &LoggingConfig) -> Option<WorkerGuard> {
    let mut layers: Vec<Box<dyn Layer<Registry> + Send + Sync>> = Vec::new();
    layers.push(Box::new(CountingLayer));
    layers.push(fmt_layer(cfg, cfg.color, std::io::stdout));

    let guard = cfg.file.as_ref().and_then(|file| match make_writer(file) {
        Ok(writer) => {
            let (writer, guard) = tracing_appender::non_blocking(writer);
            layers.push(fmt_layer(cfg, false, writer));
            Some(guard)
        }
        Err(error) => {
            eprintln!("could not open log file in {}: {error}", file.path);
            None
        }
    });

    let _ = tracing_subscriber::registry().with(layers).with(build_filter(cfg)).try_init();
    guard
}

fn build_filter(cfg: &LoggingConfig) -> EnvFilter {
    if let Ok(env) = std::env::var("RUST_LOG")
        && !env.trim().is_empty()
    {
        return EnvFilter::builder().parse_lossy(env);
    }
    let verbose =
        cfg.level.eq_ignore_ascii_case("trace") || cfg.level.eq_ignore_ascii_case("debug");
    let mut directives = String::from(if verbose { "info" } else { cfg.level.as_str() });

    if verbose {
        for target in APP_TARGETS {
            if !cfg.levels.keys().any(|key| target.starts_with(key.as_str())) {
                push(&mut directives, target, &cfg.level);
            }
        }
    }
    for (target, level) in &cfg.levels {
        push(&mut directives, target, level);
    }
    for (target, level) in DEFAULT_SUPPRESSIONS {
        if !cfg.levels.keys().any(|k| target.starts_with(k.as_str()) || k.starts_with(target)) {
            push(&mut directives, target, level);
        }
    }
    EnvFilter::builder().parse_lossy(directives)
}

fn push(directives: &mut String, target: &str, level: &str) {
    directives.push(',');
    directives.push_str(target);
    directives.push('=');
    directives.push_str(level);
}

fn fmt_layer<W>(
    cfg: &LoggingConfig,
    ansi: bool,
    writer: W,
) -> Box<dyn Layer<Registry> + Send + Sync>
where
    W: for<'w> MakeWriter<'w> + Send + Sync + 'static,
{
    let timer = ChronoLocal::new(TIME_FORMAT.to_owned());
    let base = fmt::layer().with_writer(writer).with_ansi(ansi).with_target(cfg.show_target);

    match cfg.format {
        LogFormat::Compact => {
            let l = base.compact();
            if cfg.timestamps { l.with_timer(timer).boxed() } else { l.without_time().boxed() }
        }
        LogFormat::Pretty => {
            let l = base.pretty();
            if cfg.timestamps { l.with_timer(timer).boxed() } else { l.without_time().boxed() }
        }
        LogFormat::Json => {
            let l = base.json();
            if cfg.timestamps { l.with_timer(timer).boxed() } else { l.without_time().boxed() }
        }
    }
}

fn make_writer(file: &LogFileConfig) -> io::Result<SizeRotatingWriter> {
    let directory = Path::new(&file.path);
    std::fs::create_dir_all(directory)?;
    SizeRotatingWriter::open(directory.join(LOG_FILE_NAME), file.max_file_size.0, file.max_history)
}

struct SizeRotatingWriter {
    state: Mutex<RotatingState>,
}

struct RotatingState {
    path: PathBuf,
    file: File,
    size: u64,
    max_size: u64,
    max_history: usize,
}

impl SizeRotatingWriter {
    fn open(path: PathBuf, max_size: u64, max_history: usize) -> io::Result<Self> {
        if let Some(directory) = path.parent() {
            std::fs::create_dir_all(directory)?;
        }
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        let size = file.metadata()?.len();
        let writer =
            Self { state: Mutex::new(RotatingState { path, file, size, max_size, max_history }) };
        if max_size != 0 && size >= max_size {
            writer.state().rotate()?;
        }
        Ok(writer)
    }

    fn state(&self) -> MutexGuard<'_, RotatingState> {
        self.state.lock().unwrap_or_else(|poison| poison.into_inner())
    }
}

impl Write for SizeRotatingWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut state = self.state();
        if state.max_size != 0
            && state.size != 0
            && state.size.saturating_add(bytes.len() as u64) > state.max_size
        {
            state.rotate()?;
        }
        let written = state.file.write(bytes)?;
        state.size = state.size.saturating_add(written as u64);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.state().file.flush()
    }
}

impl RotatingState {
    fn rotate(&mut self) -> io::Result<()> {
        self.file.flush()?;
        if self.max_history == 0 {
            self.file =
                OpenOptions::new().write(true).truncate(true).create(true).open(&self.path)?;
            self.size = 0;
            return Ok(());
        }
        let _ = std::fs::remove_file(numbered(&self.path, self.max_history));
        for index in (1..self.max_history).rev() {
            let from = numbered(&self.path, index);
            if from.exists() {
                std::fs::rename(from, numbered(&self.path, index + 1))?;
            }
        }
        std::fs::rename(&self.path, numbered(&self.path, 1))?;
        self.file = OpenOptions::new().create(true).append(true).open(&self.path)?;
        self.size = 0;
        Ok(())
    }
}

fn numbered(path: &Path, index: usize) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(format!(".{index}"));
    PathBuf::from(name)
}
