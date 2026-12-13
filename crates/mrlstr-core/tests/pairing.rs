//! Pairing Requests: codes, states, lockout, expiry, flood limits, and audit.
mod common;

use std::{
    sync::{Arc, Barrier, Mutex},
    time::Duration,
};

use common::TestResult;
use jiff::{SignedDuration, Timestamp};
use mrlstr_core::{
    Actor, ActorId, ActorKind, Error, Grant, GrantLevel, PairingFailure, RuleLevel,
    agents::{
        self, AgentInput, Agents, GrantChoice, PAIRING_ATTEMPTS, PAIRING_INTERVAL, PAIRING_TTL,
        PENDING_MAX, PairingState,
    },
    authenticate,
    profile::Profile,
};
use ulid::Ulid;

struct Setup {
    state: tempfile::TempDir,
    _data: tempfile::TempDir,
    profile: Profile,
    spaces: Vec<Ulid>,
    clock: Arc<Mutex<Timestamp>>,
}

impl Setup {
    fn human(&self) -> Actor {
        Actor::human(self.profile.manifest())
    }

    /// A store whose wall clock the test advances by hand.
    fn agents(&self) -> TestResult<Agents> {
        let source = Arc::clone(&self.clock);
        Ok(agents::open(&self.profile)?.with_wall_clock(move || {
            *source
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        }))
    }

    fn advance(&self, by: Duration) {
        let mut now = self
            .clock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *now += SignedDuration::try_from(by).expect("short duration");
    }

    fn second_connection(&self) -> TestResult<rusqlite::Connection> {
        Ok(rusqlite::Connection::open(
            self.state.path().join(agents::GRANTS_DB),
        )?)
    }

    /// File a request, stepping the clock past the per-Profile interval first.
    fn request(&self, agents: &Agents, name: &str) -> TestResult<String> {
        self.advance(PAIRING_INTERVAL);
        Ok(agents.pair_request(input(name))?.request_id)
    }

    /// File and approve a request with Write on the first Space.
    fn approved(&self, agents: &Agents) -> TestResult<(String, String)> {
        let id = self.request(agents, "Scout")?;
        let code = agents.approve(&id, &[write(self.spaces[0])], &self.human())?;
        Ok((id, code.expose().to_owned()))
    }
}

/// As `tests/agents.rs`: private state under the real `~/.mrlstr`.
fn setup(spaces: usize) -> TestResult<Setup> {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .ok_or("missing home")?;
    let private = std::path::PathBuf::from(home).join(".mrlstr");
    std::fs::create_dir_all(&private)?;
    let state = tempfile::Builder::new()
        .prefix("pairing-test-")
        .tempdir_in(private)?;
    std::fs::remove_dir(state.path())?;
    let data_root = tempfile::tempdir()?;
    let data = data_root
        .path()
        .join(state.path().file_name().ok_or("missing state name")?);
    let mut profile = mrlstr_core::profile::create(
        &data,
        mrlstr_core::Author {
            name: "Alex".into(),
            email: "alex@laptop".into(),
        },
    )?;
    let actor = Actor::human(profile.manifest());
    let mut ids = vec![];
    for n in 0..spaces {
        let created = mrlstr_core::space::create(
            &mut profile,
            mrlstr_core::SpaceInput {
                name: format!("Space {n}"),
                icon: "home".into(),
                color: "blue".into(),
                confirm_deletes: true,
            },
            &actor,
        )?;
        ids.push(created.value.id().ok_or("missing id")?);
    }
    Ok(Setup {
        state,
        _data: data_root,
        profile,
        spaces: ids,
        clock: Arc::new(Mutex::new(Timestamp::now())),
    })
}

fn input(name: &str) -> AgentInput {
    AgentInput {
        name: name.into(),
        instance: Some("laptop".into()),
        client_hint: Some("mcp client".into()),
    }
}

fn write(space: Ulid) -> GrantChoice {
    GrantChoice {
        space_id: space,
        level: GrantLevel::Write,
    }
}

fn wrong(code: &str) -> String {
    let first = code.as_bytes()[0];
    let flipped = if first == b'9' { '0' } else { '9' };
    format!("{flipped}{}", &code[1..])
}

fn is_expired(result: &Result<impl std::fmt::Debug, Error>) -> bool {
    matches!(
        result,
        Err(Error::Pairing {
            reason: PairingFailure::Expired
        })
    )
}

fn audit_codes(connection: &rusqlite::Connection) -> TestResult<Vec<(String, i64)>> {
    let mut statement = connection.prepare("SELECT code, count FROM audit ORDER BY seq")?;
    let rows = statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one scenario walks the whole code lifecycle"
)]
fn pairing_code_rules() -> TestResult {
    let setup = setup(1)?;
    let agents = setup.agents()?;
    let human = setup.human();

    // Six digits, generated only at approval, never in an Agent-facing reply.
    let ticket = agents.pair_request(input("Scout"))?;
    assert_eq!(ticket.expires_in, PAIRING_TTL);
    assert_eq!(ticket.request_id.len(), 26);
    assert!(
        ticket
            .request_id
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || (b'2'..=b'7').contains(&byte))
    );
    let code = agents.approve(&ticket.request_id, &[write(setup.spaces[0])], &human)?;
    assert_eq!(format!("{code:?}"), "PairingCode(******)");
    let digits = code.expose().to_owned();
    assert_eq!(digits.len(), 6);
    assert!(digits.bytes().all(|byte| byte.is_ascii_digit()), "{digits}");
    assert!(!format!("{ticket:?}").contains(&digits));

    // Stored as a salted hash only, and the row holds no second copy.
    let connection = setup.second_connection()?;
    let (hash, salt, state): (String, Vec<u8>, String) = connection.query_row(
        "SELECT code_hash, code_salt, state FROM pairing_requests WHERE id = ?1",
        [&ticket.request_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    assert_eq!(state, "approved");
    assert_eq!(hash.len(), 64);
    assert!(hash.bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert_eq!(salt.len(), 16);
    assert!(!hash.contains(&digits));
    let row_text: String = connection.query_row(
        "SELECT IFNULL(grants_json, '') || name || IFNULL(instance, '') FROM pairing_requests WHERE id = ?1",
        [&ticket.request_id],
        |row| row.get(0),
    )?;
    assert!(!row_text.contains(&digits));

    // Wrong codes count down and the fifth locks the request.
    let bad = wrong(&digits);
    for attempt in 1..PAIRING_ATTEMPTS {
        let result = agents.pair_complete(&ticket.request_id, &bad);
        assert!(
            matches!(
                &result,
                Err(Error::Pairing { reason: PairingFailure::WrongCode { attempts_left } })
                    if *attempts_left == PAIRING_ATTEMPTS - attempt
            ),
            "attempt {attempt}: {result:?}"
        );
        assert!(!format!("{result:?}").contains(&digits));
    }
    // A malformed code costs no attempt.
    assert!(matches!(
        agents.pair_complete(&ticket.request_id, "12-345"),
        Err(Error::Validation(_))
    ));
    let attempts: i64 = connection.query_row(
        "SELECT attempts FROM pairing_requests WHERE id = ?1",
        [&ticket.request_id],
        |row| row.get(0),
    )?;
    assert_eq!(attempts, i64::from(PAIRING_ATTEMPTS) - 1);
    assert!(matches!(
        agents.pair_complete(&ticket.request_id, &bad),
        Err(Error::Pairing {
            reason: PairingFailure::Locked
        })
    ));
    // Locked: even the right code is refused, and approve or deny see Expired.
    assert!(matches!(
        agents.pair_complete(&ticket.request_id, &digits),
        Err(Error::Pairing {
            reason: PairingFailure::Locked
        })
    ));
    assert!(is_expired(&agents.approve(&ticket.request_id, &[], &human)));
    assert!(is_expired(&agents.deny(&ticket.request_id, &human)));
    assert_eq!(agents.pairing_requests()?.len(), 0);
    assert_eq!(agents.list()?.len(), 0);

    // Expiry: five minutes from pair_request, whatever the state.
    let (fresh, fresh_code) = setup.approved(&agents)?;
    setup.advance(PAIRING_TTL.saturating_sub(Duration::from_secs(1)));
    assert!(matches!(
        agents.pair_complete(&fresh, &wrong(&fresh_code)),
        Err(Error::Pairing {
            reason: PairingFailure::WrongCode { attempts_left: 4 }
        })
    ));
    setup.advance(Duration::from_secs(2));
    assert!(is_expired(&agents.pair_complete(&fresh, &fresh_code)));
    assert!(is_expired(
        &agents.pair_complete(&ticket.request_id, &digits)
    ));
    assert_eq!(agents.pairing_requests()?.len(), 0);

    // The code and the request id reach no Audit Event.
    for event in agents.audit_recent(100)? {
        let shown = format!("{event:?}");
        assert!(!shown.contains(&digits), "{shown}");
        assert!(!shown.contains(&ticket.request_id), "{shown}");
    }
    let codes = audit_codes(&connection)?;
    assert!(codes.contains(&("PAIRING_LOCKED".into(), 1)));
    let locked: (Option<String>, Option<String>) = connection.query_row(
        "SELECT tool, path FROM audit WHERE code = 'PAIRING_LOCKED'",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    assert_eq!(locked, (Some("pair_complete".into()), None));
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one scenario walks the whole state table"
)]
fn state_table_is_followed() -> TestResult {
    let setup = setup(2)?;
    let agents = setup.agents()?;
    let human = setup.human();
    let connection = setup.second_connection()?;

    // pending: complete is NotApproved and costs nothing.
    let pending = setup.request(&agents, "Scout")?;
    for _ in 0..7 {
        assert!(matches!(
            agents.pair_complete(&pending, "123456"),
            Err(Error::Pairing {
                reason: PairingFailure::NotApproved
            })
        ));
    }
    let attempts: i64 = connection.query_row(
        "SELECT attempts FROM pairing_requests WHERE id = ?1",
        [&pending],
        |row| row.get(0),
    )?;
    assert_eq!(attempts, 0);

    // unknown, malformed: Expired, indistinguishable from a real expired one.
    assert!(is_expired(&agents.pair_complete(&"a".repeat(26), "123456")));
    assert!(is_expired(&agents.pair_complete("nope", "123456")));
    assert!(is_expired(&agents.pair_complete("", "123456")));
    assert!(is_expired(&agents.approve(&"a".repeat(26), &[], &human)));
    assert!(is_expired(&agents.deny("nope", &human)));

    // denied: complete, approve, deny all read Expired.
    agents.deny(&pending, &human)?;
    assert!(is_expired(&agents.pair_complete(&pending, "123456")));
    assert!(is_expired(&agents.approve(&pending, &[], &human)));
    assert!(is_expired(&agents.deny(&pending, &human)));

    // approved: a second approve or a deny is Expired and issues no new code.
    let (approved, code) = setup.approved(&agents)?;
    let before: String = connection.query_row(
        "SELECT code_hash FROM pairing_requests WHERE id = ?1",
        [&approved],
        |row| row.get(0),
    )?;
    assert!(is_expired(&agents.approve(&approved, &[], &human)));
    assert!(is_expired(&agents.deny(&approved, &human)));
    let after: String = connection.query_row(
        "SELECT code_hash FROM pairing_requests WHERE id = ?1",
        [&approved],
        |row| row.get(0),
    )?;
    assert_eq!(before, after);
    let listed = agents.pairing_requests()?;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].state, PairingState::Approved);

    // completed: the token works once; afterwards everything is Expired.
    let spaced = format!("{} {}", &code[..3], &code[3..]);
    let (issued, session) = agents.pair_complete(&approved, &spaced)?;
    assert_eq!(format!("{issued:?}"), "IssuedToken(******)");
    assert_eq!(session.agent_id(), issued.agent_id);
    assert_eq!(session.grants().len(), 1);
    let expected = Grant::default_rules(
        setup.spaces[0],
        ActorId::new(ActorKind::Agent, issued.agent_id),
        GrantLevel::Write,
    );
    assert_eq!(session.grant_for(setup.spaces[0]), Some(&expected));
    assert_eq!(
        session.actor(),
        &Actor::Agent {
            id: issued.agent_id,
            name: "Scout".into()
        }
    );
    let verified = authenticate(&agents, issued.expose())?;
    assert_eq!(verified.agent_id(), issued.agent_id);
    assert_eq!(verified.token_id(), session.token_id());
    assert_eq!(verified.grants(), session.grants());
    assert!(is_expired(&agents.pair_complete(&approved, &code)));
    assert!(is_expired(&agents.approve(&approved, &[], &human)));
    assert!(is_expired(&agents.deny(&approved, &human)));
    let (state, agent): (String, Option<String>) = connection.query_row(
        "SELECT state, agent_id FROM pairing_requests WHERE id = ?1",
        [&approved],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    assert_eq!(state, "completed");
    assert_eq!(agent, Some(issued.agent_id.to_string()));
    let agents_listed = agents.list()?;
    assert_eq!(agents_listed.len(), 1);
    assert_eq!(agents_listed[0].name, "Scout");
    assert_eq!(agents_listed[0].instance.as_deref(), Some("laptop"));
    assert_eq!(agents_listed[0].client_hint.as_deref(), Some("mcp client"));
    assert_eq!(agents_listed[0].grants, vec![write(setup.spaces[0])]);

    // Approving with no Space yields an Agent with no Grants.
    let bare = setup.request(&agents, "Bare")?;
    let bare_code = agents.approve(&bare, &[], &human)?;
    let (_, bare_session) = agents.pair_complete(&bare, bare_code.expose())?;
    assert_eq!(bare_session.grants(), []);

    // A repeated request with the same name and instance creates a new Agent.
    let (again, again_code) = setup.approved(&agents)?;
    let (second, _) = agents.pair_complete(&again, &again_code)?;
    assert_ne!(second.agent_id, issued.agent_id);
    assert_eq!(agents.list()?.len(), 3);

    // Audit rows: approvals, denials, lock, and created Agents; nothing else.
    let codes = audit_codes(&connection)?;
    assert_eq!(
        codes,
        vec![
            ("PAIRING_DENIED".to_owned(), 1),
            ("PAIRING_APPROVED".to_owned(), 1),
            ("AGENT_CREATED".to_owned(), 1),
            ("PAIRING_APPROVED".to_owned(), 1),
            ("AGENT_CREATED".to_owned(), 1),
            ("PAIRING_APPROVED".to_owned(), 1),
            ("AGENT_CREATED".to_owned(), 1),
        ]
    );
    Ok(())
}

#[test]
fn deny_all_and_listing() -> TestResult {
    let setup = setup(1)?;
    let agents = setup.agents()?;
    let human = setup.human();
    let first = setup.request(&agents, "First")?;
    let (second, second_code) = setup.approved(&agents)?;
    let third = setup.request(&agents, "Third")?;
    agents.deny(&third, &human)?;
    let fourth = setup.request(&agents, "Fourth")?;

    let listed = agents.pairing_requests()?;
    assert_eq!(
        listed
            .iter()
            .map(|request| (request.id.as_str(), request.state))
            .collect::<Vec<_>>(),
        vec![
            (fourth.as_str(), PairingState::Pending),
            (second.as_str(), PairingState::Approved),
            (first.as_str(), PairingState::Pending),
        ]
    );
    assert_eq!(listed[0].name, "Fourth");
    assert_eq!(listed[0].instance.as_deref(), Some("laptop"));
    assert_eq!(listed[0].client_hint.as_deref(), Some("mcp client"));
    assert_eq!(
        listed[0].expires.duration_since(listed[0].created),
        SignedDuration::try_from(PAIRING_TTL)?
    );
    assert!(listed[0].created > listed[2].created);

    // An expired pending request drops out of the list without a state change.
    setup.advance(PAIRING_TTL);
    assert_eq!(agents.pairing_requests()?.len(), 0);
    assert_eq!(agents.deny_all(&human)?, 0);

    let fifth = setup.request(&agents, "Fifth")?;
    let (sixth, _) = setup.approved(&agents)?;
    assert_eq!(agents.deny_all(&human)?, 2);
    assert_eq!(agents.pairing_requests()?.len(), 0);
    assert!(is_expired(&agents.pair_complete(&sixth, "000000")));
    assert!(is_expired(&agents.approve(&fifth, &[], &human)));
    assert!(is_expired(&agents.pair_complete(&second, &second_code)));
    let connection = setup.second_connection()?;
    let states: Vec<String> = connection
        .prepare("SELECT state FROM pairing_requests WHERE id IN (?1, ?2) ORDER BY created")?
        .query_map([&fifth, &sixth], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    assert_eq!(states, vec!["denied".to_owned(), "denied".to_owned()]);
    let codes = audit_codes(&connection)?;
    assert!(codes.contains(&("PAIRING_DENIED".into(), 2)));
    assert_eq!(
        codes
            .iter()
            .filter(|(code, _)| code == "PAIRING_DENIED")
            .count(),
        2
    );
    Ok(())
}

#[test]
fn flood_limits() -> TestResult {
    let setup = setup(0)?;
    let agents = setup.agents()?;

    // One pair_request per ten seconds across the Profile.
    agents.pair_request(input("One"))?;
    let soon = agents.pair_request(input("Two"));
    assert!(
        matches!(&soon, Err(Error::RateLimited { retry_after }) if *retry_after <= PAIRING_INTERVAL && *retry_after > Duration::ZERO),
        "{soon:?}"
    );
    setup.advance(PAIRING_INTERVAL.saturating_sub(Duration::from_secs(1)));
    assert!(matches!(
        agents.pair_request(input("Two")),
        Err(Error::RateLimited { .. })
    ));
    setup.advance(Duration::from_secs(1));
    agents.pair_request(input("Two"))?;

    // The interval also holds across a restart, since it is read from rows.
    let reopened = setup.agents()?;
    assert!(matches!(
        reopened.pair_request(input("Three")),
        Err(Error::RateLimited { .. })
    ));

    // At most five pending requests; the sixth says when the earliest expires.
    let pending_before = agents.pairing_requests()?.len();
    assert_eq!(pending_before, 2);
    for n in 0..PENDING_MAX - 2 {
        setup.request(&agents, &format!("Pending {n}"))?;
    }
    setup.advance(PAIRING_INTERVAL);
    let sixth = agents.pair_request(input("Sixth"));
    assert!(
        matches!(&sixth, Err(Error::RateLimited { retry_after }) if *retry_after <= PAIRING_TTL && *retry_after > Duration::ZERO),
        "{sixth:?}"
    );
    assert_eq!(agents.pairing_requests()?.len(), 5);

    // A denied request frees a slot; an approved one does not count as pending.
    let human = setup.human();
    let listed = agents.pairing_requests()?;
    agents.deny(&listed[0].id, &human)?;
    setup.advance(PAIRING_INTERVAL);
    agents.pair_request(input("Sixth"))?;
    setup.advance(PAIRING_INTERVAL);
    assert!(matches!(
        agents.pair_request(input("Seventh")),
        Err(Error::RateLimited { .. })
    ));
    let listed = agents.pairing_requests()?;
    agents.approve(&listed[0].id, &[], &human)?;
    setup.advance(PAIRING_INTERVAL);
    agents.pair_request(input("Seventh"))?;

    // Input rules apply before anything is stored.
    setup.advance(PAIRING_INTERVAL);
    let rows = || -> TestResult<i64> {
        Ok(setup.second_connection()?.query_row(
            "SELECT COUNT(*) FROM pairing_requests",
            [],
            |row| row.get(0),
        )?)
    };
    let before = rows()?;
    for name in ["", "a\nb", &"x".repeat(65)] {
        assert!(matches!(
            agents.pair_request(input(name)),
            Err(Error::Validation(_))
        ));
    }
    assert_eq!(rows()?, before);
    Ok(())
}

#[test]
fn paused_refuses_pairing() -> TestResult {
    let setup = setup(1)?;
    let agents = setup.agents()?;
    let human = setup.human();
    let (approved, code) = setup.approved(&agents)?;
    agents.set_paused(true, &human)?;
    setup.advance(PAIRING_INTERVAL);
    assert!(matches!(
        agents.pair_request(input("Scout")),
        Err(Error::Paused)
    ));
    assert!(matches!(
        agents.pair_complete(&approved, &code),
        Err(Error::Paused)
    ));
    assert!(matches!(
        agents.pair_complete(&approved, &wrong(&code)),
        Err(Error::Paused)
    ));
    let attempts: i64 = setup.second_connection()?.query_row(
        "SELECT attempts FROM pairing_requests WHERE id = ?1",
        [&approved],
        |row| row.get(0),
    )?;
    assert_eq!(attempts, 0);
    assert_eq!(agents.list()?.len(), 0);
    agents.set_paused(false, &human)?;
    agents.pair_complete(&approved, &code)?;
    Ok(())
}

#[test]
fn agent_actor_cannot_approve_or_deny() -> TestResult {
    let setup = setup(1)?;
    let agents = setup.agents()?;
    let agent = Actor::Agent {
        id: Ulid::generate(),
        name: "Rogue".into(),
    };
    let pending = setup.request(&agents, "Scout")?;
    let denied = |result: Result<(), Error>| matches!(result, Err(Error::Permission { path, level: RuleLevel::None }) if path.is_empty());
    assert!(denied(
        agents
            .approve(&pending, &[write(setup.spaces[0])], &agent)
            .map(drop)
    ));
    assert!(denied(agents.deny(&pending, &agent)));
    assert!(denied(agents.deny_all(&agent).map(drop)));
    let listed = agents.pairing_requests()?;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].state, PairingState::Pending);
    assert_eq!(agents.audit_recent(100)?.len(), 0);
    Ok(())
}

#[test]
fn approve_validates_grants_and_keeps_the_request_pending() -> TestResult {
    let setup = setup(1)?;
    let agents = setup.agents()?;
    let human = setup.human();
    let pending = setup.request(&agents, "Scout")?;
    assert!(matches!(
        agents.approve(&pending, &[write(Ulid::generate())], &human),
        Err(Error::Validation(_))
    ));
    assert!(matches!(
        agents.approve(
            &pending,
            &[
                write(setup.spaces[0]),
                GrantChoice {
                    space_id: setup.spaces[0],
                    level: GrantLevel::Read
                }
            ],
            &human
        ),
        Err(Error::Validation(_))
    ));
    assert_eq!(agents.pairing_requests()?[0].state, PairingState::Pending);
    let code = agents.approve(
        &pending,
        &[GrantChoice {
            space_id: setup.spaces[0],
            level: GrantLevel::Read,
        }],
        &human,
    )?;
    let (_, session) = agents.pair_complete(&pending, code.expose())?;
    assert_eq!(
        session.grant_for(setup.spaces[0]).map(Grant::level),
        Some(GrantLevel::Read)
    );
    Ok(())
}

#[test]
fn pause_during_completion_refuses() -> TestResult {
    let setup = setup(1)?;
    let pauser = setup.agents()?;
    let (approved, code) = setup.approved(&pauser)?;
    let human = setup.human();
    let pauser = Arc::new(pauser);
    let agents = {
        let pauser = Arc::clone(&pauser);
        setup.agents()?.with_completion_hook(move || {
            pauser
                .set_paused(true, &human)
                .expect("pause from the hook");
        })
    };
    assert!(matches!(
        agents.pair_complete(&approved, &code),
        Err(Error::Paused)
    ));
    assert_eq!(pauser.list()?.len(), 0);
    let (state, attempts): (String, i64) = setup.second_connection()?.query_row(
        "SELECT state, attempts FROM pairing_requests WHERE id = ?1",
        [&approved],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    assert_eq!((state.as_str(), attempts), ("approved", 0));
    pauser.set_paused(false, &setup.human())?;
    pauser.pair_complete(&approved, &code)?;
    Ok(())
}

#[test]
fn expiry_during_completion_refuses() -> TestResult {
    let setup = setup(1)?;
    let clock = Arc::clone(&setup.clock);
    let agents = setup.agents()?.with_completion_hook(move || {
        let mut now = clock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *now += SignedDuration::try_from(PAIRING_TTL).expect("short duration");
    });
    let (approved, code) = setup.approved(&agents)?;
    assert!(is_expired(&agents.pair_complete(&approved, &code)));
    assert_eq!(agents.list()?.len(), 0);
    assert!(is_expired(&agents.pair_complete(&approved, &code)));
    Ok(())
}

#[test]
fn approved_request_survives_restart() -> TestResult {
    let setup = setup(1)?;
    let (approved, code) = {
        let agents = setup.agents()?;
        setup.approved(&agents)?
    };
    let reopened = setup.agents()?;
    let listed = reopened.pairing_requests()?;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].state, PairingState::Approved);
    let (issued, _) = reopened.pair_complete(&approved, &code)?;
    assert_eq!(
        authenticate(&reopened, issued.expose())?.agent_id(),
        issued.agent_id
    );
    Ok(())
}

#[test]
fn concurrent_completion_issues_one_token() -> TestResult {
    let setup = setup(1)?;
    let agents = setup.agents()?;
    let (approved, code) = setup.approved(&agents)?;
    let barrier = Barrier::new(4);
    let results: Vec<Result<Ulid, Error>> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let agents = &agents;
                let approved = &approved;
                let code = &code;
                let barrier = &barrier;
                scope.spawn(move || {
                    barrier.wait();
                    agents
                        .pair_complete(approved, code)
                        .map(|(issued, _)| issued.agent_id)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("completion thread"))
            .collect()
    });
    let winners: Vec<Ulid> = results
        .iter()
        .filter_map(|r| r.as_ref().ok().copied())
        .collect();
    assert_eq!(winners.len(), 1, "{results:?}");
    assert!(
        results.iter().filter(|r| is_expired(r)).count() == 3,
        "{results:?}"
    );
    let listed = agents.list()?;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, winners[0]);
    let connection = setup.second_connection()?;
    let tokens: i64 = connection.query_row("SELECT COUNT(*) FROM tokens", [], |row| row.get(0))?;
    assert_eq!(tokens, 1);
    assert_eq!(
        audit_codes(&connection)?
            .iter()
            .filter(|(code, _)| code == "AGENT_CREATED")
            .count(),
        1
    );
    Ok(())
}

#[test]
fn public_record_refuses_pairing_codes() -> TestResult {
    let setup = setup(0)?;
    let agents = setup.agents()?;
    for code in ["PAIRING_APPROVED", "PAIRING_DENIED", "PAIRING_LOCKED"] {
        assert!(
            matches!(
                agents.record(agents::AuditEvent::now(code)),
                Err(Error::Validation(_))
            ),
            "{code}"
        );
    }
    Ok(())
}
