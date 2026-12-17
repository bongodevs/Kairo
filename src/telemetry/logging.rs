use std::fmt as stdfmt;
use std::fmt::Write as _;

use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::format::{FormatEvent, FormatFields, Writer};
use tracing_subscriber::fmt::time::{ChronoLocal, FormatTime};
use tracing_subscriber::fmt::{FmtContext, Layer};
use tracing_subscriber::prelude::*;
use tracing_subscriber::registry::LookupSpan;

use super::ansi::{ACCENT, DIM, RESET};
use crate::config::LoggingConfig;
use crate::stats::CountingLayer;

const TIME_FORMAT: &str = "%Y-%m-%d %H:%M:%S";
const APP_TARGETS: &[&str] = &["kairo", "kairo_core", "kairo_filter", "kairo_sources"];
const DEFAULT_SUPPRESSIONS: &[(&str, &str)] = &[
    ("songbird", "warn"),
    ("symphonia_format_isomp4::demuxer", "error"),
    ("symphonia_core::formats::probe", "error"),
];

pub fn init(cfg: &LoggingConfig) {
    let fmt = Layer::default().with_writer(std::io::stdout).with_ansi(cfg.color).event_format(
        KairoFormat { timer: ChronoLocal::new(TIME_FORMAT.to_owned()), ansi: cfg.color },
    );
    let _ = tracing_subscriber::registry()
        .with(CountingLayer)
        .with(fmt)
        .with(build_filter(cfg))
        .try_init();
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
                let _ = write!(directives, ",{target}={}", cfg.level);
            }
        }
    }
    for (target, level) in &cfg.levels {
        let _ = write!(directives, ",{target}={level}");
    }
    for (target, level) in DEFAULT_SUPPRESSIONS {
        if !cfg.levels.keys().any(|k| target.starts_with(k.as_str()) || k.starts_with(target)) {
            let _ = write!(directives, ",{target}={level}");
        }
    }
    EnvFilter::builder().parse_lossy(directives)
}

struct KairoFormat {
    timer: ChronoLocal,
    ansi: bool,
}

impl<S, N> FormatEvent<S, N> for KairoFormat
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    N: for<'a> FormatFields<'a> + 'static,
{
    fn format_event(
        &self,
        _ctx: &FmtContext<'_, S, N>,
        mut writer: Writer<'_>,
        event: &Event<'_>,
    ) -> stdfmt::Result {
        if self.ansi {
            write!(writer, "{DIM}")?;
        }
        self.timer.format_time(&mut writer)?;
        if self.ansi {
            write!(writer, "{RESET}")?;
        }

        let meta = event.metadata();
        let (lvl, color) = match *meta.level() {
            Level::ERROR => ("ERROR", "\x1b[31m"),
            Level::WARN => ("WARN ", "\x1b[33m"),
            Level::INFO => ("INFO ", "\x1b[32m"),
            Level::DEBUG => ("DEBUG", "\x1b[34m"),
            Level::TRACE => ("TRACE", "\x1b[35m"),
        };
        let target = meta.target();
        if self.ansi {
            write!(writer, " {color}{lvl}{RESET} {ACCENT}[{target}]{RESET} ")?;
        } else {
            write!(writer, " {lvl} [{target}] ")?;
        }

        let mut visitor = FieldVisitor::default();
        event.record(&mut visitor);
        writer.write_str(&visitor.message)?;
        if !visitor.fields.is_empty() {
            if self.ansi {
                write!(writer, " {DIM}- {}{RESET}", visitor.fields)?;
            } else {
                write!(writer, " - {}", visitor.fields)?;
            }
        }
        writeln!(writer)
    }
}

#[derive(Default)]
struct FieldVisitor {
    message: String,
    fields: String,
}

impl FieldVisitor {
    fn push_field(&mut self, name: &str, value: stdfmt::Arguments<'_>) {
        if name == "message" {
            let _ = write!(self.message, "{value}");
            return;
        }
        if !self.fields.is_empty() {
            self.fields.push(' ');
        }
        let _ = write!(self.fields, "{name}={value}");
    }
}

impl Visit for FieldVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn stdfmt::Debug) {
        self.push_field(field.name(), format_args!("{value:?}"));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.push_field(field.name(), format_args!("{value}"));
    }
}

#[cfg(test)]
mod tests {
    use std::io::{self, Write};
    use std::sync::{Arc, Mutex};

    use tracing_subscriber::fmt::MakeWriter;

    use super::*;

    #[derive(Clone, Default)]
    struct SharedBuf(Arc<Mutex<Vec<u8>>>);

    impl Write for SharedBuf {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl<'a> MakeWriter<'a> for SharedBuf {
        type Writer = SharedBuf;
        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    #[test]
    fn formatter_prints_clean_message_first_without_span_dumps() {
        let buf = SharedBuf::default();
        let layer = Layer::default().with_writer(buf.clone()).event_format(KairoFormat {
            timer: ChronoLocal::new(TIME_FORMAT.to_owned()),
            ansi: false,
        });
        let sub = tracing_subscriber::Registry::default().with(layer);
        tracing::subscriber::with_default(sub, || {
            let span = tracing::info_span!("runner", config = "Config { giant_dump: true }");
            let _enter = span.enter();
            let absent: Option<&str> = None;
            tracing::info!(port = 2333, query = absent, "listening");
        });

        let line = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
        let (ts, rest) = line.split_once(" INFO  ").expect("expected timestamp and INFO badge");
        assert_eq!(ts.len(), "YYYY-MM-DD HH:MM:SS".len());
        assert_eq!(ts.as_bytes()[4], b'-');
        assert_eq!(ts.as_bytes()[7], b'-');
        assert_eq!(ts.as_bytes()[10], b' ');
        assert!(rest.starts_with("[kairo::telemetry::logging::tests] listening - port=2333"));
        assert!(!line.contains("query="));
        assert!(!line.contains("giant_dump"));
        assert_eq!(line.lines().count(), 1);
    }
}
