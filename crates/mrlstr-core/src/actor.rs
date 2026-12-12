//! Actors: the human Profile identity or a named Agent responsible for a change.
//!
//! [`ActorId`] (`human:<ulid>` or `agent:<ulid>`) is the stable machine form
//! shared by `MrLstr-Actor` trailers and Context Entry `author` metadata. Names
//! and emails only feed the Git signature; an Actor is never an auth token.

use std::{fmt, str::FromStr};

use git2::{Signature, Time};
use ulid::Ulid;

use crate::{Error, ProfileManifest, domain::parse_canonical_ulid, manifest};

/// The person or Agent responsible for a logical change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Actor {
    /// The Profile's human, attributed with the Profile manifest `[author]`.
    Human {
        /// Profile ULID used in the Actor trailer.
        profile_id: Ulid,
        /// Git author name.
        name: String,
        /// Non-credential Git author email.
        email: String,
    },
    /// A paired Agent, attributed with a deterministic non-credential email.
    Agent {
        /// Stable Agent ULID.
        id: Ulid,
        /// Human-readable Agent name.
        name: String,
    },
}

/// Whether an [`ActorId`] names a human Profile or an Agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActorKind {
    /// A human Profile identity.
    Human,
    /// A paired Agent identity.
    Agent,
}

impl ActorKind {
    /// Lowercase spelling used in trailers and front matter.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Human => "human",
            Self::Agent => "agent",
        }
    }
}

impl fmt::Display for ActorKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// An Actor's stable identity: `human:<profile-ulid>` or `agent:<agent-ulid>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ActorId {
    kind: ActorKind,
    ulid: Ulid,
}

impl ActorId {
    /// An identity from its parts; every kind and ULID pair is valid.
    pub const fn new(kind: ActorKind, ulid: Ulid) -> Self {
        Self { kind, ulid }
    }

    /// Parse the canonical `human:<ulid>` or `agent:<ulid>` spelling.
    ///
    /// # Errors
    /// Returns [`Error::Validation`] for an unknown kind or a non-canonical ULID.
    pub fn parse(value: &str) -> Result<Self, Error> {
        let invalid = || Error::Validation("invalid actor identity".into());
        let (kind, id) = value.split_once(':').ok_or_else(invalid)?;
        let kind = match kind {
            "human" => ActorKind::Human,
            "agent" => ActorKind::Agent,
            _ => return Err(invalid()),
        };
        let ulid = parse_canonical_ulid(id).map_err(|_| invalid())?;
        Ok(Self::new(kind, ulid))
    }

    /// Human or Agent.
    pub const fn kind(self) -> ActorKind {
        self.kind
    }

    /// Profile ULID for a human, Agent ULID for an Agent.
    pub const fn ulid(self) -> Ulid {
        self.ulid
    }
}

impl fmt::Display for ActorId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}:{}", self.kind, self.ulid)
    }
}

impl FromStr for ActorId {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self, Error> {
        Self::parse(value)
    }
}

/// The time source for Commit signatures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Clock {
    /// The current system time.
    #[default]
    System,
    /// A fixed instant, for deterministic tests and replays.
    Fixed {
        /// Seconds since the Unix epoch.
        seconds: i64,
        /// UTC offset in minutes.
        offset_minutes: i32,
    },
}

impl Actor {
    /// The human Actor of a Profile, attributed with its `[author]`.
    pub fn human(profile: &ProfileManifest) -> Self {
        Self::Human {
            profile_id: profile.id,
            name: profile.author.name.clone(),
            email: profile.author.email.clone(),
        }
    }

    /// The stable trailer identity.
    pub const fn identity(&self) -> ActorId {
        match self {
            Self::Human { profile_id, .. } => ActorId::new(ActorKind::Human, *profile_id),
            Self::Agent { id, .. } => ActorId::new(ActorKind::Agent, *id),
        }
    }

    /// Git author and committer name.
    pub fn name(&self) -> &str {
        match self {
            Self::Human { name, .. } | Self::Agent { name, .. } => name,
        }
    }

    /// Git author and committer email; Agents get `agent+<ulid>@mrlstr.local`.
    pub fn email(&self) -> String {
        match self {
            Self::Human { email, .. } => email.clone(),
            Self::Agent { id, .. } => format!("agent+{id}@mrlstr.local"),
        }
    }

    /// The Git signature used as both author and committer.
    ///
    /// # Errors
    /// Returns [`Error::Validation`] for a blank name or email, control
    /// characters, or angle brackets, which would corrupt the signature line.
    pub fn signature(&self, clock: Clock) -> Result<Signature<'static>, Error> {
        let name = self.name();
        let email = self.email();
        signature_part(name, "actor name")?;
        signature_part(&email, "actor email")?;
        Ok(match clock {
            Clock::System => Signature::now(name, &email)?,
            Clock::Fixed {
                seconds,
                offset_minutes,
            } => Signature::new(name, &email, &Time::new(seconds, offset_minutes))?,
        })
    }
}

fn signature_part(value: &str, what: &str) -> Result<(), Error> {
    if manifest::is_blank(value)
        || value.trim() != value
        || value.chars().any(|character| {
            character.is_control() || matches!(character, '<' | '>' | '\u{2028}' | '\u{2029}')
        })
    {
        return Err(Error::Validation(format!(
            "{what} must be nonblank single-line text without angle brackets"
        )));
    }
    Ok(())
}
