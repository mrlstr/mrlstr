//! Public JSON Schema 2020-12 fixtures validate the real serializer output.

use std::{error::Error, fs, path::Path};

use mrlstr_core::{
    ContextEntryDocument, ItemDocument, ListManifest, ProfileManifest, SpaceManifest,
};
use serde_json::{Value, json};

const LIST: &str = r#"format = 1
id = "01ARZ3NDEKTSV4RRFFQ69G5FAX"
name = "Reading"
kind = "table"
[[fields]]
key = "status"
name = "Status"
type = "select"
options = { choices = ["new", "finished"] }
[[views]]
name = "All"
"#;

fn validator(name: &str) -> Result<jsonschema::Validator, Box<dyn Error>> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(format!("../../packages/schema/{name}.schema.json"));
    let schema: Value = serde_json::from_str(&fs::read_to_string(path)?)?;
    Ok(jsonschema::options()
        .with_draft(jsonschema::Draft::Draft202012)
        .should_validate_formats(true)
        .build(&schema)?)
}

const PROFILE: &str = r#"format = 1
id = "01ARZ3NDEKTSV4RRFFQ69G5FAV"
[author]
name = "Fixture"
email = "fixture@mrlstr.local"
[[spaces]]
name = "Home"
slug = "home"
path = "home"
[[templates]]
name = "Reading"
kind = "table"
future = { arbitrary = true }
"#;

const SPACE: &str = r#"format = 1
id = "01ARZ3NDEKTSV4RRFFQ69G5FAW"
name = "Home"
icon = "home"
color = "blue"
confirm_deletes = true
"#;

#[test]
fn list_schema_accepts_only_boolean_completable() -> Result<(), Box<dyn Error>> {
    let schema = validator("list")?;
    let generic: toml::Value = toml::from_str(LIST)?;
    let value = serde_json::to_value(generic)?;
    assert!(schema.is_valid(&value));
    for completable in [json!(false), json!(true)] {
        let mut valid = value.clone();
        valid["completable"] = completable;
        assert!(schema.is_valid(&valid));
    }
    for completable in [json!("true"), json!(0), json!(null), json!([]), json!({})] {
        let mut invalid = value.clone();
        invalid["completable"] = completable;
        assert!(!schema.is_valid(&invalid), "{invalid}");
    }
    Ok(())
}

#[test]
fn json_schema_serializer_output() -> Result<(), Box<dyn Error>> {
    for (name, output) in [
        ("profile", ProfileManifest::parse(PROFILE)?.to_toml()?),
        ("space", SpaceManifest::parse(SPACE)?.to_toml()?),
        ("list", ListManifest::parse(LIST)?.to_toml()?),
        (
            "list",
            ListManifest::parse(&format!("completable = true\n{LIST}"))?.to_toml()?,
        ),
    ] {
        let generic: toml::Value = toml::from_str(&output)?;
        let value = serde_json::to_value(generic)?;
        let validator = validator(name)?;
        assert!(
            validator.is_valid(&value),
            "{name}: {:?}",
            validator.iter_errors(&value).collect::<Vec<_>>()
        );
        for invalid_id in [
            "bad",
            "81ARZ3NDEKTSV4RRFFQ69G5FAX",
            "01ARZ3NDEKTSV4RRFFQ69G5FAI",
        ] {
            let mut invalid = value.clone();
            invalid["id"] = json!(invalid_id);
            assert!(!validator.is_valid(&invalid), "{name}: {invalid_id}");
        }
        let mut invalid = value.clone();
        invalid["format"] = json!(2);
        assert!(!validator.is_valid(&invalid), "{name}: future format");
        if name == "profile" {
            invalid = value.clone();
            invalid["author"]["email"] = json!(42);
            assert!(!validator.is_valid(&invalid));
            invalid = value.clone();
            invalid["spaces"][0]["slug"] = json!("Bad/slug");
            assert!(!validator.is_valid(&invalid));
        } else if name == "space" {
            invalid = value.clone();
            invalid["confirm_deletes"] = json!("true");
            assert!(!validator.is_valid(&invalid));
            invalid = value.clone();
            invalid["name"] = json!("");
            assert!(!validator.is_valid(&invalid));
        }
    }
    let output = ListManifest::parse(LIST)?.to_toml()?;
    let generic: toml::Value = toml::from_str(&output)?;
    let value = serde_json::to_value(generic)?;
    let validator = validator("list")?;
    assert!(
        validator.is_valid(&value),
        "{:?}",
        validator.iter_errors(&value).collect::<Vec<_>>()
    );
    for key in ["id", "title", "done", "sort", "created", "parent"] {
        let mut invalid = value.clone();
        invalid["fields"][0]["key"] = json!(key);
        assert!(!validator.is_valid(&invalid));
        assert!(
            ListManifest::parse(&LIST.replace("key = \"status\"", &format!("key = \"{key}\"")))
                .is_err()
        );
    }
    for id in [
        "not-a-ulid",
        "81ARZ3NDEKTSV4RRFFQ69G5FAX",
        "01ARZ3NDEKTSV4RRFFQ69G5FAI",
    ] {
        let mut invalid = value.clone();
        invalid["id"] = json!(id);
        assert!(!validator.is_valid(&invalid));
        assert!(ListManifest::parse(&LIST.replace("01ARZ3NDEKTSV4RRFFQ69G5FAX", id)).is_err());
    }
    validate_markdown_serializer_output()?;
    Ok(())
}

// Independently decode the emitter's JSON-compatible flat YAML into schema JSON.
fn front_matter_json(output: &str) -> Result<Value, Box<dyn Error>> {
    let mut lines = output.lines();
    assert_eq!(lines.next(), Some("---"));
    let mut object = serde_json::Map::new();
    for line in lines {
        if line == "---" {
            return Ok(Value::Object(object));
        }
        let (key, value) = line
            .split_once(": ")
            .ok_or("invalid emitted front matter")?;
        assert!(
            object
                .insert(key.into(), serde_json::from_str(value)?)
                .is_none()
        );
    }
    Err("missing emitted delimiter".into())
}

fn validate_markdown_serializer_output() -> Result<(), Box<dyn Error>> {
    let list = ListManifest::parse(&format!("completable = true\n{LIST}"))?;
    let item = ItemDocument::parse(
        "---\ncreated: \"2026-12-11T09:00:00Z\"\ndone: false\nid: \"01ARZ3NDEKTSV4RRFFQ69G5FAY\"\nparent: \"01ARZ3NDEKTSV4RRFFQ69G5FAZ\"\nsort: \"a0\"\nstatus: \"new\"\ntitle: \"Read the next chapter\"\n---\nNotes.\n",
        &list,
    )?;
    let context = ContextEntryDocument::parse(
        "reading-notes",
        "---\nauthor: \"agent:01ARZ3NDEKTSV4RRFFQ69G5FAV\"\nexpires: \"2026-12-18T09:00:00Z\"\nupdated: \"2026-12-11T09:00:00Z\"\n---\nContinue next session.\n",
    )?;
    for (name, output) in [
        ("item", item.to_markdown(&list)?),
        ("context-entry", context.to_markdown()?),
    ] {
        let value = front_matter_json(&output)?;
        let schema = validator(name)?;
        assert!(
            schema.is_valid(&value),
            "{name}: {:?}",
            schema.iter_errors(&value).collect::<Vec<_>>()
        );
        for key in if name == "item" {
            vec!["created"]
        } else {
            vec!["updated", "expires"]
        } {
            for bad in [
                "not-a-timestamp",
                "2026-02-30T09:00:00Z",
                "2026-12-11T09:00:00+01:00",
            ] {
                let mut invalid = value.clone();
                invalid[key] = json!(bad);
                assert!(!schema.is_valid(&invalid), "{name}: {key}: {bad}");
            }
        }
        if name == "item" {
            for key in ["id", "parent"] {
                for bad in ["bad", "80000000000000000000000000"] {
                    let mut invalid = value.clone();
                    invalid[key] = json!(bad);
                    assert!(!schema.is_valid(&invalid));
                }
            }
            for (key, bad) in [
                ("title", json!("")),
                ("title", json!("   ")),
                ("sort", json!("")),
                ("sort", json!("é")),
                ("done", json!("false")),
                ("bad-key", json!("value")),
            ] {
                let mut invalid = value.clone();
                invalid[key] = bad;
                assert!(!schema.is_valid(&invalid), "item: {key}");
            }
        } else {
            for bad in [
                "human:bad",
                "agent:80000000000000000000000000",
                "other:01ARZ3NDEKTSV4RRFFQ69G5FAV",
            ] {
                let mut invalid = value.clone();
                invalid["author"] = json!(bad);
                assert!(!schema.is_valid(&invalid));
            }
            let mut invalid = value.clone();
            invalid["key"] = json!("reading-notes");
            assert!(!schema.is_valid(&invalid));
        }
    }
    Ok(())
}

#[test]
fn core_and_schema_reject_unicode_blank_titles() -> Result<(), Box<dyn Error>> {
    let list = ListManifest::parse(LIST)?;
    let input = "---\ncreated: \"2026-12-11T09:00:00Z\"\nid: \"01ARZ3NDEKTSV4RRFFQ69G5FAY\"\nsort: \"a0\"\ntitle: \"Title\"\n---\n";
    let mut item = ItemDocument::parse(input, &list)?;
    let mut value = front_matter_json(input)?;
    let schema = validator("item")?;
    for blank in [
        "",
        " \t",
        "\u{85}",
        "\u{a0}",
        "\u{1680}",
        "\u{2000}\u{2001}\u{2002}\u{2003}\u{2004}\u{2005}\u{2006}\u{2007}\u{2008}\u{2009}\u{200a}",
        "\u{200b}",
        "\u{200c}",
        "\u{200d}",
        "\u{2028}",
        "\u{2029}",
        "\u{202f}",
        "\u{205f}",
        "\u{3000}",
        "\u{feff}",
        " \u{85}\u{feff}\u{200b}",
    ] {
        item.title = blank.into();
        value["title"] = json!(blank);
        assert!(!schema.is_valid(&value), "{blank:?}");
        assert!(
            matches!(
                item.to_markdown(&list),
                Err(mrlstr_core::Error::Validation(_))
            ),
            "{blank:?}"
        );
        let input = input.replace("\"Title\"", &serde_json::to_string(blank)?);
        assert!(
            matches!(
                ItemDocument::parse(&input, &list),
                Err(mrlstr_core::Error::Validation(_))
            ),
            "{blank:?}"
        );
        let mut invalid_list = list.clone();
        invalid_list.fields[0].name = blank.into();
        assert!(invalid_list.validate().is_err(), "field: {blank:?}");
        let mut profile = ProfileManifest::parse(PROFILE)?;
        profile.author.name = blank.into();
        assert!(profile.validate().is_err(), "author: {blank:?}");
    }
    for title in ["\u{feff}Title\u{85}", "\u{200b}東京\u{200d}"] {
        item.title = title.into();
        value["title"] = json!(title);
        assert!(schema.is_valid(&value));
        assert_eq!(ItemDocument::parse(&item.to_markdown(&list)?, &list)?, item);
    }
    Ok(())
}

#[test]
fn schema_engine_enforces_date_time_formats() -> Result<(), Box<dyn Error>> {
    // The List manifest has no date-time properties; independently prove that
    // the engine configuration used by later Item/Context fixtures checks them.
    let schema = json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "type": "string", "format": "date-time"});
    let validator = jsonschema::options()
        .with_draft(jsonschema::Draft::Draft202012)
        .should_validate_formats(true)
        .build(&schema)?;
    assert!(validator.is_valid(&json!("2026-12-11T09:00:00Z")));
    assert!(!validator.is_valid(&json!("not-a-timestamp")));
    Ok(())
}

#[test]
fn filter_schema_validates_requests_pages_and_rejects_invalid_examples()
-> Result<(), Box<dyn Error>> {
    let schema = validator("filter")?;
    let list = "01ARZ3NDEKTSV4RRFFQ69G5FAX";
    for filter in [
        json!(null),
        json!({"field":"title","op":"contains","value":"%_"}),
        json!({"and":[{"field":"status","op":"ne","value":"closed"},{"not":{"field":"done","op":"eq","value":true}}]}),
        json!({"or":[{"field":"tags","op":"has_all","value":["open","closed"]},{"field":"parent","op":"is_empty"}]}),
    ] {
        let request = json!({"list":list,"filter":filter,"sort":[{"field":"created","dir":"desc"}],"group_by":{"field":"status"},"limit":5});
        assert!(
            schema.is_valid(&request),
            "{:?}",
            schema.iter_errors(&request).collect::<Vec<_>>()
        );
        let typed: mrlstr_core::query::QueryRequest = serde_json::from_value(request)?;
        assert!(schema.is_valid(&serde_json::to_value(typed)?));
    }
    for filter in [
        json!({"and":[]}),
        json!({"or":[]}),
        json!({"not":[]}),
        json!({"field":"title","op":"eq"}),
        json!({"field":"title","op":"eq","value":null}),
        json!({"field":"title","op":"is_set","value":true}),
        json!({"field":"title","op":"unknown","value":"a"}),
        json!({"field":"title","op":"gt","value":"a"}),
        json!({"field":"done","op":"eq","value":"true"}),
        json!({"field":"parent","op":"eq","value":"bad"}),
        json!({"field":"created","op":"gte","value":"2026-02-30T00:00:00Z"}),
        json!({"field":"created","op":"eq","value":"2026-12-12T00:00:00+01:00"}),
        json!({"field":"id","op":"eq","value":list}),
        json!({"field":"num","op":"in","value":[]}),
        json!({"field":"tags","op":"has_any","value":[false]}),
        json!({"field":"title","op":"eq","value":"a","extra":1}),
    ] {
        assert!(
            !schema.is_valid(&json!({"list":list,"filter":filter})),
            "{filter}"
        );
    }
    for extra in [
        json!({"limit":0}),
        json!({"limit":501}),
        json!({"sort":[{"field":"title"}]}),
        json!({"group_by":{"field":"title"}}),
        json!({"unexpected":true}),
    ] {
        let mut request = extra;
        request["list"] = json!(list);
        assert!(!schema.is_valid(&request), "{request}");
    }
    let page = mrlstr_core::query::QueryPage {
        rows: vec![],
        next_cursor: None,
        groups: Some(vec![mrlstr_core::query::Group {
            key: None,
            count: 0,
        }]),
        groups_omitted: None,
        state: mrlstr_core::index::IndexState::Committed { head: None },
    };
    assert!(schema.is_valid(&serde_json::to_value(page)?));
    Ok(())
}
