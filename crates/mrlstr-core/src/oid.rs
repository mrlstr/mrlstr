//! SHA-256 object IDs as validated 64-character lowercase hexadecimal strings.

use std::{fmt, str::FromStr};

use git2::ObjectFormat;

use crate::Error;

/// A SHA-256 Git object ID; never a 40-character SHA-1 spelling.
#[derive(
    Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(try_from = "String")]
pub struct Oid(String);

impl Oid {
    /// Number of hexadecimal characters in a SHA-256 OID.
    pub const HEX_LEN: usize = 64;

    /// Parse exactly 64 lowercase hexadecimal characters.
    ///
    /// # Errors
    /// Returns [`Error::Validation`] for any other spelling.
    pub fn parse(value: &str) -> Result<Self, Error> {
        if value.len() != Self::HEX_LEN
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(Error::Validation(
                "oid must be 64 lowercase hexadecimal characters".into(),
            ));
        }
        Ok(Self(value.to_owned()))
    }

    /// Convert a libgit2 OID, rejecting non-SHA-256 IDs.
    ///
    /// # Errors
    /// Returns [`Error::Validation`] if the OID is not 64 hex characters.
    pub fn from_git(oid: git2::Oid) -> Result<Self, Error> {
        Self::parse(&oid.to_string())
    }

    /// The libgit2 SHA-256 OID.
    ///
    /// # Errors
    /// Returns [`Error::Repository`] if libgit2 rejects the value.
    pub fn to_git(&self) -> Result<git2::Oid, Error> {
        Ok(git2::Oid::from_str_ext(&self.0, ObjectFormat::Sha256)?)
    }

    /// The hexadecimal spelling.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Oid {
    type Error = Error;

    fn try_from(value: String) -> Result<Self, Error> {
        Self::parse(&value)
    }
}

impl fmt::Display for Oid {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl FromStr for Oid {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self, Error> {
        Self::parse(value)
    }
}

impl AsRef<str> for Oid {
    fn as_ref(&self) -> &str {
        &self.0
    }
}
