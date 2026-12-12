//! Commit subjects: the default action-based subject and Commit Template rendering.
//!
//! The default subject is `{op}: {count} {object} in {list}`, where `object`
//! is the Op's object category, singular for one object and plural otherwise
//! (`add_items: 3 items in Reading`). In Commit Templates `{kind}` is the List
//! Kind for List operations and the object category otherwise. A List's Commit
//! Template may replace the subject; trailers are never templatable. Rendering
//! is a function callers opt into; the commit seam never applies a template on
//! its own.

use crate::{Error, Kind, commit::Op, manifest};

/// Values available to a subject: the default form and Commit Template placeholders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubjectContext {
    /// `{op}`: the operation code.
    pub op: Op,
    /// `{count}`: the number of changed logical objects.
    pub count: usize,
    /// `{list}`: the List name, or the Space name for non-List operations.
    pub list: String,
    /// `{kind}` in templates: the List's Kind; `None` for non-List operations,
    /// which use the object category instead.
    pub list_kind: Option<Kind>,
    /// `{title}`: the sole Item's title; ignored unless `count == 1`.
    pub title: Option<String>,
}

impl SubjectContext {
    /// A context without a List Kind or Item title.
    pub fn new(op: Op, count: usize, list: impl Into<String>) -> Self {
        Self {
            op,
            count,
            list: list.into(),
            list_kind: None,
            title: None,
        }
    }

    /// The deterministic default subject, e.g. `add_items: 3 items in Reading`.
    ///
    /// # Errors
    /// Returns [`Error::Validation`] if the sanitized subject is blank.
    pub fn default_subject(&self) -> Result<String, Error> {
        let object = self.op.object();
        let noun = if self.count == 1 {
            object.singular()
        } else {
            object.plural()
        };
        finish(&format!(
            "{}: {} {noun} in {}",
            self.op,
            self.count,
            single_line(&self.list)
        ))
    }

    fn placeholder(&self, name: &str) -> String {
        match name {
            "op" => self.op.as_str().to_owned(),
            "count" => self.count.to_string(),
            "kind" => self.list_kind.map_or_else(
                || self.op.object().plural().to_owned(),
                |kind| kind_name(kind).to_owned(),
            ),
            "list" => single_line(&self.list),
            "title" if self.count == 1 => self.title.as_deref().map_or_default(single_line),
            _ => String::new(),
        }
    }
}

/// The subject of a `revert` Commit: `revert: <original subject>`.
///
/// Line breaks and control characters in the original become spaces, so a
/// hand-written Commit's subject cannot inject a trailer.
///
/// # Errors
/// Returns [`Error::Validation`] if the sanitized subject is invalid.
pub fn revert_subject(original: &str) -> Result<String, Error> {
    finish(&format!("{}: {}", Op::Revert, single_line(original)))
}

/// Render a Commit Template subject.
///
/// Placeholder values cannot inject line breaks: control, separator, and
/// byte-order-mark characters in `{list}` and `{title}` become spaces. `{title}` is empty when
/// more than one Item changed.
///
/// # Errors
/// Returns [`Error::Validation`] for malformed braces, unknown placeholders,
/// characters [`validate_subject`] rejects, or a blank rendered subject.
pub fn render_subject(template: &str, context: &SubjectContext) -> Result<String, Error> {
    manifest::validate_commit_template(template)?;
    let mut output = String::new();
    let mut remaining = template;
    while let Some(start) = remaining.find('{') {
        output.push_str(&remaining[..start]);
        let tail = &remaining[start + 1..];
        let end = tail
            .find('}')
            .ok_or_else(|| Error::Validation("unclosed Commit Template placeholder".into()))?;
        output.push_str(&context.placeholder(&tail[..end]));
        remaining = &tail[end + 1..];
    }
    output.push_str(remaining);
    finish(&output)
}

/// Check that a subject is one nonblank, trimmed line without control
/// characters, line or paragraph separators, or a byte-order mark.
///
/// # Errors
/// Returns [`Error::Validation`] otherwise.
pub fn validate_subject(subject: &str) -> Result<(), Error> {
    if manifest::is_blank(subject)
        || subject.trim() != subject
        || subject.chars().any(is_forbidden_in_subject)
    {
        return Err(Error::Validation(
            "commit subject must be one nonblank trimmed line without control characters".into(),
        ));
    }
    Ok(())
}

fn finish(subject: &str) -> Result<String, Error> {
    let subject = subject.trim().to_owned();
    validate_subject(&subject)?;
    Ok(subject)
}

/// Characters no subject or Commit Template may contain: every C0/C1 control
/// (including tab and U+0085), the Unicode line and paragraph separators, and
/// the byte-order mark.
pub(crate) fn is_forbidden_in_subject(character: char) -> bool {
    character.is_control() || matches!(character, '\u{2028}' | '\u{2029}' | '\u{feff}')
}

fn single_line(value: &str) -> String {
    value
        .chars()
        .map(|character| {
            if is_forbidden_in_subject(character) {
                ' '
            } else {
                character
            }
        })
        .collect()
}

const fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Checklist => "checklist",
        Kind::Table => "table",
        Kind::Kanban => "kanban",
        Kind::Cards => "cards",
    }
}
