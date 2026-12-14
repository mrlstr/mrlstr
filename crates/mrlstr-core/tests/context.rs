//! Context Entry acceptance tests over authoritative files and real Commits.
mod common;

use std::{fs, time::Duration};

use common::{Fixture, TestResult, agent, agent_grant, human, human_grant};
use mrlstr_core::{
    Actor, Clock, CommitMeta, ContextEntryDocument, ContextKey, Error, Grant, GrantLevel, Op,
    PathRule, RuleLevel, Space, WriteResult, context,
};

fn assert_commit<T>(
    fixture: &Fixture,
    before: usize,
    result: &WriteResult<T>,
    op: Op,
) -> TestResult {
    assert_eq!(fixture.commit_count()?, before + 1);
    assert_eq!(result.commits.len(), 1);
    assert_eq!(result.commits[0].as_str(), fixture.head()?);
    let meta = CommitMeta::read(&fixture.space, &result.commits[0])?;
    assert_eq!(meta.op, op);
    assert_eq!(meta.batch, result.batch);
    fixture.assert_clean()
}

fn set(
    fixture: &Fixture,
    key: &str,
    value: &str,
    ttl: Option<Duration>,
    clock: Clock,
) -> TestResult<context::ContextEntry> {
    let before = fixture.commit_count()?;
    let result = context::set_with_clock(
        &fixture.space,
        key,
        value,
        ttl,
        &agent(),
        &agent_grant(GrantLevel::Write),
        clock,
    )?;
    assert_commit(fixture, before, &result, Op::ContextSet)?;
    assert_eq!(
        CommitMeta::read(&fixture.space, &result.commits[0])?.actor,
        agent().identity()
    );
    Ok(result.value)
}

fn delete(fixture: &Fixture, keys: &[&str]) -> TestResult {
    let before = fixture.commit_count()?;
    let result = context::delete(
        &fixture.space,
        keys,
        &agent(),
        &agent_grant(GrantLevel::Write),
    )?;
    assert_commit(fixture, before, &result, Op::ContextDelete)
}

#[test]
fn read_grant_cannot_set_context() -> TestResult {
    let fixture = Fixture::initialized()?;
    let clock = Clock::Fixed {
        seconds: jiff::Timestamp::now().as_second(),
        offset_minutes: 0,
    };
    set(&fixture, "notes", "shared\n", None, clock)?;
    let head = fixture.head()?;
    let read = agent_grant(GrantLevel::Read);
    let denied = |result: Result<_, Error>| {
        assert!(
            matches!(&result, Err(Error::Permission { path, level })
                if path == "context/notes.md" && *level == RuleLevel::Read),
            "{result:?}"
        );
    };
    denied(context::set(&fixture.space, "notes", "mine\n", None, &agent(), &read).map(|_| ()));
    denied(context::delete(&fixture.space, &["notes"], &agent(), &read).map(|_| ()));
    assert_eq!(fixture.head()?, head, "nothing was committed");
    assert_eq!(
        context::get(&fixture.space, "notes", &agent(), &read)?.map(|entry| entry.value),
        Some("shared\n".into())
    );
    assert_eq!(context::all(&fixture.space, &agent(), &read)?.len(), 1);
    Ok(())
}
#[test]
fn context_ttl_and_rebuild() -> TestResult {
    let fixture = Fixture::initialized()?;
    let now = jiff::Timestamp::now().as_second();
    let clock = Clock::Fixed {
        seconds: now,
        offset_minutes: 0,
    };
    let entry = set(&fixture, "reading-notes", "Chapter four.\r\n", None, clock)?;
    assert_eq!(entry.author, agent().identity());
    assert_eq!(entry.updated.as_second(), now);
    assert_eq!(
        entry.expires.expect("default TTL").as_second(),
        now + 604_800
    );
    assert_eq!(entry.value, "Chapter four.\n");
    let grant = agent_grant(GrantLevel::Read);
    assert_eq!(
        context::get(&fixture.space, "reading-notes", &agent(), &grant)?,
        Some(entry.clone())
    );
    assert_eq!(context::all(&fixture.space, &agent(), &grant)?, vec![entry]);
    assert_eq!(
        context::get(&fixture.space, "missing", &agent(), &grant)?,
        None
    );

    let expired = set(
        &fixture,
        "expired",
        "Old notes",
        Some(Duration::from_hours(1)),
        Clock::Fixed {
            seconds: now - 7_200,
            offset_minutes: 0,
        },
    )?;
    assert!(!expired.is_expired(expired.updated));
    assert!(expired.is_expired(expired.expires.expect("expiry")));
    let head = fixture.head()?;
    assert_eq!(
        context::get(&fixture.space, "expired", &agent(), &grant)?,
        None
    );
    assert_eq!(context::all(&fixture.space, &agent(), &grant)?.len(), 1);
    let reopened = Space::open(fixture.root())?;
    assert_eq!(context::get(&reopened, "expired", &agent(), &grant)?, None);
    assert_eq!(context::all(&reopened, &agent(), &grant)?.len(), 1);
    assert!(fixture.root().join("context/expired.md").is_file());
    assert_eq!(fixture.head()?, head);
    delete(&fixture, &["expired", "reading-notes"])?;
    assert_eq!(context::all(&fixture.space, &agent(), &grant)?, []);
    assert!(!fixture.root().join("context/expired.md").exists());
    assert!(matches!(
        context::delete(
            &fixture.space,
            &["missing"],
            &agent(),
            &agent_grant(GrantLevel::Write)
        ),
        Err(Error::NotFound)
    ));
    fixture.assert_clean()
}

#[test]
fn context_ttl_bounds_and_noop_leave_head_unchanged() -> TestResult {
    let fixture = Fixture::initialized()?;
    set(&fixture, "notes", "Same", None, common::FIXED)?;
    let head = fixture.head()?;
    let result = context::set_with_clock(
        &fixture.space,
        "notes",
        "Same",
        None,
        &agent(),
        &agent_grant(GrantLevel::Write),
        common::FIXED,
    );
    assert!(matches!(result, Err(Error::Validation(message)) if message == "no changes to commit"));
    for ttl in [
        Duration::ZERO,
        Duration::from_secs(90 * 86_400 + 1),
        Duration::MAX,
    ] {
        assert!(matches!(
            context::set(
                &fixture.space,
                "invalid",
                "text",
                Some(ttl),
                &human(),
                &human_grant()
            ),
            Err(Error::Validation(_))
        ));
        assert_eq!(fixture.head()?, head);
    }
    set(
        &fixture,
        "max-ttl",
        "Valid",
        Some(Duration::from_hours(90 * 24)),
        common::FIXED,
    )?;
    delete(&fixture, &["notes", "max-ttl"])
}

#[test]
fn context_keys_follow_spec_grammar_without_slugging() -> TestResult {
    let fixture = Fixture::initialized()?;
    for key in ["a", "0", "chapter-4", "con-notes"] {
        assert_eq!(ContextKey::parse(key)?.as_str(), key);
        set(&fixture, key, "notes", None, common::FIXED)?;
    }
    let head = fixture.head()?;
    for key in [
        "",
        ".",
        "..",
        "../escape",
        "a/b",
        "a\\b",
        "Upper",
        "a_b",
        "a.b",
        "a--b",
        "-a",
        "a-",
        "con",
        "prn",
        "aux",
        "nul",
        "com1",
        "lpt9",
        "é",
        "a:b",
    ] {
        assert!(ContextKey::parse(key).is_err(), "{key}");
        assert!(
            matches!(
                context::set(&fixture.space, key, "notes", None, &human(), &human_grant()),
                Err(Error::Validation(_))
            ),
            "{key}"
        );
    }
    assert_eq!(fixture.head()?, head);
    fixture.assert_clean()
}

#[test]
fn context_is_shared_but_path_rules_and_actor_bindings_apply() -> TestResult {
    let fixture = Fixture::initialized()?;
    set(&fixture, "shared", "Agent A", None, Clock::System)?;
    let other = Actor::Agent {
        id: ulid::Ulid::generate(),
        name: "Reader".into(),
    };
    let read = Grant::default_rules(common::space_id(), other.identity(), GrantLevel::Read);
    assert_eq!(
        context::get(&fixture.space, "shared", &other, &read)?
            .expect("shared read")
            .author,
        agent().identity()
    );
    let denied = Grant::new(
        common::space_id(),
        other.identity(),
        GrantLevel::Write,
        vec![PathRule::new("context/**", RuleLevel::None)],
        false,
    )?;
    let head = fixture.head()?;
    assert!(matches!(
        context::set(&fixture.space, "shared", "Denied", None, &other, &denied),
        Err(Error::Permission { .. })
    ));
    assert!(matches!(
        context::get(&fixture.space, "shared", &other, &denied),
        Err(Error::Permission { .. })
    ));
    assert!(matches!(
        context::get(&fixture.space, "missing", &other, &denied),
        Err(Error::Permission { .. })
    ));
    assert!(matches!(
        context::delete(&fixture.space, &["shared"], &other, &denied),
        Err(Error::Permission { .. })
    ));
    assert_eq!(context::all(&fixture.space, &other, &denied)?, []);
    assert!(matches!(
        context::all(&fixture.space, &agent(), &read),
        Err(Error::Permission { .. })
    ));
    let wrong_space =
        Grant::default_rules(ulid::Ulid::generate(), other.identity(), GrantLevel::Read);
    assert!(matches!(
        context::all(&fixture.space, &other, &wrong_space),
        Err(Error::Permission { .. })
    ));
    assert_eq!(fixture.head()?, head);
    fixture.assert_clean()
}

#[test]
fn context_value_cap_counts_utf8_bytes_and_canonical_newline() -> TestResult {
    let fixture = Fixture::initialized()?;
    let exact = format!("{}\n", "x".repeat(65_535));
    assert_eq!(
        set(&fixture, "exact", &exact, None, common::FIXED)?
            .value
            .len(),
        65_536
    );
    let head = fixture.head()?;
    for value in [format!("x{exact}"), "é".repeat(32_769), "x".repeat(65_536)] {
        assert!(matches!(
            context::set(
                &fixture.space,
                "too-big",
                &value,
                None,
                &human(),
                &human_grant()
            ),
            Err(Error::Validation(_))
        ));
    }
    assert_eq!(fixture.head()?, head);
    fixture.assert_clean()
}

#[test]
fn context_space_cap_includes_metadata_expired_files_and_replacement() -> TestResult {
    let fixture = Fixture::initialized()?;
    let value = format!("{}\n", "x".repeat(65_535));
    for index in 0..31 {
        set(
            &fixture,
            &format!("entry-{index}"),
            &value,
            None,
            common::FIXED,
        )?;
    }
    let used = fs::read_dir(fixture.root().join("context"))?
        .try_fold(0_u64, |total, entry| -> std::io::Result<u64> {
            Ok(total + entry?.metadata()?.len())
        })?;
    let overhead = fs::metadata(fixture.root().join("context/entry-0.md"))?.len() - 65_536;
    let remaining = usize::try_from(2 * 1024 * 1024 - used - overhead)?;
    let fill = format!("{}\n", "y".repeat(remaining - 1));
    set(&fixture, "fill", &fill, None, common::FIXED)?;
    assert_eq!(
        used + fs::metadata(fixture.root().join("context/fill.md"))?.len(),
        2_097_152
    );
    let head = fixture.head()?;
    assert!(matches!(
        context::set_with_clock(
            &fixture.space,
            "fill",
            &format!("y{fill}"),
            None,
            &agent(),
            &agent_grant(GrantLevel::Write),
            common::FIXED
        ),
        Err(Error::Validation(_))
    ));
    assert!(matches!(
        context::set(
            &fixture.space,
            "overflow",
            "x",
            None,
            &human(),
            &human_grant()
        ),
        Err(Error::Validation(_))
    ));
    assert_eq!(fixture.head()?, head);
    set(&fixture, "entry-0", "Smaller", None, common::FIXED)?;
    set(&fixture, "new", "Room again", None, common::FIXED)?;
    fixture.assert_clean()
}

#[test]
fn context_existing_file_without_expiry_is_readable_and_sorted() -> TestResult {
    let fixture = Fixture::initialized()?;
    let document = ContextEntryDocument {
        key: "z-notes".into(),
        author: human().identity().to_string(),
        updated: "2020-01-01T00:00:00Z".into(),
        expires: None,
        body: "Permanent".into(),
    };
    let before = fixture.commit_count()?;
    let result = fixture.writer().commit(
        &human(),
        &human_grant(),
        &common::request(
            Op::ContextSet,
            vec![common::write("context/z-notes.md", document.to_markdown()?)],
        ),
    )?;
    assert_commit(&fixture, before, &result, Op::ContextSet)?;
    set(&fixture, "a-notes", "First", None, Clock::System)?;
    let entries = context::all(&fixture.space, &human(), &human_grant())?;
    assert_eq!(
        entries
            .iter()
            .map(|entry| entry.key.as_str())
            .collect::<Vec<_>>(),
        ["a-notes", "z-notes"]
    );
    assert!(!entries[1].is_expired(jiff::Timestamp::now()));
    Ok(())
}

#[test]
fn context_delete_preflights_every_key_before_publication() -> TestResult {
    let fixture = Fixture::initialized()?;
    set(&fixture, "keep", "Present", None, Clock::System)?;
    let head = fixture.head()?;
    for keys in [
        &["keep", "missing"][..],
        &["keep", "keep"],
        &["keep", "../escape"],
        &[],
    ] {
        assert!(context::delete(&fixture.space, keys, &human(), &human_grant()).is_err());
        assert_eq!(fixture.head()?, head);
        assert!(fixture.root().join("context/keep.md").exists());
    }
    let read = Grant::new(
        common::space_id(),
        agent().identity(),
        GrantLevel::Read,
        vec![PathRule::new("context/**", RuleLevel::Read)],
        false,
    )?;
    assert!(context::get(&fixture.space, "keep", &agent(), &read)?.is_some());
    assert!(matches!(
        context::delete(&fixture.space, &["keep"], &agent(), &read),
        Err(Error::Permission {
            level: RuleLevel::Read,
            ..
        })
    ));
    assert!(matches!(
        context::set(&fixture.space, "keep", "Denied", None, &agent(), &read),
        Err(Error::Permission {
            level: RuleLevel::Read,
            ..
        })
    ));
    assert_eq!(fixture.head()?, head);
    fixture.assert_clean()
}

#[test]
fn context_system_set_and_subsecond_ttl_keep_signature_instant() -> TestResult {
    let fixture = Fixture::initialized()?;
    let before = fixture.commit_count()?;
    let result = context::set(
        &fixture.space,
        "system",
        "Now",
        None,
        &human(),
        &human_grant(),
    )?;
    assert_commit(&fixture, before, &result, Op::ContextSet)?;
    let repo = fixture.repo()?;
    let commit = repo.head()?.peel_to_commit()?;
    assert_eq!(
        commit.author().when().seconds(),
        result.value.updated.as_second()
    );
    assert_eq!(
        commit.committer().when().seconds(),
        result.value.updated.as_second()
    );
    let entry = set(
        &fixture,
        "fractional",
        "Short",
        Some(Duration::from_nanos(1)),
        common::FIXED,
    )?;
    assert_eq!(
        entry.expires.expect("expiry").as_nanosecond() - entry.updated.as_nanosecond(),
        1
    );
    Ok(())
}

#[test]
fn context_denied_malformed_files_do_not_leak_through_enumeration() -> TestResult {
    let fixture = Fixture::initialized()?;
    set(&fixture, "visible", "Readable", None, Clock::System)?;
    fs::write(fixture.root().join("context/hidden.md"), "malformed")?;
    let grant = Grant::new(
        common::space_id(),
        agent().identity(),
        GrantLevel::Read,
        vec![
            PathRule::new("context/**", RuleLevel::Read),
            PathRule::new("context/hidden.md", RuleLevel::None),
        ],
        false,
    )?;
    let head = fixture.head()?;
    let entries = context::all(&fixture.space, &agent(), &grant)?;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].key.as_str(), "visible");
    assert!(matches!(
        context::get(&fixture.space, "hidden", &agent(), &grant),
        Err(Error::Permission { .. })
    ));
    assert_eq!(fixture.head()?, head);
    Ok(())
}

#[test]
fn context_rejects_symlink_escapes_for_reads_and_writes() -> TestResult {
    let fixture = Fixture::initialized()?;
    let outside = tempfile::tempdir()?;
    common::link_dir(outside.path(), &fixture.root().join("context"))?;
    let head = fixture.head()?;
    assert!(matches!(
        context::get(&fixture.space, "notes", &human(), &human_grant()),
        Err(Error::Validation(_))
    ));
    assert!(matches!(
        context::all(&fixture.space, &human(), &human_grant()),
        Err(Error::Validation(_))
    ));
    assert!(matches!(
        context::set(
            &fixture.space,
            "notes",
            "Escape",
            None,
            &human(),
            &human_grant()
        ),
        Err(Error::Validation(_))
    ));
    assert!(matches!(
        context::delete(&fixture.space, &["notes"], &human(), &human_grant()),
        Err(Error::Validation(_))
    ));
    assert_eq!(fixture.head()?, head);
    assert_eq!(fs::read_dir(outside.path())?.count(), 0);
    Ok(())
}

fn context_bytes_at_head(fixture: &Fixture) -> TestResult<u64> {
    let repo = fixture.repo()?;
    let tree = repo.head()?.peel_to_tree()?;
    let Ok(entry) = tree.get_path(std::path::Path::new("context")) else {
        return Ok(0);
    };
    let context = repo.find_tree(entry.id())?;
    let mut total = 0;
    for entry in &context {
        if entry
            .name()
            .is_ok_and(|name| name.strip_suffix(".md").is_some())
        {
            total += u64::try_from(repo.find_blob(entry.id())?.content().len())?;
        }
    }
    Ok(total)
}

#[test]
fn concurrent_sets_respect_space_cap() -> TestResult {
    let fixture = Fixture::initialized()?;
    let entry_value = format!("{}\n", "x".repeat(65_535));
    for index in 0..30 {
        set(
            &fixture,
            &format!("entry-{index}"),
            &entry_value,
            None,
            common::FIXED,
        )?;
    }
    let overhead = fs::metadata(fixture.root().join("context/entry-0.md"))?.len() - 65_536;
    // Leave 70 KiB: one 60 KiB entry fits, two do not.
    let remaining = 2 * 1024 * 1024 - 70 * 1024 - context_bytes_at_head(&fixture)? - overhead;
    let fill = format!("{}\n", "y".repeat(usize::try_from(remaining)? - 1));
    set(&fixture, "fill", &fill, None, common::FIXED)?;
    assert_eq!(
        context_bytes_at_head(&fixture)?,
        2 * 1024 * 1024 - 70 * 1024
    );
    let before = fixture.commit_count()?;
    let value = format!("{}\n", "z".repeat(60 * 1024 - 1));
    let results: Vec<_> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..4)
            .map(|index| {
                let space = &fixture.space;
                let value = &value;
                scope.spawn(move || {
                    context::set(
                        space,
                        &format!("racer-{index}"),
                        value,
                        None,
                        &agent(),
                        &agent_grant(GrantLevel::Write),
                    )
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("set does not panic"))
            .collect()
    });
    let successes = results.iter().filter(|result| result.is_ok()).count();
    assert_eq!(successes, 1, "{results:?}");
    for result in &results {
        if let Err(error) = result {
            assert!(
                matches!(error, Error::Validation(message) if message.contains("2 MiB")),
                "{error:?}"
            );
        }
    }
    assert!(context_bytes_at_head(&fixture)? <= 2 * 1024 * 1024);
    assert_eq!(fixture.commit_count()?, before + 1);
    fixture.assert_clean()
}

fn document_at(seconds: i64, body: &str) -> TestResult<String> {
    let updated = jiff::Timestamp::from_second(seconds)?;
    let expires = jiff::Timestamp::from_second(seconds + 604_800)?;
    let canonical = ContextEntryDocument {
        key: "notes".into(),
        author: agent().identity().to_string(),
        updated: updated.to_string(),
        expires: Some(expires.to_string()),
        body: "notes\n".into(),
    }
    .to_markdown()?;
    let header = canonical
        .strip_suffix("notes\n")
        .expect("canonical body is last");
    Ok(format!("{header}{body}"))
}

#[test]
fn context_entry_values_are_canonical_on_read() -> TestResult {
    let document = ContextEntryDocument {
        key: "notes".into(),
        author: human().identity().to_string(),
        updated: "2020-01-01T00:00:00Z".into(),
        expires: None,
        body: "notes\r\n\r\n".into(),
    };
    assert_eq!(context::ContextEntry::try_from(document)?.value, "notes\n");
    let now = jiff::Timestamp::now().as_second();
    let clock = Clock::Fixed {
        seconds: now,
        offset_minutes: 0,
    };
    for body in ["notes\r\n", "notes"] {
        let fixture = Fixture::initialized()?;
        let raw = document_at(now, body)?;
        fixture.writer().commit(
            &human(),
            &human_grant(),
            &common::request(
                Op::ContextSet,
                vec![common::write("context/notes.md", raw.clone())],
            ),
        )?;
        assert_eq!(
            fs::read(fixture.root().join("context/notes.md"))?,
            raw.as_bytes()
        );
        let entry = context::get(
            &fixture.space,
            "notes",
            &agent(),
            &agent_grant(GrantLevel::Read),
        )?
        .expect("entry without expiry reached");
        assert_eq!(entry.value, "notes\n", "{body:?}");
        // Same metadata and canonical value, but the file on disk is not
        // canonical, so the set must publish a canonicalizing Commit.
        let written = set(&fixture, "notes", "notes\n", None, clock)?;
        assert_eq!(written, entry);
        assert_eq!(
            fs::read_to_string(fixture.root().join("context/notes.md"))?,
            document_at(now, "notes\n")?
        );
        let head = fixture.head()?;
        let again = context::set_with_clock(
            &fixture.space,
            "notes",
            "notes\n",
            None,
            &agent(),
            &agent_grant(GrantLevel::Write),
            clock,
        );
        assert!(
            matches!(&again, Err(Error::Validation(message)) if message == "no changes to commit"),
            "{again:?}"
        );
        assert_eq!(fixture.head()?, head);
        fixture.assert_clean()?;
    }
    Ok(())
}
