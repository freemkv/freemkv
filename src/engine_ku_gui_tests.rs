//! The GUI half of KU-F1 over a real image file (keys-upfront design §7.3): Open,
//! preflight and Run make one resolution; E7034 and the insert-the-disc Retry; the
//! same requests and verdicts as the CLI (FK3); nothing key-shaped on disk (FK10).
use super::*;
use crate::ku_fixtures::*;
use crate::rip_keys::{with_drive, with_sources};

fn req(iso: &std::path::Path, out: &std::path::Path, titles: Vec<usize>) -> RipRequest {
    RipRequest {
        source: iso.display().to_string(),
        dest_dir: out.display().to_string(),
        titles,
        title_ids: Vec::new(),
        format: "MKV".into(),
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

fn run(r: &RipRequest) -> (Result<String, String>, Arc<RunState>) {
    let st = Arc::new(RunState::default());
    let out = run_blocking(r, &UiSink(st.clone()), &st);
    (out, st)
}

// FT14 (stop design v5 §4.3, §5.5): a GUI open of an `iso://` source against a
// never-answering key service; its token is cancelled → the open "returns `Halted` ≤ 1 s;
// no key strip update". Per spec; do not change without a spec citation.
#[test]
fn gui_open_token_cancels_inflight_key_lookup() {
    let fx = bd_image(&[Some(K1)], 1);
    let dir = TempDir::new("ft14");
    let iso = fx.write(dir.path(), "disc.iso");
    let calls = Calls::default();
    let f = factory(&[(Answer::Hang, &[K1])], &calls);
    let tok = OpenToken::default();
    let stop = tok.halt.clone();
    let seen = calls.clone();
    let press = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while seen.len() == 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        stop.cancel();
        std::time::Instant::now()
    });
    let r = with_sources(f, || {
        scan_with_keys_under(
            &iso.display().to_string(),
            &KeyConfig::default(),
            &tok,
            &|_| Vec::new(),
        )
    });
    let pressed = press.join().unwrap();
    assert!(
        pressed.elapsed() <= std::time::Duration::from_secs(1),
        "Stop took too long"
    );
    assert_eq!(calls.len(), 1, "the key lookup was in flight");
    let e = r.expect_err("a stopped open yields no scan, so no key strip update");
    assert!(
        e.contains(&format!("E{}", libfreemkv::Error::Halted.code())),
        "{e}"
    );
}

// The rip's own scan of an image ends with the Stop button, and a rip with the automatic thread
// count (0) undoes an earlier rip's.
#[test]
fn a_rips_scan_stops_and_the_automatic_thread_count_comes_back() {
    let dir = TempDir::new("scan-stop");
    let iso = bd_image(&[Some(K1)], 1).write(dir.path(), "disc.iso");
    let r = req(&iso, &dir.path().join("out"), vec![0]);
    let stopped = Arc::new(RunState::default());
    stopped.cancel.store(true, Ordering::SeqCst);
    let scan = rip_scan(&r, &fe::ImageSource::from_path(&iso), &stopped);
    let code = format!("E{}", libfreemkv::Error::Halted.code());
    assert!(scan.is_err_and(|e| e.contains(&code)));

    // More threads than the automatic count ever is.
    libfreemkv::set_decrypt_threads(64);
    let _ = run(&req(&dir.path().join("absent.iso"), dir.path(), vec![0]));
    assert_ne!(libfreemkv::decrypt_threads(), 64);
}

// Stop design v5 §2.5: "The lock is taken only by the freemkv CLI/GUI and the engine
// `_with` entries"; "Deleted on success … Kept after Stop". While another process holds
// `<final>.lock` the GUI writes nothing and Stop ends the wait. Per spec.
#[test]
fn gui_iso_holds_the_artifact_lock() {
    let fx = bd_image(&[Some(K1)], 1);
    let dir = TempDir::new("gui-lock");
    let iso = fx.write(dir.path(), "disc.iso");
    let out = dir.path().join("out");
    let mut r = req(&iso, &out, Vec::new());
    r.format = "ISO image".into();
    let f = factory(&[(Answer::Keydb, &[K1])], &Calls::default());
    with_sources(f, || run(&r).0.expect("the copy"));
    let written = files_under(&out);
    let image = written
        .iter()
        .find(|p| p.extension() == Some("iso".as_ref()));
    let image = image.expect("the image").clone();
    assert!(
        !written
            .iter()
            .any(|p| p.extension() == Some("lock".as_ref())),
        "deleted on success: {written:?}"
    );

    std::fs::remove_dir_all(&out).unwrap();
    std::fs::create_dir_all(&out).unwrap();
    let never = libfreemkv::Halt::new();
    let held = libfreemkv::io::ArtifactLock::acquire(&image, &[], &never).unwrap();
    let st = Arc::new(RunState::default());
    let stop = st.clone();
    let press = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(300));
        stop.cancel.store(true, Ordering::SeqCst);
    });
    let f = factory(&[(Answer::Keydb, &[K1])], &Calls::default());
    let res = with_sources(f, || run_blocking(&r, &UiSink(st.clone()), &st));
    press.join().unwrap();
    drop(held);
    assert!(
        !image.exists(),
        "nothing written under another holder's lock: {res:?}"
    );
}

// §2.5: "Kept after Stop … where it guards the resumable artifact"; ST-I2's "progress
// kept" (§5.7) says so. A Stop that left no image keeps nothing. Per spec.
#[test]
fn a_stop_that_keeps_the_image_says_progress_kept() {
    let dir = TempDir::new("gui-kept");
    let iso = dir.path().join("Movie.iso");
    let sidecar = dir.path().join("Movie.iso.lock");
    let kept = crate::strings::get("stop.progress_kept");
    let never = libfreemkv::Halt::new();
    // (image on disk, the copy halted) → (sidecar kept, "progress kept" said). A Stop
    // pressed after the copy finished halted nothing: the op succeeded (§2.5).
    for (on_disk, halted, says) in [
        (true, true, true),
        (false, true, false),
        (true, false, false),
    ] {
        let st = Arc::new(RunState::default());
        st.cancel.store(true, Ordering::SeqCst);
        if on_disk {
            std::fs::write(&iso, b"partial").unwrap();
        }
        let lock = crate::artifact_lock::hold_iso(&iso, &never).unwrap();
        release_iso_lock(lock, &Ok("done".into()), halted, &iso, &st);
        let lines = st.lines.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let case = format!("{on_disk}/{halted}: {lines:?}");
        assert_eq!(lines.contains(&kept), says, "{case}");
        assert_eq!(sidecar.exists(), says, "{case}");
        let _ = std::fs::remove_file(&iso);
        let _ = std::fs::remove_file(&sidecar);
    }
}

// Stop design v5 §4.3, "The open token": "Both are threaded into the scan … and into the
// up-front resolution". FT15e/FT15g (a) need a live drive, so this reads the wiring.
#[test]
fn the_open_token_reaches_the_drive_scan_and_the_resolve() {
    let src = include_str!("engine.rs").replace("\r\n", "\n");
    let body = |name: &str| {
        let a = src.find(name).expect(name);
        src[a..a + src[a..].find("\n}\n").unwrap()].to_string()
    };
    let scan = body("\nfn drive_scan(");
    assert!(scan.contains("fe::open_scan_from(") && scan.contains("&tok.halt,"));
    assert!(scan.contains("&tok.progress,"), "{scan}");
    // FT15g(a): the scan itself reads the sources for a host cert, with `busy()` held there.
    let certs = scan.find("cert_sources(keys)").expect("the key sources");
    assert!(certs > scan.find("fe::open_scan_from(").unwrap(), "{scan}");
    let open = body("\npub fn scan_disc_with_keys(");
    assert!(open.contains("drive_scan(source, keys, tok)"), "{open}");
    assert!(
        open.contains("crate::rip_keys::resolve_observed("),
        "{open}"
    );
    assert!(open.contains("&tok.progress,"), "{open}");
}

// §2.5: the lock is "created at op start and held for the whole op". The drive's ISO
// and staging copy need a live drive, so this reads the wiring; the image arm runs it.
#[test]
fn gui_drive_iso_holds_the_artifact_lock() {
    let src = include_str!("engine.rs").replace("\r\n", "\n");
    let a = src
        .find("\nfn run_disc_scanning(")
        .expect("run_disc_scanning");
    let body = &src[a..a + src[a..].find("\nfn mux_staged_titles(").expect("next fn")];
    let lock = body.find("hold_iso_lock(").expect("the lock");
    assert!(
        lock < body
            .find("fe::run_with(&plan, with, sink)")
            .expect("the copy")
    );
    assert!(body.contains("release_iso_lock(lock, &res, halted,"));
}

/// FK2 (KU §2.5: "GUI open | `Titles([main])` for status. The result seeds the rip's
/// `resolve`"): Open, preflight and Start over a 3-title, 2-group image make 2 requests
/// in total, all before any output. FK10: no key or VID on disk.
#[test]
fn gui_rip_resolves_once_per_rip() {
    let fx = bd_image(&[Some(K1), Some(K2), Some(K1)], 2);
    let dir = TempDir::new("fk2");
    let iso = fx.write(dir.path(), "disc.iso");
    let out = dir.path().join("out");
    let calls = Calls::default();
    calls.watch(&out);
    let f = factory(&[(Answer::Online, &[K1, K2])], &calls);
    with_sources(f, || {
        let sc = scan_with_keys(&iso.display().to_string(), &KeyConfig::default()).unwrap();
        assert_eq!(calls.len(), 1, "Open resolves the main title's group");
        let seed = sc.keys.clone().expect("Open holds the seed set");
        let path = iso.display().to_string();
        let blocked = preflight_with_keys(&path, "/tmp", &[], Some(&seed)).unwrap();
        assert!(blocked.is_empty(), "{blocked:?}");
        assert_eq!(calls.len(), 1, "preflight asks nothing");
        // Open's own preflight judges the scan it kept, and reads no image.
        let blocked = preflight_opened(&sc, "/nonexistent/disc.iso", &[]).unwrap();
        assert!(blocked.is_empty(), "{blocked:?}");
        let mut r = req(&iso, &out, vec![0, 1, 2]);
        r.seed = Some(seed);
        let (done, _) = run(&r);
        done.expect("the rip");
    });
    assert_eq!(calls.len(), 2, "Start asks only for the group Open lacked");
    assert!(calls.all().iter().all(|c| c.outputs == 0), "asked mid-rip");
    assert_eq!(files_under(&out).len(), 3);
    assert_no_secret_on_disk(dir.path(), &[K1, K2, VID]);
}

fn drive() -> Result<libfreemkv::Disc, libfreemkv::Error> {
    Ok(drive_disc(&bd_image(&[Some(K1)], 1)))
}

fn no_drive() -> Result<libfreemkv::Disc, libfreemkv::Error> {
    Err(libfreemkv::Error::DeviceNotFound {
        path: String::new(),
    })
}

fn other_disc() -> Result<libfreemkv::Disc, libfreemkv::Error> {
    let mut d = drive_disc(&bd_image(&[Some(K2)], 1));
    d.aacs.as_mut().unwrap().disc_hash = "ab".repeat(20);
    Ok(d)
}

/// M1 (KU §4.2 "Retry does the same `open_scan` and re-open"): a Retry that fails before
/// its resolve (no drive, the wrong disc, a Stop) stays the Retry; one the key sources
/// answered does not.
#[test]
fn a_retry_that_never_resolved_stays_armed() {
    let fx = bd_image(&[Some(K1)], 1);
    let dir = TempDir::new("m1");
    let iso = fx.write(dir.path(), "capture.iso");
    sidecar(&fx, &iso, true);
    let out = dir.path().join("out");
    let mut retry = req(&iso, &out, vec![0]);
    retry.vid_from = Some("disc://".into());
    let retry_with = |scan: fn() -> Result<libfreemkv::Disc, libfreemkv::Error>, stop: bool| {
        let calls = Calls::default();
        let f = factory(&[(Answer::OnlineNeedsVid, &[K1])], &calls);
        let st = Arc::new(RunState::default());
        st.cancel.store(stop, Ordering::SeqCst);
        let r = with_drive(scan, || {
            with_sources(f, || run_blocking(&retry, &UiSink(st.clone()), &st))
        });
        (r, st.needs_disc.load(Ordering::SeqCst))
    };
    let (r, armed) = retry_with(no_drive, false);
    assert!(r.is_err() && armed, "no drive: {r:?}");
    let (r, armed) = retry_with(other_disc, false);
    assert!(r.is_err() && armed, "the wrong disc: {r:?}");
    let (r, armed) = retry_with(drive, true);
    assert!(r.is_err() && armed, "a Stop: {r:?}");
    let (r, armed) = retry_with(drive, false);
    assert!(r.is_ok() && !armed, "the disc's VID finished it: {r:?}");
}

/// FK11 (KU §4.2 GUI row: “An "Insert the disc" prompt … and Retry”, no picker):
/// the E7034 text and the insert-the-disc step, flagged for the shell; Retry scans the
/// drive (no key call) and makes the one more request, with the VID (KS-16).
#[test]
fn gui_surfaces_e7034_then_retry_finishes() {
    use libfreemkv::spec::keys::KS_29_VID_FROM_MEDIA;
    assert!(KS_29_VID_FROM_MEDIA.text.contains("from the media"));
    let fx = bd_image(&[Some(K1)], 1);
    let dir = TempDir::new("fk11");
    let iso = fx.write(dir.path(), "capture.iso");
    sidecar(&fx, &iso, true);
    let out = dir.path().join("out");
    let path = iso.display().to_string();
    // A Start with no Open (a staged ISO's mux): one request, then E7034 and Retry.
    let calls = Calls::default();
    let f = factory(&[(Answer::OnlineNeedsVid, &[K1])], &calls);
    let (done, st) = with_sources(f, || run(&req(&iso, &out, vec![0])));
    let msg = done.unwrap_err();
    assert!(msg.contains(&explain(7034)), "{msg}");
    assert!(msg.contains(&insert_disc_retry()), "{msg}");
    assert!(
        st.needs_disc.load(Ordering::SeqCst),
        "the shell offers Retry"
    );
    assert_eq!(calls.len(), 1);
    assert!(files_under(&out).is_empty(), "before any output");
    // Open already knows; Start is then the Retry: "at most one more resolve, now with
    // the VID" (KU §4.2), after a drive scan with no key call.
    let calls = Calls::default();
    let f = factory(&[(Answer::OnlineNeedsVid, &[K1])], &calls);
    with_sources(f, || {
        let sc = scan_with_keys(&path, &KeyConfig::default()).unwrap();
        assert!(sc.needs_disc && sc.keys.is_none(), "{sc:?}");
        let mut retry = req(&iso, &out, vec![0]);
        retry.vid_from = Some("disc://".into());
        crate::rip_keys::take_scanned_with();
        let (done, _) = with_drive(drive, || run(&retry));
        done.expect("Retry with the disc");
        // Its drive scan may ask the same source for a host certificate.
        let asked = crate::rip_keys::take_scanned_with();
        assert_eq!(asked, [vec!["online"]]);
    });
    let vids: Vec<_> = calls.all().iter().map(|c| c.vid).collect();
    assert_eq!(vids, vec![None, Some(VID)], "Open, then Retry with the VID");
    assert_eq!(files_under(&out).len(), 1);
    assert_no_secret_on_disk(dir.path(), &[K1, VID]);
}

/// M4 (KU §4.3 "GUI multipass: staged raw ISO → mux | Yes | The set from Start is reused for
/// the mux (`open_image_with(Known)` or `Seeded`)"; J14 no rescan): the staged image's
/// playlists are unreadable, yet every title muxes from the drive's scan, 0 requests.
#[test]
fn a_staged_mux_reuses_the_rips_set_and_the_drive_scan() {
    let fx = bd_image(&[Some(K1), Some(K2)], 2);
    let dir = TempDir::new("m4");
    let iso = fx.write(dir.path(), "staged.iso");
    sidecar(&fx, &iso, false);
    let mut bytes = std::fs::read(&iso).unwrap();
    let playlists = &fx.metadata[..fx.metadata.len() - 1];
    for &(start, n) in playlists {
        bytes[start as usize * 2048..(start + n) as usize * 2048].fill(0);
    }
    std::fs::write(&iso, bytes).unwrap();
    let calls = Calls::default();
    let scope = libfreemkv::keys::KeyScope::Titles(vec![0, 1]);
    let set = resolve(&fx, scope, &[(Answer::Keydb, &[K1, K2])], &calls).unwrap();
    let out = dir.path().join("out");
    let st = Arc::new(RunState::default());
    let f = factory(&[(Answer::Keydb, &[K1, K2])], &calls);
    let r = req(&iso, &out, vec![0, 1]);
    let path = iso.display().to_string();
    let done = with_sources(f, || {
        mux_staged_titles(
            &r,
            &path,
            rescan(&fx),
            set,
            &[0, 1],
            "DISC",
            &UiSink(st.clone()),
            &st,
        )
    });
    done.expect("both titles mux from the drive's scan");
    assert_eq!(calls.len(), 1, "only Start's resolve asked");
    assert_eq!(files_under(&out).len(), 2);
}

// ── No rip replaces a file that is already there ──

// Every file under `out`, relative and `/`-separated, in name order.
fn names_in(out: &std::path::Path) -> Vec<String> {
    let name = |p: std::path::PathBuf| {
        let p = p.strip_prefix(out).unwrap().to_string_lossy().into_owned();
        p.replace('\\', "/")
    };
    let mut names: Vec<String> = files_under(out).into_iter().map(name).collect();
    names.sort();
    names
}

const EARLIER: &[u8] = b"an earlier rip";

// Marks every file under `out` as an earlier rip's, and lists them.
fn mark_earlier(out: &std::path::Path) -> Vec<String> {
    let names = names_in(out);
    for name in &names {
        std::fs::write(out.join(name), EARLIER).unwrap();
    }
    names
}

// The files under `out` beside `earlier`, all of which must still be the earlier rip's.
fn added(out: &std::path::Path, earlier: &[String]) -> Vec<String> {
    for name in earlier {
        let now = std::fs::read(out.join(name)).unwrap_or_default();
        assert_eq!(now, EARLIER, "{name} was replaced");
    }
    let mut names = names_in(out);
    names.retain(|n| !earlier.contains(n));
    names
}

// Rips `titles` of the two-title image `iso` into `out`; the run's log.
fn rip_two(r: &RipRequest) -> Vec<String> {
    let f = factory(&[(Answer::Keydb, &[K1, K2])], &Calls::default());
    let (done, st) = with_sources(f, || run(r));
    done.expect("the rip");
    st.lines.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

// The number is one for the whole run, and free for all of it: title 1's own name is free
// the second time, title 2's is not.
#[test]
fn a_second_rip_of_a_disc_is_numbered_not_written_over_the_first() {
    let fx = bd_image(&[Some(K1), Some(K2)], 2);
    let dir = TempDir::new("numbered");
    let (iso, out) = (fx.write(dir.path(), "disc.iso"), dir.path().join("out"));
    let r = req(&iso, &out, vec![0, 1]);
    rip_two(&r);
    let first = names_in(&out);
    let label = first[0]
        .strip_suffix("_t1.mkv")
        .expect("title 1")
        .to_string();
    assert_eq!(
        first,
        [format!("{label}_t1.mkv"), format!("{label}_t2.mkv")]
    );
    std::fs::remove_file(out.join(&first[0])).unwrap();
    for n in [2, 3] {
        let earlier = mark_earlier(&out);
        let log = rip_two(&r);
        let want = [1, 2].map(|t| format!("{label}_t{t} ({n}).mkv"));
        assert_eq!(added(&out, &earlier), want, "{log:?}");
        let said = log.iter().filter(|l| l.contains(&format!("({n})")));
        let said: Vec<_> = said.filter(|l| l.contains("already exists")).collect();
        assert_eq!(said.len(), 1, "said once: {log:?}");
    }
}

// One disc's label can be the title another disc was named by, in another case: on macOS and
// Windows that is the same file.
#[test]
fn a_label_that_is_an_earlier_discs_title_does_not_replace_it() {
    use freemkv_engine::metadata::{MediaKind, tmdb::TmdbResult};
    let fx = bd_image(&[Some(K1), Some(K2)], 2);
    let label = match fx.disc.volume_id.as_str() {
        "" => "disc".to_string(),
        id => sanitize_label(id),
    };
    let title = match label == label.to_uppercase() {
        true => label.to_lowercase(),
        false => label.to_uppercase(),
    };
    assert_ne!(title, label);
    let found = TmdbResult {
        title: title.clone(),
        year: 2000,
        poster_url: String::new(),
        overview: String::new(),
        media_type: MediaKind::Movie,
        tmdb_id: 1,
    };
    // Matched on TMDB as the first disc was, and not matched at all.
    for found in [Some(found), None] {
        let dir = TempDir::new("same-but-case");
        let (iso, out) = (fx.write(dir.path(), "disc.iso"), dir.path().join("out"));
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(out.join(format!("{title}_t1.mkv")), EARLIER).unwrap();
        let mut r = req(&iso, &out, vec![0]);
        r.tv_naming = Some(TvNamingRequest {
            found,
            ..Default::default()
        });
        let log = rip_two(&r);
        let new = added(&out, &[format!("{title}_t1.mkv")]);
        assert_eq!(new, [format!("{label}_t1 (2).mkv")], "{log:?}");
    }
}

// Track files are named by the library, so a title's folder carries the number; a title
// whose tracks go straight into the output folder gets a folder then.
#[test]
fn a_second_rip_to_track_files_never_replaces_the_first_ones() {
    let fx = bd_image(&[Some(K1), Some(K2)], 2);
    let dir = TempDir::new("numbered-tracks");
    let iso = fx.write(dir.path(), "disc.iso");
    for (titles, folders) in [
        (vec![0, 1], vec!["t01 (2)", "t02 (2)"]),
        (vec![0], vec!["t01 (2)"]),
    ] {
        let out = dir.path().join(format!("out{}", titles.len()));
        let mut r = req(&iso, &out, titles);
        r.format = "Selected titles → separate track files".into();
        rip_two(&r);
        let earlier = mark_earlier(&out);
        assert!(!earlier.is_empty() && earlier.iter().all(|n| !n.contains("(2)")));
        let log = rip_two(&r);
        let mut used: Vec<String> = (added(&out, &earlier).iter())
            .map(|n| {
                n.split_once('/')
                    .map_or("", |(folder, _)| folder)
                    .to_string()
            })
            .collect();
        used.dedup();
        assert_eq!(used, folders, "{log:?}");
    }
}

// ── "Overwrite existing files" on: the disc's own names replace what is there ──

// Whether `name` under `out` still holds what `mark_earlier` put there.
fn is_earlier(out: &std::path::Path, name: &str) -> bool {
    std::fs::read(out.join(name)).is_ok_and(|now| now == EARLIER)
}

// Track files too, in a folder named after the disc.
#[test]
fn overwrite_on_replaces_the_files_of_the_same_disc() {
    let fx = bd_image(&[Some(K1), Some(K2)], 2);
    let label = sanitize_label(&fx.disc.volume_id);
    for format in ["MKV", "Selected titles → separate track files"] {
        for titles in [vec![0, 1], vec![0]] {
            let dir = TempDir::new("overwrite-same");
            let (iso, out) = (fx.write(dir.path(), "disc.iso"), dir.path().join(&label));
            let mut r = req(&iso, &out, titles);
            r.format = format.into();
            r.force = true;
            rip_two(&r);
            let first = mark_earlier(&out);
            let log = rip_two(&r);
            assert_eq!(names_in(&out), first, "{format}: {log:?}");
            for name in &first {
                assert!(!is_earlier(&out, name), "{format}: {name} {log:?}");
            }
        }
    }
}

// From an image the library names tracks after the playlist, and many discs have a `00800.mpls`:
// in a folder that is not named after this one they may be another's, so the switch changes
// nothing there.
#[test]
fn overwrite_on_never_replaces_the_tracks_of_another_disc() {
    let fx = bd_image(&[Some(K1), Some(K2)], 2);
    for titles in [vec![0, 1], vec![0]] {
        let dir = TempDir::new("overwrite-tracks");
        let (iso, out) = (fx.write(dir.path(), "disc.iso"), dir.path().join("out"));
        let mut r = req(&iso, &out, titles);
        r.format = "Selected titles → separate track files".into();
        r.force = true;
        rip_two(&r);
        let earlier = mark_earlier(&out);
        let log = rip_two(&r);
        let new = added(&out, &earlier);
        assert!(!new.is_empty(), "{log:?}");
        assert!(new.iter().all(|n| n.contains(" (2)/")), "{new:?}");
    }
}

// The progress page's output row is the folder the tracks go to, number included.
#[test]
fn a_track_rip_shows_the_folder_it_writes() {
    let fx = bd_image(&[Some(K1), Some(K2)], 2);
    let dir = TempDir::new("shown-tracks");
    let (iso, out) = (fx.write(dir.path(), "disc.iso"), dir.path().join("out"));
    let mut r = req(&iso, &out, vec![0]);
    r.format = "Selected titles → separate track files".into();
    for folder in ["", "t01 (2)/"] {
        let f = factory(&[(Answer::Keydb, &[K1, K2])], &Calls::default());
        let (done, st) = with_sources(f, || run(&r));
        assert!(done.is_ok(), "{done:?}");
        let shown = st.output_target.lock().unwrap().clone();
        let want = format!("{}/{folder} (per-track files)", out.display());
        assert_eq!(shown, Some(want));
    }
}

// A title whose file cannot be made: the log gives the system's reason, not a code of no error.
#[test]
fn a_title_whose_file_cannot_be_made_says_why_in_the_log() {
    let fx = bd_image(&[Some(K1), Some(K2)], 2);
    let dir = TempDir::new("no-file");
    let (iso, out) = (fx.write(dir.path(), "disc.iso"), dir.path().join("out"));
    let mut r = req(&iso, &out, vec![0]);
    // No file system takes this name.
    r.filename_template = "x".repeat(400);
    let f = factory(&[(Answer::Keydb, &[K1, K2])], &Calls::default());
    let (done, st) = with_sources(f, || run(&r));
    assert!(done.is_err(), "{done:?}");
    let refused = std::fs::File::create_new(out.join(format!("{}_t1.mkv", r.filename_template)));
    let why = describe_failure(None, refused.unwrap_err().kind());
    let log = st.lines.lock().unwrap().clone();
    assert!(log.contains(&format!("Title 1: {why}")), "{log:?}");
}

// Two discs of one film: the title's file is the other disc's, so it stays whatever the
// switch says; only a file under this disc's own label is replaced.
#[test]
fn overwrite_on_replaces_the_label_s_file_and_never_the_title_s() {
    use freemkv_engine::metadata::{MediaKind, tmdb::TmdbResult};
    let fx = bd_image(&[Some(K1), Some(K2)], 2);
    let label = match fx.disc.volume_id.as_str() {
        "" => "disc".to_string(),
        id => sanitize_label(id),
    };
    let other_case = match label == label.to_uppercase() {
        true => label.to_lowercase(),
        false => label.to_uppercase(),
    };
    // The title's file, and the file this disc writes beside it.
    for (title, own) in [
        ("The Film", format!("{label}_t1.mkv")),
        // The label's own name is that file in another case: still the other disc's.
        (other_case.as_str(), format!("{label}_t1 (2).mkv")),
    ] {
        let dir = TempDir::new("overwrite-film");
        let (iso, out) = (fx.write(dir.path(), "disc.iso"), dir.path().join("out"));
        std::fs::create_dir_all(&out).unwrap();
        let theirs = format!("{title}_t1.mkv");
        std::fs::write(out.join(&theirs), EARLIER).unwrap();
        let mut r = req(&iso, &out, vec![0]);
        r.force = true;
        r.tv_naming = Some(TvNamingRequest {
            found: Some(TmdbResult {
                title: title.into(),
                year: 2000,
                poster_url: String::new(),
                overview: String::new(),
                media_type: MediaKind::Movie,
                tmdb_id: 1,
            }),
            ..Default::default()
        });
        for again in [false, true] {
            if again {
                assert!(!is_earlier(&out, &own), "{own}");
                std::fs::write(out.join(&own), EARLIER).unwrap();
            }
            let log = rip_two(&r);
            let mut want = vec![theirs.clone(), own.clone()];
            want.sort();
            assert_eq!(names_in(&out), want, "{log:?}");
            assert!(is_earlier(&out, &theirs), "{theirs} {log:?}");
            assert!(!is_earlier(&out, &own), "{own} {log:?}");
        }
    }
}

// An image to an ISO: with the switch on, `{label}.iso` is written anew.
#[test]
fn overwrite_on_replaces_a_decrypted_image() {
    let fx = bd_image(&[Some(K1), Some(K2)], 2);
    let dir = TempDir::new("overwrite-iso");
    let (iso, out) = (fx.write(dir.path(), "disc.iso"), dir.path().join("out"));
    let mut r = req(&iso, &out, Vec::new());
    r.format = "Whole disc → ISO image".into();
    r.force = true;
    rip_two(&r);
    let images = || -> Vec<String> {
        let mut names = names_in(&out);
        names.retain(|n| n.ends_with(".iso"));
        names
    };
    let first = images();
    let whole = std::fs::read(out.join(&first[0])).unwrap();
    let _ = std::fs::remove_file(fe::mapfile_path_for(&out.join(&first[0])));
    std::fs::write(out.join(&first[0]), EARLIER).unwrap();
    let log = rip_two(&r);
    assert_eq!(images(), first, "{log:?}");
    assert!(std::fs::read(out.join(&first[0])).unwrap() == whole);
}

// An image decrypted to an ISO again: the first result stays, with its mapfile or without.
#[test]
fn a_second_decrypted_image_is_numbered() {
    let fx = bd_image(&[Some(K1), Some(K2)], 2);
    for mapped in [true, false] {
        let dir = TempDir::new("numbered-iso");
        let (iso, out) = (fx.write(dir.path(), "disc.iso"), dir.path().join("out"));
        let mut r = req(&iso, &out, Vec::new());
        r.format = "Whole disc → ISO image".into();
        rip_two(&r);
        let image = |n: &String| n.ends_with(".iso");
        let first = names_in(&out).into_iter().find(image).expect("the image");
        let map = fe::mapfile_path_for(&out.join(&first));
        if !mapped {
            let _ = std::fs::remove_file(&map);
        }
        let before = std::fs::read(out.join(&first)).unwrap();
        let log = rip_two(&r);
        assert!(std::fs::read(out.join(&first)).unwrap() == before);
        let second = format!("{} (2).iso", first.trim_end_matches(".iso"));
        let names = names_in(&out);
        assert!(
            names.contains(&second),
            "mapped {mapped}: {names:?} {log:?}"
        );
    }
}

// The app numbers its images, so the source can be one of the names a run would take. It is
// never the output, called by its name or by a link to it.
#[test]
fn an_image_is_never_copied_into_itself() {
    let fx = bd_image(&[Some(K1), Some(K2)], 2);
    for (force, linked) in [(false, false), (false, true), (true, false), (true, true)] {
        let what = format!("force {force}, linked {linked}");
        let dir = TempDir::new("into-itself");
        let (iso, out) = (fx.write(dir.path(), "disc.iso"), dir.path().join("out"));
        let mut r = req(&iso, &out, Vec::new());
        r.format = "Whole disc → ISO image".into();
        r.raw = true;
        rip_two(&r);
        rip_two(&r);
        let mut images = names_in(&out);
        images.retain(|n| n.ends_with(".iso"));
        let [second, first] = &images[..] else {
            panic!("{what}: {images:?}")
        };
        let label = first.trim_end_matches(".iso");
        assert_eq!(second, &format!("{label} (2).iso"), "{what}");
        // With the switch on the plain name is taken only when it is spelled the same.
        if force {
            let other = match label == label.to_uppercase() {
                true => label.to_lowercase(),
                false => label.to_uppercase(),
            };
            for ext in ["iso", "iso.mapfile"] {
                let (from, to) = (format!("{label}.{ext}"), format!("{other}.{ext}"));
                std::fs::rename(out.join(from), out.join(to)).unwrap();
            }
        }
        let second = out.join(second);
        let map_path = fe::mapfile_path_for(&second);
        let read = || {
            (
                std::fs::read(&second).unwrap(),
                std::fs::read(&map_path).unwrap(),
            )
        };
        let before = read();
        let source = match linked {
            true => {
                let link = dir.path().join("link.iso");
                std::fs::hard_link(&second, &link).unwrap();
                link
            }
            false => second.clone(),
        };
        r.source = source.display().to_string();
        r.force = force;
        let log = rip_two(&r);
        assert!(read() == before, "{what}: the source changed {log:?}");
        let third = format!("{label} (3).iso");
        assert!(names_in(&out).contains(&third), "{what}: {log:?}");
        // One that a stopped copy left is refused, and stays as it was.
        if !linked {
            let mut map = fe::Mapfile::load(&map_path).unwrap();
            let (start, count) = fx.clip(1);
            let (at, len) = (u64::from(start) * 2048, u64::from(count) * 2048);
            map.record(at, len, fe::SectorStatus::NonTried).unwrap();
            map.flush().unwrap();
            drop(map);
            let (before, names) = (read(), names_in(&out));
            let f = factory(&[(Answer::Keydb, &[K1, K2])], &Calls::default());
            let (Err(why), _) = with_sources(f, || run(&r)) else {
                panic!("{what}: a cut image was copied")
            };
            assert!(why.starts_with("E6022"), "{what}: {why}");
            assert!(read() == before, "{what}: the source changed");
            assert_eq!(names_in(&out), names, "{what}");
        }
    }
}

// The titles of a multi-pass rip, muxed from its staged image, follow the same rule.
#[test]
fn a_second_staged_mux_is_numbered_too() {
    let fx = bd_image(&[Some(K1), Some(K2)], 2);
    let dir = TempDir::new("numbered-staged");
    let (iso, out) = (fx.write(dir.path(), "staged.iso"), dir.path().join("out"));
    let r = req(&iso, &out, vec![0, 1]);
    let path = iso.display().to_string();
    let mux = || {
        let scope = libfreemkv::keys::KeyScope::Titles(vec![0, 1]);
        let from = [(Answer::Keydb, &[K1, K2][..])];
        let set = resolve(&fx, scope, &from, &Calls::default()).unwrap();
        let st = Arc::new(RunState::default());
        let sink = UiSink(st.clone());
        let done = with_sources(factory(&from, &Calls::default()), || {
            mux_staged_titles(&r, &path, rescan(&fx), set, &[0, 1], "DISC", &sink, &st)
        });
        done.expect("both titles mux");
    };
    mux();
    let earlier = mark_earlier(&out);
    assert_eq!(earlier, ["DISC_t1.mkv", "DISC_t2.mkv"]);
    mux();
    let new = added(&out, &earlier);
    assert_eq!(new, ["DISC_t1 (2).mkv", "DISC_t2 (2).mkv"]);
}

// Stopped while its file is being written, a title off an image, or a container, leaves what
// it has: the file stays, and the log and the result say where it is.
#[test]
fn a_conversion_stopped_in_the_middle_keeps_its_partial_file() {
    let fx = bd_image(&[Some(K1), Some(K2)], 2);
    for container in [false, true] {
        let dir = TempDir::new("partial-kept");
        let (mut source, out) = (dir.path().join("clip.mpg"), dir.path().join("out"));
        match container {
            true => crate::lossy::mpg_source_fixture(&source),
            false => source = fx.write(dir.path(), "disc.iso"),
        }
        // What a mux leaves that Stop ends after its output opened.
        let halfway = |plan: &fe::Plan| {
            std::fs::write(plan.dest.trim_start_matches("mkv://"), b"half a film")?;
            Ok(libfreemkv::MuxOutcome {
                completed: false,
                halted: true,
                output_opened: true,
                bytes_written: 11,
                errors: 0,
                lost_bytes: 0,
                streams: 1,
                undelivered_streams: Vec::new(),
            })
        };
        TEST_MUX.with(|t| *t.borrow_mut() = Some(Box::new(halfway)));
        let f = factory(&[(Answer::Keydb, &[K1, K2])], &Calls::default());
        let (done, st) = with_sources(f, || run(&req(&source, &out, vec![0])));
        TEST_MUX.with(|t| *t.borrow_mut() = None);
        let log = st.lines.lock().unwrap().clone();
        let files = names_in(&out);
        assert_eq!(files.len(), 1, "container {container}: {done:?} {log:?}");
        let kept = std::fs::read(out.join(&files[0])).unwrap();
        assert_eq!(kept, b"half a film");
        let said = format!(
            "cancelled — partial output kept: {}/{}",
            out.display(),
            files[0]
        );
        assert!(log.iter().any(|l| l.ends_with(&said)), "{said}: {log:?}");
        let text = done.expect("a Stop is no failure");
        assert!(
            text.starts_with("Cancelled") && text.contains("partial"),
            "{text}"
        );
    }
}

// A mux that ends unfinished with no Stop is a failed title (E9078), and its file is taken back.
#[test]
fn a_mux_that_ends_unfinished_without_a_stop_fails_and_keeps_no_file() {
    let fx = bd_image(&[Some(K1), Some(K2)], 2);
    for container in [false, true] {
        let dir = TempDir::new("unfinished");
        let (mut source, out) = (dir.path().join("clip.mpg"), dir.path().join("out"));
        match container {
            true => crate::lossy::mpg_source_fixture(&source),
            false => source = fx.write(dir.path(), "disc.iso"),
        }
        let unfinished = |plan: &fe::Plan| {
            std::fs::write(plan.dest.trim_start_matches("mkv://"), b"half a film")?;
            Ok(libfreemkv::MuxOutcome {
                completed: false,
                halted: false,
                output_opened: true,
                bytes_written: 11,
                errors: 0,
                lost_bytes: 0,
                streams: 1,
                undelivered_streams: Vec::new(),
            })
        };
        TEST_MUX.with(|t| *t.borrow_mut() = Some(Box::new(unfinished)));
        let f = factory(&[(Answer::Keydb, &[K1, K2])], &Calls::default());
        let (done, _) = with_sources(f, || run(&req(&source, &out, vec![0])));
        TEST_MUX.with(|t| *t.borrow_mut() = None);
        let text = done.expect_err("an unfinished mux is a failure");
        assert!(
            text.contains(&explain(9078)) || text.contains("E9078"),
            "{text}"
        );
        assert_eq!(
            names_in(&out),
            Vec::<String>::new(),
            "container {container}"
        );
    }
}

/// FT2 (§2.5): a raw disc→ISO rip with auto_eject ejects on the scan's own handle once
/// the read is done: the one open is the scan, and LoEj reaches that handle.
#[test]
fn disc_iso_rip_ejects_on_the_held_handle() {
    use libfreemkv::test_util::FakeTransport;
    let fx = bd_image(&[None], 1);
    let dir = TempDir::new("ft2-iso");
    let (t, fake) = FakeTransport::new();
    let t = t.with_image(fx.img.image.clone());
    let mut r = req(std::path::Path::new("disc://"), dir.path(), vec![]);
    r.source = "disc://".into();
    r.format = "Whole disc → ISO image".into();
    r.raw = true;
    r.auto_eject = true;
    let state = Arc::new(RunState::default());
    let mut opens = 0;
    let res = run_disc_scanning(&r, &UiSink(state.clone()), &state, None, |_, _, raw| {
        opens += 1;
        let drive = libfreemkv::Drive::from_transport(Box::new(t));
        let mut s = libfreemkv::DiscSession::from_drive(drive);
        let opts = libfreemkv::ScanOptions {
            raw_copy: raw,
            ..Default::default()
        };
        s.scan(opts)?;
        Ok(s)
    });
    let lines = state
        .lines
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    assert!(res.is_ok(), "{res:?} {lines:?}");
    assert_eq!(opens, 1, "the scan's open is the only one");
    let eject = |c: &[u8]| c[0] == 0x1B && c[4] & 0x03 == 0x02;
    assert_eq!(fake.count(eject), 1, "{lines:?}");
    assert!(lines.iter().any(|l| l == "ejected test"), "{lines:?}");
    assert_eq!(fake.live_handles(), 0);
}

/// FT4 (stop design §2.6): through the GUI worker a Stop reads Stopped; a stall timeout
/// (E9073) or a `Halted` with no Stop reads Failed. A Stop while "Finishing…" after
/// every title is written stays a cancel (user decision).
#[test]
fn gui_worker_stop_renders_stopped_and_timed_out_renders_failed() {
    let dir = TempDir::new("ft4");
    let r = || req(&dir.path().join("disc.iso"), dir.path(), vec![0]);
    let run = |res: Result<String, String>, stop: bool| {
        let st = Arc::new(RunState::default());
        start_rip_with(r(), st.clone(), move |_, _, st| {
            st.cancel.store(stop, Ordering::SeqCst);
            res
        })
        .join()
        .expect("worker");
        assert!(st.finished.load(Ordering::Acquire));
        let outcome = *st.outcome.lock().unwrap_or_else(|e| e.into_inner());
        let lines = st.lines.lock().unwrap_or_else(|e| e.into_inner()).clone();
        (crate::ui::result_heading(outcome), outcome, lines)
    };
    let halted = format!("{}", libfreemkv::Error::Halted);
    let (heading, outcome, _) = run(Err(halted.clone()), true);
    assert_eq!(outcome, RunOutcome::Cancelled);
    assert_eq!(heading, crate::strings::get("gui.result.cancelled"));
    assert_eq!(run(Err(halted), false).1, RunOutcome::Failed);

    let e = libfreemkv::Error::TimedOut {
        op: "artifact_lock",
    };
    let iso = dir.path().join("Movie.iso");
    let text = crate::artifact_lock::lock_failed(&e, &iso).expect("E9073 text");
    let (heading, outcome, lines) = run(Err(text.clone()), false);
    assert_eq!(outcome, RunOutcome::Failed);
    assert_eq!(heading, crate::strings::get("gui.result.nothing"));
    assert!(lines.contains(&text), "{lines:?}");

    let (_, outcome, _) = run(Ok("2 titles written".into()), true);
    assert_eq!(outcome, RunOutcome::Cancelled, "Stop while Finishing…");
}

/// M2 (KU §2.3 step 13 "Halt is checked before each piece, probe and request"): a Stop
/// during the up-front resolve is a cancel, never a failure; any other error still fails.
#[test]
fn a_stop_during_the_resolve_reads_as_cancelled() {
    let halted = format!("{}", libfreemkv::Error::Halted);
    let (text, verdict) = run_verdict(Err(halted.clone()), true);
    assert_eq!(verdict, RunOutcome::Cancelled);
    assert_eq!(text, crate::strings::get("rip.interrupted"));
    assert_eq!(run_verdict(Err(halted), false).1, RunOutcome::Failed);
    assert_eq!(
        run_verdict(Ok("done".into()), true).1,
        RunOutcome::Cancelled
    );
    assert_eq!(
        run_verdict(Ok("done".into()), false).1,
        RunOutcome::Completed
    );
}

/// FK3 (KU §7.3): the GUI reaches the shared table's requests and verdicts, the same
/// table the CLI's test checks.
#[test]
fn cli_and_gui_same_requests_same_verdicts() {
    for case in fk3_cases() {
        let dir = TempDir::new(case.name);
        let iso = case.image(dir.path());
        let calls = Calls::default();
        let out = dir.path().join("out");
        let r = req(&iso, &out, vec![0, 1][..case.clips.len()].to_vec());
        let (done, _) = with_sources(case.sources(&calls), || run(&r));
        assert_eq!(calls.len(), case.requests, "{}: {done:?}", case.name);
        match (case.code, done) {
            (None, done) => assert!(done.is_ok(), "{}: {done:?}", case.name),
            (Some(c), Err(msg)) => {
                assert_eq!(named_code(&msg), Some(c), "{}: {msg}", case.name)
            }
            (Some(_), Ok(s)) => panic!("{}: refused expected, got {s}", case.name),
        }
    }
}

/// FK7 (KU §2.5 “GUI "Keep encrypted", GUI `raw_copy`”): a raw disc copy scans with
/// `raw_copy` and makes no key request; the drive half is covered by `rip_keys`.
#[test]
fn a_raw_gui_copy_asks_no_key_source() {
    assert_eq!(
        disc_copy_scope(OutKind::IsoImage, true),
        libfreemkv::keys::KeyScope::None
    );
    let whole = libfreemkv::keys::KeyScope::WholeDisc;
    assert_eq!(disc_copy_scope(OutKind::IsoImage, false), whole);
    assert_eq!(disc_copy_scope(OutKind::DecryptedFolder, true), whole);
}

// A recheck whose key lookup fails (a key service down, a keydb unreadable) gives that
// failure as its verdict, not a definitive missing-key "Cannot rip".
#[test]
fn a_failed_key_lookup_in_the_recheck_is_the_verdict() {
    let fx = bd_image(&[Some(K1), Some(K1)], 1);
    let dir = TempDir::new("recheck-lookup-fails");
    let iso = fx.write(dir.path(), "disc.iso").display().to_string();
    let f = factory(&[(Answer::Unavailable, &[K1])], &Calls::default());
    let (set, verdict) = preflight_ticked(&iso, &[0, 1], None, f, &libfreemkv::Halt::new());
    assert!(set.is_none());
    let reason = verdict.expect_err("the lookup failed; no verdict about the keys");
    assert!(reason.starts_with('E'), "{reason}");
}

// A run keeps only a final "no key" for the next Start, with what it was asked for: not a
// service failure, a lookup that never asked the service it has, or a Stop.
#[test]
fn only_a_final_missing_key_of_a_run_is_kept() {
    let fx = bd_image(&[Some(K1)], 1);
    let dir = TempDir::new("run-refusal");
    let iso = fx.write(dir.path(), "disc.iso");
    let service = "https://keys.test/decode";
    for (n, (answer, url, stop, kept)) in [
        (Answer::Keydb, "", false, true),
        (Answer::Online, service, false, true),
        (Answer::Keydb, service, false, false),
        (Answer::RateLimited, service, false, false),
        (Answer::Unavailable, service, false, false),
        (Answer::Keydb, "", true, false),
    ]
    .into_iter()
    .enumerate()
    {
        for format in ["MKV", "ISO image"] {
            let mut r = req(&iso, &dir.path().join("out"), vec![0]);
            r.format = format.into();
            r.keys.keyserver_url = url.into();
            let st = Arc::new(RunState::default());
            st.cancel.store(stop, Ordering::SeqCst);
            let f = factory(&[(answer, &[])], &Calls::default());
            let done = with_sources(f, || run_blocking(&r, &UiSink(st.clone()), &st));
            let said = done.unwrap_err();
            let refusal = st.refusal.lock().unwrap().take();
            assert_eq!(refusal.is_some(), kept, "{n} {format}: {said}");
            if let Some(refusal) = refusal {
                assert_eq!(refusal.text, said);
                assert_eq!(refusal.titles, vec![0]);
                assert_eq!(refusal.whole, format == "ISO image");
                assert_eq!(refusal.asked, KeySnapshot::of(&r.keys));
                assert_eq!(refusal.source, source_state(&r.source));
            }
        }
    }
}

// Start rips from the scan Open showed while the image's file is the same, and from a new one
// when another image took its place: the ticked titles are checked against that one. Only
// a file system without change times (FAT, exFAT) has every image scanned anew.
#[test]
fn start_uses_the_scan_of_open_only_while_the_image_is_unchanged() {
    let fx = bd_image(&[Some(K1), Some(K1)], 1);
    let dir = TempDir::new("kept-scan");
    let iso = fx.write(dir.path(), "disc.iso");
    let out = dir.path().join("out");
    let path = iso.display().to_string();
    // The scan of a file written a moment ago is not used again.
    std::thread::sleep(std::time::Duration::from_millis(4200));
    let open = || {
        let sc = scan_with_keys(&path, &KeyConfig::default()).unwrap();
        let mut r = req(&iso, &out, vec![1]);
        r.title_ids = sc.title_ids.clone();
        r.seed = sc.keys.clone();
        r.scan = sc.scan.clone();
        r
    };
    let f = factory(&[(Answer::Keydb, &[K1])], &Calls::default());
    with_sources(f, || {
        let r = open();
        let titles = |scan: &fe::ImageScan| scan.disc().titles.as_ptr();
        let kept = r.scan.as_ref().expect("Open keeps its scan");
        let shown = kept.0.lock().unwrap().as_ref().map(titles);
        let st = Arc::new(RunState::default());
        let scan = rip_scan(&r, &fe::ImageSource::from_path(&iso), &st).unwrap();
        assert!(Some(titles(&scan)) == shown, "the scan shown");
        let scope = libfreemkv::keys::KeyScope::Titles(vec![1]);
        let opened = open_rip_image(&r, scan, scope, &UiSink(st.clone()), &st).unwrap();
        assert!(opened.prescanned, "scanned again");
        assert_eq!(opened.disc.titles.len(), 2);
        drop(opened);
        run(&open()).0.expect("the rip");
        assert_eq!(files_under(&out).len(), 1);

        let r = open();
        std::fs::write(&iso, &bd_image(&[Some(K1)], 1).img.image).unwrap();
        let said = run(&r).0.expect_err("the ticked title is gone");
        assert!(said.contains("no longer on the disc"), "{said}");
        assert_eq!(files_under(&out).len(), 1, "nothing more written");
    });
}
