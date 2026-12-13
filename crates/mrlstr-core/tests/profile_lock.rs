//! `Profile::try_lock`: succeeds when free, fails at the deadline when held.
mod common;

use std::time::{Duration, Instant};

use common::TestResult;
use mrlstr_core::{Author, Error, ProfileLock, profile};

fn profile() -> TestResult<(tempfile::TempDir, profile::Profile)> {
    let dir = tempfile::tempdir()?;
    let profile = profile::create(
        dir.path(),
        Author {
            name: "Alex".into(),
            email: "alex@laptop".into(),
        },
    )?;
    Ok((dir, profile))
}

#[test]
fn try_lock_succeeds_when_free_and_times_out_when_held() -> TestResult {
    let (_dir, profile) = profile()?;
    let guard: ProfileLock = profile.try_lock(Duration::ZERO)?;

    let timeout = Duration::from_millis(150);
    let start = Instant::now();
    let held = profile.try_lock(timeout);
    let elapsed = start.elapsed();
    assert!(
        matches!(&held, Err(Error::Io(error)) if error.kind() == std::io::ErrorKind::WouldBlock),
        "{held:?}"
    );
    assert!(elapsed >= timeout, "{elapsed:?}");
    assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");

    // A zero timeout tries once and returns at once.
    let start = Instant::now();
    assert!(profile.try_lock(Duration::ZERO).is_err());
    assert!(start.elapsed() < Duration::from_secs(1));

    drop(guard);
    let reacquired = profile.try_lock(Duration::ZERO)?;
    drop(reacquired);

    // The blocking lock and the timed lock exclude each other both ways.
    let blocking = profile.lock()?;
    assert!(profile.try_lock(Duration::from_millis(50)).is_err());
    drop(blocking);
    let timed = profile.try_lock(Duration::from_secs(1))?;
    let other = profile::open(
        profile.paths().data.as_path(),
        &mrlstr_core::Actor::human(profile.manifest()),
    )?;
    assert!(other.try_lock(Duration::from_millis(50)).is_err());
    drop(timed);
    assert!(other.try_lock(Duration::ZERO).is_ok());
    Ok(())
}

#[test]
fn try_lock_waits_for_a_release_within_the_timeout() -> TestResult {
    let (_dir, profile) = profile()?;
    let guard = profile.lock()?;
    let path = profile.paths().data.clone();
    let actor = mrlstr_core::Actor::human(profile.manifest());
    let background = std::thread::spawn(move || -> Result<Duration, Error> {
        let other = profile::open(&path, &actor)?;
        let start = Instant::now();
        let lock = other.try_lock(Duration::from_secs(10))?;
        drop(lock);
        Ok(start.elapsed())
    });
    std::thread::sleep(Duration::from_millis(200));
    drop(guard);
    let waited = background.join().map_err(|_| "waiter panicked")??;
    assert!(waited >= Duration::from_millis(100), "{waited:?}");
    assert!(waited < Duration::from_secs(10), "{waited:?}");
    Ok(())
}
