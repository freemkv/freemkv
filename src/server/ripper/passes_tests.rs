use super::*;
use freemkv_engine::Sink;

#[test]
fn recovery_milestones_publish_pass_state_damage_and_actionable_logs() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("capture.mapfile");
    let fx = crate::ku_fixture::bd_image();
    let device = format!("recovery-milestones-{}", std::process::id());
    let ctx = PassContext {
        card: state::Card {
            device: device.clone(),
            disc_name: "Synthetic capture".into(),
            disc_format: "BD".into(),
            ..Default::default()
        },
        bytes_total_disc: fx.img.image.len() as u64,
        bytes_sweep: fx.img.image.len() as u64,
        batch: 32,
        max_retries: 2,
    };
    let map = freemkv_engine::Mapfile::create(&path, ctx.bytes_total_disc, "test").unwrap();
    let halt = Arc::new(AtomicBool::new(false));
    let sink = ServerPassSink::new(
        &ctx,
        &fx.disc.titles[0],
        2048.0,
        3,
        true,
        &path,
        halt.clone(),
    );
    let io_error = std::io::Error::other("synthetic map unavailable");
    for event in [
        RecoveryEvent::PassStart {
            pass: 1,
            good: 0,
            pending: ctx.bytes_total_disc,
            unreadable: 0,
        },
        RecoveryEvent::PassDone {
            pass: 1,
            good: 2048,
            pending: 2048,
            unreadable: 0,
            recovered: 0,
            halted: false,
            wedged: false,
        },
        RecoveryEvent::PatchesStart {
            max: 2,
            pending: 2048,
        },
        RecoveryEvent::PassStart {
            pass: 2,
            good: 2048,
            pending: 2048,
            unreadable: 0,
        },
        RecoveryEvent::PassDone {
            pass: 2,
            good: 2048,
            pending: 2048,
            unreadable: 0,
            recovered: 0,
            halted: false,
            wedged: true,
        },
        RecoveryEvent::PassDone {
            pass: 3,
            good: 2048,
            pending: 2048,
            unreadable: 0,
            recovered: 0,
            halted: true,
            wedged: false,
        },
        RecoveryEvent::Stopped { pass: 3 },
        RecoveryEvent::MapUnreadable {
            pass: 2,
            error: &io_error,
        },
        RecoveryEvent::Converged { pass: 3 },
        RecoveryEvent::NoProgress {
            pass: 3,
            recovered: 0,
        },
        RecoveryEvent::Promoted {
            map: &map,
            intact: true,
        },
        RecoveryEvent::LossUnmeasured { error: &io_error },
    ] {
        sink.event(&freemkv_engine::Event::Recovery(&event));
    }
    let row = state::STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&device)
        .unwrap();
    assert_eq!(row.pass, 2);
    assert_eq!(row.total_passes, 3);
    assert_eq!(row.errors, 0);
    assert!(
        sink.lost.load(Ordering::Relaxed),
        "pass 2 ended wedged: the next one may have to scan first"
    );
    assert!(!sink.should_cancel());
    halt.store(true, Ordering::Relaxed);
    assert!(sink.should_cancel());
    let log = crate::server::log::get_device_log(&device, 100).join("\n");
    for text in [
        "disc → ISO",
        "retrying bad ranges",
        "DRIVE WEDGED",
        "(halt)",
        "100% recovered",
        "STRATEGY_FAILURE",
        "forcing abort",
    ] {
        assert!(log.contains(text), "missing {text}: {log}");
    }
    crate::server::log::forget_device(&device);
}

// Loss in a title whose place on the disc is unknown has no time: never "0 in the movie".
#[test]
fn a_promoted_loss_that_cannot_be_timed_is_not_zero() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("capture.mapfile");
    let device = format!("promoted-untimed-{}", std::process::id());
    let ctx = PassContext {
        card: state::Card {
            device: device.clone(),
            ..Default::default()
        },
        bytes_total_disc: 1 << 20,
        bytes_sweep: 1 << 20,
        batch: 32,
        max_retries: 2,
    };
    let mut map = freemkv_engine::Mapfile::create(&path, 1 << 20, "test").unwrap();
    map.record(0, 4096, freemkv_engine::SectorStatus::Unreadable)
        .unwrap();
    let title = libfreemkv::DiscTitle::empty();
    let halt = Arc::new(AtomicBool::new(false));
    let sink = ServerPassSink::new(&ctx, &title, 2048.0, 3, true, &path, halt);
    sink.promoted(&map, true);
    let row = state::STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&device)
        .unwrap();
    assert_eq!(row.errors, 2);
    assert!(row.main_lost_ms.is_nan(), "{}", row.main_lost_ms);
    crate::server::log::forget_device(&device);
}

fn sense(sense_key: u8, asc: u8) -> Option<libfreemkv::scsi::ScsiSense> {
    Some(libfreemkv::scsi::ScsiSense {
        sense_key,
        asc,
        ascq: 0,
    })
}

#[test]
fn a_failed_patch_pass_logs_its_category_and_the_action_it_calls_for() {
    let device = format!("patch-failure-{}", std::process::id());
    let halt = AtomicBool::new(false);
    let cases: Vec<(libfreemkv::Error, &str)> = vec![
        (
            libfreemkv::Error::ScsiError {
                opcode: 0x28,
                status: libfreemkv::scsi::SCSI_STATUS_TRANSPORT_FAILURE,
                sense: None,
            },
            "USB bridge crashed",
        ),
        (
            libfreemkv::Error::DiscRead {
                sector: 7,
                status: Some(2),
                sense: sense(4, 0x08),
            },
            "drive may be failing",
        ),
        (
            libfreemkv::Error::ScsiError {
                opcode: 0x28,
                status: 2,
                sense: sense(5, 0x20),
            },
            "firmware wedged",
        ),
        (
            libfreemkv::Error::DeviceNotFound {
                path: "/dev/sg9".into(),
            },
            "DEVICE_ERROR",
        ),
        (
            libfreemkv::Error::IoError {
                source: std::io::Error::other("bus reset"),
            },
            "ERROR_CODE_5",
        ),
    ];
    for (pass, (error, expect)) in cases.iter().enumerate() {
        log_patch_failure(&device, &halt, pass as u32 + 2, error);
        let log = crate::server::log::get_device_log(&device, 200).join("\n");
        assert!(log.contains(expect), "missing {expect}: {log}");
    }
    let log = crate::server::log::get_device_log(&device, 200).join("\n");
    assert!(log.contains("STRATEGY_FAILURE: patch_recovery"), "{log}");
    assert!(log.contains("DISC_READ_ERROR"), "{log}");
    halt.store(true, Ordering::Relaxed);
    log_patch_failure(
        &device,
        &halt,
        9,
        &libfreemkv::Error::ScsiError {
            opcode: 0x28,
            status: 2,
            sense: sense(3, 0x11),
        },
    );
    let log = crate::server::log::get_device_log(&device, 200).join("\n");
    assert!(log.contains("PASS 9 CANCELLED: user halt"), "{log}");
    assert!(log.contains("sense_key=03 ASC=11"), "{log}");
    crate::server::log::forget_device(&device);
}

fn session_on(transport: libfreemkv::test_util::FakeTransport, path: &str) -> DriveSession {
    DriveSession {
        drive: libfreemkv::Drive::from_transport(Box::new(transport)),
        disc: None,
        scanned: true,
        probed: true,
        tmdb: None,
        device_path: path.into(),
        key_verdict: None,
        keys: None,
        key_error: None,
        key_reads: Default::default(),
    }
}

// The host over `session`, whose drive the rip scanned `disc` on. `lost` is the sink's.
fn host_on<'a>(
    device: &'a str,
    session: &'a mut DriveSession,
    disc: &'a libfreemkv::Disc,
    lost: &Arc<AtomicBool>,
) -> ServerPassHost<'a> {
    let opts = &libfreemkv::ScanOptions::default;
    let setup = DriveSetup::of(disc, &session.drive, opts, lost.clone());
    ServerPassHost {
        device,
        device_path: "/nonexistent/first-path",
        session,
        halt: Arc::new(AtomicBool::new(false)),
        user_halt: Arc::new(AtomicBool::new(false)),
        delay_secs: 0,
        attempt: 0,
        gave_up: false,
        halted: false,
        setup,
    }
}

fn never_lost() -> Arc<AtomicBool> {
    Arc::new(AtomicBool::new(false))
}

#[test]
fn a_transport_fault_whose_drive_cannot_be_found_again_gives_up() {
    use freemkv_engine::PassHost;
    for stopped in [false, true] {
        let device = format!("transport-recover-{stopped}-{}", std::process::id());
        let path = "/nonexistent/recover-drive";
        let (t, _fake) = libfreemkv::test_util::FakeTransport::new();
        let mut session = session_on(t, path);
        let disc = crate::ku_fixture::bd_image().scan();
        let mut host = host_on(&device, &mut session, &disc, &never_lost());
        host.halt = Arc::new(AtomicBool::new(stopped));
        let fault = libfreemkv::Error::ScsiError {
            opcode: 0x28,
            status: libfreemkv::scsi::SCSI_STATUS_TRANSPORT_FAILURE,
            sense: None,
        };
        assert!(!host.recover_transport(3, &fault));
        assert_eq!(host.attempt, 3);
        assert_eq!((host.halted, host.gave_up), (stopped, !stopped));
        let log = crate::server::log::get_device_log(&device, 100).join("\n");
        let expect = if stopped {
            "cancelled (halt)"
        } else {
            "could not re-discover drive"
        };
        assert!(log.contains(expect), "{log}");
        crate::server::log::forget_device(&device);
    }
}

#[test]
fn a_spin_cycle_that_fails_before_a_patch_pass_settles_instead() {
    use freemkv_engine::PassHost;
    let device = format!("spin-cycle-{}", std::process::id());
    let path = "/nonexistent/spin-drive";
    let (t, _fake) = libfreemkv::test_util::FakeTransport::new();
    let t = t.rule(|cdb| cdb[0] == 0x1B, libfreemkv::test_util::FakeMode::Fault);
    let mut session = session_on(t, path);
    let disc = crate::ku_fixture::bd_image().scan();
    let mut host = host_on(&device, &mut session, &disc, &never_lost());
    host.user_halt = Arc::new(AtomicBool::new(true));
    let started = std::time::Instant::now();
    host.before_patch(2);
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    let log = crate::server::log::get_device_log(&device, 100).join("\n");
    assert!(log.contains("spin-cycle before pass 2 failed"), "{log}");
    crate::server::log::forget_device(&device);
}

// The drive comes back at a new path after a bridge crash: the host re-opens it there.
#[test]
fn a_transport_fault_whose_drive_returns_reopens_it_and_continues() {
    use freemkv_engine::PassHost;
    for ready in [true, false] {
        let device = format!("transport-return-{ready}-{}", std::process::id());
        let path = "/nonexistent/recover-old";
        let (t, _fake) = libfreemkv::test_util::FakeTransport::new();
        let mut session = session_on(t, path);
        let (fresh, fresh_fake) = libfreemkv::test_util::FakeTransport::new();
        let fresh = if ready {
            fresh
        } else {
            fresh.rule(|cdb| cdb[0] == 0x00, libfreemkv::test_util::FakeMode::Fault)
        };
        super::super::session::REDISCOVERED
            .with(|slot| *slot.borrow_mut() = Some("/nonexistent/recover-new".into()));
        super::super::SCAN_DRIVE.with(|slot| {
            *slot.borrow_mut() = Some(libfreemkv::Drive::from_transport(Box::new(fresh)))
        });
        let disc = crate::ku_fixture::bd_image().scan();
        let mut host = host_on(&device, &mut session, &disc, &never_lost());
        let fault = libfreemkv::Error::ScsiError {
            opcode: 0x28,
            status: libfreemkv::scsi::SCSI_STATUS_TRANSPORT_FAILURE,
            sense: None,
        };
        let recovered = host.recover_transport(1, &fault);
        super::super::SCAN_DRIVE.with(|slot| slot.borrow_mut().take());
        let log = crate::server::log::get_device_log(&device, 100).join("\n");
        assert!(
            log.contains("rediscovered at /nonexistent/recover-new"),
            "{log}"
        );
        if ready {
            assert!(recovered, "{log}");
            assert_eq!(host.attempt, 2);
            assert!(!host.gave_up);
            assert_eq!(session.device_path, "/nonexistent/recover-new");
        } else {
            assert!(!recovered, "{log}");
            assert!(host.gave_up);
            assert!(log.contains("wait_ready"), "{log}");
        }
        drop(fresh_fake);
        crate::server::log::forget_device(&device);
    }
}

// The fixture disc as a scan through the host certificate leaves it, bus encryption included.
fn host_key_disc() -> libfreemkv::Disc {
    let mut disc = crate::ku_fixture::bd_image().scan();
    let aacs = disc.aacs.as_mut().unwrap();
    aacs.bus_encryption = true;
    aacs.volume_id = crate::ku_fixture::VID;
    disc
}

fn image_drive() -> libfreemkv::Drive {
    let (t, _fake) = libfreemkv::test_util::FakeTransport::new();
    libfreemkv::Drive::from_transport(Box::new(
        t.with_image(crate::ku_fixture::bd_image().img.image),
    ))
}

#[test]
fn a_disc_is_bus_encrypted_only_where_its_drive_removes_that() {
    let drive = image_drive();
    let opts = libfreemkv::ScanOptions::default;
    let wants =
        |disc: &libfreemkv::Disc| DriveSetup::of(disc, &drive, &opts, never_lost()).bus_encrypted;
    let mut disc = host_key_disc();
    assert!(wants(&disc));
    disc.aacs.as_mut().unwrap().bus_encryption = false;
    assert!(!wants(&disc), "no bus encryption");
    let mut disc = host_key_disc();
    disc.aacs.as_mut().unwrap().volume_id = [0; 16];
    assert!(!wants(&disc), "no handshake: another route, or none");
    // A DVD's scrambled sectors are read only after a scan's handshake, too.
    let mut dvd = crate::ku_fixture::bd_image().scan();
    assert!(!DriveSetup::of(&dvd, &drive, &opts, never_lost()).needs_scan);
    dvd.css = Some(libfreemkv::css::CssState {
        title_key: [0; 5],
        crack_span: None,
    });
    assert!(DriveSetup::of(&dvd, &drive, &opts, never_lost()).needs_scan);
}

#[test]
fn a_drive_scanned_again_is_read_on_only_for_the_same_disc_with_its_bus_key() {
    use libfreemkv::BusRoute::{Firmware, HostCert};
    let (first, drive) = (host_key_disc(), image_drive());
    let opts = libfreemkv::ScanOptions::default;
    let lost = Arc::new(AtomicBool::new(false));
    let setup = DriveSetup::of(&first, &drive, &opts, lost);
    let again = host_key_disc();
    assert_eq!(setup.verdict(&again, Some(HostCert)), Rescan::Ready);
    let unlocked = Some(Firmware("freemkv"));
    assert_eq!(setup.verdict(&again, unlocked), Rescan::Ready);
    let refused = |disc: &libfreemkv::Disc, route, why: &str| match setup.verdict(disc, route) {
        Rescan::Refused(said) => assert!(said.contains(why), "{said}"),
        other => panic!("{why}: {other:?}"),
    };
    refused(&again, None, "bus encryption");
    let mut blind = host_key_disc();
    blind.aacs.as_mut().unwrap().bus_encryption = false;
    refused(&blind, Some(HostCert), "bus encryption");
    let mut other = host_key_disc();
    other.aacs.as_mut().unwrap().disc_hash = "0".repeat(40);
    refused(&other, Some(HostCert), "another disc");
    // Right after a USB fault a scan can miss the size, or the key file and with it the hash:
    // the same disc is not refused for that.
    let mut hasty = host_key_disc();
    hasty.capacity_sectors = 0;
    assert_eq!(setup.verdict(&hasty, Some(HostCert)), Rescan::Ready);
    // Nothing to remove: only the disc itself counts.
    let plain = crate::ku_fixture::bd_image().scan();
    let setup = DriveSetup::of(&plain, &drive, &opts, never_lost());
    assert_eq!(setup.verdict(&plain, None), Rescan::Ready);
    let hashless = |change: fn(&mut libfreemkv::Disc)| {
        let mut disc = crate::ku_fixture::bd_image().scan();
        disc.aacs = None;
        change(&mut disc);
        setup.verdict(&disc, None)
    };
    assert_eq!(hashless(|_| ()), Rescan::Ready);
    assert_eq!(hashless(|disc| disc.capacity_sectors = 0), Rescan::Ready);
    let another = [
        hashless(|disc| disc.volume_id = "SEASON_2".into()),
        hashless(|disc| disc.capacity_sectors += 1),
    ];
    for verdict in another {
        assert!(matches!(verdict, Rescan::Refused(_)), "{verdict:?}");
    }
}

#[test]
fn a_stop_during_the_scan_of_a_lost_drive_is_a_stop() {
    let (first, mut drive) = (host_key_disc(), image_drive());
    let opts = libfreemkv::ScanOptions::default;
    let lost = Arc::new(AtomicBool::new(false));
    let setup = DriveSetup::of(&first, &drive, &opts, lost);
    let halt = libfreemkv::Halt::new();
    halt.cancel();
    assert_eq!(setup.rescan(&mut drive, &halt), Rescan::Stopped);
}

// A patch pass that lost the drive: the next one scans first, and without the bus key it reads
// no sector of it.
#[test]
fn a_patch_pass_never_reads_a_lost_drive_that_gives_no_bus_key() {
    use freemkv_engine::PassHost;
    let device = format!("patch-lost-{}", std::process::id());
    let first = host_key_disc();
    let (t, _fake) = libfreemkv::test_util::FakeTransport::new();
    let image = crate::ku_fixture::bd_image().img.image;
    let mut session = session_on(t.with_image(image), "/nonexistent/patch-lost");
    let lost = never_lost();
    let mut host = host_on(&device, &mut session, &first, &lost);
    let mut sector = [0u8; 2048];
    host.set_up_if_lost(2);
    assert!(
        host.reader().read_sectors(0, 1, &mut sector, false).is_ok(),
        "a drive that was never lost is read as before"
    );
    lost.store(true, Ordering::Relaxed);
    host.set_up_if_lost(3);
    let e = (host.reader().read_sectors(0, 1, &mut sector, false)).unwrap_err();
    assert!(e.is_scsi_transport_failure(), "{e}");
    let log = crate::server::log::get_device_log(&device, 100).join("\n");
    assert!(log.contains("no more is read from the drive"), "{log}");
    crate::server::log::forget_device(&device);
}

fn serving(image: Vec<u8>) -> libfreemkv::test_util::FakeTransport {
    let (t, _fake) = libfreemkv::test_util::FakeTransport::new();
    t.with_image(image)
}

// With libfreemkv's own rule: a drive that left the bus and came back without its setup fails
// every read with E1000 until it is initialised. The next retry pass does that on the drive it
// holds, and reads on only if the same disc is in it and nothing would be stored bus-encrypted.
#[test]
fn a_drive_that_left_the_bus_is_set_up_again_before_the_next_patch_pass_reads_it() {
    use freemkv_engine::PassHost;
    for (name, bus_encrypted, unlocked_again, other_disc, reads_on) in [
        ("unlocked-again", true, true, false, true),
        ("unlock-gone", true, false, false, false),
        ("other-disc", true, true, true, false),
        ("plain", false, true, false, true),
        ("plain-unlock-gone", false, false, false, true),
        ("plain-other-disc", false, true, true, false),
    ] {
        let device = format!("left-the-bus-{name}-{}", std::process::id());
        let image = crate::ku_fixture::bd_image().img.image;
        let mut disc = crate::ku_fixture::bd_image().scan();
        disc.aacs.as_mut().unwrap().bus_encryption = bus_encrypted;
        let mut session = session_on(serving(image.clone()), "/nonexistent/first-path");
        let (drive, returns) = crate::ku_fixture::held_drive(serving(image), true);
        session.drive = drive;
        session.drive.init().unwrap();
        assert!(session.drive.unlocked_by().is_some(), "{name}");
        // A plain disc's drive may leave the bus between two passes, where no pass notes it.
        let lost = Arc::new(AtomicBool::new(bus_encrypted));
        let mut host = host_on(&device, &mut session, &disc, &lost);
        *returns.lock().unwrap() = Some(crate::ku_fixture::Back {
            unlocked: unlocked_again,
            disc: other_disc.then(|| serving(crate::ku_fixture::other_bd_image())),
        });
        let mut sector = [0u8; 2048];
        let e = (host.reader().read_sectors(0, 1, &mut sector, false)).unwrap_err();
        assert!(
            matches!(e, libfreemkv::Error::DeviceNotFound { .. }),
            "{name}: libfreemkv lets nothing be read before init: {e:?}"
        );
        host.set_up_if_lost(3);
        let read = host.reader().read_sectors(0, 1, &mut sector, false);
        let log = crate::server::log::get_device_log(&device, 100).join("\n");
        assert_eq!(read.is_ok(), reads_on, "{name}: {read:?}\n{log}");
        let refused = log.contains("no more is read from the drive");
        assert_eq!(refused, !reads_on, "{name}: {log}");
        crate::server::log::forget_device(&device);
    }
}

// The same on the host-key route. The fixture has no certificate for a new session, so the
// drive is refused in the end, but for that: the scan itself must be let through.
#[test]
fn a_lost_host_key_drive_is_initialised_before_it_is_scanned_again() {
    use freemkv_engine::PassHost;
    let device = format!("left-the-bus-host-key-{}", std::process::id());
    let image = crate::ku_fixture::bd_image().img.image;
    let disc = host_key_disc();
    let mut session = session_on(serving(image.clone()), "/nonexistent/first-path");
    let (mut drive, returns) = crate::ku_fixture::held_drive(serving(image), false);
    let session_key = libfreemkv::sector::bus_removal::BusStage::AacsHostKey([7; 16]);
    drive.set_bus_stage(session_key);
    drive.set_bus_map(Default::default());
    session.drive = drive;
    let lost = Arc::new(AtomicBool::new(true));
    let mut host = host_on(&device, &mut session, &disc, &lost);
    *returns.lock().unwrap() = Some(crate::ku_fixture::Back {
        unlocked: false,
        disc: None,
    });
    host.set_up_if_lost(3);
    let read = host.reader().read_sectors(0, 1, &mut [0u8; 2048], false);
    let log = crate::server::log::get_device_log(&device, 100).join("\n");
    assert!(read.is_err() && log.contains("no more is read"), "{log}");
    assert!(!log.contains("the scan failed"), "{log}");
    crate::server::log::forget_device(&device);
}
