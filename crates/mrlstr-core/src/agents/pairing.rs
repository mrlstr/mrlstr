//! Pairing Requests: an Agent asks, a human approves in the app, and the
//! Agent completes with the six-digit Pairing Code the human relays.
//!
//! Rows live in `pairing_requests`. The stored `state` is `pending`,
//! `approved`, `denied`, `completed`, or `locked`; `expired` is computed, so
//! a row past `expires`, a denied or completed row, and an unknown id all
//! return the same [`PairingFailure::Expired`] with no attempt charged and no
//! Audit Event; only the returned value is equalized, not timing. Every
//! check of `expires` and of Paused happens inside the IMMEDIATE transaction
//! that writes, so a call that waited for the writer cannot act on a stale
//! clock or on a Pause it raced. The Pairing Code is
//! generated only at approval, handed only to the approving human, and stored
//! only as a salted SHA-256; no method returns it to an Agent.
//!
//! Module-owned Audit Event codes: `PAIRING_APPROVED`, `PAIRING_DENIED`
//! (with `count` for Deny all), and `PAIRING_LOCKED` (`tool` is
//! `pair_complete`). None carries a request id or a code.

use std::{fmt, time::Duration};

use jiff::{SignedDuration, Timestamp};
use rusqlite::{OptionalExtension as _, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use subtle::ConstantTimeEq as _;
use ulid::Ulid;
use zeroize::Zeroizing;

use super::{
    AgentInput, AgentSession, Agents, AuditEvent, GrantChoice, IssuedToken, insert_grants,
    level_str, parse_level, parse_time, parse_ulid, record_in, require_human, token,
    validate_input,
};
use crate::{Actor, ActorId, ActorKind, Error, Grant, PairingFailure};

/// How long a Pairing Request lives, counted from `pair_request`, in any state.
pub const PAIRING_TTL: Duration = Duration::from_secs(300);
/// Wrong Pairing Codes that lock an approved request until it expires.
pub const PAIRING_ATTEMPTS: u8 = 5;
/// Most pending Pairing Requests per Profile; the next one is rate limited.
pub const PENDING_MAX: i64 = 5;
/// Least time between two successful `pair_request` calls across the Profile.
pub const PAIRING_INTERVAL: Duration = Duration::from_secs(10);
const PAIRING_TTL_SIGNED: SignedDuration = SignedDuration::from_secs(300);
const PAIRING_INTERVAL_SIGNED: SignedDuration = SignedDuration::from_secs(10);
/// Rows this long past `expires` are deleted on the next `pair_request`.
const PURGE_AFTER: SignedDuration = SignedDuration::from_hours(24);
const REQUEST_ID_BYTES: usize = 16;
const REQUEST_ID_LEN: usize = 26;
const CODE_SALT_BYTES: usize = 16;
const CODE_DIGITS: usize = 6;
const CODE_SPACE: u32 = 1_000_000;
/// Draws at or above this are redrawn so `draw % CODE_SPACE` is uniform.
const CODE_REDRAW_FROM: u32 = u32::MAX - (u32::MAX % CODE_SPACE);

/// What `pair_request` hands back: the handle and how long it lives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairingTicket {
    /// 128-bit random handle, 26 lowercase base32 characters.
    pub request_id: String,
    /// Time until the request expires, whatever happens to it.
    pub expires_in: Duration,
}

/// The six digits shown to the approving human, once.
///
/// Zeroized on drop; `Debug` prints `PairingCode(******)`.
pub struct PairingCode(Zeroizing<String>);

impl PairingCode {
    /// The digits, for the one render that shows them.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for PairingCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("PairingCode(******)")
    }
}

/// A live Pairing Request's stored state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairingState {
    /// Waiting for a human to approve or deny.
    Pending,
    /// Approved; waiting for the Agent to present the Pairing Code.
    Approved,
}

/// A live Pairing Request as listed for the human.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairingRequestSummary {
    /// The request handle the approve and deny calls take.
    pub id: String,
    /// Product name the Agent gave.
    pub name: String,
    /// Instance label the Agent gave.
    pub instance: Option<String>,
    /// Client description the Agent gave.
    pub client_hint: Option<String>,
    /// When `pair_request` created it.
    pub created: Timestamp,
    /// When it expires, in any state.
    pub expires: Timestamp,
    /// Pending or approved; nothing else is listed.
    pub state: PairingState,
}

#[derive(Serialize, Deserialize)]
struct StoredGrant {
    space_id: String,
    level: String,
}

struct ApprovedRequest {
    name: String,
    instance: Option<String>,
    client_hint: Option<String>,
    grants: Vec<GrantChoice>,
}

struct RequestRow {
    state: String,
    expires: String,
    code_hash: Option<String>,
    code_salt: Option<Vec<u8>>,
    attempts: u8,
    grants_json: Option<String>,
    name: String,
    instance: Option<String>,
    client_hint: Option<String>,
}

const fn expired() -> Error {
    Error::Pairing {
        reason: PairingFailure::Expired,
    }
}

/// Fixed-width UTC text so SQLite string comparison follows time order.
fn stamp(at: Timestamp) -> String {
    format!("{at:.9}")
}

impl Agents {
    /// File a Pairing Request for a human to approve; returns no code.
    ///
    /// # Errors
    /// [`Error::Paused`] while Paused; [`Error::Validation`] for an invalid
    /// name, instance, or client hint; [`Error::RateLimited`] when five
    /// requests are already pending (retry after the earliest expires) or
    /// when the last request was filed under ten seconds ago; filesystem and
    /// SQLite errors.
    pub fn pair_request(&self, input: AgentInput) -> Result<PairingTicket, Error> {
        if self.is_paused() {
            return Err(Error::Paused);
        }
        validate_input(&input)?;
        let mut id = [0_u8; REQUEST_ID_BYTES];
        token::fill(&mut id)?;
        let request_id = token::base32(&id).as_str().to_owned();
        let AgentInput {
            name,
            instance,
            client_hint,
        } = input;
        let mut connection = self.connection();
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        refuse_paused(&transaction)?;
        let now = self.wall_now();
        let expires = now
            .checked_add(PAIRING_TTL_SIGNED)
            .map_err(|error| Error::Io(std::io::Error::other(error)))?;
        if let Ok(cutoff) = now.checked_sub(PURGE_AFTER) {
            transaction.execute(
                "DELETE FROM pairing_requests WHERE expires < ?1",
                [stamp(cutoff)],
            )?;
        }
        let (pending, earliest): (i64, Option<String>) = transaction.query_row(
            "SELECT COUNT(*), MIN(expires) FROM pairing_requests
             WHERE state = 'pending' AND expires > ?1",
            [stamp(now)],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if pending >= PENDING_MAX {
            let retry_after = earliest
                .as_deref()
                .map(parse_time)
                .transpose()?
                .and_then(|at| Duration::try_from(at.duration_since(now)).ok())
                .unwrap_or(PAIRING_TTL);
            return Err(Error::RateLimited { retry_after });
        }
        // Loopback carries no source identity, so the interval is per Profile
        // and read from the rows themselves, which survive a restart.
        let last: Option<String> =
            transaction.query_row("SELECT MAX(created) FROM pairing_requests", [], |row| {
                row.get(0)
            })?;
        if let Some(last) = last {
            let since = now.duration_since(parse_time(&last)?);
            if since < PAIRING_INTERVAL_SIGNED {
                let retry_after =
                    Duration::try_from(PAIRING_INTERVAL_SIGNED - since).unwrap_or(PAIRING_INTERVAL);
                return Err(Error::RateLimited { retry_after });
            }
        }
        transaction.execute(
            "INSERT INTO pairing_requests (id, name, instance, client_hint, created, expires, state)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'pending')",
            params![
                request_id,
                name,
                instance,
                client_hint,
                stamp(now),
                stamp(expires)
            ],
        )?;
        transaction.commit()?;
        Ok(PairingTicket {
            request_id,
            expires_in: PAIRING_TTL,
        })
    }

    /// Live Pairing Requests (pending or approved, not yet expired), newest
    /// first. A desktop IPC surface that must never be reachable from an MCP tool.
    ///
    /// # Errors
    /// [`Error::Index`] for SQLite failures, [`Error::Validation`] for a corrupt row.
    pub fn pairing_requests(&self) -> Result<Vec<PairingRequestSummary>, Error> {
        let connection = self.connection();
        let now = stamp(self.wall_now());
        let mut statement = connection.prepare(
            "SELECT id, name, instance, client_hint, created, expires, state
             FROM pairing_requests
             WHERE state IN ('pending', 'approved') AND expires > ?1
             ORDER BY created DESC, id DESC",
        )?;
        let rows = statement
            .query_map([now], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        rows.into_iter()
            .map(
                |(id, name, instance, client_hint, created, expires, state)| {
                    Ok(PairingRequestSummary {
                        id,
                        name,
                        instance,
                        client_hint,
                        created: parse_time(&created)?,
                        expires: parse_time(&expires)?,
                        state: match state.as_str() {
                            "pending" => PairingState::Pending,
                            "approved" => PairingState::Approved,
                            _ => {
                                return Err(Error::Validation(
                                    "stored pairing state is invalid".into(),
                                ));
                            }
                        },
                    })
                },
            )
            .collect()
    }

    /// Approve a pending request with the Grants the human chose and issue
    /// its Pairing Code, which only this call ever returns.
    ///
    /// # Errors
    /// [`Error::Permission`] for an Agent Actor; [`Error::Validation`] for a
    /// duplicate or unknown Space; [`Error::Pairing`] with
    /// [`PairingFailure::Expired`] for a request that is unknown, expired, or
    /// not pending; filesystem, repository, and SQLite errors.
    pub fn approve(
        &self,
        request: &str,
        grants: &[GrantChoice],
        actor: &Actor,
    ) -> Result<PairingCode, Error> {
        require_human(actor)?;
        self.validate_grants(grants, actor)?;
        let code = generate_code()?;
        let mut salt = [0_u8; CODE_SALT_BYTES];
        token::fill(&mut salt)?;
        let hash = code_hash(&salt, &code);
        let stored: Vec<StoredGrant> = grants
            .iter()
            .map(|choice| StoredGrant {
                space_id: choice.space_id.to_string(),
                level: level_str(choice.level).to_owned(),
            })
            .collect();
        let grants_json = serde_json::to_string(&stored)?;
        let mut connection = self.connection();
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = stamp(self.wall_now());
        let changed = transaction.execute(
            "UPDATE pairing_requests
             SET state = 'approved', code_hash = ?1, code_salt = ?2, grants_json = ?3
             WHERE id = ?4 AND state = 'pending' AND expires > ?5",
            params![hash, salt.as_slice(), grants_json, request, now],
        )?;
        if changed == 0 {
            return Err(expired());
        }
        record_in(&transaction, &AuditEvent::now("PAIRING_APPROVED"))?;
        transaction.commit()?;
        Ok(PairingCode(code))
    }

    /// Deny a pending request.
    ///
    /// # Errors
    /// [`Error::Permission`] for an Agent Actor; [`Error::Pairing`] with
    /// [`PairingFailure::Expired`] for a request that is unknown, expired, or
    /// not pending; [`Error::Index`] for SQLite failures.
    pub fn deny(&self, request: &str, actor: &Actor) -> Result<(), Error> {
        require_human(actor)?;
        let mut connection = self.connection();
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = stamp(self.wall_now());
        let changed = transaction.execute(
            "UPDATE pairing_requests SET state = 'denied'
             WHERE id = ?1 AND state = 'pending' AND expires > ?2",
            params![request, now],
        )?;
        if changed == 0 {
            return Err(expired());
        }
        record_in(&transaction, &AuditEvent::now("PAIRING_DENIED"))?;
        transaction.commit()?;
        Ok(())
    }

    /// Deny every live request, pending and approved; returns how many.
    ///
    /// # Errors
    /// [`Error::Permission`] for an Agent Actor, [`Error::Index`] for SQLite failures.
    pub fn deny_all(&self, actor: &Actor) -> Result<usize, Error> {
        require_human(actor)?;
        let mut connection = self.connection();
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = stamp(self.wall_now());
        let changed = transaction.execute(
            "UPDATE pairing_requests SET state = 'denied'
             WHERE state IN ('pending', 'approved') AND expires > ?1",
            [now],
        )?;
        if let Ok(count) = u32::try_from(changed)
            && count > 0
        {
            record_in(
                &transaction,
                &AuditEvent {
                    count,
                    ..AuditEvent::now("PAIRING_DENIED")
                },
            )?;
        }
        transaction.commit()?;
        Ok(changed)
    }

    /// Complete an approved request with its Pairing Code: creates the Agent
    /// with the approved Grants and issues its Agent Token, shown once.
    ///
    /// `code` is six digits, with one space allowed anywhere. A malformed
    /// code or request id costs no attempt. Completion is one conditional
    /// `UPDATE`, so of two callers presenting the right code the second gets
    /// `Expired` and no second Agent. Paused is checked again inside both
    /// transactions, so a Pause raised while argon2id runs still refuses.
    ///
    /// # Errors
    /// [`Error::Paused`] while Paused; [`Error::Validation`] for a malformed
    /// code; [`Error::Pairing`] with `Expired` (unknown, denied, completed,
    /// or expired), `NotApproved` (pending), `Locked`, or `WrongCode` (the
    /// fifth wrong code returns `Locked`); filesystem and SQLite errors.
    pub fn pair_complete(
        &self,
        request: &str,
        code: &str,
    ) -> Result<(IssuedToken, AgentSession), Error> {
        if self.is_paused() {
            return Err(Error::Paused);
        }
        let code = normalize_code(code)?;
        if request.len() != REQUEST_ID_LEN || !token::is_base32(request) {
            return Err(expired());
        }
        let approved = self.check_code(request, &code)?;
        // argon2id runs with no connection guard held, as in `authenticate`.
        let generated = token::generate()?;
        #[cfg(feature = "test-seams")]
        if let Some(hook) = &self.completion_hook {
            hook();
        }
        let agent_id = Ulid::generate();
        let mut connection = self.connection();
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        refuse_paused(&transaction)?;
        let wall = self.wall_now();
        let created = wall.to_string();
        let now = stamp(wall);
        transaction.execute(
            "INSERT INTO agents (id, name, instance, client_hint, created) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                agent_id.to_string(),
                approved.name,
                approved.instance,
                approved.client_hint,
                created
            ],
        )?;
        transaction.execute(
            "INSERT INTO tokens (id, agent_id, secret_hash, created) VALUES (?1, ?2, ?3, ?4)",
            params![
                generated.id,
                agent_id.to_string(),
                generated.secret_hash.as_str(),
                created
            ],
        )?;
        insert_grants(&transaction, agent_id, &approved.grants)?;
        let changed = transaction.execute(
            "UPDATE pairing_requests SET state = 'completed', agent_id = ?1
             WHERE id = ?2 AND state = 'approved' AND expires > ?3",
            params![agent_id.to_string(), request, now],
        )?;
        if changed == 0 {
            // Dropping the transaction rolls the new Agent back.
            return Err(expired());
        }
        record_in(
            &transaction,
            &AuditEvent {
                agent: Some(agent_id),
                ..AuditEvent::now("AGENT_CREATED")
            },
        )?;
        transaction.commit()?;
        drop(connection);
        let actor_id = ActorId::new(ActorKind::Agent, agent_id);
        let session = AgentSession {
            actor: Actor::Agent {
                id: agent_id,
                name: approved.name,
            },
            instance: approved.instance,
            token_id: generated.id.clone(),
            grants: approved
                .grants
                .iter()
                .map(|choice| Grant::default_rules(choice.space_id, actor_id, choice.level))
                .collect(),
            issued: (self.now)(),
        };
        Ok((
            IssuedToken {
                agent_id,
                token: generated.token,
            },
            session,
        ))
    }

    /// Read the request, verify the code, and charge a wrong attempt.
    ///
    /// Both outcomes commit: a wrong code must count even though the call
    /// fails.
    fn check_code(&self, request: &str, code: &str) -> Result<ApprovedRequest, Error> {
        let mut connection = self.connection();
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        refuse_paused(&transaction)?;
        let now = self.wall_now();
        let row = transaction
            .query_row(
                "SELECT state, expires, code_hash, code_salt, attempts, grants_json,
                        name, instance, client_hint
                 FROM pairing_requests WHERE id = ?1",
                [request],
                |row| {
                    Ok(RequestRow {
                        state: row.get(0)?,
                        expires: row.get(1)?,
                        code_hash: row.get(2)?,
                        code_salt: row.get(3)?,
                        attempts: row.get(4)?,
                        grants_json: row.get(5)?,
                        name: row.get(6)?,
                        instance: row.get(7)?,
                        client_hint: row.get(8)?,
                    })
                },
            )
            .optional()?;
        let Some(row) = row else {
            return Err(expired());
        };
        if parse_time(&row.expires)? <= now {
            return Err(expired());
        }
        match row.state.as_str() {
            "approved" => {}
            "pending" => {
                return Err(Error::Pairing {
                    reason: PairingFailure::NotApproved,
                });
            }
            "locked" => {
                return Err(Error::Pairing {
                    reason: PairingFailure::Locked,
                });
            }
            _ => return Err(expired()),
        }
        let (Some(hash), Some(salt), Some(grants_json)) =
            (row.code_hash, row.code_salt, row.grants_json)
        else {
            // An approved row without its code material cannot be completed.
            return Err(expired());
        };
        if !code_matches(&salt, code, &hash) {
            let attempts = row.attempts.saturating_add(1).min(PAIRING_ATTEMPTS);
            let reason = charge_attempt(&transaction, request, attempts)?;
            transaction.commit()?;
            return Err(Error::Pairing { reason });
        }
        let grants = serde_json::from_str::<Vec<StoredGrant>>(&grants_json)?
            .into_iter()
            .map(|stored| {
                Ok(GrantChoice {
                    space_id: parse_ulid(&stored.space_id)?,
                    level: parse_level(&stored.level)?,
                })
            })
            .collect::<Result<Vec<_>, Error>>()?;
        transaction.commit()?;
        Ok(ApprovedRequest {
            name: row.name,
            instance: row.instance,
            client_hint: row.client_hint,
            grants,
        })
    }

    fn wall_now(&self) -> Timestamp {
        (self.wall)()
    }
}

/// Record a wrong attempt inside `transaction`; the last one locks the request.
fn charge_attempt(
    transaction: &Transaction<'_>,
    request: &str,
    attempts: u8,
) -> Result<PairingFailure, Error> {
    let locked = attempts >= PAIRING_ATTEMPTS;
    transaction.execute(
        "UPDATE pairing_requests SET attempts = ?1, state = ?2 WHERE id = ?3",
        params![
            attempts,
            if locked { "locked" } else { "approved" },
            request
        ],
    )?;
    if locked {
        record_in(
            transaction,
            &AuditEvent {
                tool: Some("pair_complete".into()),
                ..AuditEvent::now("PAIRING_LOCKED")
            },
        )?;
    }
    Ok(if locked {
        PairingFailure::Locked
    } else {
        PairingFailure::WrongCode {
            attempts_left: PAIRING_ATTEMPTS - attempts,
        }
    })
}
/// Refuse inside a transaction when the Profile is Paused, so the check
/// and the write cannot straddle a Pause. Reads the same `settings` row as
/// [`Agents::is_paused`]: absent means not Paused, an unreadable row refuses.
fn refuse_paused(transaction: &Transaction<'_>) -> Result<(), Error> {
    let paused: Option<String> = transaction
        .query_row(
            "SELECT value FROM settings WHERE key = 'paused'",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(|_| Error::Paused)?;
    if paused.as_deref() == Some("1") {
        Err(Error::Paused)
    } else {
        Ok(())
    }
}

/// Six digits, uniform over `000000` to `999999`, by rejection sampling.
fn generate_code() -> Result<Zeroizing<String>, Error> {
    loop {
        let mut draw = Zeroizing::new([0_u8; 4]);
        token::fill(draw.as_mut())?;
        let value = u32::from_be_bytes(*draw);
        if value < CODE_REDRAW_FROM {
            return Ok(Zeroizing::new(format!("{:06}", value % CODE_SPACE)));
        }
    }
}

/// Exactly six ASCII digits with at most one space anywhere.
fn normalize_code(code: &str) -> Result<Zeroizing<String>, Error> {
    let mut digits = Zeroizing::new(String::with_capacity(CODE_DIGITS));
    let mut spaces = 0;
    for character in code.chars() {
        if character.is_ascii_digit() {
            digits.push(character);
        } else if character == ' ' {
            spaces += 1;
        } else {
            return Err(invalid_code());
        }
    }
    if spaces > 1 || digits.len() != CODE_DIGITS {
        return Err(invalid_code());
    }
    Ok(digits)
}

fn invalid_code() -> Error {
    Error::Validation("Pairing Code must be six digits".into())
}

/// Lowercase hex of `SHA-256(salt || code)`.
fn code_hash(salt: &[u8], code: &str) -> String {
    let digest = Sha256::new()
        .chain_update(salt)
        .chain_update(code.as_bytes())
        .finalize();
    digest
        .iter()
        .fold(String::with_capacity(digest.len() * 2), |mut hex, byte| {
            use std::fmt::Write as _;
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

fn code_matches(salt: &[u8], code: &str, stored: &str) -> bool {
    let presented = code_hash(salt, code);
    presented.len() == stored.len() && bool::from(presented.as_bytes().ct_eq(stored.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redraw_threshold_is_the_largest_multiple_of_the_code_space() {
        assert_eq!(CODE_REDRAW_FROM % CODE_SPACE, 0);
        assert!(CODE_REDRAW_FROM.checked_add(CODE_SPACE).is_none());
        assert_eq!(CODE_REDRAW_FROM, 4_294_000_000);
    }

    #[test]
    fn generated_codes_are_six_digits() -> Result<(), Error> {
        for _ in 0..512 {
            let code = generate_code()?;
            assert_eq!(code.len(), CODE_DIGITS);
            assert!(code.bytes().all(|byte| byte.is_ascii_digit()), "{}", *code);
        }
        Ok(())
    }

    #[test]
    fn codes_normalize_with_one_space() {
        for (input, expected) in [
            ("123456", Some("123456")),
            ("123 456", Some("123456")),
            (" 000000", Some("000000")),
            ("12 34 56", None),
            ("12345", None),
            ("1234567", None),
            ("12345a", None),
            ("１２３４５６", None),
            ("", None),
        ] {
            assert_eq!(
                normalize_code(input).ok().as_deref().map(String::as_str),
                expected,
                "{input:?}"
            );
        }
    }

    #[test]
    fn code_hash_binds_salt_and_compares_in_constant_time_shape() {
        let hash = code_hash(b"salt", "123456");
        assert_eq!(hash.len(), 64);
        assert!(code_matches(b"salt", "123456", &hash));
        assert!(!code_matches(b"salt", "123457", &hash));
        assert!(!code_matches(b"other", "123456", &hash));
        assert!(!code_matches(b"salt", "123456", &hash[..63]));
    }
}
