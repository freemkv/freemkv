//! Start reuses what Open left open (the server's "Reusing drive session"): no second
//! open or scan, and no second resolve when Open's set covers the rip. A changed disc,
//! other key settings, another source or a raw copy open afresh, after the held handle is
//! closed. The hold ends on another Open, Eject, the disc leaving, the open's token or the
//! lease. Every drive here is a `FakeTransport`; no test touches a real drive.
use super::*;
use crate::ku_fixtures::*;
use crate::rip_keys::with_sources;
use freemkv_engine::keys::covers_scope;
use libfreemkv::keys::KeyScope;
use libfreemkv::scsi::{DataDirection, ScsiResult, ScsiTransport};
use libfreemkv::test_util::{FakeHandle, FakeMode, FakeTransport};
use std::sync::atomic::AtomicU8;

// A device path no machine has: a slip past the fakes fails instead of finding a drive.
const SRC: &str = "disc:///dev/fmkv-test-no-such-drive";

fn req(out: &std::path::Path) -> RipRequest {
    RipRequest {
        source: SRC.into(),
        dest_dir: out.display().to_string(),
        titles: Vec::new(),
        title_ids: Vec::new(),
        format: "Whole disc → ISO image".into(),
        audio_pids: vec![],
        sub_pids: vec![],
        title_pids: TitleStreams::Unspecified,
        explicit_streams: false,
        raw: false,
        force: false,
        filename_template: String::new(),
        tv_naming: None,
        decrypt_threads: 0,
        multipass: false,
        max_passes: 0,
        abort_lost_secs: 0,
        keep_iso: false,
        auto_eject: false,
        keys: KeyConfig::default(),
        seed: None,
        scan: None,
        vid_from: None,
        default_audio_language: None,
    }
}

fn is_read(c: &[u8]) -> bool {
    matches!(c[0], 0x28 | 0xA8)
}

// SS-6 MMC-6 Table 633: LoEj 1, Start 0 = "Eject the disc if permitted".
fn is_eject(c: &[u8]) -> bool {
    c[0] == 0x1B && c[4] & 0x03 == 0x02
}

fn lines(st: &Arc<RunState>) -> Vec<String> {
    st.lines.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

// A drive serving `fx`'s image, with its scan: Open's half, before the key call.
fn scanned(fx: &Fx) -> (libfreemkv::DiscSession, libfreemkv::Disc, FakeHandle) {
    let (t, fake) = FakeTransport::new();
    let drive = libfreemkv::Drive::from_transport(Box::new(t.with_image(fx.img.image.clone())));
    let mut s = libfreemkv::DiscSession::from_drive(drive);
    s.scan(libfreemkv::ScanOptions::default())
        .expect("the fake drive scans");
    let disc = s.take_disc().expect("a disc");
    (s, disc, fake)
}

// Open over a fake drive: the scan, the main title's resolve, and the hold it leaves.
fn open(fx: &Fx, calls: &Calls) -> (HeldDrive, KeySet, FakeHandle) {
    open_with(fx, Answer::Keydb, calls)
}

// [`open`] with the key sources answering `answer`.
fn open_with(fx: &Fx, answer: Answer, calls: &Calls) -> (HeldDrive, KeySet, FakeHandle) {
    let (mut s, disc, fake) = scanned(fx);
    let f = factory(&[(answer, &[K1, K2])], calls);
    let main = open_titles(&disc);
    let (set, _) = crate::rip_keys::resolve(
        &disc,
        s.source_mut().unwrap(),
        KeyScope::Titles(main),
        &f,
        None,
        None,
    );
    let set = set.expect("Open's set");
    let open = libfreemkv::Halt::new();
    let held = held_drive(
        SRC,
        s,
        disc,
        Some(set.clone()),
        &KeyConfig::default(),
        &open,
    );
    (held.expect("a held drive"), set, fake)
}

// A fresh `fe::open_scan` stand-in over another fake drive serving `fx`.
type OpenScan = Box<
    dyn FnOnce(
        libfreemkv::DeviceTarget,
        crate::rip_keys::Sources,
        bool,
    ) -> Result<libfreemkv::DiscSession, libfreemkv::Error>,
>;

fn fresh(fx: &Fx) -> (OpenScan, FakeHandle) {
    let (t, fake) = FakeTransport::new();
    let t = t.with_image(fx.img.image.clone());
    let scan: OpenScan = Box::new(move |_, _, raw| {
        let mut s =
            libfreemkv::DiscSession::from_drive(libfreemkv::Drive::from_transport(Box::new(t)));
        s.scan(libfreemkv::ScanOptions {
            raw_copy: raw,
            ..Default::default()
        })?;
        Ok(s)
    });
    (scan, fake)
}

/// Start over the drive Open holds: no open, no scan, the same verdict and requests as a
/// fresh open, strictly fewer reads; the rip closes the held handle when it is done.
#[test]
fn start_reuses_the_drive_and_scan_open_left() {
    let fx = bd_image(&[Some(K1)], 1);
    let calls = Calls::default();
    let (held, set, fake) = open(&fx, &calls);
    assert_eq!(calls.len(), 1, "Open resolves the main title");
    assert!(!fake.tray_locked(), "the held drive's button still ejects");
    let open_reads = fake.count(is_read);

    let dir = TempDir::new("held-reuse");
    let mut r = req(dir.path());
    r.seed = Some(set);
    let st = Arc::new(RunState::default());
    let mut opens = 0;
    let f = factory(&[(Answer::Keydb, &[K1])], &calls);
    let res = with_sources(f, || {
        run_disc_scanning(&r, &UiSink(st.clone()), &st, Some(held), |_, _, _| {
            opens += 1;
            Err(libfreemkv::Error::DeviceNotFound {
                path: String::new(),
            })
        })
    });
    let held_lines = lines(&st);
    assert!(res.is_ok(), "{res:?} {held_lines:?}");
    assert_eq!(opens, 0, "Start opens nothing");
    assert!(
        held_lines
            .iter()
            .any(|l| l == "reusing the drive and scan from Open")
    );
    assert_eq!(calls.len(), 1, "the seeded resolve asks nothing more");
    assert_eq!(fake.live_handles(), 0, "the rip ends the held handle");
    let held_reads = fake.count(is_read) - open_reads;
    let iso = |d: &std::path::Path| {
        files_under(d)
            .iter()
            .any(|p| p.extension() == Some("iso".as_ref()))
    };
    assert!(iso(dir.path()), "the image");

    // The same Start with nothing held: one open and its scan, the same verdict.
    let dir = TempDir::new("held-fresh");
    let mut r = req(dir.path());
    r.seed = Some(open(&fx, &Calls::default()).1);
    let st = Arc::new(RunState::default());
    let (scan, fresh_fake) = fresh(&fx);
    let fresh_calls = Calls::default();
    let f = factory(&[(Answer::Keydb, &[K1])], &fresh_calls);
    let res = with_sources(f, || {
        run_disc_scanning(&r, &UiSink(st.clone()), &st, None, scan)
    });
    assert!(res.is_ok(), "{res:?} {:?}", lines(&st));
    assert_eq!(fresh_calls.len(), 0, "the same requests");
    assert!(iso(dir.path()));
    assert!(
        held_reads < fresh_fake.count(is_read),
        "fewer reads: {held_reads} vs {}",
        fresh_fake.count(is_read)
    );
}

/// A Start Open's set covers (the main title) makes no second resolve over the held disc;
/// one it does not cover still resolves once, seeded, asking only for what Open lacked.
#[test]
fn opens_set_is_the_rips_when_it_covers_the_rip() {
    let fx = bd_image(&[Some(K1), Some(K2)], 2);
    let calls = Calls::default();
    let (held, set, _fake) = open(&fx, &calls);
    assert_eq!(calls.len(), 1, "Open resolves the main title's group");
    let dir = TempDir::new("held-covers");
    let mut r = req(dir.path());
    r.format = "MKV".into();
    r.multipass = true;
    r.titles = vec![0];
    r.seed = Some(set.clone());
    let st = Arc::new(RunState::default());
    let builds = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let inner = factory(&[(Answer::Keydb, &[K1, K2])], &calls);
    let counted = builds.clone();
    let f: libfreemkv::KeySourceFactory = Arc::new(move || {
        counted.fetch_add(1, Ordering::SeqCst);
        inner()
    });
    let res = with_sources(f, || {
        run_disc_scanning(&r, &UiSink(st.clone()), &st, Some(held), |_, _, _| {
            panic!("Start opened the drive")
        })
    });
    let said = lines(&st);
    assert!(res.is_ok(), "{res:?} {said:?}");
    let covered = "keys: the set Open resolved covers this rip; no second resolve";
    assert!(said.iter().any(|l| l == covered), "{said:?}");
    assert_eq!(
        builds.load(Ordering::SeqCst),
        0,
        "no resolve built a source"
    );
    assert_eq!(calls.len(), 1, "no request at Start");
    assert!(
        files_under(dir.path())
            .iter()
            .any(|p| p.extension() == Some("mkv".as_ref()))
    );

    // The whole disc needs the group Open did not resolve: one seeded resolve, one request.
    let calls = Calls::default();
    let (held, set, _fake) = open_with(&fx, Answer::Online, &calls);
    assert_eq!(calls.len(), 1);
    let dir = TempDir::new("held-tops-up");
    let mut r = req(dir.path());
    r.seed = Some(set);
    let st = Arc::new(RunState::default());
    let f = factory(&[(Answer::Online, &[K1, K2])], &calls);
    let res = with_sources(f, || {
        run_disc_scanning(&r, &UiSink(st.clone()), &st, Some(held), |_, _, _| {
            panic!("Start opened the drive")
        })
    });
    assert!(res.is_ok(), "{res:?} {:?}", lines(&st));
    assert!(!lines(&st).iter().any(|l| l == covered));
    assert_eq!(calls.len(), 2, "Start asks only for the group Open lacked");
}

/// `covers_scope`, as Open's set is judged: the same disc, the rip's scope, an AACS set for AACS titles.
#[test]
fn covers_scope_needs_this_disc_and_the_rips_scope() {
    let fx = bd_image(&[Some(K1), Some(K2)], 2);
    let main = resolve(
        &fx,
        KeyScope::Titles(vec![0]),
        &[(Answer::Keydb, &[K1])],
        &Calls::default(),
    )
    .expect("the main title's set");
    assert!(covers_scope(&main, &fx.disc, &KeyScope::Titles(vec![0])));
    assert!(!covers_scope(
        &main,
        &fx.disc,
        &KeyScope::Titles(vec![0, 1])
    ));
    assert!(!covers_scope(&main, &fx.disc, &KeyScope::WholeDisc));
    let other = bd_image(&[Some(K2)], 1);
    assert!(
        !covers_scope(&main, &other.disc, &KeyScope::Titles(vec![0])),
        "another disc"
    );
    let none = libfreemkv::keys::KeyRing::none();
    assert!(
        !covers_scope(&none, &fx.disc, &KeyScope::Titles(vec![0])),
        "no AACS key for AACS titles"
    );
}

/// Each way the hold does not fit Start opens the drive afresh, after closing the held
/// handle (one open of a drive at a time on macOS).
#[test]
fn start_opens_afresh_when_the_hold_does_not_fit() {
    let fx = bd_image(&[Some(K1)], 1);
    type Case = (&'static str, fn(&mut HeldDrive, &mut RipRequest));
    let cases: [Case; 4] = [
        ("another source", |h, _| {
            h.source = "disc:///dev/fmkv-other".into()
        }),
        ("other key settings", |_, r| {
            r.keys.keydb_path = "/x/keydb.cfg".into()
        }),
        ("a raw copy", |_, r| r.raw = true),
        ("a different disc", |h, _| {
            h.disc = rescan(&bd_image(&[Some(K1), Some(K2)], 2))
        }),
    ];
    for (what, change) in cases {
        let (mut held, _, fake) = open(&fx, &Calls::default());
        let dir = TempDir::new("held-misfit");
        let mut r = req(dir.path());
        change(&mut held, &mut r);
        let st = Arc::new(RunState::default());
        let mut opens = 0;
        let res = run_disc_scanning(&r, &UiSink(st.clone()), &st, Some(held), |_, _, _| {
            assert_eq!(fake.live_handles(), 0, "{what}: closed before the open");
            opens += 1;
            Err(libfreemkv::Error::DeviceNotFound {
                path: String::new(),
            })
        });
        assert!(res.is_err(), "{what}");
        assert_eq!(opens, 1, "{what}");
        let changed = lines(&st)
            .iter()
            .any(|l| l == "the disc changed since it was opened; scanning it again");
        assert_eq!(changed, what == "a different disc", "{what}");
    }
}

/// `same_disc`: present, the same volume id and capacity. A drive spinning up, or one
/// holding another disc, is not Open's.
#[test]
fn same_disc_checks_presence_and_identity() {
    let fx = bd_image(&[Some(K1)], 1);
    let (s, disc, _fake) = scanned(&fx);
    let mut drive = s.into_drive().unwrap();
    assert!(same_disc(&mut drive, &disc));
    let bigger = rescan(&bd_image(&[Some(K1), Some(K2)], 2));
    assert!(!same_disc(&mut drive, &bigger), "another capacity");
    let mut renamed = rescan(&fx);
    renamed.volume_id = "SOMETHING_ELSE".into();
    assert!(!same_disc(&mut drive, &renamed), "another volume id");

    // MMC-6 TEST UNIT READY: NOT READY, becoming ready.
    let not_ready = libfreemkv::scsi::ScsiSense {
        sense_key: 0x02,
        asc: 0x04,
        ascq: 0x01,
    };
    let (t, _fake) = FakeTransport::new();
    let t = t.with_image(fx.img.image.clone()).rule(
        |c| c[0] == 0x00,
        FakeMode::Sense {
            sense: not_ready,
            progress: None,
        },
    );
    let mut drive = libfreemkv::Drive::from_transport(Box::new(t));
    assert!(!same_disc(&mut drive, &disc), "spinning up");
}

// A drive answering GET EVENT STATUS NOTIFICATION with a media event: byte 5 is the media
// status (MMC-6 §6.7; bit 1 media present, bit 0 tray open), changed by the test.
struct Media(Arc<AtomicU8>);

impl ScsiTransport for Media {
    fn execute(
        &mut self,
        cdb: &[u8],
        _: DataDirection,
        data: &mut [u8],
        _: u32,
    ) -> libfreemkv::scsi::Result<ScsiResult> {
        data.fill(0);
        if cdb[0] == 0x4A && data.len() >= 8 {
            data[1] = 6;
            data[2] = 0x04;
            data[5] = self.0.load(Ordering::SeqCst);
        }
        Ok(ScsiResult {
            status: 0,
            bytes_transferred: data.len(),
            sense: [0; 32],
        })
    }
}

const PRESENT: u8 = 0x02;
const TRAY_OPEN: u8 = 0x01;

// A hold on `source` over a `Media` drive, with Open's token.
fn media_hold(source: &str) -> (HeldDrive, Arc<AtomicU8>, FakeHandle, libfreemkv::Halt) {
    let status = Arc::new(AtomicU8::new(PRESENT));
    let (t, fake) = FakeTransport::new();
    let t = t.with_inner(Box::new(Media(status.clone())));
    let drive = libfreemkv::Drive::from_transport(Box::new(t));
    let open = libfreemkv::Halt::new();
    let h = HeldDrive {
        serial: 0,
        source: source.into(),
        drive,
        disc: rescan(&bd_image(&[Some(K1)], 1)),
        keys: None,
        config: KeyConfig::default(),
        open: open.clone(),
        renewed: std::time::Instant::now(),
    };
    (h, status, fake, open)
}

/// The idle disc watch asks the held drive, never the registry (macOS hides held media);
/// the disc leaving releases it, and right after a release the answer is "unknown".
#[test]
fn presence_asks_the_held_drive_and_the_disc_leaving_releases_it() {
    let hold = DriveHold::new();
    let (h, status, fake, _open) = media_hold(SRC);
    let serial = hold.hold(h);
    let t0 = std::time::Instant::now();
    let never = |_: &str| -> Option<bool> { panic!("asked the registry while held") };
    assert_eq!(disc_present_with(&hold, SRC, never), Some(true));
    // A present disc renews the lease.
    let later = t0 + HOLD_LEASE / 2;
    assert_eq!(hold.presence(SRC, later), Some(Some(true)));
    assert!(hold.expire(serial, later + HOLD_LEASE / 2 + HOLD_REAP_EVERY));

    status.store(TRAY_OPEN, Ordering::SeqCst);
    assert_eq!(disc_present_with(&hold, SRC, never), Some(false));
    assert_eq!(fake.live_handles(), 0, "the disc left: released");
    assert!(!hold.expire(serial, later), "nothing left to watch");
    // macOS republishes the media after a release: not "gone", not the registry yet.
    assert_eq!(hold.presence(SRC, std::time::Instant::now()), Some(None));
    let settled = std::time::Instant::now() + HOLD_SETTLE;
    assert_eq!(hold.presence(SRC, settled), None);
    assert_eq!(
        disc_present_with(&hold, "disc:///dev/other", |_| Some(false)),
        Some(false)
    );

    // A check for another source releases a hold left on this one.
    let (h, _, fake, _open) = media_hold(SRC);
    hold.hold(h);
    assert_eq!(
        disc_present_with(&hold, "disc:///dev/other", |_| Some(true)),
        Some(true)
    );
    assert_eq!(fake.live_handles(), 0);
}

/// A multi-pass rip stages an image beside its titles and deletes it afterwards. An image of
/// that name that no rip left unfinished is somebody's: neither written over nor deleted.
#[test]
fn staging_never_touches_an_image_that_was_already_there() {
    let fx = bd_image(&[Some(K1), Some(K2)], 2);
    let calls = Calls::default();
    let (held, set, _fake) = open(&fx, &calls);
    let label = match held.disc.volume_id.as_str() {
        "" => "disc".to_string(),
        id => sanitize_label(id),
    };
    let dir = TempDir::new("held-staging");
    let image = dir.path().join(format!("{label}.iso"));
    std::fs::write(&image, b"a whole-disc copy").unwrap();
    let mut r = req(dir.path());
    r.format = "MKV".into();
    r.multipass = true;
    r.titles = vec![0];
    r.seed = Some(set);
    let st = Arc::new(RunState::default());
    let f = factory(&[(Answer::Keydb, &[K1, K2])], &calls);
    let res = with_sources(f, || {
        run_disc_scanning(&r, &UiSink(st.clone()), &st, Some(held), |_, _, _| {
            panic!("Start opened the drive")
        })
    });
    assert!(res.is_ok(), "{res:?} {:?}", lines(&st));
    assert_eq!(std::fs::read(&image).unwrap(), b"a whole-disc copy");
    let left = files_under(dir.path());
    let count = |ext: &str| {
        let is = |p: &&std::path::PathBuf| p.extension() == Some(ext.as_ref());
        left.iter().filter(is).count()
    };
    assert_eq!(count("iso"), 1, "its own staging is gone: {left:?}");
    assert_eq!(count("mkv"), 1, "{left:?}");
}

// One rip of `fx` off a drive into `out`, its request as `change` leaves it.
fn drive_rip(
    fx: &Fx,
    out: &std::path::Path,
    change: impl Fn(&mut RipRequest),
) -> (Result<String, String>, Arc<RunState>) {
    let mut r = req(out);
    change(&mut r);
    let st = Arc::new(RunState::default());
    let (scan, _fake) = fresh(fx);
    let f = factory(&[(Answer::Keydb, &[K1, K2])], &Calls::default());
    let res = with_sources(f, || {
        run_disc_scanning(&r, &UiSink(st.clone()), &st, None, scan)
    });
    (res, st)
}

fn to_titles(r: &mut RipRequest) {
    r.format = "MKV".into();
    r.multipass = true;
    r.titles = vec![0];
}

// The names of the files in `dir` that end in `.{ext}`, in order.
fn named(dir: &std::path::Path, ext: &str) -> Vec<String> {
    let name = |p: std::path::PathBuf| p.file_name().unwrap().to_string_lossy().into_owned();
    let mut names: Vec<String> = files_under(dir).into_iter().map(name).collect();
    names.retain(|n| n.ends_with(&format!(".{ext}")));
    names.sort();
    names
}

// The one image in `dir`, and its name without the extension.
fn only_image(dir: &std::path::Path) -> (std::path::PathBuf, String) {
    let images = named(dir, "iso");
    assert_eq!(images.len(), 1, "{images:?}");
    let label = images[0].trim_end_matches(".iso").to_string();
    (dir.join(&images[0]), label)
}

/// A finished whole-disc image keeps its mapfile, so that is no sign of an unfinished rip: a
/// multi-pass title rip of the same disc leaves the image as it is, whichever kind it is.
#[test]
fn a_finished_image_survives_a_multi_pass_title_rip() {
    let fx = bd_image(&[Some(K1)], 1);
    for (raw, keep) in [(false, false), (true, false), (false, true), (true, true)] {
        let what = format!("raw {raw}, keep {keep}");
        let dir = TempDir::new("finished-image");
        let (res, st) = drive_rip(&fx, dir.path(), |r| r.raw = raw);
        assert!(res.is_ok(), "{what}: {res:?} {:?}", lines(&st));
        let (image, label) = only_image(dir.path());
        assert_eq!(named(dir.path(), "mapfile").len(), 1, "{what}");
        let before = std::fs::read(&image).unwrap();

        let (res, st) = drive_rip(&fx, dir.path(), |r| {
            to_titles(r);
            r.keep_iso = keep;
        });
        assert!(res.is_ok(), "{what}: {res:?} {:?}", lines(&st));
        assert!(image.exists(), "{what}: deleted");
        assert!(
            std::fs::read(&image).unwrap() == before,
            "{what}: rewritten"
        );
        assert_eq!(named(dir.path(), "mkv").len(), 1, "{what}");
        // A kept staging image is whole and encrypted: that is what the raw one already is.
        let mut images = vec![format!("{label}.iso")];
        if keep && !raw {
            images.insert(0, format!("{label} (2).iso"));
        }
        assert_eq!(named(dir.path(), "iso"), images, "{what}");
    }
}

/// A title rip that ended before its titles were written keeps what it read; started again it
/// goes on with that image, and then deletes it.
#[test]
fn a_stopped_staging_image_is_resumed_and_then_deleted() {
    let fx = bd_image(&[Some(K1)], 1);
    let dir = TempDir::new("resumed-staging");
    // No file system takes this name, so the title cannot be written.
    let (res, st) = drive_rip(&fx, dir.path(), |r| {
        to_titles(r);
        r.filename_template = "x".repeat(400);
    });
    let log = lines(&st);
    assert!(res.is_err(), "{log:?}");
    let failed = log.iter().filter(|l| l.starts_with("Title 1: ")).count();
    assert_eq!(failed, 1, "{log:?}");
    only_image(dir.path());
    let (res, st) = drive_rip(&fx, dir.path(), to_titles);
    let log = lines(&st);
    assert!(res.is_ok(), "{res:?} {log:?}");
    assert!(!log.iter().any(|l| l.contains("(2)")), "{log:?}");
    let left: Vec<_> = files_under(dir.path());
    assert!(named(dir.path(), "iso").is_empty(), "{left:?}");
    assert_eq!(named(dir.path(), "mkv").len(), 1, "{left:?}");
}

/// Whole disc to ISO: an image that is there is only gone on with, never replaced. A finished
/// one, one of the other kind, another disc's and one with no mapfile are all numbered past.
#[test]
fn a_second_whole_disc_image_is_numbered() {
    let fx = bd_image(&[Some(K1)], 1);
    let other = bd_image(&[Some(K1), Some(K2)], 2);
    for (what, disc, raw, mapped) in [
        ("finished", &fx, false, true),
        ("the other kind", &fx, true, true),
        ("another disc", &other, false, true),
        ("no mapfile", &fx, false, false),
    ] {
        let dir = TempDir::new("second-image");
        let (res, st) = drive_rip(&fx, dir.path(), |_| {});
        assert!(res.is_ok(), "{what}: {res:?} {:?}", lines(&st));
        let (image, label) = only_image(dir.path());
        let map = fe::mapfile_path_for(&image);
        if !mapped {
            std::fs::remove_file(&map).unwrap();
        }
        let before = (std::fs::read(&image).unwrap(), std::fs::read(&map).ok());
        let (res, st) = drive_rip(disc, dir.path(), |r| r.raw = raw);
        assert!(res.is_ok(), "{what}: {res:?} {:?}", lines(&st));
        let after = (std::fs::read(&image).unwrap(), std::fs::read(&map).ok());
        assert!(before == after, "{what}: the first image changed");
        let second = format!("{label} (2).iso");
        let images = [second.clone(), format!("{label}.iso")];
        assert_eq!(named(dir.path(), "iso"), images, "{what}");
        let shown = st.output_target.lock().unwrap().clone();
        assert!(shown.is_some_and(|t| t.ends_with(&second)), "{what}");
    }
}

/// The same with "Overwrite existing files" on: `{label}.iso` is replaced, whatever it is.
#[test]
fn overwrite_on_replaces_a_whole_disc_image() {
    let fx = bd_image(&[Some(K1)], 1);
    let other = bd_image(&[Some(K1), Some(K2)], 2);
    for (what, disc, raw, mapped) in [
        ("the other kind", &fx, true, true),
        ("another disc", &other, true, true),
        ("no mapfile", &fx, true, false),
    ] {
        let dir = TempDir::new("overwrite-image");
        let (res, st) = drive_rip(&fx, dir.path(), |_| {});
        assert!(res.is_ok(), "{what}: {res:?} {:?}", lines(&st));
        let (image, _) = only_image(dir.path());
        if !mapped {
            std::fs::remove_file(fe::mapfile_path_for(&image)).unwrap();
        }
        let (res, st) = drive_rip(disc, dir.path(), |r| {
            r.raw = raw;
            r.force = true;
        });
        assert!(res.is_ok(), "{what}: {res:?} {:?}", lines(&st));
        only_image(dir.path());
        assert!(
            std::fs::read(&image).unwrap() == disc.img.image,
            "{what}: not replaced"
        );
    }
}

/// The switch is about the disc's own files: a title rip never stages over an image that is
/// there, on or off, whether it is a finished copy or has no mapfile to say what it is.
#[test]
fn overwrite_on_never_lets_a_title_rip_touch_an_image() {
    let fx = bd_image(&[Some(K1)], 1);
    for (raw, mapped) in [(false, true), (true, true), (false, false)] {
        let what = format!("raw {raw}, mapfile {mapped}");
        let dir = TempDir::new("overwrite-staging");
        let (res, st) = drive_rip(&fx, dir.path(), |r| r.raw = raw);
        assert!(res.is_ok(), "{what}: {res:?} {:?}", lines(&st));
        let (image, _) = only_image(dir.path());
        if !mapped {
            std::fs::remove_file(fe::mapfile_path_for(&image)).unwrap();
        }
        let before = std::fs::read(&image).unwrap();
        for _ in 0..2 {
            let (res, st) = drive_rip(&fx, dir.path(), |r| {
                to_titles(r);
                r.force = true;
            });
            assert!(res.is_ok(), "{what}: {res:?} {:?}", lines(&st));
            only_image(dir.path());
            assert!(std::fs::read(&image).unwrap() == before, "{what}");
            // The title itself is replaced the second time.
            assert_eq!(named(dir.path(), "mkv").len(), 1, "{what}");
        }
    }
}

/// A copy that was stopped is finished in place, under its own name.
#[test]
fn an_unfinished_whole_disc_image_is_resumed() {
    let fx = bd_image(&[Some(K1)], 1);
    let dir = TempDir::new("resumed-image");
    let (res, st) = drive_rip(&fx, dir.path(), |r| r.raw = true);
    assert!(res.is_ok(), "{res:?} {:?}", lines(&st));
    let (image, _) = only_image(dir.path());
    let whole = std::fs::read(&image).unwrap();
    // As a Stop before the clip was read leaves it.
    let (start, count) = fx.clip(0);
    let (at, len) = (u64::from(start) * 2048, u64::from(count) * 2048);
    let mut part = whole.clone();
    part[at as usize..(at + len) as usize].fill(0);
    std::fs::write(&image, part).unwrap();
    let mut map = fe::Mapfile::load(&fe::mapfile_path_for(&image)).unwrap();
    map.record(at, len, fe::SectorStatus::NonTried).unwrap();
    map.flush().unwrap();
    drop(map);
    let (res, st) = drive_rip(&fx, dir.path(), |r| r.raw = true);
    assert!(res.is_ok(), "{res:?} {:?}", lines(&st));
    only_image(dir.path());
    assert!(std::fs::read(&image).unwrap() == whole, "not finished");
}

// Leaves the raw `image` as a copy that never got title 1's clip, `status` in its mapfile. Its
// last byte is changed, so that an image read again from the start shows. What it holds once
// the clip is read into it.
fn without_clip(fx: &Fx, image: &std::path::Path, status: fe::SectorStatus) -> Vec<u8> {
    let (start, count) = fx.clip(0);
    let (at, len) = (start as usize * 2048, count as usize * 2048);
    let mut whole = std::fs::read(image).unwrap();
    assert!(at + len < whole.len(), "the last byte is not the clip's");
    *whole.last_mut().unwrap() ^= 0xFF;
    let mut part = whole.clone();
    part[at..at + len].fill(0);
    std::fs::write(image, part).unwrap();
    let mut map = fe::Mapfile::load(&fe::mapfile_path_for(image)).unwrap();
    map.record(at as u64, len as u64, status).unwrap();
    map.flush().unwrap();
    whole
}

/// Unreadable sectors are unfinished work, not a finished copy: with the switch on or off
/// another run keeps what was read, and with passes to spare it reads the rest.
#[test]
fn an_image_with_unreadable_sectors_is_gone_on_with_in_place() {
    let fx = bd_image(&[Some(K1), Some(K2)], 2);
    for (force, passes) in [(false, 0), (true, 0), (false, 2), (true, 2)] {
        let what = format!("force {force}, passes {passes}");
        let dir = TempDir::new("unreadable-image");
        let (res, st) = drive_rip(&fx, dir.path(), |r| r.raw = true);
        assert!(res.is_ok(), "{what}: {res:?} {:?}", lines(&st));
        let (image, _) = only_image(dir.path());
        let whole = without_clip(&fx, &image, fe::SectorStatus::Unreadable);
        let damaged = std::fs::read(&image).unwrap();
        let (res, st) = drive_rip(&fx, dir.path(), |r| {
            r.raw = true;
            r.force = force;
            r.multipass = passes > 0;
            r.max_passes = passes;
        });
        only_image(dir.path());
        let want = if passes > 0 { whole } else { damaged };
        assert!(
            std::fs::read(&image).unwrap() == want,
            "{what}: {res:?} {:?}",
            lines(&st)
        );
        let map = fe::Mapfile::load(&fe::mapfile_path_for(&image)).unwrap();
        assert_eq!(map.stats().bytes_unreadable == 0, passes > 0, "{what}");
    }
}

/// An unfinished image has its full length from the start. A shorter file beside its mapfile
/// is something else, which the engine would empty: it is numbered past.
#[test]
fn an_image_shorter_than_its_mapfile_is_not_gone_on_with() {
    let fx = bd_image(&[Some(K1), Some(K2)], 2);
    let dir = TempDir::new("short-image");
    let (res, st) = drive_rip(&fx, dir.path(), |r| r.raw = true);
    assert!(res.is_ok(), "{res:?} {:?}", lines(&st));
    let (image, label) = only_image(dir.path());
    without_clip(&fx, &image, fe::SectorStatus::NonTried);
    std::fs::write(&image, b"something else").unwrap();
    let (res, st) = drive_rip(&fx, dir.path(), |r| r.raw = true);
    assert!(res.is_ok(), "{res:?} {:?}", lines(&st));
    assert_eq!(std::fs::read(&image).unwrap(), b"something else");
    let images = [format!("{label} (2).iso"), format!("{label}.iso")];
    assert_eq!(named(dir.path(), "iso"), images);
}

/// An image to be replaced that cannot be written stays, with its own mapfile.
#[test]
fn a_read_only_image_and_its_mapfile_stay_as_they_were() {
    let fx = bd_image(&[Some(K1)], 1);
    let dir = TempDir::new("read-only-image");
    let (res, st) = drive_rip(&fx, dir.path(), |_| {});
    assert!(res.is_ok(), "{res:?} {:?}", lines(&st));
    let (image, _) = only_image(dir.path());
    let map = fe::mapfile_path_for(&image);
    let before = (std::fs::read(&image).unwrap(), std::fs::read(&map).unwrap());
    let writable = std::fs::metadata(&image).unwrap().permissions();
    let mut read_only = writable.clone();
    read_only.set_readonly(true);
    std::fs::set_permissions(&image, read_only).unwrap();
    // Root writes it all the same.
    if std::fs::OpenOptions::new()
        .write(true)
        .open(&image)
        .is_err()
    {
        let (res, st) = drive_rip(&fx, dir.path(), |r| {
            r.raw = true;
            r.force = true;
        });
        assert!(res.is_err(), "{res:?} {:?}", lines(&st));
        only_image(dir.path());
        let after = (std::fs::read(&image).unwrap(), std::fs::read(&map).unwrap());
        assert!(before == after, "{:?}", lines(&st));
        assert_eq!(named(dir.path(), "mapfile").len(), 1);
        assert!(named(dir.path(), "lock").is_empty(), "nothing to guard");
    }
    std::fs::set_permissions(&image, writable).unwrap();
}

/// A Stop before anything was read brings the image that was to be replaced back, and no text
/// speaks of a partial ISO or of progress that was kept: the ISO there is the earlier one.
#[test]
fn a_stopped_replacement_that_read_nothing_keeps_nothing() {
    let fx = bd_image(&[Some(K1)], 1);
    let dir = TempDir::new("replace-nothing");
    let (res, st) = drive_rip(&fx, dir.path(), |_| {});
    assert!(res.is_ok(), "{res:?} {:?}", lines(&st));
    let (image, _) = only_image(dir.path());
    let map = fe::mapfile_path_for(&image);
    let before = (std::fs::read(&image).unwrap(), std::fs::read(&map).unwrap());

    let mut r = req(dir.path());
    (r.raw, r.force, r.multipass, r.max_passes) = (true, true, true, 1);
    let st = Arc::new(RunState::default());
    // Stop is pressed at the first sector the new copy wants, and no sector can be read.
    let (stop, aside) = (st.clone(), image.with_extension("replaced.iso"));
    let copying = move |c: &[u8]| {
        let copying = is_read(c) && aside.exists();
        if copying {
            stop.cancel.store(true, Ordering::SeqCst);
        }
        copying
    };
    let unreadable = libfreemkv::scsi::ScsiSense {
        sense_key: 0x03,
        asc: 0x11,
        ascq: 0x00,
    };
    let mode = FakeMode::Sense {
        sense: unreadable,
        progress: None,
    };
    let (t, _fake) = FakeTransport::new();
    let t = t.with_image(fx.img.image.clone()).rule(copying, mode);
    let scan: OpenScan = Box::new(move |_, _, raw| {
        let drive = libfreemkv::Drive::from_transport(Box::new(t));
        let mut s = libfreemkv::DiscSession::from_drive(drive);
        s.scan(libfreemkv::ScanOptions {
            raw_copy: raw,
            ..Default::default()
        })?;
        Ok(s)
    });
    let f = factory(&[(Answer::Keydb, &[K1])], &Calls::default());
    let res = with_sources(f, || {
        run_disc_scanning(&r, &UiSink(st.clone()), &st, None, scan)
    });
    let log = lines(&st);
    assert!(
        st.cancel.load(Ordering::SeqCst),
        "never read: {res:?} {log:?}"
    );
    let after = (std::fs::read(&image).unwrap(), std::fs::read(&map).unwrap());
    assert!(before == after, "{res:?} {log:?}");
    only_image(dir.path());
    let text = res.expect_err("nothing was copied");
    assert!(!text.contains("kept"), "{text}");
    let kept = crate::strings::get("stop.progress_kept");
    assert!(!log.contains(&kept), "{log:?}");
    assert!(named(dir.path(), "lock").is_empty(), "nothing to guard");
}

/// A crash can leave the earlier image under the name it waited under. The next run says what
/// it is and leaves it alone.
#[test]
fn a_left_over_replaced_image_is_named_and_left_alone() {
    let fx = bd_image(&[Some(K1)], 1);
    for force in [false, true] {
        let dir = TempDir::new("left-over");
        let (res, st) = drive_rip(&fx, dir.path(), |_| {});
        assert!(res.is_ok(), "{res:?} {:?}", lines(&st));
        let (image, _) = only_image(dir.path());
        let left = image.with_extension("replaced.iso");
        let name = left.file_name().unwrap().to_string_lossy().into_owned();
        assert!(!lines(&st).iter().any(|l| l.contains(&name)));
        std::fs::write(&left, b"an earlier image").unwrap();
        let (res, st) = drive_rip(&fx, dir.path(), |r| r.force = force);
        assert!(res.is_ok(), "{res:?} {:?}", lines(&st));
        let said = lines(&st).iter().filter(|l| l.contains(&name)).count();
        assert_eq!(said, 1, "force {force}: {:?}", lines(&st));
        assert_eq!(std::fs::read(&left).unwrap(), b"an earlier image");
    }
}

/// "Keep ISO" may take the raw image that is there for its own: it is only read, or its
/// missing sectors are filled in. It is not emptied and not deleted, with the switch on or off.
#[test]
fn a_kept_raw_image_is_only_read_or_filled_in() {
    let fx = bd_image(&[Some(K1), Some(K2)], 2);
    for (force, damaged) in [(false, false), (true, false), (false, true), (true, true)] {
        let what = format!("force {force}, damaged {damaged}");
        let dir = TempDir::new("kept-image");
        let (res, st) = drive_rip(&fx, dir.path(), |r| r.raw = true);
        assert!(res.is_ok(), "{what}: {res:?} {:?}", lines(&st));
        let (image, _) = only_image(dir.path());
        let whole = without_clip(&fx, &image, fe::SectorStatus::Unreadable);
        if !damaged {
            let map = fe::mapfile_path_for(&image);
            std::fs::write(&image, &whole).unwrap();
            let mut map = fe::Mapfile::load(&map).unwrap();
            let len = whole.len() as u64;
            map.record(0, len, fe::SectorStatus::Finished).unwrap();
            map.flush().unwrap();
        }
        let (res, st) = drive_rip(&fx, dir.path(), |r| {
            to_titles(r);
            r.keep_iso = true;
            r.max_passes = 2;
            r.force = force;
        });
        assert!(res.is_ok(), "{what}: {res:?} {:?}", lines(&st));
        only_image(dir.path());
        assert!(
            std::fs::read(&image).unwrap() == whole,
            "{what}: read again from the start"
        );
        assert_eq!(named(dir.path(), "mkv").len(), 1, "{what}");
    }
}

/// The ready screen's check of its drives, which can outlive the ready screen, asks the
/// registry about another drive and leaves the one held for Start open.
#[test]
fn the_ready_screens_check_leaves_another_drives_hold_alone() {
    let hold = DriveHold::new();
    let (h, _, fake, _open) = media_hold(SRC);
    hold.hold(h);
    let other = disc_present_beside_hold_with(&hold, "disc:///dev/other", |_| Some(true));
    assert_eq!(other, Some(true));
    assert_eq!(fake.live_handles(), 1, "still held");
    let never = |_: &str| -> Option<bool> { panic!("asked the registry while held") };
    let same = disc_present_beside_hold_with(&hold, SRC, never);
    assert_eq!(same, Some(true));
}

/// Close leaves the hold to its open's token (cancelled on Close, another Open, Quit) or to
/// the lease the idle disc watch stops renewing; a newer hold replaces an older one.
#[test]
fn the_hold_ends_on_its_token_the_lease_or_a_newer_hold() {
    let hold = DriveHold::new();
    let (h, _, fake, open) = media_hold(SRC);
    let t0 = h.renewed;
    let serial = hold.hold(h);
    assert!(hold.expire(serial, t0 + HOLD_LEASE / 2), "inside the lease");
    open.cancel();
    assert!(!hold.expire(serial, t0), "Close cancelled the open");
    assert_eq!(fake.live_handles(), 0);

    let (h, _, fake, _open) = media_hold(SRC);
    let t0 = h.renewed;
    let serial = hold.hold(h);
    assert!(
        !hold.expire(serial, t0 + HOLD_LEASE),
        "the watch stopped renewing"
    );
    assert_eq!(fake.live_handles(), 0);

    let (h, _, older, _open) = media_hold(SRC);
    let old = hold.hold(h);
    let (h, _, newer, _open) = media_hold(SRC);
    let new = hold.hold(h);
    assert_eq!(older.live_handles(), 0, "a newer Open releases the older");
    assert!(
        !hold.expire(old, std::time::Instant::now()),
        "its reaper stops"
    );
    assert!(hold.expire(new, std::time::Instant::now()));
    hold.release();
    assert_eq!(newer.live_handles(), 0);

    // An open already cancelled when it finished holds nothing.
    let leaked: &'static DriveHold = Box::leak(Box::new(DriveHold::new()));
    let (h, _, fake, open) = media_hold(SRC);
    open.cancel();
    hold_for_start(leaked, Some(h));
    assert!(leaked.take().is_none());
    assert_eq!(fake.live_handles(), 0);
    // A live one is held, and its reaper releases it once the open is cancelled.
    let (h, _, fake, open) = media_hold(SRC);
    hold_for_start(leaked, Some(h));
    assert_eq!(fake.live_handles(), 1, "held");
    open.cancel();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while fake.live_handles() > 0 && std::time::Instant::now() < deadline {
        std::thread::sleep(HOLD_REAP_EVERY / 5);
    }
    assert_eq!(fake.live_handles(), 0, "the reaper released it");
}

/// Eject ends the held handle through `finish(Eject)`, never a second open; a hold on
/// another source is released before that source's own open.
#[test]
fn eject_uses_the_held_handle() {
    let hold = DriveHold::new();
    let (h, _, fake, _open) = media_hold(SRC);
    hold.hold(h);
    let res = eject_held_or(&hold, SRC, |_| Err("opened the drive again".into()));
    assert!(res.is_ok(), "{res:?}");
    assert_eq!(fake.count(is_eject), 1);
    assert_eq!(fake.live_handles(), 0);
    assert!(hold.take().is_none());

    let (h, _, held, _open) = media_hold("disc:///dev/other");
    hold.hold(h);
    let (t, fresh) = FakeTransport::new();
    let mut opens = 0;
    let res = eject_held_or(&hold, SRC, |_| {
        opens += 1;
        assert_eq!(held.live_handles(), 0, "released before the open");
        Ok(libfreemkv::Drive::from_transport(Box::new(t)))
    });
    assert!(res.is_ok(), "{res:?}");
    assert_eq!(opens, 1);
    assert_eq!(fresh.count(is_eject), 1);
}

/// Open needs a live drive, so this reads the wiring: another Open releases the hold before
/// it opens anything, the disc Open scans is held after its resolve, Start takes the hold,
/// and the insert-the-disc Retry releases it before its drive scan.
#[test]
fn opens_hold_and_release_the_drive_in_order() {
    let src = include_str!("engine.rs").replace("\r\n", "\n");
    let body = |name: &str| {
        let a = src.find(name).expect(name);
        src[a..a + src[a..].find("\n}\n").unwrap()].to_string()
    };
    let open = body("\npub fn scan_disc_with_keys(");
    let at = |s: &str| open.find(s).unwrap_or_else(|| panic!("{s}: {open}"));
    assert!(at("HOLD.release();") < at("drive_scan(source, keys, tok)"));
    assert!(at("resolve_observed(") < at("hold_for_start(&HOLD, held)"));
    for name in [
        "\npub fn scan_with_keys_under(",
        "\npub fn scan_stream_under(",
    ] {
        assert!(body(name).contains("HOLD.release();"), "{name}");
    }
    assert!(body("\nfn run_disc(").contains("HOLD.take()"));
    let retry = body("\nfn open_rip_image(");
    let release = retry.find("HOLD.release();").expect("released");
    assert!(release < retry.find("crate::rip_keys::drive_scan(").unwrap());
    assert!(body("\npub fn eject_source(").contains("eject_held_or(&HOLD,"));
    assert!(body("\npub fn disc_present(").contains("disc_present_with(&HOLD,"));
}

/// Close releases the held drive at once (macOS allows one open of a drive), not at the
/// idle timeout: `close_source` calls the release.
#[test]
fn close_releases_the_held_drive() {
    let ui = include_str!("ui.rs").replace("\r\n", "\n");
    let at = ui.find("fn close_source(&mut self)").expect("close_source");
    let body = &ui[at..at + ui[at..].find("\n    }\n").expect("end")];
    assert!(
        body.contains("crate::engine::release_held_drive();"),
        "{body}"
    );
}

// A fresh scan as [`fresh`]'s, off a drive that first shows `see` each command.
#[cfg(unix)]
fn seen(fx: &Fx, see: impl Fn(&[u8]) + Send + 'static) -> OpenScan {
    let (t, _fake) = FakeTransport::new();
    let sees = move |c: &[u8]| {
        see(c);
        false
    };
    let t = t
        .with_image(fx.img.image.clone())
        .rule(sees, FakeMode::Fault);
    Box::new(move |_, _, raw| {
        let drive = libfreemkv::Drive::from_transport(Box::new(t));
        let mut s = libfreemkv::DiscSession::from_drive(drive);
        s.scan(libfreemkv::ScanOptions {
            raw_copy: raw,
            ..Default::default()
        })?;
        Ok(s)
    })
}

/// A replaced image moves with the files `SIDECARS` lists, and a removed one takes them along:
/// the list names every file the engine really leaves beside an image, its undo of the name
/// change included.
#[cfg(unix)]
#[test]
fn the_list_of_sidecars_names_every_file_the_engine_leaves() {
    use std::os::unix::fs::PermissionsExt;
    let fx = bd_image(&[Some(K1)], 1);
    let dir = TempDir::new("sidecars");
    // Once the copy has the image open it is made read-only: the name change that follows can
    // then neither be written nor taken back, and the engine keeps its undo.
    let (out, full) = (dir.path().to_path_buf(), fx.img.image.len() as u64);
    let protect = move |c: &[u8]| {
        let mut files = files_under(&out);
        files.retain(|p| is_read(c) && p.extension() == Some("iso".as_ref()));
        files.retain(|p| std::fs::metadata(p).is_ok_and(|m| m.len() == full));
        for image in files {
            let read_only = std::fs::Permissions::from_mode(0o444);
            let _ = std::fs::set_permissions(image, read_only);
        }
    };
    let r = req(dir.path());
    let st = Arc::new(RunState::default());
    let f = factory(&[(Answer::Keydb, &[K1])], &Calls::default());
    let res = with_sources(f, || {
        let scan = seen(&fx, protect);
        run_disc_scanning(&r, &UiSink(st.clone()), &st, None, scan)
    });
    let log = lines(&st);
    assert!(res.is_ok(), "{res:?} {log:?}");
    let (image, _) = only_image(dir.path());
    let writable = |p: &std::path::Path| std::fs::OpenOptions::new().write(true).open(p).is_ok();
    // Root writes a read-only file all the same, and then the engine leaves no undo.
    let probes = TempDir::new("sidecars-root");
    let probe = probes.path().join("probe");
    std::fs::write(&probe, "").unwrap();
    std::fs::set_permissions(&probe, std::fs::Permissions::from_mode(0o444)).unwrap();
    if writable(&probe) {
        return;
    }
    assert!(!writable(&image), "the image was never made read-only");
    let name = image.to_string_lossy().into_owned();
    let mut left: Vec<String> = (files_under(dir.path()).iter())
        .filter(|p| **p != image)
        .map(|p| p.to_string_lossy().replacen(&name, "", 1))
        .collect();
    left.sort();
    let mut listed = SIDECARS.map(String::from);
    listed.sort();
    assert_eq!(left, listed, "{res:?} {log:?}");
}

// Gives `fx`'s disc `label`, in 16-bit characters: the volume identifier of every Primary
// Volume Descriptor (ECMA-167 3/10.1), a d-string whose last byte is its length.
fn relabel(fx: &mut Fx, label: &str) {
    let mut id = vec![16u8];
    id.extend(label.encode_utf16().flat_map(u16::to_be_bytes));
    let mut changed = 0;
    for sector in fx.img.image.chunks_mut(2048) {
        if sector[..2] == [1, 0] && sector[24..].starts_with(b"\x08FIXTURE_DISC") {
            sector[24..56].fill(0);
            sector[24..24 + id.len()].copy_from_slice(&id);
            sector[55] = id.len() as u8;
            changed += 1;
        }
    }
    assert!(changed > 0, "the fixture has no volume identifier");
}

/// A label can hold characters that hide, or turn round the text after them. No image and no
/// title file gets one into its name.
#[test]
fn a_label_puts_no_invisible_character_into_a_file_name() {
    let mut fx = bd_image(&[Some(K1)], 1);
    relabel(&mut fx, "HE\u{202e}A\u{200b}T");
    let dir = TempDir::new("invisible-label");
    let (res, st) = drive_rip(&fx, dir.path(), |r| r.raw = true);
    assert!(res.is_ok(), "{res:?} {:?}", lines(&st));
    assert_eq!(only_image(dir.path()).1, "HEAT");
    let (res, st) = drive_rip(&fx, dir.path(), to_titles);
    assert!(res.is_ok(), "{res:?} {:?}", lines(&st));
    assert_eq!(named(dir.path(), "mkv"), ["HEAT_t1.mkv"]);
}

/// A version before that one left a stopped copy under the label as the disc has it. It is
/// still gone on with, where it is.
#[test]
fn a_stopped_copy_under_the_labels_old_name_is_still_resumed() {
    const LABEL: &str = "HE\u{202e}AT";
    let mut fx = bd_image(&[Some(K1)], 1);
    relabel(&mut fx, LABEL);
    let dir = TempDir::new("old-label");
    let (res, st) = drive_rip(&fx, dir.path(), |r| r.raw = true);
    assert!(res.is_ok(), "{res:?} {:?}", lines(&st));
    let (image, _) = only_image(dir.path());
    let old = dir.path().join(format!("{LABEL}.iso"));
    if image != old {
        std::fs::rename(&image, &old).unwrap();
        std::fs::rename(fe::mapfile_path_for(&image), fe::mapfile_path_for(&old)).unwrap();
    }
    let whole = without_clip(&fx, &old, fe::SectorStatus::NonTried);
    let (res, st) = drive_rip(&fx, dir.path(), |r| r.raw = true);
    assert!(res.is_ok(), "{res:?} {:?}", lines(&st));
    assert_eq!(only_image(dir.path()).0, old);
    assert!(std::fs::read(&old).unwrap() == whole, "not finished");
}

// Whether `res` and the line `st` has on title 1 both give `kind` as the reason, in words.
fn says_why(res: Result<String, String>, st: &Arc<RunState>, kind: std::io::ErrorKind) {
    let why = describe_failure(None, kind);
    let text = res.expect_err("the title has no file");
    assert!(text.contains(&why), "{text}");
    let log = lines(st);
    let line = log.iter().find(|l| l.starts_with("Title 1: "));
    assert_eq!(line, Some(&format!("Title 1: {why}")), "{log:?}");
}

/// A title of a multi-pass rip whose file cannot be made ends with the system's reason, on the
/// result page and in the log.
#[test]
fn a_staged_title_whose_file_cannot_be_made_says_why() {
    let fx = bd_image(&[Some(K1)], 1);
    let dir = TempDir::new("no-file");
    // No file system takes this name.
    let long = "x".repeat(400);
    let (res, st) = drive_rip(&fx, dir.path(), |r| {
        to_titles(r);
        r.filename_template = long.clone();
    });
    let refused = std::fs::File::create_new(dir.path().join(format!("{long}_t1.mkv")));
    says_why(res, &st, refused.unwrap_err().kind());
}

/// The same for a library folder that somebody else made and this user may not write to.
#[cfg(unix)]
#[test]
fn a_library_folder_without_permission_is_named_as_the_reason() {
    use freemkv_engine::metadata::{MediaKind, tmdb::TmdbResult};
    use std::os::unix::fs::PermissionsExt;
    let fx = bd_image(&[Some(K1)], 1);
    let dir = TempDir::new("no-permission");
    let folder = dir.path().join("Heat (1995)");
    std::fs::create_dir(&folder).unwrap();
    let mode = |m| std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(m)).unwrap();
    mode(0o555);
    // Root writes there all the same.
    if std::fs::File::create(folder.join("probe")).is_ok() {
        return;
    }
    let (res, st) = drive_rip(&fx, dir.path(), |r| {
        to_titles(r);
        r.tv_naming = Some(TvNamingRequest {
            found: Some(TmdbResult {
                title: "Heat".into(),
                year: 1995,
                poster_url: String::new(),
                overview: String::new(),
                media_type: MediaKind::Movie,
                tmdb_id: 1,
            }),
            organize: true,
            ..Default::default()
        });
    });
    mode(0o755);
    says_why(res, &st, std::io::ErrorKind::PermissionDenied);
}

/// A drive's bring-up and scan can take a minute on a damaged disc. Those a rip makes need a
/// live drive, so this reads the wiring: each is a form that takes the Stop button's token.
#[test]
fn every_scan_a_rip_makes_listens_to_stop() {
    for (name, src) in [
        ("engine.rs", include_str!("engine.rs")),
        ("rip_keys.rs", include_str!("rip_keys.rs")),
    ] {
        let code = src.lines().filter(|l| !l.trim_start().starts_with("//"));
        for line in code {
            let mut scans = line.split(concat!("fe::", "open_scan")).skip(1);
            assert!(
                scans.all(|rest| rest.starts_with("_with(") || rest.starts_with("_from(")),
                "{name}: {line}"
            );
        }
    }
}

// freemkv#128: the Snap's sandbox refuses removable drives until its plug is connected.
#[test]
fn a_refused_write_in_the_snap_names_the_command_that_allows_removable_drives() {
    let command = "sudo snap connect freemkv:removable-media";
    assert!(permission_text(true).contains(command));
    assert!(!permission_text(false).contains("snap"));
}
