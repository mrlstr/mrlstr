//! Item and Context Entry format contracts through the public document seam.

use mrlstr_core::{ContextEntryDocument, FieldValue, ItemDocument, ListManifest};
use serde_json::Number;
use std::error::Error;

const LIST: &str = "format = 1\nid = \"01ARZ3NDEKTSV4RRFFQ69G5FAX\"\nname = \"Reading\"\nkind = \"checklist\"\n[[fields]]\nkey = \"status\"\nname = \"Status\"\ntype = \"select\"\n";
const ITEM: &str = "---\ncreated: \"2026-12-11T09:00:00Z\"\ndone: false\nid: \"01ARZ3NDEKTSV4RRFFQ69G5FAY\"\nsort: \"a0\"\nstatus: \"reading\"\ntitle: \"Read the next chapter\"\n---\nNotes about the chapter.\n";
const CONTEXT: &str = "---\nauthor: \"human:01ARZ3NDEKTSV4RRFFQ69G5FAV\"\nexpires: \"2026-12-18T09:00:00Z\"\nupdated: \"2026-12-11T09:00:00Z\"\n---\nContinue with chapter four next session.\n";

#[test]
fn done_requires_a_completable_list() -> Result<(), Box<dyn Error>> {
    for kind in ["checklist", "table", "kanban", "cards"] {
        for opt_in in ["", "completable = false\n", "completable = true\n"] {
            let list =
                ListManifest::parse(&format!("{opt_in}{}", LIST.replace("checklist", kind)))?;
            for done in [false, true] {
                let input = ITEM.replace("done: false", &format!("done: {done}"));
                if kind == "checklist" || opt_in == "completable = true\n" {
                    let item = ItemDocument::parse(&input, &list)?;
                    assert_eq!(item.done, Some(done));
                    assert_eq!(item.to_markdown(&list)?, input);
                } else {
                    assert!(
                        matches!(ItemDocument::parse(&input, &list), Err(mrlstr_core::Error::Validation(message)) if message == "done is allowed only for Checklist Lists until opt-in is specified")
                    );
                    let mut item =
                        ItemDocument::parse(&input.replace(&format!("done: {done}\n"), ""), &list)?;
                    item.done = Some(done);
                    assert!(
                        matches!(item.to_markdown(&list), Err(mrlstr_core::Error::Validation(message)) if message == "done is allowed only for Checklist Lists until opt-in is specified")
                    );
                }
            }
        }
    }
    Ok(())
}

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
        "{\"nested\": true}",
        "\"first\nsecond\"",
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
    for separator in ["", "\u{a0}"] {
        let input = ITEM.replace("title: ", &format!("title:{separator}"));
        assert!(matches!(
            ItemDocument::parse(&input, &list),
            Err(mrlstr_core::Error::Validation(_))
        ));
    }
    ItemDocument::parse(&ITEM.replace("title: ", "title:\t \t"), &list)?;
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

#[test]
fn all_field_types_round_trip_and_reject_wrong_shapes() -> Result<(), Box<dyn Error>> {
    for (kind, raw) in [
        ("text", "\"escaped \\\"quote\\\" and \\nline\""),
        ("number", "42.0"),
        ("date", "\"2026-12-11\""),
        ("select", "\"new\""),
        ("multiselect", "[\"second\", \"first\"]"),
        ("checkbox", "true"),
        ("url", "\"https://mrlstr.org\""),
        ("rating", "3.5"),
        ("relation", "[\"01ARZ3NDEKTSV4RRFFQ69G5FAY\"]"),
    ] {
        let list =
            ListManifest::parse(&LIST.replace("type = \"select\"", &format!("type = \"{kind}\"")))?;
        let input = ITEM.replace("status: \"reading\"", &format!("status: {raw}"));
        let item = ItemDocument::parse(&input, &list)?;
        let output = item.to_markdown(&list)?;
        assert_eq!(
            ItemDocument::parse(&output, &list)?.to_markdown(&list)?,
            output,
            "{kind}"
        );
        let wrong = if matches!(
            kind,
            "number" | "rating" | "checkbox" | "multiselect" | "relation"
        ) {
            "\"wrong\""
        } else {
            "false"
        };
        assert!(
            ItemDocument::parse(
                &ITEM.replace("status: \"reading\"", &format!("status: {wrong}")),
                &list
            )
            .is_err(),
            "{kind}"
        );
        let mut wrong_variant = item;
        wrong_variant.fields.insert(
            "status".into(),
            if kind == "text" {
                FieldValue::Checkbox(false)
            } else {
                FieldValue::Text("wrong".into())
            },
        );
        assert!(wrong_variant.to_markdown(&list).is_err(), "{kind}");
        let secret = ListManifest::parse(&LIST.replace(
            "type = \"select\"",
            &format!("type = \"{kind}\"\nsecret = true"),
        ))?;
        assert!(ItemDocument::parse(&input, &secret).is_err(), "{kind}");
        let envelope = ITEM.replace("status: \"reading\"", "status: \"age:reserved\"");
        assert_eq!(
            ItemDocument::parse(&envelope, &secret)?.to_markdown(&secret)?,
            envelope,
            "{kind}"
        );
    }
    for (kind, raw) in [
        ("date", "\"2026-02-30\""),
        ("relation", "[\"80000000000000000000000000\"]"),
        ("number", "1e999"),
        ("number", "NaN"),
        ("rating", "Infinity"),
    ] {
        let list =
            ListManifest::parse(&LIST.replace("type = \"select\"", &format!("type = \"{kind}\"")))?;
        assert!(
            ItemDocument::parse(
                &ITEM.replace("status: \"reading\"", &format!("status: {raw}")),
                &list
            )
            .is_err()
        );
    }
    Ok(())
}

#[test]
fn numeric_values_have_canonical_decimal_and_shortest_round_trip() -> Result<(), Box<dyn Error>> {
    let list = ListManifest::parse(&LIST.replace("type = \"select\"", "type = \"number\""))?;
    for (input, expected) in [
        ("42.0", "42.0"),
        ("-0.0", "-0.0"),
        ("1e3", "1000.0"),
        ("1.2500", "1.25"),
        ("18446744073709551615", "18446744073709551615"),
    ] {
        let item = ItemDocument::parse(
            &ITEM.replace("status: \"reading\"", &format!("status: {input}")),
            &list,
        )?;
        assert!(
            item.to_markdown(&list)?
                .contains(&format!("status: {expected}\n"))
        );
    }
    let mut item = ItemDocument::parse(&ITEM.replace("status: \"reading\"", "status: 0"), &list)?;
    let mut state = 123_456_789_u64;
    for _ in 0..2000 {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        let value = f64::from_bits(state);
        if let Some(number) = Number::from_f64(value) {
            item.fields
                .insert("status".into(), FieldValue::Number(number));
            let output = item.to_markdown(&list)?;
            let parsed = ItemDocument::parse(&output, &list)?;
            assert_eq!(parsed.fields, item.fields, "{value}");
            assert_eq!(parsed.to_markdown(&list)?, output, "{value}");
        }
    }
    Ok(())
}

#[test]
fn numeric_literals_preserve_typed_values_and_reject_integer_overflow() -> Result<(), Box<dyn Error>>
{
    let list = ListManifest::parse(&LIST.replace("type = \"select\"", "type = \"number\""))?;
    for raw in [
        "0",
        "-1",
        "-9223372036854775808",
        "9223372036854775807",
        "18446744073709551615",
        "0.5",
        "1e18",
        "1000000000000000128.0",
        "1e-7",
        "2.5e300",
    ] {
        let input = ITEM.replace("status: \"reading\"", &format!("status: {raw}"));
        let item = ItemDocument::parse(&input, &list)?;
        let output = item.to_markdown(&list)?;
        let parsed = ItemDocument::parse(&output, &list)?;
        assert_eq!(parsed, item, "{raw}: {output}");
        let FieldValue::Number(number) = &item.fields["status"] else {
            return Err("expected number".into());
        };
        assert_eq!(number.is_f64(), raw.contains(['.', 'e', 'E']), "{raw}");
        if number.is_f64() {
            assert_eq!(number.as_f64(), Some(raw.parse::<f64>()?), "{raw}");
        }
    }
    for raw in ["18446744073709551617", "-9223372036854775809"] {
        let input = ITEM.replace("status: \"reading\"", &format!("status: {raw}"));
        assert!(
            matches!(ItemDocument::parse(&input, &list), Err(mrlstr_core::Error::Validation(message)) if message == "number is outside the supported integer range")
        );
    }
    Ok(())
}

#[test]
fn yaml_forbidden_characters_are_escaped_and_round_trip() -> Result<(), Box<dyn Error>> {
    let list = ListManifest::parse(LIST)?;
    let mut item = ItemDocument::parse(ITEM, &list)?;
    for character in [
        '\u{0}', '\u{1f}', '\u{7f}', '\u{85}', '\u{9f}', '\u{2028}', '\u{2029}', '\u{fffe}',
        '\u{ffff}',
    ] {
        item.title = format!("Title {character}");
        let output = item.to_markdown(&list)?;
        assert!(output.contains(&format!("\\u{:04X}", u32::from(character))));
        assert_eq!(ItemDocument::parse(&output, &list)?, item);
    }
    Ok(())
}

#[test]
fn bodies_escaping_and_optional_metadata_preserve_canonical_bytes() -> Result<(), Box<dyn Error>> {
    let list = ListManifest::parse(LIST)?;
    let mut item = ItemDocument::parse(ITEM, &list)?;
    item.title =
        " quote\" slash\\ tab\t control\u{01} del\u{7f} line\n Unicode東京 \u{85}\u{2028}\u{2029}"
            .into();
    item.parent = Some(item.id);
    item.done = None;
    item.body = "# Notes\r\n\r\n  Markdown  \rnext\n\n\n".into();
    let output = item.to_markdown(&list)?;
    assert!(output.ends_with("# Notes\n\n  Markdown  \nnext\n"));
    assert!(!output.contains("done:"));
    assert!(!output.contains('\r'));
    assert!(output.contains("\\u007F"));
    assert!(output.contains("\\u2028"));
    assert_eq!(
        ItemDocument::parse(&output, &list)?.to_markdown(&list)?,
        output
    );
    item.body.clear();
    assert!(item.to_markdown(&list)?.ends_with("---\n"));
    let mut context = ContextEntryDocument::parse("notes", CONTEXT)?;
    context.body = format!("{}\n", "x".repeat(65_535));
    context.to_markdown()?;
    context.body = "é".repeat(32_768);
    assert!(context.to_markdown().is_err());
    let oversized = CONTEXT.replace(
        "Continue with chapter four next session.",
        &"x".repeat(65_537),
    );
    assert!(ContextEntryDocument::parse("notes", &oversized).is_err());
    for input in [
        CONTEXT.replace("updated: \"2026-12-11T09:00:00Z\"\n", ""),
        CONTEXT.replace("author:", "unknown:"),
        CONTEXT.replace("09:00:00Z", "09:00:00+01:00"),
    ] {
        assert!(ContextEntryDocument::parse("notes", &input).is_err());
    }
    Ok(())
}
