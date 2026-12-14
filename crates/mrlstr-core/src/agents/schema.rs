//! `grants.db` schema migrations keyed by `PRAGMA user_version`.
//!
//! Each entry of [`MIGRATIONS`] moves the database from version `index` to
//! `index + 1` inside its own transaction. Append new versions; never edit a
//! released one.

use rusqlite::Connection;

use crate::Error;

const V1: &str = "
CREATE TABLE agents (
  id TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  instance TEXT,
  client_hint TEXT,
  created TEXT NOT NULL,
  revoked_at TEXT
);
CREATE TABLE tokens (
  id TEXT PRIMARY KEY,
  agent_id TEXT NOT NULL UNIQUE REFERENCES agents(id),
  secret_hash TEXT NOT NULL,
  created TEXT NOT NULL,
  last_used TEXT,
  revoked_at TEXT
);
CREATE TABLE grants (
  agent_id TEXT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
  space_id TEXT NOT NULL,
  level TEXT NOT NULL CHECK (level IN ('read', 'propose', 'write')),
  reveal INTEGER NOT NULL DEFAULT 0 CHECK (reveal = 0),
  PRIMARY KEY (agent_id, space_id)
);
CREATE TABLE pairing_requests (
  id TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  instance TEXT,
  client_hint TEXT,
  created TEXT NOT NULL,
  expires TEXT NOT NULL,
  state TEXT NOT NULL CHECK (state IN ('pending', 'approved', 'denied', 'completed', 'locked')),
  code_hash TEXT,
  code_salt BLOB,
  attempts INTEGER NOT NULL DEFAULT 0 CHECK (attempts BETWEEN 0 AND 5),
  grants_json TEXT,
  agent_id TEXT REFERENCES agents(id)
);
CREATE TABLE audit (
  seq INTEGER PRIMARY KEY AUTOINCREMENT,
  at TEXT NOT NULL,
  agent_id TEXT,
  tool TEXT,
  code TEXT NOT NULL,
  space_id TEXT,
  path TEXT,
  count INTEGER NOT NULL DEFAULT 1
);
CREATE INDEX audit_coalescing ON audit (code, agent_id, at);
CREATE TABLE settings (
  key TEXT PRIMARY KEY CHECK (key IN ('paused', 'mcp_port', 'profile_id')),
  value TEXT NOT NULL
);
";

/// Ordered schema migrations; entry `n` produces `user_version` `n + 1`.
const MIGRATIONS: &[&str] = &[V1];

/// Refuse a database written by a newer schema without touching it.
///
/// # Errors
/// Returns [`Error::Format`] for a newer schema and [`Error::Index`] for
/// SQLite failures.
pub(super) fn check_version(connection: &Connection) -> Result<(), Error> {
    let current: u32 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let supported = u32::try_from(MIGRATIONS.len()).unwrap_or(u32::MAX);
    if current > supported {
        return Err(Error::Format {
            found: current,
            supported,
        });
    }
    Ok(())
}
/// Apply every migration above the stored `user_version`.
///
/// # Errors
/// Returns [`Error::Format`] for a database written by a newer schema and
/// [`Error::Index`] for SQLite failures.
pub(super) fn migrate(connection: &mut Connection) -> Result<(), Error> {
    let current: u32 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let supported = u32::try_from(MIGRATIONS.len()).unwrap_or(u32::MAX);
    if current > supported {
        return Err(Error::Format {
            found: current,
            supported,
        });
    }
    for (version, sql) in (current..).zip(MIGRATIONS.iter().skip(current as usize)) {
        let transaction = connection.transaction()?;
        transaction.execute_batch(sql)?;
        transaction.pragma_update(None, "user_version", version + 1)?;
        transaction.commit()?;
    }
    Ok(())
}
