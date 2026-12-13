//! Disposable, transactional projections of authoritative Space files.
//!
//! This is a trusted local storage API, not an Agent authorization boundary.
//! Clients must constrain reads by Actor/Grant before exposing indexed content.
//! The Writer stays index-agnostic: call [`Index::after_write`] after publication.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use git2::{ObjectFormat, ObjectType, Repository, Status, StatusOptions};
use rand::TryRng as _;
use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior, params,
};
use serde_json::{Value, json};
use ulid::Ulid;

use crate::{
    ContextEntryDocument, Error, FieldValue, ItemDocument, ListManifest, Oid, Profile, Space,
    SpaceManifest, WriteResult, crud,
};

/// Disposable SQLite schema version; unrelated to the authoritative file format.
pub const INDEX_FORMAT: u32 = 2;
const SCHEMA: &str = include_str!("index/schema.sql");
const TABLES: [&str; 7] = [
    "spaces",
    "lists",
    "fields",
    "items",
    "item_fields",
    "context_entries",
    "meta",
];

/// How a Space was synchronized.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncMode {
    /// Metadata and HEAD already agreed, with a clean worktree.
    NoOp,
    /// Only these changed paths (plus schema-dependent Items) were projected.
    Incremental {
        /// Sorted repository-relative paths from the tree diff.
        paths: Vec<String>,
    },
    /// All managed files in the Space were projected.
    Rebuild,
}

/// Synchronization outcome, including external changes that were never committed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncReport {
    /// Space identity.
    pub space_id: Ulid,
    /// Projection strategy.
    pub mode: SyncMode,
    /// Current files rather than committed bytes were projected.
    pub dirty_worktree: bool,
    /// Sorted paths currently different from HEAD.
    pub external_changes: Vec<String>,
    /// Sorted unknown filenames skipped during dirty-worktree capture.
    pub ignored: Vec<String>,
}

/// Named logical columns of an indexed row; IDs and OIDs retain their text spelling.
pub type LogicalRow = BTreeMap<String, Value>;

/// Stable logical contents of every table, excluding SQLite's incidental layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogicalSnapshot {
    /// Tables by name, each with rows ordered by all logical columns.
    pub tables: BTreeMap<String, Vec<LogicalRow>>,
}

/// Whole-Item projection, with Secret Fields replaced by presence objects.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct IndexedItem {
    /// Canonical Item identity.
    #[serde(with = "crate::manifest::ulid_string")]
    pub id: Ulid,
    /// Space-scoped List identity.
    #[serde(with = "crate::manifest::ulid_string")]
    pub list_id: Ulid,
    /// Human-readable title.
    pub title: String,
    /// Nullable Checklist state.
    pub done: Option<bool>,
    /// Fractional ordering key.
    pub sort: String,
    /// The document's canonical RFC 3339 UTC creation spelling as M1 parses
    /// it: variable fractional precision with trailing zeros dropped
    /// (`2026-12-12T00:00:00.100Z` becomes `2026-12-12T00:00:00.1Z`).
    pub created: String,
    /// Creation time normalized to exactly nine fractional digits in UTC, the
    /// fixed-width form for text comparison.
    pub created_instant: String,
    /// Markdown notes.
    pub body: String,
    /// Custom values and optional parent, with presence-only Secret Fields.
    pub fields_json: String,
    /// Repository-relative file.
    pub path: String,
    /// SHA-256 Git blob identity of the indexed bytes.
    pub blob_oid: Oid,
}

/// What the index is showing for a Space, not an error condition.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum IndexState {
    /// Files at a known Commit, or an unborn branch without a Commit.
    Committed {
        /// Indexed SHA-256 HEAD, absent for an unborn branch.
        head: Option<Oid>,
    },
    /// Current files contain uncommitted external edits.
    Dirty,
    /// An update failed; earlier complete rows remain readable.
    Stale,
}

/// Cloneable reader configuration that never acquires the writer mutex.
///
/// Take this once while the writer is available, then open independent readers.
/// This handle is `Clone + Send + Sync`; pool size belongs to the client.
#[derive(Clone)]
pub struct ReaderFactory {
    path: PathBuf,
    format: u32,
    cursor_secret: Arc<[u8; 32]>,
}

impl std::fmt::Debug for ReaderFactory {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ReaderFactory")
            .field("path", &self.path)
            .field("format", &self.format)
            .field("cursor_secret", &"[redacted]")
            .finish()
    }
}

impl ReaderFactory {
    /// Open an independent read-only WAL connection without touching the writer.
    ///
    /// # Errors
    /// Returns [`Error::Index`] on SQLite failures or [`Error::Validation`]
    /// when the file's format differs from the expected format.
    pub fn open(&self) -> Result<IndexReader, Error> {
        let connection = Connection::open_with_flags(
            &self.path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        connection.busy_timeout(Duration::from_secs(5))?;
        crate::query::register_functions(&connection)?;
        let found: u32 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if found != self.format {
            return Err(Error::Validation(format!(
                "index format {found}, expected {}",
                self.format
            )));
        }
        Ok(IndexReader {
            connection,
            factory: self.clone(),
        })
    }

    /// Process-local Cursor sealing secret; never persist or log these bytes.
    #[doc(hidden)]
    pub fn cursor_secret(&self) -> &[u8; 32] {
        &self.cursor_secret
    }
}

/// Independent read-only index handle, `Send` but not `Sync`.
///
/// Each read owns a deferred transaction that ends with the call. Idle handles
/// retain no snapshot or writer lock and never rebuild. Reads are trusted
/// storage operations; callers must apply Actor/Grant filtering.
///
/// ```compile_fail
/// fn requires_sync<T: Sync>() {}
/// requires_sync::<mrlstr_core::index::IndexReader>();
/// ```
#[derive(Debug)]
pub struct IndexReader {
    connection: Connection,
    factory: ReaderFactory,
}
/// One Profile's disposable database.
#[derive(Debug)]
pub struct Index {
    connection: Connection,
    locations: BTreeMap<PathBuf, (String, String)>,
    factory: ReaderFactory,
}

impl Index {
    /// Take cloneable reader configuration once, without retaining a writer lock.
    pub fn reader_factory(&self) -> ReaderFactory {
        self.factory.clone()
    }

    /// Open private Profile state and reconcile every registered Space.
    ///
    /// Missing databases, schema mismatches, and stale per-Space metadata are
    /// rebuilt before this returns, and rows of Spaces no longer registered in
    /// the Profile are removed. Dirty state is observable through [`Self::state`];
    /// [`Self::sync_space`] rechecks files even when HEAD is unchanged.
    ///
    /// # Errors
    /// Returns filesystem errors if the private state directory cannot be
    /// created, and otherwise as [`Self::open_path`] and [`Self::reconcile`].
    pub fn open(profile: &Profile) -> Result<Self, Error> {
        crate::profile::create_private_dir(&profile.paths().state)?;
        let mut index = Self::open_path(&profile.paths().state.join("index.sqlite"))?;
        index.reconcile(profile)?;
        Ok(index)
    }

    /// Match the index to the Profile's registered Spaces.
    ///
    /// Rows of Spaces absent from the Profile manifest are deleted in one
    /// transaction before any Space is synchronized, so a removed Space's slug
    /// can be reused. Each registered Space whose metadata, location, or
    /// worktree does not match is then rebuilt.
    ///
    /// # Errors
    /// Returns [`Error::Validation`] for invalid or non-UTF-8 Space paths or an
    /// unsupported Space format, [`Error::Format`] for an unreadable manifest,
    /// [`Error::Index`] for SQLite failures, and otherwise as
    /// [`Self::rebuild_space`].
    pub fn reconcile(&mut self, profile: &Profile) -> Result<(), Error> {
        profile.manifest().validate_paths(&profile.paths().data)?;
        let mut registered = Vec::with_capacity(profile.manifest().spaces.len());
        for reference in &profile.manifest().spaces {
            let space = Space::open(&profile.paths().data.join(&reference.path))?;
            let path = reference
                .path
                .to_str()
                .ok_or_else(|| Error::Validation("non-UTF-8 Space path".into()))?;
            let location = (reference.slug.clone(), path.to_owned());
            registered.push((space_id(&space)?, space, location));
        }
        let ids: BTreeSet<String> = registered.iter().map(|(id, ..)| id.to_string()).collect();
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let indexed = tx
            .prepare("SELECT id FROM spaces")?
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for id in indexed.into_iter().filter(|id| !ids.contains(id)) {
            // Lists, Items, fields, Context Entries, and meta cascade.
            tx.execute("DELETE FROM spaces WHERE id=?1", [id])?;
        }
        tx.commit()?;
        self.locations.clear();
        for (id, space, location) in registered {
            self.locations
                .insert(space.root().to_path_buf(), location.clone());
            let repo = Repository::open(space.root())?;
            let saved = self.saved_head(id)?;
            let old_location = self
                .connection
                .query_row(
                    "SELECT slug,path FROM spaces WHERE id=?1",
                    [id.to_string()],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )
                .optional()?;
            let head = head(&repo)?;
            if head.is_none()
                || !matches!(self.state(id), Ok(IndexState::Committed { .. }))
                || saved != Some((INDEX_FORMAT, head.map(|oid| oid.to_string())))
                || external_state(&repo)?.0
                || old_location.as_ref() != Some(&location)
            {
                self.rebuild_space(&space)?;
            }
        }
        Ok(())
    }

    /// Open a database at an explicit location without discovering Spaces.
    ///
    /// Useful for isolated clients and tests. Call [`Self::sync_space`] before
    /// reading each Space. An incompatible schema is discarded transactionally.
    ///
    /// # Errors
    /// Returns [`Error::Index`] if the database cannot be opened, configured,
    /// or have its schema replaced; [`Error::Io`] for path resolution or OS
    /// entropy failures.
    pub fn open_path(path: &Path) -> Result<Self, Error> {
        let path = std::path::absolute(path)?;
        let mut cursor_secret = [0; 32];
        rand::rngs::SysRng
            .try_fill_bytes(&mut cursor_secret)
            .map_err(|error| {
                std::io::Error::other(format!("cannot obtain Cursor entropy: {error}"))
            })?;
        let mut connection = Connection::open(&path)?;
        crate::query::register_functions(&connection)?;
        connection.busy_timeout(Duration::from_secs(5))?;
        connection.pragma_update(None, "journal_mode", "WAL")?;
        // A future disposable schema may have different dependency ordering.
        // Disable enforcement only during schema replacement, before BEGIN.
        connection.pragma_update(None, "foreign_keys", false)?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version: u32 =
            transaction.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version != INDEX_FORMAT {
            let tables = transaction.prepare("SELECT name FROM sqlite_schema WHERE type='table' AND name NOT LIKE 'sqlite_%'")?
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for table in tables {
                let name = table.replace('"', "\"\"");
                transaction.execute_batch(&format!("DROP TABLE \"{name}\";"))?;
            }
            transaction.execute_batch(SCHEMA)?;
            transaction.pragma_update(None, "user_version", INDEX_FORMAT)?;
        }
        transaction.commit()?;
        connection.pragma_update(None, "foreign_keys", true)?;
        Ok(Self {
            connection,
            locations: BTreeMap::new(),
            factory: ReaderFactory {
                path,
                format: INDEX_FORMAT,
                cursor_secret: Arc::new(cursor_secret),
            },
        })
    }

    /// Synchronize one Space without ever creating a Commit.
    ///
    /// On failure the previous rows remain readable but the Space's
    /// `meta.head_oid` is cleared, so the next synchronization rebuilds.
    ///
    /// # Errors
    /// Returns [`Error::IndexParse`] for a managed file that cannot be
    /// projected, [`Error::Validation`] for an unsupported Space format or
    /// when HEAD moves on all three attempts, [`Error::Repository`] and
    /// [`Error::Io`] for Git and filesystem failures, and [`Error::Index`]
    /// for SQLite failures.
    pub fn sync_space(&mut self, space: &Space) -> Result<SyncReport, Error> {
        self.synchronize(space, false, &mut || {})
    }

    /// Force a full projection of one Space.
    ///
    /// # Errors
    /// As [`Self::sync_space`].
    pub fn rebuild_space(&mut self, space: &Space) -> Result<SyncReport, Error> {
        self.rebuild_space_with_hook(space, || {})
    }

    /// Force a rebuild with a callback after walking and before validating HEAD.
    ///
    /// The callback runs on every attempt; at most three attempts are made.
    ///
    /// # Errors
    /// As [`Self::sync_space`].
    #[doc(hidden)]
    pub fn rebuild_space_with_hook(
        &mut self,
        space: &Space,
        mut on_walked: impl FnMut(),
    ) -> Result<SyncReport, Error> {
        self.synchronize(space, true, &mut on_walked)
    }

    /// Reconcile after an index-agnostic Writer has published its result.
    ///
    /// Failure leaves the previous rows readable and invalidates the Space's
    /// metadata, so the next synchronization rebuilds. The caller still owns
    /// `write` and its published Commit identities.
    ///
    /// # Errors
    /// As [`Self::sync_space`].
    pub fn after_write<T>(
        &mut self,
        space: &Space,
        _write: &WriteResult<T>,
    ) -> Result<SyncReport, Error> {
        self.sync_space(space)
    }

    fn saved_head(&self, id: Ulid) -> Result<Option<(u32, Option<String>)>, Error> {
        saved_head(&self.connection, id)
    }

    fn synchronize(
        &mut self,
        space: &Space,
        force: bool,
        on_walked: &mut impl FnMut(),
    ) -> Result<SyncReport, Error> {
        let id = space_id(space)?;
        self.try_synchronize(space, id, force, on_walked)
            .inspect_err(|_| {
                // The failed transaction has rolled back, leaving rows that may
                // be stale relative to HEAD. If even this update fails, the
                // original error is the one worth reporting.
                let _ = self.connection.execute(
                    "UPDATE meta SET head_oid=NULL, state='stale' WHERE space_id=?1",
                    [id.to_string()],
                );
            })
    }

    fn try_synchronize(
        &mut self,
        space: &Space,
        id: Ulid,
        force: bool,
        on_walked: &mut impl FnMut(),
    ) -> Result<SyncReport, Error> {
        let repository = Repository::open(space.root())?;
        for _ in 0..3 {
            // IMMEDIATE serializes index writers before reading their metadata.
            // Core writers remain independent, so publication is checked again.
            let tx = self
                .connection
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            let captured = head(&repository)?;
            let (dirty, external_changes) = external_state(&repository)?;
            let saved = saved_head(&tx, id)?;
            let committed = matches!(state(&tx, id), Ok(IndexState::Committed { .. }));
            let same = captured.is_some()
                && committed
                && saved == Some((INDEX_FORMAT, captured.map(|oid| oid.to_string())));
            let mode = if !force && !dirty && same {
                SyncMode::NoOp
            } else if !force && !dirty && committed {
                incremental_mode(&repository, saved, captured)?
            } else {
                SyncMode::Rebuild
            };
            if mode == SyncMode::NoOp {
                if head(&repository)? != captured {
                    continue;
                }
                tx.commit()?;
                return Ok(SyncReport {
                    space_id: id,
                    mode,
                    dirty_worktree: false,
                    external_changes,
                    ignored: Vec::new(),
                });
            }
            let source = Source::capture(&repository, space, captured, dirty)?;
            project(
                &tx,
                &repository,
                space,
                &source,
                &mode,
                self.locations.get(space.root()),
            )?;
            // A dirty projection must not masquerade as committed HEAD after a
            // restart or after the external changes have been discarded.
            let indexed_head = if dirty {
                None
            } else {
                captured.map(|oid| oid.to_string())
            };
            tx.execute(
                "INSERT INTO meta(space_id, format, head_oid, state) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(space_id) DO UPDATE SET format=excluded.format, head_oid=excluded.head_oid, state=excluded.state",
                params![id.to_string(), INDEX_FORMAT, indexed_head, if dirty { "dirty" } else { "committed" }],
            )?;
            on_walked();
            if head(&repository)? != captured {
                continue;
            }
            let current_state = external_state(&repository)?;
            if current_state != (dirty, external_changes.clone())
                || ((dirty || captured.is_none())
                    && source != Source::capture(&repository, space, captured, dirty)?)
                || head(&repository)? != captured
            {
                continue;
            }
            tx.commit()?;
            return Ok(SyncReport {
                space_id: id,
                mode,
                dirty_worktree: dirty,
                external_changes,
                ignored: source.ignored,
            });
        }
        Err(Error::Validation("head moved during rebuild".into()))
    }

    /// Items in one Space-scoped List, ordered by sort key then Item ULID.
    ///
    /// # Errors
    /// Returns [`Error::Index`] for SQLite failures and [`Error::Validation`]
    /// for a row that does not hold a valid Item projection.
    pub fn items_in_list(&self, space: Ulid, list: Ulid) -> Result<Vec<IndexedItem>, Error> {
        read(&self.connection, |connection| {
            items_in_list(connection, space, list)
        })
    }

    /// One Space-scoped Item; cloned Spaces may share Item identities.
    ///
    /// # Errors
    /// As [`Self::items_in_list`].
    pub fn item(&self, space: Ulid, id: Ulid) -> Result<Option<IndexedItem>, Error> {
        read(&self.connection, |connection| item(connection, space, id))
    }

    /// List rows for one Space, ordered by repository-relative path.
    ///
    /// # Errors
    /// Returns [`Error::Index`] for SQLite failures.
    pub fn lists_in_space(&self, space: Ulid) -> Result<Vec<LogicalRow>, Error> {
        read(&self.connection, |connection| {
            lists_in_space(connection, space)
        })
    }

    /// Indexed Space rows, ordered by identity.
    ///
    /// # Errors
    /// Returns [`Error::Index`] for SQLite failures.
    pub fn spaces(&self) -> Result<Vec<LogicalRow>, Error> {
        read(&self.connection, spaces)
    }

    /// Context Entry rows including expired entries; callers apply their clock.
    ///
    /// # Errors
    /// Returns [`Error::Index`] for SQLite failures.
    pub fn context_entries(&self, space: Ulid) -> Result<Vec<LogicalRow>, Error> {
        read(&self.connection, |connection| {
            context_entries(connection, space)
        })
    }

    /// A deterministic dump of every logical column, including per-Space metadata.
    ///
    /// All tables are read from one snapshot, so a concurrent synchronization
    /// through another handle is seen entirely or not at all.
    ///
    /// # Errors
    /// Returns [`Error::Index`] for SQLite failures.
    pub fn logical_rows(&self) -> Result<LogicalSnapshot, Error> {
        read(&self.connection, logical_rows)
    }

    /// Index State for one Space, including dirty or stale projections.
    ///
    /// # Errors
    /// Returns [`Error::NotFound`] for an unindexed Space, [`Error::Index`]
    /// for SQLite failures, or [`Error::Validation`] for invalid metadata.
    pub fn state(&self, space: Ulid) -> Result<IndexState, Error> {
        read(&self.connection, |connection| state(connection, space))
    }

    #[cfg(test)]
    fn read<T>(&self, reads: impl FnOnce(&Connection) -> Result<T, Error>) -> Result<T, Error> {
        read(&self.connection, reads)
    }
}

impl IndexReader {
    pub(crate) fn read<T>(
        &self,
        reads: impl FnOnce(&Connection) -> Result<T, Error>,
    ) -> Result<T, Error> {
        read(&self.connection, reads)
    }

    /// Items in one Space-scoped List, ordered by sort key then Item ULID.
    ///
    /// # Errors
    /// Returns [`Error::Index`] for SQLite failures and [`Error::Validation`]
    /// for a row that does not hold a valid Item projection.
    pub fn items_in_list(&self, space: Ulid, list: Ulid) -> Result<Vec<IndexedItem>, Error> {
        read(&self.connection, |connection| {
            items_in_list(connection, space, list)
        })
    }

    /// One Space-scoped Item; cloned Spaces may share Item identities.
    ///
    /// # Errors
    /// As [`Self::items_in_list`].
    pub fn item(&self, space: Ulid, id: Ulid) -> Result<Option<IndexedItem>, Error> {
        read(&self.connection, |connection| item(connection, space, id))
    }

    /// List rows for one Space, ordered by repository-relative path.
    ///
    /// # Errors
    /// Returns [`Error::Index`] for SQLite failures.
    pub fn lists_in_space(&self, space: Ulid) -> Result<Vec<LogicalRow>, Error> {
        read(&self.connection, |connection| {
            lists_in_space(connection, space)
        })
    }

    /// Indexed Space rows, ordered by identity.
    ///
    /// # Errors
    /// Returns [`Error::Index`] for SQLite failures.
    pub fn spaces(&self) -> Result<Vec<LogicalRow>, Error> {
        read(&self.connection, spaces)
    }

    /// Context Entry rows including expired entries; callers apply their clock.
    ///
    /// # Errors
    /// Returns [`Error::Index`] for SQLite failures.
    pub fn context_entries(&self, space: Ulid) -> Result<Vec<LogicalRow>, Error> {
        read(&self.connection, |connection| {
            context_entries(connection, space)
        })
    }

    /// A deterministic dump of every logical column, including per-Space metadata.
    ///
    /// All tables are read from one snapshot, so a concurrent synchronization
    /// through another handle is seen entirely or not at all.
    ///
    /// # Errors
    /// Returns [`Error::Index`] for SQLite failures.
    pub fn logical_rows(&self) -> Result<LogicalSnapshot, Error> {
        read(&self.connection, logical_rows)
    }

    /// Index State for one Space, including dirty or stale projections.
    ///
    /// # Errors
    /// Returns [`Error::NotFound`] for an unindexed Space, [`Error::Index`]
    /// for SQLite failures, or [`Error::Validation`] for invalid metadata.
    pub fn state(&self, space: Ulid) -> Result<IndexState, Error> {
        read(&self.connection, |connection| state(connection, space))
    }

    /// Process-local Cursor sealing secret; never persist or log these bytes.
    #[doc(hidden)]
    pub fn cursor_secret(&self) -> &[u8; 32] {
        self.factory.cursor_secret()
    }
}

fn items_in_list(
    connection: &Connection,
    space: Ulid,
    list: Ulid,
) -> Result<Vec<IndexedItem>, Error> {
    item_rows(
        connection,
        "SELECT * FROM items WHERE space_id=?1 AND list_id=?2 ORDER BY sort,id",
        params![space.to_string(), list.to_string()],
    )
}

fn item(connection: &Connection, space: Ulid, id: Ulid) -> Result<Option<IndexedItem>, Error> {
    Ok(item_rows(
        connection,
        "SELECT * FROM items WHERE space_id=?1 AND id=?2",
        params![space.to_string(), id.to_string()],
    )?
    .pop())
}

pub(crate) fn item_rows(
    connection: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> Result<Vec<IndexedItem>, Error> {
    let rows = logical_query(connection, sql, params)?;
    rows.into_iter()
        .map(|row| {
            let text = |key: &str| {
                row.get(key)
                    .and_then(Value::as_str)
                    .ok_or_else(|| Error::Validation(format!("invalid indexed {key}")))
            };
            Ok(IndexedItem {
                id: text("id")?
                    .parse()
                    .map_err(|_| Error::Validation("invalid indexed Item id".into()))?,
                list_id: text("list_id")?
                    .parse()
                    .map_err(|_| Error::Validation("invalid indexed List id".into()))?,
                title: text("title")?.into(),
                done: row
                    .get("done")
                    .ok_or_else(|| Error::Validation("invalid indexed done".into()))?
                    .as_i64()
                    .map(|value| value != 0),
                sort: text("sort")?.into(),
                created: text("created")?.into(),
                created_instant: text("created_instant")?.into(),
                body: text("body")?.into(),
                fields_json: text("fields_json")?.into(),
                path: text("path")?.into(),
                blob_oid: Oid::parse(text("blob_oid")?)?,
            })
        })
        .collect()
}

fn lists_in_space(connection: &Connection, space: Ulid) -> Result<Vec<LogicalRow>, Error> {
    logical_query(
        connection,
        "SELECT * FROM lists WHERE space_id=?1 ORDER BY path,id",
        [space.to_string()],
    )
}

fn spaces(connection: &Connection) -> Result<Vec<LogicalRow>, Error> {
    logical_query(connection, "SELECT * FROM spaces ORDER BY id", [])
}

fn context_entries(connection: &Connection, space: Ulid) -> Result<Vec<LogicalRow>, Error> {
    logical_query(
        connection,
        "SELECT * FROM context_entries WHERE space_id=?1 ORDER BY key",
        [space.to_string()],
    )
}

fn logical_rows(connection: &Connection) -> Result<LogicalSnapshot, Error> {
    let mut tables = BTreeMap::new();
    for table in TABLES {
        let statement = connection.prepare(&format!("SELECT * FROM {table}"))?;
        let order = (1..=statement.column_count())
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join(",");
        drop(statement);
        tables.insert(
            table.into(),
            logical_query(
                connection,
                &format!("SELECT * FROM {table} ORDER BY {order}"),
                [],
            )?,
        );
    }
    Ok(LogicalSnapshot { tables })
}

fn read<T>(
    connection: &Connection,
    reads: impl FnOnce(&Connection) -> Result<T, Error>,
) -> Result<T, Error> {
    let transaction = connection.unchecked_transaction()?;
    let result = reads(&transaction);
    transaction.rollback()?;
    result
}

pub(crate) fn state(connection: &Connection, space: Ulid) -> Result<IndexState, Error> {
    let (state, head) = connection
        .query_row(
            "SELECT state,head_oid FROM meta WHERE space_id=?1",
            [space.to_string()],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
        )
        .optional()?
        .ok_or(Error::NotFound)?;
    match state.as_str() {
        "committed" => Ok(IndexState::Committed {
            head: head.as_deref().map(Oid::parse).transpose()?,
        }),
        "dirty" => Ok(IndexState::Dirty),
        "stale" => Ok(IndexState::Stale),
        _ => Err(Error::Validation("invalid Index State".into())),
    }
}

pub(crate) fn logical_query(
    connection: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> Result<Vec<LogicalRow>, Error> {
    let mut statement = connection.prepare(sql)?;
    let names: Vec<_> = statement.column_names().map(str::to_owned).collect();
    let rows = statement.query_map(params, |row| {
        names
            .iter()
            .enumerate()
            .map(|(index, name)| {
                let value = match row.get_ref(index)? {
                    rusqlite::types::ValueRef::Null => Value::Null,
                    rusqlite::types::ValueRef::Integer(value) => json!(value),
                    rusqlite::types::ValueRef::Real(value) => json!(value),
                    rusqlite::types::ValueRef::Text(value) => {
                        Value::String(String::from_utf8_lossy(value).into_owned())
                    }
                    rusqlite::types::ValueRef::Blob(_) => {
                        return Err(rusqlite::Error::InvalidColumnType(
                            index,
                            name.clone(),
                            rusqlite::types::Type::Blob,
                        ));
                    }
                };
                Ok((name.clone(), value))
            })
            .collect::<rusqlite::Result<LogicalRow>>()
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn saved_head(connection: &Connection, id: Ulid) -> Result<Option<(u32, Option<String>)>, Error> {
    Ok(connection
        .query_row(
            "SELECT format,head_oid FROM meta WHERE space_id=?1",
            [id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?)
}

fn space_id(space: &Space) -> Result<Ulid, Error> {
    space
        .id()
        .ok_or_else(|| Error::Validation("cannot index an unsupported Space format".into()))
}

fn head(repository: &Repository) -> Result<Option<git2::Oid>, Error> {
    match repository.head() {
        Ok(reference) => Ok(Some(reference.peel_to_commit()?.id())),
        Err(error)
            if matches!(
                error.code(),
                git2::ErrorCode::UnbornBranch | git2::ErrorCode::NotFound
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}

fn managed(path: &str) -> bool {
    is_managed_root(path.split('/').next().unwrap_or_default())
}

pub(crate) fn is_managed_root(name: &str) -> bool {
    ["_space.toml", "lists", "context"]
        .iter()
        .any(|root| name.eq_ignore_ascii_case(root))
}

fn external_state(repo: &Repository) -> Result<(bool, Vec<String>), Error> {
    let mut options = StatusOptions::new();
    options
        .include_untracked(true)
        .recurse_untracked_dirs(true)
        .include_ignored(true)
        .recurse_ignored_dirs(true)
        .update_index(false);
    let mut paths = BTreeSet::new();
    for entry in repo.statuses(Some(&mut options))?.iter() {
        let path = entry
            .path()
            .map_err(|_| Error::Validation("non-UTF-8 external path".into()))?;
        if !entry.status().intersects(Status::WT_NEW | Status::IGNORED) || managed(path) {
            paths.insert(path.to_owned());
            if let Some(old) = entry
                .head_to_index()
                .and_then(|delta| delta.old_file().path())
            {
                paths.insert(old.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    // Before the first Commit, the manifest bootstraps Space identity rather
    // than representing an edit to an existing tree.
    if paths.len() == 1 && paths.contains("_space.toml") && head(repo)?.is_none() {
        paths.clear();
    }
    Ok((
        !paths.is_empty() || repo.state() != git2::RepositoryState::Clean,
        paths.into_iter().collect(),
    ))
}

fn incremental_mode(
    repo: &Repository,
    saved: Option<(u32, Option<String>)>,
    current: Option<git2::Oid>,
) -> Result<SyncMode, Error> {
    if let (Some((INDEX_FORMAT, Some(previous))), Some(current)) = (saved, current)
        && let Ok(previous) = Oid::parse(&previous).and_then(|oid| oid.to_git())
        && repo.find_commit(previous).is_ok()
        && repo.graph_descendant_of(current, previous)?
    {
        let old = repo.find_commit(previous)?.tree()?;
        let new = repo.find_commit(current)?.tree()?;
        let diff = repo.diff_tree_to_tree(Some(&old), Some(&new), None)?;
        let mut paths = BTreeSet::new();
        for delta in diff.deltas() {
            for path in [delta.old_file().path(), delta.new_file().path()]
                .into_iter()
                .flatten()
            {
                let path = path
                    .to_str()
                    .ok_or_else(|| Error::Validation("non-UTF-8 tree path".into()))?;
                if managed(path) {
                    paths.insert(path.to_owned());
                }
            }
        }
        return Ok(SyncMode::Incremental {
            paths: paths.into_iter().collect(),
        });
    }
    Ok(SyncMode::Rebuild)
}

#[derive(Debug, PartialEq, Eq)]
enum Content {
    Committed(git2::Oid),
    Current(Vec<u8>),
}

#[derive(Debug, PartialEq, Eq)]
struct Source {
    files: BTreeMap<String, Content>,
    ignored: Vec<String>,
}

impl Source {
    fn capture(
        repo: &Repository,
        space: &Space,
        head: Option<git2::Oid>,
        dirty: bool,
    ) -> Result<Self, Error> {
        let mut files = BTreeMap::new();
        let mut ignored = Vec::new();
        if dirty {
            walk_current(space.root(), "", &mut files, &mut ignored)?;
            ignored.sort();
        } else if let Some(head) = head {
            walk_tree(repo, &repo.find_commit(head)?.tree()?, "", &mut files)?;
        } else {
            // An unborn tree has no content; only the Space identity is needed
            // to represent its empty projection before the first Commit.
            let path = crud::path(space.root(), "_space.toml")?;
            files.insert("_space.toml".into(), Content::Current(std::fs::read(path)?));
        }
        for path in files.keys() {
            validate_path(path).map_err(|source| parse_error(path, source))?;
        }
        Ok(Self { files, ignored })
    }

    fn read(&self, repo: &Repository, path: &str) -> Result<(String, String), Error> {
        let (bytes, oid) = match self.files.get(path).ok_or(Error::NotFound)? {
            Content::Committed(oid) => (repo.find_blob(*oid)?.content().to_vec(), *oid),
            Content::Current(bytes) => (
                bytes.clone(),
                git2::Oid::hash_object_ext(ObjectType::Blob, bytes, ObjectFormat::Sha256)?,
            ),
        };
        Ok((
            String::from_utf8(bytes).map_err(|_| Error::Validation("file must be UTF-8".into()))?,
            oid.to_string(),
        ))
    }
}

fn walk_tree(
    repo: &Repository,
    tree: &git2::Tree<'_>,
    prefix: &str,
    files: &mut BTreeMap<String, Content>,
) -> Result<(), Error> {
    for entry in tree {
        let name = entry
            .name()
            .map_err(|_| Error::Validation("non-UTF-8 tree path".into()))?;
        let path = format!("{prefix}{name}");
        if prefix.is_empty() && !is_managed_root(name) {
            continue;
        }
        if entry.kind() == Some(ObjectType::Tree) {
            walk_tree(
                repo,
                &repo.find_tree(entry.id())?,
                &format!("{path}/"),
                files,
            )?;
        } else {
            if entry.filemode() != 0o100_644 && entry.filemode() != 0o100_755 {
                return Err(parse_error(
                    &path,
                    Error::Validation("managed file must be a regular blob".into()),
                ));
            }
            files.insert(path, Content::Committed(entry.id()));
        }
    }
    Ok(())
}

fn walk_current(
    root: &Path,
    prefix: &str,
    files: &mut BTreeMap<String, Content>,
    ignored: &mut Vec<String>,
) -> Result<(), Error> {
    let directory = if prefix.is_empty() {
        root.to_path_buf()
    } else {
        crud::path(root, prefix.trim_end_matches('/'))?
    };
    for entry in std::fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| Error::Validation("non-UTF-8 worktree path".into()))?;
        if prefix.is_empty() && !is_managed_root(&name) {
            continue;
        }
        let relative = format!("{prefix}{name}");
        let path = crud::path(root, &relative)?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            walk_current(root, &format!("{relative}/"), files, ignored)?;
        } else if kind.is_file() {
            if validate_path(&relative).is_ok() {
                files.insert(relative, Content::Current(std::fs::read(path)?));
            } else {
                ignored.push(relative);
            }
        } else {
            return Err(parse_error(
                &relative,
                Error::Validation("managed file must be regular".into()),
            ));
        }
    }
    Ok(())
}

fn validate_path(path: &str) -> Result<(), Error> {
    match path.split('/').collect::<Vec<_>>().as_slice() {
        ["_space.toml"] => Ok(()),
        ["lists", slug, "_list.toml"] => crate::slug::validate(slug),
        ["lists", slug, "items", file] => {
            crate::slug::validate(slug)?;
            crud::item_filename_id(file).map(|_| ())
        }
        ["context", file] => crate::slug::validate(
            file.strip_suffix(".md")
                .ok_or_else(|| Error::Validation("invalid Context Entry filename".into()))?,
        ),
        _ => Err(Error::Validation("invalid managed index path".into())),
    }
}

fn parse_error(path: &str, source: Error) -> Error {
    Error::IndexParse {
        path: path.into(),
        source: Box::new(source),
    }
}

fn with_file<T>(
    source: &Source,
    repo: &Repository,
    path: &str,
    parse: impl FnOnce(&str, &str) -> Result<T, Error>,
) -> Result<T, Error> {
    source
        .read(repo, path)
        .and_then(|(text, oid)| parse(&text, &oid))
        .map_err(|error| parse_error(path, error))
}

const DELETE_LIST: &str = "DELETE FROM lists WHERE space_id=?1 AND path=?2";
const DELETE_ITEM: &str = "DELETE FROM items WHERE space_id=?1 AND id=?2 AND path=?3";
const DELETE_CONTEXT: &str = "DELETE FROM context_entries WHERE space_id=?1 AND key=?2 AND path=?3";

/// The identity a managed path's rows are keyed by.
enum ManagedPath<'a> {
    Space,
    List,
    Item(Ulid),
    Context(&'a str),
}

impl<'a> ManagedPath<'a> {
    fn classify(path: &'a str) -> Option<Self> {
        match path.split('/').collect::<Vec<_>>().as_slice() {
            ["_space.toml"] => Some(Self::Space),
            ["lists", _, "_list.toml"] => Some(Self::List),
            ["lists", _, "items", file] => crud::item_filename_id(file).ok().map(Self::Item),
            ["context", file] => file.strip_suffix(".md").map(Self::Context),
            _ => None,
        }
    }
}

fn project(
    tx: &Transaction<'_>,
    repo: &Repository,
    space: &Space,
    source: &Source,
    mode: &SyncMode,
    location: Option<&(String, String)>,
) -> Result<(), Error> {
    let id = space_id(space)?.to_string();
    let rebuild = matches!(mode, SyncMode::Rebuild);
    let changed = match mode {
        SyncMode::Incremental { paths } => paths.clone(),
        _ => source.files.keys().cloned().collect(),
    };
    if rebuild {
        tx.execute("DELETE FROM spaces WHERE id=?1", [&id])?;
    }
    if rebuild || changed.iter().any(|path| path == "_space.toml") {
        project_space(tx, repo, space, source, location)?;
    }
    let schemas: BTreeSet<_> = changed
        .iter()
        .filter_map(|path| path.strip_suffix("/_list.toml").map(str::to_owned))
        .collect();
    // Remove every old location first: a move can reuse an Item or List ULID.
    // Each delete is keyed by an indexed identity; the fixed schema has no
    // index on `path` alone, so deleting by path would scan the Space.
    for path in &changed {
        match ManagedPath::classify(path) {
            Some(ManagedPath::List) => tx.prepare_cached(DELETE_LIST)?.execute(params![id, path]),
            Some(ManagedPath::Item(item)) => {
                tx.prepare_cached(DELETE_ITEM)?
                    .execute(params![id, item.to_string(), path])
            }
            Some(ManagedPath::Context(key)) => tx
                .prepare_cached(DELETE_CONTEXT)?
                .execute(params![id, key, path]),
            // `_space.toml` is upserted; an invalid path never had rows.
            Some(ManagedPath::Space) | None => Ok(0),
        }?;
    }
    for prefix in &schemas {
        let path = format!("{prefix}/_list.toml");
        if source.files.contains_key(&path) {
            project_list(tx, repo, source, &id, &path)?;
        }
    }
    let mut items: BTreeSet<_> = changed
        .iter()
        .filter(|path| path.starts_with("lists/") && path.strip_suffix(".md").is_some())
        .cloned()
        .collect();
    for prefix in schemas {
        let prefix = format!("{prefix}/items/");
        items.extend(
            source
                .files
                .keys()
                .filter(|path| path.starts_with(&prefix))
                .cloned(),
        );
    }
    let mut manifests = BTreeMap::new();
    for path in items {
        if source.files.contains_key(&path) {
            let prefix = path
                .split("/items/")
                .next()
                .ok_or_else(|| Error::Validation("invalid Item path".into()))?;
            let manifest_path = format!("{prefix}/_list.toml");
            if !manifests.contains_key(&manifest_path) {
                let manifest = with_file(source, repo, &manifest_path, |text, _| {
                    ListManifest::parse(text)
                })?;
                manifests.insert(manifest_path.clone(), manifest);
            }
            let manifest = manifests.get(&manifest_path).ok_or_else(|| {
                Error::Validation(format!("missing List manifest {manifest_path}"))
            })?;
            project_item(tx, repo, source, &id, &path, manifest)?;
        }
    }
    for path in changed
        .iter()
        .filter(|path| path.starts_with("context/") && source.files.contains_key(*path))
    {
        project_context(tx, repo, source, &id, path)?;
    }
    Ok(())
}

fn project_space(
    tx: &Transaction<'_>,
    repo: &Repository,
    space: &Space,
    source: &Source,
    location: Option<&(String, String)>,
) -> Result<(), Error> {
    with_file(source, repo, "_space.toml", |text, _| {
        let manifest = SpaceManifest::parse(text)?;
        if space.id() != Some(manifest.id) {
            return Err(Error::Validation(
                "Space identity changed; reopen the Space".into(),
            ));
        }
        let slug = space
            .root()
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| Error::Validation("space directory is not UTF-8".into()))?;
        let (slug, path) =
            location.map_or((slug, slug), |(slug, path)| (slug.as_str(), path.as_str()));
        tx.execute("INSERT INTO spaces(id,name,slug,path,icon,color,confirm_deletes) VALUES (?1,?2,?3,?4,?5,?6,?7)
            ON CONFLICT(id) DO UPDATE SET name=excluded.name,slug=excluded.slug,path=excluded.path,icon=excluded.icon,color=excluded.color,confirm_deletes=excluded.confirm_deletes",
            params![manifest.id.to_string(), manifest.name, slug, path, manifest.icon, manifest.color, manifest.confirm_deletes])?;
        Ok(())
    })
}

fn enum_text(value: impl serde::Serialize) -> Result<String, Error> {
    serde_json::to_value(value)?
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| Error::Validation("index type must serialize as text".into()))
}

fn project_list(
    tx: &Transaction<'_>,
    repo: &Repository,
    source: &Source,
    space: &str,
    path: &str,
) -> Result<(), Error> {
    with_file(source, repo, path, |text, _| {
        let manifest = ListManifest::parse(text)?;
        let id = manifest.id.to_string();
        tx.execute(
            "INSERT INTO lists(space_id,id,name,kind,path,completable) VALUES (?1,?2,?3,?4,?5,?6)",
            params![
                space,
                id,
                manifest.name,
                enum_text(manifest.kind)?,
                path,
                manifest.is_completable()
            ],
        )?;
        let mut statement = tx.prepare_cached("INSERT INTO fields(space_id,list_id,key,name,type,options_json,sort,secret) VALUES (?1,?2,?3,?4,?5,?6,?7,?8)")?;
        for field in &manifest.fields {
            let options = field
                .options
                .as_ref()
                .map_or_else(|| Ok("{}".to_owned()), serde_json::to_string)?;
            statement.execute(params![
                space,
                id,
                field.key,
                field.name,
                enum_text(field.field_type)?,
                options,
                field.sort,
                field.secret
            ])?;
        }
        Ok(())
    })
}

fn project_item(
    tx: &Transaction<'_>,
    repo: &Repository,
    source: &Source,
    space: &str,
    path: &str,
    list: &ListManifest,
) -> Result<(), Error> {
    with_file(source, repo, path, |text, oid| {
        let item = ItemDocument::parse(text, list)?;
        let filename = path.rsplit('/').next().ok_or(Error::NotFound)?;
        if item.id != crud::item_filename_id(filename)? {
            return Err(Error::Validation(
                "Item ULID does not match filename".into(),
            ));
        }
        let id = item.id.to_string();
        let mut fields = BTreeMap::new();
        if let Some(parent) = item.parent {
            fields.insert("parent".to_owned(), json!(parent.to_string()));
        }
        for field in &list.fields {
            if field.secret {
                fields.insert(
                    field.key.clone(),
                    json!({"present": item.fields.contains_key(&field.key)}),
                );
            } else if let Some(value) = item.fields.get(&field.key) {
                fields.insert(field.key.clone(), field_json(value));
            }
        }
        // Deleting the prior path is handled before insertion. An identity at
        // another unchanged path is corruption, not an upsert to overwrite.
        tx.prepare_cached("INSERT INTO items(id,space_id,list_id,title,done,sort,created,created_instant,body,fields_json,path,blob_oid) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)")?
            .execute(params![id, space, list.id.to_string(), item.title, item.done, item.sort, item.created, crate::document::normalize_created(&item.created)?, item.body, serde_json::to_string(&fields)?, path, oid])?;
        let mut statement = tx.prepare_cached("INSERT INTO item_fields(space_id,item_id,key,kind,text_value,num_value,date_value,bool_value) VALUES (?1,?2,?3,?4,?5,?6,?7,?8)")?;
        for field in &list.fields {
            let value = item.fields.get(&field.key);
            let (kind, text, num, date, boolean) = if field.secret {
                ("secret".into(), None, None, None, Some(value.is_some()))
            } else if let Some(value) = value {
                let json = field_json(value);
                let (text, num, date, boolean) = match value {
                    FieldValue::Number(n) | FieldValue::Rating(n) => (None, n.as_f64(), None, None),
                    FieldValue::Date(value) => (None, None, Some(value.clone()), None),
                    FieldValue::Checkbox(value) => (None, None, None, Some(*value)),
                    _ => (
                        Some(
                            json.as_str()
                                .map_or_else(|| json.to_string(), str::to_owned),
                        ),
                        None,
                        None,
                        None,
                    ),
                };
                (enum_text(field.field_type)?, text, num, date, boolean)
            } else {
                continue;
            };
            statement.execute(params![
                space, id, field.key, kind, text, num, date, boolean
            ])?;
        }
        Ok(())
    })
}

fn field_json(value: &FieldValue) -> Value {
    match value {
        FieldValue::Text(v) | FieldValue::Select(v) | FieldValue::Date(v) | FieldValue::Url(v) => {
            json!(v)
        }
        FieldValue::Number(v) | FieldValue::Rating(v) => json!(v),
        FieldValue::Checkbox(v) => json!(v),
        FieldValue::Multiselect(v) => json!(v),
        FieldValue::Relation(v) => json!(v.iter().map(ToString::to_string).collect::<Vec<_>>()),
        FieldValue::SecretEnvelope(_) => json!({"present":true}),
    }
}

fn project_context(
    tx: &Transaction<'_>,
    repo: &Repository,
    source: &Source,
    space: &str,
    path: &str,
) -> Result<(), Error> {
    with_file(source, repo, path, |text, oid| {
        let key = path
            .strip_prefix("context/")
            .and_then(|v| v.strip_suffix(".md"))
            .ok_or_else(|| Error::Validation("invalid Context Entry path".into()))?;
        let entry = ContextEntryDocument::parse(key, text)?;
        tx.prepare_cached("INSERT INTO context_entries(space_id,key,author,updated,expires,body,path,blob_oid) VALUES (?1,?2,?3,?4,?5,?6,?7,?8)")?
            .execute(params![space, key, entry.author, entry.updated, entry.expires, entry.body, path, oid])?;
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn plan(connection: &Connection, sql: &str, values: &[&str]) -> rusqlite::Result<Vec<String>> {
        connection
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?
            .query_map(rusqlite::params_from_iter(values), |row| row.get(3))?
            .collect()
    }

    #[test]
    fn incremental_deletes_use_identity_keys() -> TestResult {
        let dir = tempfile::tempdir()?;
        let index = Index::open_path(&dir.path().join("index.sqlite"))?;
        for (sql, values, key) in [
            (DELETE_ITEM, &["s", "i", "p"][..], "(space_id=? AND id=?)"),
            (
                DELETE_CONTEXT,
                &["s", "k", "p"][..],
                "(space_id=? AND key=?)",
            ),
            (DELETE_LIST, &["s", "p"][..], "(space_id=? AND path=?)"),
        ] {
            let details = plan(&index.connection, sql, values)?;
            assert!(
                details.iter().any(|detail| detail.contains(key)),
                "{sql}: {details:?}"
            );
            assert!(
                !details.iter().any(|detail| detail.starts_with("SCAN")),
                "{sql}: {details:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn reads_share_one_snapshot() -> TestResult {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("index.sqlite");
        let index = Index::open_path(&path)?;
        let other = Connection::open(&path)?;
        let count = |connection: &Connection| {
            connection.query_row("SELECT count(*) FROM spaces", [], |row| {
                row.get::<_, i64>(0)
            })
        };
        let (before, after) = index.read(|connection| {
            assert!(!connection.is_autocommit());
            let before = count(connection)?;
            other.execute(
                "INSERT INTO spaces(id,name,slug,path,icon,color,confirm_deletes)
                 VALUES ('s','n','s','s','i','c',0)",
                [],
            )?;
            Ok((before, count(connection)?))
        })?;
        assert_eq!((before, after), (0, 0));
        assert_eq!(index.spaces()?.len(), 1);
        Ok(())
    }

    #[test]
    fn cursor_secret_is_shared_and_debug_is_redacted() -> TestResult {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("index.sqlite");
        let index = Index::open_path(&path)?;
        let factory = index.reader_factory();
        let clone = factory.clone();
        let reader = factory.open()?;
        assert!(std::ptr::eq(factory.cursor_secret(), clone.cursor_secret()));
        assert!(std::ptr::eq(
            factory.cursor_secret(),
            reader.cursor_secret()
        ));
        for debug in [
            format!("{index:?}"),
            format!("{factory:?}"),
            format!("{reader:?}"),
        ] {
            assert!(debug.contains("[redacted]"));
        }
        let other = Index::open_path(&path)?;
        let different = factory.cursor_secret() != other.reader_factory().cursor_secret();
        assert!(different, "independent opens must not reuse Cursor entropy");
        assert!(serde_json::from_str::<IndexState>(r#"{"Committed":{"head":"invalid"}}"#).is_err());
        Ok(())
    }
}
