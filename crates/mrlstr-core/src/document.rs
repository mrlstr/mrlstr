//! Item and Context Entry Markdown with a strict, flat YAML subset.
//!
//! Front matter has `---` delimiters and one bare ASCII key/value per line.
//! Values are JSON-compatible double-quoted strings, finite decimal numbers,
//! booleans, or inline arrays of strings. JSON decoding handles escaping only;
//! the framing parser rejects duplicate keys, indentation, nested maps/arrays,
//! null, aliases, anchors, tags, comments, and multiline scalars. CRLF and a
//! leading UTF-8 BOM are accepted. Emission sorts ASCII keys, quotes all strings,
//! preserves array order, normalizes body line endings, and ends in one LF.
//! General YAML and source formatting preservation are intentionally unsupported.
//! Numbers are signed i64 integers, unsigned u64 integers, or finite f64 floats.
//! A decimal point or exponent identifies a float; emission retains that marker
//! and uses the shortest representation that recovers the same f64 value.
//!
//! These are format documents, not CRUD operations or permission checks.

use std::{collections::BTreeMap, fmt::Write as _};

use jiff::Timestamp;
use serde_json::{Number, Value};
use ulid::Ulid;

use crate::{Error, Field, FieldType, ListManifest, manifest, slug};

/// Reserved single-line age envelope prefix; not ciphertext verification or decryption.
pub const SECRET_ENVELOPE_PREFIX: &str = "age:";
/// Maximum canonical Context Entry body size, in UTF-8 bytes.
pub const CONTEXT_BODY_MAX_BYTES: usize = 64 * 1024;

/// A typed custom Item value, interpreted using its List's Field declaration.
#[derive(Debug, Clone, PartialEq)]
pub enum FieldValue {
    /// Plain text.
    Text(String),
    /// Finite integer or floating-point number; integers retain full precision.
    Number(Number),
    /// ISO calendar date (`YYYY-MM-DD`).
    Date(String),
    /// One selected option.
    Select(String),
    /// Ordered selected options.
    Multiselect(Vec<String>),
    /// Boolean value.
    Checkbox(bool),
    /// URL text; URL policy and Field options are not defined by this format seam.
    Url(String),
    /// Finite numeric rating; option-defined bounds are a later policy.
    Rating(Number),
    /// Ordered related Item ULIDs; existence checks require the later CRUD seam.
    Relation(Vec<Ulid>),
    /// Opaque reserved age envelope, accepted only for a Secret Field.
    SecretEnvelope(String),
}

/// An Item's authoritative flat front matter and Markdown notes.
#[derive(Debug, Clone, PartialEq)]
pub struct ItemDocument {
    /// Stable Item ULID; the storage caller must check it against the filename.
    pub id: Ulid,
    /// Mandatory nonblank title; whitespace, BOM, and zero-width-only text is rejected.
    pub title: String,
    /// Optional completion state, applicable only to completable Lists.
    pub done: Option<bool>,
    /// Nonempty printable ASCII fractional ordering key.
    pub sort: String,
    /// RFC 3339 UTC timestamp, emitted with canonical `Z` spelling.
    pub created: String,
    /// Optional parent Item identity.
    pub parent: Option<Ulid>,
    /// Flat custom values keyed by non-reserved Field key.
    pub fields: BTreeMap<String, FieldValue>,
    /// Markdown notes, normalized only for line endings and final LF.
    pub body: String,
}

impl ItemDocument {
    /// Parse a strict front-matter document and validate it against a List.
    ///
    /// # Errors
    /// Returns [`Error::Validation`] for syntax, required values, types, or
    /// plaintext Secret Fields; invalid List formats also return [`Error::Format`].
    pub fn parse(input: &str, list: &ListManifest) -> Result<Self, Error> {
        list.validate()?;
        let (mut values, body) = parse_front_matter(input)?;
        let id = parse_ulid(&take_string(&mut values, "id")?)?;
        let title = take_string(&mut values, "title")?;
        let sort = take_string(&mut values, "sort")?;
        let created = timestamp(&take_string(&mut values, "created")?)?.to_string();
        let done = values
            .remove("done")
            .map(|value| {
                value
                    .as_bool()
                    .ok_or_else(|| invalid("done must be a boolean"))
            })
            .transpose()?;
        let parent = values
            .remove("parent")
            .map(|value| parse_ulid(&string_value(value, "parent")?))
            .transpose()?;
        let mut fields = BTreeMap::new();
        for (key, value) in values {
            manifest::validate_field_key(&key)?;
            let field = find_field(list, &key)?;
            fields.insert(key, parse_field(value, field)?);
        }
        let document = Self {
            id,
            title,
            done,
            sort,
            created,
            parent,
            fields,
            body,
        };
        document.validate(list)?;
        Ok(document)
    }

    /// Validate front matter without performing storage or permission checks.
    ///
    /// # Errors
    /// Rejects blank titles, invalid sort/timestamps, `done` on non-completable Lists,
    /// unknown/reserved keys, mismatched types, and plaintext Secret Fields.
    pub fn validate(&self, list: &ListManifest) -> Result<(), Error> {
        list.validate()?;
        if manifest::is_blank(&self.title) {
            return Err(invalid("title must not be empty"));
        }
        if self.sort.is_empty() || !self.sort.bytes().all(|byte| (b' '..=b'~').contains(&byte)) {
            return Err(invalid("sort must be nonempty printable ASCII"));
        }
        timestamp(&self.created)?;
        if self.done.is_some() && !list.is_completable() {
            return Err(invalid(
                "done is allowed only for Checklist Lists until opt-in is specified",
            ));
        }
        for (key, value) in &self.fields {
            manifest::validate_field_key(key)?;
            validate_field(value, find_field(list, key)?)?;
        }
        Ok(())
    }

    /// Serialize validated values deterministically, without authorizing a write.
    ///
    /// Existing opaque Secret envelopes can be reserialized; plaintext is never
    /// treated as protected. No encryption or ciphertext authenticity is claimed.
    ///
    /// # Errors
    /// Returns the same format and validation failures as [`Self::validate`].
    pub fn to_markdown(&self, list: &ListManifest) -> Result<String, Error> {
        self.validate(list)?;
        let mut values = BTreeMap::from([
            ("id".into(), Value::String(self.id.to_string())),
            ("title".into(), Value::String(self.title.clone())),
            ("sort".into(), Value::String(self.sort.clone())),
            (
                "created".into(),
                Value::String(timestamp(&self.created)?.to_string()),
            ),
        ]);
        if let Some(done) = self.done {
            values.insert("done".into(), Value::Bool(done));
        }
        if let Some(parent) = self.parent {
            values.insert("parent".into(), Value::String(parent.to_string()));
        }
        for (key, value) in &self.fields {
            values.insert(key.clone(), field_json(value));
        }
        Ok(emit(&values, &self.body))
    }
}

/// A Context Entry's filename key, TTL metadata, and shared Markdown body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextEntryDocument {
    /// Validated filename stem; never stored in front matter.
    pub key: String,
    /// Last writer's Actor identity (`human:<ulid>` or `agent:<ulid>`).
    pub author: String,
    /// RFC 3339 UTC write timestamp retained for index rebuild.
    pub updated: String,
    /// Optional expiry, strictly after updated and at most 90 days later.
    pub expires: Option<String>,
    /// At most 64 KiB of canonical UTF-8 Markdown.
    pub body: String,
}

impl ContextEntryDocument {
    /// Parse metadata and notes using the filename's key.
    ///
    /// # Errors
    /// Returns [`Error::Validation`] for syntax, unknown keys, invalid Actor/key,
    /// UTC timestamps, TTL, or body size.
    pub fn parse(key: &str, input: &str) -> Result<Self, Error> {
        slug::validate(key)?;
        let (mut values, body) = parse_front_matter(input)?;
        let author = take_string(&mut values, "author")?;
        let updated = timestamp(&take_string(&mut values, "updated")?)?.to_string();
        let expires = values
            .remove("expires")
            .map(|value| -> Result<String, Error> {
                Ok(timestamp(&string_value(value, "expires")?)?.to_string())
            })
            .transpose()?;
        if !values.is_empty() {
            return Err(invalid("unknown Context Entry front matter key"));
        }
        let document = Self {
            key: key.into(),
            author,
            updated,
            expires,
            body,
        };
        document.validate()?;
        Ok(document)
    }

    /// Validate filename grammar, Actor identity, UTC TTL, and body byte cap.
    ///
    /// # Errors
    /// Returns [`Error::Validation`] for invalid metadata or oversized body.
    pub fn validate(&self) -> Result<(), Error> {
        // Slugs and Context keys have exactly the same grammar/device exclusion.
        slug::validate(&self.key)?;
        self.author
            .parse::<crate::ActorId>()
            .map_err(|_| invalid("author must be a human or agent Actor identity"))?;
        let updated = timestamp(&self.updated)?;
        if let Some(expires) = &self.expires {
            let expires = timestamp(expires)?;
            let elapsed = expires.as_nanosecond() - updated.as_nanosecond();
            if elapsed <= 0 || elapsed > 90_i128 * 86_400 * 1_000_000_000 {
                return Err(invalid("expires must be after updated and within 90 days"));
            }
        }
        if canonical_body(&self.body).len() > CONTEXT_BODY_MAX_BYTES {
            return Err(invalid("context body exceeds 64 KiB"));
        }
        Ok(())
    }

    /// Emit canonical metadata and notes; no expiry deletion or storage occurs.
    ///
    /// # Errors
    /// Returns the same validation failures as [`Self::validate`].
    pub fn to_markdown(&self) -> Result<String, Error> {
        self.validate()?;
        let mut values = BTreeMap::from([
            ("author".into(), Value::String(self.author.clone())),
            (
                "updated".into(),
                Value::String(timestamp(&self.updated)?.to_string()),
            ),
        ]);
        if let Some(expires) = &self.expires {
            values.insert(
                "expires".into(),
                Value::String(timestamp(expires)?.to_string()),
            );
        }
        Ok(emit(&values, &self.body))
    }
}

fn invalid(message: &str) -> Error {
    Error::Validation(message.into())
}

fn find_field<'a>(list: &'a ListManifest, key: &str) -> Result<&'a Field, Error> {
    list.fields
        .iter()
        .find(|field| field.key == key)
        .ok_or_else(|| invalid("unknown custom Field key"))
}

fn parse_ulid(value: &str) -> Result<Ulid, Error> {
    crate::domain::parse_canonical_ulid(value)
}

/// Normalize an Item creation timestamp to nine fractional digits in UTC.
///
/// # Errors
/// Returns [`Error::Validation`] for a timestamp outside the Item file format.
pub fn normalize_created(value: &str) -> Result<String, Error> {
    Ok(format!("{:.9}", timestamp(value)?))
}

fn timestamp(value: &str) -> Result<Timestamp, Error> {
    // Jiff also accepts extensions to RFC 3339; constrain the file format first.
    let bytes = value.as_bytes();
    if bytes.len() < 20
        || bytes.last() != Some(&b'Z')
        || bytes
            .iter()
            .take(19)
            .enumerate()
            .any(|(index, byte)| match index {
                4 | 7 => *byte != b'-',
                10 => *byte != b'T',
                13 | 16 => *byte != b':',
                _ => !byte.is_ascii_digit(),
            })
        || (bytes.len() > 20
            && (bytes[19] != b'.'
                || bytes.len() < 22
                || !bytes[20..bytes.len() - 1].iter().all(u8::is_ascii_digit)))
    {
        return Err(invalid("timestamp must be RFC 3339 UTC with Z"));
    }
    value
        .parse()
        .map_err(|_| invalid("invalid RFC 3339 timestamp"))
}

fn validate_date(value: &str) -> Result<(), Error> {
    if value.len() != 10 || value.parse::<jiff::civil::Date>().is_err() {
        return Err(invalid("date must be an ISO calendar date"));
    }
    Ok(())
}

fn secret_envelope(value: &str) -> Result<(), Error> {
    if !value.starts_with(SECRET_ENVELOPE_PREFIX)
        || value.contains(['\r', '\n', '\u{85}', '\u{2028}', '\u{2029}'])
    {
        return Err(invalid(
            "secret field values cannot be written until encryption exists",
        ));
    }
    Ok(())
}

fn validate_field(value: &FieldValue, field: &Field) -> Result<(), Error> {
    if field.secret {
        return match value {
            FieldValue::SecretEnvelope(value) => secret_envelope(value),
            _ => Err(invalid(
                "secret field values cannot be written until encryption exists",
            )),
        };
    }
    let matches = matches!(
        (field.field_type, value),
        (FieldType::Text, FieldValue::Text(_))
            | (FieldType::Number, FieldValue::Number(_))
            | (FieldType::Date, FieldValue::Date(_))
            | (FieldType::Select, FieldValue::Select(_))
            | (FieldType::Multiselect, FieldValue::Multiselect(_))
            | (FieldType::Checkbox, FieldValue::Checkbox(_))
            | (FieldType::Url, FieldValue::Url(_))
            | (FieldType::Rating, FieldValue::Rating(_))
            | (FieldType::Relation, FieldValue::Relation(_))
    );
    if !matches {
        return Err(invalid(
            "custom Field value does not match its declared type",
        ));
    }
    if let FieldValue::Date(value) = value {
        validate_date(value)?;
    }
    // serde_json::Number cannot contain a non-finite value.
    Ok(())
}

fn parse_field(value: Value, field: &Field) -> Result<FieldValue, Error> {
    if field.secret {
        let value = string_value(value, "secret field")?;
        secret_envelope(&value)?;
        return Ok(FieldValue::SecretEnvelope(value));
    }
    let mismatch = || invalid("custom Field value does not match its declared type");
    Ok(match field.field_type {
        FieldType::Text => FieldValue::Text(string_value(value, &field.key)?),
        FieldType::Date => {
            let value = string_value(value, &field.key)?;
            validate_date(&value)?;
            FieldValue::Date(value)
        }
        FieldType::Select => FieldValue::Select(string_value(value, &field.key)?),
        FieldType::Url => FieldValue::Url(string_value(value, &field.key)?),
        FieldType::Number | FieldType::Rating => {
            let Value::Number(number) = value else {
                return Err(mismatch());
            };
            if field.field_type == FieldType::Number {
                FieldValue::Number(number)
            } else {
                FieldValue::Rating(number)
            }
        }
        FieldType::Checkbox => FieldValue::Checkbox(value.as_bool().ok_or_else(mismatch)?),
        FieldType::Multiselect | FieldType::Relation => {
            let Value::Array(array) = value else {
                return Err(mismatch());
            };
            let strings = array
                .into_iter()
                .map(|value| string_value(value, &field.key))
                .collect::<Result<Vec<_>, _>>()?;
            if field.field_type == FieldType::Multiselect {
                FieldValue::Multiselect(strings)
            } else {
                FieldValue::Relation(
                    strings
                        .iter()
                        .map(|value| parse_ulid(value))
                        .collect::<Result<_, _>>()?,
                )
            }
        }
    })
}

impl FieldValue {
    /// Parse a JSON value under a Field declaration, as an Item file's
    /// front matter would be.
    ///
    /// # Errors
    /// [`Error::Validation`] when the value does not match the declared type.
    pub fn from_json(value: Value, field: &Field) -> Result<Self, Error> {
        parse_field(value, field)
    }
}

impl ItemDocument {
    /// Reject select and multiselect values outside a Field's declared
    /// `options.choices`. Writes call this; reads tolerate such Items so a
    /// hand edit of the choice list cannot make a Space unreadable.
    ///
    /// # Errors
    /// [`Error::Validation`] naming the Field key and the value.
    pub fn check_choices(&self, manifest: &ListManifest) -> Result<(), Error> {
        for field in &manifest.fields {
            let Some(choices) = crate::query::choices(field)? else {
                continue;
            };
            let values: Vec<&str> = match self.fields.get(&field.key) {
                Some(FieldValue::Select(value)) => vec![value.as_str()],
                Some(FieldValue::Multiselect(values)) => {
                    values.iter().map(String::as_str).collect()
                }
                _ => continue,
            };
            if let Some(value) = values.iter().find(|value| !choices.contains(value)) {
                return Err(Error::Validation(format!(
                    "Field {:?} value {value:?} is not one of its choices",
                    field.key
                )));
            }
        }
        Ok(())
    }
}

fn field_json(value: &FieldValue) -> Value {
    match value {
        FieldValue::Text(value)
        | FieldValue::Date(value)
        | FieldValue::Select(value)
        | FieldValue::Url(value)
        | FieldValue::SecretEnvelope(value) => Value::String(value.clone()),
        FieldValue::Number(value) | FieldValue::Rating(value) => Value::Number(value.clone()),
        FieldValue::Checkbox(value) => Value::Bool(*value),
        FieldValue::Multiselect(values) => {
            Value::Array(values.iter().cloned().map(Value::String).collect())
        }
        FieldValue::Relation(values) => Value::Array(
            values
                .iter()
                .map(|id| Value::String(id.to_string()))
                .collect(),
        ),
    }
}

fn string_value(value: Value, key: &str) -> Result<String, Error> {
    if let Value::String(value) = value {
        Ok(value)
    } else {
        Err(Error::Validation(format!("{key} must be a quoted string")))
    }
}

fn take_string(values: &mut BTreeMap<String, Value>, key: &str) -> Result<String, Error> {
    string_value(
        values
            .remove(key)
            .ok_or_else(|| Error::Validation(format!("missing {key}")))?,
        key,
    )
}

fn normalize_lf(value: &str) -> String {
    value.replace("\r\n", "\n").replace('\r', "\n")
}

/// Normalize line endings to LF and end a non-empty body in exactly one LF.
pub(crate) fn canonical_body(body: &str) -> String {
    let mut body = normalize_lf(body);
    body.truncate(body.trim_end_matches('\n').len());
    if !body.is_empty() {
        body.push('\n');
    }
    body
}

fn parse_front_matter(input: &str) -> Result<(BTreeMap<String, Value>, String), Error> {
    let input = normalize_lf(input.strip_prefix('\u{feff}').unwrap_or(input));
    let remaining = input
        .strip_prefix("---\n")
        .ok_or_else(|| invalid("missing opening front matter delimiter"))?;
    let mut values = BTreeMap::new();
    let mut offset = 0;
    for line in remaining.split_inclusive('\n') {
        let text = line.strip_suffix('\n').unwrap_or(line);
        offset += line.len();
        if text == "---" {
            return Ok((values, canonical_body(&remaining[offset..])));
        }
        let (key, raw) = text
            .split_once(':')
            .ok_or_else(|| invalid("invalid front matter line"))?;
        if key.is_empty()
            || !key.as_bytes()[0].is_ascii_lowercase()
            || !key
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        {
            return Err(invalid("front matter keys must be bare ASCII Field keys"));
        }
        if !raw.starts_with([' ', '\t']) {
            return Err(invalid(
                "front matter colon must be followed by an ASCII space or tab",
            ));
        }
        let raw = raw.trim_matches([' ', '\t']);
        let mut value: Value =
            serde_json::from_str(raw).map_err(|_| invalid("invalid front matter subset value"))?;
        if value.is_number() {
            value = Value::Number(parse_number(raw)?);
        }
        if !matches!(&value, Value::String(_) | Value::Bool(_) | Value::Number(_))
            && !matches!(&value, Value::Array(array) if array.iter().all(Value::is_string))
        {
            return Err(invalid(
                "front matter values must be scalars or inline string arrays",
            ));
        }
        if values.insert(key.into(), value).is_some() {
            return Err(invalid("duplicate front matter key"));
        }
    }
    Err(invalid("missing closing front matter delimiter"))
}

enum NumberLiteral {
    Integer(i64),
    Unsigned(u64),
    Float(f64),
}

fn parse_number(raw: &str) -> Result<Number, Error> {
    // JSON checks the grammar, but its integer overflow fallback and default
    // float conversion are not the file format's exact numeric model.
    let literal = if raw.contains(['.', 'e', 'E']) {
        NumberLiteral::Float(
            raw.parse()
                .map_err(|_| invalid("invalid floating-point number"))?,
        )
    } else if let Ok(value) = raw.parse::<i64>() {
        NumberLiteral::Integer(value)
    } else {
        NumberLiteral::Unsigned(
            raw.parse()
                .map_err(|_| invalid("number is outside the supported integer range"))?,
        )
    };
    match literal {
        NumberLiteral::Integer(value) => Ok(value.into()),
        NumberLiteral::Unsigned(value) => Ok(value.into()),
        NumberLiteral::Float(value) => {
            Number::from_f64(value).ok_or_else(|| invalid("number must be finite"))
        }
    }
}

fn emit(values: &BTreeMap<String, Value>, body: &str) -> String {
    let mut output = String::from("---\n");
    for (key, value) in values {
        output.push_str(key);
        output.push_str(": ");
        emit_value(&mut output, value);
        output.push('\n');
    }
    output.push_str("---\n");
    output.push_str(&canonical_body(body));
    output
}

fn emit_value(output: &mut String, value: &Value) {
    match value {
        Value::String(value) => quoted(output, value),
        Value::Bool(value) => output.push_str(if *value { "true" } else { "false" }),
        Value::Number(value) => {
            if value.is_f64() {
                let number = value
                    .as_f64()
                    .expect("Number marked f64 contains a finite f64");
                let spelling = format!("{number:?}");
                output.push_str(&spelling);
                if !spelling.contains(['.', 'e', 'E']) {
                    output.push_str(".0");
                }
            } else {
                write!(output, "{value}").expect("writing to String cannot fail");
            }
        }
        Value::Array(values) => {
            output.push('[');
            for (index, value) in values.iter().enumerate() {
                if index != 0 {
                    output.push_str(", ");
                }
                emit_value(output, value);
            }
            output.push(']');
        }
        Value::Null | Value::Object(_) => {
            unreachable!("validated front matter never contains null or maps")
        }
    }
}

fn quoted(output: &mut String, value: &str) {
    output.push('"');
    for character in value.chars() {
        match character {
            '"' => output.push_str("\\\""),
            '\\' => output.push_str("\\\\"),
            '\n' => output.push_str("\\n"),
            '\r' => output.push_str("\\r"),
            '\t' => output.push_str("\\t"),
            '\u{08}' => output.push_str("\\b"),
            '\u{0c}' => output.push_str("\\f"),
            '\u{00}'..='\u{1f}'
            | '\u{7f}'..='\u{9f}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{fffe}'
            | '\u{ffff}' => {
                write!(output, "\\u{:04X}", u32::from(character))
                    .expect("writing to String cannot fail");
            }
            _ => output.push(character),
        }
    }
    output.push('"');
}

#[cfg(test)]
mod instant_tests {
    use super::*;

    #[test]
    fn normalized_instants_sort_chronologically() -> Result<(), Error> {
        let inputs = [
            "2026-12-12T00:00:00Z",
            "2026-12-12T00:00:00.1Z",
            "2026-12-12T00:00:00.000000001Z",
        ];
        let mut normalized = inputs
            .map(normalize_created)
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        normalized.sort();
        assert_eq!(
            normalized,
            [
                "2026-12-12T00:00:00.000000000Z",
                "2026-12-12T00:00:00.000000001Z",
                "2026-12-12T00:00:00.100000000Z"
            ]
        );
        assert!(normalize_created("2026-12-12T00:00:00+00:00").is_err());
        Ok(())
    }
}
