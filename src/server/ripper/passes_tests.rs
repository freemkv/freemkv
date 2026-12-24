use super::*;
use freemkv_engine::Sink;

#[test]
fn recovery_milestones_publish_pass_state_damage_and_actionable_logs() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("capture.mapfile");
    let fx = crate::ku_fixture::bd_image();
    let device = format!("recovery-milestones-{}", std::process::id());
    let ctx = PassContext {
        device: device.clone(),
        display_name: "Synthetic capture".into(),
        disc_format: "BD".into(),
        tmdb_title: String::new(),
        tmdb_year: 0,
        tmdb_poster: String::new(),
        tmdb_overview: String::new(),
        tmdb_media_type: None,
        duration: String::new(),
        codecs: String::new(),
        filename: String::new(),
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

#[test]
fn a_transport_fault_whose_drive_cannot_be_found_again_gives_up() {
    use freemkv_engine::PassHost;
    for stopped in [false, true] {
        let device = format!("transport-recover-{stopped}-{}", std::process::id());
        let path = "/nonexistent/recover-drive";
        let (t, _fake) = libfreemkv::test_util::FakeTransport::new();
        let mut session = session_on(t, path);
        let mut host = ServerPassHost {
            device: &device,
            device_path: path,
            session: &mut session,
            halt: Arc::new(AtomicBool::new(stopped)),
            user_halt: Arc::new(AtomicBool::new(false)),
            delay_secs: 0,
            attempt: 0,
            gave_up: false,
            halted: false,
            bus: None,
        };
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
    let mut host = ServerPassHost {
        device: &device,
        device_path: path,
        session: &mut session,
        halt: Arc::new(AtomicBool::new(false)),
        user_halt: Arc::new(AtomicBool::new(true)),
        delay_secs: 0,
        attempt: 0,
        gave_up: false,
        halted: false,
        bus: None,
    };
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
        let mut host = ServerPassHost {
            device: &device,
            device_path: path,
            session: &mut session,
            halt: Arc::new(AtomicBool::new(false)),
            user_halt: Arc::new(AtomicBool::new(false)),
            delay_secs: 0,
            attempt: 0,
            gave_up: false,
            halted: false,
            bus: None,
        };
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
fn only_a_drive_that_removes_bus_encryption_is_set_up_again() {
    let drive = image_drive();
    let opts = libfreemkv::ScanOptions::default;
    let wants = |disc: &libfreemkv::Disc| {
        BusEncrypted::of(disc, &drive, &opts, Arc::new(AtomicBool::new(false))).is_some()
    };
    let mut disc = host_key_disc();
    assert!(wants(&disc));
    disc.aacs.as_mut().unwrap().bus_encryption = false;
    assert!(!wants(&disc), "no bus encryption");
    let mut disc = host_key_disc();
    disc.aacs.as_mut().unwrap().volume_id = [0; 16];
    assert!(!wants(&disc), "no handshake: another route, or none");
}

#[test]
fn a_drive_scanned_again_is_read_on_only_for_the_same_disc_with_its_bus_key() {
    use libfreemkv::BusRoute::{Firmware, HostCert};
    let (first, drive) = (host_key_disc(), image_drive());
    let opts = libfreemkv::ScanOptions::default;
    let lost = Arc::new(AtomicBool::new(false));
    let bus = BusEncrypted::of(&first, &drive, &opts, lost).unwrap();
    let again = host_key_disc();
    assert_eq!(bus.verdict(&again, Some(HostCert)), Rescan::Ready);
    let unlocked = Some(Firmware("unlocked this time"));
    assert_eq!(bus.verdict(&again, unlocked), Rescan::Ready);
    let refused = |disc: &libfreemkv::Disc, route, why: &str| match bus.verdict(disc, route) {
        Rescan::Refused(said) => assert!(said.contains(why), "{said}"),
        other => panic!("{why}: {other:?}"),
    };
    refused(&again, None, "bus key");
    let mut blind = host_key_disc();
    blind.aacs.as_mut().unwrap().bus_encryption = false;
    refused(&blind, Some(HostCert), "bus key");
    let mut other = host_key_disc();
    other.aacs.as_mut().unwrap().disc_hash = "0".repeat(40);
    refused(&other, Some(HostCert), "another disc");
    other.aacs = None;
    refused(&other, None, "another disc");
}

#[test]
fn a_stop_during_the_scan_of_a_lost_drive_is_a_stop() {
    let (first, mut drive) = (host_key_disc(), image_drive());
    let opts = libfreemkv::ScanOptions::default;
    let lost = Arc::new(AtomicBool::new(false));
    let bus = BusEncrypted::of(&first, &drive, &opts, lost).unwrap();
    let halt = libfreemkv::Halt::new();
    halt.cancel();
    assert_eq!(bus.rescan(&mut drive, &halt), Rescan::Stopped);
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
    let opts = libfreemkv::ScanOptions::default;
    let lost = Arc::new(AtomicBool::new(false));
    let bus = BusEncrypted::of(&first, &session.drive, &opts, lost.clone());
    assert!(bus.is_some());
    let mut host = ServerPassHost {
        device: &device,
        device_path: "/nonexistent/patch-lost",
        session: &mut session,
        halt: Arc::new(AtomicBool::new(false)),
        user_halt: Arc::new(AtomicBool::new(false)),
        delay_secs: 0,
        attempt: 0,
        gave_up: false,
        halted: false,
        bus,
    };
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

// The same with the drive's firmware unlocked: the pass goes on with a new handle that has the
// unlock, or reads nothing. The held handle keeps the old unlock's name and cannot tell.
#[test]
fn a_patch_pass_after_a_lost_firmware_unlock_reads_only_a_drive_unlocked_again() {
    use freemkv_engine::PassHost;
    let image = || {
        let (t, _fake) = libfreemkv::test_util::FakeTransport::new();
        t.with_image(crate::ku_fixture::bd_image().img.image)
    };
    for unlocked_again in [true, false] {
        let device = format!("patch-firmware-{unlocked_again}-{}", std::process::id());
        let path = "/nonexistent/patch-firmware";
        let mut disc = crate::ku_fixture::bd_image().scan();
        disc.aacs.as_mut().unwrap().bus_encryption = true;
        let mut session = session_on(image(), path);
        session.drive = crate::ku_fixture::unlocked_drive(image());
        session.drive.init().unwrap();
        let opts = libfreemkv::ScanOptions::default;
        let lost = Arc::new(AtomicBool::new(true));
        let bus = BusEncrypted::of(&disc, &session.drive, &opts, lost.clone());
        assert!(bus.as_ref().is_some_and(|b| b.firmware));
        let back = match unlocked_again {
            true => crate::ku_fixture::unlocked_drive(image()),
            false => libfreemkv::Drive::from_transport(Box::new(image())),
        };
        super::super::SCAN_DRIVE.with(|slot| *slot.borrow_mut() = Some(back));
        let mut host = ServerPassHost {
            device: &device,
            device_path: path,
            session: &mut session,
            halt: Arc::new(AtomicBool::new(false)),
            user_halt: Arc::new(AtomicBool::new(false)),
            delay_secs: 0,
            attempt: 0,
            gave_up: false,
            halted: false,
            bus,
        };
        host.set_up_if_lost(3);
        let opened = super::super::SCAN_DRIVE.with(|slot| slot.borrow_mut().take());
        assert!(opened.is_none(), "the held handle cannot tell");
        assert!(!lost.load(Ordering::Relaxed));
        let read = (host.reader()).read_sectors(0, 1, &mut [0u8; 2048], false);
        assert_eq!(read.is_ok(), unlocked_again);
        let log = crate::server::log::get_device_log(&device, 100).join("\n");
        let refused = log.contains("firmware could not be unlocked again");
        assert_eq!(refused, !unlocked_again, "{log}");
        crate::server::log::forget_device(&device);
    }
}
