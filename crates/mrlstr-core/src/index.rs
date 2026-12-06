//! Disposable SQLite index foundation. Files remain authoritative.

use std::path::Path;

/// Open an index using the bundled SQLite engine.
///
/// # Errors
/// Returns an error if SQLite cannot open the database file.
pub fn open(path: &Path) -> rusqlite::Result<rusqlite::Connection> {
    // TODO(M1-INDEX): schema, rebuild, and transactional updates from space files.
    rusqlite::Connection::open(path)
}
