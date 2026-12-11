//! Public JSON Schema 2020-12 fixtures validate the real serializer output.

use std::{error::Error, fs, path::Path};

use mrlstr_core::ListManifest;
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

fn validator() -> Result<jsonschema::Validator, Box<dyn Error>> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/schema/list.schema.json");
    let schema: Value = serde_json::from_str(&fs::read_to_string(path)?)?;
    Ok(jsonschema::options()
        .with_draft(jsonschema::Draft::Draft202012)
        .should_validate_formats(true)
        .build(&schema)?)
}

#[test]
fn json_schema_serializer_output() -> Result<(), Box<dyn Error>> {
    let output = ListManifest::parse(LIST)?.to_toml()?;
    let generic: toml::Value = toml::from_str(&output)?;
    let value = serde_json::to_value(generic)?;
    let validator = validator()?;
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
