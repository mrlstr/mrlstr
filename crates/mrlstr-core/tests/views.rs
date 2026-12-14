//! Saved Views: typed entries, invalid entries round-tripped, the seeded
//! `All`, schema guards, and `options.choices` on Item writes.

use std::collections::BTreeMap;

use mrlstr_core::{
    Actor, Error, Field, FieldType, FieldValue, Filter, FilterOp, Grant, HistoryQuery, ItemInput,
    ItemPatch, Kind, Leaf, ListInput, ListManifest, ListSchema, SortDir, SortKey, Space, ViewEntry,
    ViewInput, history, item, list, view,
};
use toml::Table;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct Fixture {
    _data: tempfile::TempDir,
    space: Space,
    actor: Actor,
    grant: Grant,
}

fn fixture() -> TestResult<Fixture> {
    let data = tempfile::tempdir()?;
    let mut profile = mrlstr_core::profile::create(
        &data.path().join("Personal"),
        mrlstr_core::Author {
            name: "Alex".into(),
            email: "alex@laptop".into(),
        },
    )?;
    let actor = Actor::human(profile.manifest());
    let created = mrlstr_core::space::create(
        &mut profile,
        mrlstr_core::SpaceInput {
            name: "Work".into(),
            icon: "home".into(),
            color: "blue".into(),
            confirm_deletes: true,
        },
        &actor,
    )?;
    let id = created.value.id().ok_or("id")?;
    let grant = Grant::implicit_human(id, actor.identity())?;
    let space = mrlstr_core::space::open(&profile, id, &actor, None)?;
    Ok(Fixture {
        _data: data,
        space,
        actor,
        grant,
    })
}

fn select(key: &str, choices: &[&str]) -> Field {
    let mut options = Table::new();
    options.insert(
        "choices".into(),
        toml::Value::Array(choices.iter().map(|c| (*c).into()).collect()),
    );
    Field {
        key: key.into(),
        name: key.into(),
        field_type: FieldType::Select,
        options: Some(options),
        sort: None,
        secret: false,
    }
}

fn number(key: &str) -> Field {
    Field {
        key: key.into(),
        name: key.into(),
        field_type: FieldType::Number,
        options: None,
        sort: None,
        secret: false,
    }
}

/// Commit every worktree change outside core, as a hand edit would be.
fn commit_all(space: &Space, message: &str) -> TestResult {
    let repo = git2::Repository::open(space.root())?;
    let mut index = repo.index()?;
    index.add_all(["*"], git2::IndexAddOption::DEFAULT, None)?;
    index.write()?;
    let tree = repo.find_tree(index.write_tree()?)?;
    let head = repo.head()?.peel_to_commit()?;
    let signature = git2::Signature::now("Alex", "alex@laptop")?;
    repo.commit(
        Some("HEAD"),
        &signature,
        &signature,
        message,
        &tree,
        &[&head],
    )?;
    Ok(())
}

fn leaf(field: &str, op: FilterOp, value: serde_json::Value) -> Filter {
    Filter::Leaf(Leaf {
        field: field.into(),
        op,
        value: Some(value),
    })
}

fn bugs(f: &Fixture) -> TestResult<ulid::Ulid> {
    let created = list::create(
        &f.space,
        ListInput {
            name: "Bugs".into(),
            kind: Kind::Table,
            completable: false,
            fields: vec![select("severity", &["low", "high"]), number("points")],
            commit_template: None,
        },
        &f.actor,
        &f.grant,
    )?;
    Ok(created.value.manifest.id)
}

#[test]
#[allow(clippy::too_many_lines)]
fn create_seeds_all_and_crud_commits() -> TestResult {
    let f = fixture()?;
    let id = bugs(&f)?;
    let views = view::all(&f.space, id, &f.actor, &f.grant)?;
    assert_eq!(views.len(), 1);
    let ViewEntry::Valid(all) = &views[0] else {
        panic!("seed invalid: {views:?}");
    };
    assert_eq!(all.name, "All");
    assert_eq!(all.layout, Kind::Table);
    assert!(all.filter.is_none());

    let created = view::create(
        &f.space,
        id,
        ViewInput {
            name: "Hot".into(),
            layout: Some(Kind::Kanban),
            filter: Some(leaf("severity", FilterOp::Eq, "high".into())),
            sort: vec![SortKey {
                field: "points".into(),
                dir: SortDir::Desc,
            }],
            group_by: None,
        },
        &f.actor,
        &f.grant,
    )?;
    assert_eq!(created.value.layout, Kind::Kanban);
    let log = history::log(&f.space, &HistoryQuery::default(), &f.actor, &f.grant)?;
    assert_eq!(log.entries[0].subject, "create_view: 1 view in Bugs");
    assert!(
        log.entries[0]
            .paths
            .iter()
            .all(|p| p.path.ends_with("_list.toml"))
    );

    let duplicate = view::create(
        &f.space,
        id,
        ViewInput {
            name: "hot".into(),
            ..ViewInput::default()
        },
        &f.actor,
        &f.grant,
    );
    assert!(
        matches!(duplicate, Err(Error::Validation(_))),
        "{duplicate:?}"
    );
    let unknown_choice = view::create(
        &f.space,
        id,
        ViewInput {
            name: "Lost".into(),
            filter: Some(leaf("severity", FilterOp::Eq, "lost".into())),
            ..ViewInput::default()
        },
        &f.actor,
        &f.grant,
    );
    assert!(matches!(unknown_choice, Err(Error::Validation(_))));
    let bad_sort = view::create(
        &f.space,
        id,
        ViewInput {
            name: "Lost".into(),
            sort: vec![SortKey {
                field: "nope".into(),
                dir: SortDir::Asc,
            }],
            ..ViewInput::default()
        },
        &f.actor,
        &f.grant,
    );
    assert!(matches!(bad_sort, Err(Error::Validation(_))));

    let renamed = view::update(
        &f.space,
        id,
        "HOT",
        ViewInput {
            name: "Urgent".into(),
            ..ViewInput::default()
        },
        &f.actor,
        &f.grant,
    )?;
    assert_eq!(renamed.value.name, "Urgent");
    assert_eq!(renamed.value.layout, Kind::Table);
    let log = history::log(&f.space, &HistoryQuery::default(), &f.actor, &f.grant)?;
    assert_eq!(log.entries[0].subject, "update_view: 1 view in Bugs");
    assert!(matches!(
        view::update(
            &f.space,
            id,
            "Hot",
            ViewInput::default(),
            &f.actor,
            &f.grant
        ),
        Err(Error::NotFound)
    ));

    view::delete(&f.space, id, "urgent", &f.actor, &f.grant)?;
    let log = history::log(&f.space, &HistoryQuery::default(), &f.actor, &f.grant)?;
    assert_eq!(log.entries[0].subject, "delete_view: 1 view in Bugs");
    assert_eq!(view::all(&f.space, id, &f.actor, &f.grant)?.len(), 1);
    assert!(matches!(
        view::delete(&f.space, id, "Urgent", &f.actor, &f.grant),
        Err(Error::NotFound)
    ));
    Ok(())
}

#[test]
fn invalid_views_are_reported_and_round_tripped() -> TestResult {
    let f = fixture()?;
    let id = bugs(&f)?;
    let current = list::get(&f.space, id, &f.actor, &f.grant)?;
    let path = f
        .space
        .root()
        .join("lists")
        .join(&current.slug)
        .join("_list.toml");
    let mut text = std::fs::read_to_string(&path)?;
    text.push_str("\n[[views]]\nname = \"Broken\"\nlayout = \"table\"\nfilter = { field = \"missing\", op = \"eq\", value = 1 }\nextra = \"kept\"\n[[views]]\nname = \"all\"\n");
    std::fs::write(&path, text)?;
    commit_all(&f.space, "hand edit")?;

    let views = view::all(&f.space, id, &f.actor, &f.grant)?;
    assert_eq!(views.len(), 3);
    assert!(
        matches!(&views[2], ViewEntry::Invalid { reason, .. } if reason == "duplicate view name")
    );
    let ViewEntry::Invalid { name, raw, reason } = &views[1] else {
        panic!("expected invalid: {views:?}");
    };
    assert_eq!(name.as_deref(), Some("Broken"));
    assert!(raw.contains_key("extra"));
    assert_ne!(reason, "");

    // A later write keeps the raw entry verbatim.
    view::create(
        &f.space,
        id,
        ViewInput {
            name: "Fresh".into(),
            ..ViewInput::default()
        },
        &f.actor,
        &f.grant,
    )?;
    let manifest = ListManifest::parse(&std::fs::read_to_string(&path)?)?;
    assert_eq!(manifest.views.len(), 4);
    assert_eq!(
        manifest.views[1].get("extra").and_then(toml::Value::as_str),
        Some("kept")
    );
    // Update refuses; delete removes it.
    assert!(matches!(
        view::update(
            &f.space,
            id,
            "Broken",
            ViewInput::default(),
            &f.actor,
            &f.grant
        ),
        Err(Error::Validation(_))
    ));
    view::delete(&f.space, id, "Broken", &f.actor, &f.grant)?;
    assert_eq!(view::all(&f.space, id, &f.actor, &f.grant)?.len(), 3);
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn schema_changes_guard_views_and_choices() -> TestResult {
    let f = fixture()?;
    let id = bugs(&f)?;
    view::create(
        &f.space,
        id,
        ViewInput {
            name: "Hot".into(),
            filter: Some(leaf("severity", FilterOp::Eq, "high".into())),
            ..ViewInput::default()
        },
        &f.actor,
        &f.grant,
    )?;
    let schema = |fields: Vec<Field>| ListSchema {
        name: None,
        completable: false,
        fields,
        commit_template: None,
    };
    // Dropping the referenced Field names the View.
    let dropped = list::update_schema(
        &f.space,
        id,
        schema(vec![number("points")]),
        &f.actor,
        &f.grant,
    );
    match dropped {
        Err(Error::Validation(message)) => assert!(message.contains("Hot"), "{message}"),
        other => panic!("{other:?}"),
    }
    // Retyping it too, even to a type the filter would still compile against.
    let retyped = list::update_schema(
        &f.space,
        id,
        schema(vec![number("severity"), number("points")]),
        &f.actor,
        &f.grant,
    );
    assert!(matches!(retyped, Err(Error::Validation(_))));
    view::create(
        &f.space,
        id,
        ViewInput {
            name: "ByPoints".into(),
            sort: vec![SortKey {
                field: "points".into(),
                dir: SortDir::Asc,
            }],
            ..ViewInput::default()
        },
        &f.actor,
        &f.grant,
    )?;
    let mut rating = number("points");
    rating.field_type = FieldType::Rating;
    let retyped = list::update_schema(
        &f.space,
        id,
        schema(vec![select("severity", &["low", "high"]), rating]),
        &f.actor,
        &f.grant,
    );
    match retyped {
        Err(Error::Validation(message)) => assert!(message.contains("ByPoints"), "{message}"),
        other => panic!("{other:?}"),
    }
    view::delete(&f.space, id, "ByPoints", &f.actor, &f.grant)?;

    item::add(
        &f.space,
        id,
        vec![ItemInput {
            title: "Crash".into(),
            done: None,
            parent: None,
            fields: BTreeMap::from([("severity".to_owned(), FieldValue::Select("low".into()))]),
            body: String::new(),
        }],
        &f.actor,
        &f.grant,
    )?;
    // Narrowing choices below a held value names the Item.
    let narrowed = list::update_schema(
        &f.space,
        id,
        schema(vec![select("severity", &["high"]), number("points")]),
        &f.actor,
        &f.grant,
    );
    match narrowed {
        Err(Error::Validation(message)) => assert!(message.contains("Items"), "{message}"),
        other => panic!("{other:?}"),
    }
    // Narrowing while also dropping an unrelated Field is still refused.
    let combined = list::update_schema(
        &f.space,
        id,
        schema(vec![select("severity", &["high"])]),
        &f.actor,
        &f.grant,
    );
    match combined {
        Err(Error::Validation(message)) => assert!(message.contains("Items"), "{message}"),
        other => panic!("{other:?}"),
    }
    // Widening is fine.
    list::update_schema(
        &f.space,
        id,
        schema(vec![
            select("severity", &["low", "high", "critical"]),
            number("points"),
        ]),
        &f.actor,
        &f.grant,
    )?;
    Ok(())
}

#[test]
fn item_writes_respect_choices_and_reads_tolerate() -> TestResult {
    let f = fixture()?;
    let id = bugs(&f)?;
    let rejected = item::add(
        &f.space,
        id,
        vec![ItemInput {
            title: "Crash".into(),
            done: None,
            parent: None,
            fields: BTreeMap::from([("severity".to_owned(), FieldValue::Select("lost".into()))]),
            body: String::new(),
        }],
        &f.actor,
        &f.grant,
    );
    match rejected {
        Err(Error::Validation(message)) => {
            assert!(
                message.contains("severity") && message.contains("lost"),
                "{message}"
            );
        }
        other => panic!("{other:?}"),
    }
    let added = item::add(
        &f.space,
        id,
        vec![ItemInput {
            title: "Crash".into(),
            done: None,
            parent: None,
            fields: BTreeMap::from([("severity".to_owned(), FieldValue::Select("low".into()))]),
            body: String::new(),
        }],
        &f.actor,
        &f.grant,
    )?;
    let item_id = added.value[0].id;
    let mut lost = ItemPatch::new(item_id);
    lost.fields
        .insert("severity".into(), Some(FieldValue::Select("lost".into())));
    assert!(matches!(
        item::update(&f.space, id, vec![lost], &f.actor, &f.grant),
        Err(Error::Validation(_))
    ));

    // A hand edit outside the choices still reads.
    let current = list::get(&f.space, id, &f.actor, &f.grant)?;
    let path = f
        .space
        .root()
        .join("lists")
        .join(&current.slug)
        .join("items")
        .join(format!("{item_id}.md"));
    let text = std::fs::read_to_string(&path)?.replace("\"low\"", "\"weird\"");
    std::fs::write(&path, text)?;
    let read = item::get(&f.space, id, item_id, &f.actor, &f.grant)?;
    assert_eq!(
        read.fields.get("severity"),
        Some(&FieldValue::Select("weird".into()))
    );
    Ok(())
}

#[test]
fn choices_shape_is_validated_on_manifest_write() -> TestResult {
    let f = fixture()?;
    for (field, label) in [
        (select("s", &[]), "empty"),
        (select("s", &["a", "a"]), "duplicate"),
        (select("s", &[""]), "blank"),
        (
            {
                let mut field = number("n");
                field.options = select("s", &["a"]).options;
                field
            },
            "choices on a number",
        ),
    ] {
        let result = list::create(
            &f.space,
            ListInput {
                name: format!("L {label}"),
                kind: Kind::Table,
                completable: false,
                fields: vec![field],
                commit_template: None,
            },
            &f.actor,
            &f.grant,
        );
        assert!(
            matches!(result, Err(Error::Validation(_))),
            "{label}: {result:?}"
        );
    }
    Ok(())
}
