//! Item and Context Entry format contracts through the public document seam.

use mrlstr_core::{ContextEntryDocument, FieldValue, ItemDocument, ListManifest};
use std::error::Error;

const LIST: &str = "format = 1\nid = \"01ARZ3NDEKTSV4RRFFQ69G5FAX\"\nname = \"Reading\"\nkind = \"checklist\"\n[[fields]]\nkey = \"status\"\nname = \"Status\"\ntype = \"select\"\n";
const ITEM: &str = "---\ncreated: \"2026-12-11T09:00:00Z\"\ndone: false\nid: \"01ARZ3NDEKTSV4RRFFQ69G5FAY\"\nsort: \"a0\"\nstatus: \"reading\"\ntitle: \"Read the next chapter\"\n---\nNotes about the chapter.\n";
const CONTEXT: &str = "---\nauthor: \"human:01ARZ3NDEKTSV4RRFFQ69G5FAV\"\nexpires: \"2026-12-18T09:00:00Z\"\nupdated: \"2026-12-11T09:00:00Z\"\n---\nContinue with chapter four next session.\n";

#[test]
fn serializer_deterministic_lf() -> Result<(), Box<dyn Error>> {
    let list = ListManifest::parse(LIST)?;
    let item = ItemDocument::parse(ITEM, &list)?;
    let context = ContextEntryDocument::parse("reading-notes", CONTEXT)?;
    assert_eq!(item.to_markdown(&list)?, ITEM);
    assert_eq!(context.to_markdown()?, CONTEXT);
    for output in [item.to_markdown(&list)?, context.to_markdown()?] {
        assert!(!output.contains('\r'));
        assert!(output.ends_with('\n'));
        assert!(!output.ends_with("\n\n"));
        assert!(!output.starts_with('\u{feff}'));
    }
    assert_eq!(item.to_markdown(&list)?, item.to_markdown(&list)?);
    assert_eq!(context.to_markdown()?, context.to_markdown()?);
    for input in [
        ITEM.to_owned(),
        format!("\u{feff}{}", ITEM.replace('\n', "\r\n")),
    ] {
        assert_eq!(
            ItemDocument::parse(&input, &list)?.to_markdown(&list)?,
            ITEM
        );
    }
    let external = format!("\u{feff}{}", CONTEXT.replace('\n', "\r\n"));
    assert_eq!(
        ContextEntryDocument::parse("reading-notes", &external)?.to_markdown()?,
        CONTEXT
    );
    let reordered = ITEM.replace(
        "status: \"reading\"\ntitle: \"Read the next chapter\"",
        "title: \"Read the next chapter\"\nstatus: \"reading\"",
    );
    assert_eq!(
        ItemDocument::parse(&reordered, &list)?.to_markdown(&list)?,
        ITEM
    );
    Ok(())
}

#[test]
fn item_validation_rejects_missing_invalid_and_reserved_values() -> Result<(), Box<dyn Error>> {
    let list = ListManifest::parse(LIST)?;
    for input in [
        ITEM.replace("title: \"Read the next chapter\"\n", ""),
        ITEM.replace("Read the next chapter", "   "),
        ITEM.replace("status:", "unknown:"),
        ITEM.replace("status: \"reading\"", "status: true"),
        ITEM.replace("01ARZ3NDEKTSV4RRFFQ69G5FAY", "bad"),
        ITEM.replace("01ARZ3NDEKTSV4RRFFQ69G5FAY", "80000000000000000000000000"),
        ITEM.replace("09:00:00Z", "09:00:00+00:00"),
        ITEM.replace("sort: \"a0\"", "sort: \"\""),
        ITEM.replace("sort: \"a0\"", "sort: \"é\""),
    ] {
        assert!(
            matches!(
                ItemDocument::parse(&input, &list),
                Err(mrlstr_core::Error::Validation(_))
            ),
            "{input}"
        );
    }
    let table = ListManifest::parse(&LIST.replace("checklist", "table"))?;
    assert!(ItemDocument::parse(ITEM, &table).is_err());
    for key in ["id", "title", "done", "sort", "created", "parent"] {
        let mut item = ItemDocument::parse(ITEM, &list)?;
        item.fields
            .insert(key.into(), FieldValue::Text("custom".into()));
        assert!(item.to_markdown(&list).is_err());
    }
    Ok(())
}

#[test]
fn strict_subset_rejects_ambiguous_yaml() -> Result<(), Box<dyn Error>> {
    let list = ListManifest::parse(LIST)?;
    for value in [
        "*alias",
        "&anchor \"reading\"",
        "!!str reading",
        "|",
        ">",
        "{nested: true}",
        "null",
        "[[]]",
        "[true]",
        "NaN",
        ".inf",
        "\"reading\" # comment",
    ] {
        assert!(
            ItemDocument::parse(
                &ITEM.replace("status: \"reading\"", &format!("status: {value}")),
                &list
            )
            .is_err(),
            "{value}"
        );
    }
    assert!(
        ItemDocument::parse(
            &ITEM.replace(
                "status: \"reading\"",
                "status: \"reading\"\nstatus: \"new\""
            ),
            &list
        )
        .is_err()
    );
    assert!(ItemDocument::parse(&ITEM.replace("status:", " status:"), &list).is_err());
    Ok(())
}

#[test]
fn secret_fields_reserve_envelopes_without_accepting_plaintext() -> Result<(), Box<dyn Error>> {
    let list = ListManifest::parse(
        &LIST.replace("type = \"select\"", "type = \"select\"\nsecret = true"),
    )?;
    assert!(ItemDocument::parse(ITEM, &list).is_err());
    let envelope = ITEM.replace("\"reading\"", "\"age:reserved-ciphertext\"");
    let item = ItemDocument::parse(&envelope, &list)?;
    assert_eq!(item.to_markdown(&list)?, envelope);
    let mut plaintext = item;
    plaintext
        .fields
        .insert("status".into(), FieldValue::Select("reading".into()));
    assert!(
        matches!(plaintext.to_markdown(&list), Err(mrlstr_core::Error::Validation(message)) if message.contains("secret field values cannot be written until encryption exists"))
    );
    assert!(
        ItemDocument::parse(
            &envelope.replace("age:reserved-ciphertext", "age:line\\nline"),
            &list
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn context_ttl_and_rebuild_format_reservations() -> Result<(), Box<dyn Error>> {
    for key in [
        "",
        "Con",
        "con",
        "prn",
        "aux",
        "nul",
        "com1",
        "lpt9",
        "a--b",
        "-a",
        "a-",
        "../escape",
        "a/b",
        "a\\b",
        "bad_key",
    ] {
        assert!(ContextEntryDocument::parse(key, CONTEXT).is_err(), "{key}");
    }
    for key in ["reading-notes", "123", "com0", "lpt10"] {
        ContextEntryDocument::parse(key, CONTEXT)?;
    }
    for expires in [
        "2026-12-10T09:00:00Z",
        "2026-12-11T09:00:00Z",
        "2027-03-11T09:00:00.000000001Z",
    ] {
        assert!(
            ContextEntryDocument::parse("notes", &CONTEXT.replace("2026-12-18T09:00:00Z", expires))
                .is_err()
        );
    }
    ContextEntryDocument::parse(
        "notes",
        &CONTEXT.replace("2026-12-18T09:00:00Z", "2027-03-11T09:00:00Z"),
    )?;
    for author in [
        "human:bad",
        "agent:80000000000000000000000000",
        "other:01ARZ3NDEKTSV4RRFFQ69G5FAV",
    ] {
        assert!(
            ContextEntryDocument::parse(
                "notes",
                &CONTEXT.replace("human:01ARZ3NDEKTSV4RRFFQ69G5FAV", author)
            )
            .is_err()
        );
    }
    let mut context = ContextEntryDocument::parse("notes", CONTEXT)?;
    context.body = "x".repeat(65_537);
    assert!(context.to_markdown().is_err());
    context.body = "x".repeat(65_535);
    context.to_markdown()?;
    context.expires = None;
    assert!(!context.to_markdown()?.contains("expires:"));
    Ok(())
}
