use super::*;
use std::time::Duration;

#[test]
fn aggregate_handle_waits_for_every_library_service() {
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let mut releases = Vec::new();
    let mut tasks: Vec<LibraryTask> = Vec::new();
    for name in ["test-index", "test-quick", "test-deep", "test-remux"] {
        let (tx, rx) = std::sync::mpsc::channel();
        releases.push(tx);
        let started = started_tx.clone();
        tasks.push((
            name,
            Box::new(move || {
                started.send(()).unwrap();
                rx.recv().unwrap();
            }),
        ));
    }
    let group = start_tasks(tasks).unwrap();
    for _ in 0..4 {
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    }
    for release in releases.iter().take(3) {
        release.send(()).unwrap();
    }
    assert!(
        !group.is_finished(),
        "the fourth worker still owns its state"
    );
    releases[3].send(()).unwrap();
    group.join().unwrap();
}

#[test]
fn dirs_fall_back_to_where_rips_are_filed() {
    let mut c = Config {
        output_dir: "/media".into(),
        ..Config::default()
    };
    let d = dirs(&c);
    assert_eq!(d.library, PathBuf::from("/media"));
    assert_eq!(d.isos, None);
    assert!(!d.iso_subfolders);
    c.movie_dir = "movies".into();
    c.iso_dir = "isos".into();
    let d = dirs(&c);
    assert_eq!(d.library, PathBuf::from("/media/movies"));
    assert_eq!(d.isos, Some(PathBuf::from("/media/isos")));
    c.library_dir = "/lib".into();
    c.library_iso_dir = "/src".into();
    c.library_iso_subfolders = true;
    assert_eq!(
        dirs(&c),
        Dirs {
            library: "/lib".into(),
            tv: Some(Path::new(&c.output_dir).join(&c.tv_dir)),
            isos: Some("/src".into()),
            iso_subfolders: true
        }
    );
}

fn dirs_in(t: &Path) -> Dirs {
    Dirs {
        library: t.join("lib"),
        tv: None,
        isos: Some(t.join("isos")),
        iso_subfolders: false,
    }
}

#[test]
fn an_empty_library_beside_isos_blocks_new_mkvs() {
    let t = tempfile::tempdir().unwrap();
    let d = dirs_in(t.path());
    std::fs::create_dir_all(&d.library).unwrap();
    std::fs::create_dir_all(d.isos.as_ref().unwrap()).unwrap();
    std::fs::write(d.isos.as_ref().unwrap().join("A (2000).iso"), b"x").unwrap();
    let lib = Library::open(&t.path().join("cfg"), &t.path().join("logs"));
    lib.index_now(&d);
    assert!(lib.queue_block(&d, true).unwrap().contains("empty"));
    assert_eq!(
        lib.queue_block(&d, false),
        None,
        "replacing is not creating"
    );
    std::fs::create_dir(d.library.join("Something")).unwrap();
    lib.index_now(&d);
    assert_eq!(lib.queue_block(&d, true), None);
}

#[test]
fn a_scan_that_began_before_a_remux_landed_does_not_undo_it() {
    let t = tempfile::tempdir().unwrap();
    let d = dirs_in(t.path());
    std::fs::create_dir_all(d.library.join("Other")).unwrap();
    std::fs::create_dir_all(d.isos.as_ref().unwrap()).unwrap();
    std::fs::write(d.isos.as_ref().unwrap().join("A (2000).iso"), b"x").unwrap();
    let lib = Library::open(&t.path().join("cfg"), &t.path().join("logs"));
    lib.index_now(&d);
    let landed_at = lib.landed.load(Ordering::SeqCst);
    let scan = lib.scan(&d);
    let target = d.library.join("A (2000)/A (2000).mkv");
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    std::fs::write(
        &target,
        probe::testmkv::mkv("freemkv 1.0.0", Some(60.0), Some(58), true),
    )
    .unwrap();
    lib.note_landed(&target, None);
    lib.commit_scan(scan, landed_at);
    let snap = lib.snapshot();
    assert!(snap.sigs.contains_key(&target), "the landed sig survives");
    assert!(snap.rows.iter().any(|r| r.mkv.as_ref() == Some(&target)));
}

#[test]
fn an_empty_library_folder_does_not_erase_the_audits() {
    let t = tempfile::tempdir().unwrap();
    let d = dirs_in(t.path());
    let mkv = d.library.join("A/A.mkv");
    std::fs::create_dir_all(mkv.parent().unwrap()).unwrap();
    std::fs::create_dir_all(d.isos.as_ref().unwrap()).unwrap();
    std::fs::write(
        &mkv,
        probe::testmkv::mkv("freemkv 1.0.0", Some(60.0), Some(58), true),
    )
    .unwrap();
    let lib = Library::open(&t.path().join("cfg"), &t.path().join("logs"));
    lib.index_now(&d);
    let sig = FileSig::stat(&mkv).unwrap();
    let report = probe::audit_fast(&mkv).unwrap();
    lib.audits.record_fast(&mkv, sig, report, 1);
    std::fs::remove_dir_all(d.library.join("A")).unwrap();
    lib.index_now(&d);
    assert!(
        lib.audits.report(&mkv, sig).is_some(),
        "an empty folder may be an unmounted share"
    );
}

#[test]
fn an_unmounted_tv_folder_keeps_its_audits_and_an_idle_rescan_changes_nothing() {
    let t = tempfile::tempdir().unwrap();
    let d = Dirs {
        tv: Some(t.path().join("tv")),
        ..dirs_in(t.path())
    };
    let bytes = probe::testmkv::mkv("freemkv 1.0.0", Some(60.0), Some(58), true);
    let film = d.library.join("A/A.mkv");
    let gone = d.library.join("B/B.mkv");
    let episode = t.path().join("tv/Show/Season 01/Show - S01E01.mkv");
    for mkv in [&film, &gone, &episode] {
        std::fs::create_dir_all(mkv.parent().unwrap()).unwrap();
        std::fs::write(mkv, &bytes).unwrap();
    }
    std::fs::create_dir_all(d.isos.as_ref().unwrap()).unwrap();
    let lib = Library::open(&t.path().join("cfg"), &t.path().join("logs"));
    lib.index_now(&d);
    let before = lib.index_generation();
    lib.rescan(&d);
    assert_eq!(lib.index_generation(), before, "nothing moved");
    let sigs = [&gone, &episode].map(|mkv| {
        let sig = FileSig::stat(mkv).unwrap();
        let report = probe::audit_fast(mkv).unwrap();
        lib.audits.record_fast(mkv, sig, report, 1);
        sig
    });
    std::fs::remove_dir_all(t.path().join("tv")).unwrap();
    std::fs::remove_dir_all(d.library.join("B")).unwrap();
    lib.index_now(&d);
    assert!(lib.audits.report(&episode, sigs[1]).is_some(), "unmounted");
    assert!(lib.audits.report(&gone, sigs[0]).is_none(), "really gone");
}

#[test]
fn a_restart_keeps_every_stored_audit_until_a_file_is_really_gone() {
    let t = tempfile::tempdir().unwrap();
    let d = Dirs {
        library: t.path().join("media/movies"),
        tv: None,
        isos: Some(t.path().join("media/iso")),
        iso_subfolders: false,
    };
    let cfg = t.path().join("config");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::create_dir_all(d.isos.as_ref().unwrap()).unwrap();
    std::fs::write(
        d.isos.as_ref().unwrap().join("2 Fast 2 Furious (2003).iso"),
        b"x",
    )
    .unwrap();
    let bytes = probe::testmkv::mkv("freemkv 1.0.0", Some(60.0), Some(58), true);
    let names = [
        "2 Fast 2 Furious (2003)/2 Fast 2 Furious (2003).mkv",
        "Constantine (2005)/Constantine (2005).mkv",
        "Dune (1984)/Dune (1984).mkv",
        "Dune (2021)/Dune (2021).mkv",
        // Two cuts, neither the feature: an ambiguous row with no MKV of its own.
        "Alien (1979)/Alien Theatrical.mkv",
        "Alien (1979)/Alien Director.mkv",
    ];
    let mut stored = Vec::new();
    {
        let audits = audit::Audits::open(&cfg);
        for n in names {
            let p = d.library.join(n);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, &bytes).unwrap();
            let sig = FileSig::stat(&p).unwrap();
            audits.record_fast(&p, sig, probe::audit_fast(&p).unwrap(), 1);
            stored.push((p, sig));
        }
    }
    let lib = Library::open(&cfg, &t.path().join("logs"));
    lib.set_deep_enabled(true);
    // The audit worker's first refill can run before the indexer's first scan.
    lib.refill_audits();
    lib.index_now(&d);
    lib.refill_audits();
    lib.index_now(&d);
    let reopened = audit::Audits::open(&cfg);
    for (p, sig) in &stored {
        assert!(
            reopened.report(p, *sig).is_some(),
            "{} kept its audit",
            p.display()
        );
    }
    let (gone, gone_sig) = stored[1].clone();
    std::fs::remove_file(&gone).unwrap();
    lib.index_now(&d);
    assert!(
        lib.audits.report(&gone, gone_sig).is_none(),
        "a deleted file loses it"
    );
    assert!(lib.audits.report(&stored[0].0, stored[0].1).is_some());
    assert!(lib.audits.report(&stored[4].0, stored[4].1).is_some());
}

#[test]
fn orphaned_partials_are_swept_but_the_running_one_is_kept() {
    let t = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(t.path().join("cfg")).unwrap();
    let d = dirs_in(t.path());
    let a = d.library.join("A");
    std::fs::create_dir_all(&a).unwrap();
    std::fs::write(a.join("A.mkv.partial"), b"half").unwrap();
    std::fs::write(a.join("A.mkv"), b"whole").unwrap();
    let b = d.library.join("B");
    std::fs::create_dir_all(&b).unwrap();
    std::fs::write(b.join("B.mkv.partial"), b"running").unwrap();
    let lib = Library::open(&t.path().join("cfg"), &t.path().join("logs"));
    lib.queue.add(vec![queue::NewJob {
        title: "B".into(),
        iso: "/i/B.iso".into(),
        target: b.join("B.mkv"),
        replace: false,
    }]);
    lib.queue.claim_next().unwrap();
    assert_eq!(lib.sweep_partials(&d), 1);
    assert!(!a.join("A.mkv.partial").exists());
    assert!(a.join("A.mkv").exists());
    assert!(
        b.join("B.mkv.partial").exists(),
        "the running job's partial stays"
    );
}

#[test]
fn the_console_is_a_bounded_ring() {
    let t = tempfile::tempdir().unwrap();
    let lib = Library::open(t.path(), t.path());
    for i in 0..(CONSOLE_LINES + 5) {
        lib.console(1, LineKind::Out, format!("line {i}"));
    }
    let all = lib.console_since(0);
    assert_eq!(all.len(), CONSOLE_LINES);
    assert_eq!(all[0].text, "line 5");
    let tail = lib.console_since(all[all.len() - 2].seq);
    assert_eq!(tail.len(), 1);
}

#[test]
fn a_log_name_cannot_leave_the_log_folder() {
    let t = tempfile::tempdir().unwrap();
    let lib = Library::open(t.path(), &t.path().join("logs"));
    let p = lib.log_path("../../etc/passwd");
    assert_eq!(p.parent(), Some(t.path().join("logs").as_path()));
}

#[cfg(unix)]
#[test]
fn an_incomplete_scan_keeps_what_it_could_not_list_unless_it_is_gone() {
    use std::os::unix::fs::PermissionsExt as _;
    let t = tempfile::tempdir().unwrap();
    let d = dirs_in(t.path());
    std::fs::create_dir_all(d.isos.as_ref().unwrap()).unwrap();
    let bytes = probe::testmkv::mkv("freemkv 1.0.0", Some(60.0), Some(58), true);
    for name in ["A", "B", "C"] {
        let dir = d.library.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{name}.mkv")), &bytes).unwrap();
    }
    let lib = Library::open(&t.path().join("cfg"), &t.path().join("logs"));
    lib.index_now(&d);
    let (b, c) = (d.library.join("B"), d.library.join("C"));
    let lock = |p: &Path, mode| {
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap()
    };
    lock(&b, 0o0);
    if std::fs::read_dir(&b).is_ok() {
        lock(&b, 0o755);
        return; // root reads anything
    }
    lib.rescan(&d);
    let snap = lib.snapshot();
    assert!(snap.incomplete);
    let b_mkv = b.join("B.mkv");
    assert!(
        snap.mkvs.iter().any(|m| m.path == b_mkv),
        "kept from before"
    );
    assert!(snap.sigs.contains_key(&b_mkv), "with its earlier signature");
    std::fs::remove_dir_all(&c).unwrap();
    lib.rescan(&d);
    let snap = lib.snapshot();
    lock(&b, 0o755);
    assert!(snap.mkvs.iter().any(|m| m.path == b_mkv));
    assert!(
        !snap.mkvs.iter().any(|m| m.path == c.join("C.mkv")),
        "NotFound is gone"
    );
}

#[test]
fn a_landed_remux_turns_its_iso_only_row_into_a_remux_row_and_queues_its_audit() {
    let t = tempfile::tempdir().unwrap();
    let d = dirs_in(t.path());
    std::fs::create_dir_all(d.library.join("Other")).unwrap();
    std::fs::create_dir_all(d.isos.as_ref().unwrap()).unwrap();
    std::fs::write(d.isos.as_ref().unwrap().join("A (2000).iso"), b"x").unwrap();
    let lib = Library::open(&t.path().join("cfg"), &t.path().join("logs"));
    lib.index_now(&d);
    let target = d.library.join("A (2000)/A (2000).mkv");
    let row = |lib: &Library| {
        lib.snapshot()
            .rows
            .iter()
            .find(|r| r.target.as_ref() == Some(&target))
            .cloned()
            .unwrap()
    };
    assert_eq!(row(&lib).kind, RowKind::IsoOnly);
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    std::fs::write(
        &target,
        probe::testmkv::mkv("freemkv 1.0.0", Some(60.0), Some(58), true),
    )
    .unwrap();
    lib.note_landed(&target, Some("freemkv 1.0.0".into()));
    let r = row(&lib);
    assert_eq!((r.kind, r.mkv.as_ref()), (RowKind::Remux, Some(&target)));
    let snap = lib.snapshot();
    assert!(
        snap.mkvs
            .iter()
            .any(|m| m.path == target && m.title == "A (2000)")
    );
    assert!(lib.audits.is_queued(&target));
    let sig = FileSig::stat(&target).unwrap();
    assert_eq!(
        lib.probes.cached_stamp(&target, sig),
        Some(Some("freemkv 1.0.0".into()))
    );
}

#[test]
fn the_title_log_round_trips_and_reads_old_lines() {
    let line = log_line(LineKind::Warn, "two\nlines\rhere");
    assert_eq!(line.matches('\n').count(), 0);
    let text = format!(
        "{line}\nplain legacy line\n5\tmystery\tbody\n{}",
        log_line(LineKind::Err, "tab\tinside")
    );
    let lines = parse_log(&text);
    assert_eq!(lines.len(), 4);
    assert_eq!(
        (lines[0].kind, lines[0].text.as_str()),
        (LineKind::Warn, "two lines here")
    );
    assert!(lines[0].ts > 0);
    assert_eq!(
        (lines[1].kind, lines[1].ts, lines[1].text.as_str()),
        (LineKind::Out, 0, "plain legacy line")
    );
    assert_eq!(
        (lines[2].kind, lines[2].ts, lines[2].text.as_str()),
        (LineKind::Out, 5, "body")
    );
    assert_eq!(
        (lines[3].kind, lines[3].text.as_str()),
        (LineKind::Err, "tab\tinside")
    );
    assert_eq!(lines[3].seq, 4);
}

#[test]
fn source_match_survives_library_reopen() {
    let t = tempfile::tempdir().unwrap();
    let iso = t.path().join("Castaway.iso");
    let lib = Library::open(t.path(), &t.path().join("logs"));
    let media = crate::server::planner::MediaMetadata {
        title: "Cast Away".into(),
        year: 2000,
        tmdb_id: 8358,
        kind: Some(crate::server::planner::MediaKind::Movie),
        ..Default::default()
    };
    let saved = lib.match_store().unwrap().save(&iso, 0, media).unwrap();
    drop(lib);
    let reopened = Library::open(t.path(), &t.path().join("logs"));
    assert_eq!(reopened.source_match(&iso).unwrap(), Some(saved));
    assert_eq!(
        reopened.source_match(&t.path().join("other.iso")).unwrap(),
        None
    );
}

#[test]
fn source_match_corruption_is_not_a_missing_match() {
    let t = tempfile::tempdir().unwrap();
    std::fs::write(t.path().join("library-matches.json"), b"broken").unwrap();
    let lib = Library::open(t.path(), &t.path().join("logs"));
    assert!(lib.source_match(&t.path().join("source.iso")).is_err());
}

#[test]
fn an_unmatched_iso_row_counts_only_the_isos_it_collides_with() {
    let t = tempfile::tempdir().unwrap();
    let d = dirs_in(t.path());
    std::fs::create_dir_all(d.library.join("Kept")).unwrap();
    std::fs::create_dir_all(d.isos.as_ref().unwrap()).unwrap();
    for name in ["Heat (1995)", "Heat", "Other (2001)", "Third (2002)"] {
        std::fs::write(d.isos.as_ref().unwrap().join(format!("{name}.iso")), b"x").unwrap();
    }
    let lib = Library::open(&t.path().join("cfg"), &t.path().join("logs"));
    lib.index_now(&d);
    let listing = lib.listing(&d);
    let per_iso: Vec<_> = listing
        .rows
        .iter()
        .filter(|r| r.key.starts_with("source:"))
        .collect();
    assert_eq!(per_iso.len(), 2, "one row for each colliding Heat ISO");
    for row in per_iso {
        assert_eq!(row.note, Some(RowNote::SeveralIsos { count: 2 }));
    }
}

#[test]
fn queueing_many_rows_writes_the_queue_once() {
    let t = tempfile::tempdir().unwrap();
    let d = dirs_in(t.path());
    std::fs::create_dir_all(d.library.join("Kept")).unwrap();
    std::fs::create_dir_all(d.isos.as_ref().unwrap()).unwrap();
    for name in ["A (2001)", "B (2002)", "C (2003)"] {
        std::fs::write(d.isos.as_ref().unwrap().join(format!("{name}.iso")), b"x").unwrap();
    }
    let lib = Library::open(&t.path().join("cfg"), &t.path().join("logs"));
    lib.index_now(&d);
    let before = lib.queue.generation();
    assert_eq!(lib.enqueue(&d, |_| true), 3);
    assert_eq!(
        lib.queue.generation(),
        before + 1,
        "one queue write per request"
    );
    let titles: Vec<_> = lib
        .queue
        .snapshot()
        .jobs
        .into_iter()
        .map(|j| j.title)
        .collect();
    assert_eq!(titles, ["A (2001)", "B (2002)", "C (2003)"]);
}

#[test]
fn a_recorded_target_that_is_gone_makes_no_row_wherever_it_was_recorded() {
    let t = tempfile::tempdir().unwrap();
    let d = dirs_in(t.path());
    std::fs::create_dir_all(&d.library).unwrap();
    std::fs::create_dir_all(d.isos.as_ref().unwrap()).unwrap();
    let cfg = t.path().join("cfg");
    std::fs::create_dir_all(&cfg).unwrap();
    let iso = d.isos.as_ref().unwrap().join("A (2000).iso");
    std::fs::write(&iso, b"x").unwrap();
    let inside = d.library.join("A (2000)").join("A (2000).mkv");
    let outside = t.path().join("elsewhere").join("B (2001).mkv");
    links::record(&cfg, &inside, &iso).unwrap();
    links::record(&cfg, &outside, &iso).unwrap();
    let lib = Library::open(&cfg, &t.path().join("logs"));
    lib.rescan(&d);
    let snap = lib.snapshot();
    assert!(!snap.mkvs.iter().any(|m| m.path == inside));
    assert!(!snap.mkvs.iter().any(|m| m.path == outside));
    std::fs::create_dir_all(outside.parent().unwrap()).unwrap();
    std::fs::write(&outside, b"x").unwrap();
    lib.rescan(&d);
    assert!(lib.snapshot().mkvs.iter().any(|m| m.path == outside));
}

fn hanging_stat(_: &Path) -> std::io::Result<()> {
    std::thread::sleep(std::time::Duration::from_secs(3));
    Ok(())
}

fn refused_stat(p: &Path) -> std::io::Result<()> {
    if p.ends_with("missing.mkv") {
        Err(std::io::ErrorKind::NotFound.into())
    } else {
        Err(std::io::ErrorKind::PermissionDenied.into())
    }
}

#[test]
fn recorded_targets_are_checked_under_one_deadline_and_only_not_found_drops() {
    let hung = vec![PathBuf::from("/h1/a.mkv"), PathBuf::from("/h2/b.mkv")];
    let started = std::time::Instant::now();
    let found = check_targets(
        hung.clone(),
        std::time::Duration::from_millis(200),
        hanging_stat,
    );
    assert!(started.elapsed() < std::time::Duration::from_secs(2));
    assert!(hung.iter().all(|p| found[p] == Target::Unverified));
    let two = vec![
        PathBuf::from("/x/missing.mkv"),
        PathBuf::from("/x/denied.mkv"),
    ];
    let found = check_targets(two, std::time::Duration::from_secs(2), refused_stat);
    assert_eq!(found[Path::new("/x/missing.mkv")], Target::Gone);
    assert_eq!(found[Path::new("/x/denied.mkv")], Target::Present);
    // An unverified path is kept without another unbounded stat.
    let mut checked = HashMap::new();
    checked.insert(PathBuf::from("/h1/a.mkv"), Target::Unverified);
    assert!(stat_unless_unverified(&checked, Path::new("/h1/a.mkv")).is_err());
}

#[test]
fn a_scan_forgets_links_to_files_gone_from_a_populated_library_only() {
    let t = tempfile::tempdir().unwrap();
    let d = dirs_in(t.path());
    let gone = d.library.join("Gone/Gone.mkv");
    std::fs::create_dir_all(gone.parent().unwrap()).unwrap();
    std::fs::write(&gone, b"x").unwrap();
    std::fs::create_dir_all(d.isos.as_ref().unwrap()).unwrap();
    let cfg = t.path().join("cfg");
    std::fs::create_dir_all(&cfg).unwrap();
    links::record(&cfg, &gone, &d.isos.as_ref().unwrap().join("Gone.iso")).unwrap();
    std::fs::remove_dir_all(gone.parent().unwrap()).unwrap();
    let lib = Library::open(&cfg, &t.path().join("logs"));
    // An empty library may be an unmounted share: nothing is forgotten.
    lib.index_now(&d);
    assert!(links::load(&cfg).contains_key(&gone));
    // Its folder is gone too: a nested mount or pool disk may be offline.
    std::fs::create_dir_all(d.library.join("Other")).unwrap();
    lib.index_now(&d);
    assert!(links::load(&cfg).contains_key(&gone));
    // The folder is back without the file: it was deleted.
    std::fs::create_dir_all(gone.parent().unwrap()).unwrap();
    lib.index_now(&d);
    assert!(!links::load(&cfg).contains_key(&gone));
}

#[test]
fn a_scan_keeps_links_under_a_subfolder_that_disappears() {
    let t = tempfile::tempdir().unwrap();
    let d = dirs_in(t.path());
    let mount = d.library.join("Nested");
    let kept = mount.join("Kept (2001)/Kept (2001).mkv");
    let deleted = d.library.join("Here (2002)/Here (2002).mkv");
    for f in [&kept, &deleted] {
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, b"x").unwrap();
    }
    let isos = d.isos.clone().unwrap();
    std::fs::create_dir_all(&isos).unwrap();
    let cfg = t.path().join("cfg");
    std::fs::create_dir_all(&cfg).unwrap();
    links::record(&cfg, &kept, &isos.join("Kept (2001).iso")).unwrap();
    links::record(&cfg, &deleted, &isos.join("Here (2002).iso")).unwrap();
    std::fs::remove_dir_all(&mount).unwrap();
    std::fs::remove_file(&deleted).unwrap();
    let lib = Library::open(&cfg, &t.path().join("logs"));
    lib.index_now(&d);
    let now = links::load(&cfg);
    assert!(
        now.contains_key(&kept),
        "a vanished subfolder keeps its links"
    );
    assert!(
        !now.contains_key(&deleted),
        "a file deleted from its folder is forgotten"
    );
}

static IN_STAT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static MOST_IN_STAT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn slow_stat(_: &Path) -> std::io::Result<()> {
    let now = IN_STAT.fetch_add(1, Ordering::SeqCst) + 1;
    MOST_IN_STAT.fetch_max(now, Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(30));
    IN_STAT.fetch_sub(1, Ordering::SeqCst);
    Ok(())
}

#[test]
fn recorded_targets_are_checked_a_bounded_number_of_folders_at_a_time() {
    let paths: Vec<PathBuf> = (0..64)
        .map(|n| PathBuf::from(format!("/bounded-check/{n}/x.mkv")))
        .collect();
    let checked = check_targets(paths, Duration::from_secs(20), slow_stat);
    assert_eq!(checked.len(), 64);
    assert!(checked.values().all(|t| *t == Target::Present));
    let most = MOST_IN_STAT.load(Ordering::SeqCst);
    assert!(most <= TARGET_PROBES, "{most} folders checked at once");
}

#[test]
fn tv_folder_partials_no_job_owns_are_swept() {
    let t = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(t.path().join("cfg")).unwrap();
    let mut d = dirs_in(t.path());
    let tv = t.path().join("tv");
    d.tv = Some(tv.clone());
    let season = tv.join("Show (2001)/Season 01");
    std::fs::create_dir_all(&season).unwrap();
    let orphan = season.join("Show S01E04.mkv.partial");
    std::fs::write(&orphan, b"half an episode").unwrap();
    std::fs::write(season.join("Show S01E03.mkv"), b"whole").unwrap();
    std::fs::create_dir_all(&d.library).unwrap();
    let lib = Library::open(&t.path().join("cfg"), &t.path().join("logs"));
    assert_eq!(lib.sweep_partials(&d), 1);
    assert!(!orphan.exists());
    assert!(season.join("Show S01E03.mkv").exists());
}

#[test]
fn episode_partials_under_a_tv_layout_in_the_library_are_swept() {
    let t = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(t.path().join("cfg")).unwrap();
    // The default layout: TV files under the library itself, so there is no separate TV folder.
    let d = dirs_in(t.path());
    let season = d.library.join("Show (2001)/Season 01");
    std::fs::create_dir_all(&season).unwrap();
    let orphan = season.join("Show S01E04.mkv.partial");
    std::fs::write(&orphan, b"half an episode").unwrap();
    let lib = Library::open(&t.path().join("cfg"), &t.path().join("logs"));
    assert_eq!(lib.sweep_partials(&d), 1);
    assert!(!orphan.exists());
}

// Another writer holding `<target>.lock` owns the partial beside it: the sweep leaves it,
// and takes it (and the sidecar) once the lock is free.
#[test]
fn a_partial_whose_artifact_lock_is_held_is_not_swept() {
    let t = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(t.path().join("cfg")).unwrap();
    let d = dirs_in(t.path());
    let season = d.library.join("Show (2001)/Season 01");
    std::fs::create_dir_all(&season).unwrap();
    let target = season.join("Show S01E03.mkv");
    let partial = queue::partial_path(&target);
    std::fs::write(&partial, b"another writer's remux").unwrap();
    let lib = Library::open(&t.path().join("cfg"), &t.path().join("logs"));
    let held =
        libfreemkv::io::ArtifactLock::acquire(&target, &[], &libfreemkv::Halt::new()).unwrap();
    assert_eq!(lib.sweep_partials(&d), 0);
    assert!(partial.exists());
    drop(held);
    assert_eq!(lib.sweep_partials(&d), 1);
    assert!(!partial.exists());
    assert!(!season.join("Show S01E03.mkv.lock").exists());
}

// A symlinked folder under the library leads outside it: the sweep never follows one.
#[cfg(unix)]
#[test]
fn the_partial_sweep_does_not_follow_a_symlinked_folder() {
    let t = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(t.path().join("cfg")).unwrap();
    let d = dirs_in(t.path());
    std::fs::create_dir_all(&d.library).unwrap();
    let outside = t.path().join("elsewhere");
    std::fs::create_dir_all(&outside).unwrap();
    let foreign = outside.join("Movie.mkv.partial");
    std::fs::write(&foreign, b"not the library's").unwrap();
    std::os::unix::fs::symlink(&outside, d.library.join("Movie")).unwrap();
    let lib = Library::open(&t.path().join("cfg"), &t.path().join("logs"));
    assert_eq!(lib.sweep_partials(&d), 0);
    assert!(foreign.exists());
}

#[cfg(unix)]
#[test]
fn the_unreadable_queue_hold_clears_once_the_file_reads() {
    use std::os::unix::fs::PermissionsExt;
    let t = tempfile::tempdir().unwrap();
    let cfg = t.path().join("cfg");
    std::fs::create_dir_all(&cfg).unwrap();
    let file = cfg.join(queue::QUEUE_FILE);
    std::fs::write(&file, br#"{"schema":2,"next_id":4,"jobs":[]}"#).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read(&file).is_ok() {
        return; // running as a user that ignores modes
    }
    let lib = Library::open(&cfg, &t.path().join("logs"));
    let now = crate::server::util::epoch_secs();
    assert!(lib.hold_for_unreadable_queue(now));
    // A file, not a folder to wait for, and nothing is queued over it.
    let hold = lib.hold().unwrap();
    assert_eq!(hold.role, QUEUE_FILE_ROLE);
    assert!(
        hold.hint.contains("until this file can be read"),
        "{}",
        hold.hint
    );
    let refused = lib.queue_block(&dirs(&Config::default()), false).unwrap();
    assert!(refused.ends_with("Nothing was queued."), "{refused}");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(!lib.hold_for_unreadable_queue(now + 120));
    assert!(lib.hold().is_none());
    assert!(lib.queue.unreadable().is_none());
}

// Change match and Remux stat a matched ISO before they take the match gate, once per ISO,
// on a bounded probe: a share that hangs is refused, never waited on under the gate.
#[test]
fn a_matched_iso_is_stat_once_outside_the_match_gate() {
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc;
    let (t, cfg, mut lib, sources) = super::match_tests::corrected_library(&["Castaway"]);
    let d = dirs(&cfg);
    // Two rows of one ISO: a split disc's episodes, both linked to it.
    let episodes: Vec<PathBuf> = (1..=2)
        .map(|e| d.library.join(format!("Castaway/Castaway S01E0{e}.mkv")))
        .collect();
    std::fs::create_dir_all(d.library.join("Castaway")).unwrap();
    for e in &episodes {
        std::fs::write(e, b"an episode").unwrap();
    }
    let delivered: Vec<String> = episodes
        .iter()
        .chain([&sources[0]])
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    links::record_delivery(
        t.path().join("config").to_str().unwrap(),
        delivered.iter().map(String::as_str),
    )
    .unwrap();
    lib.rescan(&d);
    let (entered_tx, entered) = mpsc::channel();
    let (release, release_rx) = mpsc::channel::<()>();
    let release_rx = Mutex::new(release_rx);
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    lib.iso_stat = Arc::new(move |p: &Path| {
        counted.fetch_add(1, Ordering::SeqCst);
        entered_tx.send(()).unwrap();
        let _ = release_rx
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(5));
        links::iso_stamp(p)
    });
    let lib = &lib;
    std::thread::scope(|scope| {
        let confirm = scope.spawn(|| {
            lib.confirm_match_and_queue(&cfg, &sources[0], 0, super::match_tests::show(), None)
        });
        entered.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(
            lib.match_gate.try_lock().is_ok(),
            "Change match stats under the gate"
        );
        release.send(()).unwrap();
        confirm.join().unwrap().unwrap();
    });
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    // The Change match job would take the ISO's rows in; Remux is asked for on its own.
    lib.queue.clear_queued();
    let remux_all = || lib.enqueue_checked(&d, |r| r.iso.as_deref() == Some(sources[0].as_path()));
    std::thread::scope(|scope| {
        let remux = scope.spawn(remux_all);
        entered.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(
            lib.match_gate.try_lock().is_ok(),
            "Remux stats under the gate"
        );
        release.send(()).unwrap();
        assert_eq!(remux.join().unwrap().unwrap(), 2);
    });
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "one stat for the ISO of both rows"
    );
    std::thread::scope(|scope| {
        let remux = scope.spawn(remux_all);
        entered.recv_timeout(Duration::from_secs(5)).unwrap();
        // The share never answers: the request is refused at the limit.
        let refused = remux.join().unwrap().unwrap_err();
        assert!(refused.contains("not responding"), "{refused}");
        release.send(()).unwrap();
    });
}

#[test]
fn an_iso_whose_share_hangs_is_refused_without_waiting_on_it() {
    let t = tempfile::tempdir().unwrap();
    let d = dirs_in(t.path());
    let iso = d.isos.as_ref().unwrap().join("Hung.iso");
    let started = std::time::Instant::now();
    let hung = |_: &Path| {
        std::thread::sleep(Duration::from_secs(5));
        None
    };
    let e = iso_stamp_within(&d, &iso, Duration::from_millis(100), hung).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::TimedOut);
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "the caller did not wait"
    );
    assert!(e.to_string().contains("not responding"), "{e}");
    assert!(e.to_string().ends_with("Nothing was queued."), "{e}");
    let stamp = crate::server::util::Stamp {
        size: 1,
        modified: std::time::UNIX_EPOCH,
    };
    // Another share answers; the hung probe holds only its own folder's slot.
    let other = dirs_in(&t.path().join("other"));
    let iso = other.isos.as_ref().unwrap().join("Fine.iso");
    let answered = iso_stamp_within(&other, &iso, Duration::from_secs(3), move |_| Some(stamp));
    assert_eq!(answered.unwrap(), Some(stamp));
}

#[test]
fn partial_sweep_bounds_scheduling_in_a_wide_folder() {
    let root = tempfile::tempdir().unwrap();
    for i in 0..12 {
        let dir = root.path().join(format!("movie-{i}"));
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("Movie.MKV.PARTIAL"), b"half").unwrap();
    }
    assert!(partials_under_with_limit(root.path(), &[1], 0).is_empty());
    assert!(partials_under_with_limit(root.path(), &[1], 1).is_empty());
    let found = partials_under_with_limit(root.path(), &[1], 4);
    assert_eq!(found.len(), 3, "the root uses one of the four folder slots");
}

#[test]
fn partial_sweep_bounds_scheduling_across_breadth_levels() {
    let root = tempfile::tempdir().unwrap();
    for i in 0..2 {
        let show = root.path().join(format!("show-{i}"));
        std::fs::create_dir(&show).unwrap();
        std::fs::write(show.join("Show.mkv.partial"), b"half").unwrap();
        for j in 0..5 {
            let season = show.join(format!("season-{j}"));
            std::fs::create_dir(&season).unwrap();
            std::fs::write(season.join("Episode.mkv.partial"), b"half").unwrap();
        }
    }
    std::fs::write(root.path().join("root.mkv.partial"), b"keep").unwrap();
    let found = partials_under_with_limit(root.path(), &[1, 2], 4);
    assert_eq!(found.len(), 3);
    assert_eq!(
        found
            .iter()
            .filter(|p| p.file_name().unwrap() == "Show.mkv.partial")
            .count(),
        2,
        "both already scheduled shows retain their folder slots"
    );
    assert_eq!(partials_under_with_limit(root.path(), &[2], 4).len(), 1);
    assert_eq!(partials_under(root.path(), &[1, 2]).len(), 12);
}
