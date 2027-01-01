use super::*;

#[test]
fn space_refusal_gets_a_staging_space_hint() {
    assert_eq!(
        super::worker_failure_hint(false, true),
        super::STAGING_SPACE_HINT
    );
    assert!(super::STAGING_SPACE_HINT.contains("Staging Directory in Settings"));
    assert!(super::worker_failure_hint(false, false).contains("finalize"));
    assert!(super::worker_failure_hint(true, false).contains("decryption keys"));
}
use tempfile::TempDir;

// The absence probe is a stat that can block on a hung NFS mount; neither error map may be
// locked while it runs.
#[test]
fn prune_stale_errors_probes_without_holding_locks() {
    let _g = crate::server::mover::TEST_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let err_path = "/x/staging/prune-lock-err";
    let dis_path = "/x/staging/prune-lock-dismissed";
    record_error(err_path, "r", "h");
    MUX_DISMISSED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(dis_path.to_string());
    let probed = Mutex::new(Vec::<(String, bool, bool)>::new());
    prune_stale_errors_with(|p| {
        if p == err_path || p == dis_path {
            let e = crate::server::mover::test_lock_is_free(&MUX_ERRORS);
            let d = crate::server::mover::test_lock_is_free(&MUX_DISMISSED);
            probed.lock().unwrap().push((p.to_string(), e, d));
            return true;
        }
        false
    });
    let probed = probed.into_inner().unwrap();
    let err_left = MUX_ERRORS.lock().unwrap().contains_key(err_path);
    let dis_left = MUX_DISMISSED.lock().unwrap().contains(dis_path);
    assert_eq!(
        probed.len(),
        2,
        "both maps' keys must be probed: {probed:?}"
    );
    for (p, e, d) in &probed {
        assert!(*e, "MUX_ERRORS held while probing {p}");
        assert!(*d, "MUX_DISMISSED held while probing {p}");
    }
    assert!(!err_left, "an absent dir's error card must be pruned");
    assert!(!dis_left, "an absent dir's dismissal must be pruned");
}

// Real-filesystem probe: gone dirs are pruned, a live dir keeps its card. Filtered to this
// test's own paths so it can't prune other tests' fake /x/staging entries.
#[test]
fn prune_stale_errors_drops_only_absent_dirs() {
    let _g = crate::server::mover::TEST_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let tmp = TempDir::new().unwrap();
    let live = tmp.path().join("Live").to_string_lossy().to_string();
    let gone = tmp.path().join("Gone").to_string_lossy().to_string();
    let gone_dismissed = tmp
        .path()
        .join("GoneDismissed")
        .to_string_lossy()
        .to_string();
    std::fs::create_dir_all(&live).unwrap();
    record_error(&live, "r", "h");
    record_error(&gone, "r", "h");
    MUX_DISMISSED.lock().unwrap().insert(gone_dismissed.clone());
    let root = tmp.path().to_string_lossy().to_string();
    prune_stale_errors_with(|p| p.starts_with(&root) && definitely_absent(p));
    let live_kept = MUX_ERRORS.lock().unwrap().contains_key(&live);
    let gone_kept = MUX_ERRORS.lock().unwrap().contains_key(&gone);
    let dismissed_kept = MUX_DISMISSED.lock().unwrap().contains(&gone_dismissed);
    clear_error(&live);
    assert!(
        live_kept,
        "a still-present staging dir must keep its error card"
    );
    assert!(!gone_kept, "a vanished staging dir's card must be pruned");
    assert!(
        !dismissed_kept,
        "a vanished staging dir's dismissal must be pruned"
    );
}

#[test]
fn definitely_absent_only_on_not_found() {
    let tmp = TempDir::new().unwrap();
    let present = tmp.path().join("present");
    std::fs::create_dir_all(&present).unwrap();
    assert!(!definitely_absent(&present.to_string_lossy()));
    assert!(definitely_absent(
        &tmp.path().join("missing").to_string_lossy()
    ));
}

// EACCES (or an NFS EIO/ESTALE) proves nothing about the dir: the card must survive it.
#[cfg(unix)]
#[test]
fn definitely_absent_false_on_permission_error() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = TempDir::new().unwrap();
    let locked = tmp.path().join("locked");
    let inner = locked.join("Disc");
    std::fs::create_dir_all(&inner).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    let enforced = std::fs::symlink_metadata(&inner).is_err();
    let absent = definitely_absent(&inner.to_string_lossy());
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    if !enforced {
        eprintln!("SKIP definitely_absent_false_on_permission_error: running as root");
        return;
    }
    assert!(!absent, "a permission error must not count as absent");
}

#[test]
fn record_and_clear_error_round_trip() {
    let _g = crate::server::mover::TEST_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    record_error("/x/staging/Foo", "test reason", "test hint");
    {
        let m = MUX_ERRORS.lock().unwrap();
        assert!(m.contains_key("/x/staging/Foo"));
        assert_eq!(m["/x/staging/Foo"].reason, "test reason");
    }
    clear_error("/x/staging/Foo");
    let m = MUX_ERRORS.lock().unwrap();
    assert!(!m.contains_key("/x/staging/Foo"));
}

// A present-but-unreadable state.json must be held ONCE by the worker: one
// actionable card, no re-dispatch (so an operator dismissal sticks), and the
// bad state.json left untouched — with or without a legacy `.ripped` remnant.
#[test]
fn unreadable_state_json_is_held_once_not_redispatched() {
    let _guard = crate::server::log::env_guard();
    // check_and_mux prunes every MUX_ERRORS key: serialize with the other card tests.
    let _g = crate::server::mover::TEST_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let tmp = TempDir::new().unwrap();
    // SAFETY: env access in tests, serialized by env_guard.
    unsafe {
        std::env::set_var("AUTORIP_DIR", tmp.path());
    }
    let root = tmp.path().join("staging");
    let legacy = root.join("Legacy_Show");
    let bare = root.join("Bare_Show");
    for d in [&legacy, &bare] {
        std::fs::create_dir_all(d).unwrap();
        std::fs::write(
            d.join(crate::server::ripper::staging::STATE_FILE),
            b"{ torn",
        )
        .unwrap();
    }
    std::fs::write(
        legacy.join(RIPPED_MARKER_NAME),
        serde_json::to_vec(&sample_marker()).unwrap(),
    )
    .unwrap();
    for d in [&legacy, &bare] {
        let snap = crate::server::ripper::staging::snapshot_staging_disc(d);
        assert_eq!(
            mux_dispatch_verdict(snap.as_ref()),
            MuxVerdict::SkipUnreadableState,
            "{}",
            d.display()
        );
    }

    let cfg = Arc::new(RwLock::new(Config {
        staging_dir: root.to_string_lossy().to_string(),
        ..Config::default()
    }));
    check_and_mux(&cfg);
    let path = legacy.to_string_lossy().to_string();
    let card = MUX_ERRORS.lock().unwrap().get(&path).cloned();
    let card = card.expect("the held dir must raise an operator card");
    assert!(
        card.reason
            .starts_with(crate::server::ripper::staging::STATE_HELD_PREFIX)
    );
    assert!(card.hint.contains("state.json"), "hint: {}", card.hint);
    assert!(
        MUX_ERRORS
            .lock()
            .unwrap()
            .contains_key(&bare.to_string_lossy().to_string()),
        "the snapshot-fallback (no .ripped) case must surface too"
    );

    // Operator dismisses; the next tick must not re-dispatch and undo that.
    clear_mux_error(&path);
    check_and_mux(&cfg);
    assert!(
        !MUX_ERRORS.lock().unwrap().contains_key(&path),
        "a held dir must not be re-dispatched (which undismisses the card)"
    );
    assert_eq!(
        std::fs::read(legacy.join(crate::server::ripper::staging::STATE_FILE)).unwrap(),
        b"{ torn",
        "the unreadable state.json must be left for the operator"
    );

    // Repaired state.json → the held card clears on the next tick.
    std::fs::remove_file(bare.join(crate::server::ripper::staging::STATE_FILE)).unwrap();
    crate::server::ripper::staging::write_state(
        &bare,
        &crate::server::ripper::staging::DiscState::new(
            crate::server::ripper::staging::StagingState::Sweeping,
        ),
    );
    check_and_mux(&cfg);
    assert!(
        !MUX_ERRORS
            .lock()
            .unwrap()
            .contains_key(&bare.to_string_lossy().to_string()),
        "a repaired dir's held card must clear"
    );
    MUX_DISMISSED.lock().unwrap().remove(&path);
}

// A dismiss for a path with no recorded error must not grow MUX_DISMISSED.
#[test]
fn clearing_an_unrecorded_path_does_not_dismiss_it() {
    let _g = crate::server::mover::TEST_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let junk = "/etc/hostname/not-a-staging-dir-webcaps-l2";
    clear_mux_error(junk);
    assert!(
        !MUX_DISMISSED.lock().unwrap().contains(junk),
        "an arbitrary path was added to MUX_DISMISSED"
    );
}

// The legitimate System-tab dismiss still suppresses re-recording. A real dir, so a
// concurrent prune can't lift the dismissal mid-test.
#[test]
fn dismissing_a_recorded_error_suppresses_rerecording() {
    let _g = crate::server::mover::TEST_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let tmp = TempDir::new().unwrap();
    let p = tmp.path().to_string_lossy().to_string();
    record_error(&p, "r", "h");
    clear_mux_error(&p);
    record_error(&p, "r", "h");
    let rerecorded = MUX_ERRORS.lock().unwrap().contains_key(&p);
    undismiss(&p);
    clear_error(&p);
    assert!(!rerecorded, "a dismissed error re-surfaced");
}

// A quarantine refused because state.json is unreadable must show the held
// card, not the "staging mount full / unwritable" one.
#[test]
fn terminal_quarantine_refused_on_unreadable_state_shows_held_card() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("Torn");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(crate::server::ripper::staging::STATE_FILE),
        b"{ torn",
    )
    .unwrap();
    let path = dir.to_string_lossy().to_string();
    assert!(!persist_terminal_mux_quarantine(&path, &dir, "E6008"));
    let card = MUX_ERRORS.lock().unwrap().remove(&path).expect("card");
    assert!(
        card.reason
            .starts_with(crate::server::ripper::staging::STATE_HELD_PREFIX),
        "{}",
        card.reason
    );
    assert!(!card.hint.contains("unwritable"), "{}", card.hint);
}

fn sample_marker() -> RippedMarker {
    RippedMarker {
        schema_version: RIPPED_MARKER_SCHEMA,
        iso_path: "/staging/Border_Town/Border_Town.iso".into(),
        mapfile_path: "/staging/Border_Town/Border_Town.iso.mapfile".into(),
        display_name: "Border Town".into(),
        disc_format: "uhd".into(),
        mkv_filename: "Border_Town.mkv".into(),
        tmdb_title: "Border Town".into(),
        tmdb_year: 2024,
        tmdb_poster: "https://image.tmdb.org/poster.jpg".into(),
        tmdb_overview: "Synopsis".into(),
        tmdb_media_type: crate::server::planner::MediaKind::Tv,
        max_retries: 5,
        abort_on_lost_secs: 30,
        rip_elapsed_secs: 1234.0,
        rip_errors: 0,
        rip_lost_video_secs: 0.0,
        rip_last_sector: 32_000_000,
        origin_device: "sg0".into(),
        sweep_errors: 0,
        sweep_total_lost_ms: 0.0,
        sweep_main_lost_ms: 0.0,
        sweep_num_bad_ranges: 0,
        sweep_largest_gap_ms: 0.0,
        title_confident: false,
    }
}

#[test]
fn marker_round_trip() {
    let tmp = TempDir::new().unwrap();
    let marker = sample_marker();
    write_marker(tmp.path(), &marker).unwrap();
    let back = read_marker(tmp.path()).unwrap();
    assert_eq!(back.display_name, "Border Town");
    assert_eq!(back.tmdb_year, 2024);
    assert_eq!(back.schema_version, RIPPED_MARKER_SCHEMA);
    // media_type must survive the hand-off: the resume mux path seeds it
    // into STATE and writes it into the `.done`/`.review` marker so the
    // mover routes a resumed TV rip to the TV library, not movies.
    assert_eq!(back.tmdb_media_type, "tv");
    // Every field survives (non-default values so a dropped field shows).
    let full = RippedMarker {
        rip_errors: 7,
        rip_lost_video_secs: 1.5,
        sweep_errors: 3,
        sweep_total_lost_ms: 120.0,
        sweep_main_lost_ms: 80.0,
        sweep_num_bad_ranges: 2,
        sweep_largest_gap_ms: 60.0,
        title_confident: true,
        ..sample_marker()
    };
    write_marker(tmp.path(), &full).unwrap();
    let back = read_marker(tmp.path()).unwrap();
    assert_eq!(
        serde_json::to_value(&back).unwrap(),
        serde_json::to_value(&full).unwrap()
    );
}

// Backward-compat: a pre-rc.4 marker lacks `tmdb_media_type`; it must
// deserialize (serde default = empty) rather than fail resume, then the
// resume mux path falls back to "movie" — same as the mover's default.
#[test]
fn marker_without_media_type_defaults_empty() {
    let json = r#"{
            "schema_version": 1,
            "iso_path": "/staging/Old/Old.iso",
            "mapfile_path": "/staging/Old/Old.iso.mapfile",
            "display_name": "Old",
            "disc_format": "uhd",
            "mkv_filename": "Old.mkv",
            "tmdb_title": "Old",
            "tmdb_year": 2020,
            "tmdb_poster": "",
            "tmdb_overview": "",
            "max_retries": 3,
            "abort_on_lost_secs": 0,
            "rip_elapsed_secs": 0.0,
            "rip_errors": 0,
            "rip_lost_video_secs": 0.0,
            "rip_last_sector": 0,
            "origin_device": "sg0"
        }"#;
    let marker: RippedMarker = serde_json::from_str(json).unwrap();
    assert_eq!(
        marker.tmdb_media_type,
        crate::server::planner::MediaKind::Movie
    );
}

#[test]
fn read_marker_rejects_wrong_schema() {
    // `write_marker` always writes the CURRENT schema, so a bad
    // schema_version can't round-trip through it — exercise the LEGACY
    // fallback instead: a pre-migration `.ripped` file, no `state.json`.
    let tmp = TempDir::new().unwrap();
    let mut marker = sample_marker();
    marker.schema_version = 9999;
    let json = serde_json::to_vec(&marker).unwrap();
    std::fs::write(tmp.path().join(RIPPED_MARKER_NAME), json).unwrap();
    assert!(
        crate::server::ripper::staging::read_state(tmp.path()).is_none(),
        "no state.json must exist for this to exercise the legacy fallback"
    );
    let err = read_marker(tmp.path()).unwrap_err();
    assert!(format!("{err}").contains("schema_version"));
}

#[test]
fn delete_marker_is_idempotent() {
    let tmp = TempDir::new().unwrap();
    delete_marker(tmp.path()).expect("delete on missing path is OK");
    write_marker(tmp.path(), &sample_marker()).unwrap();
    delete_marker(tmp.path()).unwrap();
    assert!(!tmp.path().join(RIPPED_MARKER_NAME).exists());
}

#[test]
fn pending_queue_lists_markers() {
    let tmp = TempDir::new().unwrap();
    let movie = tmp.path().join("Border_Town");
    std::fs::create_dir_all(&movie).unwrap();
    write_marker(&movie, &sample_marker()).unwrap();

    let other = tmp.path().join("No_Marker_Here");
    std::fs::create_dir_all(&other).unwrap();

    let q = pending_queue(tmp.path());
    assert_eq!(q.len(), 1);
    assert!(q[0].contains("Border Town"));
    assert!(q[0].contains("queued"));
}

// Regression: the completion guard must consult `snapshot_staging_disc`
// (a primed, retried `read_dir` view), not a bare `Path::exists()`, so a
// finished dir reports `completed == true` and isn't re-dispatched.
#[test]
fn completion_guard_sees_completed_via_snapshot() {
    let tmp = TempDir::new().unwrap();
    let movie = tmp.path().join("Border_Town");
    std::fs::create_dir_all(&movie).unwrap();
    write_marker(&movie, &sample_marker()).unwrap();
    crate::server::ripper::staging::write_completed_marker(&movie);

    let snap = crate::server::ripper::staging::snapshot_staging_disc(&movie)
        .expect("a populated dir must yield a snapshot");
    assert!(
        snap.completed,
        "snapshot must report completed=true for a dir with .completed; \
             the check_and_mux guard relies on this to avoid re-muxing a finished dir"
    );
}

#[test]
fn pending_queue_skips_completed_dir() {
    // A successful mux can leave `.ripped` alongside `.completed` when
    // delete_marker fails post-mux (NFS); `.completed` is authoritative,
    // so such a dir must not show up as "(queued)" forever.
    let tmp = TempDir::new().unwrap();
    let movie = tmp.path().join("Border_Town");
    std::fs::create_dir_all(&movie).unwrap();
    write_marker(&movie, &sample_marker()).unwrap();
    crate::server::ripper::staging::write_completed_marker(&movie);

    let q = pending_queue(tmp.path());
    assert!(
        q.is_empty(),
        "a dir with .completed present must be skipped, got {q:?}"
    );
}

// Regression (re-mux-forever loop): a terminal failure writes `.failed`
// without `.completed`, and `.ripped` is only deleted on success — a
// `.ripped`+`.failed` dir must be TERMINAL or the worker loops forever.
#[test]
fn completion_guard_sees_failed_via_snapshot() {
    let tmp = TempDir::new().unwrap();
    let movie = tmp.path().join("Border_Town");
    std::fs::create_dir_all(&movie).unwrap();
    write_marker(&movie, &sample_marker()).unwrap();
    crate::server::ripper::staging::write_failed_marker(
        &movie,
        "mux finalize failed (unseekable output)",
    );

    let snap = crate::server::ripper::staging::snapshot_staging_disc(&movie)
        .expect("a populated dir must yield a snapshot");
    assert!(!snap.completed, ".failed dir is not .completed");
    assert!(
        snap.failed_reason.is_some(),
        "snapshot must report failed_reason for a .failed dir; the \
             check_and_mux guard relies on this to avoid the re-mux-forever loop"
    );
}

// Regression (bug #3, mutual exclusion): `.done` is written BEFORE the
// terminal `.completed`, and the Move queue scans for `.done` — so once
// a job enters the Move queue it must not also report "(queued)" here.
#[test]
fn pending_queue_skips_done_dir_mutual_exclusion() {
    let tmp = TempDir::new().unwrap();
    let movie = tmp.path().join("Border_Town");
    std::fs::create_dir_all(&movie).unwrap();
    write_marker(&movie, &sample_marker()).unwrap();
    // The mover hand-off marker is present but `.completed` is NOT yet
    // (the gap between the two durable writes). This dir is in the Move
    // queue; it must be absent from the Mux queue.
    crate::server::ripper::staging::mark_handoff(&movie, true, |_s| {}).unwrap();

    let q = pending_queue(tmp.path());
    assert!(
        q.is_empty(),
        "a dir with .done (in the Move queue) must NOT also be (queued) in the Mux queue, got {q:?}"
    );
}

// A `.review` dir (low-confidence hand-off held for the operator) is
// likewise the mover's concern, not the mux worker's — it must not
// double-list in the Mux queue.
#[test]
fn pending_queue_skips_review_dir() {
    let tmp = TempDir::new().unwrap();
    let movie = tmp.path().join("Border_Town");
    std::fs::create_dir_all(&movie).unwrap();
    write_marker(&movie, &sample_marker()).unwrap();
    crate::server::ripper::staging::mark_handoff(&movie, false, |_s| {}).unwrap();

    let q = pending_queue(tmp.path());
    assert!(q.is_empty(), "a .review dir must be skipped, got {q:?}");
}

// The dir currently being muxed carries `.muxing` and is surfaced as
// the live in-flight mux via the synthetic `_mux` device — it must not
// also appear as "(queued)" in the static pending list.
#[test]
fn pending_queue_skips_muxing_dir() {
    let tmp = TempDir::new().unwrap();
    let movie = tmp.path().join("Border_Town");
    std::fs::create_dir_all(&movie).unwrap();
    write_marker(&movie, &sample_marker()).unwrap();
    crate::server::ripper::staging::write_muxing_marker(&movie);

    let q = pending_queue(tmp.path());
    assert!(
        q.is_empty(),
        "a dir actively muxing (.muxing) must not also be (queued), got {q:?}"
    );
}

// Regression (bug #1): after hand-off the REAL device is already "done";
// the post-mux revert only fires for a device still "ripping", so the
// synthetic `_mux` worker can never push "done" back to "ripping".
#[test]
fn mux_worker_does_not_revert_done_origin_device() {
    let device = "sg_test_origin_already_done";
    // Hand-off set the real device straight to "done" (the new contract).
    crate::server::ripper::update_state(
        device,
        crate::server::ripper::RipState {
            device: device.to_string(),
            status: "done".to_string(),
            progress_pct: 100,
            disc_name: "Border Town".to_string(),
            disc_format: "uhd".to_string(),
            ..Default::default()
        },
    );
    let tile = crate::server::ripper::STATE
        .lock()
        .unwrap()
        .get(device)
        .map(|rs| (rs.status.clone(), rs.disc_name.clone()));
    let tile = tile.as_ref().map(|(s, n)| (s.as_str(), n.as_str()));
    assert!(
        !should_revert_origin_to_done(device, tile, "Border Town"),
        "a device already 'done' at hand-off must not be reverted by the mux worker"
    );
    // Cleanup so the synthetic entry doesn't leak into other tests.
    crate::server::ripper::STATE.lock().unwrap().remove(device);
}

// Companion (bug #1, other half): on the INLINE-MUX FALLBACK path (marker
// write failed, tile left "ripping") the revert IS needed and must still
// fire — the fix must not over-correct into never reverting.
#[test]
fn mux_worker_reverts_ripping_origin_on_inline_fallback() {
    let device = "sg_test_origin_still_ripping";
    crate::server::ripper::update_state(
        device,
        crate::server::ripper::RipState {
            device: device.to_string(),
            status: "ripping".to_string(),
            disc_name: "Border Town".to_string(),
            disc_format: "uhd".to_string(),
            ..Default::default()
        },
    );
    let tile = crate::server::ripper::STATE
        .lock()
        .unwrap()
        .get(device)
        .map(|rs| (rs.status.clone(), rs.disc_name.clone()));
    let tile = tile.as_ref().map(|(s, n)| (s.as_str(), n.as_str()));
    assert!(
        should_revert_origin_to_done(device, tile, "Border Town"),
        "a still-'ripping' origin device (inline-mux fallback) MUST be reverted to done"
    );
    crate::server::ripper::STATE.lock().unwrap().remove(device);
}

// The revert predicate edge cases: empty origin, synthetic origin, and a
// vanished/absent device entry are all no-ops; only a real, still-ripping
// device reverts.
#[test]
fn revert_origin_predicate_edge_cases() {
    assert!(
        !should_revert_origin_to_done("", Some(("ripping", "A")), "A"),
        "empty origin must not revert"
    );
    assert!(
        !should_revert_origin_to_done("_mux", Some(("ripping", "A")), "A"),
        "a synthetic origin must not revert"
    );
    assert!(
        !should_revert_origin_to_done("sg0", None, "A"),
        "a vanished device entry (None status) must not revert"
    );
    assert!(
        !should_revert_origin_to_done("sg0", Some(("done", "A")), "A"),
        "an already-done device must not revert"
    );
    assert!(
        should_revert_origin_to_done("sg0", Some(("ripping", "A")), "A"),
        "a real, still-ripping device must revert"
    );
    assert!(
        !should_revert_origin_to_done("sg0", Some(("ripping", "B")), "A"),
        "a device now ripping a different disc must not get this disc's done tile"
    );
}

#[test]
fn pending_queue_skips_failed_dir() {
    let tmp = TempDir::new().unwrap();
    let movie = tmp.path().join("Border_Town");
    std::fs::create_dir_all(&movie).unwrap();
    write_marker(&movie, &sample_marker()).unwrap();
    crate::server::ripper::staging::write_failed_marker(
        &movie,
        "mux finalize failed (unseekable output)",
    );

    let q = pending_queue(tmp.path());
    assert!(
        q.is_empty(),
        "a dir with .failed present is terminal and must be skipped, got {q:?}"
    );
}

// Regression: after a worker mux success the origin tile must reach "done" carrying the
// mux outcome's COMBINED loss/display fields, not the marker's sweep-only figures.
#[test]
fn origin_device_reaches_done_after_mux_success() {
    let device = "_test_origin_mux_done";
    let mut marker = sample_marker();
    marker.sweep_errors = 1;
    marker.sweep_total_lost_ms = 10.0;
    marker.sweep_num_bad_ranges = 3;
    marker.sweep_largest_gap_ms = 7.0;
    let outcome = crate::server::ripper::resume::MuxHandoffOutcome {
        success: true,
        errors: 42,
        total_lost_ms: 3500.0,
        main_lost_ms: 2000.0,
        lost_video_secs: 3.5,
        codecs: "HEVC / TrueHD".into(),
        duration: "2h 01m".into(),
        output_file: "Border Town.mkv".into(),
        ..Default::default()
    };

    let rs = origin_done_state(device, &marker, &outcome);
    crate::server::ripper::update_state(device, rs);
    let got = crate::server::ripper::STATE.lock().unwrap().remove(device);

    let rs = got.expect("device state must exist");
    assert_eq!(
        rs.status, "done",
        "origin device must be 'done' after mux success"
    );
    assert_eq!(rs.device, device);
    assert_eq!(rs.progress_pct, 100, "progress must be 100 on done");
    assert!(rs.disc_present);
    assert_eq!(rs.disc_name, marker.display_name);
    assert_eq!(rs.tmdb_title, marker.tmdb_title);
    assert_eq!(
        rs.errors, 42,
        "errors must be the combined mux outcome, not the sweep's"
    );
    assert_eq!(rs.total_lost_ms, 3500.0);
    assert_eq!(rs.main_lost_ms, 2000.0);
    assert_eq!(rs.lost_video_secs, 3.5);
    assert_eq!(rs.num_bad_ranges, 3, "range count comes from the marker");
    assert_eq!(rs.largest_gap_ms, 7.0);
    assert_eq!(rs.codecs, "HEVC / TrueHD");
    assert_eq!(rs.duration, "2h 01m");
    assert_eq!(rs.output_file, "Border Town.mkv");
}

// Regression: done-card damage telemetry must not be zeroed. The worker's done card
// (`origin_done_state`) for a damaged rip must carry its loss through update_state,
// which derives damage_severity from it.
#[test]
fn done_card_carries_sweep_damage_telemetry() {
    let device = "_test_done_damage_telemetry";
    let mut marker = sample_marker();
    marker.sweep_num_bad_ranges = 3;
    marker.sweep_largest_gap_ms = 1200.0;
    let outcome = crate::server::ripper::resume::MuxHandoffOutcome {
        success: true,
        errors: 42,
        total_lost_ms: 3500.0,
        main_lost_ms: 2000.0,
        ..Default::default()
    };

    crate::server::ripper::update_state(device, origin_done_state(device, &marker, &outcome));
    let rs = crate::server::ripper::STATE
        .lock()
        .unwrap()
        .remove(device)
        .expect("device state must exist");
    assert_eq!(rs.status, "done");
    assert_eq!(rs.errors, 42, "errors must carry through to done state");
    assert!(
        rs.total_lost_ms > 0.0,
        "total_lost_ms must be non-zero on damaged done card"
    );
    assert_eq!(rs.num_bad_ranges, 3);
    assert!(
        !rs.damage_severity.is_empty(),
        "damage_severity must be set for a damaged done card (got empty — update_state must derive it from errors/total_lost_ms)"
    );
}

// EXHAUSTIVE mux-worker dispatch matrix (rc4 hardening): drives the real
// `snapshot_staging_disc` + `mux_dispatch_verdict` pair against a TempDir
// for every marker combo, closing the gap that let da16f00 ship untested.

/// The staging-side constant must equal the muxer's own marker name,
/// or `snapshot_staging_disc` would observe `.ripped` under a different
/// name than the worker writes and `has_ripped` would never be set.
#[test]
fn ripped_marker_name_matches_staging_constant() {
    assert_eq!(
        RIPPED_MARKER_NAME,
        crate::server::ripper::staging::RIPPED_MARKER,
        "the muxer's .ripped marker name and the staging-scan constant must agree"
    );
}

/// Marker tokens a dispatch-matrix row can place in a staging dir.
#[derive(Clone, Copy)]
enum M {
    Ripped,
    Completed,
    Failed,
    /// A non-JSON `.failed` body (review.rs operator-cancel). Pins that the
    /// dispatch verdict keys on marker PRESENCE (`has_failed`), not a
    /// parseable `failed_reason` (M2).
    FailedNonJson,
    Done,
    Review,
    Iso,
    Mapfile,
    Mkv,
    /// A `.aborted-loss` marker (mux completed but delivered loss exceeded
    /// the threshold). Deterministic media damage — the worker must STOP
    /// re-dispatching, not re-mux the ISO forever.
    AbortedLoss,
}

/// Build a populated per-disc staging dir for the given markers, run the
/// real snapshot+verdict pair, and return the verdict.
fn verdict_for(markers: &[M]) -> MuxVerdict {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("Disc");
    std::fs::create_dir_all(&dir).unwrap();
    for m in markers {
        match m {
            M::Ripped => {
                // A real, schema-valid .ripped marker (so this dir is
                // indistinguishable from a true hand-off).
                write_marker(&dir, &sample_marker()).unwrap();
            }
            M::Completed => crate::server::ripper::staging::write_completed_marker(&dir),
            M::Failed => {
                let _ = crate::server::ripper::staging::write_failed_marker(&dir, "test failure");
            }
            M::FailedNonJson => {
                // Legacy review.rs wrote a non-JSON `.failed` whose reason
                // didn't parse; reproduce that by leaving `failure_reason`
                // unset rather than writing a raw file `snapshot` would ignore.
                crate::server::ripper::staging::mutate_state(
                    &dir,
                    crate::server::ripper::staging::StagingState::Failed,
                    |s| {
                        s.state = crate::server::ripper::staging::StagingState::Failed;
                        s.failure_reason = None;
                        s.muxing = false;
                    },
                )
                .unwrap();
            }
            M::Done => std::fs::write(dir.join(".done"), b"{}").unwrap(),
            M::Review => std::fs::write(dir.join(".review"), b"{}").unwrap(),
            M::Iso => std::fs::write(dir.join("Disc.iso"), b"x").unwrap(),
            M::Mapfile => std::fs::write(dir.join("Disc.iso.mapfile"), b"x").unwrap(),
            M::Mkv => std::fs::write(dir.join("Disc.mkv"), b"x").unwrap(),
            M::AbortedLoss => {
                crate::server::ripper::staging::write_aborted_loss_marker(
                    &dir,
                    "aborted: 0.44s lost at mux, decrypt/codec (threshold 0s)",
                    1,
                );
            }
        }
    }
    let snap = crate::server::ripper::staging::snapshot_staging_disc(&dir);
    mux_dispatch_verdict(snap.as_ref())
}

#[test]
fn mux_dispatch_matrix() {
    use M::*;
    // (markers present, expected verdict, why)
    let table: &[(&[M], MuxVerdict, &str)] = &[
        // --- nothing / no hand-off marker -> no-op ---
        (&[], MuxVerdict::SkipNoMarker, "empty dir: nothing to mux"),
        (
            &[Iso],
            MuxVerdict::SkipNoMarker,
            "ISO but no .ripped: not the worker's job",
        ),
        (
            &[Iso, Mapfile],
            MuxVerdict::SkipNoMarker,
            "ISO+mapfile, no hand-off marker",
        ),
        (&[Mkv], MuxVerdict::SkipNoMarker, "stray MKV, no .ripped"),
        // --- the canonical dispatch case ---
        (
            &[Ripped],
            MuxVerdict::Dispatch,
            ".ripped only: the hand-off to mux",
        ),
        (
            &[Ripped, Iso, Mapfile],
            MuxVerdict::Dispatch,
            ".ripped + ISO + mapfile: normal hand-off",
        ),
        // --- terminal: .completed wins over everything ---
        (
            &[Ripped, Completed],
            MuxVerdict::SkipTerminal,
            ".ripped lingered after a successful mux (delete failed) — .completed is terminal, must NOT re-mux",
        ),
        (
            &[Completed],
            MuxVerdict::SkipTerminal,
            ".completed alone: finished",
        ),
        (
            &[Completed, Mkv],
            MuxVerdict::SkipTerminal,
            "finished with output present",
        ),
        // --- terminal: .failed is terminal too (the da16f00 fix) ---
        (
            &[Ripped, Failed],
            MuxVerdict::SkipTerminal,
            "THE BUG: a terminal mux failure wrote .failed but .ripped lingered — must be terminal, not re-dispatched forever",
        ),
        (
            &[Failed],
            MuxVerdict::SkipTerminal,
            ".failed alone: quarantined",
        ),
        (
            &[Ripped, Iso, Mapfile, Failed],
            MuxVerdict::SkipTerminal,
            "aborted hand-off with artifacts still present — terminal",
        ),
        // --- M2: a non-JSON `.failed` body is still terminal. The verdict
        //     keys on `has_failed` (presence), not `failed_reason`. A
        //     .ripped + non-JSON .failed must NOT re-dispatch forever. ---
        (
            &[FailedNonJson],
            MuxVerdict::SkipTerminal,
            "non-JSON .failed alone: terminal by presence",
        ),
        (
            &[Ripped, FailedNonJson],
            MuxVerdict::SkipTerminal,
            "M2: .ripped + non-JSON .failed (no parseable reason) — terminal, never re-dispatch",
        ),
        // --- conflict: .completed + .failed both present ---
        (
            &[Completed, Failed],
            MuxVerdict::SkipTerminal,
            "conflicting terminals: still terminal either way (skip)",
        ),
        (
            &[Ripped, Completed, Failed],
            MuxVerdict::SkipTerminal,
            ".ripped + both terminals: terminal, never re-mux",
        ),
        // --- .done / .review are NOT terminal for the mux worker: they're
        // the MOVER's hand-off, written alongside .completed. Without
        // .completed a lone .ripped+.done still Dispatches — documented here.
        (
            &[Ripped, Done],
            MuxVerdict::Dispatch,
            ".done without .completed does not gate the mux worker (.completed is the authoritative signal)",
        ),
        (
            &[Ripped, Review],
            MuxVerdict::Dispatch,
            ".review without .completed likewise does not gate the mux worker",
        ),
        // --- .aborted-loss STOPS the re-mux loop (the 60GB/tick bug) ---
        (
            &[Ripped, Iso, Mapfile, AbortedLoss],
            MuxVerdict::SkipAbortedLoss,
            ".ripped lingers but the mux already loss-aborted: must NOT re-mux (deterministic loss)",
        ),
        (
            &[AbortedLoss],
            MuxVerdict::SkipAbortedLoss,
            ".aborted-loss alone: resumable, operator-resolved — never auto-dispatch",
        ),
        (
            // `state.json` holds one `state` field, so the LAST writer
            // wins — order markers so `.completed` lands last, matching
            // "a finished dir stays terminal even after an aborted-loss".
            &[Ripped, AbortedLoss, Completed],
            MuxVerdict::SkipTerminal,
            ".completed wins over .aborted-loss: a finished dir stays terminal",
        ),
        (
            // Same reordering rationale: `.failed` must be the last write
            // so the resulting `state.json` ends in `Failed`.
            &[Ripped, AbortedLoss, Failed],
            MuxVerdict::SkipTerminal,
            ".failed wins over .aborted-loss: a quarantined dir stays terminal",
        ),
    ];
    for (markers, expected, why) in table {
        let got = verdict_for(markers);
        assert_eq!(got, *expected, "dispatch matrix row failed: {why}");
    }
}

/// UNKNOWN listing (snapshot None) must skip — never dispatch on a
/// degraded read_dir view. Driven directly since a real per-entry NFS
/// error can't be provoked from the local FS.
#[test]
fn mux_dispatch_unknown_snapshot_skips() {
    assert_eq!(mux_dispatch_verdict(None), MuxVerdict::SkipUnknown);
}

/// Named explicit cells the matrix also covers, called out per the rc4
/// brief so a future reader sees them by name.
#[test]
fn mux_dispatch_ripped_only_dispatches() {
    assert_eq!(verdict_for(&[M::Ripped]), MuxVerdict::Dispatch);
}
#[test]
fn mux_dispatch_ripped_plus_completed_skips() {
    assert_eq!(
        verdict_for(&[M::Ripped, M::Completed]),
        MuxVerdict::SkipTerminal
    );
}
#[test]
fn mux_dispatch_ripped_plus_failed_skips_the_fixed_bug() {
    // The exact cell the infinite-loop bug lived in. Pin it hard.
    assert_eq!(
        verdict_for(&[M::Ripped, M::Failed]),
        MuxVerdict::SkipTerminal,
        ".ripped + .failed MUST be terminal (da16f00) — re-dispatch here is the loop bug"
    );
}
#[test]
fn mux_dispatch_nothing_present_is_noop() {
    assert_eq!(verdict_for(&[]), MuxVerdict::SkipNoMarker);
}

// Quarantine decision: ONLY a structural finalize failure (`is_finalize`)
// is terminal → `state → Failed`. This predicate stops the re-mux-forever
// loop; the non-terminal rows below MUST stay resumable.
#[test]
fn mux_failure_is_terminal_truth_table() {
    assert!(
        mux_failure_is_terminal(MuxFailureClass {
            aborted_loss: false,
            has_worker_reason: true,
            is_finalize: true,
        }),
        "a structural finalize failure (E6008) MUST quarantine — this was the loop bug"
    );
    // The load-bearing row: a resumable, NON-finalize failure (a
    // mid-mux read error, fsync failure, mapfile TOCTOU) isn't a keyless
    // deferral, so the old `!failure_retryable` gate wrongly quarantined it.
    assert!(
        !mux_failure_is_terminal(MuxFailureClass {
            aborted_loss: false,
            has_worker_reason: true,
            is_finalize: false,
        }),
        "a resumable non-finalize failure (read error) must NOT be quarantined — the FIX-2 false-terminal"
    );
    assert!(
        !mux_failure_is_terminal(MuxFailureClass {
            aborted_loss: true,
            has_worker_reason: true,
            is_finalize: true,
        }),
        "an aborted-loss owns its own resumable state — never quarantine here"
    );
    assert!(
        !mux_failure_is_terminal(MuxFailureClass {
            aborted_loss: false,
            has_worker_reason: false,
            is_finalize: true,
        }),
        "no worker reason: defensive precondition — don't quarantine"
    );
}

// FIX 2 regression: the quarantine gate keys on `failure_finalize`, not the old
// `!failure_retryable` (false for both resumable and terminal cases, which
// false-quarantined resumable reads).
#[test]
fn resumable_worker_failure_not_quarantined_finalize_is() {
    use crate::server::ripper::resume::MuxHandoffOutcome;
    // A mid-mux read error: worker reason present, retryable=false (NOT a
    // keyless deferral), finalize=false. Resumable — must stay re-muxable.
    let read_error = MuxHandoffOutcome {
        success: false,
        failure_reason: Some("rip stopped: read error — drive I/O".to_string()),
        failure_retryable: false,
        failure_finalize: false,
        ..Default::default()
    };
    assert!(
        !mux_failure_is_terminal(MuxFailureClass {
            aborted_loss: false,
            has_worker_reason: read_error.failure_reason.is_some(),
            is_finalize: read_error.failure_finalize,
        }),
        "a resumable mid-mux read error must NOT be quarantined by the worker"
    );
    // A structural finalize failure (E6008): terminal — must quarantine.
    let finalize_error = MuxHandoffOutcome {
        success: false,
        failure_reason: Some("mux finalize failed: E6008".to_string()),
        failure_retryable: false,
        failure_finalize: true,
        ..Default::default()
    };
    assert!(
        mux_failure_is_terminal(MuxFailureClass {
            aborted_loss: false,
            has_worker_reason: finalize_error.failure_reason.is_some(),
            is_finalize: finalize_error.failure_finalize,
        }),
        "a structural finalize failure MUST be quarantined by the worker"
    );
}

// End-to-end: a Ripped dir dispatches; once the failure branch writes the
// terminal state on a non-retryable finalize error, the verdict flips to
// SkipTerminal so the dir is never re-dispatched (the E6008 loop, fixed).
#[test]
fn terminal_finalize_quarantine_stops_redispatch() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("Decoy_Feature_3");
    std::fs::create_dir_all(&dir).unwrap();
    write_marker(&dir, &sample_marker()).unwrap();
    std::fs::write(dir.join("Decoy_Feature_3.iso"), b"x").unwrap();

    let s1 = crate::server::ripper::staging::snapshot_staging_disc(&dir);
    assert_eq!(
        mux_dispatch_verdict(s1.as_ref()),
        MuxVerdict::Dispatch,
        "a fresh Ripped hand-off must dispatch"
    );

    // Exactly the transition the failure branch performs when
    // `mux_failure_is_terminal` returns true.
    crate::server::ripper::staging::write_failed_marker(
        &dir,
        "mux produced no frames (empty/undecryptable output)",
    );

    let s2 = crate::server::ripper::staging::snapshot_staging_disc(&dir);
    assert_eq!(
        mux_dispatch_verdict(s2.as_ref()),
        MuxVerdict::SkipTerminal,
        "after the terminal-finalize quarantine the dir must never re-dispatch"
    );
}

// FIX (entry-side TOCTOU): `.muxing` must be stamped the INSTANT Dispatch commits, before
// `read_marker`, so a concurrent web entry's `muxing_status` guard covers the whole dispatch.
#[test]
fn muxing_marker_stamped_before_marker_read() {
    let src = crate::server::util::source_lf(include_str!("muxer.rs"));
    let start = src
        .find("let verdict = mux_dispatch_verdict(snap.as_ref());")
        .expect("muxer.rs should dispatch on the verdict");
    let end = src[start..]
        .find("mux_marker(cfg_arc, &dir, &marker)")
        .map(|i| start + i)
        .expect("muxer.rs should dispatch to mux_marker");
    let region = &src[start..end];
    // The stamp is live code in the Dispatch arm, not another arm or a comment.
    let arm = &region[region
        .find("MuxVerdict::Dispatch => {")
        .expect("the worker must match the Dispatch verdict")..];
    let arm = &arm[..arm[1..].find("MuxVerdict::").map_or(arm.len(), |i| i + 1)];
    assert!(
        arm.lines()
            .any(|l| l.trim() == "crate::server::ripper::staging::write_muxing_marker(&dir);"),
        "the Dispatch arm must stamp the .muxing lock"
    );
    let stamp = region
        .find("write_muxing_marker(&dir);")
        .expect("the worker must stamp the .muxing lock");
    let read = region
        .find("read_marker(&dir)")
        .expect("the worker must read the .ripped marker");
    assert!(
        stamp < read,
        "the .muxing lock must be stamped at verdict-commit, BEFORE read_marker — \
             else a concurrent entry sees is_muxing==false and races the muxer"
    );
}

// the terminal-quarantine site consumes `write_failed_marker`'s
// return — a failed write must raise a LOUD operator card instead of
// silently re-dispatching forever.
#[test]
fn persist_terminal_mux_quarantine_alarms_when_write_fails() {
    let _g = crate::server::mover::TEST_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    // Happy path: a writable dir goes terminal, returns true, raises no card.
    let ok_tmp = TempDir::new().unwrap();
    let ok_dir = ok_tmp.path().join("Writable");
    std::fs::create_dir_all(&ok_dir).unwrap();
    crate::server::ripper::staging::write_state(
        &ok_dir,
        &crate::server::ripper::staging::DiscState::new(
            crate::server::ripper::staging::StagingState::Ripped,
        ),
    );
    let ok_path = ok_dir.to_string_lossy().to_string();
    clear_error(&ok_path);
    assert!(
        persist_terminal_mux_quarantine(&ok_path, &ok_dir, "E6008 no muxable frames"),
        "a writable staging dir must persist the terminal quarantine"
    );
    assert_eq!(
        crate::server::ripper::staging::read_state(&ok_dir).map(|s| s.state),
        Some(crate::server::ripper::staging::StagingState::Failed),
        "the terminal write must land → state Failed"
    );
    assert!(
        !MUX_ERRORS.lock().unwrap().contains_key(&ok_path),
        "a landed quarantine must NOT raise an operator card"
    );

    // Failure path: force `write_failed_marker` to fail by making state.json a
    // directory (the tmp→final rename can't clobber a dir). The site must raise
    // a loud operator card and report the write did NOT land.
    let bad_tmp = TempDir::new().unwrap();
    let bad_dir = bad_tmp.path().join("Unwritable");
    std::fs::create_dir_all(&bad_dir).unwrap();
    std::fs::create_dir_all(bad_dir.join(crate::server::ripper::staging::STATE_FILE)).unwrap();
    let bad_path = bad_dir.to_string_lossy().to_string();
    clear_error(&bad_path);
    assert!(
        !persist_terminal_mux_quarantine(&bad_path, &bad_dir, "E6008 no muxable frames"),
        "a failed terminal write must report it did NOT land"
    );
    assert!(
        MUX_ERRORS.lock().unwrap().contains_key(&bad_path),
        "a dropped terminal write must raise a LOUD operator card (not silently re-dispatch)"
    );
    clear_error(&bad_path);
}

// A terminal failure whose quarantine write didn't land keeps the quarantine card (the dir
// will keep re-dispatching), not the generic finalize hint.
#[test]
fn unpersisted_terminal_quarantine_keeps_its_card() {
    let _g = crate::server::mover::TEST_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("Unwritable");
    std::fs::create_dir_all(dir.join(crate::server::ripper::staging::STATE_FILE)).unwrap();
    let path = dir.to_string_lossy().to_string();
    clear_error(&path);
    assert!(
        !record_mux_failure(
            &path,
            &dir,
            "E6008 no muxable frames",
            "generic",
            true,
            true
        ),
        "an unpersisted quarantine is not a quarantine (the dir keeps its keys)"
    );
    let hint = MUX_ERRORS
        .lock()
        .unwrap()
        .get(&path)
        .map(|e| e.hint.clone());
    clear_error(&path);
    let hint = hint.expect("a card must be raised");
    assert_ne!(hint, "generic", "the quarantine card was overwritten");

    // A landed quarantine reports itself (its rip keys are then released).
    let ok = tmp.path().join("Writable");
    std::fs::create_dir_all(&ok).unwrap();
    crate::server::ripper::staging::write_state(
        &ok,
        &crate::server::ripper::staging::DiscState::new(
            crate::server::ripper::staging::StagingState::Ripped,
        ),
    );
    let ok_path = ok.to_string_lossy().to_string();
    assert!(record_mux_failure(
        &ok_path, &ok, "E6008", "generic", true, true
    ));
    assert!(!record_mux_failure(
        &ok_path,
        &ok,
        "read error",
        "generic",
        false,
        true
    ));
    clear_error(&ok_path);
}

// TRANSITION: ripped → completed. After `.completed` is written, a
// lingering `.ripped` (delete failed) must still flip the verdict to
// SkipTerminal, so the worker doesn't wipe the MKV and re-mux.
#[test]
fn mux_transition_ripped_to_completed_stops_dispatch() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("Disc");
    std::fs::create_dir_all(&dir).unwrap();
    write_marker(&dir, &sample_marker()).unwrap();
    std::fs::write(dir.join("Disc.iso"), b"x").unwrap();

    // State 1: fresh hand-off → Dispatch.
    let s1 = crate::server::ripper::staging::snapshot_staging_disc(&dir);
    assert_eq!(mux_dispatch_verdict(s1.as_ref()), MuxVerdict::Dispatch);

    // Mux succeeds, writes .completed, but the .ripped delete fails
    // (simulated by leaving .ripped in place).
    crate::server::ripper::staging::write_completed_marker(&dir);

    // State 2: terminal → SkipTerminal (loop broken).
    let s2 = crate::server::ripper::staging::snapshot_staging_disc(&dir);
    assert_eq!(
        mux_dispatch_verdict(s2.as_ref()),
        MuxVerdict::SkipTerminal,
        "after .completed the worker must stop dispatching even if .ripped lingers"
    );
}

// TRANSITION: ripped → failed → not re-dispatched. Mirrors a terminal
// mux failure branch (writes `.failed`); even if `.ripped` survives, the
// verdict must stay terminal — the re-mux-forever loop is impossible.
#[test]
fn mux_transition_ripped_to_failed_stops_dispatch() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("Disc");
    std::fs::create_dir_all(&dir).unwrap();
    write_marker(&dir, &sample_marker()).unwrap();

    let s1 = crate::server::ripper::staging::snapshot_staging_disc(&dir);
    assert_eq!(mux_dispatch_verdict(s1.as_ref()), MuxVerdict::Dispatch);

    // A terminal mux failure quarantines the dir.
    crate::server::ripper::staging::write_failed_marker(
        &dir,
        "mux finalize failed (unseekable output)",
    );

    let s2 = crate::server::ripper::staging::snapshot_staging_disc(&dir);
    assert_eq!(
        mux_dispatch_verdict(s2.as_ref()),
        MuxVerdict::SkipTerminal,
        "after .failed the worker must never re-dispatch (the re-mux-forever loop)"
    );
}

// Catches the mutation that restores `pending_queue`'s silent `Err(_) => return
// Vec::new()`: an unreadable staging root is not an empty queue and must be logged.
#[test]
fn pending_queue_logs_an_unreadable_staging_root() {
    use std::sync::{Arc, Mutex};
    use tracing_subscriber::fmt::MakeWriter;
    use tracing_subscriber::layer::SubscriberExt;

    #[derive(Clone, Default)]
    struct Buf(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Buf {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    impl<'a> MakeWriter<'a> for Buf {
        type Writer = Buf;
        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    let buf = Buf::default();
    let subscriber = tracing_subscriber::registry().with(
        tracing_subscriber::fmt::layer()
            .with_writer(buf.clone())
            .with_ansi(false),
    );

    // A path that cannot be listed. Under the workspace's gitignored
    // scratch root, per the project's never-/tmp convention.
    let missing = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/test-scratch")
        .join(format!("autorip-no-such-staging-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&missing);

    let queue = tracing::subscriber::with_default(subscriber, || pending_queue(&missing));

    assert!(
        queue.is_empty(),
        "an unreadable root still yields no jobs — the fix is the report, \
             not the return value"
    );
    let out = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
    assert!(
        out.contains("could not list staging root for the mux queue"),
        "an unreadable staging root must be reported, not rendered as an \
             empty queue; captured logs were:\n{out}"
    );
}

// Catches the mutation that restores `pending_queue`'s `.filter_map(|e| e.ok())`: a
// source-pin since an NFS ESTALE on one entry can't be synthesised locally.
#[test]
fn pending_queue_does_not_flatten_away_a_per_entry_error() {
    let src = crate::server::util::source_lf(include_str!("muxer.rs"));
    let start = src
        .find("\npub fn pending_queue(staging_dir: &Path) -> Vec<String> {")
        .expect("muxer.rs must define pending_queue");
    let end = start
        + src[start..]
            .find("\n    out\n}")
            .expect("pending_queue still returns `out` at its end");
    // Comment lines are stripped: `pending_queue`'s own comment quotes the
    // defective shape verbatim, so a naive substring search would match
    // the explanation of the fix rather than the code.
    let body: String = src[start..end]
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !body.contains(".filter_map(|e| e.ok())"),
        "pending_queue must not discard a per-entry read_dir error: one \
             ESTALE silently drops a whole disc subdir from the mux queue"
    );
    assert!(
        body.contains("per-entry error listing staging root for the mux queue"),
        "the per-entry failure must be reported — an absent log is the bug"
    );
}

// A `.ripped` job whose lease another owner still holds (the rip thread finishing its
// post-hand-off work) is skipped this tick, never waited on with the mux slot claimed.
#[test]
fn a_leased_ripped_job_is_skipped_not_waited_on() {
    let _guard = crate::server::log::env_guard();
    let _g = crate::server::mover::TEST_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let tmp = TempDir::new().unwrap();
    // SAFETY: env access in tests, serialized by env_guard.
    unsafe {
        std::env::set_var("AUTORIP_DIR", tmp.path());
    }
    let root = tmp.path().join("staging");
    let dir = root.join("Border_Town");
    std::fs::create_dir_all(&dir).unwrap();
    let mut st = crate::server::ripper::staging::DiscState::new(
        crate::server::ripper::staging::StagingState::Ripped,
    );
    st.iso_path = dir.join("Border_Town.iso").to_string_lossy().into_owned();
    st.mapfile_path = dir
        .join("Border_Town.iso.mapfile")
        .to_string_lossy()
        .into_owned();
    st.title = "Border Town".into();
    crate::server::ripper::staging::try_write_state(&dir, &st).unwrap();
    let lease = crate::server::ripper::staging::job_lease(&dir);
    let owner = lease.lock().unwrap();
    let cfg = Arc::new(RwLock::new(Config {
        staging_dir: root.to_string_lossy().to_string(),
        ..Config::default()
    }));
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        check_and_mux(&cfg);
        let _ = tx.send(());
    });
    let finished = rx.recv_timeout(std::time::Duration::from_secs(10));
    let state = crate::server::ripper::staging::read_state(&dir).unwrap();
    drop(owner);
    assert!(
        finished.is_ok(),
        "the mux tick must not block on a held job lease"
    );
    assert!(!state.muxing, "a skipped job is not stamped as muxing");
    assert_eq!(
        state.state,
        crate::server::ripper::staging::StagingState::Ripped
    );
}

#[test]
fn ripped_marker_media_type_reads_old_values() {
    use crate::server::planner::MediaKind;
    let mut v = serde_json::to_value(sample_marker()).unwrap();
    for (raw, want) in [
        (Some("tv"), MediaKind::Tv),
        (Some("movie"), MediaKind::Movie),
        (Some(""), MediaKind::Movie),
        (None, MediaKind::Movie),
    ] {
        match raw {
            Some(r) => v["tmdb_media_type"] = serde_json::json!(r),
            None => {
                v.as_object_mut().unwrap().remove("tmdb_media_type");
            }
        }
        let m: RippedMarker = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(m.tmdb_media_type, want, "{raw:?}");
    }
}

// A hand-off whose job another drive holds waits for it without the mux slot, so a
// Library remux is not stopped for a mux that may give up and do nothing.
#[test]
fn a_hand_off_waiting_for_its_job_does_not_take_the_mux_slot() {
    use crate::server::ripper::{resume, staging};
    let _env = crate::server::log::env_guard();
    let _g = crate::server::mover::TEST_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let root = tempfile::tempdir().unwrap();
    // SAFETY: env access in tests, serialized by env_guard.
    unsafe {
        std::env::set_var("AUTORIP_DIR", root.path());
    }
    let dir = root.path().join("Heat");
    std::fs::create_dir_all(&dir).unwrap();
    staging::write_state(
        &dir,
        &staging::DiscState::new(staging::StagingState::Ripped),
    );
    let mut marker = sample_marker();
    marker.iso_path = dir.join("Heat.iso").to_string_lossy().into_owned();
    marker.mapfile_path = dir.join("Heat.iso.mapfile").to_string_lossy().into_owned();
    let lease = staging::job_lease(&dir);
    let held = lease.lock().unwrap();
    resume::LEASE_WAITERS.lock().unwrap().remove("_mux");
    let halt = libfreemkv::Halt::new();
    crate::server::ripper::register_halt("_mux", halt.clone());
    let cfg = std::sync::Arc::new(std::sync::RwLock::new(
        crate::server::config::Config::default(),
    ));
    let worker = std::thread::spawn({
        let dir = dir.clone();
        move || mux_marker(&cfg, &dir, &marker)
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !resume::LEASE_WAITERS.lock().unwrap().contains("_mux") {
        assert!(std::time::Instant::now() < deadline, "the mux never waited");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    // Only this test's worker: other tests' rips may hold the process-wide slot.
    let slot_taken = crate::server::library::arbiter::ARBITER.held_by(worker.thread().id());
    halt.cancel();
    drop(held);
    worker.join().unwrap();
    crate::server::ripper::unregister_halt("_mux");
    resume::LEASE_WAITERS.lock().unwrap().remove("_mux");
    assert!(
        !slot_taken,
        "the mux slot was taken before the job was this mux's"
    );
}

// The worker loop itself takes no slot for a hand-off: one whose job is still held waits
// for it without the slot (the ISO's job is leased while the marker's dir is free).
#[test]
fn the_mux_worker_takes_no_slot_while_a_hand_off_waits_for_its_job() {
    use crate::server::ripper::{resume, staging};
    let _env = crate::server::log::env_guard();
    let _g = crate::server::mover::TEST_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let root = tempfile::tempdir().unwrap();
    // SAFETY: env access in tests, serialized by env_guard.
    unsafe {
        std::env::set_var("AUTORIP_DIR", root.path());
    }
    let staging_root = root.path().join("staging");
    let dir = staging_root.join("Heat");
    let job = root.path().join("job");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::create_dir_all(&job).unwrap();
    staging::write_state(
        &dir,
        &staging::DiscState::new(staging::StagingState::Ripped),
    );
    let mut marker = sample_marker();
    marker.iso_path = job.join("Heat.iso").to_string_lossy().into_owned();
    marker.mapfile_path = job.join("Heat.iso.mapfile").to_string_lossy().into_owned();
    write_marker(&dir, &marker).unwrap();
    let lease = staging::job_lease(&job);
    let held = lease.lock().unwrap();
    resume::LEASE_WAITERS.lock().unwrap().remove("_mux");
    let halt = libfreemkv::Halt::new();
    crate::server::ripper::register_halt("_mux", halt.clone());
    let cfg = Arc::new(RwLock::new(Config {
        staging_dir: staging_root.to_string_lossy().into_owned(),
        ..Config::default()
    }));
    let worker = std::thread::spawn(move || check_and_mux(&cfg));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !resume::LEASE_WAITERS.lock().unwrap().contains("_mux") {
        assert!(
            std::time::Instant::now() < deadline,
            "the hand-off never waited"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    // Only this test's worker: other tests' rips may hold the process-wide slot.
    let slot_taken = crate::server::library::arbiter::ARBITER.held_by(worker.thread().id());
    halt.cancel();
    drop(held);
    worker.join().unwrap();
    crate::server::ripper::unregister_halt("_mux");
    resume::LEASE_WAITERS.lock().unwrap().remove("_mux");
    let path = dir.to_string_lossy().to_string();
    MUX_ERRORS.lock().unwrap().remove(&path);
    MUX_DISMISSED.lock().unwrap().remove(&path);
    assert!(
        !slot_taken,
        "the worker loop took the mux slot for a waiting hand-off"
    );
}

// A finished capture handed to the worker: a keyed two-title image saved with a movie plan.
fn handed_off_capture(root: &Path, name: &str, key: bool) -> std::path::PathBuf {
    use crate::server::ripper::staging;
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    let k1 = crate::ku_fixture::K1;
    let fx = crate::ku_fixtures::bd_image(&[Some(k1), Some(k1)], 1);
    let iso = fx.write(&dir, &format!("{name}.iso"));
    crate::ku_fixtures::sidecar(&fx, &iso, true);
    let (scanned, _) =
        freemkv_engine::scan_image(&freemkv_engine::ImageSource::Iso(iso.clone())).unwrap();
    if key {
        let hash = libfreemkv::hex::strip_hex_prefix(&fx.disc.aacs.as_ref().unwrap().disc_hash);
        let hex: String = k1.iter().map(|b| format!("{b:02x}")).collect();
        let keydb = root.parent().unwrap().join("keydb.cfg");
        std::fs::write(&keydb, format!("0x{hash} = ISO | U | 1-0x{hex}\n")).unwrap();
    }
    let mut st = staging::DiscState::new(staging::StagingState::Ripped);
    st.output_format = Some("mkv".into());
    st.title = name.into();
    st.disc_name = name.into();
    st.iso_path = iso.to_string_lossy().into_owned();
    st.mapfile_path = freemkv_engine::mapfile_path_for(&iso)
        .to_string_lossy()
        .into_owned();
    st.max_retries = 2;
    st.origin_device = format!("{name}-drive");
    st.outputs = vec![staging::Output {
        filename: format!("{name}.mkv"),
        title_index: 0,
        title_identity: Some(crate::title_identity::TitleIdentity::of(&scanned.titles[0])),
        ..Default::default()
    }];
    staging::try_write_state(&dir, &st).unwrap();
    dir
}

#[test]
fn a_worker_tick_muxes_a_hand_off_and_holds_loss_and_disc_waits() {
    use crate::server::ripper::staging;
    let _guard = crate::server::log::env_guard();
    let _g = crate::server::mover::TEST_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let tmp = TempDir::new().unwrap();
    // SAFETY: env access in tests, serialized by env_guard.
    unsafe {
        std::env::set_var("AUTORIP_DIR", tmp.path());
    }
    let root = tmp.path().join("staging");
    let muxed = handed_off_capture(&root, "Worker_Film", true);
    // The origin tile is still "ripping": a successful worker mux settles it.
    crate::server::ripper::update_state(
        "Worker_Film-drive",
        crate::server::ripper::RipState {
            device: "Worker_Film-drive".into(),
            status: "ripping".into(),
            disc_name: "Worker_Film".into(),
            ..Default::default()
        },
    );
    let lossy = root.join("Lossy_Film");
    std::fs::create_dir_all(&lossy).unwrap();
    let mut st = staging::DiscState::new(staging::StagingState::AbortedLoss);
    st.failure_reason = Some("aborted: 3.0s lost".into());
    staging::try_write_state(&lossy, &st).unwrap();
    let waiting = root.join("Waiting_Film");
    std::fs::create_dir_all(&waiting).unwrap();
    let mut st = staging::DiscState::new(staging::StagingState::Ripped);
    st.needs_disc = true;
    staging::try_write_state(&waiting, &st).unwrap();
    std::fs::write(root.join("stray-file"), b"").unwrap();
    let cfg = Arc::new(RwLock::new(Config {
        staging_dir: root.to_string_lossy().to_string(),
        keydb_path: Some(tmp.path().join("keydb.cfg").to_string_lossy().into_owned()),
        output_format: "mkv".into(),
        keep_iso: true,
        ..Config::default()
    }));
    crate::server::ripper::test_trace::traced(|| check_and_mux(&cfg));
    let done = staging::read_state(&muxed).unwrap();
    assert!(
        matches!(
            done.state,
            staging::StagingState::Done
                | staging::StagingState::Review
                | staging::StagingState::Completed
        ),
        "{:?} {:?}",
        done.state,
        MUX_ERRORS
            .lock()
            .unwrap()
            .get(&muxed.to_string_lossy().to_string())
    );
    assert!(muxed.join("Worker_Film.mkv").exists());
    let errors = MUX_ERRORS.lock().unwrap().clone();
    assert!(!errors.contains_key(&muxed.to_string_lossy().to_string()));
    assert_eq!(
        errors
            .get(&lossy.to_string_lossy().to_string())
            .map(|e| e.reason.clone()),
        Some("aborted: 3.0s lost".to_string())
    );
    assert!(errors.contains_key(&waiting.to_string_lossy().to_string()));
    crate::server::ripper::STATE
        .lock()
        .unwrap()
        .remove("Worker_Film-drive");
    for d in [&lossy, &waiting] {
        clear_mux_error(&d.to_string_lossy());
    }
    crate::server::ripper::STATE.lock().unwrap().remove("_mux");
}

#[test]
fn a_worker_tick_on_a_missing_staging_root_pauses_with_a_card() {
    let _g = crate::server::mover::TEST_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("gone");
    let cfg = Arc::new(RwLock::new(Config {
        staging_dir: root.to_string_lossy().to_string(),
        ..Config::default()
    }));
    check_and_mux(&cfg);
    let key = root.to_string_lossy().to_string();
    let card = MUX_ERRORS.lock().unwrap().get(&key).cloned();
    assert!(
        card.is_some_and(|c| c.reason.contains("cannot read staging dir")),
        "a missing staging root must raise a card"
    );
    std::fs::create_dir_all(&root).unwrap();
    check_and_mux(&cfg);
    assert!(!MUX_ERRORS.lock().unwrap().contains_key(&key));
}

// The worker loop ticks once and stops on shutdown; a child process, as the flag is global.
#[test]
fn the_worker_loop_stops_on_shutdown() {
    const CHILD: &str = "FREEMKV_TEST_MUX_LOOP_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let status = crate::server::util::child_test(
            "server::muxer::tests::the_worker_loop_stops_on_shutdown",
            CHILD,
        );
        assert!(status.success(), "the mux loop child failed: {status}");
        return;
    }
    let tmp = TempDir::new().unwrap();
    let cfg = Arc::new(RwLock::new(Config {
        staging_dir: tmp.path().to_string_lossy().to_string(),
        ..Config::default()
    }));
    crate::server::SHUTDOWN.store(false, std::sync::atomic::Ordering::SeqCst);
    let worker = {
        let cfg = cfg.clone();
        std::thread::spawn(move || run(&cfg))
    };
    std::thread::sleep(std::time::Duration::from_millis(500));
    crate::server::SHUTDOWN.store(true, std::sync::atomic::Ordering::SeqCst);
    worker.join().unwrap();
}

// A keydb share that does not answer is no change of the keydb: the image waits out its interval,
// whichever key source is set. The share answering again is one.
#[test]
fn a_keydb_that_does_not_answer_leaves_a_keyless_image_waiting() {
    let t = TempDir::new().unwrap();
    let keydb = t.path().join("keydb.cfg");
    std::fs::write(&keydb, b"; empty\n").unwrap();
    for source in ["local", "online"] {
        let cfg = Config {
            key_source: source.into(),
            keydb_path: Some(keydb.to_string_lossy().into_owned()),
            ..Default::default()
        };
        let dir = t.path().join(source);
        let now = Instant::now();
        let answered = crate::server::keysource::key_snapshot(&cfg);
        let stalled = crate::engine::stalled_mount::stall(&keydb);
        let unanswered = crate::server::keysource::key_snapshot(&cfg);
        for asked in [answered, unanswered] {
            hold_failed(&dir, Some(asked), "no keys", Duration::ZERO, now);
            assert!(waits_to_retry(&cfg, &dir, now), "{source}");
        }
        drop(stalled);
        assert!(
            !waits_to_retry(&cfg, &dir, now),
            "{source}: it answers again"
        );
    }
}

// A staged image without keys is not asked for at every 10-second tick: it waits out the
// interval, or a change of the key settings or the keydb.
#[test]
fn a_keyless_image_waits_before_its_keys_are_asked_for_again() {
    let t = TempDir::new().unwrap();
    let keydb = t.path().join("keydb.cfg");
    std::fs::write(&keydb, b"; empty\n").unwrap();
    let cfg = Config {
        key_source: "local".into(),
        keydb_path: Some(keydb.to_string_lossy().into_owned()),
        ..Default::default()
    };
    let dir = t.path().join("Disc");
    let now = Instant::now();
    let hold = || {
        let asked = crate::server::keysource::key_snapshot(&cfg);
        hold_failed(&dir, Some(asked), "no keys", Duration::ZERO, now);
    };
    assert!(!waits_to_retry(&cfg, &dir, now), "never asked for");
    hold();
    assert!(waits_to_retry(&cfg, &dir, now));
    assert!(!waits_to_retry(&cfg, &dir, now + RETRY_MAX));
    hold();
    let online = Config {
        key_source: "online".into(),
        ..cfg.clone()
    };
    assert!(!waits_to_retry(&online, &dir, now), "another key source");
    hold();
    release_retry_hold(&dir.join("Disc.iso"));
    assert!(!waits_to_retry(&cfg, &dir, now), "a rip brought its keys");
    hold();
    std::fs::write(&keydb, b"; a longer keydb now\n").unwrap();
    assert!(!waits_to_retry(&cfg, &dir, now), "the keydb changed");
}

// An image that keeps failing waits ever longer, by more than its mux takes, so a Library
// remux of that length gets through; the count ends with the job.
#[test]
fn a_failing_image_waits_ever_longer() {
    let t = TempDir::new().unwrap();
    let (cfg, dir) = (Config::default(), t.path().join("Disc"));
    let start = Instant::now();
    let film = Duration::from_secs(40 * 60);
    let mut pauses = Vec::new();
    for n in 0..8 {
        let repeat = hold_failed(&dir, None, "bad sector", film, start);
        assert_eq!(repeat, n > 0, "announced once");
        let until = retry_holds()[&dir].until;
        assert!(waits_to_retry(&cfg, &dir, until - Duration::from_secs(1)));
        assert!(!waits_to_retry(&cfg, &dir, until));
        pauses.push(until - start);
    }
    assert_eq!(pauses[0], RETRY_FIRST + film);
    assert!(pauses.is_sorted_by(|a, b| *b >= *a + film), "{pauses:?}");
    assert!(
        !hold_failed(&dir, None, "other", film, start),
        "another reason"
    );
    release_retry_hold(&dir);
    hold_failed(&dir, None, "bad sector", Duration::ZERO, start);
    assert_eq!(retry_holds()[&dir].until, start + RETRY_FIRST);
    release_retry_hold(&dir);
}

// The worker does not repeat a failed mux at its next tick, and takes no slot from the
// Library for a try that is refused; a moved staging folder is muxed where it is now.
#[test]
fn a_worker_tick_does_not_repeat_a_failed_mux() {
    use crate::server::ripper::staging;
    let _env = crate::server::log::env_guard();
    let _g = crate::server::mover::TEST_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let tmp = TempDir::new().unwrap();
    // SAFETY: env access in tests, serialized by env_guard.
    unsafe {
        std::env::set_var("AUTORIP_DIR", tmp.path());
    }
    let root = tmp.path().join("staging");
    let dir = handed_off_capture(&root, "Retry_Film", true);
    let away = root.to_string_lossy().into_owned();
    staging::mutate_state_if_present(&dir, |s| {
        s.iso_path = s.iso_path.replace(&away, "/moved/away");
        s.mapfile_path = s.mapfile_path.replace(&away, "/moved/away");
    });
    let cfg = Arc::new(RwLock::new(Config {
        staging_dir: root.to_string_lossy().to_string(),
        key_source: "local".into(),
        keydb_path: Some(tmp.path().join("keydb.cfg").to_string_lossy().into_owned()),
        output_format: "mkv".into(),
        keep_iso: true,
        ..Config::default()
    }));
    let state = || staging::read_state(&dir).unwrap().state;
    hold_failed(&dir, None, "bad sector", Duration::ZERO, Instant::now());
    check_and_mux(&cfg);
    assert_eq!(state(), staging::StagingState::Ripped, "muxed at once");
    release_stop_hold(&dir);
    check_and_mux(&cfg);
    assert_ne!(state(), staging::StagingState::Ripped, "{:?}", card(&dir));
}

// What a drive settled, or an outage that ended, leaves no stale card and no dismissal.
#[test]
fn a_tick_drops_the_cards_of_what_is_over() {
    use crate::server::ripper::staging;
    let _g = crate::server::mover::TEST_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().to_string_lossy().into_owned();
    let dir = tmp.path().join("Heat");
    std::fs::create_dir_all(&dir).unwrap();
    staging::write_state(
        &dir,
        &staging::DiscState::new(staging::StagingState::Review),
    );
    record_error(&dir.to_string_lossy(), "aborted", ABORTED_LOSS_HINT);
    record_error(&root, "cannot read staging dir", "check the mount");
    clear_mux_error(&root);
    let cfg = Arc::new(RwLock::new(Config {
        staging_dir: root.clone(),
        ..Config::default()
    }));
    check_and_mux(&cfg);
    assert!(card(&dir).is_none(), "the card of a loss already settled");
    assert!(!MUX_DISMISSED.lock().unwrap().contains(&root));
}

// A Stop of a queued image is not a mux failure: no quarantine, no output, and the capture
// stays staged. It is not muxed again until the operator starts it, and nothing of the Stop
// is left for the next item.
#[test]
fn a_stopped_hand_off_stays_stopped_until_it_is_started() {
    use crate::server::ripper::staging;
    let _guard = crate::server::log::env_guard();
    let _g = crate::server::mover::TEST_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let tmp = TempDir::new().unwrap();
    // SAFETY: env access in tests, serialized by env_guard.
    unsafe {
        std::env::set_var("AUTORIP_DIR", tmp.path());
    }
    let root = tmp.path().join("staging");
    let dir = handed_off_capture(&root, "Stopped_Film", true);
    let cfg = Arc::new(RwLock::new(Config {
        staging_dir: root.to_string_lossy().to_string(),
        keydb_path: Some(tmp.path().join("keydb.cfg").to_string_lossy().into_owned()),
        output_format: "mkv".into(),
        keep_iso: true,
        ..Config::default()
    }));
    let halt = libfreemkv::Halt::new();
    halt.cancel();
    crate::server::ripper::register_halt("_mux", halt);
    check_and_mux(&cfg);
    let token_left = crate::server::ripper::device_halt("_mux").is_some();
    crate::server::ripper::unregister_halt("_mux");
    assert!(!token_left);
    let saved = staging::read_state(&dir).unwrap();
    assert_eq!(saved.state, staging::StagingState::Ripped);
    assert!(!dir.join("Stopped_Film.mkv").exists());
    assert!(dir.join("Stopped_Film.iso").exists());
    let queued = pending_queue(&root);
    assert_eq!(queued.len(), 1, "{queued:?}");

    // Later ticks leave it alone, under a card that offers the start.
    check_and_mux(&cfg);
    assert!(!dir.join("Stopped_Film.mkv").exists(), "it was muxed again");
    assert_eq!(
        staging::read_state(&dir).unwrap().state,
        staging::StagingState::Ripped
    );
    let path = dir.to_string_lossy().to_string();
    let card = MUX_ERRORS.lock().unwrap().get(&path).cloned();
    let card = card.expect("a stopped item says so");
    assert!(card.reason.contains("topped"), "{}", card.reason);

    // "Clear all" tidies error cards; it neither starts the item nor hides it.
    clear_all_mux_errors();
    check_and_mux(&cfg);
    assert!(!dir.join("Stopped_Film.mkv").exists());
    assert!(MUX_ERRORS.lock().unwrap().contains_key(&path));

    // The card's own button starts it: the next tick muxes it.
    clear_mux_error(&path);
    check_and_mux(&cfg);
    assert!(!MUX_ERRORS.lock().unwrap().contains_key(&path));
    assert_ne!(
        staging::read_state(&dir).unwrap().state,
        staging::StagingState::Ripped,
        "the started item was not muxed"
    );
}

// ── The Stop of the mux worker ───────────────────────────────────────────────

// POST `path` to the web handler, as the page does: the status and the JSON reply.
fn post(cfg: &Arc<RwLock<Config>>, path: &str) -> (u16, serde_json::Value) {
    let (status, body) =
        crate::server::web::web_tests::http::roundtrip(cfg, "POST", path, Some(""), &[]);
    (status, serde_json::from_str(&body).unwrap_or_default())
}

// `path` as a query value.
fn encoded(path: &Path) -> String {
    let text = path.to_string_lossy();
    text.bytes().map(|b| format!("%{b:02X}")).collect()
}

fn card(dir: &Path) -> Option<MuxerError> {
    let cards = MUX_ERRORS.lock().unwrap();
    cards.get(&dir.to_string_lossy().to_string()).cloned()
}

// A staged image handed to the worker: `Heat (1995)` in `<root>/staging/Heat`, its ISO in
// `<root>/job`, whose lease a test can hold to keep the worker waiting inside the job.
fn hand_off_with_its_own_job(root: &Path) -> (Arc<RwLock<Config>>, std::path::PathBuf) {
    use crate::server::ripper::staging;
    let staging_root = root.join("staging");
    let dir = staging_root.join("Heat");
    let job = root.join("job");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::create_dir_all(&job).unwrap();
    staging::write_state(
        &dir,
        &staging::DiscState::new(staging::StagingState::Ripped),
    );
    let mut marker = sample_marker();
    marker.iso_path = job.join("Heat.iso").to_string_lossy().into_owned();
    marker.mapfile_path = job.join("Heat.iso.mapfile").to_string_lossy().into_owned();
    write_marker(&dir, &marker).unwrap();
    let cfg = Config {
        staging_dir: staging_root.to_string_lossy().into_owned(),
        ..Config::default()
    };
    (Arc::new(RwLock::new(cfg)), dir)
}

// Run a worker tick on another thread and return once it waits inside its job.
fn worker_waiting_in_its_job(cfg: &Arc<RwLock<Config>>) -> std::thread::JoinHandle<()> {
    use crate::server::ripper::resume::LEASE_WAITERS;
    LEASE_WAITERS.lock().unwrap().remove("_mux");
    let cfg = cfg.clone();
    let worker = std::thread::spawn(move || check_and_mux(&cfg));
    let deadline = Instant::now() + Duration::from_secs(20);
    while !LEASE_WAITERS.lock().unwrap().contains("_mux") {
        assert!(
            Instant::now() < deadline,
            "the worker never reached its job"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    worker
}

// The page's Stop reaches the worker's token: the reply says it stopped, the image stays
// staged under a card whose Start puts it back in the queue, and no token is left behind.
#[test]
fn a_stop_over_http_ends_the_running_mux_and_its_card_starts_it() {
    use crate::server::ripper::{device_halt, resume, staging};
    let _env = crate::server::log::env_guard();
    let _g = crate::server::mover::TEST_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let root = TempDir::new().unwrap();
    // SAFETY: env access in tests, serialized by env_guard.
    unsafe {
        std::env::set_var("AUTORIP_DIR", root.path());
    }
    let (cfg, dir) = hand_off_with_its_own_job(root.path());
    let lease = staging::job_lease(&root.path().join("job"));
    let held = lease.lock().unwrap();
    let worker = worker_waiting_in_its_job(&cfg);
    let (status, reply) = post(&cfg, "/api/stop/_mux");
    // Whatever the reply was, the worker must end for the test to.
    if let Some(halt) = device_halt("_mux") {
        halt.cancel();
    }
    drop(held);
    worker.join().unwrap();
    resume::LEASE_WAITERS.lock().unwrap().remove("_mux");
    let stopped = card(&dir);
    let queued = pending_queue(dir.parent().unwrap());
    let (_, started) = post(
        &cfg,
        &format!("/api/mux-errors/clear?path={}", encoded(&dir)),
    );
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(reply["stopped"], true, "{reply}");
    assert!(device_halt("_mux").is_none(), "a stopped token was left");
    assert!(stopped.is_some_and(|c| c.stopped), "no Stopped card");
    assert!(queued[0].ends_with("(stopped)"), "{queued:?}");
    assert_eq!(started["started"], true, "{started}");
    assert!(card(&dir).is_none());
    let queued = pending_queue(dir.parent().unwrap());
    assert!(queued[0].ends_with("(queued)"), "{queued:?}");
}

// The page gets what its Stop button names: the folder of each image that waits, and of the one
// being muxed, with its title from the start.
#[test]
fn the_state_names_the_images_a_stop_takes() {
    use crate::server::ripper::{device_halt, resume, staging};
    let _env = crate::server::log::env_guard();
    let _g = crate::server::mover::TEST_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let root = TempDir::new().unwrap();
    // SAFETY: env access in tests, serialized by env_guard.
    unsafe {
        std::env::set_var("AUTORIP_DIR", root.path());
    }
    let (cfg, dir) = hand_off_with_its_own_job(root.path());
    let state = || -> serde_json::Value {
        use crate::server::web::web_tests::http::roundtrip;
        let (_, body) = roundtrip(&cfg, "GET", "/api/state", None, &[]);
        serde_json::from_str(&body).unwrap()
    };
    let path = serde_json::json!(dir.to_string_lossy());
    let waiting = state();
    let lease = staging::job_lease(&root.path().join("job"));
    let held = lease.lock().unwrap();
    let worker = worker_waiting_in_its_job(&cfg);
    let running = state();
    if let Some(halt) = device_halt("_mux") {
        halt.cancel();
    }
    drop(held);
    worker.join().unwrap();
    resume::LEASE_WAITERS.lock().unwrap().remove("_mux");
    let ended = state();
    release_stop_hold(&dir);
    assert_eq!(waiting["_mux_queue_dirs"], serde_json::json!([path]));
    assert!(waiting["_mux_dir"].is_null(), "{waiting}");
    assert_eq!(running["_mux_dir"], path);
    assert_eq!(running["_mux"]["disc_name"], "Border Town");
    assert!(ended["_mux_dir"].is_null(), "{ended}");
    let stopped = pending_jobs(dir.parent().unwrap());
    assert_eq!(stopped[0].queued_dir.as_ref(), Some(&dir), "started again");
}

// Stopping the running image looks at nothing on the staging share: it may be slow or not answer.
#[test]
fn a_stop_of_the_running_mux_does_not_list_the_staging_share() {
    let _g = crate::server::mover::TEST_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let root = TempDir::new().unwrap();
    // A folder that looks empty is looked at again for over a second.
    for i in 0..10 {
        std::fs::create_dir(root.path().join(format!("Empty_{i}"))).unwrap();
    }
    let dir = root.path().join("Running");
    let job = WorkerJob::begin(&dir).unwrap();
    let began = Instant::now();
    let stop = stop_mux(root.path(), Some(&dir), Duration::ZERO);
    let took = began.elapsed();
    drop(job);
    assert_eq!(stop, MuxStop::StillRunning);
    assert!(took < Duration::from_secs(5), "{took:?}");
}

// A Stop with nothing to stop says so, and leaves no cancelled token for the next image.
#[test]
fn a_stop_with_no_mux_running_stops_nothing_later() {
    use crate::server::ripper::{device_halt, staging};
    let _env = crate::server::log::env_guard();
    let _g = crate::server::mover::TEST_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let tmp = TempDir::new().unwrap();
    // SAFETY: env access in tests, serialized by env_guard.
    unsafe {
        std::env::set_var("AUTORIP_DIR", tmp.path());
    }
    let root = tmp.path().join("staging");
    let dir = handed_off_capture(&root, "Later_Film", true);
    let cfg = Arc::new(RwLock::new(Config {
        staging_dir: root.to_string_lossy().to_string(),
        keydb_path: Some(tmp.path().join("keydb.cfg").to_string_lossy().into_owned()),
        output_format: "mkv".into(),
        keep_iso: true,
        ..Config::default()
    }));
    let (status, reply) = post(&cfg, "/api/stop/_mux");
    assert_eq!((status, &reply["ok"]), (409, &serde_json::json!(false)));
    assert!(device_halt("_mux").is_none());
    let elsewhere = format!("/api/stop/_mux?path={}", encoded(tmp.path()));
    assert_eq!(post(&cfg, &elsewhere).0, 409, "a folder that is no job");
    assert!(card(tmp.path()).is_none());
    check_and_mux(&cfg);
    assert_ne!(
        staging::read_state(&dir).unwrap().state,
        staging::StagingState::Ripped,
        "the next image was stopped too"
    );
}

// An image still waiting behind another one can be stopped by its folder: the worker passes
// it over until its card starts it.
#[test]
fn a_queued_image_is_stopped_by_its_folder() {
    use crate::server::ripper::staging;
    let _env = crate::server::log::env_guard();
    let _g = crate::server::mover::TEST_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let tmp = TempDir::new().unwrap();
    // SAFETY: env access in tests, serialized by env_guard.
    unsafe {
        std::env::set_var("AUTORIP_DIR", tmp.path());
    }
    let root = tmp.path().join("staging");
    let dir = handed_off_capture(&root, "Queued_Film", true);
    let cfg = Arc::new(RwLock::new(Config {
        staging_dir: root.to_string_lossy().to_string(),
        keydb_path: Some(tmp.path().join("keydb.cfg").to_string_lossy().into_owned()),
        output_format: "mkv".into(),
        keep_iso: true,
        ..Config::default()
    }));
    let (status, reply) = post(&cfg, &format!("/api/stop/_mux?path={}", encoded(&dir)));
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["stopped"], true, "{reply}");
    assert!(card(&dir).is_some_and(|c| c.stopped));
    check_and_mux(&cfg);
    let state = || staging::read_state(&dir).unwrap().state;
    assert_eq!(state(), staging::StagingState::Ripped, "it was muxed");
    assert!(clear_mux_error(&dir.to_string_lossy()));
    check_and_mux(&cfg);
    assert_ne!(
        state(),
        staging::StagingState::Ripped,
        "Start muxed nothing"
    );
}

// `_mux` is a name for the Stop alone: every other endpoint still takes real drives only.
#[test]
fn only_the_stop_endpoint_takes_the_mux_worker() {
    let tmp = TempDir::new().unwrap();
    let cfg = Arc::new(RwLock::new(Config {
        staging_dir: tmp.path().to_string_lossy().to_string(),
        ..Config::default()
    }));
    for action in ["scan", "rip", "eject", "title", "titles", "accept-loss"] {
        let (status, _) = post(&cfg, &format!("/api/{action}/_mux"));
        assert_eq!(status, 400, "{action}");
    }
    for name in ["_mux2", "_move", "_mux/x"] {
        assert_eq!(post(&cfg, &format!("/api/stop/{name}")).0, 400, "{name}");
    }
}

// Another error's card can take the Stopped card's place for a while. Once that error is
// gone, the image is still stopped, and the card with its Start is the only way to start it.
#[test]
fn a_stopped_card_comes_back_after_another_error() {
    use crate::server::ripper::staging;
    let _env = crate::server::log::env_guard();
    let _g = crate::server::mover::TEST_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let root = TempDir::new().unwrap();
    // SAFETY: env access in tests, serialized by env_guard.
    unsafe {
        std::env::set_var("AUTORIP_DIR", root.path());
    }
    let (cfg, dir) = hand_off_with_its_own_job(root.path());
    let path = dir.to_string_lossy().to_string();
    hold_stopped(&dir);
    let state = dir.join(staging::STATE_FILE);
    let good = std::fs::read(&state).unwrap();
    for dismiss in [false, true] {
        std::fs::write(&state, b"{ not json").unwrap();
        check_and_mux(&cfg);
        assert!(card(&dir).is_some_and(|c| !c.stopped), "the other error");
        if dismiss {
            // Clearing that error is not a Start.
            assert!(!clear_mux_error(&path), "clearing an error started it");
        }
        std::fs::write(&state, &good).unwrap();
        check_and_mux(&cfg);
        assert!(card(&dir).is_some_and(|c| c.stopped), "dismiss: {dismiss}");
    }
    assert!(clear_mux_error(&path), "Start");
    assert!(card(&dir).is_none());
}

// A Start over deletes the stopped image, so nothing of its Stop may wait for the next
// capture into the same folder.
#[test]
fn a_start_over_releases_the_stopped_image() {
    use crate::server::ripper::staging;
    let _g = crate::server::mover::TEST_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("Heat");
    std::fs::create_dir_all(&dir).unwrap();
    let mut st = staging::DiscState::new(staging::StagingState::Stopped);
    staging::try_write_state(&dir, &st).unwrap();
    hold_stopped(&dir);
    st.reset_in_progress = true;
    st.disc_identity = "abc".into();
    staging::mutate_state(&dir, staging::StagingState::Stopped, |s| *s = st.clone()).unwrap();
    assert!(staging::finish_interrupted_reset(&dir).unwrap());
    assert!(card(&dir).is_none(), "the Stopped card outlived its image");
    assert!(!release_stop_hold(&dir), "the hold outlived its image");
}

// The worker itself waits after a mux that got no keys: later ticks ask no key source, until
// the keydb changes. The key put in unseen shows a tick that asked.
#[test]
fn a_worker_tick_without_keys_is_not_repeated_until_the_keydb_changes() {
    use crate::server::ripper::staging;
    let _env = crate::server::log::env_guard();
    let _g = crate::server::mover::TEST_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let tmp = TempDir::new().unwrap();
    // SAFETY: env access in tests, serialized by env_guard.
    unsafe {
        std::env::set_var("AUTORIP_DIR", tmp.path());
    }
    let root = tmp.path().join("staging");
    let dir = handed_off_capture(&root, "Keyless_Film", true);
    let keydb = tmp.path().join("keydb.cfg");
    let good = std::fs::read(&keydb).unwrap();
    // The same row for another disc, of the same length.
    let hash_end = 2 + 40;
    let mut other = good.clone();
    other[2..hash_end].fill(b'1');
    std::fs::write(&keydb, &other).unwrap();
    let cfg = Arc::new(RwLock::new(Config {
        staging_dir: root.to_string_lossy().to_string(),
        key_source: "local".into(),
        keydb_path: Some(keydb.to_string_lossy().into_owned()),
        output_format: "mkv".into(),
        keep_iso: true,
        ..Config::default()
    }));
    let state = || staging::read_state(&dir).unwrap().state;
    check_and_mux(&cfg);
    assert_eq!(state(), staging::StagingState::Ripped);
    assert!(card(&dir).is_some_and(|c| c.hint.contains("no decryption keys yet")));
    crate::server::util::swap_unseen(&keydb, &good);
    check_and_mux(&cfg);
    assert_eq!(state(), staging::StagingState::Ripped, "asked again");
    std::fs::write(&keydb, [&good[..], b"; changed\n"].concat()).unwrap();
    check_and_mux(&cfg);
    assert_ne!(state(), staging::StagingState::Ripped, "never asked again");
}
