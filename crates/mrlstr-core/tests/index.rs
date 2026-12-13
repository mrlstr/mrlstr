//! Disposable projections against real SHA-256 repositories.
mod common;

use common::{Fixture, TestResult, human, human_grant, item_path, request, write};
use mrlstr_core::{
    ContextEntryDocument, Error, Field, FieldType, FieldValue, ItemInput, Kind, ListInput,
    ListSchema, Op,
    index::{Index, IndexReader, IndexState, LogicalSnapshot, ReaderFactory, SyncMode},
    item, list,
};
use ulid::Ulid;

fn index() -> TestResult<(tempfile::TempDir, Index)> {
    let dir = tempfile::tempdir()?;
    let index = Index::open_path(&dir.path().join("index.sqlite"))?;
    Ok((dir, index))
}

#[test]
fn index_equals_rebuild() -> TestResult {
    let fixture = Fixture::with_list()?;
    let (dir, mut index) = index()?;
    index.sync_space(&fixture.space)?;
    seed_all_fields(&fixture, &mut index)?;
    for title in ["Second", "Third"] {
        let result = fixture.writer().commit(
            &human(),
            &human_grant(),
            &request(
                Op::UpdateItems,
                vec![write(&item_path("reading"), common::item(title))],
            ),
        )?;
        index.after_write(&fixture.space, &result)?;
    }
    let before = index.logical_rows()?;
    drop(index);
    std::fs::remove_file(dir.path().join("index.sqlite"))?;
    let mut rebuilt = Index::open_path(&dir.path().join("index.sqlite"))?;
    rebuilt.rebuild_space(&fixture.space)?;
    assert_eq!(before, rebuilt.logical_rows()?);
    Ok(())
}

#[test]
fn dirty_capture_skips_temporary_filenames_and_projects_valid_edits() -> TestResult {
    let fixture = Fixture::with_list()?;
    let (_dir, mut index) = index()?;
    index.sync_space(&fixture.space)?;
    let temporary = "lists/reading/items/.tmp123";
    std::fs::write(fixture.root().join(temporary), b"unfinished bytes")?;
    std::fs::write(
        fixture.root().join(item_path("reading")),
        common::item("External"),
    )?;
    let report = index.sync_space(&fixture.space)?;
    assert!(report.dirty_worktree);
    assert_eq!(report.ignored, vec![temporary]);
    assert_eq!(
        index
            .item(common::space_id(), common::ITEM_ID.parse()?)?
            .ok_or("missing Item")?
            .title,
        "External"
    );
    Ok(())
}

const CIPHERTEXT: &str = "age:reserved-index-test-envelope";

#[expect(
    clippy::too_many_lines,
    reason = "one fixture covers all nine Field kinds and presence/absence of Secret Fields"
)]
fn seed_all_fields(fixture: &Fixture, index: &mut Index) -> TestResult<Ulid> {
    let types = [
        ("text", FieldType::Text, FieldValue::Text("Words".into())),
        ("number", FieldType::Number, FieldValue::Number(42.into())),
        (
            "date",
            FieldType::Date,
            FieldValue::Date("2026-12-12".into()),
        ),
        (
            "select",
            FieldType::Select,
            FieldValue::Select("reading".into()),
        ),
        (
            "multi",
            FieldType::Multiselect,
            FieldValue::Multiselect(vec!["one".into(), "two".into()]),
        ),
        ("check", FieldType::Checkbox, FieldValue::Checkbox(true)),
        (
            "url",
            FieldType::Url,
            FieldValue::Url("https://example.com".into()),
        ),
        ("rating", FieldType::Rating, FieldValue::Rating(5.into())),
        (
            "relation",
            FieldType::Relation,
            FieldValue::Relation(vec![common::ITEM_ID.parse()?]),
        ),
    ];
    let mut fields: Vec<_> = types
        .iter()
        .map(|(key, ty, _)| Field {
            key: (*key).into(),
            name: (*key).into(),
            field_type: *ty,
            options: None,
            sort: Some("a0".into()),
            secret: false,
        })
        .collect();
    for key in ["private_note", "absent_secret"] {
        fields.push(Field {
            key: key.into(),
            name: key.into(),
            field_type: FieldType::Text,
            options: None,
            sort: None,
            secret: true,
        });
    }
    let created = list::create(
        &fixture.space,
        ListInput {
            completable: false,
            name: "All fields".into(),
            kind: Kind::Checklist,
            fields,
            commit_template: None,
        },
        &human(),
        &human_grant(),
    )?;
    index.after_write(&fixture.space, &created)?;
    let list_id = created.value.manifest.id;
    let added = item::add(
        &fixture.space,
        list_id,
        vec![ItemInput {
            title: "Every kind".into(),
            done: Some(false),
            parent: Some(common::ITEM_ID.parse()?),
            fields: types
                .into_iter()
                .map(|(key, _, value)| (key.into(), value))
                .collect(),
            body: "Notes.\n".into(),
        }],
        &human(),
        &human_grant(),
    )?;
    index.after_write(&fixture.space, &added)?;
    let mut document = added.value[0].clone();
    document.fields.insert(
        "private_note".into(),
        FieldValue::SecretEnvelope(CIPHERTEXT.into()),
    );
    let context = ContextEntryDocument {
        key: "reading-notes".into(),
        author: human().identity().to_string(),
        updated: "2026-12-11T09:00:00Z".into(),
        expires: Some("2026-12-18T09:00:00Z".into()),
        body: "Shared notes.\n".into(),
    };
    let committed = fixture.writer().commit(
        &human(),
        &human_grant(),
        &request(
            Op::UpdateItems,
            vec![
                write(
                    &format!("lists/all-fields/items/{}.md", document.id),
                    document.to_markdown(&created.value.manifest)?,
                ),
                write("context/reading-notes.md", context.to_markdown()?),
            ],
        ),
    )?;
    index.after_write(&fixture.space, &committed)?;
    Ok(list_id)
}

#[test]
fn secret_fields_presence_only() -> TestResult {
    let fixture = Fixture::with_list()?;
    let (_dir, mut index) = index()?;
    index.sync_space(&fixture.space)?;
    let list_id = seed_all_fields(&fixture, &mut index)?;
    let snapshot = index.logical_rows()?;
    let dump = format!("{snapshot:?}");
    for forbidden in [CIPHERTEXT, "reserved-index-test-envelope"] {
        assert!(!dump.contains(forbidden));
    }
    let rows = &snapshot.tables["item_fields"];
    for (key, present) in [("private_note", 1), ("absent_secret", 0)] {
        let row = rows
            .iter()
            .find(|row| row["key"] == key)
            .ok_or("missing secret row")?;
        assert_eq!(row["kind"], "secret");
        assert_eq!(row["bool_value"], present);
        for column in ["text_value", "num_value", "date_value"] {
            assert!(row[column].is_null());
        }
    }
    let indexed = index
        .items_in_list(common::space_id(), list_id)?
        .pop()
        .ok_or("missing item")?;
    let fields: serde_json::Value = serde_json::from_str(&indexed.fields_json)?;
    assert_eq!(fields["private_note"], serde_json::json!({"present":true}));
    assert_eq!(
        fields["absent_secret"],
        serde_json::json!({"present":false})
    );
    assert_eq!(fields["number"], 42);
    assert_eq!(fields["parent"], common::ITEM_ID);
    assert_eq!(
        index.context_entries(common::space_id())?[0]["body"],
        "Shared notes.\n"
    );
    let plaintext = "private plaintext sentinel";
    let malformed =
        std::fs::read_to_string(fixture.root().join(&indexed.path))?.replace(CIPHERTEXT, plaintext);
    fixture.writer().commit(
        &human(),
        &human_grant(),
        &request(Op::UpdateItems, vec![write(&indexed.path, malformed)]),
    )?;
    assert!(matches!(
        index.sync_space(&fixture.space),
        Err(Error::IndexParse { .. })
    ));
    assert_invalidated(&snapshot, &index)?;
    assert!(!format!("{:?}", index.logical_rows()?).contains(plaintext));
    Ok(())
}

#[test]
fn schema_rename_move_and_delete_equal_rebuild() -> TestResult {
    let fixture = Fixture::with_list()?;
    let (_dir, mut index) = index()?;
    index.sync_space(&fixture.space)?;
    let list_id = seed_all_fields(&fixture, &mut index)?;
    let current = list::get(&fixture.space, list_id, &human(), &human_grant())?;
    let mut fields = current.manifest.fields;
    fields.push(Field {
        key: "later".into(),
        name: "Later".into(),
        field_type: FieldType::Text,
        options: None,
        sort: None,
        secret: false,
    });
    let result = list::update_schema(
        &fixture.space,
        list_id,
        ListSchema {
            completable: false,
            name: None,
            fields,
            commit_template: None,
        },
        &human(),
        &human_grant(),
    )?;
    index.after_write(&fixture.space, &result)?;
    let result = list::rename(&fixture.space, list_id, "Renamed", &human(), &human_grant())?;
    index.after_write(&fixture.space, &result)?;
    let before = index.logical_rows()?;
    index.rebuild_space(&fixture.space)?;
    assert_eq!(before, index.logical_rows()?);
    let result = list::delete(&fixture.space, list_id, &human(), &human_grant())?;
    index.after_write(&fixture.space, &result)?;
    let before = index.logical_rows()?;
    index.rebuild_space(&fixture.space)?;
    assert_eq!(before, index.logical_rows()?);
    assert_eq!(index.lists_in_space(common::space_id())?.len(), 1);
    Ok(())
}

#[test]
fn rebuild_retries_when_head_moves() -> TestResult {
    let fixture = Fixture::with_list()?;
    let (_dir, mut index) = index()?;
    let mut attempts = 0;
    index.rebuild_space_with_hook(&fixture.space, || {
        attempts += 1;
        if attempts == 1 {
            fixture
                .writer()
                .commit(
                    &human(),
                    &human_grant(),
                    &request(
                        Op::UpdateItems,
                        vec![write(&item_path("reading"), common::item("Moved"))],
                    ),
                )
                .expect("hook commit");
        }
    })?;
    assert_eq!(attempts, 2);
    let before = index.logical_rows()?;
    index.rebuild_space(&fixture.space)?;
    assert_eq!(before, index.logical_rows()?);
    Ok(())
}

#[test]
fn failed_parse_keeps_previous_index() -> TestResult {
    let fixture = Fixture::with_list()?;
    let (_dir, mut index) = index()?;
    index.sync_space(&fixture.space)?;
    let before = index.logical_rows()?;
    fixture.writer().commit(
        &human(),
        &human_grant(),
        &request(
            Op::UpdateItems,
            vec![write(&item_path("reading"), b"broken".to_vec())],
        ),
    )?;
    assert!(
        matches!(index.sync_space(&fixture.space), Err(Error::IndexParse {path, ..}) if path == item_path("reading"))
    );
    assert_invalidated(&before, &index)?;
    fixture.writer().commit(
        &human(),
        &human_grant(),
        &request(
            Op::UpdateItems,
            vec![write(&item_path("reading"), common::item("Fixed"))],
        ),
    )?;
    assert_eq!(index.sync_space(&fixture.space)?.mode, SyncMode::Rebuild);
    assert_eq!(
        index
            .item(common::space_id(), common::ITEM_ID.parse()?)?
            .ok_or("missing item")?
            .title,
        "Fixed"
    );
    let meta = &index.logical_rows()?.tables["meta"];
    assert_eq!(meta[0]["head_oid"], fixture.head()?);
    Ok(())
}

/// Rows still serve the previous projection, but no HEAD claims to match it.
fn assert_invalidated(before: &LogicalSnapshot, index: &Index) -> TestResult {
    let mut after = index.logical_rows()?;
    let meta = after.tables.remove("meta").ok_or("missing meta")?;
    let mut expected = before.clone();
    let old_meta = expected.tables.remove("meta").ok_or("missing meta")?;
    assert_eq!(expected, after);
    assert_eq!(meta.len(), old_meta.len());
    for row in meta {
        assert!(row["head_oid"].is_null(), "{row:?}");
        assert_eq!(row["state"], "stale");
        assert_eq!(
            index.reader_factory().open()?.state(common::space_id())?,
            IndexState::Stale
        );
    }
    Ok(())
}

#[test]
fn incremental_sync_of_one_added_item_touches_one_row() -> TestResult {
    let fixture = Fixture::with_list()?;
    let (dir, mut index) = index()?;
    let list_id: Ulid = common::LIST_TOML
        .split('"')
        .nth(1)
        .ok_or("missing list id")?
        .parse()?;
    let inputs = (0..2_000)
        .map(|n| ItemInput {
            title: format!("Item {n}"),
            ..ItemInput::default()
        })
        .collect();
    item::add(&fixture.space, list_id, inputs, &human(), &human_grant())?;
    index.sync_space(&fixture.space)?;
    let observer = rusqlite::Connection::open(dir.path().join("index.sqlite"))?;
    observer.execute_batch(
        "CREATE TABLE touched(op TEXT, id TEXT);
         CREATE TRIGGER touched_insert AFTER INSERT ON items BEGIN INSERT INTO touched VALUES ('insert', NEW.id); END;
         CREATE TRIGGER touched_update AFTER UPDATE ON items BEGIN INSERT INTO touched VALUES ('update', OLD.id); END;
         CREATE TRIGGER touched_delete AFTER DELETE ON items BEGIN INSERT INTO touched VALUES ('delete', OLD.id); END;",
    )?;
    let added = item::add(
        &fixture.space,
        list_id,
        vec![ItemInput {
            title: "Newest".into(),
            ..ItemInput::default()
        }],
        &human(),
        &human_grant(),
    )?;
    let new_id = added.value[0].id.to_string();
    let report = index.after_write(&fixture.space, &added)?;
    assert!(matches!(report.mode, SyncMode::Incremental { ref paths } if paths.len() == 1));
    let touched = observer
        .prepare("SELECT op, id FROM touched")?
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(touched, vec![("insert".to_owned(), new_id)]);
    assert_eq!(
        index.items_in_list(common::space_id(), list_id)?.len(),
        2_002
    );
    Ok(())
}
#[test]
fn incremental_sync_touches_only_changed_paths() -> TestResult {
    let fixture = Fixture::with_list()?;
    let (dir, mut index) = index()?;
    index.sync_space(&fixture.space)?;
    seed_all_fields(&fixture, &mut index)?;
    let observer = rusqlite::Connection::open(dir.path().join("index.sqlite"))?;
    observer.execute_batch(&format!(
        "CREATE TRIGGER reject_unrelated_delete BEFORE DELETE ON items
         WHEN OLD.id <> '{}' BEGIN SELECT RAISE(FAIL, 'unrelated row touched'); END;
         CREATE TRIGGER reject_unrelated_update BEFORE UPDATE ON items
         WHEN OLD.id <> '{}' BEGIN SELECT RAISE(FAIL, 'unrelated row touched'); END;",
        common::ITEM_ID,
        common::ITEM_ID,
    ))?;
    fixture.writer().commit(
        &human(),
        &human_grant(),
        &request(
            Op::UpdateItems,
            vec![write(&item_path("reading"), common::item("Changed"))],
        ),
    )?;
    let report = index.sync_space(&fixture.space)?;
    assert_eq!(
        report.mode,
        SyncMode::Incremental {
            paths: vec![item_path("reading")]
        }
    );
    assert_eq!(
        index
            .item(common::space_id(), common::ITEM_ID.parse()?)?
            .ok_or("missing item")?
            .title,
        "Changed"
    );
    assert_eq!(index.sync_space(&fixture.space)?.mode, SyncMode::NoOp);
    Ok(())
}

#[test]
fn failed_list_parse_keeps_previous_index() -> TestResult {
    let fixture = Fixture::with_list()?;
    let (_dir, mut index) = index()?;
    index.sync_space(&fixture.space)?;
    let before = index.logical_rows()?;
    fixture.writer().commit(
        &human(),
        &human_grant(),
        &request(
            Op::UpdateListSchema,
            vec![write("lists/reading/_list.toml", "bad TOML")],
        ),
    )?;
    assert!(
        matches!(index.sync_space(&fixture.space), Err(Error::IndexParse {path, ..}) if path == "lists/reading/_list.toml")
    );
    assert_invalidated(&before, &index)?;
    Ok(())
}

#[test]
fn rebuild_stops_after_three_head_changes() -> TestResult {
    let fixture = Fixture::with_list()?;
    let (_dir, mut index) = index()?;
    index.sync_space(&fixture.space)?;
    let before = index.logical_rows()?;
    let mut attempts = 0;
    let result = index.rebuild_space_with_hook(&fixture.space, || {
        attempts += 1;
        fixture
            .writer()
            .commit(
                &human(),
                &human_grant(),
                &request(
                    Op::UpdateItems,
                    vec![write(
                        &item_path("reading"),
                        common::item(&format!("Attempt {attempts}")),
                    )],
                ),
            )
            .expect("hook commit");
    });
    assert!(
        matches!(result, Err(Error::Validation(message)) if message == "head moved during rebuild")
    );
    assert_eq!(attempts, 3);
    assert_invalidated(&before, &index)?;
    Ok(())
}

#[test]
fn dirty_rebuild_retries_same_path_edit() -> TestResult {
    let fixture = Fixture::with_list()?;
    let (_dir, mut index) = index()?;
    std::fs::write(
        fixture.root().join(item_path("reading")),
        common::item("External one"),
    )?;
    let mut attempts = 0;
    let report = index.rebuild_space_with_hook(&fixture.space, || {
        attempts += 1;
        if attempts == 1 {
            std::fs::write(
                fixture.root().join(item_path("reading")),
                common::item("External two"),
            )
            .expect("external edit");
        }
    })?;
    assert!(report.dirty_worktree);
    assert_eq!(attempts, 2);
    assert_eq!(
        index
            .item(common::space_id(), common::ITEM_ID.parse()?)?
            .ok_or("missing Item")?
            .title,
        "External two"
    );
    Ok(())
}

#[test]
fn non_ancestor_head_forces_rebuild() -> TestResult {
    let fixture = Fixture::with_list()?;
    let (_dir, mut index) = index()?;
    index.sync_space(&fixture.space)?;
    let repo = fixture.repo()?;
    let parent = repo.head()?.peel_to_commit()?.parent(0)?;
    repo.reset(parent.as_object(), git2::ResetType::Hard, None)?;
    assert_eq!(index.sync_space(&fixture.space)?.mode, SyncMode::Rebuild);
    assert_eq!(index.lists_in_space(common::space_id())?.len(), 0);
    Ok(())
}

#[test]
fn meta_tracks_head_oid_per_space() -> TestResult {
    let first = Fixture::with_list()?;
    let second = Fixture::initialized()?;
    let second_id = Ulid::generate();
    // A clone gets a new immutable Space id; seed it before opening the handle.
    let manifest = common::SPACE_TOML.replace(common::SPACE_ID, &second_id.to_string());
    let repo = second.repo()?;
    let head = repo.head()?.peel_to_commit()?;
    let mut builder = repo.treebuilder(Some(&head.tree()?))?;
    builder.insert("_space.toml", repo.blob(manifest.as_bytes())?, 0o100_644)?;
    let signature = human().signature(common::FIXED)?;
    repo.commit(
        Some("HEAD"),
        &signature,
        &signature,
        "Clone Space identity",
        &repo.find_tree(builder.write()?)?,
        &[&head],
    )?;
    std::fs::write(second.root().join("_space.toml"), manifest)?;
    let tree = repo.head()?.peel_to_tree()?;
    let mut git_index = repo.index()?;
    git_index.read_tree(&tree)?;
    git_index.write()?;
    let reopened = mrlstr_core::Space::open(second.root())?;
    let grant = mrlstr_core::Grant::implicit_human(second_id, human().identity())?;
    mrlstr_core::Writer::new(&reopened).commit(
        &human(),
        &grant,
        &request(
            Op::CreateList,
            vec![
                write("lists/reading/_list.toml", common::LIST_TOML),
                write(&item_path("reading"), common::item("Cloned identity")),
            ],
        ),
    )?;
    let (_dir, mut index) = index()?;
    index.sync_space(&first.space)?;
    index.sync_space(&reopened)?;
    assert_eq!(
        index
            .item(common::space_id(), common::ITEM_ID.parse()?)?
            .ok_or("missing first")?
            .title,
        "First"
    );
    assert_eq!(
        index
            .item(second_id, common::ITEM_ID.parse()?)?
            .ok_or("missing clone")?
            .title,
        "Cloned identity"
    );
    let first_head = first.head()?;
    let second_head = second.head()?;
    let meta = &index.logical_rows()?.tables["meta"];
    for (id, oid) in [(common::space_id(), first_head), (second_id, second_head)] {
        let row = meta
            .iter()
            .find(|row| row["space_id"] == id.to_string())
            .ok_or("missing meta")?;
        assert_eq!(row["head_oid"], oid);
        assert_eq!(oid.len(), 64);
        assert!(oid.bytes().all(|b| b.is_ascii_hexdigit()));
    }
    let result = first.writer().commit(
        &human(),
        &human_grant(),
        &request(
            Op::UpdateItems,
            vec![write(&item_path("reading"), common::item("New head"))],
        ),
    )?;
    index.after_write(&first.space, &result)?;
    let meta = &index.logical_rows()?.tables["meta"];
    assert_eq!(
        meta.iter()
            .find(|row| row["space_id"] == second_id.to_string())
            .ok_or("missing meta")?["head_oid"],
        second.head()?
    );
    Ok(())
}

#[test]
fn dirty_worktree_rebuild_reports_state() -> TestResult {
    let fixture = Fixture::with_list()?;
    let (_dir, mut index) = index()?;
    index.sync_space(&fixture.space)?;
    let head = fixture.head()?;
    std::fs::write(
        fixture.root().join(item_path("reading")),
        common::item("External"),
    )?;
    let report = index.sync_space(&fixture.space)?;
    assert!(report.dirty_worktree);
    assert_eq!(index.state(common::space_id())?, IndexState::Dirty);
    assert_eq!(
        index.reader_factory().open()?.state(common::space_id())?,
        IndexState::Dirty
    );
    assert_eq!(report.external_changes, vec![item_path("reading")]);
    assert_eq!(
        index
            .item(common::space_id(), common::ITEM_ID.parse()?)?
            .ok_or("missing item")?
            .title,
        "External"
    );
    assert_eq!(fixture.head()?, head);
    std::fs::write(
        fixture.root().join(item_path("reading")),
        common::item("First"),
    )?;
    assert!(!index.sync_space(&fixture.space)?.dirty_worktree);
    assert_eq!(
        index.state(common::space_id())?,
        IndexState::Committed {
            head: Some(head.parse()?)
        }
    );
    assert_eq!(
        index
            .item(common::space_id(), common::ITEM_ID.parse()?)?
            .ok_or("missing item")?
            .title,
        "First"
    );
    Ok(())
}

#[test]
fn index_format_mismatch_rebuilds() -> TestResult {
    let fixture = Fixture::with_list()?;
    let (dir, mut index) = index()?;
    index.sync_space(&fixture.space)?;
    let before = index.logical_rows()?;
    drop(index);
    let path = dir.path().join("index.sqlite");
    let conn = rusqlite::Connection::open(&path)?;
    conn.pragma_update(None, "user_version", 999)?;
    drop(conn);
    let mut index = Index::open_path(&path)?;
    assert_eq!(index.spaces()?.len(), 0);
    index.sync_space(&fixture.space)?;
    assert_eq!(before, index.logical_rows()?);
    Ok(())
}

/// A Profile whose private state is under the real home, as `Profile::open` requires.
fn profile_fixture() -> TestResult<(
    tempfile::TempDir,
    tempfile::TempDir,
    mrlstr_core::profile::Profile,
)> {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .ok_or("missing home")?;
    let private = std::path::PathBuf::from(home).join(".mrlstr");
    std::fs::create_dir_all(&private)?;
    let state = tempfile::Builder::new()
        .prefix("index-test-")
        .tempdir_in(private)?;
    let data_root = tempfile::tempdir()?;
    let data = data_root
        .path()
        .join(state.path().file_name().ok_or("missing state name")?);
    let profile = mrlstr_core::profile::create(
        &data,
        mrlstr_core::Author {
            name: "Alex".into(),
            email: "alex@laptop".into(),
        },
    )?;
    assert_eq!(profile.paths().state, state.path());
    Ok((state, data_root, profile))
}

fn create_space(
    profile: &mut mrlstr_core::profile::Profile,
    name: &str,
) -> TestResult<mrlstr_core::Space> {
    let actor = mrlstr_core::Actor::human(profile.manifest());
    let created = mrlstr_core::space::create(
        profile,
        mrlstr_core::SpaceInput {
            name: name.into(),
            icon: "home".into(),
            color: "blue".into(),
            confirm_deletes: true,
        },
        &actor,
    )?;
    let space = created.value;
    let grant =
        mrlstr_core::Grant::implicit_human(space.id().ok_or("missing id")?, actor.identity())?;
    list::create(
        &space,
        ListInput {
            completable: false,
            name: "Reading".into(),
            kind: Kind::Checklist,
            fields: vec![],
            commit_template: None,
        },
        &actor,
        &grant,
    )?;
    Ok(space)
}

#[test]
fn removed_spaces_are_reconciled_on_open() -> TestResult {
    let (state, _data, mut profile) = profile_fixture()?;
    let home = create_space(&mut profile, "Home")?;
    let work = create_space(&mut profile, "Work")?;
    let home_id = home.id().ok_or("missing id")?.to_string();
    drop(Index::open(&profile)?);
    profile.update(|manifest| {
        manifest.spaces.retain(|space| space.slug != "home");
        Ok(())
    })?;
    std::fs::remove_dir_all(home.root())?;
    drop(home);
    let index = Index::open(&profile)?;
    let snapshot = index.logical_rows()?;
    for (table, rows) in &snapshot.tables {
        for row in rows {
            for column in ["id", "space_id"] {
                assert_ne!(
                    row.get(column).and_then(|value| value.as_str()),
                    Some(home_id.as_str()),
                    "{table}"
                );
            }
        }
    }
    let path = state.path().join("index.sqlite");
    drop(index);
    for suffix in ["", "-wal", "-shm"] {
        let file = std::path::PathBuf::from(format!("{}{suffix}", path.display()));
        if file.exists() {
            std::fs::remove_file(file)?;
        }
    }
    assert_eq!(snapshot, Index::open(&profile)?.logical_rows()?);
    drop(Index::open(&profile)?);
    profile.update(|manifest| {
        manifest.spaces.retain(|space| space.slug != "work");
        Ok(())
    })?;
    // Removing a Space keeps an open handle's rows until reconciled; a reused
    // slug used to collide with them.
    let mut index = Index::open_path(&path)?;
    index.sync_space(&work)?;
    std::fs::remove_dir_all(work.root())?;
    let reused = create_space(&mut profile, "Work")?;
    assert_eq!(
        reused.root().file_name(),
        Some(std::ffi::OsStr::new("work"))
    );
    index.reconcile(&profile)?;
    let slugs: Vec<_> = index
        .spaces()?
        .into_iter()
        .map(|row| row["slug"].clone())
        .collect();
    assert_eq!(slugs, vec![serde_json::json!("work")]);
    assert_eq!(index.sync_space(&reused)?.mode, SyncMode::NoOp);
    Ok(())
}

#[test]
fn profile_open_rebuilds_missing_stale_and_future_index() -> TestResult {
    let (state, _data, mut profile) = profile_fixture()?;
    let actor = mrlstr_core::Actor::human(profile.manifest());
    let created = mrlstr_core::space::create(
        &mut profile,
        mrlstr_core::SpaceInput {
            name: "Home".into(),
            icon: "home".into(),
            color: "blue".into(),
            confirm_deletes: true,
        },
        &actor,
    )?;
    let mut index = Index::open(&profile)?;
    let space = created.value;
    assert_eq!(index.sync_space(&space)?.mode, SyncMode::NoOp);
    let grant =
        mrlstr_core::Grant::implicit_human(space.id().ok_or("missing id")?, actor.identity())?;
    let result = list::create(
        &space,
        ListInput {
            completable: false,
            name: "Reading".into(),
            kind: Kind::Checklist,
            fields: vec![],
            commit_template: None,
        },
        &actor,
        &grant,
    )?;
    drop(index);
    let index = Index::open(&profile)?;
    assert_eq!(index.lists_in_space(grant.space_id())?.len(), 1);
    let before = index.logical_rows()?;
    let path = state.path().join("index.sqlite");
    drop(index);
    let connection = rusqlite::Connection::open(&path)?;
    connection.execute_batch(
        "CREATE TABLE future_table(value TEXT REFERENCES spaces(id)); PRAGMA user_version=999;",
    )?;
    drop(connection);
    let index = Index::open(&profile)?;
    assert_eq!(before, index.logical_rows()?);
    assert_eq!(
        index.lists_in_space(grant.space_id())?[0]["id"],
        result.value.manifest.id.to_string()
    );
    let connection = rusqlite::Connection::open(path)?;
    assert_eq!(
        connection.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name='future_table'",
            [],
            |row| row.get::<_, i64>(0)
        )?,
        0
    );
    Ok(())
}

#[test]
fn reader_handles_share_the_read_set_and_outlive_the_writer() -> TestResult {
    fn send<T: Send>() {}
    fn factory_traits<T: Clone + Send + Sync>() {}
    send::<IndexReader>();
    factory_traits::<ReaderFactory>();
    let fixture = Fixture::with_list()?;
    let (_dir, mut index) = index()?;
    index.sync_space(&fixture.space)?;
    let factory = index.reader_factory();
    let reader = factory.open()?;
    let list = mrlstr_core::ListManifest::parse(common::LIST_TOML)?.id;
    assert_eq!(
        reader.items_in_list(common::space_id(), list)?,
        index.items_in_list(common::space_id(), list)?
    );
    assert_eq!(
        reader.item(common::space_id(), common::ITEM_ID.parse()?)?,
        index.item(common::space_id(), common::ITEM_ID.parse()?)?
    );
    assert_eq!(
        reader.lists_in_space(common::space_id())?,
        index.lists_in_space(common::space_id())?
    );
    assert_eq!(reader.spaces()?, index.spaces()?);
    assert_eq!(
        reader.context_entries(common::space_id())?,
        index.context_entries(common::space_id())?
    );
    assert_eq!(reader.logical_rows()?, index.logical_rows()?);
    assert!(matches!(
        reader.state(Ulid::generate()),
        Err(Error::NotFound)
    ));
    let expected = IndexState::Committed {
        head: Some(fixture.head()?.parse()?),
    };
    assert_eq!(reader.state(common::space_id())?, expected);
    let encoded = serde_json::to_string(&expected)?;
    assert_eq!(serde_json::from_str::<IndexState>(&encoded)?, expected);
    drop(reader);
    drop(index);
    assert_eq!(factory.open()?.state(common::space_id())?, expected);
    Ok(())
}

#[test]
fn reader_rejects_format_one_without_rebuilding() -> TestResult {
    let (dir, index) = index()?;
    let factory = index.reader_factory();
    drop(index);
    let connection = rusqlite::Connection::open(dir.path().join("index.sqlite"))?;
    connection.pragma_update(None, "user_version", 1)?;
    assert!(
        matches!(factory.open(), Err(Error::Validation(message)) if message.contains('1') && message.contains('2'))
    );
    assert_eq!(
        connection.pragma_query_value(None, "user_version", |row| row.get::<_, u32>(0))?,
        1
    );
    Ok(())
}

#[test]
fn idle_reader_does_not_block_checkpoints() -> TestResult {
    let fixture = Fixture::with_list()?;
    let (dir, mut index) = index()?;
    index.sync_space(&fixture.space)?;
    let reader = index.reader_factory().open()?;
    reader.logical_rows()?;
    index.rebuild_space(&fixture.space)?;
    let connection = rusqlite::Connection::open(dir.path().join("index.sqlite"))?;
    let (busy, log, checkpointed) =
        connection.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })?;
    assert_eq!((busy, log, checkpointed), (0, 0, 0));
    assert_eq!(reader.spaces()?.len(), 1);
    Ok(())
}

#[test]
fn readers_complete_during_a_parked_rebuild() -> TestResult {
    let elapsed = common::reader_contention(300)?;
    // This is a debug-build liveness bound, not a performance budget.
    assert!(elapsed < std::time::Duration::from_secs(10), "{elapsed:?}");
    Ok(())
}

#[test]
fn reconcile_rebuilds_dirty_and_stale_even_with_matching_head() -> TestResult {
    let (state, _data, mut profile) = profile_fixture()?;
    let space = create_space(&mut profile, "Home")?;
    let id = space.id().ok_or("missing id")?;
    let mut index = Index::open(&profile)?;
    let connection = rusqlite::Connection::open(state.path().join("index.sqlite"))?;
    for state in ["dirty", "stale"] {
        connection.execute("UPDATE meta SET state=?1", [state])?;
        connection.execute("UPDATE lists SET name='incorrect'", [])?;
        index.reconcile(&profile)?;
        assert_eq!(index.lists_in_space(id)?[0]["name"], "Reading");
        assert!(matches!(
            index.state(id)?,
            IndexState::Committed { head: Some(_) }
        ));
    }
    Ok(())
}

#[test]
fn format_one_profile_rebuilds_once_with_format_two_columns() -> TestResult {
    let (state, _data, mut profile) = profile_fixture()?;
    let space = create_space(&mut profile, "Home")?;
    let id = space.id().ok_or("missing id")?;
    let actor = mrlstr_core::Actor::human(profile.manifest());
    let grant = mrlstr_core::Grant::implicit_human(id, actor.identity())?;
    let list = list::all(&space, &actor, &grant)?.remove(0).manifest.id;
    item::add(
        &space,
        list,
        vec![ItemInput {
            title: "First".into(),
            ..ItemInput::default()
        }],
        &actor,
        &grant,
    )?;
    let path = state.path().join("index.sqlite");
    let connection = rusqlite::Connection::open(&path)?;
    let old_schema = include_str!("../src/index/schema.sql")
        .replace(
            "  completable INTEGER NOT NULL CHECK (completable IN (0, 1)),\n",
            "",
        )
        .replace("created_instant TEXT NOT NULL, ", "")
        .replace(
            ",\n  state TEXT NOT NULL CHECK (state IN ('committed', 'dirty', 'stale'))",
            "",
        );
    connection.execute_batch(&old_schema)?;
    connection.pragma_update(None, "user_version", 1)?;
    drop(connection);
    let mut index = Index::open(&profile)?;
    assert_eq!(index.lists_in_space(id)?[0]["completable"], 1);
    let indexed = index.items_in_list(id, list)?.remove(0);
    assert_eq!(indexed.created_instant.len(), 30);
    assert!(indexed.created_instant.ends_with('Z'));
    assert_eq!(index.logical_rows()?.tables["meta"][0]["format"], 2);
    assert_eq!(index.sync_space(&space)?.mode, SyncMode::NoOp);
    let before = index.logical_rows()?;
    drop(index);
    assert_eq!(Index::open(&profile)?.logical_rows()?, before);
    Ok(())
}

#[test]
fn unborn_branch_is_committed_without_head() -> TestResult {
    let dir = tempfile::tempdir()?;
    mrlstr_core::repository::init(dir.path())?;
    std::fs::write(dir.path().join("_space.toml"), common::SPACE_TOML)?;
    let space = mrlstr_core::Space::open(dir.path())?;
    let (_state, mut index) = index()?;
    index.sync_space(&space)?;
    assert_eq!(
        index.state(space.id().ok_or("missing id")?)?,
        IndexState::Committed { head: None }
    );
    assert_eq!(
        index.reader_factory().open()?.state(common::space_id())?,
        IndexState::Committed { head: None }
    );
    std::fs::write(
        dir.path().join("_space.toml"),
        common::SPACE_TOML.replace("Home", "Renamed"),
    )?;
    assert_eq!(index.sync_space(&space)?.mode, SyncMode::Rebuild);
    assert_eq!(index.spaces()?[0]["name"], "Renamed");
    std::fs::create_dir_all(dir.path().join("lists/reading"))?;
    std::fs::write(
        dir.path().join("lists/reading/_list.toml"),
        common::LIST_TOML,
    )?;
    index.sync_space(&space)?;
    assert_eq!(index.state(common::space_id())?, IndexState::Dirty);
    Ok(())
}

#[test]
fn created_instant_normalizes_canonical_created_and_orders_variable_precision() -> TestResult {
    let fixture = Fixture::with_list()?;
    let (state, mut index) = index()?;
    let dates = [
        "2026-12-12T00:00:00Z",
        "2026-12-12T00:00:00.1Z",
        "2026-12-12T00:00:00.000000001Z",
    ];
    let mut changes = Vec::new();
    for date in dates {
        let id = Ulid::generate();
        let bytes = String::from_utf8(common::item("Precision"))?
            .replace(common::ITEM_ID, &id.to_string())
            .replace("2026-12-11T09:00:00Z", date);
        changes.push(write(&format!("lists/reading/items/{id}.md"), bytes));
    }
    // M1 parsing canonicalises `created` through jiff before the index
    // projects it, so `created` is the canonical spelling, not the file's
    // bytes: jiff drops trailing fractional zeros, printing `.100Z` as `.1Z`.
    let trailing = Ulid::generate();
    let bytes = String::from_utf8(common::item("Trailing zeros"))?
        .replace(common::ITEM_ID, &trailing.to_string())
        .replace("2026-12-11T09:00:00Z", "2026-12-12T00:00:00.100Z");
    changes.push(write(&format!("lists/reading/items/{trailing}.md"), bytes));
    fixture
        .writer()
        .commit(&human(), &human_grant(), &request(Op::UpdateItems, changes))?;
    index.sync_space(&fixture.space)?;
    let connection = rusqlite::Connection::open(state.path().join("index.sqlite"))?;
    let dates = connection
        .prepare("SELECT created FROM items WHERE title='Precision' ORDER BY created_instant")?
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(
        dates,
        [
            "2026-12-12T00:00:00Z",
            "2026-12-12T00:00:00.000000001Z",
            "2026-12-12T00:00:00.1Z"
        ]
    );
    let (created, created_instant) = connection.query_row(
        "SELECT created,created_instant FROM items WHERE title='Trailing zeros'",
        [],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
    )?;
    assert_eq!(created, "2026-12-12T00:00:00.1Z");
    assert_eq!(created_instant, "2026-12-12T00:00:00.100000000Z");
    let reader = index.reader_factory().open()?;
    let list = mrlstr_core::ListManifest::parse(common::LIST_TOML)?.id;
    for item in reader.items_in_list(common::space_id(), list)? {
        assert_eq!(item.created_instant.len(), 30);
    }
    Ok(())
}

#[test]
fn list_completable_is_the_effective_flag() -> TestResult {
    let fixture = Fixture::with_list()?;
    let (_state, mut index) = index()?;
    for (name, completable) in [("Table", false), ("Opt in", true)] {
        list::create(
            &fixture.space,
            ListInput {
                name: name.into(),
                kind: Kind::Table,
                completable,
                fields: vec![],
                commit_template: None,
            },
            &human(),
            &human_grant(),
        )?;
    }
    index.sync_space(&fixture.space)?;
    for row in index
        .reader_factory()
        .open()?
        .lists_in_space(common::space_id())?
    {
        assert_eq!(row["completable"], i32::from(row["name"] != "Table"));
    }
    Ok(())
}
