//! Portable Space and List directory slugs, without transliteration.

use crate::Error;

/// The parent-scoped category used for fallback and device-name suffixes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlugKind {
    /// A Space directory.
    Space,
    /// A List directory.
    List,
}

impl SlugKind {
    const fn suffix(self) -> &'static str {
        match self {
            Self::Space => "space",
            Self::List => "list",
        }
    }
}

/// Derive a slug and choose the first unused numeric suffix within its parent.
pub fn derive(name: &str, kind: SlugKind, used: &[&str]) -> String {
    let mut base = String::new();
    let mut separator = false;
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() {
            if separator && !base.is_empty() {
                base.push('-');
            }
            base.push(char::from(byte.to_ascii_lowercase()));
            separator = false;
        } else {
            separator = true;
        }
    }
    if base.is_empty() {
        base.push_str(kind.suffix());
    }
    if is_device_name(&base) {
        base.push('-');
        base.push_str(kind.suffix());
    }
    let mut candidate = base.clone();
    let mut number = 2_u64;
    while used.contains(&candidate.as_str()) {
        candidate = format!("{base}-{number}");
        number += 1;
    }
    candidate
}

/// Validate a portable, already-derived slug without silently rewriting it.
///
/// # Errors
/// Returns [`Error::Validation`] for separators, traversal, device names, or
/// anything outside lowercase ASCII alphanumeric segments joined by hyphens.
pub fn validate(slug: &str) -> Result<(), Error> {
    if slug.is_empty()
        || slug.split('-').any(|segment| {
            segment.is_empty()
                || !segment
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
        || is_device_name(slug)
    {
        return Err(Error::Validation(format!("invalid slug {slug:?}")));
    }
    Ok(())
}

fn is_device_name(name: &str) -> bool {
    matches!(name, "con" | "prn" | "aux" | "nul")
        || (name.len() == 4
            && (name.starts_with("com") || name.starts_with("lpt"))
            && matches!(name.as_bytes()[3], b'1'..=b'9'))
}
