//! systemd-lite's own messages: to stderr, through `output`, as "systemd-lite: ...".

use crate::output::{self, Line, Stream};

struct Logger {
    level: log::LevelFilter,
}

impl log::Log for Logger {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.level() <= self.level
    }

    fn log(&self, record: &log::Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let (level, msg) = match record.level() {
            log::Level::Error => (3, record.args().to_string()),
            log::Level::Warn => (output::LEVEL_WARNING, record.args().to_string()),
            log::Level::Info => (output::LEVEL_INFO, record.args().to_string()),
            // where it comes from only matters when debugging systemd-lite itself
            log::Level::Debug | log::Level::Trace => (
                output::LEVEL_DEBUG,
                format!("[{}] {}", record.target(), record.args()),
            ),
        };
        output::emit(&Line {
            source: "systemd-lite",
            pid: None,
            level,
            stream: Stream::Stderr,
            msg: msg.as_bytes(),
            show_level: true,
        });
    }

    fn flush(&self) {}
}

pub fn setup_logging(conf: &crate::config::LoggingConfig) -> Result<(), String> {
    output::set_format(conf.format);
    log::set_logger(Box::leak(Box::new(Logger { level: conf.level })))
        .map_err(|e| format!("Error while setting up logger: {}", e))?;
    log::set_max_level(conf.level);
    Ok(())
}
