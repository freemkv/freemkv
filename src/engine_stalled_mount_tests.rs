//! A mount that does not answer, for the tests: a look at a path held by [`stall`] blocks until
//! the hold is dropped.

use super::*;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

static HELD: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

pub(crate) struct Stalled(PathBuf);

pub(crate) fn stall(path: &Path) -> Stalled {
    HELD.lock().unwrap().insert(path.to_path_buf());
    Stalled(path.to_path_buf())
}

impl Drop for Stalled {
    fn drop(&mut self) {
        HELD.lock().unwrap().remove(&self.0);
    }
}

pub(super) fn hold(path: &Path) {
    while HELD.lock().unwrap().contains(path) {
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn keydb_in(dir: &tempfile::TempDir) -> (PathBuf, KeyConfig) {
    let keydb = dir.path().join("keydb.cfg");
    std::fs::write(&keydb, b"; empty\n").unwrap();
    let keys = KeyConfig {
        keydb_path: keydb.display().to_string(),
        local_only: true,
        ..Default::default()
    };
    (keydb, keys)
}

// Unanswered is not "no keydb" and not "the same keydb": it equals nothing, itself included.
#[test]
fn a_look_without_an_answer_ends_and_equals_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (keydb, keys) = keydb_in(&dir);
    let asked = KeySnapshot::of(&keys);
    assert_eq!(asked, KeySnapshot::of(&keys));
    let limit = Duration::from_millis(100);
    let stalled = stall(&keydb);
    let began = Instant::now();
    let now = KeySnapshot::within(&keys, limit, None);
    assert!(began.elapsed() < Duration::from_secs(20));
    assert_ne!(now, asked);
    assert_ne!(now, now.clone());
    assert_ne!(FileState::Unanswered, FileState::Found(None));
    drop(stalled);
    assert_eq!(KeySnapshot::of(&keys), asked);
}

#[test]
fn a_stop_ends_the_wait_for_a_look() {
    let dir = tempfile::tempdir().unwrap();
    let (keydb, _) = keydb_in(&dir);
    let _stalled = stall(&keydb);
    let halt = libfreemkv::Halt::new();
    let stop = halt.clone();
    let stopper = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        stop.cancel();
    });
    let began = Instant::now();
    let state = file_state(&keydb, Duration::from_secs(120), Some(&halt));
    assert!(began.elapsed() < Duration::from_secs(30), "waited on");
    assert!(matches!(state, FileState::Unanswered));
    stopper.join().unwrap();
}

// A server looks every tick: at a dead mount its threads are left behind, but only a few.
#[test]
fn looks_at_a_dead_mount_do_not_pile_up() {
    let dir = tempfile::tempdir().unwrap();
    let (keydb, _) = keydb_in(&dir);
    let stalled = stall(&keydb);
    let begun = || LOOKS.lock().unwrap().get(&keydb).copied().unwrap_or(0);
    for _ in 0..MAX_LOOKS + 3 {
        let state = file_state(&keydb, Duration::from_millis(10), None);
        assert!(matches!(state, FileState::Unanswered));
        assert!(begun() <= MAX_LOOKS);
    }
    assert_eq!(begun(), MAX_LOOKS);
    drop(stalled);
    let until = Instant::now() + Duration::from_secs(20);
    while begun() > 0 {
        assert!(Instant::now() < until, "a look never ended");
        std::thread::sleep(Duration::from_millis(5));
    }
    let state = file_state(&keydb, LOOK_WAIT, None);
    assert!(matches!(state, FileState::Found(Some((_, 8)))), "{state:?}");
}
