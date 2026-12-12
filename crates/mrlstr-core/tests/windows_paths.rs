//! Portable long paths and external CRLF input through the public core API.
mod common;

use std::fs;

use common::{Fixture, TestResult, human, human_grant};
use mrlstr_core::{Error, Index, ItemInput, ItemPatch, Kind, ListInput, item, list};

#[test]
fn windows_paths_crlf_longpaths() -> TestResult {
    let fixture = Fixture::initialized()?;
    let repository = fixture.repo()?;
    let config = repository.config()?.open_level(git2::ConfigLevel::Local)?;
    assert!(!config.get_bool("core.autocrlf")?);
    #[cfg(windows)]
    assert!(config.get_bool("core.longpaths")?);

    let actor = human();
    let grant = human_grant();
    let created = list::create(
        &fixture.space,
        ListInput {
            completable: false,
            name: "portable-".repeat(26),
            kind: Kind::Checklist,
            fields: vec![],
            commit_template: None,
        },
        &actor,
        &grant,
    )?;
    let list_id = created.value.manifest.id;
    let added = item::add(
        &fixture.space,
        list_id,
        vec![ItemInput {
            title: "Long path".into(),
            body: "First\r\nSecond\r\n".into(),
            ..ItemInput::default()
        }],
        &actor,
        &grant,
    )?;
    let id = added.value[0].id;
    let relative = format!("lists/{}/items/{id}.md", created.value.slug);
    let path = fixture.root().join(&relative);
    assert!(path.as_os_str().len() > 260, "{}", path.display());
    let canonical = fs::read_to_string(&path)?;
    assert!(!canonical.contains('\r'));
    assert!(canonical.ends_with("First\nSecond\n"));
    fixture.assert_clean()?;

    let state = tempfile::tempdir()?;
    let mut index = Index::open_path(&state.path().join("index.sqlite"))?;
    index.sync_space(&fixture.space)?;
    let external = canonical
        .replace("First\nSecond\n", "External\nNotes\n")
        .replace('\n', "\r\n");
    let before = fixture.head()?;
    fs::write(&path, external)?;
    let read = item::get(&fixture.space, list_id, id, &actor, &grant)?;
    assert_eq!(read.body, "External\nNotes\n");
    let report = index.sync_space(&fixture.space)?;
    assert!(report.dirty_worktree);
    assert_eq!(report.external_changes, std::slice::from_ref(&relative));
    assert_eq!(
        index
            .item(common::space_id(), id)?
            .ok_or("missing item")?
            .body,
        "External\nNotes\n"
    );
    let update = ItemPatch {
        body: Some("Core\r\nOutput\r\n".into()),
        ..ItemPatch::new(id)
    };
    assert!(matches!(
        item::update(
            &fixture.space,
            list_id,
            vec![update.clone()],
            &actor,
            &grant
        ),
        Err(Error::DirtyWorktree)
    ));
    assert_eq!(fixture.head()?, before);

    fs::write(&path, canonical)?;
    let updated = item::update(&fixture.space, list_id, vec![update], &actor, &grant)?;
    index.after_write(&fixture.space, &updated)?;
    let bytes = fs::read(&path)?;
    assert!(!bytes.contains(&b'\r'));
    assert!(bytes.ends_with(b"Core\nOutput\n"));
    let tree = repository.head()?.peel_to_tree()?;
    let entry = tree.get_path(std::path::Path::new(&relative))?;
    assert_eq!(repository.find_blob(entry.id())?.content(), bytes);
    assert_eq!(
        index
            .item(common::space_id(), id)?
            .ok_or("missing item")?
            .body,
        "Core\nOutput\n"
    );
    fixture.assert_clean()
}
