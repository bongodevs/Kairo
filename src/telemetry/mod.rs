pub(crate) mod ansi {
    pub(crate) const ACCENT: &str = "\x1b[38;5;44m";
    pub(crate) const BOLD: &str = "\x1b[1m";
    pub(crate) const DIM: &str = "\x1b[2m";
    pub(crate) const RESET: &str = "\x1b[0m";
}
pub mod banner;
mod logging;
pub(crate) mod metrics;
mod prometheus;
pub(crate) mod stats;
pub mod update;

pub use logging::init;
