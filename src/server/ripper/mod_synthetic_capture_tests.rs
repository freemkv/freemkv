use super::*;
use libfreemkv::test_util::FakeTransport;

#[test]
fn a_held_synthetic_disc_completes_a_whole_disc_iso_capture() {
    let _state_guard = crate::server::mover::TEST_STATE_LOCK
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let root = tempfile::tempdir().unwrap();
    let staging_root = root.path().join("staging");
    let output_root = root.path().join("output");
    std::fs::create_dir_all(&staging_root).unwrap();
    std::fs::create_dir_all(&output_root).unwrap();
    let fx = crate::ku_fixture::bd_image();
    let identity = jobs::aacs_identity(&fx.disc.aacs.as_ref().unwrap().disc_hash).unwrap();
    let job = format!("disc-{identity}");
    let device = format!("synthetic-iso-{}", std::process::id());
    let device_path = format!("/nonexistent/{device}");
    let (transport, handle) = FakeTransport::new();
    let mut drive =
        libfreemkv::Drive::from_transport(Box::new(transport.with_image(fx.img.image.clone())));
    let requests = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let keys = freemkv_engine::keys::resolve_for_rip(
        &fx.disc,
        &mut drive,
        libfreemkv::keys::KeyScope::WholeDisc,
        &crate::ku_fixture::holding(&requests, crate::ku_fixture::K1),
        None,
        None,
    )
    .unwrap();
    store_session(
        &device,
        DriveSession {
            drive,
            disc: Some(fx.scan()),
            scanned: true,
            probed: true,
            tmdb: None,
            device_path: device_path.clone(),
            key_verdict: None,
            keys: Some(keys),
            key_error: None,
            key_reads: KeyReads::default(),
        },
    );
    update_state(
        &device,
        RipState {
            device: device.clone(),
            job_id: job.clone(),
            disc_identity: identity,
            disc_present: true,
            status: "idle".into(),
            ..Default::default()
        },
    );
    let cfg = Config {
        staging_dir: staging_root.to_string_lossy().into_owned(),
        output_dir: output_root.to_string_lossy().into_owned(),
        output_format: "iso".into(),
        min_length_secs: 0,
        max_retries: 1,
        keep_iso: true,
        auto_eject: false,
        tmdb_api_key: String::new(),
        ..Default::default()
    };
    let cfg = Arc::new(RwLock::new(cfg));
    rip_disc(&cfg, &device, &device_path, false);
    let row = STATE
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .remove(&device)
        .unwrap();
    drop_session(&device);
    unregister_halt(&device);
    assert_eq!(
        row.status, "done",
        "capture failed: {} ({})",
        row.last_error, row.key_status
    );
    assert_eq!(
        requests.load(Ordering::SeqCst),
        1,
        "capture must reuse the scan's key ring"
    );
    assert_eq!(handle.live_handles(), 0);
    let job_path = staging_root.join(job);
    let map = std::fs::read_dir(&job_path)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|p| p.to_string_lossy().ends_with(".mapfile"))
        .expect("capture mapfile");
    let stats = freemkv_engine::Mapfile::load(&map).unwrap().stats();
    assert_eq!(stats.bytes_good, fx.img.image.len() as u64);
    assert_eq!(stats.bytes_unreadable, 0);
}

// One synthetic rip of the fixture disc: its card, the job's staging dir and the fake's
// open handles once the rip returned.
struct Rip {
    row: RipState,
    trace: String,
    job_path: std::path::PathBuf,
    live_handles: usize,
    cfg: Arc<RwLock<Config>>,
    device: String,
    identity: String,
    job: String,
    _root: tempfile::TempDir,
}

// Rip the fixture through `rip_disc_inner` with `tune` applied to a base config. `keyed`
// stores the scan's key ring in the session; without it the keydb is missing.
fn synthetic_rip(name: &str, keyed: bool, wipe: bool, tune: impl FnOnce(&mut Config)) -> Rip {
    synthetic_rip_on(name, keyed, wipe, |t, _| t, tune)
}

// `synthetic_rip` on a drive `shape` scripts, given the fixture it serves.
fn synthetic_rip_on(
    name: &str,
    keyed: bool,
    wipe: bool,
    shape: impl FnOnce(FakeTransport, &crate::ku_fixture::Fx) -> FakeTransport,
    tune: impl FnOnce(&mut Config),
) -> Rip {
    synthetic_rip_in(name, keyed, wipe, shape, |_, _| {}, tune)
}

// `synthetic_rip_on` with `prepare` given the job dir and fixture before the rip starts.
fn synthetic_rip_in(
    name: &str,
    keyed: bool,
    wipe: bool,
    shape: impl FnOnce(FakeTransport, &crate::ku_fixture::Fx) -> FakeTransport,
    prepare: impl FnOnce(&std::path::Path, &crate::ku_fixture::Fx),
    tune: impl FnOnce(&mut Config),
) -> Rip {
    let fx = crate::ku_fixture::bd_image();
    synthetic_rip_of(fx, name, keyed, wipe, shape, prepare, tune)
}

// `synthetic_rip_in` of the disc `fx`.
fn synthetic_rip_of(
    fx: crate::ku_fixture::Fx,
    name: &str,
    keyed: bool,
    wipe: bool,
    shape: impl FnOnce(FakeTransport, &crate::ku_fixture::Fx) -> FakeTransport,
    prepare: impl FnOnce(&std::path::Path, &crate::ku_fixture::Fx),
    tune: impl FnOnce(&mut Config),
) -> Rip {
    let root = tempfile::tempdir().unwrap();
    let staging_root = root.path().join("staging");
    let output_root = root.path().join("output");
    std::fs::create_dir_all(&staging_root).unwrap();
    std::fs::create_dir_all(&output_root).unwrap();
    let identity = jobs::aacs_identity(&fx.disc.aacs.as_ref().unwrap().disc_hash).unwrap();
    let job = format!("disc-{identity}");
    let device = format!("synthetic-{name}-{}", std::process::id());
    let device_path = format!("/nonexistent/{device}");
    let (transport, handle) = FakeTransport::new();
    let transport = shape(transport.with_image(fx.img.image.clone()), &fx);
    let drive = libfreemkv::Drive::from_transport(Box::new(transport));
    // Resolved over the image, so a scripted drive fault never reaches the key walk.
    let keys = keyed.then(|| {
        let requests = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        freemkv_engine::keys::resolve_for_rip(
            &fx.disc,
            &mut libfreemkv::test_util::MemSource::new(fx.img.image.clone()),
            libfreemkv::keys::KeyScope::WholeDisc,
            &crate::ku_fixture::holding(&requests, crate::ku_fixture::K1),
            None,
            None,
        )
        .unwrap()
    });
    store_session(
        &device,
        DriveSession {
            drive,
            disc: Some(fx.scan()),
            scanned: true,
            probed: true,
            tmdb: None,
            device_path: device_path.clone(),
            key_verdict: None,
            keys,
            key_error: None,
            key_reads: KeyReads::default(),
        },
    );
    update_state(
        &device,
        RipState {
            device: device.clone(),
            job_id: job.clone(),
            disc_identity: identity.clone(),
            disc_present: true,
            status: "idle".into(),
            ..Default::default()
        },
    );
    prepare(&staging_root.join(&job), &fx);
    let mut cfg = Config {
        staging_dir: staging_root.to_string_lossy().into_owned(),
        output_dir: output_root.to_string_lossy().into_owned(),
        output_format: "mkv".into(),
        min_length_secs: 0,
        max_retries: 0,
        keep_iso: false,
        auto_eject: false,
        tmdb_api_key: String::new(),
        key_source: "local".into(),
        keydb_path: Some(
            root.path()
                .join("no-keydb.cfg")
                .to_string_lossy()
                .into_owned(),
        ),
        ..Default::default()
    };
    tune(&mut cfg);
    let cfg = Arc::new(RwLock::new(cfg));
    let ((), trace) = super::test_trace::traced(|| {
        rip_disc_inner(&cfg, &device, &device_path, false, wipe, true)
    });
    let row = STATE
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .remove(&device)
        .unwrap();
    drop_session(&device);
    unregister_halt(&device);
    Rip {
        row,
        trace,
        job_path: staging_root.join(&job),
        live_handles: handle.live_handles(),
        cfg,
        device,
        identity,
        job,
        _root: root,
    }
}

fn files_ending(dir: &std::path::Path, suffix: &str) -> Vec<std::path::PathBuf> {
    std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| p.to_string_lossy().ends_with(suffix))
                .collect()
        })
        .unwrap_or_default()
}

// How often the rip asked the drive to eject. The rip has let go of its fake drive by then and
// the fixture's device path opens nothing, so each request logs its failure once.
fn eject_requests(rip: &Rip) -> usize {
    rip.trace.matches("eject command failed").count()
}

fn state_lock() -> std::sync::MutexGuard<'static, ()> {
    crate::server::mover::TEST_STATE_LOCK
        .lock()
        .unwrap_or_else(|p| p.into_inner())
}

#[test]
fn a_single_pass_mkv_rip_muxes_live_from_the_drive() {
    let _guard = state_lock();
    let rip = synthetic_rip("live-mkv", true, false, |_| {});
    assert_eq!(
        rip.row.status, "done",
        "live mux failed: {} ({})",
        rip.row.last_error, rip.row.key_status
    );
    assert!(
        rip.trace.contains("mux using reader: physical drive"),
        "{}",
        rip.trace
    );
    assert_eq!(rip.row.progress_pct, 100);
    assert!(!files_ending(&rip.job_path, ".mkv").is_empty());
    let st = staging::read_state(&rip.job_path).expect("hand-off state");
    assert!(
        matches!(
            st.state,
            staging::StagingState::Done
                | staging::StagingState::Review
                | staging::StagingState::Completed
        ),
        "{:?}",
        st.state
    );
    assert_eq!(st.outputs.len(), 1);
}

// The configured default output audio reaches the mux of a fresh rip: live off the drive, and
// off the staged image when the hand-off falls back to muxing inline.
#[test]
fn the_default_audio_language_reaches_a_live_and_an_inline_mux() {
    let _guard = state_lock();
    for (name, inline) in [("live-default-lang", false), ("inline-default-lang", true)] {
        let fx = crate::ku_fixture::bd_image_langs(&crate::ku_fixtures::ENG_DEU);
        REFUSE_HANDOFF.with(|r| r.set(inline));
        let rip = synthetic_rip_of(
            fx,
            name,
            true,
            false,
            |t, _| t,
            |_, _| {},
            |c| {
                c.default_audio_language = "de".into();
                c.max_retries = u8::from(inline);
            },
        );
        REFUSE_HANDOFF.with(|r| r.set(false));
        assert_eq!(rip.row.status, "done", "{name}: {}", rip.row.last_error);
        let muxed = files_ending(&rip.job_path, ".mkv");
        assert_eq!(muxed.len(), 1, "{name}: {muxed:?}");
        assert_eq!(
            crate::ku_fixtures::audio_tracks(&muxed[0]),
            crate::ku_fixtures::german_default(),
            "{name}"
        );
    }
}

#[test]
fn a_single_pass_m2ts_rip_with_auto_eject_still_completes() {
    let _guard = state_lock();
    let rip = synthetic_rip("live-m2ts", true, false, |c| {
        c.output_format = "m2ts".into();
        c.auto_eject = true;
    });
    assert_eq!(rip.row.status, "done", "{}", rip.row.last_error);
    assert_eq!(rip.live_handles, 0);
    assert_eq!(eject_requests(&rip), 1, "{}", rip.trace);
}

#[test]
fn a_multipass_mkv_rip_hands_the_image_to_the_mux_worker() {
    let _guard = state_lock();
    let rip = synthetic_rip("handoff-mkv", true, false, |c| c.max_retries = 1);
    assert_eq!(
        rip.row.status, "done",
        "hand-off failed: {} ({})",
        rip.row.last_error, rip.row.key_status
    );
    let marker = crate::server::muxer::read_marker(&rip.job_path).expect(".ripped marker");
    assert_eq!(marker.max_retries, 1);
    assert!(marker.iso_path.ends_with(".iso"), "{}", marker.iso_path);
    assert!(std::path::Path::new(&marker.iso_path).exists());
    assert_eq!(eject_requests(&rip), 0, "Auto eject is off");
}

#[test]
fn a_multipass_rip_keeping_its_iso_with_auto_eject_hands_off_and_ejects() {
    let _guard = state_lock();
    let rip = synthetic_rip("handoff-eject", true, false, |c| {
        c.max_retries = 1;
        c.keep_iso = true;
        c.auto_eject = true;
    });
    assert_eq!(rip.row.status, "done", "{}", rip.row.last_error);
    assert!(crate::server::muxer::read_marker(&rip.job_path).is_ok());
    assert_eq!(rip.live_handles, 0);
    assert_eq!(eject_requests(&rip), 1, "{}", rip.trace);
}

#[test]
fn an_iso_rip_with_wipe_and_auto_eject_completes() {
    let _guard = state_lock();
    let rip = synthetic_rip("iso-wipe", true, true, |c| {
        c.output_format = "iso".into();
        c.max_retries = 1;
        c.keep_iso = true;
        c.auto_eject = true;
    });
    assert_eq!(rip.row.status, "done", "{}", rip.row.last_error);
    assert!(!files_ending(&rip.job_path, ".iso").is_empty());
    assert_eq!(eject_requests(&rip), 1, "{}", rip.trace);
}

#[test]
fn a_keyless_disc_is_not_ripped_without_capture_without_keys() {
    let _guard = state_lock();
    let rip = synthetic_rip("keyless-refuse", false, false, |c| {
        c.capture_without_keys = false;
    });
    assert_eq!(rip.row.status, "error");
    assert!(!rip.row.last_error.is_empty());
    assert!(files_ending(&rip.job_path, ".mkv").is_empty());
}

#[test]
fn a_keyless_single_pass_rip_cannot_mux() {
    let _guard = state_lock();
    let rip = synthetic_rip("keyless-live", false, false, |c| {
        c.capture_without_keys = true;
    });
    assert_eq!(rip.row.status, "error");
    assert!(
        rip.row.last_error.contains("Cannot mux without keys"),
        "{}",
        rip.row.last_error
    );
}

#[test]
fn a_keyless_multipass_rip_captures_the_image_for_a_deferred_mux() {
    let _guard = state_lock();
    let rip = synthetic_rip("keyless-capture", false, false, |c| {
        c.capture_without_keys = true;
        c.max_retries = 1;
    });
    assert_eq!(rip.row.status, "done", "{}", rip.row.last_error);
    let st = staging::read_state(&rip.job_path).expect("hand-off state");
    assert_eq!(st.state, staging::StagingState::Ripped);
    assert_eq!(
        files_ending(&rip.job_path, ".iso"),
        [std::path::PathBuf::from(&st.iso_path)]
    );
    let map = freemkv_engine::Mapfile::load(std::path::Path::new(&st.mapfile_path)).unwrap();
    let stats = map.stats();
    assert!(stats.bytes_good > 0);
    assert_eq!(stats.bytes_unreadable, 0);

    // The key arrives later: the mux worker makes the title from the image alone.
    let fx = crate::ku_fixture::bd_image();
    let hash = libfreemkv::hex::strip_hex_prefix(&fx.disc.aacs.as_ref().unwrap().disc_hash);
    let key: String = (crate::ku_fixture::K1.iter())
        .map(|b| format!("{b:02x}"))
        .collect();
    let keydb = rip.job_path.parent().unwrap().join("keydb.cfg");
    std::fs::write(&keydb, format!("0x{hash} = ISO | U | 1-0x{key}\n")).unwrap();
    rip.cfg.write().unwrap().keydb_path = Some(keydb.to_string_lossy().into_owned());
    let marker = crate::server::muxer::read_marker(&rip.job_path).unwrap();
    let (muxed, trace) = super::test_trace::traced(|| {
        resume::remux_from_ripped_marker(&rip.cfg, &rip.job_path, &marker)
    });
    assert!(muxed.success, "{:?}\n{trace}", muxed.failure_reason);
    assert_eq!(files_ending(&rip.job_path, ".mkv").len(), 1);
}

// An ISO output is decrypted as it is copied: without keys it is refused before the first read.
#[test]
fn a_keyless_iso_rip_is_refused_with_its_reason() {
    let _guard = state_lock();
    let rip = synthetic_rip("keyless-iso", false, false, |c| {
        c.capture_without_keys = true;
        c.output_format = "iso".into();
        c.max_retries = 1;
    });
    assert_eq!(rip.row.status, "error");
    assert!(
        rip.row
            .last_error
            .contains("An ISO output cannot be captured"),
        "{}",
        rip.row.last_error
    );
    assert!(files_ending(&rip.job_path, ".iso").is_empty());
}

#[test]
fn a_keyless_online_rip_with_no_key_service_set_is_refused() {
    let _guard = state_lock();
    let rip = synthetic_rip("keyless-online", false, false, |c| {
        c.key_source = "online".into();
        c.keyserver_url = String::new();
    });
    assert_eq!(rip.row.status, "error");
    assert!(!rip.row.last_error.is_empty());
}

// Sectors of the feature's clip that never read: a multipass MKV rip with no loss
// tolerance aborts on them and records a resumable loss abort.
#[test]
fn a_multipass_rip_that_loses_feature_sectors_aborts_on_the_loss() {
    let _guard = state_lock();
    let started = std::time::Instant::now();
    let rip = synthetic_rip_on(
        "loss-abort",
        true,
        false,
        |t, fx| {
            let (start, sectors) = fx.img.files[3];
            let bad = start + sectors / 2;
            t.rule(
                move |cdb| {
                    if cdb[0] != 0x28 {
                        return false;
                    }
                    let lba = u32::from_be_bytes([cdb[2], cdb[3], cdb[4], cdb[5]]);
                    let len = u32::from(u16::from_be_bytes([cdb[7], cdb[8]]));
                    lba <= bad && bad < lba + len.max(1)
                },
                libfreemkv::test_util::FakeMode::Sense {
                    sense: libfreemkv::scsi::ScsiSense {
                        sense_key: 3,
                        asc: 0x11,
                        ascq: 0,
                    },
                    progress: None,
                },
            )
            .rule(|cdb| cdb[0] == 0x1B, libfreemkv::test_util::FakeMode::Fault)
        },
        |c| {
            c.max_retries = 1;
            c.abort_on_lost_secs = 0;
        },
    );
    assert_eq!(
        rip.row.status,
        "error",
        "{} ({:?})",
        rip.row.last_error,
        started.elapsed()
    );
    assert!(rip.row.loss_aborted, "{}", rip.row.last_error);
    let st = staging::read_state(&rip.job_path).expect("loss-abort state");
    assert_eq!(st.state, staging::StagingState::AbortedLoss);
    assert!(!files_ending(&rip.job_path, ".iso").is_empty());
}

// A drive whose every read dies on the bus, and that cannot be found again: the sweep
// gives up with an error card instead of a capture.
#[test]
fn a_sweep_whose_drive_faults_and_cannot_be_found_again_fails() {
    let _guard = state_lock();
    let rip = synthetic_rip_on(
        "transport-fault",
        true,
        false,
        |t, _| t.rule(|cdb| cdb[0] == 0x28, libfreemkv::test_util::FakeMode::Fault),
        |c| {
            c.max_retries = 1;
            c.transport_recovery_delay_secs = 0;
        },
    );
    assert_eq!(rip.row.status, "error", "{}", rip.row.last_error);
    assert!(!rip.row.last_error.is_empty());
    assert!(files_ending(&rip.job_path, ".mkv").is_empty());
}

// `t` losing its bus on every read of a sector in the middle of the fixture's clip.
fn lost_mid_feature(t: FakeTransport, fx: &crate::ku_fixture::Fx) -> FakeTransport {
    let (start, sectors) = fx.img.files[3];
    let bad = start + sectors / 2;
    t.rule(
        move |cdb| {
            if cdb[0] != 0x28 {
                return false;
            }
            let lba = u32::from_be_bytes([cdb[2], cdb[3], cdb[4], cdb[5]]);
            let len = u32::from(u16::from_be_bytes([cdb[7], cdb[8]]));
            lba <= bad && bad < lba + len.max(1)
        },
        libfreemkv::test_util::FakeMode::Fault,
    )
}

// The same for a drive whose firmware was unlocked: only while the unlock holds does the drive
// remove the bus encryption itself, and one back from a USB reset may have lost it. And the
// path it came back at may by then be another drive's, with another disc.
#[test]
fn a_drive_back_without_its_firmware_unlock_or_its_disc_is_not_read_on() {
    let _guard = state_lock();
    for (name, unlocked_again, same_disc) in [
        ("firmware-back", true, true),
        ("firmware-gone", false, true),
        ("firmware-other-disc", true, false),
    ] {
        let device = format!("synthetic-{name}-{}", std::process::id());
        let rip = synthetic_rip_in(
            name,
            true,
            false,
            |t, _| t,
            |_, fx| {
                let serving = |image| FakeTransport::new().0.with_image(image);
                let first = lost_mid_feature(serving(fx.img.image.clone()), fx);
                let (mut first, _) = crate::ku_fixture::held_drive(first, true);
                first.init().unwrap();
                let image = match same_disc {
                    true => fx.img.image.clone(),
                    false => crate::ku_fixture::other_bd_image(),
                };
                let (back, _) = crate::ku_fixture::held_drive(serving(image), unlocked_again);
                SCAN_DRIVE.with(|slot| *slot.borrow_mut() = Some(back));
                super::session::REDISCOVERED
                    .with(|slot| *slot.borrow_mut() = Some("/nonexistent/back-again".into()));
                let mut session = take_session(&device).unwrap();
                session.drive = first;
                let disc = session.disc.as_mut().unwrap();
                disc.aacs.as_mut().unwrap().bus_encryption = true;
                let route = disc.bus_route(&session.drive);
                assert_eq!(route, Some(libfreemkv::BusRoute::Firmware("freemkv")));
                store_session(&device, session);
            },
            |c| {
                c.max_retries = 1;
                c.transport_recovery_delay_secs = 0;
            },
        );
        SCAN_DRIVE.with(|slot| slot.borrow_mut().take());
        if unlocked_again && same_disc {
            assert_eq!(rip.row.status, "done", "{name}: {}", rip.row.last_error);
            assert!(rip.trace.contains("resuming from mapfile"), "{}", rip.trace);
            continue;
        }
        assert_eq!(rip.row.status, "error", "{name}: {}", rip.trace);
        let maps = files_ending(&rip.job_path, ".mapfile");
        assert_eq!(maps.len(), 1, "{name}: what was read stays resumable");
        let stats = freemkv_engine::Mapfile::load(&maps[0]).unwrap().stats();
        assert!(stats.bytes_good > 0 && stats.bytes_pending > 0, "{stats:?}");
        assert!(
            rip.trace
                .contains("press Resume to go on from what was read"),
            "{}",
            rip.trace
        );
    }
}

// A drive lost mid-sweep comes back as a new one, on which the disc was never scanned. Where the
// first one read through the AACS host key, only a scan makes the new one remove the bus
// encryption: this one has no host certificate to do it with, so nothing more is read from it.
#[test]
fn a_drive_back_after_a_fault_goes_on_only_if_it_reads_the_disc_as_the_first_did() {
    let _guard = state_lock();
    for (name, host_key) in [("back-plain", false), ("back-host-key", true)] {
        let device = format!("synthetic-{name}-{}", std::process::id());
        let rip = synthetic_rip_in(
            name,
            true,
            false,
            lost_mid_feature,
            |_, fx| {
                let (fresh, _) = FakeTransport::new();
                let fresh = fresh.with_image(fx.img.image.clone());
                SCAN_DRIVE.with(|slot| {
                    *slot.borrow_mut() = Some(libfreemkv::Drive::from_transport(Box::new(fresh)))
                });
                super::session::REDISCOVERED
                    .with(|slot| *slot.borrow_mut() = Some("/nonexistent/back-again".into()));
                if host_key {
                    // What a scan through the host certificate records of a bus-encrypted disc.
                    let mut session = take_session(&device).unwrap();
                    let disc = session.disc.as_mut().unwrap();
                    let aacs = disc.aacs.as_mut().unwrap();
                    aacs.bus_encryption = true;
                    aacs.volume_id = crate::ku_fixture::VID;
                    let route = disc.bus_route(&session.drive);
                    assert_eq!(route, Some(libfreemkv::BusRoute::HostCert));
                    store_session(&device, session);
                }
            },
            |c| {
                c.max_retries = 1;
                c.transport_recovery_delay_secs = 0;
            },
        );
        SCAN_DRIVE.with(|slot| slot.borrow_mut().take());
        let maps = files_ending(&rip.job_path, ".mapfile");
        assert_eq!(maps.len(), 1, "{name}: what was read stays resumable");
        let stats = freemkv_engine::Mapfile::load(&maps[0]).unwrap().stats();
        assert!(stats.bytes_good > 0, "{name}");
        if host_key {
            assert_eq!(rip.row.status, "error", "{name}: {}", rip.trace);
            assert!(stats.bytes_pending > 0, "{name}: {stats:?}");
            assert!(
                rip.trace
                    .contains("press Resume to go on from what was read"),
                "{}",
                rip.trace
            );
        } else {
            assert_eq!(rip.row.status, "done", "{name}: {}", rip.row.last_error);
            assert!(rip.trace.contains("resuming from mapfile"), "{}", rip.trace);
        }
    }
}

// A hand-off to the mux worker that does not land falls back to muxing the staged image
// inline, for a one-title plan.
#[test]
fn a_refused_hand_off_muxes_the_staged_image_inline() {
    let _guard = state_lock();
    REFUSE_HANDOFF.with(|r| r.set(true));
    let rip = synthetic_rip("inline-mux", true, false, |c| {
        c.max_retries = 1;
        c.keep_iso = true;
    });
    REFUSE_HANDOFF.with(|r| r.set(false));
    assert_eq!(
        rip.row.status, "done",
        "inline mux failed: {} ({})",
        rip.row.last_error, rip.row.key_status
    );
    assert_eq!(rip.row.progress_pct, 100);
    assert!(!files_ending(&rip.job_path, ".mkv").is_empty());
    assert!(!files_ending(&rip.job_path, ".iso").is_empty(), "keep_iso");
}

#[test]
fn a_refused_hand_off_without_keep_iso_prunes_the_image_after_the_inline_mux() {
    let _guard = state_lock();
    REFUSE_HANDOFF.with(|r| r.set(true));
    let rip = synthetic_rip("inline-prune", true, false, |c| {
        c.max_retries = 1;
        c.auto_eject = true;
    });
    REFUSE_HANDOFF.with(|r| r.set(false));
    assert_eq!(rip.row.status, "done", "{}", rip.row.last_error);
    assert!(!files_ending(&rip.job_path, ".mkv").is_empty());
    for gone in [".iso", ".mapfile", ".pruning"] {
        assert_eq!(
            files_ending(&rip.job_path, gone),
            Vec::<std::path::PathBuf>::new()
        );
    }
    assert_eq!(eject_requests(&rip), 1, "{}", rip.trace);
}

// A live single-pass mux whose drive dies mid-feature never reports a clean finish.
#[test]
fn a_live_mux_whose_drive_dies_mid_feature_is_not_a_clean_finish() {
    let _guard = state_lock();
    let rip = synthetic_rip_on(
        "live-fault",
        true,
        false,
        |t, fx| {
            let (start, sectors) = fx.img.files[3];
            let bad = start + sectors / 2;
            t.rule(
                move |cdb| {
                    let len = match cdb[0] {
                        0x28 => u32::from(u16::from_be_bytes([cdb[7], cdb[8]])),
                        0xA8 => u32::from_be_bytes([cdb[6], cdb[7], cdb[8], cdb[9]]),
                        _ => return false,
                    };
                    let lba = u32::from_be_bytes([cdb[2], cdb[3], cdb[4], cdb[5]]);
                    lba + len.max(1) > bad
                },
                libfreemkv::test_util::FakeMode::Fault,
            )
        },
        |c| c.on_read_error = "stop".into(),
    );
    // `error` when the output had opened, `failed` when no frame came before the fault.
    assert!(
        matches!(rip.row.status.as_str(), "error" | "failed"),
        "a fault mid-feature read as {:?}",
        rip.row.status
    );
    assert!(!rip.row.last_error.is_empty());
    assert_not_handed_off(&rip);
}

// Nothing of `rip` is the mover's to file or Review's to confirm.
fn assert_not_handed_off(rip: &Rip) {
    use super::staging::StagingState::{Completed, Done, Review};
    let state = staging::read_state(&rip.job_path)
        .expect("a job state")
        .state;
    assert!(!matches!(state, Done | Review | Completed), "{state:?}");
}

// The same dead sector skipped with no loss tolerance: what the mux zeroes is feature lost
// (at 512 bytes a second, 4 s a sector), so the rip is held as a loss abort, not delivered.
#[test]
fn a_live_mux_that_skips_a_dead_sector_with_no_tolerance_is_not_clean() {
    let _guard = state_lock();
    let rip = synthetic_rip_on(
        "live-skip",
        true,
        false,
        |t, fx| {
            let (start, sectors) = fx.img.files[3];
            let bad = start + sectors / 2;
            t.rule(
                move |cdb| {
                    let len = match cdb[0] {
                        0x28 => u32::from(u16::from_be_bytes([cdb[7], cdb[8]])),
                        0xA8 => u32::from_be_bytes([cdb[6], cdb[7], cdb[8], cdb[9]]),
                        _ => return false,
                    };
                    let lba = u32::from_be_bytes([cdb[2], cdb[3], cdb[4], cdb[5]]);
                    lba <= bad && bad < lba + len.max(1)
                },
                libfreemkv::test_util::FakeMode::Sense {
                    sense: libfreemkv::scsi::ScsiSense {
                        sense_key: 3,
                        asc: 0x11,
                        ascq: 0,
                    },
                    progress: None,
                },
            )
        },
        |c| {
            c.on_read_error = "skip".into();
            c.abort_on_lost_secs = 0;
        },
    );
    assert_eq!(rip.row.status, "error", "{}", rip.row.last_error);
    assert!(rip.row.loss_aborted, "{}", rip.row.last_error);
    assert_not_handed_off(&rip);
    let st = staging::read_state(&rip.job_path).unwrap();
    assert_eq!(st.state, staging::StagingState::AbortedLoss);
}

// Rip `rip`'s disc again on a clean drive, resuming its sweep when `resume_sweep`.
fn rerip(rip: &Rip, resume_sweep: bool) -> RipState {
    let fx = crate::ku_fixture::bd_image();
    let (transport, _handle) = FakeTransport::new();
    let drive =
        libfreemkv::Drive::from_transport(Box::new(transport.with_image(fx.img.image.clone())));
    let keys = freemkv_engine::keys::resolve_for_rip(
        &fx.disc,
        &mut libfreemkv::test_util::MemSource::new(fx.img.image.clone()),
        libfreemkv::keys::KeyScope::WholeDisc,
        &crate::ku_fixture::holding(
            &Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            crate::ku_fixture::K1,
        ),
        None,
        None,
    )
    .unwrap();
    let device_path = format!("/nonexistent/{}", rip.device);
    store_session(
        &rip.device,
        DriveSession {
            drive,
            disc: Some(fx.scan()),
            scanned: true,
            probed: true,
            tmdb: None,
            device_path: device_path.clone(),
            key_verdict: None,
            keys: Some(keys),
            key_error: None,
            key_reads: KeyReads::default(),
        },
    );
    update_state(
        &rip.device,
        RipState {
            device: rip.device.clone(),
            job_id: rip.job.clone(),
            disc_identity: rip.identity.clone(),
            disc_present: true,
            status: "idle".into(),
            ..Default::default()
        },
    );
    super::test_trace::traced(|| {
        rip_disc_inner(
            &rip.cfg,
            &rip.device,
            &device_path,
            resume_sweep,
            false,
            true,
        )
    });
    let row = STATE
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .remove(&rip.device)
        .unwrap();
    drop_session(&rip.device);
    unregister_halt(&rip.device);
    row
}

#[test]
fn a_single_pass_iso_rip_is_refused_for_multi_pass() {
    let _guard = state_lock();
    let rip = synthetic_rip("iso-single", true, false, |c| {
        c.output_format = "iso".into();
        c.max_retries = 0;
    });
    assert_eq!(rip.row.status, "error");
    assert!(
        rip.row.last_error.contains("multi-pass"),
        "{}",
        rip.row.last_error
    );
}

// A loss-aborted capture resumed on a drive that now reads every sector finishes.
#[test]
fn a_loss_aborted_capture_resumes_its_sweep_and_hands_off() {
    let _guard = state_lock();
    let rip = synthetic_rip_on(
        "loss-resume",
        true,
        false,
        |t, fx| {
            let (start, sectors) = fx.img.files[3];
            let bad = start + sectors / 2;
            t.rule(
                move |cdb| {
                    if cdb[0] != 0x28 {
                        return false;
                    }
                    let lba = u32::from_be_bytes([cdb[2], cdb[3], cdb[4], cdb[5]]);
                    let len = u32::from(u16::from_be_bytes([cdb[7], cdb[8]]));
                    lba <= bad && bad < lba + len.max(1)
                },
                libfreemkv::test_util::FakeMode::Sense {
                    sense: libfreemkv::scsi::ScsiSense {
                        sense_key: 3,
                        asc: 0x11,
                        ascq: 0,
                    },
                    progress: None,
                },
            )
            .rule(|cdb| cdb[0] == 0x1B, libfreemkv::test_util::FakeMode::Fault)
        },
        |c| {
            c.max_retries = 1;
            c.abort_on_lost_secs = 0;
        },
    );
    assert!(rip.row.loss_aborted, "{}", rip.row.last_error);
    let fx = crate::ku_fixture::bd_image();
    let (start, sectors) = fx.img.files[3];
    let clip = start as usize * 2048..(start + sectors) as usize * 2048;
    // The staged image's copy of the clip, and the bytes its map still calls unreadable.
    let captured = || {
        let one = |suffix| {
            let mut found = files_ending(&rip.job_path, suffix);
            assert_eq!(found.len(), 1, "{suffix}: {found:?}");
            found.remove(0)
        };
        let image = std::fs::read(one(".iso")).unwrap();
        let map = freemkv_engine::Mapfile::load(&one(".mapfile")).unwrap();
        (image[clip.clone()].to_vec(), map.stats().bytes_unreadable)
    };
    let (held, unreadable) = captured();
    assert!(unreadable > 0 && held != fx.img.image[clip.clone()]);

    let row = rerip(&rip, true);
    assert_eq!(row.status, "done", "{}", row.last_error);
    assert!(!row.loss_aborted);
    let (recovered, unreadable) = captured();
    assert_eq!(unreadable, 0);
    assert!(recovered == fx.img.image[clip.clone()], "the lost sectors");
    let marker = crate::server::muxer::read_marker(&rip.job_path).expect("a hand-off");
    assert!(std::path::Path::new(&marker.iso_path).exists());
}

// The live mux's output name taken by a directory: the stale-output sweep cannot clear
// it and the mux cannot open it, so the rip ends in an error, not a delivery.
#[test]
fn a_live_mux_whose_output_name_is_taken_does_not_deliver() {
    let _guard = state_lock();
    let rip = synthetic_rip_in(
        "live-taken",
        true,
        false,
        |t, _| t,
        |job, fx| {
            std::fs::create_dir_all(job).unwrap();
            for name in [fx.disc.meta_title.clone(), Some(fx.disc.volume_id.clone())]
                .into_iter()
                .flatten()
            {
                std::fs::create_dir_all(job.join(staged_output_name(&name, "mkv"))).unwrap();
            }
        },
        |_| {},
    );
    assert_ne!(rip.row.status, "done", "{}", rip.row.last_error);
    assert_ne!(rip.row.status, "ripping");
}

// A key-service failure is what a keyless capture reports, with its code: a token that
// cannot be sent (E7036, refused before any network use) is not "no keys were found".
#[test]
fn a_keyless_capture_names_the_key_service_failure() {
    let _guard = state_lock();
    let rip = synthetic_rip("keyless-token", false, false, |c| {
        c.capture_without_keys = true;
        c.key_source = "online".into();
        c.keyserver_url = "https://localhost:9/decode".into();
        c.keyserver_secret = "bad token".into();
    });
    assert_eq!(rip.row.status, "error");
    let err = &rip.row.last_error;
    assert!(
        err.contains("E7036") && !err.contains("no keys were found"),
        "{err}"
    );
}

// Online mode with an address no request can go to: a keyless capture names the address, as
// the resume of a staged image does, not a missing key (E7022), and prints it nowhere.
#[test]
fn a_keyless_capture_names_an_unusable_key_service_address() {
    let _guard = state_lock();
    for (tag, url) in [
        ("empty", ""),
        ("http", "http://keys.example.org/decode"),
        ("no-host", "https://"),
    ] {
        let rip = synthetic_rip(&format!("keyless-url-{tag}"), false, false, |c| {
            c.capture_without_keys = true;
            c.key_source = "online".into();
            c.keyserver_url = url.into();
        });
        assert_eq!(rip.row.status, "error");
        let err = &rip.row.last_error;
        assert!(
            err.contains("never contacted") && !err.contains("E7022"),
            "{tag}: {err}"
        );
        let log = crate::server::log::get_device_log(&rip.device, 200).join("\n");
        assert!(log.contains("never contacted"), "{tag}: {log}");
        for text in [err, &log, &rip.trace] {
            assert!(!text.contains("keys.example.org"), "{tag}: {text}");
        }
    }
}

// "Local only" says nothing of the key service, whatever address is saved.
#[test]
fn a_keyless_local_capture_never_mentions_the_key_service() {
    let _guard = state_lock();
    let rip = synthetic_rip("keyless-local-url", false, false, |c| {
        c.capture_without_keys = true;
        c.key_source = "local".into();
        c.keyserver_url = "http://keys.example.org/decode".into();
    });
    let err = &rip.row.last_error;
    assert_eq!(rip.row.status, "error", "{err}");
    assert!(!err.contains("key service"), "{err}");
}
