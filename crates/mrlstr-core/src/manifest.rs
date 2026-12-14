//! Format-v1 manifests with serde parsing and canonical TOML emission.
//!
//! `toml::Table` defaults to a sorted map, but Cargo feature unification can
//! enable insertion ordering, and toml's serializer chooses literal/multiline
//! strings without a force-double-quotes option. A small value emitter therefore
//! explicitly sorts every map and quotes every string. Root scalars precede
//! ordered table sections; nested maps/value arrays are inline, as in the spec's
//! Field options example. Opaque sections preserve TOML values (including native
//! datetimes), not source comments, whitespace, or quote style: byte-preserving
//! source formatting would contradict canonical serialization.
//!
//! Supported manifests and typed sections reject unknown keys. Opaque `templates`
//! and `views` tables are the forward-compatibility escape hatch; future formats
//! are retained as complete generic tables before strict deserialization.

use std::{
    collections::HashSet,
    fmt::Write as _,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use toml::{Table, Value};
use ulid::Ulid;

use crate::{Error, Kind, slug};

/// Highest supported authoritative manifest format.
pub const FORMAT: u32 = 1;

/// Human Commit attribution stored only in the Profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Author {
    /// Human-readable author name.
    pub name: String,
    /// Non-credential author email.
    pub email: String,
}

/// An ordered reference to a Space repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpaceReference {
    /// Human-readable Space name.
    pub name: String,
    /// Portable directory slug.
    pub slug: String,
    /// Relative repository path below the Profile data directory.
    pub path: PathBuf,
}

/// The `mrlstr.toml` Profile manifest.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileManifest {
    /// On-disk format version.
    pub format: u32,
    /// Stable Profile identity.
    #[serde(with = "ulid_string")]
    pub id: Ulid,
    /// Human Commit attribution.
    pub author: Author,
    /// Parent-scoped, ordered Space references.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spaces: Vec<SpaceReference>,
    /// Reserved opaque List Templates, in source order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub templates: Vec<Table>,
}

/// The `_space.toml` Space manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpaceManifest {
    /// On-disk format version.
    pub format: u32,
    /// Stable Space identity.
    #[serde(with = "ulid_string")]
    pub id: Ulid,
    /// Human-readable Space name.
    pub name: String,
    /// Decorative icon token.
    pub icon: String,
    /// Decorative color token.
    pub color: String,
    /// Whether Agent deletions require human confirmation.
    pub confirm_deletes: bool,
}

/// A Field's declared value type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FieldType {
    /// Plain text.
    Text,
    /// A finite number.
    Number,
    /// An ISO date.
    Date,
    /// One selected option.
    Select,
    /// Multiple selected options.
    Multiselect,
    /// A boolean.
    Checkbox,
    /// A URL.
    Url,
    /// A numeric rating.
    Rating,
    /// Related Item identities.
    Relation,
}

/// A List's Field definition, not an Item value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Field {
    /// Unique, non-reserved ASCII key.
    pub key: String,
    /// Human-readable Field name.
    pub name: String,
    /// Declared value type.
    #[serde(rename = "type")]
    pub field_type: FieldType,
    /// Opaque type-specific options.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<Table>,
    /// Optional fractional ordering string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort: Option<String>,
    /// Reserved secrecy declaration; encryption is not implemented.
    #[serde(default)]
    pub secret: bool,
}

/// Reserved, validated Commit subject template.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommitTemplate {
    /// Subject pattern; trailers are never templatable.
    pub template: String,
}

/// The `_list.toml` List manifest.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListManifest {
    /// On-disk format version.
    pub format: u32,
    /// Stable List identity within its Space.
    #[serde(with = "ulid_string")]
    pub id: Ulid,
    /// Human-readable List name.
    pub name: String,
    /// Default presentation.
    pub kind: Kind,
    /// Explicit completion opt-in; Checklist Lists are completable regardless.
    #[serde(default)]
    pub completable: bool,
    /// Ordered Field definitions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<Field>,
    /// Reserved opaque Views, in source order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub views: Vec<Table>,
    /// Optional Commit Template reservation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<CommitTemplate>,
}

// Shared format boundary; only domain validation differs between manifests.
trait Manifest: Serialize + DeserializeOwned {
    fn validate_manifest(&self) -> Result<(), Error>;

    fn read(input: &str) -> Result<crate::FormatState<Self>, Error> {
        crate::format::read(input, Self::parse)
    }

    fn parse(input: &str) -> Result<Self, Error> {
        let manifest: Self = toml::from_str(input)?;
        manifest.validate_manifest()?;
        Ok(manifest)
    }

    fn to_toml(&self) -> Result<String, Error> {
        self.validate_manifest()?;
        canonical(self)
    }
}

impl Manifest for ProfileManifest {
    fn validate_manifest(&self) -> Result<(), Error> {
        self.validate()
    }
}

impl Manifest for SpaceManifest {
    fn validate_manifest(&self) -> Result<(), Error> {
        self.validate()
    }
}

impl Manifest for ListManifest {
    fn validate_manifest(&self) -> Result<(), Error> {
        self.validate()
    }
}

impl ProfileManifest {
    /// Read a supported manifest or retain a future format as opaque read-only data.
    ///
    /// # Errors
    /// Returns TOML, validation, or unknown lower-format errors.
    pub fn read(input: &str) -> Result<crate::FormatState<Self>, Error> {
        <Self as Manifest>::read(input)
    }

    /// Parse and validate a Profile manifest.
    ///
    /// # Errors
    /// Returns syntax, format, or validation errors for invalid input.
    pub fn parse(input: &str) -> Result<Self, Error> {
        <Self as Manifest>::parse(input)
    }

    /// Validate Profile references and reserved data.
    ///
    /// # Errors
    /// Rejects unsupported formats, duplicate slugs/paths, unsafe paths,
    /// non-portable slugs, and non-finite numbers.
    pub fn validate(&self) -> Result<(), Error> {
        writable_format(self.format)?;
        nonempty(&self.author.name, "profile author name")?;
        let mut slugs = HashSet::new();
        let mut paths = HashSet::new();
        for space in &self.spaces {
            slug::validate(&space.slug)?;
            let path = relative_path(&space.path)?;
            if !slugs.insert(&space.slug) || !paths.insert(path) {
                return Err(Error::Validation("duplicate Space slug or path".into()));
            }
        }
        validate_finite(&Value::try_from(self)?)?;
        Ok(())
    }

    /// Serialize a validated Profile to canonical UTF-8 TOML.
    ///
    /// # Errors
    /// Returns format, validation, or TOML representation errors.
    pub fn to_toml(&self) -> Result<String, Error> {
        Manifest::to_toml(self)
    }

    /// Resolve Space paths, rejecting existing symlink escapes.
    ///
    /// # Errors
    /// Returns filesystem or validation errors if a reference escapes `root`.
    pub fn validate_paths(&self, root: &Path) -> Result<(), Error> {
        self.validate()?;
        let root = root.canonicalize()?;
        for space in &self.spaces {
            let mut candidate = root.clone();
            for component in space.path.components() {
                candidate.push(component);
                match candidate.symlink_metadata() {
                    Ok(_) => {
                        candidate = candidate.canonicalize()?;
                        if !candidate.starts_with(&root) {
                            return Err(Error::Validation("space path escapes Profile".into()));
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
                    Err(error) => return Err(error.into()),
                }
            }
        }
        Ok(())
    }
}

impl SpaceManifest {
    /// Read a supported manifest or retain a future format as opaque read-only data.
    ///
    /// # Errors
    /// Returns TOML, validation, or unknown lower-format errors.
    pub fn read(input: &str) -> Result<crate::FormatState<Self>, Error> {
        <Self as Manifest>::read(input)
    }

    /// Parse and validate a supported Space manifest.
    ///
    /// # Errors
    /// Returns syntax, format, or validation errors. Use the Space handle to
    /// open future formats read-only without decoding their unknown schema.
    pub fn parse(input: &str) -> Result<Self, Error> {
        <Self as Manifest>::parse(input)
    }

    /// Validate this manifest before schema save.
    ///
    /// # Errors
    /// Rejects unsupported formats and empty names.
    pub fn validate(&self) -> Result<(), Error> {
        writable_format(self.format)?;
        nonempty(&self.name, "space name")
    }

    /// Serialize a supported Space manifest to canonical TOML.
    ///
    /// # Errors
    /// Returns format, validation, or TOML representation errors.
    pub fn to_toml(&self) -> Result<String, Error> {
        Manifest::to_toml(self)
    }
}

impl ListManifest {
    /// Whether Items may carry `done`, including the implicit Checklist opt-in.
    pub fn is_completable(&self) -> bool {
        self.completable || self.kind == Kind::Checklist
    }

    /// Read a supported manifest or retain a future format as opaque read-only data.
    ///
    /// # Errors
    /// Returns TOML, validation, or unknown lower-format errors.
    pub fn read(input: &str) -> Result<crate::FormatState<Self>, Error> {
        <Self as Manifest>::read(input)
    }

    /// Parse and validate a List manifest.
    ///
    /// # Errors
    /// Returns syntax, format, or validation errors for invalid input.
    pub fn parse(input: &str) -> Result<Self, Error> {
        <Self as Manifest>::parse(input)
    }

    /// Validate Field keys, the Commit Template, and opaque values.
    ///
    /// # Errors
    /// Rejects unsupported formats, empty names, duplicate/reserved/invalid
    /// Field keys, malformed templates, and non-finite numbers.
    pub fn validate(&self) -> Result<(), Error> {
        writable_format(self.format)?;
        nonempty(&self.name, "list name")?;
        let mut keys = HashSet::new();
        for field in &self.fields {
            validate_field_key(&field.key)?;
            nonempty(&field.name, "field name")?;
            if !keys.insert(&field.key) {
                return Err(Error::Validation(format!(
                    "duplicate Field key {:?}",
                    field.key
                )));
            }
        }
        if let Some(commit) = &self.commit {
            validate_commit_template(&commit.template)?;
        }
        validate_finite(&Value::try_from(self)?)
    }

    /// Serialize a validated List manifest to canonical TOML.
    ///
    /// # Errors
    /// Returns format, validation, or TOML representation errors.
    pub fn to_toml(&self) -> Result<String, Error> {
        Manifest::to_toml(self)
    }

    /// The checks a schema write adds on top of [`Self::validate`]: every
    /// `options.choices` is well formed and declared only on select or
    /// multiselect Fields. Reads skip these so a hand edit stays readable.
    ///
    /// # Errors
    /// [`Error::Validation`] naming the Field.
    pub fn validate_for_write(&self) -> Result<(), Error> {
        self.validate()?;
        for field in &self.fields {
            let has_choices = field
                .options
                .as_ref()
                .is_some_and(|options| options.contains_key("choices"));
            if has_choices
                && !matches!(field.field_type, FieldType::Select | FieldType::Multiselect)
            {
                return Err(Error::Validation(format!(
                    "Field {:?} has choices but is not select or multiselect",
                    field.key
                )));
            }
            crate::query::choices(field)?;
        }
        Ok(())
    }
}

/// Validate a non-reserved Field key.
///
/// # Errors
/// Returns [`Error::Validation`] for reserved keys or non-matching ASCII syntax.
pub fn validate_field_key(key: &str) -> Result<(), Error> {
    if !key.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        || !key
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        || matches!(key, "id" | "title" | "done" | "sort" | "created" | "parent")
    {
        return Err(Error::Validation(format!(
            "invalid or reserved Field key {key:?}"
        )));
    }
    Ok(())
}

/// Validate a Commit subject template without activating template rendering.
///
/// # Errors
/// Rejects blank subjects, every character a rendered subject may not contain
/// (so a saved template cannot fail at render time), malformed braces, and
/// unknown placeholders.
pub fn validate_commit_template(template: &str) -> Result<(), Error> {
    if is_blank(template)
        || template
            .chars()
            .any(crate::subject::is_forbidden_in_subject)
    {
        return Err(Error::Validation(
            "commit template must be a nonempty single-line subject".into(),
        ));
    }
    let mut remaining = template;
    while let Some(position) = remaining.find(['{', '}']) {
        if remaining.as_bytes()[position] == b'}' {
            return Err(Error::Validation("unmatched Commit Template brace".into()));
        }
        let tail = &remaining[position + 1..];
        let end = tail
            .find('}')
            .ok_or_else(|| Error::Validation("unclosed Commit Template placeholder".into()))?;
        if !matches!(&tail[..end], "op" | "count" | "kind" | "list" | "title") {
            return Err(Error::Validation(
                "unknown Commit Template placeholder".into(),
            ));
        }
        remaining = &tail[end + 1..];
    }
    Ok(())
}

pub(crate) fn writable_format(found: u32) -> Result<(), Error> {
    if found != FORMAT {
        return Err(Error::Format {
            found,
            supported: FORMAT,
        });
    }
    Ok(())
}

pub(crate) fn is_blank(value: &str) -> bool {
    value.chars().all(|character| {
        character.is_whitespace() || matches!(character, '\u{feff}' | '\u{200b}'..='\u{200d}')
    })
}

fn nonempty(value: &str, name: &str) -> Result<(), Error> {
    if is_blank(value) {
        return Err(Error::Validation(format!("{name} must not be empty")));
    }
    Ok(())
}

fn relative_path(path: &Path) -> Result<&Path, Error> {
    let text = path
        .to_str()
        .ok_or_else(|| Error::Validation("space path is not UTF-8".into()))?;
    // Reject backslashes: shared manifests must not confuse Unix filenames with Windows separators.
    if text.is_empty() || text.contains(['\\', ':', '\0']) || text.starts_with('/') {
        return Err(Error::Validation("space path must be relative".into()));
    }
    if text
        .split('/')
        .any(|component| matches!(component, "" | "." | ".."))
    {
        return Err(Error::Validation(
            "space path must not contain empty or traversal components".into(),
        ));
    }
    Ok(path)
}

pub(crate) mod ulid_string {
    use serde::{Deserialize, Deserializer, Serializer, de::Error as _};
    use ulid::Ulid;

    pub fn serialize<S: Serializer>(id: &Ulid, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&id.to_string())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Ulid, D::Error> {
        let value = String::deserialize(deserializer)?;
        let id = Ulid::from_string(&value).map_err(D::Error::custom)?;
        // The public schema uses canonical uppercase Crockford spelling. The
        // crate parser also accepts lowercase aliases; require its canonical form.
        if id.to_string() != value {
            return Err(D::Error::custom(
                "ULID must use canonical Crockford spelling",
            ));
        }
        Ok(id)
    }
}

fn validate_finite(value: &Value) -> Result<(), Error> {
    match value {
        Value::Float(number) if !number.is_finite() => {
            Err(Error::Validation("non-finite TOML number".into()))
        }
        Value::Table(table) => table.values().try_for_each(validate_finite),
        Value::Array(array) => array.iter().try_for_each(validate_finite),
        _ => Ok(()),
    }
}

fn sorted(table: &Table) -> Vec<(&String, &Value)> {
    let mut entries: Vec<_> = table.iter().collect();
    entries.sort_unstable_by(|(left, _), (right, _)| left.as_bytes().cmp(right.as_bytes()));
    entries
}

fn canonical(manifest: &impl Serialize) -> Result<String, Error> {
    let value = Value::try_from(manifest)?;
    validate_finite(&value)?;
    let table = value
        .as_table()
        .ok_or_else(|| Error::Validation("manifest must be a table".into()))?;
    let mut output = String::new();
    for (key, value) in sorted(table) {
        if !is_section(value) {
            entry(&mut output, key, value);
        }
    }
    for (key, value) in sorted(table) {
        match value {
            Value::Table(table) => section(&mut output, key, table, false),
            Value::Array(array) if is_section(value) => {
                for value in array {
                    if let Value::Table(table) = value {
                        section(&mut output, key, table, true);
                    }
                }
            }
            _ => {}
        }
    }
    Ok(output)
}

fn is_section(value: &Value) -> bool {
    matches!(value, Value::Table(_))
        || matches!(value, Value::Array(array) if !array.is_empty() && array.iter().all(Value::is_table))
}

fn section(output: &mut String, key: &str, table: &Table, array: bool) {
    output.push('\n');
    output.push_str(if array { "[[" } else { "[" });
    emit_key(output, key);
    output.push_str(if array { "]]\n" } else { "]\n" });
    for (key, value) in sorted(table) {
        entry(output, key, value);
    }
}

fn entry(output: &mut String, key: &str, value: &Value) {
    emit_key(output, key);
    output.push_str(" = ");
    emit_value(output, value);
    output.push('\n');
}

fn emit_key(output: &mut String, key: &str) {
    if !key.is_empty()
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        output.push_str(key);
    } else {
        quoted(output, key);
    }
}

fn emit_value(output: &mut String, value: &Value) {
    match value {
        Value::String(string) => quoted(output, string),
        Value::Integer(number) => {
            write!(output, "{number}").expect("writing to String cannot fail");
        }
        Value::Float(number) => {
            let text = number.to_string();
            output.push_str(&text);
            if !text.contains(['.', 'e', 'E']) {
                output.push_str(".0");
            }
        }
        Value::Boolean(boolean) => output.push_str(if *boolean { "true" } else { "false" }),
        Value::Datetime(datetime) => {
            write!(output, "{datetime}").expect("writing to String cannot fail");
        }
        Value::Array(array) => {
            output.push('[');
            for (index, value) in array.iter().enumerate() {
                if index != 0 {
                    output.push_str(", ");
                }
                emit_value(output, value);
            }
            output.push(']');
        }
        Value::Table(table) => {
            output.push('{');
            for (index, (key, value)) in sorted(table).into_iter().enumerate() {
                if index != 0 {
                    output.push_str(", ");
                }
                emit_key(output, key);
                output.push_str(" = ");
                emit_value(output, value);
            }
            output.push('}');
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
            '\u{00}'..='\u{1f}' | '\u{7f}' => {
                write!(output, "\\u{:04X}", u32::from(character))
                    .expect("writing to String cannot fail");
            }
            _ => output.push(character),
        }
    }
    output.push('"');
}
