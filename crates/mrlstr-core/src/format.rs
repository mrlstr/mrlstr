//! Forward-compatible read state and a deliberately minimal migration seam.
//!
//! No predecessor to format 1 exists. Future tickets must migrate a supported
//! predecessor in one attributed `migrate_format` Commit on first write; this
//! ticket never invents format 0 or publishes unattributed migration Commits.

use serde::Deserialize;
use toml::Table;

use crate::{Error, FORMAT};

/// A supported value or opaque future data that must never be rewritten.
#[derive(Debug, Clone, PartialEq)]
pub enum FormatState<T> {
    /// Fully parsed and validated supported format.
    Supported(T),
    /// Unknown higher format retained without assuming its schema.
    ReadOnly {
        /// On-disk format causing the write barrier.
        found: u32,
        /// Complete generic manifest content.
        raw: Table,
    },
}

impl<T> FormatState<T> {
    /// Whether this value requires read-only access.
    pub const fn is_read_only(&self) -> bool {
        matches!(self, Self::ReadOnly { .. })
    }

    /// Check the format barrier before any mutation.
    ///
    /// # Errors
    /// Returns [`Error::Format`] for a future manifest.
    pub const fn ensure_writable(&self) -> Result<(), Error> {
        match self {
            Self::Supported(_) => Ok(()),
            Self::ReadOnly { found, .. } => Err(Error::Format {
                found: *found,
                supported: FORMAT,
            }),
        }
    }
}

/// Migrate a known version to the current version; 1 → 1 is a no-op.
///
/// # Errors
/// Returns [`Error::Format`] for every unknown version. There is no supported
/// lower format yet, so this function has no storage or Commit side effects.
pub fn migrate(from: u32) -> Result<u32, Error> {
    crate::manifest::writable_format(from)?;
    Ok(FORMAT)
}

#[derive(Deserialize)]
struct Header {
    format: u32,
}

pub(crate) fn read<T>(
    input: &str,
    parse: impl FnOnce(&str) -> Result<T, Error>,
) -> Result<FormatState<T>, Error> {
    // Preserve unknown keys before attempting supported-schema deserialization.
    let raw: Table = toml::from_str(input)?;
    let header: Header = toml::from_str(input)?;
    if header.format > FORMAT {
        return Ok(FormatState::ReadOnly {
            found: header.format,
            raw,
        });
    }
    migrate(header.format)?;
    Ok(FormatState::Supported(parse(input)?))
}
