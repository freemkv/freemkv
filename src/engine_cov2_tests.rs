//! The GUI's per-title drive loop past its reopen, over fake drives: `TEST_REOPEN` answers
//! each title's reopen once the real one (a device path no machine has) fails.
use super::*;
use crate::ku_fixtures::*;
use crate::rip_keys::with_sources;
use libfreemkv::test_util::FakeTransport;
use std::cell::Cell;
use std::rc::Rc;

const SRC: &str = "disc:///dev/fmkv-cov2-no-such-drive";
const TRACKS: &str = "Selected titles → separate track files";

fn req(out: &std::path::Path, format: &str, titles: Vec<usize>) -> RipRequest {
    RipRequest {
        source: SRC.into(),
        dest_dir: out.display().to_string(),
        titles,
        title_ids: Vec::new(),
        format: format.into(),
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

fn lines(st: &Arc<RunState>) -> Vec<String> {
    st.lines.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

// A title muxed live off the drive never replaces the file of an earlier rip.
#[test]
fn a_second_live_rip_is_numbered() {
    let fx = bd_image(&[Some(K1)], 1);
    let dir = TempDir::new("cov2-numbered");
    let out = dir.path().join("out");
    let r = req(&out, "MKV", vec![0]);
    let (res, log, _) = rip(&r, &fx, fx.img.image.clone());
    assert!(res.is_ok(), "{res:?} {log:?}");
    let first = files_under(&out).pop().expect("the title");
    std::fs::write(&first, b"an earlier rip").unwrap();
    let (res, log, _) = rip(&r, &fx, fx.img.image.clone());
    assert!(res.is_ok(), "{res:?} {log:?}");
    assert_eq!(std::fs::read(&first).unwrap(), b"an earlier rip");
    let stem = first.file_stem().unwrap().to_string_lossy();
    let second = out.join(format!("{stem} (2).mkv"));
    assert!(second.is_file(), "{:?} {log:?}", files_under(&out));
}

// Off a drive the library names track files after the disc, not the playlist: they are known
// again all the same, and the second rip's go to a numbered folder.
#[test]
fn a_second_live_rip_to_track_files_is_numbered() {
    let fx = bd_image(&[Some(K1)], 1);
    let dir = TempDir::new("cov2-tracks");
    let out = dir.path().join("out");
    let r = req(&out, "Selected titles → separate track files", vec![0]);
    let (res, log, _) = rip(&r, &fx, fx.img.image.clone());
    assert!(res.is_ok(), "{res:?} {log:?}");
    let first = files_under(&out);
    assert!(!first.is_empty(), "{log:?}");
    for file in &first {
        std::fs::write(file, b"an earlier rip").unwrap();
    }
    let (res, log, _) = rip(&r, &fx, fx.img.image.clone());
    assert!(res.is_ok(), "{res:?} {log:?}");
    for file in &first {
        assert_eq!(std::fs::read(file).unwrap(), b"an earlier rip", "{file:?}");
    }
    let new = files_under(&out).len() - first.len();
    assert_eq!(new, files_under(&out.join("t01 (2)")).len(), "{log:?}");
    assert!(new > 0, "{log:?}");
}

// A drive serving `image`, scanned with no key call.
fn session(image: Vec<u8>, raw: bool) -> Result<libfreemkv::DiscSession, libfreemkv::Error> {
    let (t, _fake) = FakeTransport::new();
    let drive = libfreemkv::Drive::from_transport(Box::new(t.with_image(image)));
    let mut s = libfreemkv::DiscSession::from_drive(drive);
    s.scan(libfreemkv::ScanOptions {
        raw_copy: raw,
        ..Default::default()
    })?;
    Ok(s)
}

// Run the drive rip `r` over `first`, each title's reopen answered by `reopen`; the result,
// the run's log and how many reopens were asked.
fn rip(
    r: &RipRequest,
    first: &Fx,
    reopen: Vec<u8>,
) -> (Result<String, String>, Vec<String>, usize) {
    let st = Arc::new(RunState::default());
    let asked = Rc::new(Cell::new(0usize));
    let counted = asked.clone();
    let open = move || {
        counted.set(counted.get() + 1);
        session(reopen.clone(), false)
    };
    let (res, log) = rip_opening(r, first, &st, Box::new(open));
    (res, log, asked.get())
}

// [`rip`] into the run `st`, each title's reopen answered by `open`.
fn rip_opening(
    r: &RipRequest,
    first: &Fx,
    st: &Arc<RunState>,
    open: Box<TestReopen>,
) -> (Result<String, String>, Vec<String>) {
    TEST_REOPEN.with(|t| *t.borrow_mut() = Some(open));
    let image = first.img.image.clone();
    let scan = move |_: libfreemkv::DeviceTarget, certs: crate::rip_keys::Sources, raw: bool| {
        crate::rip_keys::record_scan(&certs);
        session(image, raw)
    };
    let f = factory(
        &[(Answer::Keydb, &[K1, K2]), (Answer::Online, &[K1, K2])],
        &Calls::default(),
    );
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        with_sources(f, || {
            run_disc_scanning(r, &UiSink(st.clone()), st, None, scan)
        })
    }));
    TEST_REOPEN.with(|t| *t.borrow_mut() = None);
    let res = res.unwrap_or_else(|p| std::panic::resume_unwind(p));
    (res, lines(st))
}

// The rip's scan and each title's reopen may ask the sources the keys come from for a host
// certificate, in the same order.
#[test]
fn every_drive_scan_of_a_rip_gets_the_key_sources() {
    let fx = bd_image(&[Some(K1), Some(K2)], 2);
    let dir = TempDir::new("cov2-certs");
    let r = req(&dir.path().join("out"), "MKV", vec![0, 1]);
    crate::rip_keys::take_scanned_with();
    let (res, log, reopened) = rip(&r, &fx, fx.img.image.clone());
    assert!(res.is_ok(), "{res:?} {log:?}");
    assert_eq!(reopened, 2);
    let asked = crate::rip_keys::take_scanned_with();
    assert_eq!(asked, vec![vec!["keydb", "online"]; 3]);
}

// Stopped while its file is being written, a title off the drive leaves what it has: the file
// stays, and the log and the result say so.
#[test]
fn a_title_stopped_in_the_middle_keeps_its_partial_file() {
    let fx = bd_image_sized(&[(Some(K1), 1600)], 1);
    let dir = TempDir::new("cov2-partial");
    let out = dir.path().join("out");
    let r = req(&out, "MKV", vec![0]);
    let st = Arc::new(RunState::default());
    let (start, count) = fx.clip(0);
    let (stop, written) = (st.clone(), out.clone());
    // Stop is pressed at the first read of the clip's second half.
    let halfway = move |c: &[u8]| {
        let lba = || u32::from_be_bytes([c[2], c[3], c[4], c[5]]);
        let late =
            matches!(c[0], 0x28 | 0xA8) && (start + count / 2..start + count).contains(&lba());
        let begun = || !files_under(&written).is_empty();
        if late && !stop.cancel.load(Ordering::SeqCst) && begun() {
            // The titles' writer runs beside the reads: wait until it has written to the file the
            // run reserved, then let the Stop reach the mux before another sector comes.
            let empty = |p: &std::path::PathBuf| std::fs::metadata(p).is_ok_and(|m| m.len() == 0);
            let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
            while files_under(&written).iter().all(empty) && std::time::Instant::now() < until {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            stop.cancel.store(true, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_secs(2));
        }
        false
    };
    let (t, _fake) = FakeTransport::new();
    let t = t.with_image(fx.img.image.clone());
    let mut drive = Some(t.rule(halfway, libfreemkv::test_util::FakeMode::Fault));
    let open = move || {
        let t = drive.take().expect("one reopen");
        let mut s =
            libfreemkv::DiscSession::from_drive(libfreemkv::Drive::from_transport(Box::new(t)));
        s.scan(libfreemkv::ScanOptions::default())?;
        Ok(s)
    };
    let (res, log) = rip_opening(&r, &fx, &st, Box::new(open));
    assert!(st.cancel.load(Ordering::SeqCst), "never read: {res:?}");
    let files = files_under(&out);
    assert_eq!(files.len(), 1, "{files:?} {res:?} {log:?}");
    let kept = format!(
        "title 1 cancelled — partial output kept: {}/{}",
        out.display(),
        files[0].file_name().unwrap().to_string_lossy()
    );
    assert!(log.contains(&kept), "{log:?}");
    let text = res.expect("a Stop is no failure");
    assert!(text.contains("1 partial file kept"), "{text}");
}

// `fx`'s image with one byte of its title-key file changed: the same layout, another disc.
fn other_disc(fx: &Fx) -> Vec<u8> {
    let mut image = fx.img.image.clone();
    let (lba, _) = *fx.metadata.last().expect("the title-key file");
    let at = lba as usize * 2048;
    let key = image[at..at + 2048]
        .windows(16)
        .position(|w| w.iter().all(|&b| b == 0xEE))
        .expect("an encrypted unit key");
    image[at + key] ^= 0xFF;
    image
}

// Whether a title's mux off its reopened drive began: the engine logs it before it reads.
fn mux_began(log: &[String]) -> bool {
    log.iter().any(|l| l.starts_with("mux: disc title "))
}

// The reopened drive holds the same disc: the title muxes under its own number.
#[test]
fn a_reopened_title_muxes_under_its_number() {
    let fx = bd_image(&[Some(K1)], 1);
    let dir = TempDir::new("cov2-same");
    let out = dir.path().join("out");
    let r = req(&out, "MKV", vec![0]);
    let (res, log, asked) = rip(&r, &fx, fx.img.image.clone());
    assert!(res.is_ok(), "{res:?} {log:?}");
    assert_eq!(asked, 1, "{res:?} {log:?}");
    assert!(mux_began(&log), "{log:?}");
    let files = files_under(&out);
    assert_eq!(files.len(), 1, "{files:?} {log:?}");
    let shown = files[0].file_name().unwrap().to_string_lossy().into_owned();
    assert!(shown.ends_with("_t1.mkv"), "{shown}");
    assert!(
        log.iter()
            .any(|l| l.starts_with("title 1 -> ") && l.ends_with(&shown)),
        "{log:?}"
    );
    assert_eq!(audio_tracks(&files[0]), [("eng".to_string(), true)]);
}

// The rip's default audio language reaches a title muxed live off its reopened drive.
#[test]
fn the_default_audio_language_reaches_a_live_title() {
    let fx = bd_image_langs(&[Some(K1)], 1, &ENG_DEU);
    let dir = TempDir::new("cov2-default-lang");
    let out = dir.path().join("out");
    let mut r = req(&out, "MKV", vec![0]);
    r.default_audio_language = Some("deu".into());
    let (res, log, _) = rip(&r, &fx, fx.img.image.clone());
    assert!(res.is_ok(), "{res:?} {log:?}");
    let files = files_under(&out);
    assert_eq!(files.len(), 1, "{files:?} {log:?}");
    assert_eq!(audio_tracks(&files[0]), german_default());
}

// Two titles to track files, each reopened into its own subfolder.
#[test]
fn reopened_titles_demux_one_after_another() {
    let fx = bd_image(&[Some(K1), Some(K2)], 2);
    let dir = TempDir::new("cov2-demux");
    let out = dir.path().join("out");
    let r = req(&out, TRACKS, vec![0, 1]);
    let (res, log, asked) = rip(&r, &fx, fx.img.image.clone());
    assert!(res.is_ok(), "{res:?} {log:?}");
    assert_eq!(asked, 2, "one reopen per title: {res:?} {log:?}");
    for n in [1, 2] {
        let done = format!("title {n} -> ");
        assert!(log.iter().any(|l| l.starts_with(&done)), "{log:?}");
        let written = files_under(&out.join(format!("t{n:02}")));
        let tracks: Vec<_> = written
            .iter()
            .filter(|p| p.extension() == Some("pcm".as_ref()))
            .collect();
        assert_eq!(tracks.len(), 1, "title {n}: {written:?} {log:?}");
        assert!(std::fs::metadata(tracks[0]).unwrap().len() > 0);
    }
}

// A reopen that lists fewer titles refuses the missing one by name, and writes nothing.
#[test]
fn a_reopen_missing_the_picked_title_says_so() {
    let two = bd_image(&[Some(K1), Some(K2)], 2);
    let one = bd_image(&[Some(K1)], 1);
    let dir = TempDir::new("cov2-fewer");
    let r = req(&dir.path().join("out"), "MKV", vec![1]);
    let (res, log, asked) = rip(&r, &two, one.img.image.clone());
    assert!(res.is_err(), "{log:?}");
    assert_eq!(asked, 1);
    assert!(
        log.iter()
            .any(|l| l.starts_with("Title 2 ") && l.contains("no longer on the disc")),
        "{log:?}"
    );
}

// A reopen that finds another disc refuses the rip's keys for it before its mux begins (the
// library would refuse them too, but only once the title's mux is under way).
#[test]
fn a_reopen_of_another_disc_is_refused() {
    let fx = bd_image(&[Some(K1)], 1);
    let dir = TempDir::new("cov2-other");
    let out = dir.path().join("out");
    let r = req(&out, "MKV", vec![0]);
    let (res, log, asked) = rip(&r, &fx, other_disc(&fx));
    assert!(res.is_err(), "{log:?}");
    assert_eq!(asked, 1);
    let refusal = format!("Title 1: {}", explain(libfreemkv::error::E_DECRYPT_FAILED));
    assert!(log.contains(&refusal), "{log:?}");
    assert!(!mux_began(&log), "{log:?}");
    assert!(files_under(&out).is_empty(), "{:?}", files_under(&out));
}

#[test]
fn every_disc_format_has_a_name() {
    use libfreemkv::DiscFormat as F;
    assert_eq!(format_name(&F::Fmts), "4K UHD (AACS 2.1 FMTS)");
    assert_eq!(format_name(&F::BluRay), "Blu-ray");
    assert_eq!(format_name(&F::HdDvd), "HD-DVD");
    assert_eq!(format_name(&F::Dvd), "DVD");
    assert_eq!(
        format_name(&F::Unknown),
        crate::strings::get("disc.format_unknown")
    );
}

// Ejects and the media check over a fake drive and a device path no machine has: each eject
// ends in one log line saying what happened, and the check in no disc.
#[test]
fn ejects_and_the_media_check_touch_no_real_drive() {
    let st = Arc::new(RunState::default());
    let sink = UiSink(st.clone());
    eject_device("/dev/fmkv-cov2-no-such-drive", &sink);
    let said = lines(&st);
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].starts_with("eject skipped"), "{said:?}");
    let is_eject = |c: &[u8]| c[0] == 0x1B && c[4] & 0x03 == 0x02;
    let held = |t: Box<dyn libfreemkv::scsi::ScsiTransport>| {
        libfreemkv::DiscSession::from_drive(libfreemkv::Drive::from_transport(t))
    };
    let (t, fake) = FakeTransport::new();
    eject_disc(held(Box::new(t)), &sink);
    assert_eq!(fake.count(is_eject), 1);
    let said = lines(&st);
    assert_eq!(said.len(), 2, "{said:?}");
    assert!(said[1].starts_with("ejected "), "{said:?}");
    // A drive that refuses the eject is named as a failure, not passed over.
    let (t, _fake) = FakeTransport::new();
    let refuses = t.rule(is_eject, libfreemkv::test_util::FakeMode::Fault);
    eject_disc(held(Box::new(refuses)), &sink);
    let said = lines(&st);
    assert_eq!(said.len(), 3, "{said:?}");
    assert!(said[2].starts_with("eject failed: "), "{said:?}");
    // A name no test opens: on macOS a drive being opened may have a disc, and tests run together.
    let never_opened = "disc:///dev/fmkv-cov2-never-opened";
    assert_ne!(registry_disc_present(never_opened), Some(true));
}
