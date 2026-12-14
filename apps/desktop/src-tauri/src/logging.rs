//! A small owner-only file log for the detail behind `INTERNAL` replies.
//!
//! The MCP boundary never puts a path or Space name in a reply; the core
//! error goes through the `log` facade instead. This logger writes those
//! records under the Profile's private state directory so a human can read
//! them. Agent Tokens and Pairing Codes never reach the facade.

use std::{
    fs::{File, OpenOptions},
    io::Write as _,
    path::Path,
    sync::Mutex,
};

use log::{Level, LevelFilter, Log, Metadata, Record};

struct FileLog {
    file: Mutex<File>,
}

impl Log for FileLog {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.level() <= Level::Warn
    }

    fn log(&self, record: &Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        if let Ok(mut file) = self.file.lock() {
            let when = jiff::Timestamp::now();
            // A failed log write must not disturb the request that caused it.
            let _ = writeln!(
                file,
                "{when} {} {} {}",
                record.level(),
                record.target(),
                record.args()
            );
        }
    }

    fn flush(&self) {
        if let Ok(mut file) = self.file.lock() {
            let _ = file.flush();
        }
    }
}

/// Install the file log at `<state>/desktop.log`. A second call, or an
/// unwritable file, leaves logging off; nothing else depends on it.
pub fn install(state: &Path) {
    let Ok(file) = OpenOptions::new()
        .append(true)
        .create(true)
        .open(state.join("desktop.log"))
    else {
        return;
    };
    let logger = Box::new(FileLog {
        file: Mutex::new(file),
    });
    if log::set_boxed_logger(logger).is_ok() {
        log::set_max_level(LevelFilter::Warn);
    }
}
