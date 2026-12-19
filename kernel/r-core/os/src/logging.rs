//! Global logger

use crate::fs::klog_write_args;
use crate::timer::get_time_us;
use log::{Level, LevelFilter, Log, Metadata, Record};

/// a simple logger
struct SimpleLogger;

impl Log for SimpleLogger {
    fn enabled(&self, _metadata: &Metadata) -> bool {
        true
    }
    fn log(&self, record: &Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let color = match record.level() {
            Level::Error => 31, // Red
            Level::Warn => 93,  // BrightYellow
            Level::Info => 34,  // Blue
            Level::Debug => 32, // Green
            Level::Trace => 90, // BrightBlack
        };
        let ts = get_time_us();
        println!(
            "\u{1B}[{}m[{:>5}] [{}.{:06}] {}\u{1B}[0m",
            color,
            record.level(),
            ts / 1_000_000,
            ts % 1_000_000,
            record.args(),
        );
        klog_write_args(format_args!("\u{1B}[{}m[{:>5}] [{}.{:06}] {}\u{1B}[0m\n", color, record.level(), ts / 1_000_000, ts % 1_000_000, record.args()));
    }
    fn flush(&self) {}
}

/// initiate logger
pub fn init() {
    static LOGGER: SimpleLogger = SimpleLogger;
    log::set_logger(&LOGGER).unwrap();
    log::set_max_level(match option_env!("LOG") {
        Some("ERROR") => LevelFilter::Error,
        Some("WARN") => LevelFilter::Warn,
        Some("INFO") => LevelFilter::Info,
        Some("DEBUG") => LevelFilter::Debug,
        Some("TRACE") => LevelFilter::Trace,
        _ => LevelFilter::Error,
    });
}
