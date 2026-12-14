//! Agents, Agent Tokens, Grants, Paused, and Audit Events for one Profile.
//!
//! [`Agents`] owns `<state>/grants.db`, a separate file from the disposable
//! index so an index rebuild can never touch a Grant. It holds one SQLite
//! connection behind a mutex (WAL, foreign keys on, five second busy
//! timeout) and migrates the schema by `PRAGMA user_version`.
//!
//! An Agent Token is `mrl_<token_id>_<secret>` ([`IssuedToken`]); only the
//! argon2id PHC string of the secret is stored. [`authenticate`] parses the
//! token, consults the in-memory verification cache keyed by the SHA-256 of
//! the presented token, and on a miss selects the single `tokens` row by id
//! and runs exactly one argon2id verification. Cache entries live ten minutes
//! from insertion and are dropped for an Agent on [`Agents::revoke`] and
//! [`Agents::set_grants`], and for everyone on [`Agents::set_paused`]`(true)`
//! and [`Agents::clear_cache`].
//! Grant changes leave an in-flight session snapshot unchanged until its next
//! authenticate; `ensure_live` rechecks only revocation and Paused.
//! Agent-initiated pairing ([`Agents::pair_request`] through
//! [`Agents::pair_complete`]) lives in the `pairing` submodule.
//!
//! Every mutating method that changes who may do what ([`Agents::create`],
//! [`Agents::revoke`], [`Agents::set_grants`], [`Agents::set_paused`]) takes
//! a human [`Actor`] and refuses an Agent with [`Error::Permission`] before
//! touching the database.
//!
//! # Audit Events
//!
//! The `audit` table is a ring of the newest 10,000 rows. Every denial
//! (`401`, `403`, `429`, `PAUSED`, `FORBIDDEN_SPACE`, and the other tool
//! codes) coalesces into one row per code, Agent (or unknown), and UTC
//! minute, carrying a `count`, so a flood of denials cannot push the
//! security actions below out of the ring. Security actions written by this
//! module use these codes, never coalesced:
//!
//! | Code | Meaning |
//! |---|---|
//! | `AGENT_CREATED` | A human created an Agent and issued its Agent Token |
//! | `AGENT_REVOKED` | A human revoked an Agent and its Agent Token |
//! | `GRANTS_CHANGED` | A human replaced an Agent's Grants |
//! | `PAUSE_ON` | A human Paused the Profile |
//! | `PAUSE_OFF` | A human resumed the Profile |
//! | `PAIRING_APPROVED` | A human approved a Pairing Request |
//! | `PAIRING_DENIED` | A human denied Pairing Requests (`count` for Deny all) |
//! | `PAIRING_LOCKED` | Five wrong Pairing Codes locked a request |
//!
//! No Audit Event holds an Agent Token, a token id, a Pairing Code, or Item
//! content; `tool` is one of the 18 MCP tool names or `other`.

mod pairing;
mod schema;
mod token;

pub use pairing::{
    PAIRING_ATTEMPTS, PAIRING_INTERVAL, PAIRING_TTL, PENDING_MAX, PairingCode,
    PairingRequestSummary, PairingState, PairingTicket,
};

use std::{
    collections::{HashMap, HashSet},
    fmt,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension as _, Transaction, params};
use subtle::ConstantTimeEq as _;
use ulid::Ulid;
use zeroize::Zeroizing;

use crate::{
    Actor, ActorId, ActorKind, Error, Grant, GrantLevel, RuleLevel, profile::Profile, space,
};

/// File name of the Grants database inside the Profile state directory.
pub const GRANTS_DB: &str = "grants.db";
/// Hard lifetime of a verification cache entry, counted from insertion.
pub const CACHE_TTL: Duration = Duration::from_mins(10);
/// Rows kept in the `audit` ring.
pub const AUDIT_RING: i64 = 10_000;
/// Most Audit Events [`Agents::audit_recent`] returns.
pub const AUDIT_RECENT_MAX: usize = 100;
/// The 18 MCP tool names an Audit Event may carry; anything else is `other`.
pub const TOOLS: [&str; 18] = [
    "pair_request",
    "pair_complete",
    "whoami",
    "get_onboarding",
    "list_spaces",
    "list_lists",
    "get_list",
    "get_item",
    "query_items",
    "add_items",
    "update_items",
    "delete_items",
    "create_list",
    "get_digest",
    "context_get",
    "context_set",
    "context_list",
    "context_delete",
];
const MODULE_CODES: [&str; 8] = [
    "AGENT_CREATED",
    "AGENT_REVOKED",
    "GRANTS_CHANGED",
    "PAUSE_ON",
    "PAUSE_OFF",
    "PAIRING_APPROVED",
    "PAIRING_DENIED",
    "PAIRING_LOCKED",
];
const LAST_USED_GRANULARITY: jiff::SignedDuration = jiff::SignedDuration::from_mins(1);
const NAME_MAX: usize = 64;
const CLIENT_HINT_MAX: usize = 128;

type TimeSource = Box<dyn Fn() -> Instant + Send + Sync>;
type WallSource = Box<dyn Fn() -> Timestamp + Send + Sync>;

/// The Agents store of one Profile; open it once and share it.
pub struct Agents {
    connection: Mutex<Connection>,
    cache: Mutex<Cache>,
    data: PathBuf,
    now: TimeSource,
    wall: WallSource,
    #[cfg(feature = "test-seams")]
    cold_verification_hook: Option<Box<dyn Fn() + Send + Sync>>,
    #[cfg(feature = "test-seams")]
    completion_hook: Option<Box<dyn Fn() + Send + Sync>>,
    revoke_hook: Mutex<Option<RevokeHook>>,
    lookups: AtomicU64,
    verifications: AtomicU64,
    cache_hits: AtomicU64,
}

type RevokeHook = Box<dyn Fn(Ulid) + Send + Sync>;

impl fmt::Debug for Agents {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Agents")
            .field("data", &self.data)
            .finish_non_exhaustive()
    }
}

#[derive(Default)]
struct Cache {
    entries: HashMap<[u8; 32], CacheEntry>,
    // Bumped by every invalidation, so a cold verification that started
    // before a revoke, Grant change, or pause cannot repopulate the cache
    // with the session it built from the older rows.
    epoch: u64,
}

struct CacheEntry {
    session: Arc<AgentSession>,
    inserted: Instant,
}

/// An authenticated Agent: its Actor, token id, and Grants.
///
/// Only [`authenticate`] and [`Agents::pair_complete`] construct one.
/// `Debug` omits the token id, which
/// is a rate-limit and connection key that is never logged.
pub struct AgentSession {
    actor: Actor,
    instance: Option<String>,
    token_id: String,
    grants: Vec<Grant>,
    issued: Instant,
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Agents>();
    assert_send_sync::<AgentSession>();
};

impl AgentSession {
    /// `Actor::Agent { id, name }` for attribution and Grant binding.
    pub const fn actor(&self) -> &Actor {
        &self.actor
    }

    /// The Agent ULID.
    pub fn agent_id(&self) -> Ulid {
        self.actor.identity().ulid()
    }

    /// The Agent's instance label, if it gave one when pairing.
    pub fn instance(&self) -> Option<&str> {
        self.instance.as_deref()
    }

    /// Rate-limit and connection key; not secret, but never logged or audited.
    pub fn token_id(&self) -> &str {
        &self.token_id
    }

    /// Space-level Grants with the ADR 0004 default rules.
    pub fn grants(&self) -> &[Grant] {
        &self.grants
    }

    /// The Grant for one Space, if the Agent holds one.
    pub fn grant_for(&self, space: Ulid) -> Option<&Grant> {
        self.grants.iter().find(|grant| grant.space_id() == space)
    }

    /// When this session was verified, by the store's time source.
    pub const fn issued(&self) -> Instant {
        self.issued
    }
}

impl fmt::Debug for AgentSession {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AgentSession")
            .field("actor", &self.actor)
            .field("grants", &self.grants)
            .finish_non_exhaustive()
    }
}

/// Name and client details of a new Agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentInput {
    /// Product name, for example "Claude Code"; 1 to 64 printable characters.
    pub name: String,
    /// Optional instance label, for example "laptop"; 1 to 64 printable characters.
    pub instance: Option<String>,
    /// Optional client description; at most 128 printable characters.
    pub client_hint: Option<String>,
}

/// One Space-level Grant choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GrantChoice {
    /// The granted Space.
    pub space_id: Ulid,
    /// Read, Propose, or Write.
    pub level: GrantLevel,
}

/// A newly issued Agent Token, shown once.
///
/// The token is zeroized on drop; `Debug` prints `IssuedToken(******)`.
pub struct IssuedToken {
    /// The Agent the token belongs to.
    pub agent_id: Ulid,
    token: Zeroizing<String>,
}

impl IssuedToken {
    /// The raw Agent Token, for the one display or reply that carries it.
    pub fn expose(&self) -> &str {
        &self.token
    }
}

impl fmt::Debug for IssuedToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("IssuedToken(******)")
    }
}

/// An Agent as listed for the human, revoked Agents included.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentSummary {
    /// Agent ULID.
    pub id: Ulid,
    /// Product name.
    pub name: String,
    /// Instance label.
    pub instance: Option<String>,
    /// Client description.
    pub client_hint: Option<String>,
    /// When the Agent was created.
    pub created: Timestamp,
    /// Last successful cold verification, written at most once a minute.
    pub last_used: Option<Timestamp>,
    /// When the Agent was revoked; `None` while live.
    pub revoked_at: Option<Timestamp>,
    /// Space-level Grants, ordered by Space id.
    pub grants: Vec<GrantChoice>,
}

/// A recorded denial or security action involving an Agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditEvent {
    /// When it happened; coalescing uses its UTC minute.
    pub at: Timestamp,
    /// The Agent, or `None` when unknown (for example a bad token).
    pub agent: Option<Ulid>,
    /// One of [`TOOLS`] or `other`; anything else is stored as `other`.
    pub tool: Option<String>,
    /// Short uppercase code such as `401` or `FORBIDDEN_SPACE`.
    pub code: String,
    /// The Space involved, if any.
    pub space: Option<Ulid>,
    /// A repository-relative path, only when the Agent had Read on it.
    /// The caller must check that the Agent's Grant gives at least Read on
    /// this path; T6's dispatcher owns that disclosure check, which core
    /// cannot verify here.
    pub path: Option<String>,
    /// Coalesced repeats; at least one.
    pub count: u32,
}

impl AuditEvent {
    /// An event with `code` at the current time and every other field empty.
    pub fn now(code: impl Into<String>) -> Self {
        Self {
            at: Timestamp::now(),
            agent: None,
            tool: None,
            code: code.into(),
            space: None,
            path: None,
            count: 1,
        }
    }
}

/// Open or create the Profile's `grants.db`.
///
/// Creates the state directory (mode 0700 on Unix, tightened if it already
/// exists) and the database file
/// (mode 0600 on Unix, before SQLite opens it, so the `-wal` and `-shm` files
/// SQLite derives from it are 0600 too). Windows inherits the user-profile DACL.
///
/// Records the owning Profile ULID and refuses a database owned by another
/// Profile. A later swap of `mrlstr.toml` under the same basename is out of scope.
///
/// # Errors
/// Returns filesystem errors, [`Error::Format`] for a newer schema,
/// [`Error::Index`] for SQLite failures, and [`Error::Validation`] if the
/// database belongs to another Profile.
pub fn open(profile: &Profile) -> Result<Agents, Error> {
    let state = &profile.paths().state;
    crate::profile::create_private_dir(state)?;
    let path = state.join(GRANTS_DB);
    create_private_file(&path)?;
    let mut connection = Connection::open(&path)?;
    connection.busy_timeout(Duration::from_secs(5))?;
    connection.pragma_update(None, "journal_mode", "WAL")?;
    connection.pragma_update(None, "foreign_keys", true)?;
    schema::migrate(&mut connection)?;
    {
        let transaction =
            connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let owner: Option<String> = transaction
            .query_row(
                "SELECT value FROM settings WHERE key = 'profile_id'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        let profile_id = profile.manifest().id.to_string();
        match owner {
            Some(owner) if owner != profile_id => {
                return Err(Error::Validation(
                    "grants database belongs to another Profile".into(),
                ));
            }
            None => {
                transaction.execute(
                    "INSERT INTO settings (key, value) VALUES ('profile_id', ?1)",
                    [profile_id],
                )?;
            }
            Some(_) => {}
        }
        transaction.commit()?;
    }
    Ok(Agents {
        connection: Mutex::new(connection),
        cache: Mutex::new(Cache::default()),
        data: profile.paths().data.clone(),
        now: Box::new(Instant::now),
        wall: Box::new(Timestamp::now),
        #[cfg(feature = "test-seams")]
        cold_verification_hook: None,
        #[cfg(feature = "test-seams")]
        completion_hook: None,
        revoke_hook: Mutex::new(None),
        lookups: AtomicU64::new(0),
        verifications: AtomicU64::new(0),
        cache_hits: AtomicU64::new(0),
    })
}

/// Open an existing `grants.db` read-only, for a window that does not serve
/// Agents. Nothing is created, migrated, or written: a missing database is
/// [`Error::NotFound`], a newer schema is [`Error::Format`], and every
/// mutating method fails with a SQLite read-only error.
///
/// # Errors
/// [`Error::NotFound`] without a database, [`Error::Format`] for a newer
/// schema, [`Error::Validation`] if it belongs to another Profile, and
/// [`Error::Index`] for SQLite failures.
pub fn open_read_only(profile: &Profile) -> Result<Agents, Error> {
    let path = profile.paths().state.join(GRANTS_DB);
    if !path.is_file() {
        return Err(Error::NotFound);
    }
    let connection = Connection::open_with_flags(
        &path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    connection.busy_timeout(Duration::from_secs(5))?;
    schema::check_version(&connection)?;
    let owner: Option<String> = connection
        .query_row(
            "SELECT value FROM settings WHERE key = 'profile_id'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if owner.is_some_and(|owner| owner != profile.manifest().id.to_string()) {
        return Err(Error::Validation(
            "grants database belongs to another Profile".into(),
        ));
    }
    Ok(Agents {
        connection: Mutex::new(connection),
        cache: Mutex::new(Cache::default()),
        data: profile.paths().data.clone(),
        now: Box::new(Instant::now),
        wall: Box::new(Timestamp::now),
        #[cfg(feature = "test-seams")]
        cold_verification_hook: None,
        #[cfg(feature = "test-seams")]
        completion_hook: None,
        revoke_hook: Mutex::new(None),
        lookups: AtomicU64::new(0),
        verifications: AtomicU64::new(0),
        cache_hits: AtomicU64::new(0),
    })
}
fn create_private_file(path: &Path) -> Result<(), Error> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(false);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)?;
    Ok(())
}

/// Verify a presented Agent Token and return its session.
///
/// The token is taken exactly as presented (nothing is trimmed). A malformed,
/// unknown, or revoked token, or a wrong secret, is [`Error::NotPaired`]; a
/// malformed one is refused before any lookup. A cache hit returns the cached
/// session without touching the database or argon2id. A miss selects one row
/// by token id and runs exactly one argon2id verification. Nothing is logged.
///
/// # Errors
/// [`Error::NotPaired`] as above, and [`Error::Index`] for SQLite failures.
pub fn authenticate(agents: &Agents, presented: &str) -> Result<Arc<AgentSession>, Error> {
    let parsed = token::parse(presented).ok_or(Error::NotPaired)?;
    let digest = token::digest(presented);
    let epoch = {
        let mut cache = agents.cache();
        if let Some(session) = agents.cached(&mut cache, &digest, parsed.id) {
            agents.cache_hits.fetch_add(1, Ordering::Relaxed);
            return Ok(session);
        }
        cache.epoch
    };
    agents.lookups.fetch_add(1, Ordering::Relaxed);
    let row = {
        let connection = agents.connection();
        // Both revoked_at columns are required: revoke sets them together,
        // but a row written by an older build or by hand must not let a
        // revoked Agent's token, or a revoked token of a live Agent, pass.
        connection
            .query_row(
                "SELECT t.secret_hash, a.id, a.name, a.instance
                 FROM tokens t JOIN agents a ON a.id = t.agent_id
                 WHERE t.id = ?1 AND t.revoked_at IS NULL AND a.revoked_at IS NULL",
                [parsed.id],
                |row| {
                    Ok(TokenRow {
                        secret_hash: Zeroizing::new(row.get(0)?),
                        agent_id: row.get(1)?,
                        name: row.get(2)?,
                        instance: row.get(3)?,
                    })
                },
            )
            .optional()?
    };
    let row = row.ok_or(Error::NotPaired)?;
    agents.verifications.fetch_add(1, Ordering::Relaxed);
    if !token::verify(parsed.secret, &row.secret_hash) {
        return Err(Error::NotPaired);
    }
    let agent_id = parse_ulid(&row.agent_id)?;
    let session = {
        let connection = agents.connection();
        let grants = grants_of(&connection, agent_id)?;
        // Activity metadata is best-effort and must not reject a verified token.
        let _ = touch_last_used(&connection, parsed.id);
        Arc::new(AgentSession {
            actor: Actor::Agent {
                id: agent_id,
                name: row.name,
            },
            instance: row.instance,
            token_id: parsed.id.to_owned(),
            grants: grants
                .into_iter()
                .map(|choice| {
                    Grant::default_rules(
                        choice.space_id,
                        ActorId::new(ActorKind::Agent, agent_id),
                        choice.level,
                    )
                })
                .collect(),
            issued: (agents.now)(),
        })
    };
    #[cfg(feature = "test-seams")]
    if let Some(hook) = &agents.cold_verification_hook {
        hook();
    }
    let mut cache = agents.cache();
    if cache.epoch == epoch {
        let now = (agents.now)();
        cache
            .entries
            .retain(|_, entry| now.saturating_duration_since(entry.inserted) < CACHE_TTL);
        cache.entries.insert(
            digest,
            CacheEntry {
                session: Arc::clone(&session),
                inserted: now,
            },
        );
    }
    Ok(session)
}

/// The cached session for a presented token, or `None` on a miss.
///
/// Touches neither the database nor argon2id, so a caller can tell a warm
/// bearer from a cold one before spending pre-auth budget on it. A hit is
/// subject to the same constant-time digest comparison, token-id binding,
/// and ten-minute TTL as [`authenticate`].
pub fn authenticate_cached(agents: &Agents, presented: &str) -> Option<Arc<AgentSession>> {
    let parsed = token::parse(presented)?;
    let digest = token::digest(presented);
    let mut cache = agents.cache();
    let session = agents.cached(&mut cache, &digest, parsed.id)?;
    agents.cache_hits.fetch_add(1, Ordering::Relaxed);
    Some(session)
}

struct TokenRow {
    secret_hash: Zeroizing<String>,
    agent_id: String,
    name: String,
    instance: Option<String>,
}

fn touch_last_used(connection: &Connection, id: &str) -> Result<(), Error> {
    let now = Timestamp::now();
    let cutoff = now
        .checked_sub(LAST_USED_GRANULARITY)
        .map_err(|error| Error::Io(std::io::Error::other(error)))?;
    // Fixed-width UTC fractions preserve chronological order in SQLite TEXT comparisons.
    connection.execute(
        "UPDATE tokens SET last_used = ?1 WHERE id = ?2
         AND (last_used IS NULL OR last_used < ?3)",
        params![format!("{now:.9}"), id, format!("{cutoff:.9}")],
    )?;
    Ok(())
}

impl Agents {
    /// Run a test hook after a cold Grants snapshot, with no connection guard held.
    #[doc(hidden)]
    #[cfg(feature = "test-seams")]
    #[must_use]
    pub fn with_cold_verification_hook(mut self, hook: impl Fn() + Send + Sync + 'static) -> Self {
        self.cold_verification_hook = Some(Box::new(hook));
        self
    }

    /// Run a test hook in `pair_complete` after the code is verified and
    /// before the Agent is written, with no connection guard held.
    #[doc(hidden)]
    #[cfg(feature = "test-seams")]
    #[must_use]
    pub fn with_completion_hook(mut self, hook: impl Fn() + Send + Sync + 'static) -> Self {
        self.completion_hook = Some(Box::new(hook));
        self
    }

    /// Replace the monotonic time source used for cache TTLs.
    ///
    /// A test seam only: production code keeps the default `Instant::now`.
    #[doc(hidden)]
    #[cfg(feature = "test-seams")]
    #[must_use]
    pub fn with_time_source(mut self, now: impl Fn() -> Instant + Send + Sync + 'static) -> Self {
        self.now = Box::new(now);
        self
    }

    /// Replace the wall clock used for Pairing Request creation and expiry.
    ///
    /// A test seam only: production code keeps the default `Timestamp::now`.
    #[doc(hidden)]
    #[cfg(feature = "test-seams")]
    #[must_use]
    pub fn with_wall_clock(mut self, now: impl Fn() -> Timestamp + Send + Sync + 'static) -> Self {
        self.wall = Box::new(now);
        self
    }

    /// Test counters: (cache hits, token row lookups, argon2id verifications).
    #[doc(hidden)]
    #[cfg(feature = "test-seams")]
    pub fn counters(&self) -> (u64, u64, u64) {
        (
            self.cache_hits.load(Ordering::Relaxed),
            self.lookups.load(Ordering::Relaxed),
            self.verifications.load(Ordering::Relaxed),
        )
    }

    /// Test view of the verification cache keys.
    #[doc(hidden)]
    #[cfg(feature = "test-seams")]
    pub fn cache_keys(&self) -> Vec<[u8; 32]> {
        self.cache().entries.keys().copied().collect()
    }

    fn connection(&self) -> MutexGuard<'_, Connection> {
        // A panic while holding the lock leaves no open transaction behind,
        // since rusqlite rolls back on drop, so the connection stays usable.
        self.connection
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn cache(&self) -> MutexGuard<'_, Cache> {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn cached(
        &self,
        cache: &mut Cache,
        digest: &[u8; 32],
        token_id: &str,
    ) -> Option<Arc<AgentSession>> {
        let (key, entry) = cache.entries.get_key_value(digest)?;
        // The spec requires constant-time comparison of the stored digest
        // against presented material even after the hash-table lookup.
        let matches = bool::from(key.ct_eq(digest)) && entry.session.token_id() == token_id;
        let now = (self.now)();
        if matches && now.saturating_duration_since(entry.inserted) < CACHE_TTL {
            Some(Arc::clone(&entry.session))
        } else {
            cache.entries.remove(digest);
            None
        }
    }

    fn drop_agent(&self, agent: Ulid) {
        let mut cache = self.cache();
        cache.epoch += 1;
        cache
            .entries
            .retain(|_, entry| entry.session.agent_id() != agent);
    }

    /// Run `hook` with the Agent ULID after every revoke commits, with no
    /// store lock held, so a transport can end that Agent's sessions without
    /// waiting for its next request. One hook at a time; the server that
    /// serves this store sets it and clears it when it stops.
    pub fn on_revoke(&self, hook: impl Fn(Ulid) + Send + Sync + 'static) {
        *self
            .revoke_hook
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Box::new(hook));
    }

    /// Remove the hook set by [`Self::on_revoke`].
    pub fn clear_revoke_hook(&self) {
        *self
            .revoke_hook
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
    }

    fn notify_revoked(&self, agent: Ulid) {
        if let Some(hook) = self
            .revoke_hook
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
        {
            hook(agent);
        }
    }

    /// Drop every verification cache entry, for example when the server stops.
    pub fn clear_cache(&self) {
        let mut cache = self.cache();
        cache.epoch += 1;
        cache.entries.clear();
    }

    /// Per-call recheck: [`Error::Paused`] while Paused, else
    /// [`Error::NotPaired`] if the session's Agent or token has been revoked.
    ///
    /// # Errors
    /// As above, and [`Error::Index`] for SQLite failures.
    pub fn ensure_live(&self, session: &AgentSession) -> Result<(), Error> {
        if self.is_paused() {
            return Err(Error::Paused);
        }
        let connection = self.connection();
        let live = connection
            .query_row(
                "SELECT 1 FROM tokens t JOIN agents a ON a.id = t.agent_id
                 WHERE t.id = ?1 AND a.id = ?2
                   AND t.revoked_at IS NULL AND a.revoked_at IS NULL",
                params![session.token_id, session.agent_id().to_string()],
                |_| Ok(()),
            )
            .optional()?;
        live.ok_or(Error::NotPaired)
    }

    /// Whether the Profile is Paused; a read failure counts as Paused.
    pub fn is_paused(&self) -> bool {
        self.setting("paused")
            .map_or(true, |value| value.as_deref() == Some("1"))
    }

    /// Pause or resume every Agent call. Pausing drops the whole cache.
    ///
    /// # Errors
    /// [`Error::Permission`] for an Agent Actor, [`Error::Index`] for SQLite failures.
    pub fn set_paused(&self, paused: bool, actor: &Actor) -> Result<(), Error> {
        require_human(actor)?;
        {
            let mut connection = self.connection();
            let transaction = connection.transaction()?;
            transaction.execute(
                "INSERT INTO settings (key, value) VALUES ('paused', ?1)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                [if paused { "1" } else { "0" }],
            )?;
            record_in(
                &transaction,
                &AuditEvent::now(if paused { "PAUSE_ON" } else { "PAUSE_OFF" }),
            )?;
            if paused {
                self.clear_cache();
            }
            transaction.commit()?;
            if paused {
                self.clear_cache();
            }
        }
        Ok(())
    }

    /// Every Agent, revoked ones included with `revoked_at` set, oldest first.
    /// A desktop IPC surface that must never be reachable from an MCP tool.
    ///
    /// # Errors
    /// [`Error::Index`] for SQLite failures, [`Error::Validation`] for a corrupt row.
    pub fn list(&self) -> Result<Vec<AgentSummary>, Error> {
        let connection = self.connection();
        let mut statement = connection.prepare(
            "SELECT a.id, a.name, a.instance, a.client_hint, a.created, t.last_used, a.revoked_at
             FROM agents a LEFT JOIN tokens t ON t.agent_id = a.id
             ORDER BY a.created, a.id",
        )?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, Option<String>>(6)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        rows.into_iter()
            .map(
                |(id, name, instance, client_hint, created, last_used, revoked_at)| {
                    let id = parse_ulid(&id)?;
                    Ok(AgentSummary {
                        id,
                        name,
                        instance,
                        client_hint,
                        created: parse_time(&created)?,
                        last_used: last_used.as_deref().map(parse_time).transpose()?,
                        revoked_at: revoked_at.as_deref().map(parse_time).transpose()?,
                        grants: grants_of(&connection, id)?,
                    })
                },
            )
            .collect()
    }

    /// Create an Agent with Grants and issue its Agent Token, shown once.
    ///
    /// # Errors
    /// [`Error::Permission`] for an Agent Actor; [`Error::Validation`] for an
    /// invalid name, instance, or client hint, a duplicate Space, or a Space
    /// the Profile does not have; filesystem, repository, or SQLite errors.
    pub fn create(
        &self,
        input: AgentInput,
        grants: &[GrantChoice],
        actor: &Actor,
    ) -> Result<IssuedToken, Error> {
        require_human(actor)?;
        validate_input(&input)?;
        self.validate_grants(grants, actor)?;
        let AgentInput {
            name,
            instance,
            client_hint,
        } = input;
        let generated = token::generate()?;
        let agent_id = Ulid::generate();
        let now = Timestamp::now().to_string();
        let mut connection = self.connection();
        let transaction = connection.transaction()?;
        transaction.execute(
            "INSERT INTO agents (id, name, instance, client_hint, created) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![agent_id.to_string(), name, instance, client_hint, now],
        )?;
        transaction.execute(
            "INSERT INTO tokens (id, agent_id, secret_hash, created) VALUES (?1, ?2, ?3, ?4)",
            params![
                generated.id,
                agent_id.to_string(),
                generated.secret_hash.as_str(),
                now
            ],
        )?;
        insert_grants(&transaction, agent_id, grants)?;
        record_in(
            &transaction,
            &AuditEvent {
                agent: Some(agent_id),
                ..AuditEvent::now("AGENT_CREATED")
            },
        )?;
        transaction.commit()?;
        Ok(IssuedToken {
            agent_id,
            token: generated.token,
        })
    }

    /// Revoke an Agent and its Agent Token in one transaction.
    ///
    /// Revoking a revoked Agent keeps the first `revoked_at`, succeeds, and
    /// writes no second Audit Event.
    ///
    /// # Errors
    /// [`Error::Permission`] for an Agent Actor, [`Error::NotFound`] for an
    /// unknown Agent, [`Error::Index`] for SQLite failures.
    pub fn revoke(&self, agent: Ulid, actor: &Actor) -> Result<(), Error> {
        require_human(actor)?;
        {
            let now = Timestamp::now().to_string();
            let id = agent.to_string();
            let mut connection = self.connection();
            let transaction = connection.transaction()?;
            let revoked = agent_revoked_at(&transaction, &id)?;
            if revoked.is_some() {
                return Ok(());
            }
            let found = transaction.execute(
                "UPDATE agents SET revoked_at = COALESCE(revoked_at, ?1) WHERE id = ?2",
                params![now, id],
            )?;
            if found == 0 {
                return Err(Error::NotFound);
            }
            transaction.execute(
                "UPDATE tokens SET revoked_at = COALESCE(revoked_at, ?1) WHERE agent_id = ?2",
                params![now, id],
            )?;
            record_in(
                &transaction,
                &AuditEvent {
                    agent: Some(agent),
                    ..AuditEvent::now("AGENT_REVOKED")
                },
            )?;
            self.drop_agent(agent);
            transaction.commit()?;
            self.drop_agent(agent);
        }
        self.notify_revoked(agent);
        Ok(())
    }

    /// Replace all of an Agent's Grants in one transaction.
    ///
    /// # Errors
    /// [`Error::Permission`] for an Agent Actor, [`Error::NotFound`] for an
    /// unknown Agent, [`Error::Validation`] for a revoked Agent or as for [`Self::create`], and
    /// filesystem, repository, or SQLite errors. On error no Grant changes.
    pub fn set_grants(
        &self,
        agent: Ulid,
        grants: &[GrantChoice],
        actor: &Actor,
    ) -> Result<(), Error> {
        require_human(actor)?;
        {
            let mut connection = self.connection();
            let transaction = connection.transaction()?;
            let revoked = agent_revoked_at(&transaction, &agent.to_string())?;
            if revoked.is_some() {
                return Err(Error::Validation("agent is revoked".into()));
            }
            self.validate_grants(grants, actor)?;
            transaction.execute(
                "DELETE FROM grants WHERE agent_id = ?1",
                [agent.to_string()],
            )?;
            insert_grants(&transaction, agent, grants)?;
            record_in(
                &transaction,
                &AuditEvent {
                    agent: Some(agent),
                    ..AuditEvent::now("GRANTS_CHANGED")
                },
            )?;
            self.drop_agent(agent);
            transaction.commit()?;
            self.drop_agent(agent);
        }
        Ok(())
    }

    /// Record an Audit Event, coalescing floods, then trim the ring.
    ///
    /// The caller may set `path` only when the Agent's Grant gives at least
    /// Read on it, per the permission-boundary disclosure rules. T6's
    /// dispatcher owns that check; core cannot verify it here without a Grant.
    ///
    /// # Errors
    /// [`Error::Validation`] for a code that is not 1 to 32 characters of
    /// `A-Z`, `0-9`, and `_`, a module-owned security-action code, or a zero
    /// count; [`Error::Index`] for SQLite failures.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "callers hand the event over; the store keeps no reference to it"
    )]
    pub fn record(&self, event: AuditEvent) -> Result<(), Error> {
        if MODULE_CODES.contains(&event.code.as_str()) {
            return Err(Error::Validation("audit code is module-owned".into()));
        }
        let mut connection = self.connection();
        let transaction = connection.transaction()?;
        record_in(&transaction, &event)?;
        transaction.commit()?;
        Ok(())
    }

    /// The newest Audit Events, newest first; `limit` is clamped to 100.
    /// A desktop IPC surface that must never be reachable from an MCP tool.
    ///
    /// # Errors
    /// [`Error::Index`] for SQLite failures, [`Error::Validation`] for a corrupt row.
    pub fn audit_recent(&self, limit: usize) -> Result<Vec<AuditEvent>, Error> {
        let limit = i64::try_from(limit.min(AUDIT_RECENT_MAX)).unwrap_or(0);
        let connection = self.connection();
        let mut statement = connection.prepare(
            "SELECT at, agent_id, tool, code, space_id, path, count
             FROM audit ORDER BY seq DESC LIMIT ?1",
        )?;
        let rows = statement
            .query_map([limit], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, i64>(6)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        rows.into_iter()
            .map(|(at, agent, tool, code, space, path, count)| {
                Ok(AuditEvent {
                    at: parse_time(&at)?,
                    agent: agent.as_deref().map(parse_ulid).transpose()?,
                    tool,
                    code,
                    space: space.as_deref().map(parse_ulid).transpose()?,
                    path,
                    count: u32::try_from(count).unwrap_or(u32::MAX),
                })
            })
            .collect()
    }

    /// The persisted MCP port, `None` before the first [`Self::set_port`].
    ///
    /// # Errors
    /// [`Error::Index`] for SQLite failures, [`Error::Validation`] for a corrupt value.
    pub fn port(&self) -> Result<Option<u16>, Error> {
        self.setting("mcp_port")?
            .map(|value| {
                value
                    .parse()
                    .map_err(|_| Error::Validation("stored MCP port is invalid".into()))
            })
            .transpose()
    }

    /// Persist the MCP port.
    ///
    /// # Errors
    /// [`Error::Index`] for SQLite failures.
    pub fn set_port(&self, port: u16) -> Result<(), Error> {
        self.connection().execute(
            "INSERT INTO settings (key, value) VALUES ('mcp_port', ?1)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            [port.to_string()],
        )?;
        Ok(())
    }

    fn setting(&self, name: &str) -> Result<Option<String>, Error> {
        Ok(self
            .connection()
            .query_row("SELECT value FROM settings WHERE key = ?1", [name], |row| {
                row.get(0)
            })
            .optional()?)
    }

    /// Validate Grant choices against the Profile's Spaces as they are now.
    ///
    /// The Profile manifest is reread on every call rather than snapshotted
    /// at [`open`], so a Space created after the store was opened can be
    /// granted without reopening it, and a removed one cannot.
    fn validate_grants(&self, grants: &[GrantChoice], actor: &Actor) -> Result<(), Error> {
        let mut seen = HashSet::with_capacity(grants.len());
        if !grants.iter().all(|choice| seen.insert(choice.space_id)) {
            return Err(Error::Validation("a Space is granted twice".into()));
        }
        if grants.is_empty() {
            return Ok(());
        }
        let profile = crate::profile::open(&self.data, actor)?;
        let known: HashSet<Ulid> = space::list(&profile, actor, &[])?
            .into_iter()
            .map(|summary| summary.id)
            .collect();
        if grants.iter().all(|choice| known.contains(&choice.space_id)) {
            Ok(())
        } else {
            Err(Error::Validation("unknown Space".into()))
        }
    }
}

fn require_human(actor: &Actor) -> Result<(), Error> {
    if actor.identity().kind() == ActorKind::Human {
        Ok(())
    } else {
        Err(Error::Permission {
            path: String::new(),
            level: RuleLevel::None,
        })
    }
}

fn validate_input(input: &AgentInput) -> Result<(), Error> {
    validate_text(&input.name, "name", NAME_MAX, false)?;
    if let Some(instance) = &input.instance {
        validate_text(instance, "instance", NAME_MAX, false)?;
    }
    if let Some(hint) = &input.client_hint {
        validate_text(hint, "client hint", CLIENT_HINT_MAX, true)?;
    }
    Ok(())
}

fn validate_text(value: &str, what: &str, max: usize, allow_empty: bool) -> Result<(), Error> {
    let length = value.chars().count();
    let blank = value.trim().is_empty();
    if length > max || (!allow_empty && blank) || value.chars().any(is_unprintable) {
        return Err(Error::Validation(format!(
            "Agent {what} must be {} to {max} printable characters",
            usize::from(!allow_empty)
        )));
    }
    Ok(())
}

/// Control (Cc), format (Cf), and line or paragraph separator (Zl, Zp) characters.
fn is_unprintable(character: char) -> bool {
    character.is_control()
        || matches!(
            character,
            '\u{00AD}'
                | '\u{0600}'..='\u{0605}'
                | '\u{061C}'
                | '\u{06DD}'
                | '\u{070F}'
                | '\u{0890}'..='\u{0891}'
                | '\u{08E2}'
                | '\u{180E}'
                | '\u{200B}'..='\u{200F}'
                | '\u{2028}'..='\u{202E}'
                | '\u{2060}'..='\u{2064}'
                | '\u{2066}'..='\u{206F}'
                | '\u{FEFF}'
                | '\u{FFF9}'..='\u{FFFB}'
                | '\u{110BD}'
                | '\u{110CD}'
                | '\u{13430}'..='\u{1343F}'
                | '\u{1BCA0}'..='\u{1BCA3}'
                | '\u{1D173}'..='\u{1D17A}'
                | '\u{E0001}'
                | '\u{E0020}'..='\u{E007F}'
        )
}

const fn level_str(level: GrantLevel) -> &'static str {
    match level {
        GrantLevel::Read => "read",
        GrantLevel::Propose => "propose",
        GrantLevel::Write => "write",
    }
}

fn parse_level(value: &str) -> Result<GrantLevel, Error> {
    match value {
        "read" => Ok(GrantLevel::Read),
        "propose" => Ok(GrantLevel::Propose),
        "write" => Ok(GrantLevel::Write),
        _ => Err(Error::Validation("stored Grant level is invalid".into())),
    }
}

fn parse_ulid(value: &str) -> Result<Ulid, Error> {
    crate::domain::parse_canonical_ulid(value)
        .map_err(|_| Error::Validation("stored ULID is invalid".into()))
}

fn parse_time(value: &str) -> Result<Timestamp, Error> {
    value
        .parse()
        .map_err(|_| Error::Validation("stored timestamp is invalid".into()))
}

fn agent_revoked_at(tx: &Transaction<'_>, id: &str) -> Result<Option<String>, Error> {
    tx.query_row("SELECT revoked_at FROM agents WHERE id = ?1", [id], |row| {
        row.get(0)
    })
    .optional()?
    .ok_or(Error::NotFound)
}

fn insert_grants(
    transaction: &Transaction<'_>,
    agent: Ulid,
    grants: &[GrantChoice],
) -> Result<(), Error> {
    let mut statement = transaction
        .prepare("INSERT INTO grants (agent_id, space_id, level) VALUES (?1, ?2, ?3)")?;
    for choice in grants {
        statement.execute(params![
            agent.to_string(),
            choice.space_id.to_string(),
            level_str(choice.level)
        ])?;
    }
    Ok(())
}

fn grants_of(connection: &Connection, agent: Ulid) -> Result<Vec<GrantChoice>, Error> {
    let mut statement = connection.prepare_cached(
        "SELECT space_id, level FROM grants WHERE agent_id = ?1 ORDER BY space_id",
    )?;
    let rows = statement
        .query_map([agent.to_string()], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    rows.into_iter()
        .map(|(space, level)| {
            Ok(GrantChoice {
                space_id: parse_ulid(&space)?,
                level: parse_level(&level)?,
            })
        })
        .collect()
}

fn validate_code(code: &str) -> Result<(), Error> {
    if (1..=32).contains(&code.len())
        && code
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
    {
        Ok(())
    } else {
        Err(Error::Validation("invalid audit code".into()))
    }
}

/// Insert or coalesce one Audit Event and trim the ring, inside `transaction`.
fn record_in(transaction: &Transaction<'_>, event: &AuditEvent) -> Result<(), Error> {
    validate_code(&event.code)?;
    if event.count == 0 {
        return Err(Error::Validation("audit count must be positive".into()));
    }
    let tool = event
        .tool
        .as_deref()
        .map(|tool| if TOOLS.contains(&tool) { tool } else { "other" });
    let agent = event.agent.map(|agent| agent.to_string());
    let at = event.at.to_string();
    // Every denial coalesces; only the module's own security actions above
    // stay one row each, so a flood of denials cannot cycle them out.
    let coalesced = if MODULE_CODES.contains(&event.code.as_str()) {
        false
    } else {
        let minute = event.at.strftime("%Y-%m-%dT%H:%M").to_string();
        transaction.execute(
            "UPDATE audit SET count = count + ?1 WHERE seq = (
               SELECT seq FROM audit
               WHERE code = ?2 AND agent_id IS ?3 AND substr(at, 1, 16) = ?4
               ORDER BY seq DESC LIMIT 1)",
            params![event.count, event.code, agent, minute],
        )? > 0
    };
    if !coalesced {
        transaction.execute(
            "INSERT INTO audit (at, agent_id, tool, code, space_id, path, count)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                at,
                agent,
                tool,
                event.code,
                event.space.map(|space| space.to_string()),
                event.path,
                event.count
            ],
        )?;
    }
    transaction.execute(
        "DELETE FROM audit WHERE seq <= (SELECT MAX(seq) FROM audit) - ?1",
        [AUDIT_RING],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unprintable_characters_are_refused() {
        for bad in ["", "   ", "a\nb", "a\u{200B}b", "a\u{2028}b", "a\u{FEFF}"] {
            assert!(
                validate_text(bad, "name", NAME_MAX, false).is_err(),
                "{bad:?}"
            );
        }
        assert!(validate_text(&"x".repeat(65), "name", NAME_MAX, false).is_err());
        assert!(validate_text(&"é".repeat(64), "name", NAME_MAX, false).is_ok());
        assert!(validate_text("Claude Code", "name", NAME_MAX, false).is_ok());
        assert!(validate_text("", "client hint", CLIENT_HINT_MAX, true).is_ok());
    }

    #[test]
    fn audit_codes_are_short_uppercase() {
        for good in ["401", "PAUSED", "FORBIDDEN_SPACE"] {
            assert!(validate_code(good).is_ok());
        }
        for bad in ["", "paused", "A B", &"A".repeat(33)] {
            assert!(validate_code(bad).is_err());
        }
    }

    #[test]
    fn cache_hit_requires_token_id_binding() -> Result<(), Error> {
        let agents = Agents {
            connection: Mutex::new(Connection::open_in_memory()?),
            cache: Mutex::new(Cache::default()),
            data: PathBuf::new(),
            now: Box::new(Instant::now),
            wall: Box::new(Timestamp::now),
            #[cfg(feature = "test-seams")]
            cold_verification_hook: None,
            #[cfg(feature = "test-seams")]
            completion_hook: None,
            revoke_hook: Mutex::new(None),
            lookups: AtomicU64::new(0),
            verifications: AtomicU64::new(0),
            cache_hits: AtomicU64::new(0),
        };
        let digest = [0; 32];
        let session = Arc::new(AgentSession {
            actor: Actor::Agent {
                id: Ulid::generate(),
                name: "Scout".into(),
            },
            instance: None,
            token_id: "stored-id".into(),
            grants: vec![],
            issued: Instant::now(),
        });
        let mut cache = agents.cache();
        cache.entries.insert(
            digest,
            CacheEntry {
                session: Arc::clone(&session),
                inserted: Instant::now(),
            },
        );
        let hit = agents.cached(&mut cache, &digest, "stored-id");
        assert!(hit.is_some_and(|hit| Arc::ptr_eq(&hit, &session)));
        assert!(agents.cached(&mut cache, &digest, "different-id").is_none());
        assert_eq!(cache.entries.len(), 0);
        Ok(())
    }
}
