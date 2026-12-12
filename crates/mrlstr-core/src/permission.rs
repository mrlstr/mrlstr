//! Grants as ordered pathspec rules checked against a Commit's actual tree diff.
//!
//! ADR 0004: rules are gitignore-style globs over repository-relative `/`
//! paths, the last matching rule wins, and an unmatched path gets
//! [`RuleLevel::None`]. A pattern without an inner `/` matches the basename at
//! any depth (so `_list.toml` hits `lists/<slug>/_list.toml`); a leading `/`
//! anchors it; a trailing `/` matches everything below a directory. `*` never
//! crosses `/` and `**` spans directories. Negation (`!`) is not supported and
//! is rejected rather than silently ignored. Reveal is a boolean on the
//! [`Grant`], never a rule level.

use std::fmt;

use globset::{GlobBuilder, GlobMatcher};
use ulid::Ulid;

use crate::{Error, GrantLevel};

/// Access a pathspec rule gives to matching paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RuleLevel {
    /// No access; also the level of unmatched paths.
    None,
    /// Observation only.
    Read,
    /// Changes must become Proposals; never a direct Commit.
    Propose,
    /// Direct Commits.
    Write,
}

impl RuleLevel {
    /// Lowercase spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Read => "read",
            Self::Propose => "propose",
            Self::Write => "write",
        }
    }
}

impl fmt::Display for RuleLevel {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl From<GrantLevel> for RuleLevel {
    fn from(level: GrantLevel) -> Self {
        match level {
            GrantLevel::Read => Self::Read,
            GrantLevel::Propose => Self::Propose,
            GrantLevel::Write => Self::Write,
        }
    }
}

/// One ordered `(pathspec, level)` rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathRule {
    /// Gitignore-style glob over repository-relative paths.
    pub pattern: String,
    /// Level given to matching paths.
    pub level: RuleLevel,
}

impl PathRule {
    /// A rule from a pattern and level.
    pub fn new(pattern: impl Into<String>, level: RuleLevel) -> Self {
        Self {
            pattern: pattern.into(),
            level,
        }
    }

    /// ADR 0004 defaults, in order: `lists/**` → Grant level, `context/**` →
    /// Write, `_list.toml` → Propose, `_space.toml` → None.
    pub fn defaults(level: GrantLevel) -> Vec<Self> {
        vec![
            Self::new("lists/**", level.into()),
            Self::new("context/**", RuleLevel::Write),
            Self::new("_list.toml", RuleLevel::Propose),
            Self::new("_space.toml", RuleLevel::None),
        ]
    }
}

/// Permission for an Actor to access one Space repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    /// The only Space this Grant covers.
    pub space_id: Ulid,
    /// The Grant level substituted into the default `lists/**` rule.
    pub level: GrantLevel,
    /// Ordered rules; the last match wins.
    pub rules: Vec<PathRule>,
    /// Reserved Secret Field plaintext permission; never implied by a level.
    pub reveal: bool,
}

impl Grant {
    /// The M1 human Actor's implicit all-paths Write Grant (`**` → Write).
    pub fn implicit_human(space_id: Ulid) -> Self {
        Self {
            space_id,
            level: GrantLevel::Write,
            rules: vec![PathRule::new("**", RuleLevel::Write)],
            reveal: false,
        }
    }

    /// A Grant with the ADR 0004 default rules, used for synthetic Agent Grants.
    pub fn default_rules(space_id: Ulid, level: GrantLevel) -> Self {
        Self {
            space_id,
            level,
            rules: PathRule::defaults(level),
            reveal: false,
        }
    }

    /// The level for one repository-relative path.
    ///
    /// # Errors
    /// Returns [`Error::Validation`] for an invalid or unsupported pattern.
    pub fn level_for(&self, path: &str) -> Result<RuleLevel, Error> {
        Ok(Compiled::new(&self.rules)?.level_for(path))
    }

    /// Require Write on every path of an actual tree diff; renames check both
    /// paths. Read and Propose never authorize a direct Commit.
    ///
    /// # Errors
    /// Returns [`Error::Permission`] naming the first denied path and the level
    /// found there, or [`Error::Validation`] for an invalid pattern.
    pub fn check(&self, changes: &[PathChange]) -> Result<(), Error> {
        let compiled = Compiled::new(&self.rules)?;
        for change in changes {
            for path in change.paths() {
                let level = compiled.level_for(path);
                if level != RuleLevel::Write {
                    return Err(Error::Permission {
                        path: path.to_owned(),
                        level,
                    });
                }
            }
        }
        Ok(())
    }
}

/// Free-function form of [`Grant::check`].
///
/// # Errors
/// See [`Grant::check`].
pub fn check(grant: &Grant, changes: &[PathChange]) -> Result<(), Error> {
    grant.check(changes)
}

/// How a path changed between two trees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChangeKind {
    /// The path is new.
    Added,
    /// The path's content or mode changed.
    Modified,
    /// The path was removed.
    Deleted,
    /// The path was moved from `from`, possibly with edits.
    Renamed {
        /// The previous path.
        from: String,
    },
}

/// One path of an actual tree diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathChange {
    /// Repository-relative path after the change (the removed path for a deletion).
    pub path: String,
    /// The change at this path.
    pub kind: ChangeKind,
}

impl PathChange {
    /// Every path this change touches: the old path of a rename, then `path`.
    pub fn paths(&self) -> impl Iterator<Item = &str> {
        let from = match &self.kind {
            ChangeKind::Renamed { from } => Some(from.as_str()),
            _ => None,
        };
        from.into_iter().chain(std::iter::once(self.path.as_str()))
    }
}

struct Compiled {
    rules: Vec<(GlobMatcher, bool, RuleLevel)>,
}

impl Compiled {
    fn new(rules: &[PathRule]) -> Result<Self, Error> {
        let rules = rules
            .iter()
            .map(|rule| {
                let (glob, basename) = gitignore_glob(&rule.pattern)?;
                let matcher = GlobBuilder::new(&glob)
                    .literal_separator(true)
                    .backslash_escape(true)
                    .build()
                    .map_err(|error| {
                        Error::Validation(format!(
                            "invalid Grant pattern {:?}: {error}",
                            rule.pattern
                        ))
                    })?
                    .compile_matcher();
                Ok((matcher, basename, rule.level))
            })
            .collect::<Result<_, Error>>()?;
        Ok(Self { rules })
    }

    fn level_for(&self, path: &str) -> RuleLevel {
        let basename = path.rsplit('/').next().unwrap_or(path);
        self.rules
            .iter()
            .rev()
            .find(|(matcher, is_basename, _)| {
                matcher.is_match(if *is_basename { basename } else { path })
            })
            .map_or(RuleLevel::None, |(_, _, level)| *level)
    }
}

// Returns the globset pattern and whether it matches basenames only.
fn gitignore_glob(pattern: &str) -> Result<(String, bool), Error> {
    if pattern.is_empty() || pattern.starts_with('!') || pattern == "/" {
        return Err(Error::Validation(format!(
            "unsupported Grant pattern {pattern:?}"
        )));
    }
    let (body, directory) = pattern
        .strip_suffix('/')
        .map_or((pattern, false), |body| (body, true));
    let anchored = body.starts_with('/');
    let body = body.trim_start_matches('/');
    let has_slash = anchored || body.contains('/');
    Ok(match (has_slash, directory) {
        (false, false) => (body.to_owned(), true),
        (false, true) => (format!("**/{body}/**"), false),
        (true, false) => (body.to_owned(), false),
        (true, true) => (format!("{body}/**"), false),
    })
}
