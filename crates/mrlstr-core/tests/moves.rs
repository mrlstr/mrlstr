//! Moves preserve identity and report per-repository publication.
mod common;
use common::TestResult;
use mrlstr_core::{
    Actor, Author, Grant, ItemInput, Kind, ListInput, ListRef, SpaceInput, item, list, profile,
    space,
};

#[test]
fn moves_preserve_ulids_and_share_one_batch() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut profile = profile::create(
        dir.path(),
        Author {
            name: "Alex".into(),
            email: "alex@laptop".into(),
        },
    )?;
    let actor = Actor::human(profile.manifest());
    let input = |name: &str| SpaceInput {
        name: name.into(),
        icon: String::new(),
        color: String::new(),
        confirm_deletes: false,
    };
    let a = space::create(&mut profile, input("A"), &actor)?.value;
    let b = space::create(&mut profile, input("B"), &actor)?.value;
    let a_id = a.id().ok_or("space id")?;
    let b_id = b.id().ok_or("space id")?;
    let grants = [
        Grant::implicit_human(a_id, actor.identity())?,
        Grant::implicit_human(b_id, actor.identity())?,
    ];
    let input = |name: &str| ListInput {
        name: name.into(),
        kind: Kind::Checklist,
        fields: vec![],
        commit_template: None,
    };
    let first = list::create(&a, input("First"), &actor, &grants[0])?
        .value
        .manifest
        .id;
    let second = list::create(&a, input("Second"), &actor, &grants[0])?
        .value
        .manifest
        .id;
    let third = list::create(&b, input("Third"), &actor, &grants[1])?
        .value
        .manifest
        .id;
    let id = item::add(
        &a,
        first,
        vec![ItemInput {
            title: "Keep identity".into(),
            ..ItemInput::default()
        }],
        &actor,
        &grants[0],
    )?
    .value[0]
        .id;
    let from = ListRef {
        space_id: a_id,
        list_id: first,
    };
    let middle = ListRef {
        space_id: a_id,
        list_id: second,
    };
    let to = ListRef {
        space_id: b_id,
        list_id: third,
    };
    let same = item::move_to(&profile, from, middle, &[id], &actor, &grants)?;
    assert!(!same.partial);
    assert_eq!(same.copied, same.deleted, "one Commit in one Space");
    let cross = item::move_to(&profile, middle, to, &[id], &actor, &grants)?;
    assert!(!cross.partial);
    let copied = cross.copied.ok_or("copy")?;
    let deleted = cross.deleted.ok_or("delete")?;
    assert_eq!(
        mrlstr_core::CommitMeta::read(&a, &deleted)?.batch,
        cross.batch
    );
    assert_eq!(
        mrlstr_core::CommitMeta::read(&b, &copied)?.batch,
        cross.batch
    );
    assert_eq!(item::get(&b, third, id, &actor, &grants[1])?.id, id);
    assert_eq!(item::all(&a, second, &actor, &grants[0])?.len(), 0);
    Ok(())
}
