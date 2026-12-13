//! Shared fixtures for commit and permission tests.

#![allow(dead_code)]

use std::{error::Error as StdError, fs, path::Path};

use git2::Repository;
use mrlstr_core::{
    Actor, Batch, Clock, CommitRequest, FileChange, Grant, GrantLevel, Op, Writer, space::Space,
};
use tempfile::TempDir;
use ulid::Ulid;

pub type TestResult<T = ()> = Result<T, Box<dyn StdError>>;

pub fn perf_budget(base: std::time::Duration) -> Option<std::time::Duration> {
    if cfg!(windows) {
        None
    } else if std::env::var_os("CI").is_some() {
        Some(base * 3)
    } else {
        Some(base)
    }
}

pub const SPACE_ID: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAW";
pub const PROFILE_ID: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
pub const AGENT_ID: &str = "01JF0000000000000000000AGT";
pub const ITEM_ID: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAY";
pub const SPACE_TOML: &str = "color = \"blue\"\nconfirm_deletes = true\nformat = 1\nicon = \"home\"\nid = \"01ARZ3NDEKTSV4RRFFQ69G5FAW\"\nname = \"Home\"\n";
pub const LIST_TOML: &str =
    "format = 1\nid = \"01ARZ3NDEKTSV4RRFFQ69G5FAX\"\nkind = \"checklist\"\nname = \"Reading\"\n";
pub const FIXED: Clock = Clock::Fixed {
    seconds: 1_796_000_000,
    offset_minutes: 0,
};

pub fn space_id() -> Ulid {
    Ulid::from_string(SPACE_ID).expect("valid fixture ULID")
}

pub fn human() -> Actor {
    Actor::Human {
        profile_id: Ulid::from_string(PROFILE_ID).expect("valid fixture ULID"),
        name: "Alex".into(),
        email: "alex@laptop".into(),
    }
}

pub fn agent() -> Actor {
    Actor::Agent {
        id: Ulid::from_string(AGENT_ID).expect("valid fixture ULID"),
        name: "Scout".into(),
    }
}

/// The human Actor's implicit all-paths Write Grant in the fixture Space.
pub fn human_grant() -> Grant {
    Grant::implicit_human(space_id(), human().identity()).expect("human Actor")
}

/// A synthetic default-rules Grant for the fixture Agent.
pub fn agent_grant(level: GrantLevel) -> Grant {
    Grant::default_rules(space_id(), agent().identity(), level)
}

pub fn item(title: &str) -> Vec<u8> {
    format!(
        "---\ncreated: \"2026-12-11T09:00:00Z\"\nid: \"{ITEM_ID}\"\nsort: \"a0\"\ntitle: \"{title}\"\n---\n"
    )
    .into_bytes()
}

pub fn write(path: &str, bytes: impl Into<Vec<u8>>) -> FileChange {
    FileChange::Write {
        path: path.into(),
        bytes: bytes.into(),
    }
}

pub fn request(op: Op, changes: Vec<FileChange>) -> CommitRequest {
    CommitRequest::new(op, format!("{op}: test"), changes)
}

/// A Space with `_space.toml` committed by the human through the Writer.
pub struct Fixture {
    pub dir: TempDir,
    pub space: Space,
}

impl Fixture {
    pub fn initialized() -> TestResult<Self> {
        let dir = tempfile::tempdir()?;
        mrlstr_core::repository::init(dir.path())?;
        fs::write(dir.path().join("_space.toml"), SPACE_TOML)?;
        let space = Space::open(dir.path())?;
        Writer::new(&space).with_clock(FIXED).commit(
            &human(),
            &human_grant(),
            &request(Op::InitSpace, vec![write("_space.toml", SPACE_TOML)])
                .with_batch(Batch::new()),
        )?;
        Ok(Self { dir, space })
    }

    /// Fixture plus a committed `lists/reading` List with one Item.
    pub fn with_list() -> TestResult<Self> {
        let fixture = Self::initialized()?;
        fixture.writer().commit(
            &human(),
            &human_grant(),
            &request(
                Op::CreateList,
                vec![
                    write("lists/reading/_list.toml", LIST_TOML),
                    write(&item_path("reading"), item("First")),
                ],
            ),
        )?;
        Ok(fixture)
    }

    pub fn writer(&self) -> Writer<'_> {
        Writer::new(&self.space).with_clock(FIXED)
    }

    pub fn root(&self) -> &Path {
        self.dir.path()
    }

    pub fn repo(&self) -> TestResult<Repository> {
        Ok(Repository::open(self.dir.path())?)
    }

    pub fn head(&self) -> TestResult<String> {
        Ok(self.repo()?.head()?.peel_to_commit()?.id().to_string())
    }

    pub fn commit_count(&self) -> TestResult<usize> {
        let repo = self.repo()?;
        let mut walk = repo.revwalk()?;
        walk.push_head()?;
        Ok(walk.count())
    }

    /// HEAD, index, and worktree agree, including untracked files.
    pub fn assert_clean(&self) -> TestResult {
        let repo = self.repo()?;
        let mut options = git2::StatusOptions::new();
        options.include_untracked(true).recurse_untracked_dirs(true);
        let statuses = repo.statuses(Some(&mut options))?;
        let dirty: Vec<_> = statuses
            .iter()
            .map(|entry| (entry.path().map(str::to_owned), entry.status()))
            .collect();
        assert!(dirty.is_empty(), "unexpected status entries: {dirty:?}");
        Ok(())
    }
}

pub fn item_path(list: &str) -> String {
    format!("lists/{list}/items/{ITEM_ID}.md")
}

/// A directory symlink on Unix; a junction on Windows, which needs no
/// privilege and which std reports as a symlink.
pub fn link_dir(target: &Path, link: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)
    }
    #[cfg(windows)]
    {
        let status = std::process::Command::new("cmd")
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(link)
            .arg(target)
            .output()?
            .status;
        if status.success() {
            Ok(())
        } else {
            Err(std::io::Error::other("mklink /J failed"))
        }
    }
}

pub fn reader_contention(count: usize) -> TestResult<std::time::Duration> {
    use mrlstr_core::{Error, Index, ItemInput, ListManifest, Space, index::IndexState, item};
    use std::{
        sync::{Mutex, mpsc},
        time::{Duration, Instant},
    };

    let fixture = Fixture::with_list()?;
    let list = ListManifest::parse(LIST_TOML)?.id;
    item::add(
        &fixture.space,
        list,
        (1..count)
            .map(|n| ItemInput {
                title: format!("Item {n}"),
                ..ItemInput::default()
            })
            .collect(),
        &human(),
        &human_grant(),
    )?;
    let state = tempfile::tempdir()?;
    let mut index = Index::open_path(&state.path().join("index.sqlite"))?;
    index.sync_space(&fixture.space)?;
    let old_head: mrlstr_core::Oid = fixture.head()?.parse()?;
    let factory = index.reader_factory();
    item::add(
        &fixture.space,
        list,
        vec![ItemInput {
            title: "Newest".into(),
            ..ItemInput::default()
        }],
        &human(),
        &human_grant(),
    )?;
    let new_head = fixture.head()?.parse()?;
    let mutex = Mutex::new(index);
    let (parked_tx, parked_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let root = fixture.root().to_path_buf();
    std::thread::scope(|scope| -> TestResult<Duration> {
        let writer = scope.spawn(move || -> Result<_, Error> {
            let space = Space::open(&root)?;
            mutex
                .lock()
                .expect("index mutex")
                .rebuild_space_with_hook(&space, || {
                    parked_tx.send(()).expect("park notification");
                    release_rx
                        .recv_timeout(Duration::from_secs(30))
                        .expect("rebuild release");
                })
        });
        parked_rx.recv_timeout(Duration::from_secs(30))?;
        let start = Instant::now();
        let (done_tx, done_rx) = mpsc::channel();
        for _ in 0..4 {
            let factory = factory.clone();
            let done_tx = done_tx.clone();
            scope.spawn(move || {
                let result = (|| -> Result<_, Error> {
                    let reader = factory.open()?;
                    Ok((
                        reader.items_in_list(space_id(), list)?.len(),
                        reader.state(space_id())?,
                    ))
                })();
                done_tx.send(result).expect("reader result");
            });
        }
        drop(done_tx);
        let results = (0..4)
            .map(|_| done_rx.recv_timeout(Duration::from_secs(30)))
            .collect::<Result<Vec<_>, _>>();
        let elapsed = start.elapsed();
        // Always release the writer before propagating a reader timeout.
        release_tx.send(())?;
        writer.join().expect("rebuild thread")?;
        for result in results? {
            assert_eq!(
                result?,
                (
                    count,
                    IndexState::Committed {
                        head: Some(old_head.clone())
                    }
                )
            );
        }
        let reader = factory.open()?;
        assert_eq!(reader.items_in_list(space_id(), list)?.len(), count + 1);
        assert_eq!(
            reader.state(space_id())?,
            IndexState::Committed {
                head: Some(new_head)
            }
        );
        Ok(elapsed)
    })
}
