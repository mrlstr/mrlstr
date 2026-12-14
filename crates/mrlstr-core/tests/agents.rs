//! The `agents` store: Agent Tokens, verification cache, Grants, Paused, and audit.
mod common;

use std::{
    path::Path,
    sync::{
        Arc, Barrier, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use common::TestResult;
use mrlstr_core::{
    Actor, ActorId, ActorKind, Error, Grant, GrantLevel, RuleLevel,
    agents::{self, AgentInput, Agents, AuditEvent, GrantChoice},
    authenticate,
    profile::Profile,
};
use ulid::Ulid;

struct Setup {
    state: tempfile::TempDir,
    _data: tempfile::TempDir,
    profile: Profile,
    spaces: Vec<Ulid>,
}

impl Setup {
    fn human(&self) -> Actor {
        Actor::human(self.profile.manifest())
    }

    fn agents(&self) -> TestResult<Agents> {
        let agents = agents::open(&self.profile)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                std::fs::metadata(&self.profile.paths().state)?
                    .permissions()
                    .mode()
                    & 0o777,
                0o700
            );
            assert_eq!(
                std::fs::metadata(
                    self.profile
                        .paths()
                        .state
                        .parent()
                        .ok_or("missing parent")?
                )?
                .permissions()
                .mode()
                    & 0o777,
                0o700
            );
        }
        Ok(agents)
    }

    fn db(&self) -> std::path::PathBuf {
        self.state.path().join(agents::GRANTS_DB)
    }

    fn second_connection(&self) -> TestResult<rusqlite::Connection> {
        Ok(rusqlite::Connection::open(self.db())?)
    }
}

/// A Profile with `spaces` Spaces whose private state is a tempdir under the
/// real `~/.mrlstr`, as `Profile::open` requires.
fn setup(spaces: usize) -> TestResult<Setup> {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .ok_or("missing home")?;
    let private = std::path::PathBuf::from(home).join(".mrlstr");
    std::fs::create_dir_all(&private)?;
    let state = tempfile::Builder::new()
        .prefix("agents-test-")
        .tempdir_in(private)?;
    // Profile::open maps the data basename directly under the real ~/.mrlstr.
    // Reserve a unique cleanup path, but leave creation to agents::open.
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
    assert_eq!(profile.paths().state, state.path());
    assert!(!profile.paths().state.exists());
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
    })
}

fn input(name: &str) -> AgentInput {
    AgentInput {
        name: name.into(),
        instance: Some("laptop".into()),
        client_hint: None,
    }
}

fn write(space: Ulid) -> GrantChoice {
    GrantChoice {
        space_id: space,
        level: GrantLevel::Write,
    }
}

fn token_id(token: &str) -> &str {
    &token[4..30]
}

fn secret(token: &str) -> &str {
    &token[31..]
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle.as_bytes())
}

fn audit_rows(connection: &rusqlite::Connection) -> TestResult<Vec<String>> {
    let mut statement = connection.prepare(
        "SELECT at || '|' || IFNULL(agent_id, '') || '|' || IFNULL(tool, '') || '|' || code
         || '|' || IFNULL(space_id, '') || '|' || IFNULL(path, '') || '|' || count FROM audit",
    )?;
    let rows = statement
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// A clock the test advances by hand.
fn manual_clock() -> (
    Arc<Mutex<Instant>>,
    impl Fn() -> Instant + Send + Sync + 'static,
) {
    let now = Arc::new(Mutex::new(Instant::now()));
    let source = Arc::clone(&now);
    (now, move || {
        *source
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    })
}

fn advance(clock: &Mutex<Instant>, by: Duration) {
    let mut now = clock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *now += by;
}

#[test]
fn grants_db_bound_to_profile_id() -> TestResult {
    let setup = setup(1)?;
    let other_root = tempfile::tempdir()?;
    let other_data = other_root.path().join(
        setup
            .profile
            .paths()
            .data
            .file_name()
            .ok_or("missing data name")?,
    );
    let other_profile =
        mrlstr_core::profile::create(&other_data, setup.profile.manifest().author.clone())?;
    assert_eq!(setup.profile.paths().state, other_profile.paths().state);
    assert_ne!(setup.profile.manifest().id, other_profile.manifest().id);
    let agents = setup.agents()?;
    let issued = agents.create(input("Scout"), &[write(setup.spaces[0])], &setup.human())?;
    let connection = setup.second_connection()?;
    let before = agents.list()?;
    let audit = audit_rows(&connection)?;
    connection.pragma_update(None, "wal_checkpoint", "TRUNCATE")?;
    let bytes = std::fs::read(setup.db())?;

    assert!(matches!(
        agents::open(&other_profile),
        Err(Error::Validation(message)) if message == "grants database belongs to another Profile"
    ));
    assert_eq!(std::fs::read(setup.db())?, bytes);
    assert_eq!(agents.list()?, before);
    assert_eq!(audit_rows(&connection)?, audit);
    let owner: String = connection.query_row(
        "SELECT value FROM settings WHERE key = 'profile_id'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(owner, setup.profile.manifest().id.to_string());
    assert_eq!(
        authenticate(&agents, issued.expose())?.agent_id(),
        issued.agent_id
    );
    let reopened = setup.agents()?;
    assert_eq!(reopened.list()?, agents.list()?);
    assert_eq!(
        authenticate(&reopened, issued.expose())?.agent_id(),
        issued.agent_id
    );
    Ok(())
}

#[test]
fn grant_change_during_cold_authentication_is_not_cached() -> TestResult {
    let setup = setup(1)?;
    let space = setup.spaces[0];
    for revoke in [false, true] {
        let snapshot_ready = Arc::new(Barrier::new(2));
        let change_done = Arc::new(Barrier::new(2));
        let ready = Arc::clone(&snapshot_ready);
        let done = Arc::clone(&change_done);
        let first = AtomicBool::new(true);
        let agents = Arc::new(setup.agents()?.with_cold_verification_hook(move || {
            if first.swap(false, Ordering::Relaxed) {
                ready.wait();
                done.wait();
            }
        }));
        let human = setup.human();
        let issued = agents.create(input("Scout"), &[write(space)], &human)?;
        let store = Arc::clone(&agents);
        let token = issued.expose().to_owned();
        let agent = issued.agent_id;
        let (sender, receiver) = mpsc::channel();
        // Keep all blocking barrier waits and joins off the test thread so
        // a missing hook or a lock-order regression fails within the timeout.
        let coordinator = std::thread::spawn(move || {
            let authenticating = Arc::clone(&store);
            let worker = std::thread::spawn(move || authenticate(&authenticating, &token));
            snapshot_ready.wait();
            let changed = if revoke {
                store.revoke(agent, &human)
            } else {
                store.set_grants(
                    agent,
                    &[GrantChoice {
                        space_id: space,
                        level: GrantLevel::Read,
                    }],
                    &human,
                )
            };
            change_done.wait();
            let result = worker.join();
            let _ = sender.send((changed, result));
        });
        let (changed, result) = receiver.recv_timeout(Duration::from_secs(15))?;
        coordinator.join().map_err(|_| "coordinator panicked")?;
        changed?;
        let result = result.map_err(|_| "authentication thread panicked")?;
        assert_eq!(agents.cache_keys(), [] as [[u8; 32]; 0]);
        assert_eq!(agents.counters(), (0, 1, 1));
        if revoke {
            assert!(matches!(result, Ok(_) | Err(Error::NotPaired)));
            assert!(matches!(
                authenticate(&agents, issued.expose()),
                Err(Error::NotPaired)
            ));
            assert_eq!(agents.cache_keys(), [] as [[u8; 32]; 0]);
            assert_eq!(agents.counters(), (0, 2, 1));
        } else {
            let snapshot = result?;
            let expected = Grant::default_rules(
                space,
                ActorId::new(ActorKind::Agent, agent),
                GrantLevel::Write,
            );
            assert_eq!(snapshot.grant_for(space), Some(&expected));
            let refreshed = authenticate(&agents, issued.expose())?;
            let expected = Grant::default_rules(
                space,
                ActorId::new(ActorKind::Agent, agent),
                GrantLevel::Read,
            );
            assert_eq!(refreshed.grant_for(space), Some(&expected));
            assert_eq!(agents.counters(), (0, 2, 2));
        }
    }
    Ok(())
}

#[test]
fn token_storage_argon2id_only() -> TestResult {
    let setup = setup(1)?;
    let agents = setup.agents()?;
    let issued = agents.create(input("Scout"), &[write(setup.spaces[0])], &setup.human())?;
    let token = issued.expose().to_owned();
    let (id, secret) = (token_id(&token), secret(&token));
    authenticate(&agents, &token)?;
    agents.record(AuditEvent {
        agent: Some(issued.agent_id),
        tool: Some("add_items".into()),
        ..AuditEvent::now("403")
    })?;

    let connection = setup.second_connection()?;
    let (stored_id, hash): (String, String) =
        connection.query_row("SELECT id, secret_hash FROM tokens", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
    assert_eq!(stored_id, id);
    assert!(
        hash.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"),
        "{hash}"
    );
    assert_eq!(hash.split('$').nth(4).map(str::len), Some(22));
    for needle in [token.as_str(), secret, id] {
        assert!(!hash.contains(needle));
    }
    let audit = audit_rows(&connection)?;
    assert!(audit.len() >= 2);
    for row in &audit {
        assert!(!row.contains(id) && !row.contains(secret), "{row}");
    }

    connection.pragma_update(None, "wal_checkpoint", "TRUNCATE")?;
    for suffix in ["", "-wal", "-shm"] {
        let path = format!("{}{suffix}", setup.db().display());
        if let Ok(bytes) = std::fs::read(&path) {
            assert!(!contains(&bytes, secret), "secret in {path}");
            assert!(!contains(&bytes, &token), "token in {path}");
        }
    }
    Ok(())
}

#[test]
fn verification_cache_invalidation() -> TestResult {
    let setup = setup(2)?;
    let (clock, source) = manual_clock();
    let agents = setup.agents()?.with_time_source(source);
    let human = setup.human();
    let first = agents.create(input("One"), &[write(setup.spaces[0])], &human)?;
    let second = agents.create(input("Two"), &[write(setup.spaces[1])], &human)?;

    // Warm: the second call is a cache hit and runs no argon2id.
    authenticate(&agents, first.expose())?;
    let (_, _, verified) = agents.counters();
    let warm = authenticate(&agents, first.expose())?;
    let (hits, _, after) = agents.counters();
    assert_eq!((hits, after), (1, verified));
    assert_eq!(warm.agent_id(), first.agent_id);

    // Keys are 32-byte SHA-256 digests, never the raw token.
    authenticate(&agents, second.expose())?;
    let keys = agents.cache_keys();
    assert_eq!(keys.len(), 2);
    for key in &keys {
        assert_eq!(key.len(), 32);
        assert!(!contains(key, first.expose()) && !contains(key, second.expose()));
    }

    // set_grants drops only that Agent's entry.
    agents.set_grants(first.agent_id, &[write(setup.spaces[1])], &human)?;
    assert_eq!(agents.cache_keys().len(), 1);
    let regranted = authenticate(&agents, first.expose())?;
    assert!(regranted.grant_for(setup.spaces[1]).is_some());
    assert!(regranted.grant_for(setup.spaces[0]).is_none());
    assert_eq!(agents.cache_keys().len(), 2);

    // clear_cache drops everything.
    agents.clear_cache();
    assert_eq!(agents.cache_keys().len(), 0);

    // set_paused(true) drops everything.
    authenticate(&agents, first.expose())?;
    authenticate(&agents, second.expose())?;
    agents.set_paused(true, &human)?;
    assert_eq!(agents.cache_keys().len(), 0);
    agents.set_paused(false, &human)?;

    // TTL: ten minutes from insertion, not sliding.
    authenticate(&agents, first.expose())?;
    advance(&clock, Duration::from_mins(5));
    authenticate(&agents, first.expose())?;
    let (_, _, before) = agents.counters();
    advance(&clock, Duration::from_mins(5) + Duration::from_secs(1));
    authenticate(&agents, first.expose())?;
    let (_, _, cold) = agents.counters();
    assert_eq!(cold, before + 1, "expired entry must verify cold");

    // revoke drops that Agent's entry.
    authenticate(&agents, second.expose())?;
    assert_eq!(agents.cache_keys().len(), 2);
    agents.revoke(first.agent_id, &human)?;
    assert_eq!(agents.cache_keys().len(), 1);
    assert!(matches!(
        authenticate(&agents, first.expose()),
        Err(Error::NotPaired)
    ));
    Ok(())
}

#[test]
fn revoked_token_denied_next_call() -> TestResult {
    let setup = setup(1)?;
    let agents = setup.agents()?;
    let human = setup.human();
    let issued = agents.create(input("Scout"), &[write(setup.spaces[0])], &human)?;
    let session = authenticate(&agents, issued.expose())?;
    agents.ensure_live(&session)?;
    agents.revoke(issued.agent_id, &human)?;
    assert!(matches!(
        authenticate(&agents, issued.expose()),
        Err(Error::NotPaired)
    ));
    assert!(matches!(
        agents.ensure_live(&session),
        Err(Error::NotPaired)
    ));
    let listed = agents.list()?;
    assert_eq!(listed.len(), 1);
    assert!(listed[0].revoked_at.is_some());
    Ok(())
}

#[test]
fn paused_refuses_every_call() -> TestResult {
    let setup = setup(1)?;
    let agents = setup.agents()?;
    let human = setup.human();
    let issued = agents.create(input("Scout"), &[write(setup.spaces[0])], &human)?;
    let session = authenticate(&agents, issued.expose())?;
    assert!(!agents.is_paused());
    agents.set_paused(true, &human)?;
    assert!(agents.is_paused());
    assert!(matches!(agents.ensure_live(&session), Err(Error::Paused)));
    agents.set_paused(false, &human)?;
    assert!(!agents.is_paused());
    agents.ensure_live(&session)?;

    let as_agent = session.actor().clone();
    let refused = agents.set_paused(true, &as_agent);
    assert!(
        matches!(&refused, Err(Error::Permission { path, level: RuleLevel::None }) if path.is_empty()),
        "{refused:?}"
    );
    assert!(!agents.is_paused());
    Ok(())
}

/// T2 covers audit coalescing only; T5 adds the bucket half under this name in its crate.
#[test]
fn pre_auth_bucket_limits_401_flood() -> TestResult {
    let setup = setup(0)?;
    let agents = setup.agents()?;
    let at: jiff::Timestamp = "2026-12-13T10:15:05Z".parse()?;
    for second in 0..50 {
        agents.record(AuditEvent {
            at: at + jiff::SignedDuration::from_millis(second * 100),
            ..AuditEvent::now("401")
        })?;
    }
    let connection = setup.second_connection()?;
    let flood: Vec<(String, i64)> = connection
        .prepare("SELECT code, count FROM audit")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<_, _>>()?;
    assert_eq!(flood, vec![("401".to_owned(), 50)]);

    let agent = Ulid::generate();
    agents.record(AuditEvent {
        at,
        ..AuditEvent::now("429")
    })?;
    agents.record(AuditEvent {
        at,
        agent: Some(agent),
        ..AuditEvent::now("401")
    })?;
    agents.record(AuditEvent {
        at: at + jiff::SignedDuration::from_mins(1),
        ..AuditEvent::now("401")
    })?;
    agents.record(AuditEvent {
        at,
        tool: Some("raw request text".into()),
        ..AuditEvent::now("403")
    })?;
    let rows: i64 = connection.query_row("SELECT COUNT(*) FROM audit", [], |row| row.get(0))?;
    assert_eq!(rows, 5);
    let recent = agents.audit_recent(1000)?;
    assert_eq!(recent.len(), 5);
    assert_eq!(recent[0].code, "403");
    assert_eq!(recent[0].tool.as_deref(), Some("other"));
    assert_eq!(recent[4].count, 50);

    // Tool denials coalesce too, per code, Agent, and minute.
    for _ in 0..3 {
        agents.record(AuditEvent {
            at,
            agent: Some(agent),
            tool: Some("list_lists".into()),
            ..AuditEvent::now("FORBIDDEN_SPACE")
        })?;
    }
    let rows: i64 = connection.query_row("SELECT COUNT(*) FROM audit", [], |row| row.get(0))?;
    assert_eq!(rows, 6);
    assert_eq!(agents.audit_recent(1)?[0].count, 3);

    // Ring: 10,050 more rows in distinct minutes leave exactly the newest 10,000.
    let start = Instant::now();
    for minute in 0..10_050_i64 {
        agents.record(AuditEvent {
            at: at + jiff::SignedDuration::from_mins(minute + 2),
            ..AuditEvent::now("FORBIDDEN_SPACE")
        })?;
    }
    let elapsed = start.elapsed();
    eprintln!(
        "PERF audit_ring_10050_records: {:.3}s",
        elapsed.as_secs_f64()
    );
    let (count, min, max): (i64, i64, i64) = connection.query_row(
        "SELECT COUNT(*), MIN(seq), MAX(seq) FROM audit",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    assert_eq!(count, agents::AUDIT_RING);
    assert_eq!(min, max - agents::AUDIT_RING + 1);
    assert_eq!(max, 6 + 10_050);
    assert_eq!(agents.audit_recent(500)?.len(), agents::AUDIT_RECENT_MAX);
    Ok(())
}

#[test]
fn state_files_owner_only() -> TestResult {
    let setup = setup(0)?;
    let agents = setup.agents()?;
    agents.set_port(4000)?;
    let db = setup.db();
    let wal = format!("{}-wal", db.display());
    let shm = format!("{}-shm", db.display());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = |path: &Path| -> TestResult<u32> {
            Ok(std::fs::metadata(path)?.permissions().mode() & 0o777)
        };
        assert_eq!(mode(setup.state.path())?, 0o700);
        for path in [db.as_path(), Path::new(&wal), Path::new(&shm)] {
            assert_eq!(mode(path)?, 0o600, "{}", path.display());
        }
    }
    #[cfg(windows)]
    {
        // icacls needs no PowerShell module (Get-Acl fails to load on some
        // runner images) and matches by SID, so it is language-neutral.
        for path in [
            setup.state.path(),
            db.as_path(),
            Path::new(&wal),
            Path::new(&shm),
        ] {
            assert!(path.exists(), "{}", path.display());
            for broad in ["S-1-1-0", "S-1-5-32-545", "S-1-5-11"] {
                let output = std::process::Command::new("icacls.exe")
                    .arg(path)
                    .arg("/findsid")
                    .arg(format!("*{broad}"))
                    .output()?;
                let stdout = String::from_utf8_lossy(&output.stdout);
                assert!(
                    output.status.success() && stdout.contains("Failed processing 0 files"),
                    "DACL check failed on {}: {} {stdout} {}",
                    path.display(),
                    output.status,
                    String::from_utf8_lossy(&output.stderr)
                );
                assert!(
                    !stdout.contains("SID Found"),
                    "{broad} on {}: {stdout}",
                    path.display()
                );
            }
        }
    }
    drop(agents);
    Ok(())
}

#[test]
fn token_never_logged_or_in_discovery() -> TestResult {
    let setup = setup(1)?;
    let agents = setup.agents()?;
    let issued = agents.create(input("Scout"), &[write(setup.spaces[0])], &setup.human())?;
    let token = issued.expose().to_owned();
    assert_eq!(format!("{issued:?}"), "IssuedToken(******)");
    let session = authenticate(&agents, &token)?;
    let debug = format!("{session:?} {agents:?}");
    assert!(!debug.contains(&token));
    assert!(!debug.contains(token_id(&token)));
    agents.record(AuditEvent {
        agent: Some(issued.agent_id),
        ..AuditEvent::now("401")
    })?;
    for row in audit_rows(&setup.second_connection()?)? {
        assert!(
            !row.contains(&token) && !row.contains(token_id(&token)),
            "{row}"
        );
    }
    for event in agents.audit_recent(100)? {
        let shown = format!("{event:?}");
        assert!(!shown.contains(token_id(&token)), "{shown}");
    }
    Ok(())
}

#[test]
fn port_survives_restart() -> TestResult {
    let setup = setup(0)?;
    let agents = setup.agents()?;
    assert_eq!(agents.port()?, None);
    agents.set_port(41_234)?;
    agents.set_port(41_235)?;
    drop(agents);
    let reopened = setup.agents()?;
    assert_eq!(reopened.port()?, Some(41_235));
    Ok(())
}

#[test]
#[ignore = "release-only timing; run with --release --ignored --nocapture"]
fn authenticate_cold_argon2() -> TestResult {
    if cfg!(debug_assertions) {
        return Err("run this timing with --release".into());
    }
    let setup = setup(1)?;
    let agents = setup.agents()?;
    let issued = agents.create(input("Scout"), &[write(setup.spaces[0])], &setup.human())?;
    let start = Instant::now();
    authenticate(&agents, issued.expose())?;
    let cold = start.elapsed();
    let mut warm = Duration::MAX;
    for _ in 0..100 {
        let start = Instant::now();
        authenticate(&agents, issued.expose())?;
        warm = warm.min(start.elapsed());
    }
    eprintln!(
        "PERF authenticate_cold_argon2: {:.3}ms",
        cold.as_secs_f64() * 1e3
    );
    eprintln!(
        "PERF authenticate_warm_hit: {:.3}us",
        warm.as_secs_f64() * 1e6
    );
    Ok(())
}

#[test]
fn agent_actor_cannot_mutate() -> TestResult {
    let setup = setup(1)?;
    let agents = setup.agents()?;
    let human = setup.human();
    let issued = agents.create(input("Scout"), &[], &human)?;
    let agent = Actor::Agent {
        id: issued.agent_id,
        name: "Scout".into(),
    };
    let denied = |result: Result<(), Error>| matches!(result, Err(Error::Permission { path, level: RuleLevel::None }) if path.is_empty());
    assert!(denied(
        agents
            .create(input("Rogue"), &[write(setup.spaces[0])], &agent)
            .map(drop)
    ));
    assert!(denied(agents.revoke(issued.agent_id, &agent)));
    assert!(denied(agents.set_grants(
        issued.agent_id,
        &[write(setup.spaces[0])],
        &agent
    )));
    assert!(denied(agents.set_paused(true, &agent)));
    let listed = agents.list()?;
    assert_eq!(listed.len(), 1);
    assert!(listed[0].revoked_at.is_none() && listed[0].grants.is_empty());
    Ok(())
}

#[test]
fn malformed_tokens_refused_without_lookup() -> TestResult {
    let setup = setup(0)?;
    let agents = setup.agents()?;
    let issued = agents.create(input("Scout"), &[], &setup.human())?;
    let good = issued.expose();
    let id = token_id(good);
    let secret = secret(good);
    let malformed = [
        format!("mrx_{id}_{secret}"),
        good.to_uppercase(),
        format!("{good}="),
        format!("{good} "),
        format!(" {good}"),
        format!("mrl_{}_{secret}", &id[..25]),
        format!("mrl_{id}a_{secret}"),
        format!("mrl_{id}_{}", &secret[..51]),
        format!("mrl_{id}_{secret}a"),
        format!("mrl_{id}{secret}"),
        String::new(),
    ];
    for (case, bad) in malformed.iter().enumerate() {
        assert!(
            matches!(authenticate(&agents, bad), Err(Error::NotPaired)),
            "malformed case {case}"
        );
    }
    assert_eq!(agents.counters(), (0, 0, 0));
    Ok(())
}

#[test]
fn public_record_refuses_module_owned_codes() -> TestResult {
    let setup = setup(0)?;
    let agents = setup.agents()?;
    for code in [
        "AGENT_CREATED",
        "AGENT_REVOKED",
        "GRANTS_CHANGED",
        "PAUSE_ON",
        "PAUSE_OFF",
    ] {
        assert!(
            matches!(
                agents.record(AuditEvent::now(code)),
                Err(Error::Validation(_))
            ),
            "{code}"
        );
    }
    assert_eq!(agents.audit_recent(100)?.len(), 0);
    agents.set_paused(true, &setup.human())?;
    assert_eq!(agents.audit_recent(100)?[0].code, "PAUSE_ON");
    Ok(())
}

#[test]
fn revoked_agent_mutations_are_idempotent_or_refused() -> TestResult {
    let setup = setup(2)?;
    let agents = setup.agents()?;
    let human = setup.human();
    let issued = agents.create(input("Scout"), &[write(setup.spaces[0])], &human)?;
    agents.revoke(issued.agent_id, &human)?;
    let before = agents.list()?;
    let audit = agents.audit_recent(100)?;
    agents.revoke(issued.agent_id, &human)?;
    assert_eq!(agents.list()?, before);
    assert_eq!(agents.audit_recent(100)?, audit);
    assert!(matches!(
        agents.set_grants(issued.agent_id, &[write(setup.spaces[1])], &human),
        Err(Error::Validation(message)) if message == "agent is revoked"
    ));
    assert!(matches!(
        agents.set_grants(issued.agent_id, &[write(Ulid::generate())], &human),
        Err(Error::Validation(message)) if message == "agent is revoked"
    ));
    assert_eq!(agents.list()?, before);
    assert_eq!(agents.audit_recent(100)?, audit);
    Ok(())
}

#[test]
fn concurrent_cold_authentication_throttles_last_used_writes() -> TestResult {
    let setup = setup(0)?;
    let agents = setup.agents()?;
    let issued = agents.create(input("Scout"), &[], &setup.human())?;
    let other = setup.agents()?;
    let connection = setup.second_connection()?;
    connection.execute_batch(
        "CREATE TABLE activity_writes (count INTEGER NOT NULL);
         INSERT INTO activity_writes VALUES (0);
         CREATE TRIGGER count_activity AFTER UPDATE OF last_used ON tokens
         BEGIN UPDATE activity_writes SET count = count + 1; END;",
    )?;
    let barrier = Barrier::new(2);
    // Separate caches guarantee both verifications stay cold regardless of scheduling.
    std::thread::scope(|scope| {
        for store in [&agents, &other] {
            scope.spawn(|| {
                barrier.wait();
                assert!(authenticate(store, issued.expose()).is_ok());
            });
        }
    });
    let writes = || -> TestResult<i64> {
        Ok(connection.query_row("SELECT count FROM activity_writes", [], |row| row.get(0))?)
    };
    assert_eq!(agents.counters(), (0, 1, 1));
    assert_eq!(other.counters(), (0, 1, 1));
    assert_eq!(writes()?, 1);
    let first: String =
        connection.query_row("SELECT last_used FROM tokens", [], |row| row.get(0))?;
    assert_eq!(first.len(), 30);
    assert!(first.ends_with('Z'));

    for (age, expected_writes) in [(30, 0), (90, 1)] {
        let previous = format!(
            "{:.9}",
            jiff::Timestamp::now().checked_sub(jiff::SignedDuration::from_secs(age))?
        );
        connection.execute("UPDATE tokens SET last_used = ?1", [&previous])?;
        let before = writes()?;
        agents.clear_cache();
        authenticate(&agents, issued.expose())?;
        let after: String =
            connection.query_row("SELECT last_used FROM tokens", [], |row| row.get(0))?;
        assert_eq!(writes()? - before, expected_writes);
        if expected_writes == 0 {
            assert_eq!(after, previous);
        } else {
            assert!(after > previous);
        }
    }
    Ok(())
}

#[test]
fn last_used_write_failure_does_not_fail_authentication() -> TestResult {
    let setup = setup(0)?;
    let agents = setup.agents()?;
    let issued = agents.create(input("Scout"), &[], &setup.human())?;
    let connection = setup.second_connection()?;
    connection.execute_batch(
        "CREATE TRIGGER refuse_activity BEFORE UPDATE OF last_used ON tokens
         BEGIN SELECT RAISE(FAIL, 'activity unavailable'); END;",
    )?;
    let session = authenticate(&agents, issued.expose())?;
    assert_eq!(session.agent_id(), issued.agent_id);
    agents.ensure_live(&session)?;
    let last_used: Option<String> =
        connection.query_row("SELECT last_used FROM tokens", [], |row| row.get(0))?;
    assert_eq!(last_used, None);
    Ok(())
}

#[test]
fn wrong_secret_and_half_revoked_rows_refused() -> TestResult {
    let setup = setup(0)?;
    let agents = setup.agents()?;
    let human = setup.human();
    let issued = agents.create(input("Scout"), &[], &human)?;
    let good = issued.expose().to_owned();
    let flipped = if good.ends_with('a') { 'b' } else { 'a' };
    let wrong = format!("{}{flipped}", &good[..good.len() - 1]);
    assert!(matches!(
        authenticate(&agents, &wrong),
        Err(Error::NotPaired)
    ));
    assert_eq!(agents.counters(), (0, 1, 1));
    let unknown = format!("mrl_{}_{}", "a".repeat(26), secret(&good));
    assert!(matches!(
        authenticate(&agents, &unknown),
        Err(Error::NotPaired)
    ));
    assert_eq!(agents.counters(), (0, 2, 1), "unknown id runs no argon2id");

    // A revoked Agent whose token row was left unrevoked is still refused.
    let session = authenticate(&agents, &good)?;
    agents.clear_cache();
    let connection = setup.second_connection()?;
    connection.execute(
        "UPDATE agents SET revoked_at = '2026-12-13T00:00:00Z' WHERE id = ?1",
        [issued.agent_id.to_string()],
    )?;
    assert!(matches!(
        authenticate(&agents, &good),
        Err(Error::NotPaired)
    ));
    assert!(matches!(
        agents.ensure_live(&session),
        Err(Error::NotPaired)
    ));

    // And a revoked token of a live Agent.
    connection.execute("UPDATE agents SET revoked_at = NULL", [])?;
    connection.execute("UPDATE tokens SET revoked_at = '2026-12-13T00:00:00Z'", [])?;
    assert!(matches!(
        authenticate(&agents, &good),
        Err(Error::NotPaired)
    ));
    assert!(matches!(
        agents.ensure_live(&session),
        Err(Error::NotPaired)
    ));
    Ok(())
}

#[test]
fn create_validates_input_and_spaces() -> TestResult {
    let setup = setup(1)?;
    let agents = setup.agents()?;
    let human = setup.human();
    let unknown = agents.create(input("Scout"), &[write(Ulid::generate())], &human);
    assert!(matches!(unknown, Err(Error::Validation(_))));
    let twice = agents.create(
        input("Scout"),
        &[
            write(setup.spaces[0]),
            GrantChoice {
                space_id: setup.spaces[0],
                level: GrantLevel::Read,
            },
        ],
        &human,
    );
    assert!(matches!(twice, Err(Error::Validation(_))));
    for name in ["", "a\nb", "a\u{202E}b", &"x".repeat(65)] {
        assert!(
            matches!(
                agents.create(input(name), &[], &human),
                Err(Error::Validation(_))
            ),
            "{name:?}"
        );
    }
    let long_hint = AgentInput {
        client_hint: Some("h".repeat(129)),
        ..input("Scout")
    };
    assert!(matches!(
        agents.create(long_hint, &[], &human),
        Err(Error::Validation(_))
    ));
    let connection = setup.second_connection()?;
    for table in ["agents", "tokens", "grants", "audit"] {
        let rows: i64 =
            connection.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })?;
        assert_eq!(rows, 0, "{table}");
    }
    let tables: i64 = connection.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'pairing_requests'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(tables, 1);
    let version: i64 = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    assert_eq!(version, 1);
    Ok(())
}

#[test]
fn set_grants_is_atomic_and_grants_use_default_rules() -> TestResult {
    let setup = setup(2)?;
    let agents = setup.agents()?;
    let human = setup.human();
    let issued = agents.create(
        input("Scout"),
        &[GrantChoice {
            space_id: setup.spaces[0],
            level: GrantLevel::Read,
        }],
        &human,
    )?;
    let bad = agents.set_grants(
        issued.agent_id,
        &[write(setup.spaces[1]), write(Ulid::generate())],
        &human,
    );
    assert!(matches!(bad, Err(Error::Validation(_))));
    let listed = agents.list()?;
    assert_eq!(
        listed[0].grants,
        vec![GrantChoice {
            space_id: setup.spaces[0],
            level: GrantLevel::Read
        }]
    );
    assert!(matches!(
        agents.set_grants(Ulid::generate(), &[], &human),
        Err(Error::NotFound)
    ));

    let session = authenticate(&agents, issued.expose())?;
    assert!(session.grant_for(setup.spaces[1]).is_none());
    let grant = session.grant_for(setup.spaces[0]).ok_or("missing grant")?;
    let expected = Grant::default_rules(
        setup.spaces[0],
        ActorId::new(ActorKind::Agent, issued.agent_id),
        GrantLevel::Read,
    );
    assert_eq!(grant, &expected);
    assert!(!grant.reveal());
    assert_eq!(session.grants().len(), 1);
    assert_eq!(
        session.actor(),
        &Actor::Agent {
            id: issued.agent_id,
            name: "Scout".into()
        }
    );

    agents.set_grants(issued.agent_id, &[], &human)?;
    let regranted = authenticate(&agents, issued.expose())?;
    assert_eq!(regranted.grants().len(), 0);
    Ok(())
}
