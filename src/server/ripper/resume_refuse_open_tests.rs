use super::*;

// Drive `refuse_resume_open` on a fresh Ripped staging dir; returns the device's
// resulting (status, last_error, failure_deferred) and whether the dir went `.failed`.
fn refuse(e: libfreemkv::Error, from_drive: bool) -> (String, String, bool, bool) {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path().join("Disc");
    std::fs::create_dir_all(&dir).unwrap();
    staging::write_state(
        &dir,
        &staging::DiscState::new(staging::StagingState::Ripped),
    );
    let device = format!("_refuse_open_{}_{}", e.code(), from_drive);
    let iso = dir.join("Disc.iso");
    refuse_resume_open(
        &Config::default(),
        &device,
        "Disc",
        (&iso, &dir),
        from_drive,
        &e,
    );
    let rs = super::super::STATE.lock().unwrap().remove(&device).unwrap();
    let failed = staging::snapshot_staging_disc(&dir).is_some_and(|s| s.has_failed);
    (rs.status, rs.last_error, rs.failure_deferred, failed)
}

#[test]
fn a_stop_while_resolving_keys_is_idle_not_an_error() {
    let (status, err, _, failed) = refuse(libfreemkv::Error::Halted, false);
    assert_eq!((status.as_str(), err.as_str(), failed), ("idle", "", false));
}

#[test]
fn a_wrong_disc_in_the_drive_leaves_staging_alone() {
    let e = || libfreemkv::Error::MapfileInvalid {
        kind: "disc-mismatch",
    };
    let (status, err, _, failed) = refuse(e(), true);
    assert_eq!(status, "error");
    assert!(err.contains("Insert the original disc"), "{err}");
    assert!(!failed, "the inserted disc is wrong, not the staging");
    // With no drive in hand the sidecar itself is another disc's: terminal.
    let (_, _, _, failed) = refuse(e(), false);
    assert!(failed, "a mismatched sidecar is quarantined");
}

#[test]
fn a_corrupt_sidecar_is_quarantined() {
    let e = libfreemkv::Error::MapfileInvalid { kind: "corrupt" };
    let (status, _, _, failed) = refuse(e, true);
    assert_eq!(status, "error");
    assert!(failed);
}

#[test]
fn missing_fmts_keys_defer_the_mux() {
    let (status, err, deferred, failed) = refuse(libfreemkv::Error::FmtsKeyMissing, false);
    assert_eq!(status, "idle");
    assert!(deferred && !failed);
    assert!(err.contains("forensic keys"), "{err}");
}

// A keydb that will not load or parse is the key source failing, not the staged image: the
// mux waits for the keydb, naming it.
#[test]
fn a_keydb_failure_defers_the_mux_and_is_named() {
    let load = libfreemkv::Error::KeydbLoad {
        path: "/config/keydb.cfg".into(),
    };
    for (e, code) in [(load, "E8005"), (libfreemkv::Error::KeydbInvalid, "E8002")] {
        let (status, err, deferred, failed) = refuse(e, false);
        assert_eq!(status, "idle", "{err}");
        assert!(deferred && !failed, "{err}");
        assert!(err.contains(code), "{err}");
    }
}

// A Stop that lands while a missing key is worded (the image is scanned again for it) is a
// Stop: no reason on the card, and no wait for keys.
#[test]
fn a_stop_while_a_key_refusal_is_worded_is_idle_not_an_error() {
    let e = libfreemkv::Error::NoDiscKey {
        disc_hash: String::new(),
    };
    let device = format!("_refuse_open_{}_{}", e.code(), false);
    let halt = libfreemkv::Halt::new();
    halt.cancel();
    super::super::register_halt(&device, halt);
    let (status, err, deferred, failed) = refuse(e, false);
    super::super::unregister_halt(&device);
    assert_eq!((status.as_str(), err.as_str()), ("idle", ""));
    assert!(!deferred && !failed);
}

// A queued image whose key source refused muxes by itself once the key settings or the keydb
// change (`waits_for_keys`), so its log must not send the operator back to the rip.
#[test]
fn a_queued_image_without_keys_says_what_starts_its_mux() {
    let refused = libfreemkv::Error::KeyServiceUnauthorized;
    let device = format!("_refuse_open_{}_{}", refused.code(), false);
    let (_, err, deferred, _) = refuse(refused, false);
    let log = crate::server::log::get_device_log(&device, 50).join("\n");
    crate::server::log::forget_device(&device);
    assert!(deferred, "{err}");
    assert!(!log.contains("resume the rip"), "{log}");
    assert!(
        log.contains("muxes by itself once the key settings or the keydb are fixed"),
        "{log}"
    );
}
