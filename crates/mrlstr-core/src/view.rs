//! Saved Views: typed `[[views]]` entries in a List manifest, written
//! through the Writer on the schema path (ADR 0004 keeps `_list.toml` at
//! Propose for default Agent Grants).
//!
//! The manifest keeps every entry as a raw TOML table so an entry this
//! build cannot type (a hand edit, a newer client) is reported as
//! [`ViewEntry::Invalid`] with its reason and round-tripped verbatim on the
//! next manifest write, instead of making the List unreadable.

use serde::{Deserialize, Serialize};
use toml::Table;
use ulid::Ulid;

use crate::{
    Actor, Error, Filter, Grant, GroupBy, Kind, List, ListManifest, Op, SortKey, Space,
    commit::WriteResult, crud, list, query,
};

/// Longest View name.
pub const NAME_MAX: usize = 64;

/// A typed saved View.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct View {
    /// Unique per List, ASCII-case-insensitively.
    pub name: String,
    /// Presentation; defaults to the List's Kind.
    pub layout: Kind,
    /// The filter AST, or every Item.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<Filter>,
    /// Up to three sort keys.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sort: Vec<SortKey>,
    /// Optional partition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_by: Option<GroupBy>,
}

/// What a caller supplies; `layout` defaults to the List's Kind.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewInput {
    /// 1 to 64 characters, no control characters.
    pub name: String,
    /// Presentation, or the List's Kind.
    #[serde(default)]
    pub layout: Option<Kind>,
    /// The filter AST.
    #[serde(default)]
    pub filter: Option<Filter>,
    /// Up to three sort keys.
    #[serde(default)]
    pub sort: Vec<SortKey>,
    /// Optional partition.
    #[serde(default)]
    pub group_by: Option<GroupBy>,
}

/// One `[[views]]` entry as read from the manifest.
#[derive(Debug, Clone, PartialEq)]
pub enum ViewEntry {
    /// A View this build types and validated against the List's Fields.
    Valid(View),
    /// An entry kept verbatim with the reason it was not typed.
    Invalid {
        /// The `name` key when it is a string.
        name: Option<String>,
        /// The raw table, round-tripped on the next manifest write.
        raw: Table,
        /// Why the entry was not typed.
        reason: String,
    },
}

impl ViewEntry {
    /// The entry's name, when it has one.
    pub fn name(&self) -> Option<&str> {
        match self {
            Self::Valid(view) => Some(&view.name),
            Self::Invalid { name, .. } => name.as_deref(),
        }
    }
}

/// Type every entry of `manifest.views`. A later entry repeating an
/// earlier name (ASCII-case-insensitively) is invalid, not fatal, so a hand
/// edit never makes the List unreadable.
pub fn entries(manifest: &ListManifest) -> Vec<ViewEntry> {
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    manifest
        .views
        .iter()
        .map(|raw| {
            let entry = entry(manifest, raw);
            match entry.name() {
                Some(name) if !seen.insert(name.to_ascii_lowercase()) => ViewEntry::Invalid {
                    name: Some(name.to_owned()),
                    raw: raw.clone(),
                    reason: "duplicate view name".into(),
                },
                _ => entry,
            }
        })
        .collect()
}

fn entry(manifest: &ListManifest, raw: &Table) -> ViewEntry {
    let name = raw
        .get("name")
        .and_then(toml::Value::as_str)
        .map(str::to_owned);
    match typed(manifest, raw) {
        Ok(view) => ViewEntry::Valid(view),
        Err(error) => ViewEntry::Invalid {
            name,
            raw: raw.clone(),
            reason: error.to_string(),
        },
    }
}

fn typed(manifest: &ListManifest, raw: &Table) -> Result<View, Error> {
    let mut raw = raw.clone();
    if !raw.contains_key("layout") {
        raw.insert("layout".into(), toml::Value::try_from(manifest.kind)?);
    }
    let view: View = raw.try_into()?;
    validate(manifest, &view)?;
    Ok(view)
}

/// Validate a View against the manifest's Fields with the query compiler.
fn validate(manifest: &ListManifest, view: &View) -> Result<(), Error> {
    validate_name(&view.name)?;
    query::validate_view(
        &manifest.fields,
        manifest.is_completable(),
        view.filter.as_ref(),
        &view.sort,
        view.group_by.as_ref(),
    )
}

fn validate_name(name: &str) -> Result<(), Error> {
    let length = name.chars().count();
    if length == 0 || length > NAME_MAX || name.chars().any(char::is_control) {
        return Err(Error::Validation(
            "view name must be 1 to 64 characters without control characters".into(),
        ));
    }
    Ok(())
}

fn same_name(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

/// The Views a readable List carries, valid or not.
///
/// # Errors
/// As [`list::get`].
pub fn all(
    space: &Space,
    list: Ulid,
    actor: &Actor,
    grant: &Grant,
) -> Result<Vec<ViewEntry>, Error> {
    let list = list::get(space, list, actor, grant)?;
    Ok(entries(&list.manifest))
}

/// The View named `All` every new List starts with.
pub(crate) fn seed(kind: Kind) -> Table {
    to_table(&View {
        name: "All".into(),
        layout: kind,
        filter: None,
        sort: vec![],
        group_by: None,
    })
    .unwrap_or_default()
}

fn to_table(view: &View) -> Result<Table, Error> {
    Ok(Table::try_from(view)?)
}

fn build(manifest: &ListManifest, input: ViewInput) -> Result<View, Error> {
    let view = View {
        name: input.name,
        layout: input.layout.unwrap_or(manifest.kind),
        filter: input.filter,
        sort: input.sort,
        group_by: input.group_by,
    };
    validate(manifest, &view)?;
    Ok(view)
}

/// Add a View in one Commit (`create_view: 1 view in <List>`).
///
/// # Errors
/// [`Error::Validation`] for a bad name, a duplicate name (ASCII
/// case-insensitive, against valid and invalid entries alike), or a filter,
/// sort, or group the List's Fields do not support; otherwise as
/// [`crate::Writer::commit`], including [`Error::Permission`] on
/// `lists/<slug>/_list.toml`.
pub fn create(
    space: &Space,
    list: Ulid,
    input: ViewInput,
    actor: &Actor,
    grant: &Grant,
) -> Result<WriteResult<View>, Error> {
    let guard = crud::WriteGuard::acquire(space, actor, grant)?;
    let mut next = list::resolve(space, list, actor, grant)?;
    let view = build(&next.manifest, input)?;
    if entries(&next.manifest)
        .iter()
        .any(|entry| entry.name().is_some_and(|name| same_name(name, &view.name)))
    {
        return Err(Error::Validation("duplicate view name".into()));
    }
    next.manifest.views.push(to_table(&view)?);
    publish(space, &guard, actor, grant, Op::CreateView, &next, view)
}

/// Replace the View named `name` (rename by giving a new name).
///
/// # Errors
/// [`Error::NotFound`] for an unknown name, [`Error::Validation`] when the
/// current entry is invalid (delete and recreate it) or the input is, and
/// otherwise as [`create`].
pub fn update(
    space: &Space,
    list: Ulid,
    name: &str,
    input: ViewInput,
    actor: &Actor,
    grant: &Grant,
) -> Result<WriteResult<View>, Error> {
    let guard = crud::WriteGuard::acquire(space, actor, grant)?;
    let mut next = list::resolve(space, list, actor, grant)?;
    let current = entries(&next.manifest);
    let index = current
        .iter()
        .position(|entry| entry.name().is_some_and(|n| same_name(n, name)))
        .ok_or(Error::NotFound)?;
    if !matches!(current[index], ViewEntry::Valid(_)) {
        return Err(Error::Validation(
            "view is invalid; delete it and create it again".into(),
        ));
    }
    let view = build(&next.manifest, input)?;
    if current
        .iter()
        .enumerate()
        .any(|(i, entry)| i != index && entry.name().is_some_and(|n| same_name(n, &view.name)))
    {
        return Err(Error::Validation("duplicate view name".into()));
    }
    next.manifest.views[index] = to_table(&view)?;
    publish(space, &guard, actor, grant, Op::UpdateView, &next, view)
}

/// Remove the View named `name`, valid or invalid. Deleting a View edits a
/// manifest, so `confirm_deletes` does not apply.
///
/// # Errors
/// [`Error::NotFound`] for an unknown name; otherwise as [`create`].
pub fn delete(
    space: &Space,
    list: Ulid,
    name: &str,
    actor: &Actor,
    grant: &Grant,
) -> Result<WriteResult<()>, Error> {
    let guard = crud::WriteGuard::acquire(space, actor, grant)?;
    let mut next = list::resolve(space, list, actor, grant)?;
    let index = entries(&next.manifest)
        .iter()
        .position(|entry| entry.name().is_some_and(|n| same_name(n, name)))
        .ok_or(Error::NotFound)?;
    next.manifest.views.remove(index);
    publish(space, &guard, actor, grant, Op::DeleteView, &next, ())
}

fn publish<T>(
    space: &Space,
    guard: &crud::WriteGuard,
    actor: &Actor,
    grant: &Grant,
    op: Op,
    next: &List,
    value: T,
) -> Result<WriteResult<T>, Error> {
    let changes = vec![crud::write(next.manifest_path(), next.manifest.to_toml()?)];
    crud::commit(
        space,
        guard,
        actor,
        grant,
        &crate::SubjectContext::new(op, 1, &next.manifest.name),
        changes,
        value,
    )
}

/// The valid Views that reference a Field `next` no longer declares with
/// the same type, or that no longer validate, for `update_schema`.
pub(crate) fn broken_by(old: &ListManifest, next: &ListManifest) -> Vec<String> {
    let mut names = Vec::new();
    for entry in entries(old) {
        let ViewEntry::Valid(view) = entry else {
            continue;
        };
        let retyped = references(&view).into_iter().any(|key| {
            old.fields.iter().any(|field| field.key == key)
                && next
                    .fields
                    .iter()
                    .find(|field| field.key == key)
                    .is_none_or(|field| {
                        old.fields
                            .iter()
                            .any(|was| was.key == key && was.field_type != field.field_type)
                    })
        });
        if retyped || validate(next, &view).is_err() {
            names.push(view.name);
        }
    }
    names
}

/// Every Field name a View's filter, sort, and group name.
fn references(view: &View) -> Vec<&str> {
    fn walk<'a>(filter: &'a Filter, out: &mut Vec<&'a str>) {
        match filter {
            Filter::Leaf(leaf) => out.push(&leaf.field),
            Filter::And { and: children } | Filter::Or { or: children } => {
                for child in children {
                    walk(child, out);
                }
            }
            Filter::Not { not } => walk(not, out),
        }
    }
    let mut out = Vec::new();
    if let Some(filter) = &view.filter {
        walk(filter, &mut out);
    }
    out.extend(view.sort.iter().map(|key| key.field.as_str()));
    if let Some(group) = &view.group_by {
        out.push(&group.field);
    }
    out
}
