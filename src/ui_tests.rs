use super::*;

thread_local! {
    /// Every `spawn_worker` on this thread fails, as when the process is out of threads.
    pub(super) static SPAWN_FAILS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// What Quit printed on standard error on this thread.
    static QUIT_NOTICES: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub(super) fn quit_notice(line: &str) {
    QUIT_NOTICES.with(|n| n.borrow_mut().push(line.to_string()));
}

// Tick until every Settings write and key-service check in flight has answered.
fn settle_workers(app: &mut App) {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.saving.is_some() || app.keyserver_check.is_some() {
        assert!(std::time::Instant::now() < until, "a worker never answered");
        app.tick();
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

#[test]
fn free_space_is_measured_off_the_caller_for_the_latest_folder() {
    use std::sync::atomic::AtomicUsize;
    static GATE: Mutex<()> = Mutex::new(());
    static MEASURED: AtomicUsize = AtomicUsize::new(0);
    fn slow(dir: &str) -> String {
        let _g = GATE.lock().unwrap_or_else(|e| e.into_inner());
        MEASURED.fetch_add(1, Ordering::SeqCst);
        format!("free at {dir}")
    }
    let free = SlowText::default();
    let held = GATE.lock().unwrap();
    // A hung filesystem never holds the caller: each ask answers at once.
    for dir in ["/a", "/b", "/c"] {
        assert_eq!(free.get_with(dir, slow), "—");
    }
    drop(held);
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while free.get_with("/c", slow) != "free at /c" {
        assert!(std::time::Instant::now() < until, "never measured");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(
        MEASURED.load(Ordering::SeqCst),
        2,
        "/b was passed over for /c"
    );
    free.forget();
    assert_eq!(
        free.get_with("/c", slow),
        "—",
        "measured afresh after forget"
    );
}

// The idle tick once repainted everything, five times a second, to show this answer at all.
#[test]
fn an_idle_tick_repaints_only_once_a_slow_read_answers() {
    static GATE: Mutex<()> = Mutex::new(());
    fn slow(path: &str) -> String {
        let _g = GATE.lock().unwrap_or_else(|e| e.into_inner());
        format!("read {path}")
    }
    for read in [
        |app: &mut App| app.free.get_with(&app.output_dir, slow),
        |app: &mut App| app.keydb_status.get_with(&app.settings.keydb_path, slow),
    ] {
        let mut app = App::new();
        app.output_dir = "/out".into();
        app.settings.keydb_path = "/k/keydb.cfg".into();
        let held = GATE.lock().unwrap_or_else(|e| e.into_inner());
        read(&mut app);
        assert!(app.view().needs_tick, "only the tick collects the answer");
        assert_eq!(app.tick(), vec![], "nothing new, and the timer runs on");
        drop(held);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let fx = loop {
            let fx = app.tick();
            if !fx.is_empty() {
                break fx;
            }
            assert!(std::time::Instant::now() < until, "never answered");
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert_eq!(fx, vec![Effect::Redraw, Effect::StopTicking]);
        let v = app.view();
        assert!(!v.needs_tick);
        assert!(v.free_space_line.ends_with("read /out") || v.keydb_line() == "read /k/keydb.cfg");
    }
}

#[test]
fn a_failed_rip_is_logged_as_a_problem_and_measures_the_free_space_again() {
    let mut app = App::new();
    app.output_dir = "/out".into();
    app.free.0.lock().unwrap().known = Some(("/out".into(), "9 GB".into()));
    assert!(app.view().free_space_line.ends_with("9 GB"));
    let st = Arc::new(RunState::default());
    *st.outcome.lock().unwrap() = crate::engine::RunOutcome::Failed;
    *st.summary.lock().unwrap() = "nothing written".into();
    st.lines.lock().unwrap().push("the reason".into());
    st.finished.store(true, Ordering::Release);
    app.run = Some(st);
    app.tick();
    assert_eq!(app.log.last().map(|l| l.kind), Some(LogKind::Notice));
    assert!(logged(&app, "the reason"));
    assert!(app.view().free_space_line.ends_with("—"));
}

// "Auto" asked nobody: a Finder or Explorer launch has no `LANG`, so it turned to English.
#[test]
fn switching_to_auto_asks_the_system_for_its_locale() {
    let mut app = App::new();
    app.settings.language = "auto".into();
    let asked = std::cell::Cell::new(false);
    app.switch_language(|| {
        asked.set(true);
        Some("en".into())
    });
    assert!(asked.get());
}

#[test]
fn the_row_signature_sees_every_painted_cell_but_not_ticks() {
    let base = vec![Row {
        index: 1,
        depth: 1,
        type_s: "Title".into(),
        desc: "Title 1".into(),
        length: "1:30:00".into(),
        size: "6.8 GB".into(),
        lang: "eng".into(),
        item: "Title 1".into(),
        format: "MPEG-2".into(),
        notes: "19 chapters".into(),
        check: Some(Check::Off),
        check_enabled: true,
    }];
    let mut ticked = base.clone();
    ticked[0].check = Some(Check::On);
    assert_eq!(rows_sig(&base), rows_sig(&ticked));
    let changes: [fn(&mut Row); 10] = [
        |r| r.index = 2,
        |r| r.depth = 2,
        |r| r.type_s = "Audio".into(),
        |r| r.desc = "x".into(),
        |r| r.length = "1:29:59".into(),
        |r| r.size = "6.9 GB".into(),
        |r| r.lang = "deu".into(),
        |r| r.item = "Title 2".into(),
        |r| r.format = "H.264".into(),
        |r| r.notes = "20 chapters".into(),
    ];
    for (i, change) in changes.iter().enumerate() {
        let mut b = base.clone();
        change(&mut b[0]);
        assert_ne!(rows_sig(&base), rows_sig(&b), "change #{i} went unnoticed");
    }
    assert_ne!(rows_sig(&base), rows_sig(&[]));
    let mut two = [base[0].clone(), base[0].clone()];
    two[1].index = 2;
    let in_order = rows_sig(&two);
    two.swap(0, 1);
    assert_ne!(in_order, rows_sig(&two), "a reordered tree went unnoticed");
}

#[test]
fn a_grown_log_appends_only_its_new_lines() {
    let shown = |first, len| Some(LogShown { first, len });
    assert_eq!(log_plan(shown(0, 2), 0, 4), LogPlan::Append(2));
    assert_eq!(log_plan(shown(0, 2), 0, 2), LogPlan::Keep);
    assert_eq!(log_plan(shown(7, 0), 7, 3), LogPlan::Append(0));
    assert_eq!(log_plan(shown(7, 0), 7, 0), LogPlan::Keep);
}

#[test]
fn a_cleared_shrunk_or_unknown_log_pane_is_rebuilt() {
    let full = Some(LogShown {
        first: 0,
        len: 5_001,
    });
    assert_eq!(log_plan(None, 0, 3), LogPlan::Rebuild, "unknown pane");
    assert_eq!(log_plan(full, 0, 3), LogPlan::Rebuild, "same front, fewer");
    assert_eq!(log_plan(full, 1_000, 3_000), LogPlan::Rebuild, "shrank");
    assert_eq!(log_plan(full, 5_001, 0), LogPlan::Rebuild, "cleared");
    assert_eq!(log_plan(full, 5_001, 2), LogPlan::Rebuild, "refilled");
    assert_eq!(log_plan(full, 9_000, 10), LogPlan::Rebuild, "past it");
}

#[test]
fn a_front_trim_drops_the_head_and_appends_the_tail() {
    let full = Some(LogShown {
        first: 0,
        len: 5_001,
    });
    let trim = LogPlan::Trim {
        drop: 1_000,
        from: 4_001,
    };
    for len in [4_001, 4_050, 5_200] {
        assert_eq!(log_plan(full, 1_000, len), trim, "{len} lines");
    }
}

// G5 (design §6): one table maps container extensions to schemes; every derived list
// agrees with it, and mpg/mpeg/vob read as mpg://.
#[test]
fn container_sources_drive_every_extension_decision() {
    for (ext, scheme) in crate::sources::CONTAINER_SOURCES {
        for e in [ext.to_string(), ext.to_ascii_uppercase()] {
            let path = format!("/m/movie.{e}");
            assert_eq!(container_scheme(&path), Some(*scheme), "{path}");
            assert!(is_container(&path), "{path}");
        }
        assert!(SOURCE_EXTS.contains(ext), "{ext} missing from the picker");
    }
    assert_eq!(container_scheme("/m/a.vob"), Some("mpg"));
    assert_eq!(container_scheme("/m/a.MPEG"), Some("mpg"));
    assert_eq!(container_scheme("/m/a.mts"), Some("m2ts"));
    assert_eq!(container_scheme("/m/a.iso"), None);
    assert_eq!(container_scheme("/m/a.txt"), None);
    let extra: Vec<&&str> = SOURCE_EXTS
        .iter()
        .filter(|e| {
            !e.eq_ignore_ascii_case("iso")
                && !crate::sources::CONTAINER_SOURCES
                    .iter()
                    .any(|(x, _)| x.eq_ignore_ascii_case(e))
        })
        .collect();
    assert!(
        extra.is_empty(),
        "picker extensions outside the table: {extra:?}"
    );
}

// Case-sensitive pickers only show a DVD's upper-case MPEG files if the list names them.
#[test]
fn the_picker_lists_upper_case_mpeg_extensions() {
    for ext in ["MPG", "MPEG", "VOB"] {
        assert!(SOURCE_EXTS.contains(&ext), "{ext} missing from the picker");
    }
}

// Design §6: "output_formats(disc_source, mp4_ok, mpg_ok) adds Selected titles → MPG";
// J24: MPG carries MPEG-1/2 video only.
#[test]
fn mpg_is_offered_only_when_a_title_could_go_in_it() {
    let has = |f: Fit| {
        output_formats(true, f)
            .concat()
            .contains(&"Selected titles → MPG")
    };
    assert!(has(Fit {
        mp4: false,
        mpg: true
    }));
    assert!(!has(Fit {
        mp4: true,
        mpg: false
    }));
    assert!(has(true.into()), "unknown codecs offer everything");
    assert!(app_with_titles(&["MPEG-2"]).fit().mpg);
    assert!(!app_with_titles(&["H.264"]).fit().mpg);
    assert_eq!(format_key("Selected titles → MPG"), Some("gui.format.mpg"));
}

// gui.log.container_mismatch names the container, for MP4 and MPG alike.
#[test]
fn the_mismatch_names_whichever_container_was_chosen() {
    crate::strings::set_locale("en");
    let mut app = app_with_titles(&["MPEG-2", "H.264"]);
    app.format = "Selected titles → MPG".into();
    let m = app.container_mismatch().expect("H.264 cannot go in an MPG");
    assert!(
        m.contains("MPG") && m.contains("H.264") && !m.contains("MPEG-2"),
        "{m}"
    );
    app.format = "Selected titles → MP4".into();
    let m = app
        .container_mismatch()
        .expect("MPEG-2 cannot go in an MP4");
    assert!(m.contains("MP4") && m.contains("MPEG-2"), "{m}");
}

// The CLI refuses `--raw` without a disc:// source and an iso:// dest; the GUI ignores it.
#[test]
fn raw_applies_only_to_a_drive_to_iso_copy_like_the_cli() {
    assert!(raw_applies(true, true, true));
    assert!(!raw_applies(true, false, true), "iso-only");
    assert!(
        !raw_applies(true, true, false),
        "an image source is not a disc"
    );
    assert!(!raw_applies(false, true, true));
}

// Single pass must stay single pass even with a stale Multi-pass `max_passes`
// setting still typed in: `fe::plan_passes` decides multipass from the COUNT
// alone, so a non-zero leftover would have silently run multipass recovery.
#[test]
fn single_pass_zeroes_max_passes_whatever_is_typed() {
    assert_eq!(effective_max_passes("Single pass", 5), 0);
    assert_eq!(effective_max_passes("Single pass", 0), 0);
    assert_eq!(effective_max_passes("", 5), 0);
    assert_eq!(effective_max_passes("Multi-pass", 5), 5);
    assert_eq!(
        effective_max_passes("Multi-pass", 0),
        0,
        "zero passes is not multipass whatever the mode says"
    );
}

// A source pin: the disc can be swapped while the operator reviews the tree, so the request
// must carry title identities to check against.
#[test]
fn the_rip_request_carries_the_identities_the_ticked_numbers_referred_to() {
    let src = include_str!("ui.rs").replace("\r\n", "\n");
    let start = src
        .find("\n    fn start_run(&mut self)")
        .expect("start_run definition present");
    let end = start
        + src[start..]
            .find("\n            state,\n        );")
            .expect("the start_rip call still closes the request");
    let body = &src[start..end];
    assert!(
        body.contains("\n                title_ids: self.title_ids.clone(),"),
        "the request must carry the scanned identities alongside the ticked \
             title numbers"
    );
}

/// Build one stream row for the preference tests.
fn row(type_s: &str, pid: u16, lang: &str, forced: bool) -> crate::engine::Row {
    crate::engine::Row {
        item: String::new(),
        format: String::new(),
        notes: String::new(),
        type_s: type_s.to_string(),
        desc: String::new(),
        depth: 2,
        checkable: true,
        title: 0,
        info: String::new(),
        pid: Some(pid),
        duration_secs: 0.0,
        lang: lang.to_string(),
        forced,
        mirrors: None,
        size_bytes: None,
    }
}

#[test]
fn a_chapter_hangs_off_its_titles_chapter_list_which_starts_closed() {
    let row = |depth: u8, type_s: &str| Row {
        index: 0,
        depth,
        type_s: type_s.into(),
        desc: String::new(),
        length: String::new(),
        size: String::new(),
        lang: String::new(),
        item: String::new(),
        format: String::new(),
        notes: String::new(),
        check: None,
        check_enabled: false,
    };
    let rows = [
        row(0, "Disc"),
        row(1, "Title"),
        row(2, "Video"),
        row(2, "Chapters"),
        row(3, "Chapter"),
        row(3, "Chapter"),
        row(1, "Title"),
        row(2, "Audio"),
    ];
    assert_eq!(
        row_parents(&rows),
        [
            None,
            Some(0),
            Some(1),
            Some(1),
            Some(3),
            Some(3),
            Some(0),
            Some(6)
        ]
    );
    let closed: Vec<bool> = rows.iter().map(starts_collapsed).collect();
    assert_eq!(
        closed,
        [false, false, false, true, false, false, false, false]
    );
}

// A disc like Kung Fu's: English and German play-alls, and each episode in both languages.
fn episode_disc() -> Scanned {
    #[derive(Clone, Copy, PartialEq)]
    enum Role {
        PlayAll,
        Episode,
    }
    use Role::{Episode, PlayAll};
    let mut sc = probe_scan();
    sc.rows.clear();
    let mut model_titles = Vec::new();
    let titles = [
        (PlayAll, "eng"),
        (PlayAll, "deu"),
        (Episode, "eng"),
        (Episode, "deu"),
        (Episode, "eng"),
        (Episode, "deu"),
    ];
    for (ti, (role, lang)) in titles.into_iter().enumerate() {
        let mut title = libfreemkv::DiscTitle::empty();
        title.playlist_id = ti as u16;
        title.duration_secs = 2600.0;
        title.clips.push(libfreemkv::Clip {
            marks_on_pes_clock: true,
            clip_id: format!("presentation-{}", ti / 2).into(),
            in_time: 0,
            out_time: 2600 * 45_000,
            duration_secs: 2600.0,
            source_packets: 0,
            feed_span: None,
        });
        title.selection_evidence.segments =
            libfreemkv::disc::ContentSegment::from_clips(&title.clips);
        title
            .streams
            .push(libfreemkv::Stream::Audio(libfreemkv::AudioStream {
                pid: 0x80 + ti as u16,
                codec: libfreemkv::Codec::Ac3,
                channels: libfreemkv::AudioChannels::Stereo,
                language: lang.into(),
                sample_rate: libfreemkv::SampleRate::S48,
                secondary: false,
                purpose: libfreemkv::LabelPurpose::Normal,
                label: Default::default(),
            }));
        title.selection_evidence.episodes = libfreemkv::disc::EpisodeEvidence::Authored {
            roster: "fixture:episode-menu".into(),
            title_count: titles.len(),
            ordinal: (role == Episode).then(|| ti / 2 - 1),
        };
        model_titles.push(title);
        let mut t = row("Title", 0, "", false);
        (t.depth, t.pid, t.title, t.duration_secs) = (1, None, ti, 2600.0);
        sc.rows.push(t);
        let mut a = row("Audio", 0x80 + ti as u16, lang, false);
        a.title = ti;
        sc.rows.push(a);
        let mut sub = row("Subtitles", 0x20 + ti as u16, "eng", false);
        sub.title = ti;
        sc.rows.push(sub);
    }
    sc.selection_model = freemkv_engine::SelectionModel::from_titles(&model_titles).into_owned();
    sc.title_count = model_titles.len();
    sc
}

// The bar's audio choice picks which language's version of a title counts.
#[test]
fn the_selection_bar_picks_episodes_and_the_film_in_the_chosen_languages() {
    let sc = episode_disc();
    let langs = |a: &[&str]| LangPrefs {
        audio: a.iter().map(|s| s.to_string()).collect(),
        ..Default::default()
    };
    use freemkv_engine::metadata::MediaKind;
    let ticked = |mode: &str, kind: Option<MediaKind>, p: &LangPrefs| {
        Tree::from_scan(&sc, mode, 0.0, p, kind).ticked_titles()
    };
    let (movie, tv) = (Some(MediaKind::Movie), Some(MediaKind::Tv));
    // Automatic with the Kind unknown: the proven episodes.
    assert_eq!(ticked(AUTOMATIC, None, &langs(&["deu"])), vec![3, 5]);
    assert_eq!(ticked(AUTOMATIC, None, &langs(&[])), vec![2, 4]);
    // Automatic on TV: the episodes; on a Movie: the main feature.
    assert_eq!(ticked(AUTOMATIC, tv, &langs(&["deu"])), vec![3, 5]);
    assert_eq!(ticked(AUTOMATIC, tv, &langs(&["eng", "deu"])), vec![2, 4]);
    assert_eq!(ticked(AUTOMATIC, movie, &langs(&["deu"])), vec![1]);
    assert_eq!(ticked(AUTOMATIC, movie, &langs(&[])), vec![0]);
    assert_eq!(ticked("No titles", tv, &langs(&[])), Vec::<usize>::new());
    // A language no title carries does not empty the choice.
    assert_eq!(ticked(AUTOMATIC, tv, &langs(&["jpn"])), vec![2, 4]);
}

// The Open preflight checks the titles the opened tree ticks: the settings' pick. A mode an
// earlier version saved, and the one-off "No titles", open as Automatic, which on this disc
// of unknown Kind with a proven roster is its episodes.
#[test]
fn the_open_preflight_covers_the_titles_the_settings_tick() {
    let sc = episode_disc();
    let mut settings = crate::settings::Settings::default();
    for (selection, audio, want) in [
        (AUTOMATIC, "", vec![2, 4]),
        (AUTOMATIC, "deu", vec![3, 5]),
        ("Main film only", "", vec![2, 4]),
        ("Main film / episodes", "", vec![2, 4]),
        ("Episodes", "deu", vec![3, 5]),
        ("No titles", "", vec![2, 4]),
        ("All titles", "", (0..6).collect()),
    ] {
        settings.selection = selection.into();
        settings.audio_langs = audio.into();
        assert_eq!(
            open_preflight_titles(&sc, &settings),
            want,
            "{selection} {audio}"
        );
    }
}

// #99: four title modes in the selection bar, three of them Settings defaults. The Kind, not
// a mode, chooses between the main feature and the episodes.
#[test]
fn the_title_modes_are_automatic_longest_all_and_none() {
    assert_eq!(
        PICK_TITLES.to_vec(),
        vec!["Automatic", "Longest title", "All titles", "No titles"]
    );
    assert_eq!(AUTOMATIC, "Automatic");
    let saved: Vec<&str> = enum_options("selection")
        .into_iter()
        .map(|(canon, _)| canon)
        .collect();
    assert_eq!(saved, vec!["Automatic", "Longest title", "All titles"]);
    for legacy in ["Main film / episodes", "Main film only", "Episodes"] {
        assert!(!PICK_TITLES.contains(&legacy), "{legacy}");
        assert!(!saved.contains(&legacy), "{legacy}");
    }
}

#[test]
fn a_legacy_or_unknown_title_mode_migrates_to_automatic() {
    for legacy in [
        "Main film / episodes",
        "Main film only",
        "Episodes",
        "",
        "Every third title",
    ] {
        assert_eq!(migrate_title_mode(legacy), AUTOMATIC, "{legacy:?}");
    }
    for &current in PICK_TITLES {
        assert_eq!(migrate_title_mode(current), current);
    }
    // A tree built from a legacy mode is the Automatic tree for that Kind.
    let sc = episode_disc();
    let prefs = LangPrefs::default();
    use freemkv_engine::metadata::MediaKind;
    for kind in [None, Some(MediaKind::Movie), Some(MediaKind::Tv)] {
        let want = Tree::from_scan(&sc, AUTOMATIC, 0.0, &prefs, kind).ticked_titles();
        for legacy in ["Main film / episodes", "Main film only", "Episodes"] {
            assert_eq!(
                Tree::from_scan(&sc, legacy, 0.0, &prefs, kind).ticked_titles(),
                want,
                "{legacy} {kind:?}"
            );
        }
    }
}

// Under Automatic the Kind decides: TV ticks the authored episodes, Movie the main feature,
// and Auto (unknown) the engine's main-film-or-episodes guess.
#[test]
fn the_kind_picks_episodes_or_the_main_feature_under_automatic() {
    let mut app = App::new();
    app.apply_scan("/a.iso", Ok(pick_disc()), true);
    assert_eq!(app.pick_mode, AUTOMATIC);
    let model = app.pick_scan.as_ref().unwrap().selection_model.clone();
    let all = freemkv_engine::StreamFilter::All;
    let guess = model.main_or_episodes(&all, None).unwrap();
    let roster = model
        .select(&freemkv_engine::Selection::Episodes, &all, None)
        .unwrap();
    let main = model
        .select(&freemkv_engine::Selection::MainMovie, &all, None)
        .unwrap();
    assert_eq!(
        (guess.clone(), roster.clone(), main.clone()),
        (vec![2, 4], vec![2, 4], vec![0])
    );
    assert_eq!(app.tree.ticked_titles(), guess, "Kind Auto");
    app.set_detail_kind(2);
    assert_eq!(app.tree.ticked_titles(), roster, "Kind TV");
    assert!(app.tree.review.is_none());
    app.set_detail_kind(1);
    assert_eq!(app.tree.ticked_titles(), main, "Kind Movie");
    app.set_detail_kind(0);
    assert_eq!(app.tree.ticked_titles(), guess, "Kind Auto again");
    assert_eq!(app.pick_mode, AUTOMATIC, "a Kind change keeps the mode");
}

// `episode_disc` with, on every title, a regular French subtitle (0x40+) and a forced
// English one (0x60+), so the subtitle choices have both kinds to keep or drop.
fn pick_disc() -> Scanned {
    let mut sc = episode_disc();
    let mut rows = Vec::new();
    for r in sc.rows.drain(..) {
        let ti = r.title;
        let last_of_title = r.type_s == "Subtitles";
        rows.push(r);
        if last_of_title {
            for (pid, lang, forced) in [(0x40, "fra", false), (0x60, "eng", true)] {
                let mut s = row("Subtitles", pid + ti as u16, lang, forced);
                s.title = ti;
                rows.push(s);
            }
        }
    }
    sc.rows = rows;
    sc
}

// The stream PIDs ticked under title `ti`.
fn ticked_pids(tree: &Tree, ti: usize) -> Vec<u16> {
    tree.arena
        .iter()
        .filter(|n| n.title_idx == ti && *n.checked.borrow())
        .filter_map(|n| n.pid)
        .collect()
}

#[test]
fn subtitles_none_and_forced_only_untick_regular_subtitles() {
    let sc = pick_disc();
    let pids = |no_subtitles, no_forced| {
        let p = LangPrefs {
            no_subtitles,
            no_forced,
            ..Default::default()
        };
        let movie = Some(freemkv_engine::metadata::MediaKind::Movie);
        ticked_pids(&Tree::from_scan(&sc, AUTOMATIC, 0.0, &p, movie), 0)
    };
    // Audio 0x80, regular 0x20 and 0x40, forced 0x60.
    assert_eq!(pids(false, false), vec![0x80, 0x20, 0x40, 0x60], "All");
    assert_eq!(pids(true, true), vec![0x80], "None");
    assert_eq!(pids(true, false), vec![0x80, 0x60], "Forced only");
}

// An App with `sc` open in the selection bar, as a finished scan leaves it: a Movie under
// Automatic, so the main feature (title 0) is ticked.
fn picking(sc: Scanned) -> App {
    let mut app = App::new();
    app.pick_mode = AUTOMATIC.into();
    app.details.kind = Some(freemkv_engine::metadata::MediaKind::Movie);
    app.pick_scan = Some(sc);
    app.repick();
    app
}

#[test]
fn audio_all_preserves_explicit_presentation_language_and_locale_is_not_a_fallback() {
    let mut app = picking(pick_disc());
    app.settings.presentation_language = "de".into();
    app.settings.audio_langs = "en".into();
    app.settings.language = "fr".into();
    app.pick_prefs = LangPrefs::from_settings(&app.settings);
    app.pick_audio(None);
    assert!(app.pick_prefs.audio.is_empty());
    assert_eq!(app.pick_prefs.presentation_language.as_deref(), Some("de"));
    assert_eq!(app.settings.presentation_language, "de");
    app.settings.presentation_language.clear();
    assert_eq!(
        LangPrefs::from_settings(&app.settings).presentation_language,
        None
    );
}

#[test]
fn the_subtitle_choices_step_through_their_states() {
    let mut app = picking(pick_disc());
    let pick = |app: &App| app.view().pick.expect("a source is open");
    let flags = |app: &App| {
        let p = &app.pick_prefs;
        (p.no_subtitles, p.no_forced)
    };
    let v = pick(&app);
    assert!(v.subs_all && !v.subs_none && !v.subs_forced);
    assert_eq!(v.subs_summary, "All");
    assert_eq!(
        v.subtitles,
        vec![("eng".into(), false), ("fra".into(), false)]
    );

    app.pick_subtitles(SubPick::None);
    assert_eq!(app.settings.subtitle_mode, "none");
    assert_eq!(flags(&app), (true, true));
    let v = pick(&app);
    assert!(v.subs_none && !v.subs_all && !v.subs_forced);
    assert_eq!(v.subs_summary, "None");
    assert_eq!(ticked_pids(&app.tree, 0), vec![0x80]);

    app.pick_subtitles(SubPick::Forced);
    assert_eq!(app.settings.subtitle_mode, "forced");
    assert_eq!(flags(&app), (true, false));
    let v = pick(&app);
    assert!(v.subs_forced && !v.subs_none && !v.subs_all);
    assert_eq!(v.subs_summary, "Forced only");
    assert_eq!(ticked_pids(&app.tree, 0), vec![0x80, 0x60]);

    // A language from Forced only starts a fresh list; it keeps that language's forced
    // subtitles too.
    app.pick_subtitles(SubPick::Lang("fra".into()));
    assert_eq!(flags(&app), (false, false));
    assert_eq!(app.pick_prefs.subtitles, vec!["fra".to_string()]);
    assert_eq!(app.pick_prefs.forced, app.pick_prefs.subtitles);
    let v = pick(&app);
    assert!(!v.subs_all && !v.subs_none && !v.subs_forced);
    assert_eq!(v.subs_summary, "fra");
    assert_eq!(
        v.subtitles,
        vec![("eng".into(), false), ("fra".into(), true)]
    );
    assert_eq!(ticked_pids(&app.tree, 0), vec![0x80, 0x40]);

    app.pick_subtitles(SubPick::Lang("eng".into()));
    assert_eq!(pick(&app).subs_summary, "eng, fra");
    assert_eq!(ticked_pids(&app.tree, 0), vec![0x80, 0x20, 0x40, 0x60]);

    // Untoggling the last language leaves None, not All.
    app.pick_subtitles(SubPick::Lang("eng".into()));
    app.pick_subtitles(SubPick::Lang("fra".into()));
    assert_eq!(flags(&app), (true, true));
    assert!(pick(&app).subs_none);

    let restored = LangPrefs::from_settings(&app.settings);
    assert!(restored.no_subtitles && restored.no_forced);

    app.pick_subtitles(SubPick::All);
    assert_eq!(app.settings.subtitle_mode, "all");
    assert_eq!(flags(&app), (false, false));
    assert!(app.pick_prefs.subtitles.is_empty() && app.pick_prefs.forced.is_empty());
    assert!(app.settings.sub_langs.is_empty() && app.settings.forced_sub_langs.is_empty());
    assert!(pick(&app).subs_all);
}

// A title ticked by hand took every language, whatever the preferences; Invert left tracks
// ticked under titles it unticked.
#[test]
fn a_hand_tick_takes_the_preferred_tracks_and_a_second_one_all() {
    let prefs = LangPrefs::parse("", "fra", "fra");
    let tree = Tree::from_scan(&pick_disc(), "No titles", 0.0, &prefs, None);
    let title = tree.arena.iter().position(|n| n.type_s == "Title").unwrap();
    for want in [vec![0x80, 0x40], vec![0x80, 0x20, 0x40, 0x60], vec![]] {
        tree.toggle(title);
        assert_eq!(ticked_pids(&tree, 0), want);
    }
    for want in [vec![0x80, 0x40], vec![]] {
        tree.invert();
        assert_eq!(ticked_pids(&tree, 0), want);
    }
}

#[test]
fn the_choosers_say_what_a_missing_language_and_a_forced_list_do() {
    let mut app = picking(pick_disc());
    app.pick_prefs = LangPrefs::parse("jpn", "jpn", "");
    let v = app.view().pick.unwrap();
    assert!(v.audio_all && v.subs_all, "not on the disc: every track");
    assert_eq!(
        (v.audio_summary.as_str(), v.subs_summary.as_str()),
        ("All", "All")
    );
    app.pick_prefs = LangPrefs::parse("", "", "fra");
    let v = app.view().pick.unwrap();
    assert!(!v.subs_all, "the English forced subtitles are left out");
    assert_eq!(v.subs_summary, "All, Forced: fra");
}

#[test]
fn the_audio_choice_toggles_languages_and_all_clears_them() {
    let mut app = picking(pick_disc());
    // Kind TV: Automatic takes the episodes.
    app.set_detail_kind(2);
    let v = app.view().pick.unwrap();
    assert!(v.audio_all);
    assert_eq!(v.audio_summary, "All");
    assert_eq!(v.audio, vec![("eng".into(), false), ("deu".into(), false)]);
    assert_eq!(app.tree.ticked_titles(), vec![2, 4]);

    app.pick_audio(Some("deu"));
    assert_eq!(app.settings.audio_langs, "deu");
    let v = app.view().pick.unwrap();
    assert!(!v.audio_all);
    assert_eq!(v.audio_summary, "deu");
    assert_eq!(v.audio, vec![("eng".into(), false), ("deu".into(), true)]);
    assert_eq!(app.tree.ticked_titles(), vec![3, 5]);

    app.pick_audio(Some("eng"));
    assert_eq!(app.settings.audio_langs, "deu,eng");
    assert_eq!(app.view().pick.unwrap().audio_summary, "eng, deu");
    app.pick_audio(None);
    assert!(app.settings.audio_langs.is_empty());
    assert!(app.pick_prefs.audio.is_empty());
    assert!(app.view().pick.unwrap().audio_all);
}

#[test]
fn stream_preference_persistence_can_be_disabled() {
    static SAVES: AtomicUsize = AtomicUsize::new(0);
    let mut app = picking(pick_disc());
    app.save_fn = |_| {
        SAVES.fetch_add(1, Ordering::SeqCst);
        Ok(())
    };
    app.settings.persist_stream_preferences = false;
    app.pick_audio(Some("deu"));
    settle_workers(&mut app);
    assert!(
        app.settings.audio_langs.is_empty(),
        "the pick reached Settings"
    );
    assert_eq!(SAVES.load(Ordering::SeqCst), 0, "a pick was written");
    assert_eq!(app.pick_prefs.audio, vec!["deu".to_string()]);
}

// #19: a remembered bar pick is written off the UI thread, not in the click.
#[test]
fn a_remembered_pick_is_saved_off_the_ui_thread() {
    static WRITER: Mutex<Option<String>> = Mutex::new(None);
    let mut app = picking(pick_disc());
    app.save_fn = |_| {
        *WRITER.lock().unwrap() = std::thread::current().name().map(str::to_owned);
        Ok(())
    };
    let fx = app.pick_audio(Some("deu"));
    assert!(fx.contains(&Effect::StartTicking), "{fx:?}");
    settle_workers(&mut app);
    assert_eq!(WRITER.lock().unwrap().as_deref(), Some("settings-save"));
    assert_eq!(app.settings.audio_langs, "deu");
}

#[test]
fn every_menu_entry_maps_back_to_its_own_choice() {
    let app = picking(pick_disc());
    let v = app.view().pick.unwrap();
    let subs: Vec<_> = v
        .subs_menu()
        .iter()
        .map(|e| (v.subs_choice(e.tag), e.separator_before))
        .collect();
    assert_eq!(
        subs,
        vec![
            (Some(SubPick::All), false),
            (Some(SubPick::None), false),
            (Some(SubPick::Forced), false),
            (Some(SubPick::Lang("eng".into())), true),
            (Some(SubPick::Lang("fra".into())), false),
        ]
    );
    let audio: Vec<_> = v
        .audio_menu()
        .iter()
        .map(|e| v.audio_choice(e.tag))
        .collect();
    assert_eq!(
        audio,
        vec![
            Some(None),
            Some(Some("eng".into())),
            Some(Some("deu".into()))
        ]
    );
    // A tag past the languages, or none at all, means nothing.
    for tag in [0, LANG_TAG + 5, -1] {
        assert_eq!(v.subs_choice(tag), None, "{tag}");
        assert_eq!(v.audio_choice(tag), None, "{tag}");
    }
}

// Every disc, with or without episode evidence, offers the same four title modes: the Kind,
// not the menu, decides between the main feature and the episodes.
#[test]
fn the_title_choices_are_the_same_four_modes_on_every_disc() {
    let mut authored = pick_disc();
    for row in &mut authored.rows {
        row.notes.clear();
    }
    let mut app = picking(authored);
    let v = app.view().pick.unwrap();
    let modes: Vec<_> = v.titles.iter().map(|t| t.0).collect();
    assert_eq!(modes, PICK_TITLES.to_vec());
    let at = modes.iter().position(|m| *m == "All titles").unwrap();
    assert_eq!(v.title_choice(at), Some("All titles"));
    assert_eq!(v.title_choice(modes.len()), None);
    app.pick_titles("All titles");
    let v = app.view().pick.unwrap();
    assert_eq!((v.title.as_str(), v.title_index()), ("All titles", at));

    let mut unknown = probe_scan();
    unknown.rows[0].notes = "Episode".into();
    let mut plain = picking(unknown);
    for kind in 0..3 {
        plain.set_detail_kind(kind);
        let v = plain.view().pick.unwrap();
        let modes: Vec<_> = v.titles.iter().map(|t| t.0).collect();
        assert_eq!(modes, PICK_TITLES.to_vec(), "kind {kind}");
    }
}

// A forced-subtitle preference that matches nothing must keep NOTHING — unlike audio, a
// forced track with no match must not fall back to "keep everything": it displays over the
// picture unasked.
#[test]
fn a_forced_preference_matching_nothing_keeps_nothing() {
    let rows = [
        row("Audio", 1100, "eng", false),
        row("Audio", 1101, "fra", false),
        row("Subtitles", 1200, "eng", false),
        row("Subtitles", 1201, "fra", false),
        // Forced tracks — note there is no English one, as on the disc.
        row("Subtitles", 1300, "fra", true),
        row("Subtitles", 1301, "deu", true),
        row("Subtitles", 1302, "spa", true),
        row("Subtitles", 1303, "por", true),
    ];
    let refs: Vec<&crate::engine::Row> = rows.iter().collect();

    let prefs = LangPrefs::parse("en", "en", "en");
    let keep = preferred_pids(&refs, &prefs);

    for (pid, lang) in [(1300, "fra"), (1301, "deu"), (1302, "spa"), (1303, "por")] {
        assert!(
            !keep.contains(&pid),
            "forced {lang} was ticked, but only English forced subtitles were asked for \
                 — forced subtitles display by themselves, so this puts unwanted text on screen"
        );
    }
    // The other two classes are unaffected: both have an English track, and
    // each class resolves on its own terms.
    assert!(keep.contains(&1100), "English audio must still be kept");
    assert!(keep.contains(&1200), "English subtitles must still be kept");
    assert!(!keep.contains(&1101), "French audio was not asked for");
}

// The other half of the same rule: no preference is NOT an unmatched
// preference. An empty box means "no opinion" and keeps every forced
// track, or this fix would silently strip forced subs from every rip.
#[test]
fn an_empty_forced_preference_still_keeps_every_forced_track() {
    let rows = [
        row("Subtitles", 1300, "fra", true),
        row("Subtitles", 1301, "deu", true),
    ];
    let refs: Vec<&crate::engine::Row> = rows.iter().collect();

    let keep = preferred_pids(&refs, &LangPrefs::parse("en", "en", ""));
    assert!(keep.contains(&1300) && keep.contains(&1301));
}

/// And when the requested forced language IS present, it alone is kept.
#[test]
fn a_forced_preference_that_matches_keeps_only_that_language() {
    let rows = [
        row("Subtitles", 1300, "eng", true),
        row("Subtitles", 1301, "deu", true),
        row("Subtitles", 1302, "fra", true),
    ];
    let refs: Vec<&crate::engine::Row> = rows.iter().collect();

    let keep = preferred_pids(&refs, &LangPrefs::parse("", "", "en"));
    assert!(
        keep.contains(&1300),
        "the English forced track was asked for"
    );
    assert!(!keep.contains(&1301) && !keep.contains(&1302));
}

// Neither About box may hard-code what it reports (macOS once did). Source inspection, not
// a UI test: neither shell instantiates off its own platform.
#[test]
fn neither_about_box_hard_codes_its_version_or_key_count() {
    // CRLF-normalized: Windows CI checks the tree out with CRLF.
    let shells = [
        ("mac.rs", include_str!("mac.rs").replace("\r\n", "\n")),
        (
            "windows.rs",
            include_str!("windows.rs").replace("\r\n", "\n"),
        ),
    ];
    for (name, src) in &shells {
        for (key, must_contain) in [
            ("gui.about.version", "CARGO_PKG_VERSION"),
            // The engine row must derive from the LINKED engine's version,
            // not the wrapper's `CARGO_PKG_VERSION` — the two diverge when
            // libfreemkv is pinned to an older tag than this crate.
            ("gui.about.engine", "libfreemkv::VERSION_LABEL"),
            ("gui.about.keys", "keydb_status"),
        ] {
            let at = src
                .find(key)
                .unwrap_or_else(|| panic!("{name}: no About row for {key} — did the box move?"));
            // Bound the window at the NEXT About row so each is judged on its own
            // text. A fixed-size window bled into "engine" after "version", which
            // also contains CARGO_PKG_VERSION, letting a hard-coded version pass.
            let rest = &src[at + key.len()..];
            let end = rest.find("gui.about.").unwrap_or(rest.len());
            let window = &rest[..end];
            assert!(
                window.contains(must_contain),
                "{name}: the {key} row does not derive from {must_contain} — \
                     a literal here goes stale silently and is wrong for every \
                     user, not just at release time"
            );
        }
    }
}

// Both log panes must keep the NEWEST line in view (mac.rs once had no scroll call at all,
// despite a comment claiming parity with windows.rs). Source inspection, same reason as the
// test above.
#[test]
fn both_log_panes_keep_the_newest_line_in_view() {
    // CRLF-normalized: Windows CI checks the tree out with CRLF.
    let mac = include_str!("mac.rs").replace("\r\n", "\n");
    let win = include_str!("windows.rs").replace("\r\n", "\n");

    assert!(
        mac.contains("scrollRangeToVisible"),
        "the macOS log never scrolls: the newest line is written below the \
             visible area and the user has to drag to see it"
    );
    assert!(
        win.contains("self.log.set_selection("),
        "the Windows log no longer scrolls to its newest line"
    );
}

// The keydb worker lives in the core: no shell keeps its own inbox and drain
// timer, the copies that drifted (and wedged on a poisoned lock) before.
#[test]
fn no_shell_keeps_a_worker_inbox_of_its_own() {
    let shells = [
        ("mac.rs", include_str!("mac.rs")),
        ("windows.rs", include_str!("windows.rs")),
        ("linux.rs", include_str!("linux.rs")),
        ("linux/prefs.rs", include_str!("linux/prefs.rs")),
    ];
    let needle = concat!("inbox", ".lock()");
    for (name, src) in shells {
        assert!(
            !src.contains(needle),
            "{name} grew its own worker inbox again"
        );
    }
}

#[test]
fn sizes_roll_over_instead_of_staying_in_megabytes() {
    assert_eq!(fmt_bytes(0), "0 B");
    assert_eq!(fmt_bytes(2048), "2 KB");
    assert_eq!(fmt_bytes(5 * 1024 * 1024), "5.0 MB");
    // The bug this pins: a 6 GB output once read "6103.5 M".
    assert_eq!(fmt_bytes(6 * 1024 * 1024 * 1024), "6.00 GB");
    assert_eq!(fmt_bytes(64_424_509_440), "60.00 GB");
}

// A failed probe (common case: empty tray) must look exactly like the app did before the
// probe existed — no notice, no log line — while a prompted open of the same bad source
// must still report.
#[test]
fn a_failed_probe_says_nothing_but_a_failed_open_still_reports() {
    const BAD: &str = "iso:///nonexistent/definitely-not-here.iso";
    let mut app = App::new();
    let before = app.log.len();
    // Driven to COMPLETION: the probe is async, so asserting right after
    // `open_probe` would assert about a scan that hadn't run yet — a test
    // that passes because nothing happened is the same as no test.
    app.open_probe(BAD);
    drain_probe(&mut app);
    assert_eq!(
        app.log.len(),
        before,
        "an unprompted probe that finds nothing must leave no trace, got: {:?}",
        &app.log[before..]
    );
    assert!(matches!(app.page, Page::Empty));
    assert_eq!(
        app.view().disc_present,
        None,
        "file failures do not claim tray state"
    );

    app.open(BAD);
    assert!(
        app.log.len() > before,
        "a human who asked must be told the source could not be opened"
    );
}

/// Tick until the probe has been collected, with a bound so a probe that
/// never finishes fails the test instead of hanging the suite.
fn drain_probe(app: &mut App) -> Vec<Effect> {
    for _ in 0..2_000 {
        let fx = app.tick();
        if app.probe.is_none() {
            return fx;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    panic!("the launch probe never finished");
}

// ── The launch probe is off the UI thread: it used to run drive enumeration,
// a SCSI scan and AACS key resolution synchronously, freezing the window until
// the drive answered. Now it uses the SAME `StartTicking`+`tick` seam as a rip.

/// `open_probe` must hand the work off and RETURN, asking for the tick
/// that will collect it.
#[test]
fn the_launch_probe_hands_off_instead_of_scanning_inline() {
    let mut app = App::new();
    let fx = app.open_probe(PROBE_SOURCE);
    assert!(
        fx.contains(&Effect::StartTicking),
        "the probe must ask for the tick that collects its result, got {fx:?}"
    );
    assert!(
        app.probe.is_some(),
        "the scan must be outstanding when open_probe returns — if it is \
             already collected, the work happened on this thread"
    );
    drain_probe(&mut app);
}

/// The probe gets its OWN slot. Reusing `run` would put the app on
/// `Page::Progress`, showing a rip that is not happening.
#[test]
fn the_probe_does_not_occupy_the_rip_slot() {
    let mut app = App::new();
    app.open_probe(PROBE_SOURCE);
    assert!(app.run.is_none(), "the probe must not look like a rip");
    assert!(
        !matches!(app.page, Page::Progress),
        "the probe must not put the app on the progress page"
    );
    drain_probe(&mut app);
}

/// A tick with a probe outstanding and no rip must NOT stop the timer —
/// that would strand the result with nothing left to collect it.
#[test]
fn ticking_continues_while_the_probe_is_outstanding() {
    let mut app = App::new();
    app.probe = Some(Arc::new(probe_state(None, false)));
    let fx = app.tick();
    assert!(
        !fx.contains(&Effect::StopTicking),
        "the tick that collects the probe was cancelled before it ran: {fx:?}"
    );
    app.probe = None;
    assert!(
        app.tick().contains(&Effect::StopTicking),
        "with nothing outstanding the timer must stop"
    );
}

/// ...and one that is merely slow is still waited for: the deadline must
/// not cancel the working case.
#[test]
fn a_probe_still_within_its_deadline_is_kept() {
    let mut app = App::new();
    app.probe = Some(Arc::new(probe_state(None, false)));
    let fx = app.tick();
    assert!(app.probe.is_some(), "a live probe was thrown away");
    assert!(!fx.contains(&Effect::StopTicking), "{fx:?}");
}

/// A finished probe is applied on the tick, on the UI thread.
#[test]
fn a_probe_result_is_applied_by_the_tick() {
    let mut app = App::new();
    app.probe = Some(Arc::new(probe_state(Some(Ok(probe_scan())), true)));
    let fx = app.tick();
    assert!(app.probe.is_none(), "a collected probe must clear its slot");
    assert_eq!(app.source, PROBE_SOURCE, "the scanned source must be set");
    assert_eq!(app.view().disc_present, Some(true));
    assert!(matches!(app.page, Page::Titles));
    assert_eq!(app.tree.title_count(), 1);
    assert!(
        !fx.contains(&Effect::StopTicking),
        "the open disc keeps the tick for its watch: {fx:?}"
    );
}

#[test]
fn empty_page_copy_distinguishes_ready_empty_and_unanswered_tray() {
    let base = crate::strings::get("gui.page.empty_subtitle");
    assert_eq!(crate::ui::empty_description(None), base);
    assert_eq!(
        crate::ui::empty_description(Some(true)),
        "Open it from the list below."
    );
    assert_eq!(crate::ui::empty_description(Some(false)), base);
    assert!(!crate::ui::empty_description(Some(false)).contains("No disc"));
    assert_eq!(crate::ui::empty_heading(None), "Open a source");
    assert_eq!(crate::ui::empty_heading(Some(true)), "Disc inserted");
    assert_eq!(
        crate::ui::empty_heading(Some(false)),
        crate::strings::get("gui.page.empty_title")
    );
}

/// The user did not wait. A probe landing after they opened something
/// else must not replace the tree under them.
#[test]
fn a_late_probe_result_does_not_clobber_what_the_user_opened() {
    let mut app = App::new();
    app.source = "iso:///the/one/they/chose.iso".to_string();
    app.page = Page::Titles;
    app.probe = Some(Arc::new(probe_state(Some(Ok(probe_scan())), true)));
    app.tick();
    assert_eq!(
        app.source, "iso:///the/one/they/chose.iso",
        "the probe overwrote the source the user chose"
    );
    assert_eq!(
        app.tree.title_count(),
        0,
        "the probe replaced the user's tree"
    );
}

/// A worker that panicked sets `done` with no result. The probe is
/// optional: drop it silently rather than panicking the UI thread.
#[test]
fn a_probe_that_left_no_result_is_dropped_silently() {
    let mut app = App::new();
    let before = app.log.len();
    app.probe = Some(Arc::new(probe_state(None, true)));
    app.tick();
    assert!(app.probe.is_none());
    assert_eq!(app.log.len(), before, "a dead probe must say nothing");
}

#[test]
fn explicit_async_open_reports_failure_on_tick() {
    let mut app = App::new();
    let before = app.log.len();
    let fx = app.open_async("/nonexistent/freemkv-async-open-test.iso");
    assert!(fx.contains(&Effect::StartTicking));
    assert!(app.opening());
    let announced: Vec<LogKind> = app.log[before..].iter().map(|l| l.kind).collect();
    assert_eq!(
        announced,
        [LogKind::Detail],
        "the open is announced, no more"
    );
    for _ in 0..500 {
        app.tick();
        if !app.opening() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(!app.opening());
    assert!(app.log.len() > before + 1, "the failure is logged");
    assert!(matches!(app.page, Page::Empty));
}

#[test]
fn pending_open_keeps_ticks_and_blocks_ripping_until_result_is_applied() {
    let mut app = App::new();
    app.source = "previous.iso".into();
    let (tx, rx) = std::sync::mpsc::channel();
    app.opening = Some(rx);
    assert!(!app.view().can_run);
    assert!(app.dispatch(Cmd::Run).is_empty());
    assert!(!app.tick().contains(&Effect::StopTicking));
    tx.send(OpenedSource {
        path: "scanned.iso".into(),
        scanned: Ok(probe_scan()),
        preflight: Some((
            open_preflight_titles(&probe_scan(), &app.settings),
            Ok(vec![]),
        )),
    })
    .unwrap();
    let fx = app.tick();
    assert!(fx.contains(&Effect::StopTicking));
    assert_eq!(app.source, "scanned.iso");
    assert_eq!(app.tree.title_count(), 1);
    assert!(app.view().can_run);
    assert!(
        app.log
            .iter()
            .any(|l| l.text == crate::strings::get("gui.log.ready_rip"))
    );
}

#[test]
fn another_open_or_launch_probe_cannot_replace_an_explicit_scan() {
    let mut app = App::new();
    let (tx, rx) = std::sync::mpsc::channel();
    app.opening = Some(rx);
    assert!(app.open_async("disc://").is_empty());
    assert_eq!(app.open_probe("disc://"), vec![Effect::Redraw]);
    assert!(app.probe.is_none());
    tx.send(OpenedSource {
        path: "first.mkv".into(),
        scanned: Ok(probe_scan()),
        preflight: None,
    })
    .unwrap();
    app.tick();
    assert_eq!(app.source, "first.mkv");
}

#[test]
fn closing_during_open_discards_the_late_result() {
    let mut app = App::new();
    let (tx, rx) = std::sync::mpsc::channel();
    app.opening = Some(rx);
    app.dispatch(Cmd::Close);
    assert!(!app.opening());
    assert!(
        tx.send(OpenedSource {
            path: "disc://".into(),
            scanned: Ok(probe_scan()),
            preflight: None,
        })
        .is_err()
    );
    app.tick();
    assert!(app.source.is_empty());
    assert!(matches!(app.page, Page::Empty));
}

#[test]
fn failed_scan_worker_releases_ui_and_reports_error() {
    let mut app = App::new();
    let (tx, rx) = std::sync::mpsc::channel();
    app.opening = Some(rx);
    let before = app.log.len();
    drop(tx);
    assert!(app.tick().contains(&Effect::StopTicking));
    assert!(!app.opening());
    assert_eq!(app.log.len(), before + 1);
}

/// The unit-test scan: a live drive is refused without being touched, so no test
/// depends on (or waits on) whatever hardware the machine running it has.
pub(super) fn no_drive_scan(
    path: &str,
    keys: &KeyConfig,
    tok: &OpenToken,
    ticks: OpenTicks,
) -> Result<Scanned, String> {
    if crate::engine::is_disc_source(path) {
        return Err(NO_DRIVE_IN_TESTS.to_string());
    }
    scan_source(path, keys, tok, ticks)
}
pub(super) fn no_drive_probe(
    path: &str,
    keys: &KeyConfig,
    tok: &OpenToken,
    ticks: OpenTicks,
) -> Result<Scanned, String> {
    if crate::engine::is_disc_source(path) {
        return Err(NO_DRIVE_IN_TESTS.to_string());
    }
    probe_source(path, keys, tok, ticks)
}
const NO_DRIVE_IN_TESTS: &str = "unit tests never open a drive";
pub(super) fn no_drive_presence(_: &str) -> Option<bool> {
    None
}

#[test]
fn unit_tests_never_reach_a_real_drive() {
    let mut app = App::new();
    let before = app.log.len();
    app.open(PROBE_SOURCE);
    assert_eq!(app.view().disc_present, None);
    assert_eq!(
        app.log.get(before).map(|l| l.text.as_str()),
        Some(NO_DRIVE_IN_TESTS)
    );
    app.open_probe(PROBE_SOURCE);
    drain_probe(&mut app);
    assert_eq!(app.log.len(), before + 1, "the probe stays silent");
}

#[test]
fn a_failed_launch_probe_proves_the_tray_is_empty() {
    let mut app = App::new();
    app.open_probe(PROBE_SOURCE);
    drain_probe(&mut app);
    assert!(app.source.is_empty());
    assert_eq!(app.view().disc_present, Some(false));
}

// The ready screen showed its disc, so silence and "No disc" would both be wrong.
#[test]
fn a_listed_disc_that_does_not_open_at_startup_says_why() {
    let mut app = App::new();
    app.home_drives = vec![HomeDrive {
        device: "/dev/sr0".into(),
        display: "Drive E".into(),
        legacy_label: "Drive E".into(),
        present: Some(true),
    }];
    let p = ProbeState::new("disc:///dev/sr0", PROBE_GRACE);
    finish_probe(&p, Err("E6000 unreadable".into()));
    app.probe = Some(Arc::new(p));
    app.tick();
    assert!(logged(&app, "E6000 unreadable"), "{:?}", app.log);
    assert_eq!(app.view().disc_present, Some(true));
}

#[test]
fn a_closed_source_leaves_nothing_of_its_scan() {
    let mut app = App::new();
    app.apply_scan("iso:///nonexistent.iso", Ok(probe_scan()), false);
    assert!(app.pick_scan.is_some());
    app.dispatch(Cmd::Close);
    assert!(app.pick_scan.is_none() && app.title_sizes.is_empty() && app.title_ids.is_empty());
}

// ── An explicit open while the launch probe holds the drive ─────────────

fn probe_state(result: Option<Result<Scanned, String>>, done: bool) -> ProbeState {
    let mut p = ProbeState::new(PROBE_SOURCE, PROBE_GRACE);
    p.result = Mutex::new(result);
    p.done = AtomicBool::new(done);
    p
}

// ── Stop design v5 §4.3: the open token and the launch probe (T29) ──────────
// T29 scaled: a 100 ms idle window, so each case runs in well under a second.
const T29: std::time::Duration = std::time::Duration::from_millis(100);

// Wait up to `cap` for `tok`'s Stop; `true` if it came.
fn stopped_within(tok: &OpenToken, cap: std::time::Duration) -> bool {
    let until = std::time::Instant::now() + cap;
    loop {
        if tok.halt.is_cancelled() {
            return true;
        }
        if std::time::Instant::now() >= until {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

// Tick until the probe is collected and no open is outstanding; the elapsed time.
fn settle(app: &mut App) -> std::time::Duration {
    let started = std::time::Instant::now();
    while app.probe.is_some() || app.opening() {
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "never settled"
        );
        app.tick();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    started.elapsed()
}

// Released by the test once its probe has progressed for four windows.
static PROGRESSING_DONE: AtomicBool = AtomicBool::new(false);

fn progressing_probe(
    _: &str,
    _: &KeyConfig,
    tok: &OpenToken,
    _: OpenTicks,
) -> Result<Scanned, String> {
    while !PROGRESSING_DONE.load(Ordering::Acquire) && !tok.halt.is_cancelled() {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    match tok.halt.is_cancelled() {
        true => Err("stopped".to_string()),
        false => Ok(probe_scan()),
    }
}

// FT15a (T29): "the probe's `Progress` moves every 0.5 × window for 4 windows → the
// result is adopted". Per spec; do not change without a spec citation. The test moves
// the progress before each tick, so a slow runner's late wake-up never reads as idle.
#[test]
fn probe_progressing_past_30s_is_kept() {
    let mut app = App::new();
    (app.probe_scan, app.probe_window) = (progressing_probe, T29);
    app.open_probe(PROBE_SOURCE);
    let started = std::time::Instant::now();
    while started.elapsed() < T29 * 4 {
        let probe = app.probe.clone().expect("the probe is still running");
        probe.token.progress.bump();
        app.tick();
        assert!(
            !probe.token.halt.is_cancelled(),
            "T29 left a progressing probe alone"
        );
        std::thread::sleep(T29 / 2);
    }
    PROGRESSING_DONE.store(true, Ordering::Release);
    // Collected only once done: a tick before then would count the wake-up as idle.
    let probe = app.probe.clone().expect("the probe is still running");
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !probe.done.load(Ordering::Acquire) {
        assert!(
            std::time::Instant::now() < until,
            "the probe never finished"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    settle(&mut app);
    assert_eq!(
        app.source, PROBE_SOURCE,
        "a progressing probe's result is kept"
    );
    assert!(matches!(app.page, Page::Titles));
}

// One READ in recovery: `busy()` held for 3 windows with no CDB completing.
fn recovering_probe(
    _: &str,
    _: &KeyConfig,
    tok: &OpenToken,
    _: OpenTicks,
) -> Result<Scanned, String> {
    let _read = tok.progress.busy();
    std::thread::sleep(T29 * 3);
    match tok.halt.is_cancelled() {
        true => Err("stopped".to_string()),
        false => Ok(probe_scan()),
    }
}

// FT15e (T29): "one READ `Stall`ed for 60 s (scaled; `busy()` held) with no other
// progress → the probe survives and completes". Per spec.
#[test]
fn probe_not_cancelled_during_long_recovery_read() {
    let mut app = App::new();
    (app.probe_scan, app.probe_window) = (recovering_probe, T29);
    app.open_probe(PROBE_SOURCE);
    settle(&mut app);
    assert_eq!(app.source, PROBE_SOURCE, "the probe completed");
}

static FROZEN_SAW_STOP: AtomicBool = AtomicBool::new(false);
static FROZEN_STOPPED_AT: Mutex<Option<std::time::Instant>> = Mutex::new(None);
fn frozen_probe(_: &str, _: &KeyConfig, tok: &OpenToken, _: OpenTicks) -> Result<Scanned, String> {
    let stopped = stopped_within(tok, std::time::Duration::from_secs(3));
    *FROZEN_STOPPED_AT.lock().unwrap() = Some(std::time::Instant::now());
    FROZEN_SAW_STOP.store(stopped, Ordering::SeqCst);
    Err(String::new())
}

// FT15b (T29): "no progress → the open token is cancelled at window; the worker releases
// the drive; silent" (§5.0: "must fire within window + 1 s").
#[test]
fn probe_frozen_30s_is_cancelled_and_releases() {
    let mut app = App::new();
    (app.probe_scan, app.probe_window) = (frozen_probe, T29);
    let before = app.log.len();
    let opened = std::time::Instant::now();
    app.open_probe(PROBE_SOURCE);
    settle(&mut app);
    assert!(
        FROZEN_SAW_STOP.load(Ordering::SeqCst),
        "the probe's token was never cancelled"
    );
    // The bound is on the cancel firing, not on the worker's exit and collection after it.
    let fired = FROZEN_STOPPED_AT
        .lock()
        .unwrap()
        .expect("the probe saw the stop")
        - opened;
    assert!(
        fired <= T29 + std::time::Duration::from_secs(1),
        "{fired:?}"
    );
    assert_eq!(
        app.log.len(),
        before,
        "a probe nobody asked for stays silent"
    );
    assert!(app.source.is_empty() && matches!(app.page, Page::Empty));
}

static HOLD_RELEASED: Mutex<Option<std::time::Instant>> = Mutex::new(None);
fn holding_probe(_: &str, _: &KeyConfig, tok: &OpenToken, _: OpenTicks) -> Result<Scanned, String> {
    stopped_within(tok, std::time::Duration::from_secs(3));
    std::thread::sleep(std::time::Duration::from_millis(50));
    *HOLD_RELEASED.lock().unwrap() = Some(std::time::Instant::now());
    Err("stopped".to_string())
}
// FT15c's alone: no other test may stamp it.
static OTHER_OPENED: Mutex<Option<std::time::Instant>> = Mutex::new(None);
fn other_open(_: &str, _: &KeyConfig, _: &OpenToken, _: OpenTicks) -> Result<Scanned, String> {
    *OTHER_OPENED.lock().unwrap() = Some(std::time::Instant::now());
    Ok(probe_scan())
}
fn plain_open(_: &str, _: &KeyConfig, _: &OpenToken, _: OpenTicks) -> Result<Scanned, String> {
    Ok(probe_scan())
}

// FT15c (§4.3): an Open of another source "cancels the probe's open token and keeps the
// `PendingOpen` pending"; it runs "only once the probe worker reports `done`", and "The UI
// shows 'waiting for the drive' meanwhile". The Open no longer fails with "busy".
#[test]
fn open_during_probe_cancels_probe_then_opens() {
    const OTHER: &str = "disc:///dev/ft15c-other";
    let mut app = App::new();
    (app.probe_scan, app.probe_window, app.scan) = (holding_probe, PROBE_GRACE, other_open);
    app.open_probe(PROBE_SOURCE);
    let probe = app.probe.clone().expect("probe out");
    app.open(OTHER);
    assert!(
        stopped_within(&probe.token, std::time::Duration::ZERO),
        "probe not cancelled"
    );
    let waiting = crate::strings::get("stop.waiting_for_drive");
    assert!(
        app.log.iter().any(|l| l.text == waiting),
        "no 'waiting for the drive'"
    );
    settle(&mut app);
    let (held, opened) = (
        *HOLD_RELEASED.lock().unwrap(),
        *OTHER_OPENED.lock().unwrap(),
    );
    assert!(opened.expect("the Open ran") >= held.expect("the probe let go"));
    assert_eq!(app.source, OTHER, "the Open succeeded");
}

static IDLE_SAW_STOP: AtomicBool = AtomicBool::new(false);
fn idle_probe(_: &str, _: &KeyConfig, tok: &OpenToken, _: OpenTicks) -> Result<Scanned, String> {
    if stopped_within(tok, T29 * 4) {
        IDLE_SAW_STOP.store(true, Ordering::SeqCst);
        return Err("stopped".to_string());
    }
    Ok(probe_scan())
}

static FT15D_RESCANS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
fn counted_open(_: &str, _: &KeyConfig, _: &OpenToken, _: OpenTicks) -> Result<Scanned, String> {
    FT15D_RESCANS.fetch_add(1, Ordering::SeqCst);
    Ok(probe_scan())
}

// FT15d (T29): "a same-source Open adopts a probe that then idles past the window
// (scaled) → not cancelled; the result is adopted; a source change still cancels it".
#[test]
fn adopted_probe_is_never_cancelled_by_t29() {
    let mut app = App::new();
    (app.probe_scan, app.probe_window, app.scan) = (idle_probe, T29, counted_open);
    app.open_probe(PROBE_SOURCE);
    app.open(PROBE_SOURCE);
    settle(&mut app);
    assert!(
        !IDLE_SAW_STOP.load(Ordering::SeqCst),
        "T29 cancelled an adopted probe"
    );
    assert_eq!(
        FT15D_RESCANS.load(Ordering::SeqCst),
        0,
        "not adopted: scanned again"
    );
    assert_eq!(app.source, PROBE_SOURCE, "the probe's result is adopted");

    let mut app = App::new();
    (app.probe_scan, app.probe_window, app.scan) = (idle_probe, T29, plain_open);
    app.open_probe(PROBE_SOURCE);
    let probe = app.probe.clone().expect("probe out");
    app.open(PROBE_SOURCE);
    app.open("disc:///dev/ft15d-other");
    assert!(
        stopped_within(&probe.token, std::time::Duration::ZERO),
        "source change"
    );
    settle(&mut app);
}

static FT14_HELD: Mutex<Vec<OpenToken>> = Mutex::new(Vec::new());
fn held_open(_: &str, _: &KeyConfig, tok: &OpenToken, _: OpenTicks) -> Result<Scanned, String> {
    FT14_HELD.lock().unwrap().push(tok.clone());
    stopped_within(tok, std::time::Duration::from_secs(3));
    Err("stopped".to_string())
}

// FT14 (§4.3), App half: "the source changing (a new Open); the window closing; Quit"
// each cancel the in-flight open's token.
#[test]
fn gui_open_token_is_cancelled_by_a_new_open_close_and_quit() {
    for how in ["open", "close", "quit"] {
        FT14_HELD.lock().unwrap().clear();
        let mut app = App::new();
        app.scan = held_open;
        app.open_async("iso:///ft14/a.iso");
        let tok = loop {
            if let Some(t) = FT14_HELD.lock().unwrap().first().cloned() {
                break t;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        match how {
            "open" => drop(app.open("iso:///ft14/b.iso")),
            "close" => drop(app.dispatch(Cmd::Close)),
            _ => drop(app.dispatch(Cmd::Quit)),
        }
        assert!(
            stopped_within(&tok, std::time::Duration::from_secs(1)),
            "{how}"
        );
    }
}

// A probe the drive never answers, even after its Stop, is abandoned rather than waited
// on for the life of the process: the worker can't be killed (blocked in the driver),
// but the UI stops waiting for it. Per spec (§4.3: "The UI thread never blocks").
#[test]
fn a_probe_that_never_answers_is_abandoned_instead_of_ticking_forever() {
    let mut app = App::new();
    app.probe_window = T29;
    let probe = Arc::new(ProbeState::new(PROBE_SOURCE, T29));
    app.probe = Some(probe.clone());
    let started = std::time::Instant::now();
    let mut fx = Vec::new();
    while app.probe.is_some() && started.elapsed() < std::time::Duration::from_secs(2) {
        fx = app.tick();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(
        app.probe.is_none(),
        "still waiting on a probe that never answers"
    );
    assert!(
        probe.token.halt.is_cancelled(),
        "abandoned only after its Stop"
    );
    assert!(fx.contains(&Effect::StopTicking), "{fx:?}");
    assert!(app.source.is_empty() && matches!(app.page, Page::Empty));
}

static FRESH_OPENS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
fn fresh_open(_: &str, _: &KeyConfig, _: &OpenToken, _: OpenTicks) -> Result<Scanned, String> {
    FRESH_OPENS.fetch_add(1, Ordering::SeqCst);
    Ok(probe_scan())
}

// §4.3: "A pending Open for the **same** source still adopts the probe's result", but a
// probe its Stop ended has no result: the Open runs afresh, with no stop error shown.
#[test]
fn a_cancelled_probe_that_failed_is_not_adopted() {
    let mut app = App::new();
    app.scan = fresh_open;
    let probe = Arc::new(probe_state(None, false));
    probe.token.halt.cancel();
    app.probe = Some(probe.clone());
    app.open(PROBE_SOURCE);
    let before = app.log.len();
    finish_probe(&probe, Err("E9001 stopped".to_string()));
    settle(&mut app);
    assert_eq!(FRESH_OPENS.load(Ordering::SeqCst), 1, "the Open ran afresh");
    assert_eq!(app.source, PROBE_SOURCE);
    assert!(
        !app.log[before..].iter().any(|l| l.text.contains("stopped")),
        "a spurious stop error"
    );
}

fn in_flight_probe(app: &mut App) -> Arc<ProbeState> {
    let p = Arc::new(probe_state(None, false));
    app.probe = Some(p.clone());
    p
}

fn finish_probe(p: &ProbeState, r: Result<Scanned, String>) {
    *p.result.lock().unwrap() = Some(r);
    p.done.store(true, Ordering::Release);
}

fn tick_until_settled(app: &mut App) {
    for _ in 0..500 {
        app.tick();
        if app.probe.is_none() && !app.opening() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    panic!("the open never settled");
}

static ADOPT_SCANS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
fn busy_drive_adopt(
    _: &str,
    _: &KeyConfig,
    _: &OpenToken,
    _: OpenTicks,
) -> Result<Scanned, String> {
    ADOPT_SCANS.fetch_add(1, Ordering::SeqCst);
    Err("drive busy".to_string())
}

#[test]
fn a_prompted_open_of_the_probed_drive_adopts_the_probe() {
    let mut app = App::new();
    app.scan = busy_drive_adopt;
    let p = in_flight_probe(&mut app);
    let before = app.log.len();
    app.open(PROBE_SOURCE);
    assert_eq!(
        ADOPT_SCANS.load(Ordering::SeqCst),
        0,
        "a second scan raced the probe for the drive"
    );
    assert_eq!(app.log.len(), before, "{:?}", &app.log[before..]);
    assert!(
        app.opening(),
        "the open must stay pending until the probe lands"
    );
    finish_probe(&p, Ok(probe_scan()));
    app.tick();
    assert_eq!(app.source, PROBE_SOURCE);
    assert!(matches!(app.page, Page::Titles));
    assert!(!app.opening());
}

static ADOPT_ASYNC_SCANS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
fn busy_drive_adopt_async(
    _: &str,
    _: &KeyConfig,
    _: &OpenToken,
    _: OpenTicks,
) -> Result<Scanned, String> {
    ADOPT_ASYNC_SCANS.fetch_add(1, Ordering::SeqCst);
    Err("drive busy".to_string())
}

#[test]
fn a_background_open_of_the_probed_drive_adopts_the_probe() {
    let mut app = App::new();
    app.scan = busy_drive_adopt_async;
    let p = in_flight_probe(&mut app);
    app.open_async(PROBE_SOURCE);
    finish_probe(&p, Ok(probe_scan()));
    tick_until_settled(&mut app);
    assert_eq!(ADOPT_ASYNC_SCANS.load(Ordering::SeqCst), 0);
    assert_eq!(app.source, PROBE_SOURCE);
    assert!(matches!(app.page, Page::Titles));
}

/// Adopted, the probe's failure is the answer to a question the user asked.
fn drive_busy(_: &str, _: &KeyConfig, _: &OpenToken, _: OpenTicks) -> Result<Scanned, String> {
    Err("drive busy".to_string())
}

#[test]
fn an_adopted_probe_failure_is_reported() {
    let mut app = App::new();
    app.scan = drive_busy;
    let p = in_flight_probe(&mut app);
    app.open(PROBE_SOURCE);
    finish_probe(&p, Err("no disc in the drive".to_string()));
    app.tick();
    assert!(
        app.log.iter().any(|l| l.text == "no disc in the drive"),
        "the user asked and was told nothing"
    );
    assert!(matches!(app.page, Page::Empty));

    let mut app = App::new();
    app.scan = drive_busy;
    let p = in_flight_probe(&mut app);
    app.open(PROBE_SOURCE);
    finish_probe(&p, Err(String::new()));
    app.tick();
    let last = app.log.last().map(|l| l.text.clone()).unwrap_or_default();
    assert!(
        !last.is_empty(),
        "an empty probe error must not become a blank line"
    );
}

static QUEUED_SCANS: Mutex<Vec<String>> = Mutex::new(Vec::new());
fn record_queued(
    path: &str,
    _: &KeyConfig,
    _: &OpenToken,
    _: OpenTicks,
) -> Result<Scanned, String> {
    QUEUED_SCANS.lock().unwrap().push(path.to_string());
    Ok(probe_scan())
}

/// Another drive URL may still be the drive the probe holds: it waits its turn.
#[test]
fn an_open_of_another_drive_url_waits_for_the_probe() {
    const OTHER: &str = "disc:///dev/the-other-one";
    let mut app = App::new();
    app.scan = record_queued;
    let p = in_flight_probe(&mut app);
    app.open(OTHER);
    assert!(
        QUEUED_SCANS.lock().unwrap().is_empty(),
        "scanned while the probe held the drive"
    );
    assert!(app.opening());
    let mut late = probe_scan();
    late.title_count = 7;
    finish_probe(&p, Ok(late));
    app.tick();
    assert_eq!(*QUEUED_SCANS.lock().unwrap(), vec![OTHER.to_string()]);
    assert_eq!(app.source, OTHER, "the user's open must win over the probe");
}

// Closed, the launch probe was forgotten while its worker still read the drive.
#[test]
fn a_drive_open_waits_for_the_closed_probe_to_let_go_or_be_given_up() {
    for answers in [true, false] {
        let mut app = App::new();
        app.scan = drive_busy;
        let p = Arc::new(ProbeState::new(PROBE_SOURCE, T29));
        app.probe = Some(p.clone());
        app.dispatch(Cmd::Close);
        assert!(app.probe.is_none() && p.token.halt.is_cancelled());
        app.open_async("disc:///dev/freemkv-test-next");
        assert!(app.opening.is_none() && app.pending.is_some());
        if answers {
            finish_probe(&p, Ok(probe_scan()));
        }
        tick_until_settled(&mut app);
        assert!(app.ending.is_none() && logged(&app, "drive busy"));
    }
}

/// A file needs no drive: it is opened at once, as before.
#[test]
fn a_file_open_does_not_wait_for_the_probe() {
    let mut app = App::new();
    let _p = in_flight_probe(&mut app);
    let before = app.log.len();
    app.open("iso:///nonexistent/freemkv-probe-wait-test.iso");
    assert!(app.log.len() > before, "the failure must be reported now");
    assert!(app.probe.is_none() && !app.opening());
}

// ── A finished run's notification ───────────────────────────────────────

fn tick_a_run_that_ended(outcome: crate::engine::RunOutcome) -> Vec<Effect> {
    let mut app = App::new();
    app.settings.notify_when_rip_finished = true;
    app.run_dest = "/out".to_string();
    // Repointed mid-rip (the preferences window can): not where this run wrote.
    app.output_dir = "/elsewhere".to_string();
    let st = Arc::new(RunState::default());
    *st.summary.lock().unwrap() = "summary".to_string();
    *st.outcome.lock().unwrap() = outcome;
    st.finished.store(true, Ordering::Release);
    app.run = Some(st);
    app.tick()
}

#[test]
fn information_row_follows_the_workers_resolved_episode_filename() {
    let mut app = App::new();
    let state = Arc::new(RunState::default());
    app.info = Some(InfoRows::starting("/in/Show.iso", "/out/Show_t1.mkv", None));
    app.run = Some(state.clone());
    *state.output_target.lock().unwrap() = Some("/out/Show_S01E04 - The Choice.mkv".into());
    app.tick();
    assert_eq!(
        app.info.as_ref().map(|info| info.output_file.as_str()),
        Some("/out/Show_S01E04 - The Choice.mkv")
    );
}

fn notification(fx: &[Effect]) -> Option<(String, Option<String>)> {
    fx.iter().find_map(|e| match e {
        Effect::NotifyRipFinished {
            title, output_dir, ..
        } => Some((title.clone(), output_dir.clone())),
        _ => None,
    })
}

#[test]
fn a_cancelled_or_failed_rip_is_not_announced_as_finished() {
    use crate::engine::RunOutcome::{Cancelled, Failed};
    for (outcome, key) in [
        (Cancelled, "gui.result.cancelled"),
        (Failed, "gui.result.nothing"),
    ] {
        let fx = tick_a_run_that_ended(outcome);
        assert_eq!(
            notification(&fx),
            Some((crate::strings::get(key), None)),
            "{outcome:?}: titled by its verdict, and nothing to reveal"
        );
    }
}

#[test]
fn a_completed_rip_reveals_the_folder_it_wrote_to() {
    let fx = tick_a_run_that_ended(crate::engine::RunOutcome::Completed);
    assert_eq!(
        notification(&fx).and_then(|(_, dir)| dir).as_deref(),
        Some("/out"),
        "not the output setting as it reads now"
    );
}

// ── Tree / language edge cases ──────────────────────────────────────────

fn node(type_s: &str, pid: Option<u16>, title_idx: usize) -> Node {
    Node {
        type_s: type_s.to_string(),
        desc: String::new(),
        checkable: pid.is_some(),
        checked: RefCell::new(true),
        kept: true,
        children: Vec::new(),
        info: String::new(),
        pid,
        title_idx,
        mirror: None,
        length: String::new(),
        size: String::new(),
        lang: String::new(),
        item: String::new(),
        format: String::new(),
        notes: String::new(),
    }
}

// Every redraw once copied each cell of every row, a few hundred on a full disc.
#[test]
fn a_redraw_shares_the_rows_until_a_tick_moves() {
    let app = picking(pick_disc());
    let rows = app.view().title_rows;
    assert!(Arc::ptr_eq(&rows, &app.view().title_rows));
    let title = rows.iter().position(|r| r.type_s == "Title").unwrap();
    app.tree.toggle(title);
    let now = app.view().title_rows;
    assert_ne!(rows[title].check, now[title].check);
    assert_eq!(rows_sig(&rows), rows_sig(&now));
}

/// The header row's `usize::MAX` sentinel must never become a title to rip.
#[test]
fn a_header_row_with_a_pid_is_not_a_phantom_title() {
    let tree = Tree {
        arena: vec![
            node("Audio", Some(0x1100), usize::MAX),
            node("Audio", Some(0x1101), 0),
        ],
        roots: vec![0, 1],
        ..Default::default()
    };
    let TitleStreams::PerTitle(per) = tree.ticked_streams_by_title() else {
        panic!("expected a per-title breakdown");
    };
    assert_eq!(per, vec![(0, vec![0x1101], vec![])]);
}

/// English names outside the picker list resolve regardless of case.
#[test]
fn a_language_name_outside_the_picker_matches_in_any_case() {
    for tag in ["welsh", "WELSH", "Welsh"] {
        assert_eq!(canonical_lang_code(tag).as_deref(), Some("cym"), "{tag}");
    }
    assert_eq!(canonical_lang_code("basque").as_deref(), Some("eus"));
}

/// A minimal scan result: one title, one row, enough for the tree to
/// count it.
fn probe_scan() -> Scanned {
    Scanned {
        selection_model: freemkv_engine::SelectionModel::from_titles(&[{
            let mut title = libfreemkv::DiscTitle::empty();
            title.duration_secs = 600.0;
            title
        }])
        .into_owned(),
        label: "PROBE_DISC".to_string(),
        volume_id: "PROBE_DISC".to_string(),
        rows: vec![crate::engine::Row {
            item: String::new(),
            format: String::new(),
            notes: String::new(),
            type_s: "Title".to_string(),
            desc: "1. (0 chapters)".to_string(),
            depth: 1,
            checkable: true,
            title: 0,
            info: String::new(),
            pid: None,
            duration_secs: 600.0,
            lang: String::new(),
            forced: false,
            mirrors: None,
            size_bytes: None,
        }],
        key_summary: "none".to_string(),
        title_count: 1,
        video_codecs: vec!["HEVC".to_string()],
        title_sizes: Vec::new(),
        capacity_bytes: 0,
        title_ids: Vec::new(),
        details: Vec::new(),
        keys: None,
        needs_disc: false,
        refusal: None,
        scan: None,
    }
}

/// A drive's Source size is what the scan says the rip reads: the ticked titles' total,
/// or the disc's capacity for a whole-disc output.
#[test]
fn a_drive_source_sizes_from_the_scan() {
    let sizes = [4_000_000_000, 0, 1_500_000_000];
    let iso = "Whole disc → ISO image";
    let mkv = "Selected titles → MKV";
    assert_eq!(
        scanned_source_bytes(mkv, &[0, 2], &sizes, 8_500_000_000),
        Some(5_500_000_000)
    );
    assert_eq!(
        scanned_source_bytes(iso, &[0], &sizes, 8_500_000_000),
        Some(8_500_000_000)
    );
    assert_eq!(
        scanned_source_bytes("Whole disc → decrypted folder", &[], &sizes, 8_500_000_000),
        Some(8_500_000_000)
    );
    // Unknown is never a guess: an unsized title, a title the scan does not
    // list, nothing ticked, or no capacity.
    assert_eq!(scanned_source_bytes(mkv, &[0, 1], &sizes, 1), None);
    assert_eq!(scanned_source_bytes(mkv, &[3], &sizes, 1), None);
    assert_eq!(scanned_source_bytes(mkv, &[], &sizes, 1), None);
    assert_eq!(scanned_source_bytes(iso, &[0], &sizes, 0), None);
}

/// The row shows a regular file's own length, else the scan's figure, else an em dash;
/// a folder's directory-entry size is never shown.
#[test]
fn the_source_size_row_uses_the_file_else_the_scan() {
    let dir = crate::ku_fixtures::TempDir::new("info-source-size");
    let iso = dir.path().join("Disc.iso");
    std::fs::write(&iso, [0u8; 2048]).unwrap();
    let iso = iso.to_str().unwrap();
    let folder = dir.path().to_str().unwrap();
    let row = |src: &str, scanned| InfoRows::starting(src, "/out/x.mkv", scanned);
    assert_eq!(
        row("disc://", Some(5 << 30)).source_size,
        fmt_bytes(5 << 30)
    );
    assert_eq!(row("disc://", None).source_size, "—");
    assert_eq!(row(folder, Some(3 << 30)).source_size, fmt_bytes(3 << 30));
    assert_eq!(row(folder, None).source_size, "—");
    assert_eq!(row(iso, Some(9 << 30)).source_size, fmt_bytes(2048));
}

/// Open keeps the scan's sizes for the Information panel, and a later
/// container open clears them.
#[test]
fn open_keeps_the_scans_title_sizes_and_capacity() {
    let mut app = App::new();
    let mut sc = probe_scan();
    sc.title_sizes = vec![7_000_000_000];
    sc.capacity_bytes = 8_500_000_000;
    app.apply_scan("disc:///dev/sr0", Ok(sc), true);
    assert_eq!(app.title_sizes, vec![7_000_000_000]);
    assert_eq!(app.capacity_bytes, 8_500_000_000);
    assert_eq!(
        scanned_source_bytes(
            &app.effective_format(),
            &app.tree.ticked_titles(),
            &app.title_sizes,
            app.capacity_bytes,
        )
        .map(fmt_bytes),
        Some(fmt_bytes(7_000_000_000))
    );
    app.apply_scan("/media/clip.mkv", Ok(probe_scan()), true);
    assert!(app.title_sizes.is_empty());
    assert_eq!(app.capacity_bytes, 0);
}

// A source pin: Start builds the panel from the scan's sizes for the ticked titles.
#[test]
fn start_sizes_the_source_row_from_the_scan() {
    let src = include_str!("ui.rs").replace("\r\n", "\n");
    let start = src
        .find("\n    fn start_run(&mut self)")
        .expect("start_run definition present");
    let body = &src[start..start + src[start..].find("\n    }\n").unwrap()];
    assert!(body.contains("scanned_source_bytes(\n            &self.effective_format(),\n            &titles,\n            &self.title_sizes,\n            self.capacity_bytes,\n        );"));
    assert!(body.contains("InfoRows::starting(&self.source, &out_file, scanned)"));
}

/// FK11, GUI half (KU §4.2 “GUI (image source or staged ISO) | An "Insert the disc"
/// prompt … and Retry”): an Open that needs the disc says so and arms the Retry, so
/// the next Start scans a drive instead of asking the key service again without it.
#[test]
fn an_open_that_needs_the_disc_prompts_and_arms_the_retry() {
    let mut app = App::new();
    let mut sc = probe_scan();
    sc.needs_disc = true;
    app.apply_scan("/media/capture.iso", Ok(sc), false);
    assert!(app.vid_retry, "the next Start is the Retry");
    let said = app
        .log
        .iter()
        .map(|l| l.text.clone())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(said.contains(&crate::engine::insert_disc_retry()), "{said}");
    app.apply_scan("/media/other.iso", Ok(probe_scan()), false);
    assert!(!app.vid_retry, "a new source starts afresh");
}

/// B2 (KU-F1 review; KU J15, "the key service is never called twice"): Open's
/// answered refusal is shown again at Start with no request, unless the key settings
/// changed, the keydb was updated, Start wants more than Open resolved, or Open's
/// failure was one that may pass.
#[test]
fn an_answered_refusal_at_open_is_shown_again_not_asked_again() {
    let out = std::env::temp_dir().join(format!("fmkv-b2-{}", std::process::id()));
    let refused = |may_pass: bool, titles: Vec<usize>| {
        let mut app = App::new();
        app.output_dir = out.display().to_string();
        let mut sc = probe_scan();
        // A real Open logs the refusal among its details (`scanned_with_keys`).
        sc.details = vec!["E7022 no key for this disc".into()];
        sc.refusal = Some(crate::engine::KeyRefusal {
            code: 7022,
            text: "E7022 no key for this disc".into(),
            titles,
            whole: false,
            source: crate::engine::source_state("/nonexistent/b2.iso"),
            may_pass,
            asked: crate::engine::KeySnapshot::of(&KeyConfig::from_settings(&app.settings)),
        });
        app.apply_scan("/nonexistent/b2.iso", Ok(sc), false);
        app
    };
    let mut app = refused(false, vec![0]);
    app.start_run();
    assert!(app.run.is_none(), "no second ask of an answered refusal");
    let said = app
        .log
        .iter()
        .filter(|l| l.text.contains("no key for this disc"))
        .count();
    assert_eq!(said, 2, "Open said it, and Start says it again");
    app.settings.keyserver_url = "https://keys.test/decode".into();
    app.start_run();
    assert!(app.run.is_some(), "a key-settings change asks again");

    let mut app = refused(true, vec![0]);
    app.start_run();
    assert!(app.run.is_some(), "a failure that may pass asks again");

    let mut app = refused(false, vec![]);
    app.start_run();
    assert!(
        app.run.is_some(),
        "Start wants a title Open did not resolve"
    );
}

/// B2, the other half: the refusal belongs to the settings the lookup RAN with. A switch from
/// "Local keydb only" to "keydb, then online" while the scan was still running was taken as
/// already asked, so every Start repeated E7022 and the key service was never asked.
#[test]
fn a_key_source_changed_while_a_disc_opens_is_asked_at_start() {
    use crate::ku_fixtures::*;
    let fx = bd_image(&[Some(K1)], 1);
    let dir = TempDir::new("key-source-mid-open");
    let iso = fx.write(dir.path(), "disc.iso").display().to_string();
    // A real keydb that lists another disc only.
    let keydb = dir.path().join("keydb.cfg");
    write_keydb(&bd_image(&[Some(K2)], 2), &keydb, &K2);
    let mut app = App::new();
    app.output_dir = dir.path().join("out").display().to_string();
    app.settings.selection = "All titles".into();
    app.settings.min_title_secs = "0".into();
    app.settings.keydb_path = keydb.display().to_string();
    app.settings.key_source = "Local keydb only".into();
    // Refused by the static address check, so the run asks no network.
    app.settings.keyserver_url = "https://0.0.0.0/decode".into();
    app.spawn_open(&iso);
    // The open has its copy of the settings; its result is only applied by a tick.
    app.settings.key_source = "keydb, then online".into();
    for _ in 0..3000 {
        app.tick();
        if !app.opening() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let log: Vec<&str> = app.log.iter().map(|l| l.text.as_str()).collect();
    assert!(log.iter().any(|l| l.starts_with("E7022")), "{log:?}");
    assert_eq!(app.tree.ticked_titles(), vec![0]);
    app.start_run();
    let run = app.run.as_ref().expect("Start asks the sources now set");
    run.cancel.store(true, Ordering::SeqCst);
}

fn slow_update(_current: &str) -> String {
    for _ in 0..500 {
        if UPDATE_GATE.load(Ordering::SeqCst) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    "stub verdict".into()
}

static UPDATE_GATE: AtomicBool = AtomicBool::new(false);

// The update check blocks on the network: the UI thread must hand it off and return.
#[test]
fn check_for_updates_does_not_block_the_ui_thread() {
    let mut app = App::new();
    app.update_fn = slow_update;
    let fx = app.dispatch(Cmd::CheckUpdates);
    assert!(fx.contains(&Effect::StartTicking), "{fx:?}");
    assert!(
        !app.log.iter().any(|l| l.text.contains("stub verdict")),
        "dispatch waited for the check"
    );
    UPDATE_GATE.store(true, Ordering::SeqCst);
    for _ in 0..500 {
        app.tick();
        if app.log.iter().any(|l| l.text.contains("stub verdict")) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    panic!("the verdict never reached the log");
}

// The macOS drop filter: folders and containers open, and so does an `.iso` in any case.
#[test]
fn is_openable_file_takes_containers_and_iso_in_any_case() {
    assert!(is_openable_file("/m/Movie.iso"));
    assert!(is_openable_file("/m/Movie.ISO"));
    assert!(is_openable_file("/m/Movie.mkv"));
    assert!(!is_openable_file("/m/Movie.txt"));
    assert!(!is_openable_file("/m/Movie"));
}

// A typo in a number field must not start the rip under the engine's reading of 0
// ("abort on any loss"), against what the user meant.
#[test]
fn an_unparsable_loss_limit_refuses_to_start() {
    let mut app = app_with_titles(&["H.264"]);
    app.source = "/m/a.iso".into();
    app.output_dir = "/out".into();
    app.settings.abort_lost_secs = "60s".into();
    app.dispatch(Cmd::Run);
    assert!(app.run.is_none(), "the rip started anyway");
    assert!(app.log.iter().any(|l| l.text.contains("60s")));
}

// A file dropped on the window mid-rip must not replace the model the rip is running under.
#[test]
fn open_is_refused_while_a_rip_runs() {
    let mut app = App::new();
    app.source = "/m/a.iso".into();
    app.page = Page::Progress;
    app.run = Some(Arc::default());
    assert!(app.open("/m/b.iso").is_empty());
    assert_eq!(app.source, "/m/a.iso");
    assert_eq!(app.page, Page::Progress);
}

// A failed open shows the empty page, so there must be no source left to Start.
#[test]
fn a_failed_open_leaves_no_source_to_start() {
    let mut app = App::new();
    app.source = "/m/a.iso".into();
    app.tree = Tree::from_scan(
        &probe_scan(),
        "All titles",
        0.0,
        &LangPrefs::default(),
        None,
    );
    app.apply_scan("/m/bad.iso", Err("unreadable".into()), false);
    assert_eq!(app.page, Page::Empty);
    assert!(app.source.is_empty());
    assert!(app.tree.arena.is_empty());
    assert!(!app.view().can_run);
}

fn app_with_titles(codecs: &[&str]) -> App {
    let mut sc = probe_scan();
    sc.rows = (0..codecs.len())
        .map(|t| {
            let mut r = sc.rows[0].clone();
            r.title = t;
            r
        })
        .collect();
    sc.title_count = codecs.len();
    sc.selection_model = freemkv_engine::SelectionModel::from_titles(&vec![
            libfreemkv::DiscTitle::empty();
            codecs.len()
        ])
    .into_owned();
    sc.video_codecs = codecs.iter().map(|c| c.to_string()).collect();
    let mut app = App::new();
    app.video_codecs = sc.video_codecs.clone();
    app.tree = Tree::from_scan(&sc, "All titles", 0.0, &LangPrefs::default(), None);
    app.format = "Selected titles → MP4".to_string();
    app
}

#[test]
fn mp4_mismatch_is_reported_when_mp4_is_really_the_format() {
    let app = app_with_titles(&["MPEG-2", "HEVC"]);
    assert!(app.effective_format().contains("MP4"));
    assert!(app.container_mismatch().is_some());
}

// A stale MP4 preference from an earlier source is not what this rip
// uses, so it must not raise an MP4 warning.
#[test]
fn a_stale_mp4_preference_raises_no_mismatch_when_mp4_is_not_offered() {
    let app = app_with_titles(&["MPEG-2"]);
    assert!(!app.effective_format().contains("MP4"));
    assert_eq!(app.container_mismatch(), None);
}

// Shells append the log incrementally keyed on `log_first`; if a trim or a
// clear failed to move it, they would append onto stale lines.
#[test]
fn log_first_moves_on_trim_and_clear_but_not_on_append() {
    let mut app = App::new();
    app.clear_log();
    let base = app.view().log_first;
    for i in 0..App::LOG_MAX {
        app.say(LogKind::Detail, &i.to_string());
    }
    assert_eq!(app.view().log_first, base, "appends alone keep the front");
    app.say(LogKind::Detail, "one more");
    let v = app.view();
    assert_eq!(v.log_first, base + App::LOG_TRIM as u64);
    assert_eq!(v.log[0].text, App::LOG_TRIM.to_string());
    let len = v.log.len() as u64;
    app.dispatch(Cmd::ClearLog);
    let v = app.view();
    assert!(v.log.is_empty());
    assert_eq!(v.log_first, base + App::LOG_TRIM as u64 + len);
}

fn tick_a_finished_run(notify: bool) -> Vec<Effect> {
    let mut app = App::new();
    app.settings.notify_when_rip_finished = notify;
    app.output_dir = "/out".to_string();
    app.run_dest = "/out".to_string();
    let st = Arc::new(RunState::default());
    *st.summary.lock().unwrap() = "3 titles written".to_string();
    st.finished
        .store(true, std::sync::atomic::Ordering::Release);
    app.run = Some(st);
    app.tick()
}

#[test]
fn a_finished_rip_notifies_when_the_setting_is_on() {
    let fx = tick_a_finished_run(true);
    let n: Vec<_> = fx
        .iter()
        .filter_map(|e| match e {
            Effect::NotifyRipFinished {
                body, output_dir, ..
            } => Some((body.as_str(), output_dir.as_deref())),
            _ => None,
        })
        .collect();
    assert_eq!(n, vec![("3 titles written", Some("/out"))]);
}

#[test]
fn a_finished_rip_stays_silent_when_the_setting_is_off() {
    let fx = tick_a_finished_run(false);
    assert!(
        fx.contains(&Effect::StopTicking),
        "the run must still finish"
    );
    assert!(
        !fx.iter()
            .any(|e| matches!(e, Effect::NotifyRipFinished { .. })),
        "got {fx:?}"
    );
}

// ── menu_layout tests ────────────────────────────────────────────────

#[test]
fn the_menu_layout_has_the_five_canonical_groups_in_display_order() {
    let groups = menu_layout(false);
    let ids: Vec<MenuGroupId> = groups.iter().map(|g| g.id).collect();
    // App group ships alongside the others; the Windows/Linux shells fold
    // it into File+Help when they build their native menu bar.
    assert_eq!(
        ids,
        vec![
            MenuGroupId::App,
            MenuGroupId::File,
            MenuGroupId::Edit,
            MenuGroupId::View,
            MenuGroupId::Help,
        ]
    );
    // Every group has at least one entry — an empty menu is always a bug.
    for group in &groups {
        assert!(
            !group.entries.is_empty(),
            "menu group {:?} is empty",
            group.id
        );
    }
}

#[test]
fn every_cmd_the_shells_dispatch_from_a_menu_is_reachable_from_the_layout() {
    // The set the current menu bar wires up. Adding a Cmd that a menu
    // fires means listing it here so the layout can be checked against
    // the shells' expectations.
    let expected: &[Cmd] = &[
        Cmd::Open,
        Cmd::OpenFolder,
        Cmd::Close,
        Cmd::SetOutput,
        Cmd::Run,
        Cmd::Eject,
        Cmd::SelectAll,
        Cmd::SelectNone,
        Cmd::Invert,
        Cmd::ToggleLog,
        Cmd::ClearLog,
        Cmd::Settings,
        Cmd::About,
        Cmd::Docs,
        Cmd::ShowLogFile,
        Cmd::CheckUpdates,
        Cmd::Quit,
    ];

    let mut found: Vec<Cmd> = Vec::new();
    for group in menu_layout(false) {
        for entry in group.entries {
            if let MenuEntry::Item(mi) = entry
                && let MenuAction::Cmd(c) = mi.action
            {
                found.push(c);
            }
        }
    }
    for c in expected {
        assert!(
            found.iter().any(|f| f == c),
            "Cmd::{c:?} is menu-driven on at least one shell but not in menu_layout"
        );
    }
}

#[test]
fn the_log_toggle_label_follows_the_layout_parameter() {
    // The whole point of taking `log_hidden` on `menu_layout` is that
    // a shell rebuilds its menu after the log is toggled and picks up
    // the new label without an extra "sync the label" call.
    let with_log_shown = menu_layout(false);
    let with_log_hidden = menu_layout(true);
    let toggle_label = |groups: &[MenuGroup]| -> String {
        for g in groups {
            for e in &g.entries {
                if let MenuEntry::Item(mi) = e
                    && mi.action == MenuAction::Cmd(Cmd::ToggleLog)
                {
                    return mi.label.clone();
                }
            }
        }
        panic!("ToggleLog missing from menu_layout")
    };
    assert_eq!(toggle_label(&with_log_shown), log_menu_label(false));
    assert_eq!(toggle_label(&with_log_hidden), log_menu_label(true));
    assert_ne!(
        toggle_label(&with_log_shown),
        toggle_label(&with_log_hidden),
        "the log toggle must swap between Show/Hide as the state changes"
    );
}

#[test]
fn the_log_menu_label_follows_the_state_not_one_fixed_action() {
    // The bug this pins: both shells built "Show log" once, at menu-build
    // time, so the item still read "Show log" while the log was on screen.
    assert_eq!(
        log_menu_label(true),
        crate::strings::get("gui.menu.show_log")
    );
    assert_eq!(
        log_menu_label(false),
        crate::strings::get("gui.menu.hide_log")
    );
    assert_ne!(log_menu_label(true), log_menu_label(false));
}

#[test]
fn toggling_the_log_flips_the_menu_label_in_the_view() {
    let mut a = App::new();
    // The log starts visible, so the item offers to hide it.
    assert!(!a.view().log_hidden);
    assert_eq!(a.view().log_menu_label, log_menu_label(false));
    a.dispatch(Cmd::ToggleLog);
    assert!(a.view().log_hidden);
    assert_eq!(a.view().log_menu_label, log_menu_label(true));
}

#[test]
fn an_empty_scan_yields_an_empty_tree() {
    // No source means no rows — the shell shows its empty page rather
    // than a placeholder disc.
    let t = Tree::from_scan(
        &crate::engine::Scanned {
            selection_model: Default::default(),
            label: String::new(),
            volume_id: String::new(),
            title_count: 0,
            key_summary: String::new(),
            video_codecs: vec![],
            title_sizes: Vec::new(),
            capacity_bytes: 0,
            title_ids: vec![],
            rows: vec![],
            details: vec![],
            keys: None,
            needs_disc: false,
            refusal: None,
            scan: None,
        },
        AUTOMATIC,
        0.0,
        &LangPrefs::default(),
        None,
    );
    assert!(t.roots.is_empty());
    assert!(t.arena.is_empty());
}

// Every string the picker can offer must have a gui.format.* key present in en.json:
// format_label's catch-all otherwise renders correctly under en while staying
// untranslatable elsewhere.
#[test]
fn every_offered_format_has_a_translation_key_present_in_english() {
    let en: serde_json::Value =
        serde_json::from_str(freemkv_i18n::bundled_locale_json("en").expect("en is bundled"))
            .expect("en.json parses");

    // Both source kinds, both MP4 states — the union is every string the
    // picker can ever show.
    let mut offered: Vec<&str> = [(true, true), (true, false), (false, true), (false, false)]
        .into_iter()
        .flat_map(|(disc, mp4)| output_formats(disc, mp4).into_iter().flatten())
        .collect();
    offered.sort_unstable();
    offered.dedup();
    assert!(!offered.is_empty(), "the picker offers nothing");

    for canon in offered {
        let key = format_key(canon).unwrap_or_else(|| {
            panic!("{canon:?} has no gui.format key — it can never be translated")
        });

        // The key must resolve in en.json, not merely exist in the match.
        let mut node = &en;
        for part in key.split('.') {
            node = node
                .get(part)
                .unwrap_or_else(|| panic!("{key} ({canon:?}) is missing from en.json"));
        }
        let text = node
            .as_str()
            .unwrap_or_else(|| panic!("{key} is not a string in en.json"));

        // English is the canonical text by definition: if they diverge, the
        // engine matches one string while the user picked another.
        assert_eq!(
            text, canon,
            "{key} in en.json does not match the canonical picker string"
        );
    }
}

// A canonical format's localized label must resolve back to that exact canonical string, or
// a one-way label is a setting that silently reverts. REGRESSION PIN.
#[test]
fn every_offered_format_round_trips_through_its_label() {
    for (disc, mp4) in [(true, true), (true, false), (false, true), (false, false)] {
        for canon in output_formats(disc, mp4).into_iter().flatten() {
            let label = format_label(canon);
            assert_eq!(
                format_from_label(&label, disc, mp4),
                Some(canon),
                "label {label:?} does not resolve back to {canon:?}"
            );
        }
    }
}

// ── Eject (C12): used to be a stub that always said "the source is a file",
// even with a disc open. The SCSI work is behind `eject_fn`; no drive is touched.

use std::sync::atomic::AtomicUsize;

static EJECT_CALLS: AtomicUsize = AtomicUsize::new(0);

fn fake_eject_ok(_source: &str) -> Result<String, String> {
    EJECT_CALLS.fetch_add(1, Ordering::SeqCst);
    Ok("/dev/fake0".into())
}

fn fake_eject_err(_source: &str) -> Result<String, String> {
    Err("E1000: fake0".into())
}

fn drain_eject(app: &mut App) {
    for _ in 0..2_000 {
        app.tick();
        if app.ejecting.is_none() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    panic!("the eject worker never finished");
}

fn logged(app: &App, needle: &str) -> bool {
    app.log.iter().any(|l| l.text.contains(needle))
}

#[test]
fn eject_action_is_decided_by_source_kind() {
    assert_eq!(eject_action("disc://"), EjectAction::Eject);
    assert_eq!(eject_action("disc:///dev/disk4"), EjectAction::Eject);
    for file in [
        "",
        "/m/Movie.iso",
        "/m/BDMV_DIR",
        "mkv:///m/a.mkv",
        "iso:///m/a.iso",
    ] {
        assert_eq!(eject_action(file), EjectAction::NothingToEject, "{file}");
    }
}

#[test]
fn eject_on_a_disc_source_runs_off_thread_and_clears_the_stale_disc() {
    let mut app = App::new();
    app.eject_fn = fake_eject_ok;
    app.source = "disc://".into();
    app.page = Page::Titles;
    app.disc_label = "MOVIE".into();
    let before = EJECT_CALLS.load(Ordering::SeqCst);
    let fx = app.dispatch(Cmd::Eject);
    assert!(
        !logged(&app, &crate::strings::get("gui.log.nothing_eject")),
        "a disc source must not be reported as a file"
    );
    assert!(
        fx.contains(&Effect::StartTicking),
        "the result is collected on the tick: {fx:?}"
    );
    drain_eject(&mut app);
    assert!(
        EJECT_CALLS.load(Ordering::SeqCst) > before,
        "the eject never ran"
    );
    assert!(
        app.source.is_empty(),
        "the ejected disc's source must be closed"
    );
    assert_eq!(app.page, Page::Empty);
    assert!(app.disc_label.is_empty());
}

#[test]
fn a_failed_eject_is_reported_and_keeps_the_disc_open() {
    let mut app = App::new();
    app.eject_fn = fake_eject_err;
    app.source = "disc:///dev/fake0".into();
    app.page = Page::Titles;
    app.dispatch(Cmd::Eject);
    drain_eject(&mut app);
    assert!(
        logged(&app, "E1000: fake0"),
        "the failure must reach the log"
    );
    assert_eq!(app.source, "disc:///dev/fake0");
    assert_eq!(app.page, Page::Titles);
}

#[test]
fn eject_on_a_file_source_still_says_nothing_to_eject() {
    let mut app = App::new();
    app.eject_fn = fake_eject_err;
    app.source = "/m/Movie.iso".into();
    let fx = app.dispatch(Cmd::Eject);
    assert!(logged(&app, &crate::strings::get("gui.log.nothing_eject")));
    assert!(!fx.contains(&Effect::StartTicking));
    assert!(app.ejecting.is_none());
}

// Stop design v5 §3.2 (A): "the GUI updates on the next frame"; ST-I2's strings
// "stopping; … finishing" (§5.7). A Stop after every title is written ends Done.
// Per spec; do not change without a spec citation proving otherwise.
#[test]
fn a_stop_says_stopping_and_finishing_once_every_title_is_written() {
    let mut app = App::new();
    let st: Arc<RunState> = Arc::default();
    app.run = Some(st.clone());
    app.run_titles = 2;
    let (stopping, finishing) = (
        crate::strings::get("stop.stopping"),
        crate::strings::get("stop.finishing"),
    );
    assert_ne!(app.view().saving_current, stopping, "no Stop yet");
    app.dispatch(Cmd::Cancel);
    let v = app.view();
    assert_eq!(
        (v.saving_current, v.saving_overall),
        (stopping.clone(), stopping)
    );
    st.titles_done.store(2, Ordering::SeqCst);
    let v = app.view();
    assert_eq!(
        (v.saving_current, v.saving_overall),
        (finishing.clone(), finishing)
    );
}

// A run's progress as its worker reports it, with both bars sampled after every step.
struct Bars {
    app: App,
    st: Arc<RunState>,
    seen: Vec<(f64, f64)>,
    // The sample at which the last title's final byte was written.
    last_byte: Option<usize>,
}

impl Bars {
    fn new(sizes: &[u64]) -> Self {
        let mut app = App::new();
        let st: Arc<RunState> = Arc::default();
        app.run = Some(st.clone());
        app.run_titles = sizes.len();
        st.plan_titles(sizes.iter().copied().enumerate().collect());
        let mut b = Bars {
            app,
            st,
            seen: vec![],
            last_byte: None,
        };
        b.sample();
        b
    }

    fn sample(&mut self) -> (f64, f64) {
        let v = self.app.view();
        self.seen.push((v.bar_current, v.bar_overall));
        (v.bar_current, v.bar_overall)
    }

    fn tick(&mut self, pass: &'static str, done: u64, total: u64) -> (f64, f64) {
        self.st.progress(&freemkv_engine::Progress {
            pass: pass.into(),
            bytes_done: done,
            bytes_total: total,
            ..Default::default()
        });
        self.sample()
    }

    // One title written in four ticks, counted the way the worker counts it.
    fn title(&mut self, idx: usize, size: u64) -> (f64, f64) {
        self.st.title_start(idx);
        assert_eq!(self.sample().0, 0.0, "title {idx} starts its bar at 0");
        for q in 1..=4 {
            self.tick("mux", size * q / 4, size);
        }
        if idx + 1 == self.app.run_titles {
            self.last_byte = Some(self.seen.len() - 1);
        }
        self.st.titles_done.fetch_add(1, Ordering::SeqCst);
        self.sample();
        self.st.title_end(idx);
        let boundary = self.sample();
        if idx + 1 < self.app.run_titles {
            assert_eq!(
                boundary.0, 0.0,
                "title {idx} ends with the next title bar reset"
            );
        }
        boundary
    }

    // The bottom bar never decreases; the top one only at a title's start (checked there).
    fn assert_overall_monotonic(&self) {
        for w in self.seen.windows(2) {
            assert!(w[1].1 >= w[0].1, "overall went backwards: {:?}", self.seen);
        }
    }

    fn assert_full_only_at_end(&self) {
        assert_eq!(self.seen.last().unwrap().1, 100.0, "overall ends full");
        let before = &self.seen[..self.last_byte.expect("the last title ran")];
        assert!(
            before.iter().all(|s| s.1 < 100.0),
            "overall full before the last title ended: {:?}",
            self.seen
        );
    }
}

#[test]
fn two_titles_reset_the_top_bar_and_fill_the_bottom_bar_by_halves() {
    let mut b = Bars::new(&[1000, 1000]);
    assert_eq!(b.title(0, 1000), (0.0, 50.0));
    b.title(1, 1000);
    // Halfway through the second title: the top bar is its half, the bottom three quarters.
    assert!(b.seen.contains(&(50.0, 75.0)), "{:?}", b.seen);
    b.assert_overall_monotonic();
    b.assert_full_only_at_end();
}

#[test]
fn three_titles_never_run_either_bar_backwards_across_a_boundary() {
    let mut b = Bars::new(&[600, 600, 600]);
    let ends: Vec<f64> = (0..3).map(|i| b.title(i, 600).1).collect();
    for (e, want) in ends.iter().zip([100.0 / 3.0, 200.0 / 3.0, 100.0]) {
        assert!((e - want).abs() < 1e-9, "{ends:?}");
    }
    b.assert_overall_monotonic();
    b.assert_full_only_at_end();
    // Within a title the top bar only rises; it drops only at a start.
    let resets = b.seen.windows(2).filter(|w| w[1].0 < w[0].0).count();
    assert_eq!(
        resets, 2,
        "top bar resets once per later title: {:?}",
        b.seen
    );
}

#[test]
fn the_bottom_bar_weighs_titles_by_bytes_not_by_count() {
    let mut b = Bars::new(&[100, 300, 600]);
    assert_eq!(b.title(0, 100).1, 10.0);
    assert_eq!(b.title(1, 300).1, 40.0);
    assert_eq!(b.title(2, 600).1, 100.0);
    b.assert_overall_monotonic();
    b.assert_full_only_at_end();
}

fn near(got: (f64, f64), want: (f64, f64)) -> bool {
    (got.0 - want.0).abs() < 1e-9 && (got.1 - want.1).abs() < 1e-9
}

// #103: a single-pass 3-title run. At each title boundary the top bar has just reached 100%
// for the title ending and restarts at 0% for the next; the bottom bar is a third per title.
#[test]
fn three_titles_show_the_title_and_the_whole_job_at_each_boundary() {
    let mut b = Bars::new(&[1000, 1000, 1000]);
    for idx in 0..3 {
        let after = b.title(idx, 1000);
        let job = (idx + 1) as f64 * 100.0 / 3.0;
        let before = b.seen[b.seen.len() - 2];
        assert!(near(before, (100.0, job)), "title {idx} ends: {before:?}");
        let next = if idx < 2 { 0.0 } else { 100.0 };
        assert!(near(after, (next, job)), "after title {idx}: {after:?}");
    }
    b.assert_overall_monotonic();
    b.assert_full_only_at_end();
}

// #103, #111: multi-pass reads every title before muxing any. The top bar follows one
// title at a time; the bottom bar gives the read 94% of the job and the muxes the last 6%.
#[test]
fn a_staged_three_title_read_shows_one_title_at_a_time() {
    let mut b = Bars::new(&[1000, 1000, 1000]);
    b.st.begin_read();
    // The read stages 10% more than the titles: 3300 bytes for 3000.
    for (done, top, at) in [
        (550, 50.0, 500.0),
        (1089, 99.0, 990.0),
        (1100, 0.0, 1000.0),
        (2189, 99.0, 1990.0),
        (2200, 0.0, 2000.0),
        (3300, 100.0, 3000.0),
    ] {
        let got = b.tick("sweep", done, 3300);
        assert!(
            near(got, (top, at / 3000.0 * 94.0)),
            "read at {done}: {got:?}"
        );
    }
    for (idx, want) in [(0, 96.0), (1, 98.0), (2, 100.0)] {
        let after = b.title(idx, 1000).1;
        assert!((after - want).abs() < 1e-9, "after title {idx}: {after}");
    }
    b.assert_overall_monotonic();
    b.assert_full_only_at_end();
}

// #103, #111: during a staged read, the top bar gets its title's share of the read ETA
// while the bottom bar shows the whole job's: the read left plus the conversion, which the
// bar counts as 6% beside the read's 94%.
#[test]
fn a_staged_read_gives_the_top_bar_its_titles_share_of_the_eta() {
    let b = Bars::new(&[1000, 1000, 1000]);
    b.st.begin_read();
    b.st.progress(&freemkv_engine::Progress {
        pass: "sweep".into(),
        bytes_done: 1500,
        bytes_total: 3000,
        eta_secs: Some(300),
        ..Default::default()
    });
    // Half of the second title (500 bytes) of the 1500 the read has left: a third.
    let p = *b.st.prog.lock().unwrap();
    assert_eq!(p.eta_secs, Some(100));
    // Half the read takes 300 s, so all of it 600 s and the conversion 600 * 6 / 94 s.
    assert_eq!(p.batch_eta_secs, Some(338));
    let v = b.app.view();
    assert!(
        v.caption_overall.contains("5:38"),
        "expected overall remaining time in {:?}",
        v.caption_overall
    );
}

// #111: single-pass and multi-pass muxes estimate total remaining time across titles,
// hold steady near title boundaries, match the last title's ETA, and omit unknown sizes.
#[test]
fn multi_title_mux_estimates_remaining_batch_duration() {
    let b = Bars::new(&[1000, 1000, 1000]);
    b.st.title_start(0);
    b.st.progress(&freemkv_engine::Progress {
        pass: "mux".into(),
        bytes_done: 500,
        bytes_total: 1000,
        eta_secs: Some(100),
        ..Default::default()
    });
    // 500 bytes left in title 0 (100s -> 5 B/s) plus 2000 bytes in titles 1 and 2 (400s).
    assert_eq!(b.st.prog.lock().unwrap().batch_eta_secs, Some(500));

    // Near the end of title 0, cached mux throughput prevents a 1s rounding spike.
    b.st.progress(&freemkv_engine::Progress {
        pass: "mux".into(),
        bytes_done: 990,
        bytes_total: 1000,
        eta_secs: Some(1),
        ..Default::default()
    });
    assert_eq!(b.st.prog.lock().unwrap().batch_eta_secs, Some(401));

    // Across the boundary into title 1, the cached rate keeps an estimate until convergence.
    b.st.title_end(0);
    b.st.title_start(1);
    assert_eq!(b.st.prog.lock().unwrap().batch_eta_secs, Some(400));

    // On the last title, batch ETA equals the engine's ETA for that title.
    b.st.title_end(1);
    b.st.title_start(2);
    b.st.progress(&freemkv_engine::Progress {
        pass: "mux".into(),
        bytes_done: 500,
        bytes_total: 1000,
        eta_secs: Some(42),
        ..Default::default()
    });
    assert_eq!(b.st.prog.lock().unwrap().batch_eta_secs, Some(42));
    b.st.title_end(2);
    assert_eq!(b.st.prog.lock().unwrap().batch_eta_secs, None);
}

// #111: patch passes and unknown title sizes omit batch ETA; switching from read to mux
// never leaks disc-read speed into local mux estimates.
#[test]
fn patch_passes_and_unknown_sizes_do_not_fabricate_batch_eta() {
    let b = Bars::new(&[1000, 1000]);
    b.st.begin_read();
    b.st.progress(&freemkv_engine::Progress {
        pass: "sweep".into(),
        bytes_done: 1000,
        bytes_total: 2000,
        eta_secs: Some(200),
        ..Default::default()
    });
    // The read's 200 s, and 400 * 6 / 94 s of conversion.
    assert_eq!(b.st.prog.lock().unwrap().batch_eta_secs, Some(226));
    b.st.progress(&freemkv_engine::Progress {
        pass: "patch-scrape".into(),
        bytes_done: 10,
        bytes_total: 64,
        eta_secs: Some(15),
        ..Default::default()
    });
    assert_eq!(b.st.prog.lock().unwrap().batch_eta_secs, None);
    b.st.title_start(0);
    assert_eq!(b.st.prog.lock().unwrap().batch_eta_secs, None);

    let unknown = Bars::new(&[0, 1000]);
    unknown.st.title_start(0);
    unknown.st.progress(&freemkv_engine::Progress {
        pass: "mux".into(),
        bytes_done: 500,
        bytes_total: 1000,
        eta_secs: Some(50),
        ..Default::default()
    });
    assert_eq!(unknown.st.prog.lock().unwrap().batch_eta_secs, None);
}

// The end of the read is not the end of the job: the conversion still to come keeps its
// time, without a spike from an engine estimate that rounds to a second.
#[test]
fn the_batch_time_left_at_the_end_of_a_read_is_the_conversions() {
    let b = Bars::new(&[1000, 1000]);
    b.st.begin_read();
    let at = |bytes_done, eta| {
        b.st.progress(&freemkv_engine::Progress {
            pass: "sweep".into(),
            bytes_done,
            bytes_total: 2000,
            eta_secs: Some(eta),
            ..Default::default()
        });
        b.st.prog.lock().unwrap().batch_eta_secs
    };
    // 940 s of read: 60 s of conversion.
    assert_eq!(at(1000, 470), Some(530));
    assert_eq!(at(1998, 1), Some(61));
    assert_eq!(at(2000, 0), Some(60));
}

#[test]
fn a_multipass_read_counts_toward_the_bottom_bar_and_never_rewinds_it() {
    let mut b = Bars::new(&[1000, 1000]);
    b.st.begin_read();
    b.sample();
    for q in 1..=4 {
        b.tick("sweep", 500 * q, 2000);
    }
    assert_eq!(b.sample(), (100.0, 94.0), "read done: its 94% of the job");
    // A patch pass is its own pass on the top bar; the read stays counted below.
    assert_eq!(b.tick("patch-scrape", 0, 64), (0.0, 94.0));
    assert_eq!(b.title(0, 1000).1, 97.0);
    assert_eq!(b.title(1, 1000).1, 100.0);
    b.assert_overall_monotonic();
    b.assert_full_only_at_end();
}

#[test]
fn preparing_three_titles_is_labelled_as_a_read_before_the_first_mkv() {
    let mut b = Bars::new(&[1000, 1000, 1000]);
    b.st.begin_read();
    // 48% of the read is into the second title's share: the top bar is that title's 44%,
    // and the bottom bar 48% of the read's 94%.
    let (top, overall) = b.tick("sweep", 1440, 3000);
    assert!(
        (top - 44.0).abs() < 1e-9 && (overall - 45.12).abs() < 1e-9,
        "{top} {overall}"
    );
    let reading = b.app.view();
    assert_eq!(
        reading.saving_current,
        crate::strings::fmt_or(
            "gui.progress.reading_title",
            "Reading title {n} of {total}",
            &[("n", "2"), ("total", "3")]
        )
    );
    assert_eq!(
        reading.saving_overall,
        crate::strings::get_or(
            "gui.progress.reading_saving_titles",
            "Reading and saving all titles"
        )
    );
    b.tick("sweep", 3000, 3000);
    b.st.title_start(0);
    assert_eq!(b.sample(), (0.0, 94.0));
    assert_eq!(
        b.app.view().saving_current,
        crate::strings::fmt_or(
            "gui.progress.writing_title",
            "Writing {container} {n} of {total}",
            &[("container", "MKV"), ("n", "1"), ("total", "3")]
        )
    );
    assert_eq!(b.app.view().saving_overall, reading.saving_overall);
    b.title(0, 1000);
    b.title(1, 1000);
    b.title(2, 1000);
    b.assert_overall_monotonic();
    b.assert_full_only_at_end();
}

#[test]
fn an_unknown_title_size_shows_no_batch_percentage() {
    let mut b = Bars::new(&[0, 1000]);
    b.title(0, 0);
    b.title(1, 1000);
    assert!(b.seen.iter().all(|s| s.1 == 0.0), "{:?}", b.seen);
}

#[test]
fn a_single_title_shows_one_bar_with_the_bottom_mirroring_it() {
    let mut b = Bars::new(&[1000]);
    b.st.title_start(0);
    assert_eq!(b.tick("mux", 250, 1000), (25.0, 25.0));
    assert!(!b.app.view().show_overall_bar);
}

#[test]
fn whole_disc_progress_is_one_operation_despite_selected_episode_count() {
    for format in ["Whole disc → ISO image", "Whole disc → decrypted folder"] {
        for selected in [1, 3] {
            for passes in [0, 1, 3] {
                for raw in [false, true] {
                    if raw && !format.contains("ISO") {
                        continue;
                    }
                    let mut b = Bars::new(&[]);
                    b.app.source = "disc://test".into();
                    b.app.format = format.into();
                    b.app.settings.raw = raw;
                    b.app.run_titles = selected;
                    assert_eq!(b.app.effective_format(), format);
                    let phases: &[&str] = match passes {
                        0 => &["copy"],
                        1 => &["sweep"],
                        _ => &["sweep", "patch-scrape", "patch-trim"],
                    };
                    for &pass in phases {
                        assert_eq!(b.tick(pass, 25, 100).0, 25.0);
                        assert!(
                            !b.app.view().show_overall_bar,
                            "{format}, selected={selected}, raw={raw}, pass={pass}"
                        );
                        b.tick(pass, 100, 100);
                    }
                    let mut b = Bars::new(&[]);
                    b.app.source = "disc://test".into();
                    b.app.format = format.into();
                    b.app.settings.raw = raw;
                    b.app.run_titles = selected;
                    b.tick(phases[0], 40, 100);
                    b.st.cancel.store(true, Ordering::Relaxed);
                    let v = b.app.view();
                    assert_eq!(v.bar_current, 40.0, "Stop must not invent completion");
                    assert_eq!(
                        v.saving_current,
                        crate::strings::get_or("stop.stopping", "Stopping…")
                    );
                }
            }
        }
    }
}

#[test]
fn title_progress_matrix_covers_all_offered_sinks_and_recovery_pass_counts() {
    let formats = output_formats(
        true,
        Fit {
            mp4: true,
            mpg: true,
        },
    );
    for format in formats
        .into_iter()
        .flatten()
        .filter(|f| !f.starts_with("Whole disc"))
    {
        for sizes in [vec![1000], vec![1000, 1000, 1000], vec![100, 300, 600]] {
            for passes in [0, 1, 3] {
                let mut b = Bars::new(&sizes);
                b.app.source = "disc://test".into();
                b.app.format = format.into();
                assert_eq!(b.app.effective_format(), format);
                assert_eq!(b.app.view().show_overall_bar, sizes.len() > 1);
                if passes > 0 {
                    let total = sizes.iter().sum::<u64>();
                    b.st.begin_read();
                    b.tick("sweep", total / 2, total);
                    b.tick("sweep", total, total);
                    for pass in ["patch-scrape", "patch-trim", "patch-scrape"]
                        .into_iter()
                        .take(passes - 1)
                    {
                        assert_eq!(b.tick(pass, 0, 100), (0.0, 94.0));
                        b.tick(pass, 50, 100);
                        b.tick(pass, 100, 100);
                    }
                }
                for (idx, size) in sizes.iter().copied().enumerate() {
                    b.title(idx, size);
                }
                b.assert_overall_monotonic();
                b.assert_full_only_at_end();
            }
        }
    }
}

#[test]
fn the_eject_button_shows_for_an_idle_disc_source_only() {
    let mut app = App::new();
    app.source = "disc://".into();
    app.page = Page::Titles;
    assert!(app.view().eject_visible);
    app.run = Some(Arc::default());
    assert!(!app.view().eject_visible, "hidden while a rip runs");
    app.run = None;
    app.eject_fn = fake_eject_gated;
    app.dispatch(Cmd::Eject);
    assert!(
        !app.view().eject_visible,
        "hidden while an eject is in flight"
    );
    EJECT_GATE.store(true, Ordering::SeqCst);
    drain_eject(&mut app);
    app.source = "/m/Movie.iso".into();
    assert!(!app.view().eject_visible);
}

// Released by the tests that use it; every waiter ends up released, so
// sharing one gate across parallel tests can only shorten a wait.
static EJECT_GATE: AtomicBool = AtomicBool::new(false);

fn fake_eject_gated(_source: &str) -> Result<String, String> {
    while !EJECT_GATE.load(Ordering::SeqCst) {
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    Ok("/dev/fake0".into())
}

#[test]
fn a_finished_eject_never_closes_a_source_opened_meanwhile() {
    let mut app = App::new();
    app.eject_fn = fake_eject_gated;
    app.source = "disc://".into();
    app.page = Page::Titles;
    app.dispatch(Cmd::Eject);
    // A drop-to-open during the eject is refused outright...
    app.open("/m/Other.iso");
    assert_eq!(app.source, "disc://", "open must wait for the eject");
    // ...and even if a source changes anyway, the verdict leaves it alone.
    app.source = "/m/Other.iso".into();
    EJECT_GATE.store(true, Ordering::SeqCst);
    drain_eject(&mut app);
    assert_eq!(app.source, "/m/Other.iso");
    assert_eq!(app.page, Page::Titles);
}

// ── The disc watch: a disc that left its drive never leaves its titles behind ──

fn disc_gone(_: &str) -> Option<bool> {
    Some(false)
}

fn disc_still_in(_: &str) -> Option<bool> {
    Some(true)
}

// An idle disc source with its title tree, as a finished rip leaves it.
fn idle_disc(page: Page, presence: fn(&str) -> Option<bool>) -> App {
    let mut app = app_with_titles(&["MPEG-2"]);
    app.source = "disc://".into();
    app.page = page;
    app.presence_fn = presence;
    app.presence_every = std::time::Duration::ZERO;
    app
}

fn tick_until_watched(app: &mut App) {
    for _ in 0..2_000 {
        app.tick();
        if app.presence.is_none() && app.presence_at.is_some() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    panic!("the presence check never finished");
}

#[test]
fn done_with_the_disc_gone_returns_to_the_start_screen() {
    let mut app = idle_disc(Page::Result, disc_gone);
    app.dismiss_result();
    assert_eq!(app.page, Page::Empty, "no titles of a disc that is gone");
    assert!(app.source.is_empty() && app.tree.arena.is_empty());
}

#[test]
fn done_with_the_disc_still_in_returns_to_its_titles() {
    let mut app = idle_disc(Page::Result, disc_still_in);
    app.dismiss_result();
    assert_eq!(app.page, Page::Titles);
    assert_eq!(app.source, "disc://");
}

#[test]
fn done_with_a_file_source_returns_to_its_titles() {
    let mut app = idle_disc(Page::Result, disc_gone);
    app.source = "/m/Movie.iso".into();
    app.dismiss_result();
    assert_eq!(app.page, Page::Titles);
    assert_eq!(app.source, "/m/Movie.iso");
}

#[test]
fn a_disc_removed_while_idle_on_its_titles_resets_to_the_start_screen() {
    let mut app = idle_disc(Page::Titles, disc_gone);
    tick_until_watched(&mut app);
    assert_eq!(app.page, Page::Empty);
    assert_eq!(app.view().disc_present, Some(false));
    assert!(app.source.is_empty() && app.tree.arena.is_empty());
    // The ready screen it returns to watches for drives, even while there is none.
    for _ in 0..50 {
        let fx = app.tick();
        assert!(!fx.contains(&Effect::StopTicking), "{fx:?}");
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

#[test]
fn an_idle_disc_keeps_the_tick_for_its_watch() {
    let mut app = idle_disc(Page::Titles, disc_still_in);
    tick_until_watched(&mut app);
    let fx = app.tick();
    assert!(!fx.contains(&Effect::StopTicking), "{fx:?}");
    assert!(
        !fx.contains(&Effect::Redraw),
        "no redraw per idle tick: {fx:?}"
    );
    assert_eq!(app.page, Page::Titles);
}

#[test]
fn a_rip_that_ejected_its_disc_keeps_its_result_until_done() {
    let mut app = idle_disc(Page::Progress, disc_gone);
    let st = Arc::new(RunState::default());
    st.finished.store(true, Ordering::Release);
    app.run = Some(st);
    let fx = app.tick();
    assert!(
        !fx.contains(&Effect::StopTicking),
        "the watch needs the tick"
    );
    tick_until_watched(&mut app);
    assert_eq!(app.page, Page::Result, "the outcome stays on screen");
    assert!(
        app.tree.arena.is_empty(),
        "but the gone disc's titles do not"
    );
    app.dismiss_result();
    assert_eq!(app.page, Page::Empty);
}

// Close on that Result page, the disc already gone, leaves it like Done does.
#[test]
fn close_on_a_result_whose_disc_left_returns_to_the_start_screen() {
    let mut app = idle_disc(Page::Progress, disc_gone);
    let st = Arc::new(RunState::default());
    st.finished.store(true, Ordering::Release);
    app.run = Some(st);
    app.tick();
    tick_until_watched(&mut app);
    assert_eq!(app.page, Page::Result);
    assert!(app.source.is_empty());
    app.dispatch(Cmd::Close);
    assert_eq!(app.page, Page::Empty);
}

// Reveal on the Result page opens the folder the rip wrote, even if Settings moved the
// destination meanwhile.
#[test]
fn reveal_names_the_folder_the_rip_wrote() {
    let mut app = App::new();
    app.output_dir = "/A".into();
    assert_eq!(app.result_dir(), "/A", "no rip yet: the chosen folder");
    let mut form = opened_form(&mut app);
    app.run_dest = "/A".into();
    app.run = Some(Arc::default());
    form.dest_dir = "/B".into();
    app.dispatch(Cmd::CommitSettings(Box::new(form)));
    settle_workers(&mut app);
    assert_eq!(app.output_dir, "/B", "the next rip follows the new default");
    assert_eq!(app.result_dir(), "/A");
}

static PRESENCE_CALLS: AtomicUsize = AtomicUsize::new(0);

fn counted_gone(_: &str) -> Option<bool> {
    PRESENCE_CALLS.fetch_add(1, Ordering::SeqCst);
    Some(false)
}

#[test]
fn the_watch_never_touches_the_drive_during_a_rip() {
    let mut app = idle_disc(Page::Progress, counted_gone);
    app.run = Some(Arc::default());
    let before = PRESENCE_CALLS.load(Ordering::SeqCst);
    for _ in 0..5 {
        app.tick();
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert!(app.presence.is_none(), "no check started");
    assert_eq!(PRESENCE_CALLS.load(Ordering::SeqCst), before);
    assert_eq!(app.page, Page::Progress);
    assert_eq!(app.source, "disc://");
}

#[test]
fn a_verdict_that_lands_during_a_rip_is_dropped() {
    let mut app = idle_disc(Page::Titles, disc_gone);
    let (tx, rx) = std::sync::mpsc::channel();
    app.presence = Some(("disc://".into(), rx));
    app.run = Some(Arc::default());
    app.page = Page::Progress;
    tx.send(Some(false)).unwrap();
    app.tick();
    assert_eq!(app.source, "disc://");
    assert_eq!(app.page, Page::Progress);
}

#[test]
fn an_app_eject_still_resets_and_a_late_verdict_spares_a_later_source() {
    let mut app = idle_disc(Page::Titles, disc_still_in);
    app.eject_fn = fake_eject_ok;
    app.dispatch(Cmd::Eject);
    drain_eject(&mut app);
    assert_eq!(app.page, Page::Empty);
    assert!(app.source.is_empty());
    // A check still out for the ejected disc lands after a file was opened.
    let mut app = idle_disc(Page::Titles, disc_gone);
    let (tx, rx) = std::sync::mpsc::channel();
    app.presence = Some(("disc://".into(), rx));
    app.source = "/m/Other.iso".into();
    tx.send(Some(false)).unwrap();
    app.tick();
    assert_eq!(app.source, "/m/Other.iso");
    assert_eq!(app.page, Page::Titles);
}

#[test]
fn an_unknown_answer_keeps_the_disc_open() {
    let mut app = idle_disc(Page::Titles, no_drive_presence);
    tick_until_watched(&mut app);
    assert_eq!(app.page, Page::Titles);
    assert_eq!(app.source, "disc://");
}

#[test]
fn picks_stay_out_of_settings_when_persistence_is_off() {
    let mut app = picking(pick_disc());
    app.settings.persist_stream_preferences = false;
    app.pick_audio(Some("deu"));
    app.pick_subtitles(SubPick::None);
    assert_eq!(app.pick_prefs.audio, vec!["deu".to_string()]);
    assert!(app.settings.audio_langs.is_empty());
    assert_eq!(app.settings.subtitle_mode, "all");
}

#[test]
fn settings_commit_keeps_picks_the_form_never_touched() {
    let mut app = picking(pick_disc());
    // The form was opened before the pick, so it still holds the old values.
    let before = app.settings.clone();
    app.pick_audio(Some("deu"));
    app.pick_subtitles(SubPick::None);
    let mut edited = before.clone();
    edited.dest_dir = "/elsewhere".into();
    let merged = app.commit_settings(&before, edited);
    assert_eq!(merged.dest_dir, "/elsewhere");
    assert_eq!(merged.audio_langs, "deu");
    assert_eq!(merged.subtitle_mode, "none");
    assert_eq!(
        serde_json::to_value(&app.settings).unwrap(),
        serde_json::to_value(&merged).unwrap()
    );
}

#[test]
fn settings_commit_takes_picks_the_form_did_change() {
    let mut app = picking(pick_disc());
    let before = app.settings.clone();
    app.pick_audio(Some("deu"));
    let mut edited = before.clone();
    edited.audio_langs = "fra".into();
    let merged = app.commit_settings(&before, edited);
    assert_eq!(merged.audio_langs, "fra");
}

// #99: the bar's title mode is remembered across a restart the way its language picks are,
// as Settings' default selection. The main-window-only modes leave the saved one alone.
#[test]
fn the_title_mode_is_remembered_as_the_default_selection() {
    let mut app = picking(pick_disc());
    let form = app.settings.clone();
    app.pick_titles("All titles");
    assert_eq!(app.settings.selection, "All titles");
    app.pick_titles(AUTOMATIC);
    assert_eq!(app.settings.selection, AUTOMATIC);
    app.pick_titles("Longest title");
    assert_eq!(app.settings.selection, "Longest title");
    // "No titles" is a one-off clearing of the ticks, never a default to open with.
    app.pick_titles("No titles");
    assert_eq!(app.pick_mode, "No titles");
    assert!(app.tree.ticked_titles().is_empty());
    assert_eq!(app.settings.selection, "Longest title");
    // A Settings form opened before the picks does not undo them.
    let merged = app.commit_settings(&form, form.clone());
    assert_eq!(merged.selection, "Longest title");

    // After a restart the next disc opens in the remembered mode.
    let mut restarted = App::new();
    restarted.settings = app.settings.clone();
    restarted.apply_scan("/b.iso", Ok(pick_disc()), true);
    assert_eq!(restarted.view().pick.unwrap().title, "Longest title");

    // With remembering off, the mode stays out of Settings, as the languages do.
    let mut off = picking(pick_disc());
    off.settings.persist_stream_preferences = false;
    let saved = off.settings.selection.clone();
    off.pick_titles("All titles");
    assert_eq!(off.pick_mode, "All titles");
    assert_eq!(off.settings.selection, saved);
}

// The Settings form's presentation language is checked on commit: a tag that is not a
// language keeps the previous value and says why, in every shell.
#[test]
fn presentation_language_all_and_none_are_not_languages() {
    for bad in ["all", "none", "None", " ALL ", "und", "MUL", "zxx", "mis"] {
        assert!(!crate::strings::is_presentation_language(bad), "{bad}");
    }
    for ok in ["", "  ", "de", "fra", "German"] {
        assert!(crate::strings::is_presentation_language(ok), "{ok}");
    }
}

#[test]
fn settings_commit_refuses_a_presentation_language_that_is_not_a_language() {
    let mut app = picking(pick_disc());
    app.settings.presentation_language = "de".into();
    let before = app.settings.clone();
    let mut edited = before.clone();
    edited.presentation_language = "xx".into();
    edited.dest_dir = "/elsewhere".into();
    let merged = app.commit_settings(&before, edited);
    assert_eq!(merged.presentation_language, "de");
    assert_eq!(merged.dest_dir, "/elsewhere");
    let last = app
        .log
        .last()
        .map(|line| line.text.clone())
        .unwrap_or_default();
    assert!(
        last.contains("Unknown presentation language \"xx\"") && !last.contains("E9083"),
        "{last}"
    );
    let mut edited = merged.clone();
    edited.presentation_language = "fr".into();
    assert_eq!(
        app.commit_settings(&merged, edited).presentation_language,
        "fr"
    );
}

#[test]
fn subtitle_mode_round_trips_through_lang_prefs() {
    for mode in ["all", "forced", "none"] {
        let s = crate::settings::Settings {
            subtitle_mode: mode.into(),
            ..Default::default()
        };
        assert_eq!(LangPrefs::from_settings(&s).subtitle_mode(), mode);
    }
}

// ── shell policy owned by the core: quit, Settings commit, keydb, key service ──

#[test]
fn a_quit_asks_exactly_once_and_only_while_a_rip_runs() {
    assert!(!needs_rip_confirmation(false, false));
    assert!(!needs_rip_confirmation(false, true));
    assert!(needs_rip_confirmation(true, false));
    // Already chose "Stop & Quit": the close that follows must not ask again.
    assert!(!needs_rip_confirmation(true, true));
}

// The tick that sees a rip finish keeps the timer while a worker is still out (a Settings
// write, a key-service URL check, a recheck), as the idle tick does: its answer is collected.
#[test]
fn a_finished_rip_keeps_ticking_for_workers_still_out() {
    let mut app = App::new();
    let (_check_tx, check_rx) = std::sync::mpsc::channel();
    app.keyserver_check = Some(check_rx);
    let st = Arc::new(RunState::default());
    st.finished.store(true, Ordering::SeqCst);
    app.run = Some(st);
    let fx = app.tick();
    assert!(app.run.is_none(), "the finish was seen");
    assert!(!fx.contains(&Effect::StopTicking), "{fx:?}");
    let (_save_tx, save_rx) = std::sync::mpsc::channel();
    app.keyserver_check = None;
    app.saving = Some((save_rx, true));
    let st = Arc::new(RunState::default());
    st.finished.store(true, Ordering::SeqCst);
    app.run = Some(st);
    assert!(!app.tick().contains(&Effect::StopTicking));
}

#[test]
fn stop_and_quit_latches_cancels_and_lets_the_close_through() {
    let mut app = App::new();
    assert_eq!(app.dispatch(Cmd::QuitRequested), vec![Effect::Quit]);
    let st = Arc::new(RunState::default());
    // Already down, so the bounded wait answers at once.
    st.finished.store(true, Ordering::SeqCst);
    app.run = Some(st.clone());
    assert_eq!(app.dispatch(Cmd::QuitRequested), vec![Effect::ConfirmQuit]);
    // "Keep ripping" changes nothing: the next close asks again.
    assert_eq!(app.dispatch(Cmd::QuitRequested), vec![Effect::ConfirmQuit]);
    app.confirm_quit();
    assert!(
        st.cancel.load(Ordering::SeqCst),
        "Stop & Quit never stopped the rip"
    );
    // `running()` stays true until the worker is collected; the latch answers.
    assert!(app.running());
    assert_eq!(app.dispatch(Cmd::QuitRequested), vec![Effect::Quit]);
}

#[test]
fn a_failed_keydb_update_is_a_notice_and_never_shows_the_panic_payload() {
    let ok = keydb_update_line(Ok(Ok("keydb updated — 3 entries".into())));
    assert_eq!(ok, (LogKind::Result, "keydb updated — 3 entries".into()));
    let err = keydb_update_line(Ok(Err("keydb download failed: 404".into())));
    assert_eq!(err, (LogKind::Notice, "keydb download failed: 404".into()));
    let owned: std::thread::Result<Result<String, String>> =
        Err(Box::new(format!("KEY {}", "0123abcd")));
    let (kind, msg) = keydb_update_line(owned);
    assert_eq!(kind, LogKind::Notice);
    assert!(!msg.contains("0123abcd"), "panic payload leaked: {msg}");
}

// The form the shell fills from Settings, edited, then committed.
fn opened_form(app: &mut App) -> Settings {
    let fx = app.dispatch(Cmd::Settings);
    let [Effect::ShowSettings(st)] = fx.as_slice() else {
        panic!("Settings answered {fx:?}");
    };
    assert_eq!(**st, *app.settings_form());
    (**st).clone()
}

#[test]
fn an_unchanged_settings_commit_writes_and_says_nothing() {
    let mut app = App::new();
    let form = opened_form(&mut app);
    let lines = app.log.len();
    assert!(app.dispatch(Cmd::CommitSettings(Box::new(form))).is_empty());
    assert_eq!(app.log.len(), lines);
}

#[test]
fn a_settings_commit_saves_and_follows_only_a_new_default_folder() {
    let mut app = App::new();
    app.output_dir = "/one-off".into();
    let mut form = opened_form(&mut app);
    form.filename_template = "{title}".into();
    let fx = app.dispatch(Cmd::CommitSettings(Box::new(form.clone())));
    assert_eq!(fx, vec![Effect::StartTicking, Effect::Redraw]);
    settle_workers(&mut app);
    assert_eq!(app.settings.filename_template, "{title}");
    assert_eq!(
        app.output_dir, "/one-off",
        "an edit elsewhere re-pointed the folder"
    );
    let saved = crate::strings::get_or("gui.log.settings_saved", "Settings saved");
    assert_eq!(app.log.last().map(|l| l.text.clone()), Some(saved));

    form.dest_dir = "  ".into();
    app.dispatch(Cmd::CommitSettings(Box::new(form.clone())));
    assert_eq!(
        app.output_dir, "/one-off",
        "a cleared default moved the folder"
    );

    form.dest_dir = "/Volumes/Media/Rips".into();
    app.dispatch(Cmd::CommitSettings(Box::new(form)));
    assert_eq!(app.output_dir, "/Volumes/Media/Rips");
    assert_eq!(app.settings.dest_dir, "/Volumes/Media/Rips");
}

#[test]
fn a_settings_commit_keeps_a_startup_drive_chosen_while_the_form_was_open() {
    let mut app = App::new();
    app.home_drives = vec![HomeDrive {
        device: "/dev/rdisk9".into(),
        display: "Drive E".into(),
        legacy_label: "Drive E".into(),
        present: Some(true),
    }];
    let mut form = opened_form(&mut app);
    app.prefer_home_drive(0);
    settle_workers(&mut app);
    form.filename_template = "{title}".into();
    app.dispatch(Cmd::CommitSettings(Box::new(form)));
    settle_workers(&mut app);
    assert_eq!(app.settings.filename_template, "{title}");
    assert_eq!(app.settings.startup_mode, "Open preferred drive");
    assert_eq!(app.settings.preferred_drive, "Drive E");
}

#[test]
fn a_settings_commit_keeps_the_pick_bar_choices_made_while_the_form_was_open() {
    let mut app = picking(pick_disc());
    let mut form = opened_form(&mut app);
    app.pick_audio(Some("deu"));
    app.pick_subtitles(SubPick::None);
    form.dest_dir = "/elsewhere".into();
    app.dispatch(Cmd::CommitSettings(Box::new(form)));
    assert_eq!(app.settings.dest_dir, "/elsewhere");
    assert_eq!(app.settings.audio_langs, "deu");
    assert_eq!(app.settings.subtitle_mode, "none");
    assert_eq!(app.pick_prefs.audio, vec!["deu".to_string()]);
}

#[test]
fn the_key_service_check_logs_its_verdict_for_every_shell() {
    let mut app = App::new();
    assert_eq!(app.dispatch(test_keyserver(" ")), vec![Effect::Redraw]);
    assert_eq!(app.log.last().map(|l| l.kind), Some(LogKind::Result));
    // A rejection is a Notice in every shell (Linux once logged it as a Result).
    app.dispatch(test_keyserver("not a url"));
    assert_eq!(app.log.last().map(|l| l.kind), Some(LogKind::Notice));
}

fn test_keyserver(url: &str) -> Cmd {
    Cmd::TestKeyserver {
        url: url.into(),
        token: "tok".into(),
    }
}

// The commands are logged with `{:?}`: the URL and token in the key-service test must not show.
#[test]
fn the_key_service_test_command_hides_its_url_and_token() {
    let shown = format!(
        "{:?}",
        Cmd::TestKeyserver {
            url: "https://keys.example/".into(),
            token: "s3cret-token".into(),
        }
    );
    assert!(shown.starts_with("TestKeyserver"), "{shown}");
    assert!(!shown.contains("keys.example"), "{shown}");
    assert!(!shown.contains("s3cret"), "{shown}");
}

// The keydb's address can hold a password or a token as well.
#[test]
fn the_keydb_update_command_hides_its_url() {
    let update = Cmd::UpdateKeydb {
        url: "https://user:s3cret@mirror.example/keydb.zip".into(),
        path: "/data/keydb.cfg".into(),
    };
    let shown = format!("{update:?}");
    assert!(shown.starts_with("UpdateKeydb"), "{shown}");
    assert!(shown.contains("/data/keydb.cfg"), "{shown}");
    assert!(!shown.contains("mirror.example"), "{shown}");
    assert!(!shown.contains("s3cret"), "{shown}");
}

// Only an accepted token is a success; the other answers name what happened.
#[test]
fn a_key_service_test_succeeds_only_when_the_token_is_accepted() {
    use freemkv_keysources::KeyserverAnswer as A;
    assert_eq!(
        keyserver_check_line(Ok(A::TokenAccepted)).0,
        LogKind::Result
    );
    let (kind, text) = keyserver_check_line(Ok(A::TokenNotConfirmed(404)));
    assert_eq!(kind, LogKind::Notice);
    assert!(text.contains("404"), "{text}");
    let (kind, text) = keyserver_check_line(Err("E7029 refused".into()));
    assert_eq!(kind, LogKind::Notice);
    assert!(text.contains("E7029 refused"), "{text}");
}

// What the form holds is what the test sends, less what pasting added.
#[test]
fn the_key_service_test_sends_the_cleaned_url_and_token() {
    static SENT: Mutex<Option<(String, String)>> = Mutex::new(None);
    let mut app = App::new();
    app.keyserver_fn = |url, token| {
        *SENT.lock().unwrap() = Some((url.to_owned(), token.to_owned()));
        Ok(freemkv_keysources::KeyserverAnswer::TokenAccepted)
    };
    app.dispatch(Cmd::TestKeyserver {
        url: " https://keys.example/decode\r\n".into(),
        token: "\u{feff}tok\n".into(),
    });
    settle_workers(&mut app);
    assert_eq!(
        SENT.lock().unwrap().clone(),
        Some(("https://keys.example/decode".into(), "tok".into()))
    );
}

// Tick until the keydb worker has answered.
fn collect_keydb(app: &mut App) -> Vec<Effect> {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let fx = app.tick();
        if app.keydb.is_none() {
            return fx;
        }
        assert!(
            std::time::Instant::now() < until,
            "keydb worker never answered"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[test]
fn a_keydb_update_reports_through_the_view_one_at_a_time() {
    static GATE: Mutex<()> = Mutex::new(());
    fn fetch(url: &str, path: &str) -> Result<String, String> {
        let _g = GATE.lock().unwrap_or_else(|e| e.into_inner());
        Ok(format!("keydb updated from {url} into {path}"))
    }
    let mut app = App::new();
    app.keydb_fn = fetch;
    app.settings.keydb_path = "/k/keydb.cfg".into();
    let held = GATE.lock().unwrap_or_else(|e| e.into_inner());
    let fx = app.dispatch(Cmd::UpdateKeydb {
        url: "https://keys.example/keydb.zip".into(),
        path: String::new(),
    });
    assert_eq!(fx, vec![Effect::Redraw, Effect::StartTicking]);
    let v = app.view();
    assert!(v.keydb_busy && v.keydb_note.is_some());
    // A second click while one runs is refused in place, without a second worker.
    let busy = crate::strings::get_or(
        "gui.set.keydb_busy",
        "A keydb update is already running — please wait.",
    );
    app.dispatch(Cmd::UpdateKeydb {
        url: "https://other".into(),
        path: String::new(),
    });
    assert_eq!(app.view().keydb_note, Some(busy));
    // Mid-update the tick keeps running, so the answer is collected.
    assert!(!app.tick().contains(&Effect::StopTicking));
    drop(held);
    collect_keydb(&mut app);
    let done = "keydb updated from https://keys.example/keydb.zip into /k/keydb.cfg";
    let v = app.view();
    assert!(!v.keydb_busy);
    assert_eq!(v.keydb_note.as_deref(), Some(done));
    assert_eq!(
        app.log.last().map(|l| (l.kind, l.text.clone())),
        Some((LogKind::Result, done.to_string()))
    );
    // A fresh Settings window shows the keydb's own status again.
    opened_form(&mut app);
    assert_eq!(app.view().keydb_note, None);
}

#[test]
fn a_failed_or_panicking_keydb_update_still_answers_as_a_notice() {
    fn refuse(_: &str, _: &str) -> Result<String, String> {
        Err("keydb download failed: 404".into())
    }
    fn boom(_: &str, _: &str) -> Result<String, String> {
        std::panic::panic_any("zip entry out of range")
    }
    for (fetch, want) in [
        (
            refuse as fn(&str, &str) -> Result<String, String>,
            "keydb download failed: 404",
        ),
        (boom, ""),
    ] {
        let mut app = App::new();
        app.keydb_fn = fetch;
        app.dispatch(Cmd::UpdateKeydb {
            url: "https://keys.example/keydb.zip".into(),
            path: "/k/keydb.cfg".into(),
        });
        collect_keydb(&mut app);
        let last = app.log.last().cloned();
        assert_eq!(last.as_ref().map(|l| l.kind), Some(LogKind::Notice));
        assert!(
            !app.view().keydb_busy,
            "Update stays disabled after a failure"
        );
        if !want.is_empty() {
            assert_eq!(app.view().keydb_note.as_deref(), Some(want));
        }
    }
}

#[test]
fn a_keydb_update_with_no_url_says_so_and_starts_nothing() {
    let mut app = App::new();
    app.settings.keydb_url = String::new();
    let fx = app.dispatch(Cmd::UpdateKeydb {
        url: String::new(),
        path: String::new(),
    });
    assert_eq!(fx, vec![Effect::Redraw]);
    assert!(app.keydb.is_none());
    assert!(app.view().keydb_note.is_some() && !app.view().keydb_busy);
}

#[test]
fn a_failed_settings_save_is_reported_as_a_notice() {
    fn refuse(_: &Settings) -> Result<(), String> {
        Err("disk full".into())
    }
    let mut app = App::new();
    app.save_fn = refuse;
    let mut form = opened_form(&mut app);
    form.filename_template = "{title}".into();
    app.dispatch(Cmd::CommitSettings(Box::new(form)));
    settle_workers(&mut app);
    let last = app.log.last().cloned();
    assert_eq!(last.as_ref().map(|l| l.kind), Some(LogKind::Notice));
    assert!(last.is_some_and(|l| l.text.contains("disk full")));
    // Applied all the same: the failed write must not undo the edit.
    assert_eq!(app.settings.filename_template, "{title}");
}

// A second Settings open refills the form base from the stored settings, which the
// shell shows again, so a later commit keeps a bar pick made in between.
#[test]
fn a_reopened_settings_form_keeps_a_bar_pick_on_commit() {
    let mut app = App::new();
    let _ = opened_form(&mut app);
    app.settings.audio_langs = "de".into();
    let refilled = opened_form(&mut app);
    assert_eq!(refilled.audio_langs, "de");
    let mut edited = refilled;
    edited.filename_template = "{title}".into();
    app.dispatch(Cmd::CommitSettings(Box::new(edited)));
    assert_eq!(app.settings.audio_langs, "de");
    assert_eq!(app.settings_form().audio_langs, "de");
}

// A pick made after the first commit survives a second commit of the same form.
#[test]
fn two_commits_in_a_session_keep_a_bar_pick() {
    let mut app = App::new();
    let mut form = opened_form(&mut app);
    form.filename_template = "{title}_a".into();
    app.dispatch(Cmd::CommitSettings(Box::new(form.clone())));
    app.settings.sub_langs = "fr".into();
    form.filename_template = "{title}_b".into();
    app.dispatch(Cmd::CommitSettings(Box::new(form)));
    assert_eq!(app.settings.sub_langs, "fr");
    assert_eq!(app.settings.filename_template, "{title}_b");
}

#[test]
// #99: a title mode an earlier version saved ("Main film / episodes", "Main film only",
// "Episodes") opens a disc as Automatic; the Kind then picks the main feature or episodes.
fn a_saved_legacy_title_mode_opens_a_disc_as_automatic() {
    for legacy in ["Main film / episodes", "Main film only", "Episodes"] {
        let mut app = App::new();
        app.settings.selection = legacy.into();
        app.apply_scan("/a.iso", Ok(pick_disc()), true);
        assert_eq!(app.pick_mode, AUTOMATIC, "{legacy}");
        let v = app.view().pick.unwrap();
        assert_eq!(v.title, AUTOMATIC, "{legacy}");
        let modes: Vec<_> = v.titles.iter().map(|(m, _)| *m).collect();
        assert_eq!(modes, PICK_TITLES.to_vec(), "{legacy}");
        // The Kind is unknown: the engine's main-film-or-episodes guess, here the roster.
        assert_eq!(app.tree.ticked_titles(), vec![2, 4], "{legacy}");
        app.set_detail_kind(1);
        assert_eq!(app.tree.ticked_titles(), vec![0], "{legacy}");
        assert_eq!(app.pick_mode, AUTOMATIC, "{legacy}");
    }
}

// With the Default selection set to "All titles", Open keys every title the tree ticks, so
// its preflight does not refuse a source the rip decrypts (encrypted-no-key for title 2).
#[test]
fn open_preflight_is_keyed_for_every_ticked_title() {
    use crate::ku_fixtures::*;
    let fx = bd_image(&[Some(K1), Some(K1)], 1);
    let dir = TempDir::new("open-all-titles");
    let iso = fx.write(dir.path(), "disc.iso").display().to_string();
    let mut app = App::new();
    app.settings.selection = "All titles".into();
    app.settings.min_title_secs = "0".into();
    let f = factory(&[(Answer::Keydb, &[K1])], &Calls::default());
    crate::rip_keys::with_sources(f, || app.open(&iso));
    assert_eq!(app.tree.ticked_titles(), vec![0, 1]);
    let log: Vec<&str> = app.log.iter().map(|l| l.text.as_str()).collect();
    assert!(
        logged(&app, &crate::strings::get("gui.log.ready_rip")),
        "{log:?}"
    );
}

// The default output audio saved in Settings (as its canonical code) is the default track of
// the file a desktop rip writes. The run is on its own thread, so its keys come from a real
// keydb file.
#[test]
fn the_default_audio_language_setting_reaches_the_file_a_run_writes() {
    use crate::ku_fixtures::*;
    let fx = bd_image_langs(&[Some(K1)], 1, &ENG_DEU);
    let dir = TempDir::new("run-default-lang");
    let iso = fx.write(dir.path(), "disc.iso").display().to_string();
    let keydb = dir.path().join("keydb.cfg");
    write_keydb(&fx, &keydb, &K1);
    let out = dir.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    let mut app = App::new();
    let mut form = opened_form(&mut app);
    form.default_audio_language = "de".into();
    form.selection = "All titles".into();
    form.min_title_secs = "0".into();
    form.key_source = "Local keydb only".into();
    form.keydb_path = keydb.display().to_string();
    app.dispatch(Cmd::CommitSettings(Box::new(form)));
    settle_workers(&mut app);
    assert_eq!(app.settings.default_audio_language, "deu");
    app.output_dir = out.display().to_string();
    app.format = "Selected titles → MKV".into();
    app.open(&iso);
    assert_eq!(app.tree.ticked_titles(), vec![0]);
    app.dispatch(Cmd::Run);
    let run = app.run.clone().expect("the rip started");
    let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !run.finished.load(Ordering::Acquire) {
        assert!(std::time::Instant::now() < until, "the rip never finished");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let said = run.lines.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert_eq!(
        *run.outcome.lock().unwrap_or_else(|e| e.into_inner()),
        crate::engine::RunOutcome::Completed,
        "{said:?}"
    );
    let files = files_under(&out);
    assert_eq!(files.len(), 1, "{files:?} {said:?}");
    assert_eq!(audio_tracks(&files[0]), german_default());
}

// Start cancels the open recheck: its key lookup would run beside the rip's own, and its
// open-time verdict and key set must not land on the Progress page of the running rip.
#[test]
fn start_cancels_the_open_recheck_and_ignores_its_answer() {
    let out = tempfile::tempdir().unwrap();
    let mut app = App::new();
    app.output_dir = out.path().display().to_string();
    app.apply_scan("/nonexistent/recheck.iso", Ok(probe_scan()), false);
    let halt = libfreemkv::Halt::new();
    let (tx, rx) = std::sync::mpsc::channel();
    app.recheck = Some((app.source.clone(), halt.clone(), rx));
    app.dispatch(Cmd::Run);
    assert!(app.run.is_some(), "the rip started");
    assert!(halt.is_cancelled(), "the recheck runs on beside the rip");
    let _ = tx.send((None, Ok(Vec::new())));
    app.tick();
    let ready = crate::strings::get("gui.log.ready_rip");
    assert!(
        !logged(&app, &ready),
        "the recheck's verdict reached the rip's log"
    );
    if let Some(run) = &app.run {
        run.cancel.store(true, Ordering::SeqCst);
    }
}

// Start's two looks at the ticks: a whole-disc output needs none, and of several titles one
// left without audio and subtitles is enough for the warning.
#[test]
fn start_judges_the_ticks_by_output_and_by_title() {
    let video_only = crate::strings::get("gui.log.video_only_warning");
    for whole in [true, false] {
        let out = tempfile::tempdir().unwrap();
        let mut app = App::new();
        app.output_dir = out.path().display().to_string();
        app.apply_scan("/nonexistent/start.iso", Ok(episode_disc()), false);
        app.tree.set_all(!whole);
        app.format = match whole {
            true => "Whole disc → ISO image".into(),
            false => "Selected titles → MKV".into(),
        };
        let last = app.tree.arena.iter().rposition(|n| n.type_s == "Title");
        for &track in &app.tree.arena[last.unwrap()].children {
            app.tree.set_checked(track, false);
        }
        app.dispatch(Cmd::Run);
        let run = app.run.clone().expect("the rip started");
        run.cancel.store(true, Ordering::SeqCst);
        assert_eq!(logged(&app, &video_only), !whole, "{:?}", app.log);
    }
}

// A Settings commit while the background scan ran changes the ticks: the worker's verdict
// was for other titles, so they are checked again on a worker, with keys looked up for the
// titles Open did not key, and the UI thread never re-scans the image.
#[test]
fn a_stale_background_preflight_is_rechecked_with_keys_for_the_new_ticks() {
    use crate::ku_fixtures::*;
    let fx = bd_image(&[Some(K1), Some(K1)], 1);
    let dir = TempDir::new("stale-recheck");
    let iso = fx.write(dir.path(), "disc.iso").display().to_string();
    let f = || factory(&[(Answer::Keydb, &[K1])], &Calls::default());
    let only_main: &dyn Fn(&Scanned) -> Vec<usize> = &|_| vec![0];
    let scanned = crate::rip_keys::with_sources(f(), || {
        crate::engine::scan_with_keys_under(
            &iso,
            &KeyConfig::default(),
            &OpenToken::default(),
            only_main,
        )
    })
    .unwrap();
    let mut app = App::new();
    app.settings.selection = "All titles".into();
    app.settings.min_title_secs = "0".into();
    let (tx, rx) = std::sync::mpsc::channel();
    app.opening = Some(rx);
    tx.send(OpenedSource {
        path: iso.clone(),
        scanned: Ok(scanned),
        preflight: Some((vec![0], Ok(vec![]))),
    })
    .unwrap();
    let ready = crate::strings::get("gui.log.ready_rip");
    let cannot = crate::strings::fmt("gui.log.cannot_rip", &[("reasons", "")]);
    let fx = crate::rip_keys::with_sources(f(), || app.tick());
    assert_eq!(app.tree.ticked_titles(), vec![0, 1]);
    assert!(fx.contains(&Effect::StartTicking), "{fx:?}");
    assert!(
        !logged(&app, &ready) && !logged(&app, cannot.trim_end()),
        "judged on the UI thread"
    );
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.recheck.is_some() {
        assert!(
            std::time::Instant::now() < until,
            "the recheck never answered"
        );
        app.tick();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let log: Vec<&str> = app.log.iter().map(|l| l.text.as_str()).collect();
    assert!(logged(&app, &ready), "{log:?}");
    assert!(
        !log.iter().any(|l| l.contains("encrypted-no-key")),
        "{log:?}"
    );
    let both = libfreemkv::keys::KeyScope::Titles(vec![0, 1]);
    assert!(
        app.seed.as_ref().is_some_and(|k| k.covers(&both)),
        "Start reuses the topped-up set"
    );
}

// A failed write leaves the edit in memory only; committing the same form again (after
// freeing space) retries the write instead of returning as "unchanged".
#[test]
fn a_failed_settings_save_is_retried_by_the_next_commit() {
    static FULL: AtomicBool = AtomicBool::new(true);
    static WRITES: AtomicUsize = AtomicUsize::new(0);
    let mut app = App::new();
    app.save_fn = |_| {
        WRITES.fetch_add(1, Ordering::SeqCst);
        if FULL.load(Ordering::SeqCst) {
            Err("disk full".into())
        } else {
            Ok(())
        }
    };
    let mut form = opened_form(&mut app);
    form.filename_template = "{title}".into();
    app.dispatch(Cmd::CommitSettings(Box::new(form.clone())));
    settle_workers(&mut app);
    FULL.store(false, Ordering::SeqCst);
    app.dispatch(Cmd::CommitSettings(Box::new(form)));
    settle_workers(&mut app);
    assert_eq!(WRITES.load(Ordering::SeqCst), 2, "the retry wrote nothing");
    let saved = crate::strings::get_or("gui.log.settings_saved", "Settings saved");
    assert_eq!(app.log.last().map(|l| l.text.clone()), Some(saved));
    // Saved now: the same form again is the silent no-op.
    let lines = app.log.len();
    let form = app.settings_form().clone();
    assert!(app.dispatch(Cmd::CommitSettings(Box::new(form))).is_empty());
    assert_eq!(app.log.len(), lines);
}

// The refused presentation language is the only edit: the refusal is said once, nothing is
// written, no "Settings saved"; the base keeps the old value for the shell to refill.
#[test]
fn a_commit_whose_only_edit_is_refused_saves_and_reports_nothing() {
    static WRITES: AtomicUsize = AtomicUsize::new(0);
    let mut app = App::new();
    app.save_fn = |_| {
        WRITES.fetch_add(1, Ordering::SeqCst);
        Ok(())
    };
    let mut form = opened_form(&mut app);
    form.presentation_language = "xx".into();
    app.dispatch(Cmd::CommitSettings(Box::new(form)));
    settle_workers(&mut app);
    let saved = crate::strings::get_or("gui.log.settings_saved", "Settings saved");
    assert!(!logged(&app, &saved), "a refused edit reported a save");
    assert_eq!(WRITES.load(Ordering::SeqCst), 0);
    assert_eq!(app.settings_form().presentation_language, "");
    let refilled = app.settings_form().clone();
    let lines = app.log.len();
    assert!(
        app.dispatch(Cmd::CommitSettings(Box::new(refilled)))
            .is_empty()
    );
    assert_eq!(app.log.len(), lines);
}

// No Settings control shows the bar's subtitle mode: subtitle languages set in Settings
// end a remembered "None", which would else drop them from every rip.
#[test]
fn settings_subtitle_languages_end_a_remembered_no_subtitles_mode() {
    let mut app = App::new();
    app.settings.subtitle_mode = "none".into();
    let mut form = opened_form(&mut app);
    form.sub_langs = "eng".into();
    app.dispatch(Cmd::CommitSettings(Box::new(form)));
    settle_workers(&mut app);
    assert_eq!(app.settings.subtitle_mode, "all");
    let prefs = LangPrefs::from_settings(&app.settings);
    assert!(!prefs.no_subtitles && prefs.subtitles == vec!["eng".to_string()]);
    // An edit elsewhere keeps the mode.
    app.settings.subtitle_mode = "forced".into();
    let mut form = opened_form(&mut app);
    form.filename_template = "{title}".into();
    app.dispatch(Cmd::CommitSettings(Box::new(form)));
    assert_eq!(app.settings.subtitle_mode, "forced");
}

// A superseded receiver may already have a verdict queued, or its worker may have
// disconnected. Neither may replace a newer immediate verdict when the UI polls.
fn immediate_keyserver_check_replaces_old_receiver(url: &str, expected: (LogKind, String)) {
    for queued in [true, false] {
        let mut app = App::new();
        app.keyserver_fn = |_, _| Err("offline fallback verdict".into());
        let (tx, rx) = std::sync::mpsc::channel();
        if queued {
            tx.send((LogKind::Result, "superseded verdict".into()))
                .unwrap();
        }
        drop(tx);
        app.keyserver_check = Some(rx);

        assert_eq!(app.dispatch(test_keyserver(url)), vec![Effect::Redraw]);
        assert_eq!(app.keyserver_verdict(), Some(expected.1.as_str()));
        let lines = app.log.len();
        assert!(app.poll_keyserver().is_empty());
        assert_eq!(app.keyserver_verdict(), Some(expected.1.as_str()));
        assert_eq!(app.log.len(), lines, "the old check must not log a result");
        assert_eq!(
            app.log.last().map(|line| (line.kind, line.text.as_str())),
            Some((expected.0, expected.1.as_str()))
        );
        assert!(app.keyserver_check.is_none());
        assert!(app.tick().contains(&Effect::StopTicking));

        let (_save_tx, save_rx) = std::sync::mpsc::channel();
        app.saving = Some((save_rx, true));
        assert!(!app.tick().contains(&Effect::StopTicking));
    }
}

#[test]
fn empty_keyserver_check_replaces_old_receiver() {
    immediate_keyserver_check_replaces_old_receiver(
        " \t ",
        (
            LogKind::Result,
            crate::strings::get_or("gui.log.no_keyserver", "No key service URL set."),
        ),
    );
}

#[test]
fn invalid_keyserver_check_replaces_old_receiver() {
    let url = "file:///keys";
    let rejection = freemkv_keysources::check_keyserver_url_static(url).unwrap_err();
    immediate_keyserver_check_replaces_old_receiver(
        url,
        keyserver_rejected_line(&rejection.message),
    );
}

#[test]
fn fallback_keyserver_check_replaces_old_receiver() {
    struct RestoreSpawn(bool);
    impl Drop for RestoreSpawn {
        fn drop(&mut self) {
            SPAWN_FAILS.with(|f| f.set(self.0));
        }
    }
    let _restore = RestoreSpawn(SPAWN_FAILS.with(|f| f.replace(true)));
    let url = "https://keys.example/";
    immediate_keyserver_check_replaces_old_receiver(
        url,
        keyserver_check_line(Err("offline fallback verdict".into())),
    );
}

// The key-service check resolves the host: it runs on a worker, and the tick logs it.
#[test]
fn the_key_service_check_resolves_off_the_ui_thread() {
    static CHECKER: Mutex<Option<String>> = Mutex::new(None);
    let mut app = App::new();
    app.keyserver_fn = |_, _| {
        *CHECKER.lock().unwrap() = std::thread::current().name().map(str::to_owned);
        Ok(freemkv_keysources::KeyserverAnswer::TokenAccepted)
    };
    let fx = app.dispatch(test_keyserver("https://keys.example/"));
    assert!(fx.contains(&Effect::StartTicking), "{fx:?}");
    assert_eq!(app.keyserver_verdict(), None, "no verdict while it runs");
    settle_workers(&mut app);
    assert_eq!(CHECKER.lock().unwrap().as_deref(), Some("keyserver-check"));
    assert_eq!(app.log.last().map(|l| l.kind), Some(LogKind::Result));
    assert!(app.keyserver_verdict().is_some());
}

// A keydb worker that cannot start says so in the log and in the Keys note, replacing an
// earlier success there.
#[test]
fn a_keydb_worker_that_cannot_start_says_so_in_the_note() {
    let mut app = App::new();
    app.keydb_note = Some("keydb updated — 1 entries".into());
    SPAWN_FAILS.with(|f| f.set(true));
    app.dispatch(Cmd::UpdateKeydb {
        url: "https://keys.example/keydb.zip".into(),
        path: "/k/keydb.cfg".into(),
    });
    SPAWN_FAILS.with(|f| f.set(false));
    let want = crate::strings::get_or(
        "gui.log.keydb_worker_failed",
        "keydb update failed — internal error",
    );
    assert_eq!(app.view().keydb_note.as_deref(), Some(want.as_str()));
    assert_eq!(
        app.log.last().map(|l| (l.kind, l.text.clone())),
        Some((LogKind::Notice, want))
    );
    assert!(app.keydb.is_none() && !app.view().keydb_busy);
}

// Quit with a remembered pick queued behind a slow write (>2 s) still writes the latest
// settings: the queued write follows the one in flight instead of being dropped.
#[test]
fn quit_writes_the_queued_latest_settings_after_a_slow_write() {
    static OPEN: AtomicBool = AtomicBool::new(false);
    static WRITTEN: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let mut app = picking(pick_disc());
    app.save_fn = |s| {
        while !OPEN.load(Ordering::SeqCst) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        WRITTEN.lock().unwrap().push(s.audio_langs.clone());
        Ok(())
    };
    app.pick_audio(Some("deu"));
    app.pick_audio(Some("eng"));
    let latest = app.settings.audio_langs.clone();
    let release = std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_millis(2600));
        OPEN.store(true, Ordering::SeqCst);
    });
    assert_eq!(app.dispatch(Cmd::Quit), vec![Effect::Quit]);
    release.join().unwrap();
    assert_eq!(
        WRITTEN.lock().unwrap().last(),
        Some(&latest),
        "the latest was lost"
    );
}

// A write still out when Quit gives up on it is reported as not saved, not dropped silently:
// the window and its log close at once, so it is printed on standard error too.
#[test]
fn quit_reports_a_write_it_could_not_wait_for() {
    let mut app = picking(pick_disc());
    app.save_fn = |_| {
        std::thread::sleep(std::time::Duration::from_millis(2600));
        Ok(())
    };
    app.pick_audio(Some("deu"));
    assert_eq!(app.dispatch(Cmd::Quit), vec![Effect::Quit]);
    let unsaved = crate::strings::fmt_or(
        "gui.log.settings_save_error",
        "Could not save settings: {e}",
        &[("e", "")],
    );
    assert!(app.settings_unsaved, "the change may be lost");
    assert!(
        app.log
            .iter()
            .any(|l| l.text.starts_with(unsaved.trim_end())),
        "{:?}",
        app.log.iter().map(|l| &l.text).collect::<Vec<_>>()
    );
    let printed = QUIT_NOTICES.with(|n| n.take());
    assert!(
        printed.iter().any(|l| l.starts_with(unsaved.trim_end())),
        "{printed:?}"
    );
}

// A Quit whose writes all landed prints nothing.
#[test]
fn quit_prints_nothing_when_the_settings_were_saved() {
    let mut app = picking(pick_disc());
    app.save_fn = |_| Ok(());
    app.pick_audio(Some("deu"));
    assert_eq!(app.dispatch(Cmd::Quit), vec![Effect::Quit]);
    assert!(!app.settings_unsaved);
    assert_eq!(QUIT_NOTICES.with(|n| n.take()), Vec::<String>::new());
}

// A writer that died (panicked) does not take the queued latest settings with it.
#[test]
fn quit_writes_the_queued_settings_when_the_writer_died() {
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    static WRITTEN: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let mut app = picking(pick_disc());
    app.save_fn = |s| {
        if CALLS.fetch_add(1, Ordering::SeqCst) == 0 {
            std::thread::sleep(std::time::Duration::from_millis(50));
            panic!("writer died");
        }
        WRITTEN.lock().unwrap().push(s.audio_langs.clone());
        Ok(())
    };
    app.pick_audio(Some("deu"));
    app.pick_audio(Some("eng"));
    let latest = app.settings.audio_langs.clone();
    app.dispatch(Cmd::Quit);
    assert_eq!(WRITTEN.lock().unwrap().last(), Some(&latest));
}

// Picks made during a write are written once it ends, the latest settings last.
#[test]
fn a_queued_save_writes_the_latest_settings() {
    static GATE: Mutex<()> = Mutex::new(());
    static WRITTEN: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let mut app = picking(pick_disc());
    app.save_fn = |s| {
        let _slow = GATE.lock().unwrap_or_else(|e| e.into_inner());
        WRITTEN.lock().unwrap().push(s.audio_langs.clone());
        Ok(())
    };
    let held = GATE.lock().unwrap();
    app.pick_audio(Some("deu"));
    app.pick_audio(Some("eng"));
    app.pick_audio(None);
    drop(held);
    settle_workers(&mut app);
    let written = WRITTEN.lock().unwrap().clone();
    assert_eq!(
        written.len(),
        2,
        "{written:?}: one write in flight, one queued"
    );
    assert_eq!(written.last(), Some(&app.settings.audio_langs));
}

// ── The ready screen's watch (#101) and the launch's ready line (#100) ──

// The scripted tray of the one drive `scripted_home` lists; only #101's test moves it.
static HOME_TRAY: AtomicBool = AtomicBool::new(false);

fn scripted_home() -> Vec<HomeDrive> {
    vec![HomeDrive {
        device: "/dev/sr0".into(),
        display: "/dev/sr0  FAKE WATCH (rev 1.00)".into(),
        legacy_label: "FAKE WATCH".into(),
        present: Some(HOME_TRAY.load(Ordering::SeqCst)),
    }]
}

fn an_empty_drive() -> Vec<HomeDrive> {
    vec![HomeDrive {
        device: "/dev/sr1".into(),
        display: "/dev/sr1  FAKE EMPTY (rev 1.00)".into(),
        legacy_label: "FAKE EMPTY".into(),
        present: Some(false),
    }]
}

// A launched ready screen: the shell's launch listing has answered.
fn launched_home(home: fn() -> Vec<HomeDrive>) -> App {
    let mut app = App::new();
    // Never auto-open: these tests watch the ready screen itself.
    app.settings.startup_mode = String::new();
    app.home_fn = home;
    app.presence_every = std::time::Duration::ZERO;
    assert!(app.discover_home().contains(&Effect::StartTicking));
    tick_home_until(&mut app, |a| !a.home_drives.is_empty());
    app
}

// Ticks until `done`; true when a tick on the way asked for a redraw.
fn tick_home_until(app: &mut App, done: impl Fn(&App) -> bool) -> bool {
    let mut redrawn = false;
    for _ in 0..2_000 {
        let fx = app.tick();
        assert!(
            !fx.contains(&Effect::StopTicking),
            "the watch stopped: {fx:?}"
        );
        redrawn |= fx.contains(&Effect::Redraw);
        if done(app) {
            return redrawn;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    panic!("the ready screen never updated");
}

// While the system lists the same drives and each holds what it held, a pass only asks for
// media; a changed disc or drive list makes it list them in full, once.
#[test]
fn the_ready_screens_watch_lists_drives_only_on_a_change() {
    use std::sync::atomic::AtomicUsize;
    static LISTED: AtomicUsize = AtomicUsize::new(0);
    static LOADED: AtomicBool = AtomicBool::new(false);
    static DRIVES: AtomicUsize = AtomicUsize::new(1);
    static ANSWERING: AtomicUsize = AtomicUsize::new(1);
    let watch = HomeWatch {
        list: || {
            LISTED.fetch_add(1, Ordering::SeqCst);
            let mut drives = Vec::new();
            for i in 0..ANSWERING.load(Ordering::SeqCst) {
                let mut drive = an_empty_drive().remove(0);
                drive.device = format!("/dev/sr{i}");
                drive.present = Some(LOADED.load(Ordering::SeqCst));
                drives.push(drive);
            }
            drives
        },
        nodes: || {
            let drives = DRIVES.load(Ordering::SeqCst);
            Some((0..drives).map(|i| format!("node{i}")).collect())
        },
        present: |source| {
            assert!(source.starts_with("disc:///dev/sr"), "{source}");
            Some(LOADED.load(Ordering::SeqCst))
        },
    };
    let seen = HomeSeen::default();
    let listed = || LISTED.swap(0, Ordering::SeqCst);
    let mut known = watch.pass(Vec::new(), 0, &seen);
    assert_eq!((known.len(), listed()), (1, 1));
    for _ in 0..3 {
        known = watch.pass(known, 0, &seen);
    }
    assert_eq!((known.len(), listed()), (1, 0), "nothing changed");
    LOADED.store(true, Ordering::SeqCst);
    known = watch.pass(known, 0, &seen);
    assert_eq!((known[0].present, listed()), (Some(true), 1), "a new disc");
    known = watch.pass(known, 0, &seen);
    assert_eq!(listed(), 0);
    // A drive the system knows before it answers is listed again until it does.
    DRIVES.store(2, Ordering::SeqCst);
    known = watch.pass(known, 0, &seen);
    ANSWERING.store(2, Ordering::SeqCst);
    known = watch.pass(known, 0, &seen);
    assert_eq!((known.len(), listed()), (2, 2), "a new drive");
    known = watch.pass(known, 0, &seen);
    assert_eq!(listed(), 0);
    // Opening or ejecting something since makes the last listing worthless.
    watch.pass(known, 1, &seen);
    assert_eq!(listed(), 1);
}

static HOME_PLUGGED: AtomicBool = AtomicBool::new(false);

fn home_on_a_cable() -> Vec<HomeDrive> {
    match HOME_PLUGGED.load(Ordering::SeqCst) {
        true => an_empty_drive(),
        false => Vec::new(),
    }
}

// #101: a drive that is not there at launch, or drops off the bus for a moment, shows once
// it is back.
#[test]
fn a_drive_connected_after_an_empty_listing_shows_on_the_ready_screen() {
    HOME_PLUGGED.store(false, Ordering::SeqCst);
    let mut app = App::new();
    app.settings.startup_mode = String::new();
    app.home_fn = home_on_a_cable;
    app.presence_every = std::time::Duration::ZERO;
    app.discover_home();
    tick_home_until(&mut app, |a| a.disc_present == Some(false));
    for present in [true, false, true] {
        HOME_PLUGGED.store(present, Ordering::SeqCst);
        tick_home_until(&mut app, |a| a.home_drives.is_empty() != present);
    }
}

// A failed open that falls back to the ready screen shows its drives: their watch needs the
// timer, which an open file had stopped.
#[test]
fn a_failed_open_that_returns_to_the_ready_screen_restarts_its_watch() {
    let mut app = launched_home(an_empty_drive);
    app.source = "/m/Film.iso".into();
    app.page = Page::Titles;
    app.scan = drive_busy;
    let fx = app.open("/m/Damaged.iso");
    assert_eq!(app.page, Page::Empty);
    assert!(fx.contains(&Effect::StartTicking), "{fx:?}");
}

// Started with a file that does not open, the app lands on the ready screen without ever
// having listed its drives: it lists them then, for a refused folder too.
#[test]
fn a_launch_with_a_file_that_fails_to_open_still_shows_the_drives() {
    let not_a_disc = tempfile::tempdir().unwrap();
    let folder = not_a_disc.path().to_str().unwrap();
    for (path, background) in [
        ("/m/Damaged.iso", false),
        ("/m/Damaged.iso", true),
        (folder, false),
        (folder, true),
    ] {
        let mut app = App::new();
        app.settings.startup_mode = String::new();
        app.home_fn = an_empty_drive;
        app.scan = drive_busy;
        let fx = match background {
            true => app.open_async(path),
            false => app.open(path),
        };
        assert!(fx.contains(&Effect::StartTicking), "{path}: {fx:?}");
        tick_home_until(&mut app, |a| !a.home_drives.is_empty());
    }
}

// The ready screen's listing may still run when a drive is opened: its media check must not
// be the one that lets go of the drive Open holds for Start.
#[test]
fn the_ready_screens_listing_never_releases_a_held_drive() {
    let src = include_str!("ui.rs").replace("\r\n", "\n");
    let at = src.find("\nfn discover_home_drives(").expect("the listing");
    let body = &src[at..at + src[at..].find("\n}\n").expect("end")];
    assert!(!body.contains("engine::disc_present("), "{body}");
    // Nor by another name: only the check that leaves a held drive alone.
    let other = body.replace("HOME_PRESENCE(", "");
    assert!(!other.contains("PRESENCE("), "{body}");
    let check =
        "const HOME_PRESENCE: fn(&str) -> Option<bool> = crate::engine::disc_present_beside_hold;";
    assert!(src.contains(check), "the listing asks another check");
}

fn home_status(app: &App) -> String {
    let v = app.view();
    assert_eq!(
        v.page,
        Page::Empty,
        "a disc on the ready screen is shown, not opened"
    );
    assert_eq!(v.home_drives.len(), 1);
    home_drive_label(&v.home_drives[0])
}

#[test]
fn a_disc_inserted_after_launch_updates_the_ready_screen() {
    let loaded = crate::strings::get_or("gui.home.loaded", "Disc inserted");
    let empty = crate::strings::get_or("gui.home.empty", "Empty");
    HOME_TRAY.store(false, Ordering::SeqCst);
    let mut app = launched_home(scripted_home);
    assert_eq!(app.view().disc_present, Some(false));
    assert!(home_status(&app).ends_with(&empty), "{}", home_status(&app));

    // Inserted after launch: the drive row and the heading follow, no restart.
    HOME_TRAY.store(true, Ordering::SeqCst);
    let redrawn = tick_home_until(&mut app, |a| a.view().disc_present == Some(true));
    assert!(redrawn, "the shell was never asked to redraw");
    assert!(
        home_status(&app).ends_with(&loaded),
        "{}",
        home_status(&app)
    );
    assert_eq!(
        empty_heading(app.view().disc_present),
        empty_heading(Some(true))
    );

    // Removed, then inserted again.
    HOME_TRAY.store(false, Ordering::SeqCst);
    tick_home_until(&mut app, |a| a.view().disc_present == Some(false));
    assert!(home_status(&app).ends_with(&empty), "{}", home_status(&app));
    HOME_TRAY.store(true, Ordering::SeqCst);
    tick_home_until(&mut app, |a| a.view().disc_present == Some(true));
    assert!(
        home_status(&app).ends_with(&loaded),
        "{}",
        home_status(&app)
    );
}

#[test]
fn the_launch_says_freemkv_is_ready_once_its_drives_are_listed() {
    let ready = ready_line();
    assert!(ready.contains(env!("CARGO_PKG_VERSION")), "{ready}");
    let fresh = App::new();
    let painted = fresh.view().log_first;
    let app = launched_home(an_empty_drive);
    let v = app.view();
    let lines: Vec<_> = v.log.iter().map(|l| (l.kind, l.text.as_str())).collect();
    assert_eq!(lines, vec![(LogKind::Result, ready.as_str())]);
    // Restated, not kept: every shell repaints the line with its window up.
    assert_ne!(v.log_first, painted, "the launch line was never repainted");
}

#[test]
fn home_drive_choice_obeys_explicit_source_and_unique_loaded_drive() {
    let drives = || {
        vec![
            HomeDrive {
                device: "drive-a".into(),
                display: "Drive A".into(),
                legacy_label: "Drive A".into(),
                present: Some(true),
            },
            HomeDrive {
                device: "drive-b".into(),
                display: "Drive B".into(),
                legacy_label: "Drive B".into(),
                present: Some(true),
            },
        ]
    };
    let mut app = App::new();
    app.settings.startup_mode = "Show drives".into();
    app.apply_home_drives(drives(), true);
    assert!(app.probe.is_none());
    assert_eq!(app.home_drive_source(1).as_deref(), Some("disc://drive-b"));

    app.settings.startup_mode = "Open any loaded disc".into();
    app.apply_home_drives(drives(), false);
    assert!(app.probe.is_none(), "returning home does not reopen a disc");
    app.apply_home_drives(drives(), true);
    assert!(app.probe.is_none(), "two loaded drives need a choice");
    let mut one = drives();
    one[1].present = Some(false);
    app.apply_home_drives(one, true);
    assert_eq!(
        app.probe.as_ref().map(|p| p.path.as_str()),
        Some("disc://drive-a")
    );

    let mut app = App::new();
    app.settings.startup_mode = "Open preferred drive".into();
    app.settings.preferred_drive = "Drive B".into();
    app.apply_home_drives(drives(), true);
    assert_eq!(
        app.probe.as_ref().map(|p| p.path.as_str()),
        Some("disc://drive-b")
    );

    let mut app = App::new();
    app.settings.startup_mode = "Open preferred drive".into();
    app.settings.preferred_drive = "Drive A".into();
    let mut duplicates = drives();
    duplicates[1].display = "Drive A".into();
    duplicates[1].legacy_label = "Drive A".into();
    app.apply_home_drives(duplicates, true);
    assert!(
        app.probe.is_none(),
        "an ambiguous hardware label must not pick a drive"
    );

    let mut app = App::new();
    app.home_generation = 3;
    let (tx, rx) = std::sync::mpsc::channel();
    app.home_discovery = Some((2, true, rx));
    tx.send(drives()).unwrap();
    assert!(app.poll_home().is_empty());
    assert!(
        app.home_drives.is_empty(),
        "a late discovery cannot replace an explicit open"
    );
}

#[test]
fn home_preferred_drive_requires_unique_hardware_label() {
    let mut opened = Vec::new();
    for other_presence in [Some(false), None, Some(true)] {
        let mut app = App::new();
        app.settings.startup_mode = "Open preferred drive".into();
        app.settings.preferred_drive = "Same hardware".into();
        let drives = vec![
            HomeDrive {
                device: "loaded".into(),
                display: "Same hardware".into(),
                legacy_label: "Same hardware".into(),
                present: Some(true),
            },
            HomeDrive {
                device: "other".into(),
                display: "Same hardware".into(),
                legacy_label: "Same hardware".into(),
                present: other_presence,
            },
        ];
        app.apply_home_drives(drives.clone(), true);
        opened.push(app.probe.as_ref().map(|p| p.path.clone()));
        assert_eq!(app.home_drives, drives);
        assert_eq!(app.disc_present, Some(true));
    }
    assert_eq!(
        opened,
        vec![None, None, None],
        "duplicate hardware labels must need a choice with false, unknown, or true presence"
    );
}

#[test]
fn home_preferred_drive_opens_only_the_unique_loaded_match() {
    for (preferred_presence, preferred_label, auto_open, opens) in [
        (Some(true), "Preferred", true, true),
        (Some(false), "Preferred", true, false),
        (None, "Preferred", true, false),
        (Some(true), "Missing", true, false),
        (Some(true), "Preferred", false, false),
    ] {
        let mut app = App::new();
        app.settings.startup_mode = "Open preferred drive".into();
        app.settings.preferred_drive = preferred_label.into();
        let drives = vec![
            HomeDrive {
                device: "preferred".into(),
                display: "Preferred".into(),
                legacy_label: "Preferred".into(),
                present: preferred_presence,
            },
            HomeDrive {
                device: "empty".into(),
                display: "Unrelated empty".into(),
                legacy_label: "Unrelated empty".into(),
                present: Some(false),
            },
            HomeDrive {
                device: "unknown".into(),
                display: "Unrelated unknown".into(),
                legacy_label: "Unrelated unknown".into(),
                present: None,
            },
            HomeDrive {
                device: "loaded".into(),
                display: "Unrelated loaded".into(),
                legacy_label: "Unrelated loaded".into(),
                present: Some(true),
            },
        ];
        app.apply_home_drives(drives.clone(), auto_open);
        assert_eq!(
            app.probe.as_ref().map(|p| p.path.as_str()),
            opens.then_some("disc://preferred"),
            "presence {preferred_presence:?}, label {preferred_label}, auto_open {auto_open}"
        );
        assert_eq!(app.home_drives, drives);
    }
}

#[test]
fn home_any_loaded_disc_ignores_duplicate_hardware_labels() {
    for other_presence in [Some(false), None] {
        for auto_open in [false, true] {
            let mut app = App::new();
            app.settings.startup_mode = "Open any loaded disc".into();
            app.apply_home_drives(
                vec![
                    HomeDrive {
                        device: "loaded".into(),
                        display: "Same hardware".into(),
                        legacy_label: "Same hardware".into(),
                        present: Some(true),
                    },
                    HomeDrive {
                        device: "other".into(),
                        display: "Same hardware".into(),
                        legacy_label: "Same hardware".into(),
                        present: other_presence,
                    },
                ],
                auto_open,
            );
            assert_eq!(
                app.probe.as_ref().map(|p| p.path.as_str()),
                auto_open.then_some("disc://loaded")
            );
        }
    }
}

fn source_numbering_app() -> App {
    let mut app = App::new();
    app.apply_scan("/media/a.mkv", Ok(probe_scan()), false);
    app.set_detail(DetailField::Season, "3");
    app.set_detail(DetailField::FirstEpisode, "8");
    app
}

// The disc details are this source's: every adopted scan starts them over from its label.
#[test]
fn source_numbering_resets_on_every_successful_scan_adoption() {
    // A path cannot identify media: the same file can be replaced or the same
    // drive can contain another disc when Open is requested again.
    for path in ["/media/b.mkv", "/media/a.mkv", "disc:///dev/test"] {
        let mut app = source_numbering_app();
        if path.starts_with("disc://") {
            app.source = path.into();
        }
        let general = app.settings.clone();
        let mut sc = probe_scan();
        sc.volume_id = "NEW_DISC".into();
        app.apply_scan(path, Ok(sc), false);
        assert_eq!(app.source, path);
        assert_eq!(app.disc_label, "NEW_DISC");
        assert!(!app.tree.arena.is_empty());
        assert_eq!(
            app.details,
            DiscDetails::for_label("NEW_DISC"),
            "{path}: old details survived"
        );
        assert!(app.settings == general, "new scan changed general settings");
    }
}

#[test]
fn source_numbering_async_adoption_preserves_current_general_settings() {
    let mut app = source_numbering_app();
    let before = app.settings.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    app.opening = Some(rx);
    // This edit lands after the worker's snapshot, before its result.
    let mut edited = before.clone();
    edited.dest_dir = "/edited/output".into();
    edited.tmdb_api_key = "edited-credential".into();
    edited.selection = "All titles".into();
    edited.audio_langs = "de".into();
    edited.sub_langs = "fr".into();
    edited.organize_library = true;
    app.commit_settings(&before, edited);
    let expected = app.settings.clone();
    assert_eq!(
        app.details.season, "3",
        "request initiation cleared details"
    );
    tx.send(OpenedSource {
        path: "/media/b.mkv".into(),
        scanned: Ok(probe_scan()),
        preflight: None,
    })
    .unwrap();
    app.tick();
    assert_eq!(app.source, "/media/b.mkv");
    assert!(app.settings == expected, "adoption lost edits");
    assert_eq!(app.details, DiscDetails::for_label("PROBE_DISC"));
}

// The details are not Settings: no form commit, stale or not, reaches them.
#[test]
fn source_numbering_is_not_in_the_settings_form() {
    let mut app = source_numbering_app();
    let mut form = opened_form(&mut app);
    let (_save_tx, save_rx) = std::sync::mpsc::channel();
    app.saving = Some((save_rx, false));
    form.filename_template = "{title}_edited".into();
    app.dispatch(Cmd::CommitSettings(Box::new(form)));
    assert_eq!(app.settings.filename_template, "{title}_edited");
    assert_eq!(app.details.season, "3");
    assert_eq!(app.details.first_episode, "8");
}

#[test]
fn source_numbering_repick_and_preflight_refresh_retain_overrides() {
    let mut app = source_numbering_app();
    let expected = app.details.clone();
    app.repick();
    let (tx, rx) = std::sync::mpsc::channel();
    app.recheck = Some((app.source.clone(), libfreemkv::Halt::new(), rx));
    tx.send((None, Ok(Vec::new()))).unwrap();
    app.poll_recheck();
    assert_eq!(app.details, expected);
}

#[test]
fn source_numbering_scan_error_clears_but_retained_sources_keep_overrides() {
    let mut app = source_numbering_app();
    app.apply_scan("/media/b.mkv", Err("unreadable".into()), false);
    assert!(app.source.is_empty());
    assert_eq!(app.details, DiscDetails::default());

    let mut app = source_numbering_app();
    let expected = app.details.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    app.opening = Some(rx);
    drop(tx);
    app.tick();
    assert_eq!(app.source, "/media/a.mkv");
    assert_eq!(
        app.details, expected,
        "disconnected worker discarded details"
    );

    app.run = Some(Arc::default());
    app.open("/media/b.mkv");
    app.open_async("/media/b.mkv");
    assert_eq!(app.source, "/media/a.mkv");
    assert_eq!(app.details, expected, "rejected Open discarded details");
    app.run = None;
    let (_tx, rx) = std::sync::mpsc::channel();
    app.ejecting = Some((app.source.clone(), rx));
    assert!(app.blocked(&Cmd::Open) && app.blocked(&Cmd::Close));
    assert!(!app.blocked(&Cmd::ToggleLog));
    app.open("/media/b.mkv");
    app.open_async("/media/b.mkv");
    assert_eq!(app.source, "/media/a.mkv");
    assert_eq!(app.details, expected, "ejecting Open discarded details");
}

#[test]
fn use_at_startup_is_off_only_for_the_current_startup_drive() {
    let on = |mode, pref, label| can_prefer_home_drive(mode, pref, label);
    assert!(!on("Open preferred drive", "BD-RE", "BD-RE"));
    assert!(on("Open preferred drive", "BD-RE", "DVD"));
    assert!(on("Show drives", "BD-RE", "BD-RE"));
    assert!(on("Open any loaded disc", "BD-RE", "BD-RE"));
}

fn identical_drives() -> Vec<HomeDrive> {
    ["E:", "F:", "G:", "H:"]
        .iter()
        .enumerate()
        .map(|(i, n)| HomeDrive {
            device: format!("dev{i}"),
            display: format!("{n}  HL-DT-ST BD-RE BU40N (rev 1.04)"),
            legacy_label: "HL-DT-ST BD-RE BU40N".into(),
            present: Some(true),
        })
        .collect()
}

#[test]
fn one_of_four_identical_drives_can_be_preferred_and_auto_opens() {
    let mut app = App::new();
    app.home_drives = identical_drives();
    app.prefer_home_drive(2);
    assert_eq!(
        app.settings.preferred_drive,
        "G:  HL-DT-ST BD-RE BU40N (rev 1.04)"
    );
    app.settings.startup_mode = "Open preferred drive".into();
    app.apply_home_drives(identical_drives(), true);
    assert_eq!(
        app.probe.as_ref().map(|p| p.path.as_str()),
        Some("disc://dev2")
    );
}

#[test]
fn a_legacy_label_preference_matches_only_a_unique_drive() {
    let mut app = App::new();
    app.settings.startup_mode = "Open preferred drive".into();
    app.settings.preferred_drive = "HL-DT-ST BD-RE BU40N".into();
    app.apply_home_drives(identical_drives(), true);
    assert!(app.probe.is_none(), "four identical drives: no auto-open");

    let mut one = identical_drives();
    one.truncate(1);
    app.apply_home_drives(one, true);
    assert_eq!(
        app.probe.as_ref().map(|p| p.path.as_str()),
        Some("disc://dev0")
    );
}

#[test]
fn the_open_log_names_the_drive_by_its_os_name() {
    let drive = |name: &str| crate::engine::OpticalDrive {
        device: r"\\.\CdRom0".into(),
        display: format!("{name}  HL-DT-ST BD-RE BU40N (rev 1.04)"),
        list_line: format!("{name}  HL-DT-ST BD-RE BU40N (rev 1.04)  \\\\.\\CdRom0"),
        legacy_label: "HL-DT-ST BD-RE BU40N".into(),
    };
    let (_, line, _) = disc_open_plan(&[drive("E:")]);
    assert!(line.contains("E:  HL-DT-ST"), "{line}");
    let (_, line, _) = disc_open_plan(&[drive("E:"), drive("F:")]);
    assert!(line.contains("E:  ") && line.contains("F:  "), "{line}");
}

// ── disc details, TV episodes and the library layout ──────────────────────

// A DVD title `id` (TT_SRPT order) of `minutes` over one cell at `lba`.
fn dvd_title(id: u16, minutes: f64, lba: u32) -> libfreemkv::DiscTitle {
    let mut t = libfreemkv::DiscTitle::empty();
    t.content_format = libfreemkv::ContentFormat::DvdPs;
    t.playlist_id = id;
    t.duration_secs = minutes * 60.0;
    t.extents = vec![libfreemkv::Extent {
        start_lba: lba,
        sector_count: 9_000,
    }];
    t.selection_evidence.segments = libfreemkv::disc::ContentSegment::from_cell_extents(&t.extents);
    t
}

// A scan of `titles` labelled `label`: one Title row each.
fn scan_of(titles: &[libfreemkv::DiscTitle], label: &str) -> Scanned {
    let mut sc = probe_scan();
    sc.rows.clear();
    for (ti, title) in titles.iter().enumerate() {
        let mut t = row("Title", 0, "", false);
        (t.depth, t.pid, t.title, t.duration_secs) = (1, None, ti, title.duration_secs);
        sc.rows.push(t);
    }
    sc.selection_model = freemkv_engine::SelectionModel::from_titles(titles).into_owned();
    sc.title_count = titles.len();
    (sc.label, sc.volume_id) = (label.to_string(), label.to_string());
    sc
}

// Samurai Champloo Vol. 1: 4 × ~23-min episodes in TT_SRPT order 3, 1, 4, 2 (scan order by
// length), no play-all and no authored roster, and short extras.
pub(super) fn samurai(label: &str) -> Scanned {
    let mut titles = vec![
        dvd_title(3, 24.0, 30_000),
        dvd_title(1, 23.7, 10_000),
        dvd_title(4, 23.8, 40_000),
        dvd_title(2, 23.6, 20_000),
    ];
    for n in 0..4u16 {
        titles.push(dvd_title(5 + n, 2.0, 100_000 + u32::from(n) * 10_000));
    }
    scan_of(&titles, label)
}

pub(super) fn opened(sc: Scanned) -> App {
    let mut app = App::new();
    app.settings.selection = AUTOMATIC.into();
    app.settings.min_title_secs = "120".into();
    app.apply_scan("/media/disc.iso", Ok(sc), false);
    app
}

fn offered(app: &App) -> Vec<&'static str> {
    app.view()
        .pick
        .unwrap()
        .titles
        .iter()
        .map(|t| t.0)
        .collect()
}

fn title_notes(app: &App, ti: usize) -> String {
    let n = app
        .tree
        .arena
        .iter()
        .find(|n| n.type_s == "Title" && n.title_idx == ti);
    n.map(|n| n.notes.clone()).unwrap_or_default()
}

// The Kind, set by the operator or read from the label, decides what Automatic ticks; the
// title modes offered never change with it.
#[test]
fn the_kind_decides_what_automatic_ticks_and_every_mode_stays_offered() {
    let mut app = opened(samurai("SAMURAI_CHAMPLOO_VOL1"));
    assert_eq!(offered(&app), PICK_TITLES.to_vec());
    assert_eq!(
        app.tree.ticked_titles(),
        vec![0],
        "no roster, no TV: the film"
    );
    app.set_detail_kind(2);
    assert_eq!(
        app.details.kind,
        Some(freemkv_engine::metadata::MediaKind::Tv)
    );
    assert_eq!(app.pick_mode, AUTOMATIC);
    assert_eq!(offered(&app), PICK_TITLES.to_vec());
    assert_eq!(app.tree.ticked_titles(), vec![1, 3, 0, 2]);
    app.set_detail_kind(1);
    assert_eq!(offered(&app), PICK_TITLES.to_vec());
    assert_eq!(app.tree.ticked_titles(), vec![0]);
    // A label naming a season is TV without the operator saying so.
    let app = opened(samurai("SAMURAI_CHAMPLOO_S1"));
    assert_eq!(offered(&app), PICK_TITLES.to_vec());
    assert_eq!(app.tree.ticked_titles(), vec![1, 3, 0, 2]);
    let details = app.view().details.expect("details row");
    assert_eq!((details.kind_index, details.numbering), (0, true));
    assert_eq!(details.name, "SAMURAI_CHAMPLOO_S1");
}

#[test]
fn a_tv_disc_without_a_roster_ticks_the_suggestion_in_its_order() {
    let mut app = opened(samurai("SAMURAI_CHAMPLOO_VOL1"));
    assert_eq!(app.tree.ticked_titles(), vec![0], "not TV: the main film");
    app.set_detail_kind(2);
    // Ticked, and run, in the suggested (TT_SRPT) order, not scan order.
    assert_eq!(app.tree.ticked_titles(), vec![1, 3, 0, 2]);
    assert_eq!(title_notes(&app, 1), "Suggested episode 1");
    assert_eq!(title_notes(&app, 2), "Suggested episode 4");
    assert_eq!(title_notes(&app, 4), "");
    let banner = app.view().pick.unwrap().banner.expect("banner");
    assert!(banner.contains("does not list its episodes"), "{banner}");
    assert!(
        banner.contains("Suggested episodes — check the ticks and order before ripping"),
        "{banner}"
    );
    assert!(
        app.log.iter().any(|l| l.text == banner),
        "the banner is logged"
    );
    // The ticks are the confirmation: exactly the ticked titles, as episodes in run order.
    let unticked = (app.tree.arena.iter())
        .position(|n| n.type_s == "Title" && n.title_idx == 3)
        .unwrap();
    app.tree.toggle(unticked);
    let ticked = app.tree.ticked_titles();
    assert_eq!(ticked, vec![1, 0, 2]);
    let naming = app.naming_request(&ticked).expect("episodes");
    assert_eq!(naming.roster, vec![1, 0, 2]);
    assert!(naming.api_key.is_empty() && !naming.organize);
    assert_eq!(
        naming.operator.kind,
        Some(freemkv_engine::metadata::MediaKind::Tv)
    );
    assert_eq!(naming.operator.title, "", "an unedited name is the label");
    // A Movie's Automatic pick, and an explicit mode on TV, are no episode pick.
    app.set_detail_kind(1);
    assert!(app.naming_request(&app.tree.ticked_titles()).is_none());
    app.set_detail_kind(2);
    app.pick_titles("All titles");
    assert!(app.naming_request(&app.tree.ticked_titles()).is_none());
}

#[test]
fn several_episode_sets_tick_nothing_and_are_marked() {
    let minutes = [44.0, 15.0, 44.5, 15.2, 45.0, 14.8];
    let titles: Vec<_> = (minutes.iter().enumerate())
        .map(|(n, &m)| dvd_title(n as u16 + 1, m, 10_000 * (n as u32 + 1)))
        .collect();
    let mut app = opened(scan_of(&titles, "SHOW"));
    app.set_detail_kind(2);
    assert!(app.tree.ticked_titles().is_empty());
    assert_eq!(title_notes(&app, 0), "Set 1");
    assert_eq!(title_notes(&app, 1), "Set 2");
    let banner = app.tree.review.as_ref().unwrap().banner();
    assert!(banner.contains("Possible episode sets"), "{banner}");
}

#[test]
fn a_disc_that_is_not_tv_keeps_todays_selection() {
    let sc = samurai("SAMURAI_CHAMPLOO_VOL1");
    let prefs = LangPrefs::default();
    // `from_scan` is the unknown kind; a Movie picks the same. The unknown kind's own
    // pick is checked against the engine below.
    let movie = Some(freemkv_engine::metadata::MediaKind::Movie);
    for mode in PICK_TITLES {
        let tree = Tree::from_scan(&sc, mode, 120.0, &prefs, movie);
        assert_eq!(
            tree.ticked_titles(),
            Tree::from_scan(&sc, mode, 120.0, &prefs, None).ticked_titles(),
            "{mode}"
        );
    }
    let main = sc
        .selection_model
        .main_or_episodes(&freemkv_engine::StreamFilter::All, None)
        .unwrap();
    let tree = Tree::from_scan(&sc, AUTOMATIC, 120.0, &prefs, None);
    assert_eq!(tree.ticked_titles(), main);
    assert!(tree.review.is_none());
    assert!(title_notes(&opened(sc), 1).is_empty());
}

// A selection the disc cannot prove says why instead of ticking nothing silently.
#[test]
fn a_review_reason_is_shown_not_swallowed() {
    let mut app = opened(samurai("SAMURAI_CHAMPLOO_VOL1"));
    assert!(app.tree.review.is_none(), "not TV: the film, no review");
    // TV under Automatic, on a disc that lists no episodes.
    app.set_detail_kind(2);
    assert_eq!(app.pick_mode, AUTOMATIC);
    let review = app.tree.review.clone().expect("review");
    assert_eq!(
        review.reason,
        freemkv_engine::SelectionReviewReason::MissingEpisodeRoster
    );
    let banner = app.view().pick.unwrap().banner.expect("banner");
    assert!(banner.contains("does not list its episodes"), "{banner}");
    assert!(app.log.iter().any(|l| l.text == banner));
}

#[test]
fn the_details_row_feeds_naming_and_refuses_a_bad_number() {
    let mut app = opened(samurai("SAMURAI_CHAMPLOO_VOL1"));
    app.set_detail(DetailField::Name, "サムライチャンプルー");
    app.set_detail(DetailField::Year, "2004");
    app.set_detail(DetailField::Disc, "2");
    app.set_detail_kind(2);
    let naming = app.naming_request(&app.tree.ticked_titles()).unwrap();
    assert_eq!(naming.operator.title, "サムライチャンプルー");
    assert_eq!(
        (naming.operator.year, naming.operator.disc),
        (2004, Some(2))
    );
    app.output_dir = std::env::temp_dir().to_string_lossy().into_owned();
    app.set_detail(DetailField::FirstEpisode, "0");
    app.dispatch(Cmd::Run);
    assert!(app.run.is_none(), "a bad number starts nothing");
    assert!(
        app.log
            .iter()
            .any(|l| l.text.contains("First episode") && l.text.contains("“0”"))
    );
    // A Movie greys the numbering.
    app.set_detail_kind(1);
    assert!(!app.view().details.unwrap().numbering);
}

#[test]
fn the_library_layout_is_opt_in_and_rides_the_naming_request() {
    let mut app = opened(samurai("SAMURAI_CHAMPLOO_VOL1"));
    let ticked = app.tree.ticked_titles();
    assert!(
        app.naming_request(&ticked).is_none(),
        "off, a movie: template names"
    );
    app.settings.organize_library = true;
    let naming = app.naming_request(&ticked).expect("layout");
    assert!(naming.organize && naming.roster.is_empty());
    app.dispatch(Cmd::SetFormat("Whole disc → ISO image"));
    assert!(app.effective_format().starts_with("Whole disc"));
    assert!(app.naming_request(&ticked).is_none(), "a whole-disc copy");
}

// Leaving TV keeps the mode Automatic and re-ticks the main feature; a Kind change never
// rewrites the title mode.
#[test]
fn leaving_tv_re_ticks_the_main_feature_under_automatic() {
    for leave in [0, 1] {
        let mut app = opened(samurai("SAMURAI_CHAMPLOO_VOL1"));
        app.set_detail_kind(2);
        assert_eq!(app.tree.ticked_titles(), vec![1, 3, 0, 2]);
        app.set_detail_kind(leave);
        let pick = app.view().pick.unwrap();
        let offered: Vec<&str> = pick.titles.iter().map(|t| t.0).collect();
        assert!(
            offered.contains(&pick.title.as_str()),
            "{leave}: {} not in {offered:?}",
            pick.title
        );
        assert_eq!(pick.title, AUTOMATIC);
        assert_eq!(app.tree.ticked_titles(), vec![0]);
    }
    // An explicit mode survives a Kind change.
    let mut app = opened(samurai("SAMURAI_CHAMPLOO_S1"));
    app.pick_titles("All titles");
    app.set_detail_kind(2);
    assert_eq!(app.pick_mode, "All titles");
    app.set_detail_kind(1);
    assert_eq!(app.pick_mode, "All titles");
}

#[test]
fn detail_edits_redraw_only_on_change_and_the_kind_is_bounded() {
    let mut app = opened(samurai("SAMURAI_CHAMPLOO_VOL1"));
    assert!(
        app.set_detail(DetailField::Name, "SAMURAI_CHAMPLOO_VOL1")
            .is_empty()
    );
    assert!(matches!(
        app.set_detail(DetailField::Year, "2004").as_slice(),
        [Effect::Redraw]
    ));
    assert_eq!(app.details.get(DetailField::Year), "2004");
    // Past the three kinds: nothing changes.
    assert!(app.set_detail_kind(DETAIL_KINDS.len()).is_empty());
    assert_eq!(app.details.kind, None);
    // While a rip runs, the kind (and so the ticks) stays.
    app.run = Some(Arc::default());
    app.set_detail_kind(2);
    assert_eq!(app.details.kind, None);
    assert_eq!(app.tree.ticked_titles(), vec![0]);
    app.run = None;
}

#[test]
fn a_bad_number_is_named_by_its_field_and_rule() {
    let with = |field, text: &str| {
        let mut d = DiscDetails::for_label("L");
        *d.slot(field) = text.to_string();
        d.bad_number()
    };
    for field in [
        DetailField::Year,
        DetailField::Season,
        DetailField::Disc,
        DetailField::FirstEpisode,
    ] {
        assert_eq!(with(field, ""), None, "{field:?}: empty is unset");
        assert_eq!(with(field, " 7 "), None, "{field:?}: spaces are trimmed");
        assert_eq!(with(field, "65535"), None, "{field:?}");
        for bad in ["65536", "-1", "2x", "1.5"] {
            assert_eq!(
                with(field, bad),
                Some((field, bad.to_string())),
                "{field:?}"
            );
        }
    }
    // Year and Season may be 0 (specials); Disc and First episode may not.
    assert_eq!(with(DetailField::Year, "0"), None);
    assert_eq!(with(DetailField::Season, "0"), None);
    assert_eq!(
        with(DetailField::Disc, "0"),
        Some((DetailField::Disc, "0".into()))
    );
    assert_eq!(
        with(DetailField::FirstEpisode, "0"),
        Some((DetailField::FirstEpisode, "0".into()))
    );
    // The name is text, never a number.
    assert_eq!(with(DetailField::Name, "x"), None);
    // The first bad field in row order is the one named.
    let mut d = DiscDetails::for_label("L");
    (d.season, d.first_episode) = ("s".into(), "e".into());
    assert_eq!(d.bad_number(), Some((DetailField::Season, "s".into())));
}

#[test]
fn the_operator_metadata_counts_only_what_was_typed() {
    let mut d = DiscDetails::for_label("SHOW_S1");
    d.name = "  SHOW_S1 ".into();
    let m = d.operator("SHOW_S1");
    assert_eq!(m.title, "", "the unedited label is no typed name");
    assert_eq!(
        (m.year, m.season, m.disc, m.episode_start),
        (0, None, None, None)
    );
    d.name = " Show ".into();
    (d.year, d.season, d.disc, d.first_episode) =
        (" 2004 ".into(), "0".into(), "0".into(), "0".into());
    let m = d.operator("SHOW_S1");
    assert_eq!(m.title, "Show");
    assert_eq!((m.year, m.season), (2004, Some(0)));
    assert_eq!((m.disc, m.episode_start), (None, None));
    d.year = "soon".into();
    assert_eq!(d.operator("SHOW_S1").year, 0);
    d.kind = Some(freemkv_engine::metadata::MediaKind::Movie);
    assert_eq!(d.operator("SHOW_S1").kind, d.kind);
}

#[test]
fn the_details_row_shows_for_a_disc_or_image_with_titles_only() {
    // A container file has no disc to describe.
    let mut app = App::new();
    app.apply_scan("/media/a.mkv", Ok(probe_scan()), false);
    assert!(app.view().pick.is_some());
    assert!(app.view().details.is_none());
    // A disc without titles neither.
    let empty = scan_of(&[], "EMPTY");
    let app = opened(empty);
    assert!(app.view().details.is_none());
    // Auto names what the label says.
    let app = opened(samurai("SAMURAI_CHAMPLOO_VOL1"));
    let d = app.view().details.unwrap();
    assert_eq!(d.kinds, ["Auto", "Movie", "TV series"]);
    assert!(d.numbering, "unknown kind: numbering applies");
    let app = opened(samurai("SAMURAI_CHAMPLOO_S1"));
    assert_eq!(app.view().details.unwrap().kinds[0], "Auto (TV series)");
}

#[test]
fn each_review_reason_has_its_own_banner() {
    use freemkv_engine::SelectionReviewReason as R;
    let banner = |reason, suggestion| TreeReview { reason, suggestion }.banner();
    let reasons = [
        (R::MissingEpisodeRoster, "does not list its episodes"),
        (R::IncompleteEpisodeRoster, "episode list is incomplete"),
        (R::ConflictingEpisodeRoster, "contradicts itself"),
        (R::InvalidEpisodeRoster, "episode list is invalid"),
    ];
    for (reason, text) in reasons {
        let b = banner(reason, None);
        assert!(
            b.contains(text) && b.ends_with("Tick the titles to rip"),
            "{b}"
        );
    }
    let none = banner(R::MissingEpisodeRoster, Some((vec![], vec![])));
    assert!(none.ends_with("Tick the titles to rip"), "{none}");
    let sets = banner(R::MissingEpisodeRoster, Some((vec![], vec![vec![0, 1]])));
    assert!(sets.contains("Possible episode sets"), "{sets}");
    let picked = banner(R::MissingEpisodeRoster, Some((vec![0], vec![vec![0]])));
    assert!(picked.contains("check the ticks and order"), "{picked}");
}

#[test]
fn suggestion_marks_lead_a_titles_notes() {
    let alt = |index, of| freemkv_engine::Alternate { index, of };
    let marks = suggestion_marks(&[4, 2], &[vec![4, 2]], &[alt(2, 4), alt(7, 4)]);
    assert_eq!(marks[&4], "Suggested episode 1");
    assert_eq!(
        marks[&2], "Suggested episode 2",
        "an episode is not also an alternate"
    );
    assert_eq!(marks[&7], "Alternate of Title 5");
    let sets = suggestion_marks(&[], &[vec![0, 2], vec![1]], &[]);
    assert_eq!((sets[&0].as_str(), sets[&2].as_str()), ("Set 1", "Set 1"));
    assert_eq!(sets[&1], "Set 2");
    // A mark leads the disc's own note; stream rows keep theirs alone.
    let mut sc = samurai("SAMURAI_CHAMPLOO_VOL1");
    sc.rows[1].notes = "Hidden".into();
    let mut app = opened(sc);
    app.set_detail_kind(2);
    assert_eq!(title_notes(&app, 1), "Suggested episode 1 · Hidden");
}

// A re-pick logs the banner when it changes, not again on every pick.
#[test]
fn an_unchanged_banner_is_logged_once() {
    let mut app = opened(samurai("SAMURAI_CHAMPLOO_VOL1"));
    app.set_detail_kind(2);
    let banner = app.tree.review.as_ref().unwrap().banner();
    let logged = |app: &App| app.log.iter().filter(|l| l.text == banner).count();
    assert_eq!(logged(&app), 1);
    app.repick();
    app.pick_audio(None);
    assert_eq!(logged(&app), 1);
}

// The open preflight keys exactly what the opened tree will tick, a season label included.
#[test]
fn the_open_preflight_follows_a_season_label() {
    let settings = crate::settings::Settings {
        selection: AUTOMATIC.into(),
        min_title_secs: "120".into(),
        ..Default::default()
    };
    let tv = samurai("SAMURAI_CHAMPLOO_S1");
    assert_eq!(open_preflight_titles(&tv, &settings), vec![1, 3, 0, 2]);
    assert_eq!(
        open_preflight_titles(&tv, &settings),
        opened(tv).tree.ticked_titles()
    );
    let film = samurai("SAMURAI_CHAMPLOO_VOL1");
    assert_eq!(open_preflight_titles(&film, &settings), vec![0]);
}

#[test]
fn a_movie_rip_without_the_layout_names_nothing() {
    let mut app = opened(samurai("SAMURAI_CHAMPLOO_S1"));
    let ticked = app.tree.ticked_titles();
    assert_eq!(app.naming_request(&ticked).unwrap().roster, ticked);
    app.set_detail_kind(1);
    assert!(app.naming_request(&app.tree.ticked_titles()).is_none());
}

// Whichever worker takes the write lock first, an older Settings write never lands
// after a newer one.
#[test]
fn an_older_settings_write_never_lands_after_a_newer_one() {
    static WRITES: Mutex<Vec<String>> = Mutex::new(Vec::new());
    fn record(s: &Settings) -> Result<(), String> {
        WRITES.lock().unwrap().push(s.dest_dir.clone());
        Ok(())
    }
    let (mut older, mut newer) = (Settings::default(), Settings::default());
    (older.dest_dir, newer.dest_dir) = ("/older".into(), "/newer".into());
    let order = Mutex::new(0);
    ordered_write(&order, 2, record, &newer).unwrap();
    ordered_write(&order, 1, record, &older).unwrap();
    assert_eq!(*WRITES.lock().unwrap(), vec!["/newer".to_string()]);
}

// #102: a ready-screen drive row reads as the drive model over `path · status`.
#[test]
fn a_home_drive_row_names_the_model_over_its_path_and_status() {
    let mut drive = an_empty_drive().remove(0);
    let empty = crate::strings::get_or("gui.home.empty", "Empty");
    assert_eq!(
        home_drive_lines(&drive),
        (
            "FAKE EMPTY (rev 1.00)".to_string(),
            format!("/dev/sr1 · {empty}")
        )
    );
    // A display with no OS name in front: the whole display, led by the device.
    drive.display = "FAKE BARE".into();
    drive.present = Some(true);
    let loaded = crate::strings::get_or("gui.home.loaded", "Disc inserted");
    assert_eq!(
        home_drive_lines(&drive),
        ("FAKE BARE".to_string(), format!("/dev/sr1 · {loaded}"))
    );
}

// `an_empty_drive` and a second one beside it.
fn two_drives() -> Vec<HomeDrive> {
    let mut drives = an_empty_drive();
    drives.push(HomeDrive {
        device: "/dev/sr2".into(),
        display: "/dev/sr2  FAKE SECOND (rev 1.00)".into(),
        legacy_label: "FAKE SECOND".into(),
        present: Some(true),
    });
    drives
}

// Ejects by naming the source it was handed, which `poll_eject` logs.
fn fake_eject_named(source: &str) -> Result<String, String> {
    Ok(source.to_string())
}

// #102: a ready-screen drive's own Eject opens that drive's tray, off the UI thread, and
// leaves the ready screen in place; with a source open it does nothing.
#[test]
fn a_home_drive_ejects_from_the_ready_screen() {
    let mut app = launched_home(two_drives);
    app.eject_fn = fake_eject_named;
    assert_eq!(app.home_drives[1].device, "/dev/sr2");
    let ejected = |app: &App, source: &str| {
        let line = crate::strings::fmt_or(
            "gui.log.ejected",
            "Ejected the disc ({device}).",
            &[("device", source)],
        );
        app.log.iter().filter(|l| l.text == line).count()
    };
    let fx = app.eject_home_drive(1);
    assert!(fx.contains(&Effect::StartTicking), "{fx:?}");
    drain_eject(&mut app);
    assert_eq!(
        ejected(&app, "disc:///dev/sr2"),
        1,
        "the chosen drive, once"
    );
    assert_eq!(ejected(&app, "disc:///dev/sr1"), 0, "never its neighbour");
    assert_eq!(app.page, Page::Empty);
    assert!(app.source.is_empty());
    assert!(app.eject_home_drive(9).is_empty(), "no such drive");

    let mut open = launched_home(an_empty_drive);
    open.eject_fn = fake_eject_ok;
    open.source = "/m/Film.iso".into();
    assert_eq!(open.eject_home_drive(0), vec![Effect::Redraw]);
    assert!(open.ejecting.is_none());
}

// ── #105: open a disc folder, the CLI's `dir://` source ─────────────────────

thread_local! {
    static SCANNED_PATHS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

// Records the path Open scans, then fails, so no preflight touches the folder.
fn recorded_open(
    path: &str,
    _: &KeyConfig,
    _: &OpenToken,
    _: OpenTicks,
) -> Result<Scanned, String> {
    SCANNED_PATHS.with(|p| p.borrow_mut().push(path.to_owned()));
    Err("recorded".into())
}

fn scanned_paths() -> Vec<String> {
    SCANNED_PATHS.with(|p| p.take())
}

#[test]
fn open_folder_asks_the_shell_for_a_folder_picker() {
    let mut app = App::new();
    assert_eq!(
        app.dispatch(Cmd::OpenFolder),
        vec![Effect::PickSourceFolder]
    );
    assert!(blocked_while_running(&Cmd::OpenFolder));
}

#[test]
fn every_shell_menu_offers_open_folder_right_after_open() {
    let layout = menu_layout(false);
    let file = layout
        .iter()
        .find(|g| g.id == MenuGroupId::File)
        .expect("a File group");
    let items: Vec<&MenuItem> = file
        .entries
        .iter()
        .filter_map(|e| match e {
            MenuEntry::Item(mi) => Some(mi),
            MenuEntry::Separator => None,
        })
        .collect();
    let at = items
        .iter()
        .position(|mi| mi.action == MenuAction::Cmd(Cmd::OpenFolder))
        .expect("File has Open Folder");
    assert!(at > 0, "Open Folder comes after Open");
    assert_eq!(items[at - 1].action, MenuAction::Cmd(Cmd::Open));
    let accel = items[at].accel.expect("Open Folder has a shortcut");
    assert!(accel.primary && accel.shift && !accel.alt, "{accel:?}");
    assert!(accel.key.eq_ignore_ascii_case("o"), "{accel:?}");
    // No other command shares the shortcut.
    let same = layout
        .iter()
        .flat_map(|g| g.entries.iter())
        .filter_map(|e| match e {
            MenuEntry::Item(mi) => mi.accel,
            MenuEntry::Separator => None,
        })
        .filter(|a| {
            a.primary == accel.primary
                && a.shift == accel.shift
                && a.alt == accel.alt
                && a.key.eq_ignore_ascii_case(accel.key)
        })
        .count();
    assert_eq!(same, 1, "{accel:?} is bound twice");
    // The Linux and Windows menu modules are not part of the macOS binary's crate.
    #[cfg(not(target_os = "macos"))]
    open_folder_reaches_linux_and_windows_menus(&layout);
}

#[cfg(not(target_os = "macos"))]
fn open_folder_reaches_linux_and_windows_menus(layout: &[crate::ui::MenuGroup]) {
    // Linux: a gio action in the hamburger, greyed mid-rip like Open.
    let ma = MenuAction::Cmd(Cmd::OpenFolder);
    assert_eq!(crate::linux_glue::action_name_for(&ma), Some("open-folder"));
    assert_eq!(crate::linux_glue::gating_cmd(&ma), Some(Cmd::OpenFolder));
    // Windows: a row of the File menu, with a bound key.
    let win = crate::win_menu::win_menus(layout, "Exit");
    assert!(
        win[0].entries.iter().any(|e| matches!(
            e,
            crate::win_menu::WinEntry::Item { action, accel: Some(_), .. } if *action == ma
        )),
        "Windows File menu lacks Open Folder"
    );
    assert!(
        crate::win_menu::accel_table(&win)
            .iter()
            .any(|(a, _)| *a == ma)
    );
}

#[test]
fn a_folder_holding_a_disc_tree_opens_as_itself() {
    for tree in ["BDMV", "VIDEO_TS", "bdmv", "Video_TS"] {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join(tree)).unwrap();
        let path = root.path().to_str().unwrap();
        assert_eq!(
            read_disc_folder_root(root.path()).unwrap().as_deref(),
            Some(root.path()),
            "{tree}"
        );
        let mut app = App::new();
        app.scan = recorded_open;
        app.open(path);
        assert_eq!(scanned_paths(), vec![path.to_string()], "{tree}");
        assert!(!logged(&app, &not_disc_folder_notice()), "{tree}");
    }
}

#[test]
fn picking_bdmv_or_video_ts_itself_opens_its_parent() {
    for tree in ["BDMV", "VIDEO_TS", "video_ts"] {
        let root = tempfile::tempdir().unwrap();
        let inner = root.path().join(tree);
        std::fs::create_dir_all(inner.join("STREAM")).unwrap();
        let parent = root.path().to_str().unwrap().to_string();
        let mut app = App::new();
        app.scan = recorded_open;
        app.open(inner.to_str().unwrap());
        assert_eq!(scanned_paths(), vec![parent.clone()], "{tree}");
        let mut app = App::new();
        app.scan = recorded_open;
        app.open_async(inner.to_str().unwrap());
        // The background open (Linux) accepts it too and starts its worker.
        assert!(app.opening(), "{tree}");
        assert!(!logged(&app, &not_disc_folder_notice()), "{tree}");
    }
}

#[test]
fn a_folder_that_is_not_a_disc_tree_is_refused_with_a_notice() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("Movies")).unwrap();
    // A FILE named BDMV is not a disc tree.
    std::fs::write(root.path().join("BDMV"), b"").unwrap();
    assert_eq!(read_disc_folder_root(root.path()).unwrap(), None);
    let path = root.path().to_str().unwrap();
    let notice = not_disc_folder_notice();
    let mut app = App::new();
    app.scan = recorded_open;
    assert!(app.open(path).contains(&Effect::Redraw));
    assert!(scanned_paths().is_empty(), "a refused folder was scanned");
    assert!(app.source.is_empty());
    assert!(
        app.log
            .iter()
            .any(|l| l.kind == LogKind::Notice && l.text == notice),
        "{:?}",
        app.log
    );
    // The background open (Linux, and every shell's drop) applies the same rule.
    let mut app = App::new();
    app.open_async(path);
    tick_until_opened(&mut app);
    assert!(logged(&app, &notice));
}

fn tick_until_opened(app: &mut App) {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.opening() {
        assert!(std::time::Instant::now() < until, "the open never ended");
        app.tick();
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

// A folder on a stalled mount must not hold the window: the background open answers at once
// and refuses on a later tick, leaving the source that is open as it was.
#[test]
fn a_background_open_checks_the_folder_off_the_ui_thread() {
    let root = tempfile::tempdir().unwrap();
    let mut app = App::new();
    app.source = "/m/Film.iso".into();
    app.page = Page::Titles;
    let fx = app.open_async(root.path().to_str().unwrap());
    assert!(app.opening(), "checked before returning");
    assert!(fx.contains(&Effect::StartTicking), "{fx:?}");
    assert!(!logged(&app, &not_disc_folder_notice()));
    tick_until_opened(&mut app);
    assert!(logged(&app, &not_disc_folder_notice()));
    assert_eq!(app.source, "/m/Film.iso");
    assert_eq!(app.page, Page::Titles);
}

// A folder that cannot be listed may well be the disc folder: say what the system said.
#[cfg(unix)]
#[test]
fn a_folder_that_cannot_be_read_reports_the_system_error() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let locked = root.path().join("Disc");
    std::fs::create_dir(&locked).unwrap();
    let mode = |m| std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(m)).unwrap();
    mode(0o000);
    // Root reads any folder: nothing to test there.
    let Err(e) = std::fs::read_dir(&locked) else {
        return;
    };
    let mut app = App::new();
    app.scan = recorded_open;
    app.open(locked.to_str().unwrap());
    mode(0o700);
    assert!(logged(&app, &e.to_string()), "{:?}", app.log);
    assert!(!logged(&app, &not_disc_folder_notice()));
    assert!(scanned_paths().is_empty(), "a refused folder was scanned");
}

// The key the Settings form tests is a secret, in whatever prints the command.
#[test]
fn a_command_never_prints_the_tmdb_key() {
    let shown = format!("{:?}", Cmd::TestTmdb("s3cret-key".into()));
    assert!(shown.starts_with("TestTmdb"), "{shown}");
    assert!(!shown.contains("s3cret"), "{shown}");
}

// Season, Disc and First episode are shown exactly where they are checked and used: for every
// Kind but Movie, on every platform.
#[test]
fn the_numbering_boxes_follow_one_rule_everywhere() {
    for (name, src, shown) in [
        (
            "linux",
            include_str!("linux/pick_bar.rs"),
            "set_visible(v.numbering)",
        ),
        ("macos", include_str!("mac.rs"), "setEnabled(v.numbering)"),
        (
            "windows",
            include_str!("windows.rs"),
            "EnableWindow(v.numbering)",
        ),
    ] {
        assert!(src.contains(shown), "{name} has a rule of its own");
    }
    let mut app = opened(samurai("SAMURAI_CHAMPLOO_VOL1"));
    for kind in 0..DETAIL_KINDS.len() {
        app.set_detail_kind(kind);
        app.set_detail(DetailField::Season, "1-2");
        let shown = app.view().details.unwrap().numbering;
        assert_eq!(app.details.bad_number().is_some(), shown, "kind {kind}");
        app.set_detail(DetailField::Season, "2");
        let used = app.details.operator("SAMURAI_CHAMPLOO_VOL1").season;
        assert_eq!(used.is_some(), shown, "kind {kind}");
    }
}

// A container is named after its own file, in the output folder itself, whatever the disc
// naming would say: the progress page shows the file the rip writes.
#[test]
fn a_container_rip_shows_the_file_it_writes() {
    let out = tempfile::tempdir().unwrap();
    let mut app = App::new();
    app.apply_scan("/nonexistent/Movie.mkv", Ok(probe_scan()), false);
    app.output_dir = out.path().display().to_string();
    app.settings.filename_template = "{title}_t{n}".into();
    app.settings.organize_library = true;
    app.format = "Selected titles → M2TS".into();
    app.dispatch(Cmd::Run);
    if let Some(run) = &app.run {
        run.cancel.store(true, Ordering::SeqCst);
    }
    let shown = &app.info.as_ref().expect("the rip started").output_file;
    assert_eq!(*shown, format!("{}/Movie_t1.m2ts", out.path().display()));
}

// A share that has stalled can hold the check of a dropped folder for minutes. Close does not
// wait for it, and the answer that comes in the end opens nothing.
#[test]
fn closing_while_the_folder_is_still_being_checked_drops_the_open() {
    let mut app = App::new();
    app.scan = recorded_open;
    let (answer, rx) = std::sync::mpsc::channel();
    app.resolving = Some(rx);
    assert!(app.opening());
    app.dispatch(Cmd::Close);
    assert!(!app.opening(), "still waiting for the share");
    let _ = answer.send(Ok(("/m/Disc".to_string(), None)));
    app.tick();
    assert!(!app.opening(), "the closed folder opened by itself");
    assert!(app.source.is_empty());
}

// Start's look for the disc's drive (the Retry after E7034) is a command to every drive: the
// rip's worker does it, and the button answers at once, drive or no drive.
#[test]
fn the_insert_the_disc_retry_does_not_list_the_drives_itself() {
    let out = tempfile::tempdir().unwrap();
    let mut app = opened(samurai("DISC"));
    app.vid_retry = true;
    app.output_dir = out.path().display().to_string();
    app.dispatch(Cmd::Run);
    let run = app
        .run
        .clone()
        .expect("the rip starts, and looks for itself");
    run.cancel.store(true, Ordering::SeqCst);
    assert_eq!(app.page, Page::Progress);
}

// `iso` opened with `answer` (holding `keys`) as its one key source and every title ticked. The
// keydb the settings name, beside it, is not there yet.
fn opened_refused(
    iso: &std::path::Path,
    (answer, keys): (crate::ku_fixtures::Answer, &[[u8; 16]]),
    key_url: &str,
) -> App {
    use crate::ku_fixtures::*;
    let out = iso.with_file_name("out");
    std::fs::create_dir_all(&out).unwrap();
    let mut app = App::new();
    app.output_dir = out.display().to_string();
    app.format = "Selected titles → MKV".into();
    app.settings.selection = "All titles".into();
    app.settings.min_title_secs = "0".into();
    app.settings.key_source = "keydb, then online".into();
    app.settings.keydb_path = iso.with_file_name("keydb.cfg").display().to_string();
    app.settings.keyserver_url = key_url.into();
    let sources = factory(&[(answer, keys)], &Calls::default());
    crate::rip_keys::with_sources(sources, || app.open(&iso.display().to_string()));
    app
}

// Whether Start asks the sources again rather than repeating Open's refusal. The run is
// stopped at once.
fn start_asks(app: &mut App) -> bool {
    app.start_run();
    let Some(run) = app.run.take() else {
        return false;
    };
    run.cancel.store(true, Ordering::SeqCst);
    true
}

// Start runs on the window's thread: a keydb on a mount that does not answer holds it up only
// for a moment, and an earlier refusal is then no answer, as the keydb is unknown.
#[test]
fn start_does_not_wait_for_a_keydb_that_does_not_answer() {
    use crate::ku_fixtures::*;
    let fx = bd_image(&[Some(K1)], 1);
    let dir = TempDir::new("start-stalled-keydb");
    let iso = fx.write(dir.path(), "disc.iso");
    let keydb = dir.path().join("keydb.cfg");
    for keys in [&[K1][..], &[]] {
        let mut app = opened_refused(&iso, (Answer::Keydb, keys), "");
        assert_eq!(app.open_refusal.is_some(), keys.is_empty());
        let stalled = crate::engine::stalled_mount::stall(&keydb);
        let began = std::time::Instant::now();
        assert!(start_asks(&mut app), "unknown is no answer: {keys:?}");
        assert!(began.elapsed() < crate::engine::LOOK_WAIT, "{keys:?}");
        drop(stalled);
    }
}

// After an E7034 the disc is asked for its Volume ID at the next Start, also when the keydb's share
// was too slow for either look: otherwise no Start would ever read the disc.
#[test]
fn a_keydb_that_does_not_answer_keeps_the_request_for_the_disc() {
    let dir = crate::ku_fixtures::TempDir::new("vid-stalled-keydb");
    let keydb = dir.path().join("keydb.cfg");
    let now = || Now {
        keys: KeyConfig {
            keydb_path: keydb.display().to_string(),
            ..Default::default()
        },
        taken: Default::default(),
    };
    let given = |now: Now| {
        let asked = VidAsked {
            asked: now.in_background(),
            titles: vec![0],
            whole: false,
        };
        let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while asked.asked.get().is_none() {
            assert!(std::time::Instant::now() < until, "no look was taken");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        asked
    };
    let answered = given(now());
    let stalled = crate::engine::stalled_mount::stall(&keydb);
    let slow = now();
    slow.get();
    let unanswered = given(slow);
    for asked in [&answered, &unanswered] {
        assert!(asked.stands(&now(), &[0], false), "the share is silent");
    }
    drop(stalled);
    assert!(unanswered.stands(&now(), &[0], false), "it answers now");
    std::fs::write(&keydb, b"; new\n").unwrap();
    assert!(!answered.stands(&now(), &[0], false), "another keydb");
}

// Open's "no key" answers for the titles it looked up. Fewer titles may all have a key, and a
// whole-disc output needs other keys, so Start asks for those.
#[test]
fn a_refusal_at_open_answers_only_for_the_same_titles_and_output() {
    use crate::ku_fixtures::*;
    let fx = bd_image(&[Some(K1), Some(K1)], 1);
    let dir = TempDir::new("refusal-scope");
    let iso = fx.write(dir.path(), "disc.iso");
    let mut app = opened_refused(&iso, (Answer::Keydb, &[]), "");
    let log: Vec<&str> = app.log.iter().map(|l| l.text.as_str()).collect();
    assert!(log.iter().any(|l| l.starts_with("E7022")), "{log:?}");
    assert_eq!(app.tree.ticked_titles(), vec![0, 1]);
    assert!(!start_asks(&mut app), "the same question has its answer");
    let second = (app.tree.arena.iter())
        .position(|n| n.type_s == "Title" && n.title_idx == 1)
        .unwrap();
    app.tree.toggle(second);
    assert_eq!(app.tree.ticked_titles(), vec![0]);
    assert!(start_asks(&mut app), "one title of the two");

    let mut app = opened_refused(&iso, (Answer::Keydb, &[]), "");
    app.format = "Whole disc → decrypted folder".into();
    assert!(app.effective_format().starts_with("Whole disc"));
    assert!(start_asks(&mut app), "the whole disc");
}

// A failure that may pass is no answer: Start asks again after a rate limit, after a service
// that failed, and when the configured service was never asked.
#[test]
fn a_refusal_at_open_that_may_pass_is_asked_again_at_start() {
    use crate::ku_fixtures::*;
    let fx = bd_image(&[Some(K1)], 1);
    let url = "https://keys.test/decode";
    for (code, answer, url) in [
        ("E7030", Answer::RateLimited, ""),
        ("E7028", Answer::Unavailable, ""),
        ("E7022", Answer::Keydb, url),
    ] {
        let dir = TempDir::new("refusal-may-pass");
        let iso = fx.write(dir.path(), "disc.iso");
        let mut app = opened_refused(&iso, (answer, &[]), url);
        let log: Vec<&str> = app.log.iter().map(|l| l.text.as_str()).collect();
        assert!(log.iter().any(|l| l.starts_with(code)), "{code}: {log:?}");
        assert!(start_asks(&mut app), "{code} was repeated");
    }
}

// Updating the keydb in place (the same settings) makes Open's "no key" stale.
#[test]
fn a_keydb_updated_after_open_is_asked_at_start() {
    use crate::ku_fixtures::*;
    let fx = bd_image(&[Some(K1)], 1);
    let dir = TempDir::new("refusal-keydb");
    let iso = fx.write(dir.path(), "disc.iso");
    let mut app = opened_refused(&iso, (Answer::Keydb, &[]), "");
    assert!(!start_asks(&mut app), "nothing changed");
    write_keydb(&fx, &dir.path().join("keydb.cfg"), &K1);
    assert!(start_asks(&mut app), "the keydb changed");
}

// A recheck that found the keys ends Open's refusal; one that failed changes nothing.
#[test]
fn a_recheck_that_finds_the_keys_clears_the_refusal_of_open() {
    use crate::ku_fixtures::*;
    let fx = bd_image(&[Some(K1)], 1);
    let dir = TempDir::new("refusal-recheck");
    let iso = fx.write(dir.path(), "disc.iso");
    let mut app = opened_refused(&iso, (Answer::Keydb, &[]), "");
    let mut answered = |set, verdict| {
        let (tx, rx) = std::sync::mpsc::channel();
        app.recheck = Some((app.source.clone(), libfreemkv::Halt::new(), rx));
        tx.send((set, verdict)).unwrap();
        app.poll_recheck();
        start_asks(&mut app)
    };
    assert!(!answered(None, Err("E7028".into())), "a failed recheck");
    let scope = libfreemkv::keys::KeyScope::Titles(vec![0]);
    let keys = resolve(&fx, scope, &[(Answer::Keydb, &[K1])], &Calls::default()).unwrap();
    assert!(answered(Some(keys), Ok(vec![])), "the keys were found");
}

// "Insert the disc" is an answer of the key sources too: with a keydb or settings that changed
// since, they are asked first, and the rip needs no drive when they hold the key.
#[test]
fn a_changed_keydb_or_setting_clears_the_insert_the_disc_demand() {
    use crate::ku_fixtures::*;
    let fx = bd_image(&[Some(K1)], 1);
    for keydb in ["keydb.cfg", "another.cfg"] {
        let dir = TempDir::new("vid-retry-stale");
        let iso = fx.write(dir.path(), "capture.iso");
        sidecar(&fx, &iso, true);
        let mut app = opened_refused(&iso, (Answer::OnlineNeedsVid, &[K1]), "");
        assert!(app.vid_retry, "Open asks for the disc");
        let keydb = dir.path().join(keydb);
        write_keydb(&fx, &keydb, &K1);
        app.settings.keydb_path = keydb.display().to_string();
        app.start_run();
        let run = app.run.clone().expect("the rip started");
        let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !run.finished.load(Ordering::Acquire) {
            assert!(std::time::Instant::now() < until, "the rip never finished");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let said = run.lines.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert_eq!(
            *run.outcome.lock().unwrap_or_else(|e| e.into_inner()),
            crate::engine::RunOutcome::Completed,
            "{said:?}"
        );
        assert_eq!(files_under(&dir.path().join("out")).len(), 1);
    }
}

// Scanning a disc and asking for its keys can take minutes, so what a user opens must not hold
// the window: only a shell's scripted runs may wait for it. A source pin: CI has no window.
#[test]
fn the_desktop_shells_open_a_source_in_the_background() {
    for (shell, src, scripted) in [
        (
            "mac.rs",
            include_str!("mac.rs"),
            ["a.open(path)", "a.open(&src)"].as_slice(),
        ),
        (
            "windows.rs",
            include_str!("windows.rs"),
            ["a.open(path)"].as_slice(),
        ),
    ] {
        assert!(src.contains("a.open_async("), "{shell}");
        for (n, line) in src.lines().enumerate() {
            assert!(
                !line.contains("a.open(") || scripted.iter().any(|s| line.contains(s)),
                "{shell}:{}: {line}",
                n + 1
            );
        }
    }
}

// "Insert the disc" answers for the titles that raised it, and for more: fewer titles, or titles
// after a whole-disc output, may have a key that needs no Volume ID, so the sources come first.
#[test]
fn fewer_titles_than_needed_the_disc_are_asked_without_it() {
    use crate::ku_fixtures::*;
    let fx = bd_image(&[Some(K1), Some(K2)], 1);
    let dir = TempDir::new("vid-retry-fewer");
    let iso = fx.write(dir.path(), "capture.iso");
    sidecar(&fx, &iso, true);
    // Written before Open, so nothing but the ticks changes.
    write_keydb(&fx, &iso.with_file_name("keydb.cfg"), &K1);
    let mut app = opened_refused(&iso, (Answer::OnlineNeedsVid, &[K1, K2]), "");
    assert!(app.vid_retry, "Open asks for the disc");
    let second = (app.tree.arena.iter())
        .position(|n| n.type_s == "Title" && n.title_idx == 1)
        .unwrap();
    app.tree.toggle(second);
    assert_eq!(app.tree.ticked_titles(), vec![0]);
    app.start_run();
    let run = app.run.clone().expect("the rip started");
    let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !run.finished.load(Ordering::Acquire) {
        assert!(std::time::Instant::now() < until, "the rip never finished");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let said = run.lines.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert_eq!(
        *run.outcome.lock().unwrap_or_else(|e| e.into_inner()),
        crate::engine::RunOutcome::Completed,
        "{said:?}"
    );
}

// Start, and wait for the run it began to end; false when Start refused by itself.
fn run_to_end(app: &mut App) -> bool {
    app.start_run();
    if app.run.is_none() {
        return false;
    }
    let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while app.run.is_some() {
        assert!(std::time::Instant::now() < until, "the rip never finished");
        std::thread::sleep(std::time::Duration::from_millis(10));
        app.tick();
    }
    true
}

// A rip that itself ends in "no key" has its answer too: the same Start repeats it. Other
// titles, another output, a changed keydb or a changed source file are asked for.
#[test]
fn a_run_refused_for_a_missing_key_is_not_asked_again_unchanged() {
    use crate::ku_fixtures::*;
    let fx = bd_image(&[Some(K1), Some(K1)], 1);
    let dir = TempDir::new("refusal-run");
    let iso = fx.write(dir.path(), "disc.iso");
    let keydb = dir.path().join("keydb.cfg");
    // A real keydb that lists another disc only.
    write_keydb(&bd_image(&[Some(K2)], 2), &keydb, &K2);
    let mut app = opened_refused(&iso, (Answer::Keydb, &[]), "");
    let second = (app.tree.arena.iter())
        .position(|n| n.type_s == "Title" && n.title_idx == 1)
        .unwrap();
    app.tree.toggle(second);
    assert_eq!(app.tree.ticked_titles(), vec![0]);
    assert!(run_to_end(&mut app), "one title of the two");
    assert_eq!(app.result_outcome, crate::engine::RunOutcome::Failed);
    let answer = app.result_summary.clone();
    assert!(answer.starts_with("E7022"), "{answer}");
    assert!(!start_asks(&mut app), "the run's question has its answer");
    assert_eq!(app.log.last().map(|l| l.text.clone()), Some(answer));
    app.tree.toggle(second);
    assert_eq!(app.tree.ticked_titles(), vec![0, 1]);
    assert!(!start_asks(&mut app), "Open's answer stands beside it");

    app.format = "Whole disc → decrypted folder".into();
    assert!(run_to_end(&mut app), "the whole disc");
    assert_eq!(app.result_outcome, crate::engine::RunOutcome::Failed);
    assert!(!start_asks(&mut app), "the whole disc has its answer");

    // The same name, another file, then the first one again.
    let written = std::fs::metadata(&iso).unwrap().modified().unwrap();
    std::fs::write(&iso, &bd_image(&[Some(K1); 3], 1).img.image).unwrap();
    assert!(start_asks(&mut app), "the image changed");
    fx.write(dir.path(), "disc.iso");
    let file = std::fs::File::options().write(true).open(&iso).unwrap();
    file.set_modified(written).unwrap();
    drop(file);
    assert!(!start_asks(&mut app), "the image is the refused one");
    write_keydb(&fx, &keydb, &K1);
    assert!(start_asks(&mut app), "the keydb changed");
}

// A path's open runs in the background: the log says so at once, since the page does not change
// until the scan and the key lookup are done.
#[test]
fn a_background_open_of_a_file_is_announced() {
    let mut app = App::new();
    let before = app.log.len();
    app.open_async("/nonexistent/some-film.iso");
    let said: Vec<&str> = app.log[before..].iter().map(|l| l.text.as_str()).collect();
    assert!(said.iter().any(|l| l.contains("some-film.iso")), "{said:?}");
}

// Close frees the window at once, but the closed open's worker still holds the drive: the next
// open of a drive waits for it instead of failing on a busy one, then runs by itself.
#[test]
fn a_drive_opened_again_waits_for_the_closed_open_to_let_go() {
    static STARTED: Mutex<Vec<String>> = Mutex::new(Vec::new());
    static LET_GO: AtomicBool = AtomicBool::new(false);
    // Deaf to its Stop until LET_GO, as a drive in the middle of a command is.
    fn deaf(path: &str, _: &KeyConfig, _: &OpenToken, _: OpenTicks) -> Result<Scanned, String> {
        STARTED.lock().unwrap().push(path.to_owned());
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !LET_GO.load(Ordering::SeqCst) && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        Ok(probe_scan())
    }
    let started = || STARTED.lock().unwrap().clone();
    let mut app = App::new();
    app.scan = deaf;
    app.open_async("disc:///nonexistent/first");
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while started().is_empty() {
        assert!(std::time::Instant::now() < until, "the open never started");
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    app.dispatch(Cmd::Close);
    assert!(!app.opening(), "Close waited for the drive");

    app.open_async("disc:///nonexistent/second");
    assert!(app.opening.is_none(), "opened a drive still in use");
    assert!(app.pending.is_some(), "the second open was dropped");
    let waiting = crate::strings::get_or("stop.waiting_for_drive", "Waiting for the drive…");
    assert!(logged(&app, &waiting), "{:?}", app.log);
    for _ in 0..5 {
        assert!(!app.tick().contains(&Effect::StopTicking));
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert_eq!(started(), ["disc:///nonexistent/first"]);

    LET_GO.store(true, Ordering::SeqCst);
    tick_until_opened(&mut app);
    assert_eq!(
        started(),
        ["disc:///nonexistent/first", "disc:///nonexistent/second"]
    );
    assert_eq!(app.source, "disc:///nonexistent/second");
}

// The start screen's Open on macOS and Windows: the row clicked, not the first drive.
#[test]
fn the_start_screens_open_takes_the_drive_it_names() {
    static SCANNED: Mutex<Vec<String>> = Mutex::new(Vec::new());
    fn record(path: &str, _: &KeyConfig, _: &OpenToken, _: OpenTicks) -> Result<Scanned, String> {
        SCANNED.lock().unwrap().push(path.to_owned());
        Ok(probe_scan())
    }
    let mut app = App::new();
    app.scan = record;
    app.home_drives = identical_drives();
    assert!(app.open_home_drive(9).is_empty(), "no such row");
    assert!(!app.opening());

    let fx = app.open_home_drive(1);
    assert!(fx.contains(&Effect::StartTicking), "{fx:?}");
    assert!(app.opening());
    let shown = crate::strings::sanitize_display(&identical_drives()[1].display);
    assert!(logged(&app, &shown), "{:?}", app.log);
    tick_until_opened(&mut app);
    assert_eq!(*SCANNED.lock().unwrap(), ["disc://dev1"]);
    assert_eq!(app.source, "disc://dev1");
}

// A raw copy of the disc is written as it is and needs no keys: a "no key" for the whole disc
// does not stand in its way.
#[test]
fn a_raw_copy_starts_after_a_refusal_for_a_missing_key() {
    const DRIVE: &str = "disc:///nonexistent/raw-copy";
    let out = tempfile::tempdir().unwrap();
    let mut app = App::new();
    app.output_dir = out.path().display().to_string();
    app.settings.raw = false;
    let mut sc = probe_scan();
    sc.refusal = Some(crate::engine::KeyRefusal {
        code: 7022,
        text: "E7022 no key for this disc".into(),
        titles: vec![0],
        whole: true,
        source: crate::engine::source_state(DRIVE),
        may_pass: false,
        asked: crate::engine::KeySnapshot::of(&KeyConfig::from_settings(&app.settings)),
    });
    app.apply_scan(DRIVE, Ok(sc), false);
    app.format = "Whole disc → ISO image".into();
    assert_eq!(app.effective_format(), "Whole disc → ISO image");
    assert!(!start_asks(&mut app), "a decrypted image needs the key");
    app.settings.raw = true;
    assert!(start_asks(&mut app), "a raw image does not");
}

fn optical_drive(name: &str) -> crate::engine::OpticalDrive {
    crate::engine::OpticalDrive {
        device: name.into(),
        display: format!("{name}  HL-DT-ST BD"),
        list_line: format!("{name}  HL-DT-ST BD"),
        legacy_label: "HL-DT-ST BD".into(),
    }
}

#[test]
fn open_disc_names_one_drive_autodetects_several_and_stops_on_none() {
    let (k, _, url) = disc_open_plan(&[]);
    assert_eq!((k, url), (LogKind::Notice, None));
    let (k, line, url) = disc_open_plan(&[optical_drive("/dev/sr0")]);
    assert_eq!(
        (k, url.as_deref()),
        (LogKind::Detail, Some("disc:///dev/sr0"))
    );
    assert!(line.contains("/dev/sr0"), "{line}");
    let (_, line, url) = disc_open_plan(&[optical_drive("/dev/sr0"), optical_drive("/dev/sr1")]);
    assert_eq!(url.as_deref(), Some("disc://"));
    assert!(line.contains("/dev/sr1"), "{line}");
}

// A drive that is spinning up answers the listing late: Open Disc returns at once, a second
// click meanwhile is ignored, and the tick opens what was found.
#[test]
fn open_disc_lists_the_drives_off_the_ui_thread() {
    static ANSWER: AtomicBool = AtomicBool::new(false);
    static LISTED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    fn slow() -> Vec<crate::engine::OpticalDrive> {
        LISTED.fetch_add(1, Ordering::SeqCst);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !ANSWER.load(Ordering::SeqCst) && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        vec![optical_drive("/nonexistent/sr0")]
    }
    let mut app = App::new();
    (app.scan, app.drives_fn) = (drive_busy, slow);
    let fx = app.open_disc();
    assert!(fx.contains(&Effect::StartTicking), "{fx:?}");
    assert!(app.opening(), "the listing was waited for");
    assert!(app.blocked(&Cmd::Open));
    assert!(app.open_disc().is_empty(), "a second click listed again");
    assert!(!app.tick().contains(&Effect::StopTicking));

    ANSWER.store(true, Ordering::SeqCst);
    tick_until_opened(&mut app);
    assert_eq!(LISTED.load(Ordering::SeqCst), 1);
    let (_, found, _) = disc_open_plan(&[optical_drive("/nonexistent/sr0")]);
    let said: Vec<&str> = app.log.iter().map(|l| l.text.as_str()).collect();
    let at = |line: &str| said.iter().position(|l| *l == line);
    assert!(at(&found).is_some(), "{said:?}");
    assert!(at(&found) < at("drive busy"), "{said:?}");
}

#[test]
fn open_disc_without_a_drive_or_with_a_failed_listing_says_so() {
    let failed = crate::strings::get_or(
        "gui.log.drive_scan_failed",
        "Could not list the optical drives (internal error).",
    );
    let none = disc_open_plan(&[]).1;
    type Drives = fn() -> Vec<crate::engine::OpticalDrive>;
    let dies: Drives = || panic!("the listing died");
    for (list, want) in [(Vec::new as Drives, none), (dies, failed)] {
        let mut app = App::new();
        app.drives_fn = list;
        app.open_disc();
        tick_until_opened(&mut app);
        let last = app.log.last().unwrap();
        assert_eq!((last.kind, &last.text), (LogKind::Notice, &want));
        assert!(app.source.is_empty());
    }
}

// Close and Quit do not wait for the drives, and the list that comes in the end opens nothing.
#[test]
fn closing_or_quitting_while_the_drives_are_listed_opens_nothing() {
    static SCANS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    static ANSWERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    static GATE: Mutex<()> = Mutex::new(());
    fn gated() -> Vec<crate::engine::OpticalDrive> {
        drop(GATE.lock().unwrap_or_else(|e| e.into_inner()));
        ANSWERS.fetch_add(1, Ordering::SeqCst);
        vec![optical_drive("/nonexistent/sr0")]
    }
    fn count(_: &str, _: &KeyConfig, _: &OpenToken, _: OpenTicks) -> Result<Scanned, String> {
        SCANS.fetch_add(1, Ordering::SeqCst);
        Err("scanned".into())
    }
    for (n, cmd) in [Cmd::Close, Cmd::QuitRequested].into_iter().enumerate() {
        let mut app = App::new();
        (app.scan, app.drives_fn) = (count, gated);
        let held = GATE.lock().unwrap();
        app.open_disc();
        // A launch probe that ends meanwhile waits to see whether the open wants its disc.
        let probe = in_flight_probe(&mut app);
        finish_probe(&probe, Ok(probe_scan()));
        app.tick();
        assert!(app.source.is_empty() && app.probe.is_some());
        let quits = cmd == Cmd::QuitRequested;
        assert_eq!(app.dispatch(cmd).contains(&Effect::Quit), quits);
        assert!(!app.opening(), "still waiting for the drives");
        drop(held);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while ANSWERS.load(Ordering::SeqCst) == n {
            assert!(std::time::Instant::now() < until, "never listed");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        app.tick();
        assert!(!app.opening(), "the closed open began");
    }
    assert_eq!(SCANS.load(Ordering::SeqCst), 0);
}

#[test]
fn a_drop_opens_folders_and_source_files_and_names_what_it_cannot_open() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("BDMV")).unwrap();
    let folder = root.path().to_str().unwrap();
    for ok in [
        folder,
        "/m/Movie.iso",
        "/m/Movie.ISO",
        "/m/a.MkV",
        "/m/b.m2ts",
    ] {
        assert_eq!(resolve_dropped(ok).as_deref(), Ok(ok));
    }
    // A folder that is no disc tree has its own Notice.
    let inside = root.path().join("BDMV").join("STREAM");
    std::fs::create_dir(&inside).unwrap();
    assert_eq!(
        resolve_dropped(inside.to_str().unwrap()),
        Err(not_disc_folder_notice())
    );
    for bad in ["/m/notes.txt", "/m/noext", "/m/a.iso.part"] {
        let mut app = App::new();
        let fx = app.open_dropped(bad);
        assert!(fx.contains(&Effect::StartTicking), "{fx:?}");
        tick_until_opened(&mut app);
        let last = app.log.last().unwrap();
        let want = crate::strings::fmt("gui.log.not_supported", &[("p", bad)]);
        assert_eq!((last.kind, &last.text), (LogKind::Notice, &want));
    }
}

// Listing the drives sends each a command, and asking whether a dropped path is a folder waits
// for its share: neither may hold the window. A source pin: CI has no window.
#[test]
fn no_shell_waits_for_a_drive_or_a_share_on_its_ui_thread() {
    let mac = include_str!("mac.rs").replace("\r\n", "\n");
    let win = include_str!("windows.rs").replace("\r\n", "\n");
    let linux = include_str!("linux.rs").replace("\r\n", "\n");
    for (shell, src) in [("mac.rs", &mac), ("windows.rs", &win), ("linux.rs", &linux)] {
        assert!(!src.contains(".disc_source("), "{shell} lists the drives");
    }
    let body = |src: &str, from: &str, to: &str| {
        let at = src.find(from).expect("the drop handler");
        let end = src[at..].find(to).expect("its end");
        src[at..at + end].to_string()
    };
    for (shell, handler) in [
        (
            "mac.rs",
            body(&mac, "fn perform(&self, sender", "fn dropped_paths("),
        ),
        ("windows.rs", body(&win, ".wm_drop_files(", ".wm_close(")),
    ] {
        assert!(!handler.contains("is_dir()"), "{shell}: {handler}");
    }
}

// Help ▸ Show Log File commits an open Settings form first, like the button in Settings: a Log
// detail just picked there counts. A source pin: the menu needs a window.
#[test]
fn the_windows_menu_shows_the_log_file_the_way_settings_does() {
    let win = include_str!("windows.rs").replace("\r\n", "\n");
    let at = win.find("fn events(&self)").expect("the event wiring");
    let end = win[at..].find("(IDM_COPY,").expect("the Edit menu");
    let menu = &win[at..at + end];
    assert!(
        menu.contains("IDM_SHOW_LOG_FILE => me.show_log_file()"),
        "{menu}"
    );
}

// Show Log File: an App whose log file is `path`, at `level` detail.
fn app_logging_to(path: &std::path::Path, level: &str) -> App {
    let mut app = App::new();
    app.save_fn = |_| Ok(());
    app.log_file = path.to_path_buf();
    app.settings.log_level = level.into();
    app
}

#[test]
fn show_log_file_reveals_it_and_says_when_nothing_new_is_written() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log.txt");
    std::fs::write(&log, "x").unwrap();
    let reveal = Effect::Reveal(log.display().to_string());
    for (level, notices) in [("Debug", 0), ("Verbose", 0), ("Normal", 1), ("Quiet", 1)] {
        let mut app = app_logging_to(&log, level);
        let lines = app.log.len();
        let fx = app.dispatch(Cmd::ShowLogFile);
        assert!(fx.contains(&reveal), "{level}: {fx:?}");
        assert_eq!(app.log.len() - lines, notices, "{level}");
    }
    assert!(!blocked_while_running(&Cmd::ShowLogFile));
}

#[test]
fn show_log_file_without_one_offers_debug_or_says_it_could_not_be_made() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log.txt");
    let mut app = app_logging_to(&log, "Normal");
    assert_eq!(app.dispatch(Cmd::ShowLogFile), [Effect::OfferDebugLog]);

    let mut app = app_logging_to(&log, "Debug");
    assert_eq!(app.dispatch(Cmd::ShowLogFile), [Effect::Redraw]);
    let said = app.log.last().unwrap().text.clone();
    assert!(said.contains(&log.display().to_string()), "{said}");
}

// The open Settings form is what the next commit is read from: it must hold Debug too.
#[test]
fn turning_debug_on_saves_it_and_an_open_settings_form_keeps_it() {
    static SAVED: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_logging_to(&dir.path().join("log.txt"), "Normal");
    app.save_fn = |s| {
        *SAVED.lock().unwrap() = s.log_level.clone();
        Ok(())
    };
    opened_form(&mut app);
    app.enable_debug_log();
    settle_workers(&mut app);
    assert_eq!(*SAVED.lock().unwrap(), "Debug");
    let form = app.settings_form().clone();
    assert_eq!(form.log_level, "Debug");
    app.dispatch(Cmd::CommitSettings(Box::new(form)));
    settle_workers(&mut app);
    assert_eq!(app.settings.log_level, "Debug");
}
