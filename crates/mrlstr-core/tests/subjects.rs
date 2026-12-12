//! Default subjects and Commit Template rendering.

use mrlstr_core::{Error, Kind, ListManifest, Op, SubjectContext, render_subject};

fn context(count: usize, title: Option<&str>) -> SubjectContext {
    SubjectContext {
        list_kind: Some(Kind::Checklist),
        title: title.map(str::to_owned),
        ..SubjectContext::new(Op::AddItems, count, "Reading")
    }
}

#[test]
fn default_subjects_are_action_based_and_deterministic() -> Result<(), Error> {
    assert_eq!(
        SubjectContext::new(Op::AddItems, 3, "Reading").default_subject()?,
        "add_items: 3 items in Reading"
    );
    assert_eq!(
        SubjectContext::new(Op::AddItems, 1, "Reading").default_subject()?,
        "add_items: 1 item in Reading"
    );
    assert_eq!(
        SubjectContext::new(Op::InitSpace, 1, "Home").default_subject()?,
        "init_space: 1 space in Home"
    );
    assert_eq!(
        SubjectContext::new(Op::ContextSet, 2, "Home").default_subject()?,
        "context_set: 2 context entries in Home"
    );
    assert_eq!(
        SubjectContext::new(Op::RenameList, 1, "Two\nLines").default_subject()?,
        "rename_list: 1 list in Two Lines"
    );
    Ok(())
}

#[test]
fn commit_template_render() -> Result<(), Error> {
    assert_eq!(
        render_subject(
            "{op}: {count} {kind} in {list}",
            &context(3, Some("Ignored"))
        )?,
        "add_items: 3 checklist in Reading"
    );
    assert_eq!(
        render_subject("Read: {title} ({list})", &context(1, Some("Dune")))?,
        "Read: Dune (Reading)"
    );
    assert_eq!(
        render_subject("Read: {title}", &context(2, Some("Dune")))?,
        "Read:",
        "title is empty for more than one Item"
    );
    assert_eq!(
        render_subject("{title}", &context(1, Some("Line\r\nTwo\0Three")))?,
        "Line  Two Three",
        "values cannot inject line breaks or NUL"
    );
    let no_kind = SubjectContext::new(Op::ContextSet, 2, "Home");
    assert_eq!(render_subject("{kind}", &no_kind)?, "context entries");

    for (template, ctx) in [
        ("{title}", context(2, Some("x"))),
        ("{title}", context(1, Some("\n\r"))),
        ("{title}", context(1, None)),
    ] {
        assert!(
            matches!(render_subject(template, &ctx), Err(Error::Validation(_))),
            "empty result for {template:?}"
        );
    }
    for template in ["{unknown}", "{op", "op}", "", "two\nlines", "cr\r", "nul\0"] {
        assert!(
            matches!(
                render_subject(template, &context(1, Some("x"))),
                Err(Error::Validation(_))
            ),
            "{template:?}"
        );
    }
    Ok(())
}

#[test]
fn template_validation_rejects_what_subject_validation_rejects() -> Result<(), Error> {
    for character in [
        '\t', '\n', '\r', '\0', '\u{7f}', '\u{85}', '\u{9f}', '\u{2028}', '\u{2029}', '\u{feff}',
    ] {
        let template = format!("{{op}}{character}{{list}}");
        assert!(
            mrlstr_core::manifest::validate_commit_template(&template).is_err(),
            "template with {character:?}"
        );
        assert!(
            mrlstr_core::subject::validate_subject(&format!("a{character}b")).is_err(),
            "subject with {character:?}"
        );
        let mut list = ListManifest::parse(
            "format = 1\nid = \"01ARZ3NDEKTSV4RRFFQ69G5FAX\"\nkind = \"table\"\nname = \"Reading\"\n\n[commit]\ntemplate = \"{op}\"\n",
        )?;
        list.commit.as_mut().ok_or(Error::NotFound)?.template = template;
        assert!(list.validate().is_err(), "saved {character:?}");
    }
    Ok(())
}

#[test]
fn list_manifest_template_renders_through_the_public_function() -> Result<(), Error> {
    let list = ListManifest::parse(
        "format = 1\nid = \"01ARZ3NDEKTSV4RRFFQ69G5FAX\"\nkind = \"table\"\nname = \"Reading\"\n\n[commit]\ntemplate = \"{op}: {count} items in {list}\"\n",
    )?;
    let template = &list.commit.as_ref().ok_or(Error::NotFound)?.template;
    let ctx = SubjectContext {
        list_kind: Some(list.kind),
        ..SubjectContext::new(Op::UpdateItems, 4, list.name.clone())
    };
    assert_eq!(
        render_subject(template, &ctx)?,
        "update_items: 4 items in Reading"
    );
    Ok(())
}
