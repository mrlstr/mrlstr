//! Grants as ordered pathspec rules checked against a Commit's actual tree diff.
//!
//! ADR 0004: rules are gitignore-style globs over repository-relative `/`
//! paths, the last matching rule wins, and an unmatched path gets
//! [`RuleLevel::None`]. As in gitignore, a rule that matches a directory
//! covers everything below it: each rule is tried against the path and every
//! ancestor directory (`lists`, `lists/reading`, `lists/reading/items` for
//! `lists/reading/items/<ULID>.md`). A pattern without an inner `/` matches
//! the basename of the path or of any ancestor (so `_list.toml` hits
//! `lists/<slug>/_list.toml` and `reading` covers `lists/reading/`); a leading
//! `/` anchors it; a trailing `/` matches directories only. `*` never crosses
//! `/` and `**` spans directories.
//!
//! Gitignore has no braces or character classes and core supports no
//! negation, so patterns containing `{`, `}`, `[`, `]`, or `!`, or starting
//! with whitespace, are rejected when the [`Grant`] is built instead of being
//! read in a way the author did not mean. Reveal is a boolean on the
//! [`Grant`], never a rule level.
//!
//! A Grant is bound to one Space and one Actor, and its rules cannot change
//! after construction. Only a human Actor can hold the implicit all-paths
//! Grant.

use std::fmt;

use globset::{GlobBuilder, GlobMatcher};
use ulid::Ulid;

use crate::{
    Error, GrantLevel,
    actor::{ActorId, ActorKind},
};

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
    /// Grant level, `_list.toml` → Propose, `_space.toml` → None.
    pub fn defaults(level: GrantLevel) -> Vec<Self> {
        vec![
            Self::new("lists/**", level.into()),
            Self::new("context/**", level.into()),
            Self::new("_list.toml", RuleLevel::Propose),
            Self::new("_space.toml", RuleLevel::None),
        ]
    }
}

/// Permission for one Actor to access one Space repository.
///
/// Fields are private so rules cannot be changed after the patterns were
/// validated or after the Grant was handed to a Writer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    space_id: Ulid,
    actor: ActorId,
    level: GrantLevel,
    rules: Vec<PathRule>,
    reveal: bool,
}

impl Grant {
    /// A Grant with explicit ordered rules.
    ///
    /// # Errors
    /// Returns [`Error::Validation`] for an empty, negated, brace, character
    /// class, or otherwise unsupported pattern.
    pub fn new(
        space_id: Ulid,
        actor: ActorId,
        level: GrantLevel,
        rules: Vec<PathRule>,
        reveal: bool,
    ) -> Result<Self, Error> {
        Compiled::new(&rules)?;
        Ok(Self {
            space_id,
            actor,
            level,
            rules,
            reveal,
        })
    }

    /// The M1 human Actor's implicit all-paths Write Grant (`**` → Write).
    ///
    /// # Errors
    /// Returns [`Error::Permission`] with an empty path for an Agent: Agents
    /// only ever hold explicit Grants.
    pub fn implicit_human(space_id: Ulid, actor: ActorId) -> Result<Self, Error> {
        if actor.kind() != ActorKind::Human {
            return Err(Error::Permission {
                path: String::new(),
                level: RuleLevel::None,
            });
        }
        Ok(Self {
            space_id,
            actor,
            level: GrantLevel::Write,
            rules: vec![PathRule::new("**", RuleLevel::Write)],
            reveal: false,
        })
    }

    /// A Grant with the ADR 0004 default rules, used for synthetic Agent Grants.
    pub fn default_rules(space_id: Ulid, actor: ActorId, level: GrantLevel) -> Self {
        Self {
            space_id,
            actor,
            level,
            rules: PathRule::defaults(level),
            reveal: false,
        }
    }

    /// The only Space this Grant covers.
    pub const fn space_id(&self) -> Ulid {
        self.space_id
    }

    /// The only Actor that may present this Grant.
    pub const fn actor(&self) -> ActorId {
        self.actor
    }

    /// The Grant level substituted into the default `lists/**` rule.
    pub const fn level(&self) -> GrantLevel {
        self.level
    }

    /// Ordered rules; the last match wins.
    pub fn rules(&self) -> &[PathRule] {
        &self.rules
    }

    /// Reserved Secret Field plaintext permission; never implied by a level.
    pub const fn reveal(&self) -> bool {
        self.reveal
    }

    /// The level for one repository-relative path.
    ///
    /// # Errors
    /// Returns [`Error::Validation`] for an invalid or unsupported pattern.
    pub fn level_for(&self, path: &str) -> Result<RuleLevel, Error> {
        Ok(Compiled::new(&self.rules)?.level_for(path))
    }

    /// Require Write on every path of a tree diff; renames check both paths.
    /// Read and Propose never authorize a direct Commit.
    ///
    /// This is the plain rule table. A Commit uses [`Grant::check_commit`],
    /// which adds the ADR 0004 exception for a new List manifest.
    ///
    /// # Errors
    /// Returns [`Error::Permission`] naming the first denied path and the level
    /// found there, or [`Error::Validation`] for an invalid pattern.
    pub fn check(&self, changes: &[PathChange]) -> Result<(), Error> {
        self.check_commit(changes, |_| Ok(false))
    }

    /// [`Grant::check`] with the ADR 0004 exception: an `Added`
    /// `lists/<one segment>/_list.toml` that the rules place at Propose takes
    /// the Grant level instead, when `fresh_list(path)` reports that no List
    /// with the manifest's ULID exists in HEAD. A rule that places the path at
    /// None or Read is never lifted, so a narrower deny still holds, and any
    /// other change to a manifest keeps its rule level.
    ///
    /// # Errors
    /// As [`Grant::check`]; errors from `fresh_list` pass through.
    pub fn check_commit(
        &self,
        changes: &[PathChange],
        mut fresh_list: impl FnMut(&str) -> Result<bool, Error>,
    ) -> Result<(), Error> {
        let compiled = Compiled::new(&self.rules)?;
        for change in changes {
            for path in change.paths() {
                let mut level = compiled.level_for(path);
                if level == RuleLevel::Propose
                    && change.kind == ChangeKind::Added
                    && is_list_manifest(path)
                    && fresh_list(path)?
                {
                    level = self.level.into();
                }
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

/// `lists/<one segment>/_list.toml` exactly.
fn is_list_manifest(path: &str) -> bool {
    let mut parts = path.split('/');
    matches!(
        (parts.next(), parts.next(), parts.next(), parts.next()),
        (Some("lists"), Some(slug), Some("_list.toml"), None) if !slug.is_empty()
    )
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

struct CompiledRule {
    matcher: GlobMatcher,
    basename: bool,
    directory_only: bool,
    level: RuleLevel,
}

impl CompiledRule {
    fn matches(&self, candidate: &str, is_directory: bool) -> bool {
        if self.directory_only && !is_directory {
            return false;
        }
        let subject = if self.basename {
            candidate.rsplit('/').next().unwrap_or(candidate)
        } else {
            candidate
        };
        self.matcher.is_match(subject)
    }
}

struct Compiled {
    rules: Vec<CompiledRule>,
}

impl Compiled {
    fn new(rules: &[PathRule]) -> Result<Self, Error> {
        let rules = rules
            .iter()
            .map(|rule| {
                let pattern = GitignorePattern::parse(&rule.pattern)?;
                let matcher = GlobBuilder::new(pattern.glob)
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
                Ok(CompiledRule {
                    matcher,
                    basename: pattern.basename,
                    directory_only: pattern.directory_only,
                    level: rule.level,
                })
            })
            .collect::<Result<_, Error>>()?;
        Ok(Self { rules })
    }

    fn level_for(&self, path: &str) -> RuleLevel {
        // Ancestor directories first, then the path itself: a rule on a
        // directory must govern everything below it or a narrower deny on a
        // directory would fail open.
        let candidates: Vec<(&str, bool)> = path
            .match_indices('/')
            .map(|(index, _)| (&path[..index], true))
            .chain(std::iter::once((path, false)))
            .collect();
        self.rules
            .iter()
            .rev()
            .find(|rule| {
                candidates
                    .iter()
                    .any(|(candidate, is_directory)| rule.matches(candidate, *is_directory))
            })
            .map_or(RuleLevel::None, |rule| rule.level)
    }
}

struct GitignorePattern<'a> {
    glob: &'a str,
    basename: bool,
    directory_only: bool,
}

impl<'a> GitignorePattern<'a> {
    fn parse(pattern: &'a str) -> Result<Self, Error> {
        let unsupported = || Error::Validation(format!("unsupported Grant pattern {pattern:?}"));
        if pattern.starts_with(char::is_whitespace) || pattern.contains(['{', '}', '[', ']', '!']) {
            return Err(unsupported());
        }
        let (body, directory_only) = pattern
            .strip_suffix('/')
            .map_or((pattern, false), |body| (body, true));
        let anchored = body.starts_with('/');
        let glob = body.trim_start_matches('/');
        if glob.is_empty() {
            return Err(unsupported());
        }
        Ok(Self {
            glob,
            basename: !anchored && !glob.contains('/'),
            directory_only,
        })
    }
}
