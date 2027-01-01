//! A resume muxes every episode of a saved TV image, and a mux it cannot key keeps the capture.
use super::*;

struct Job {
    _temp: tempfile::TempDir,
    dir: PathBuf,
    iso: PathBuf,
    cfg: Arc<RwLock<Config>>,
}

impl Job {
    // A captured two-title image saved with `episodes` planned episode outputs, its keydb
    // holding `key` for the disc (none: no keydb). Each title has an English and a German track.
    fn new(episodes: usize, key: Option<[u8; 16]>) -> Self {
        let temp = tempfile::tempdir().unwrap();
        // SAFETY: each caller holds env_guard for this fixture's lifetime.
        unsafe { std::env::set_var("AUTORIP_DIR", temp.path()) };
        let dir = temp.path().join("staging").join("Show");
        std::fs::create_dir_all(&dir).unwrap();
        let k1 = crate::ku_fixture::K1;
        let langs = crate::ku_fixtures::ENG_DEU;
        let fx = crate::ku_fixtures::bd_image_langs(&[Some(k1), Some(k1)], 1, &langs);
        let iso = fx.write(&dir, "Show.iso");
        crate::ku_fixtures::sidecar(&fx, &iso, true);
        let map = freemkv_engine::mapfile_path_for(&iso);
        let (scanned, _) =
            freemkv_engine::scan_image(&freemkv_engine::ImageSource::Iso(iso.clone())).unwrap();
        let keydb = temp.path().join("keydb.cfg");
        if let Some(key) = key {
            let hash = libfreemkv::hex::strip_hex_prefix(&fx.disc.aacs.as_ref().unwrap().disc_hash);
            let hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
            std::fs::write(&keydb, format!("0x{hash} = ISO | U | 1-0x{hex}\n")).unwrap();
        }
        let mut saved = staging::DiscState::new(staging::StagingState::Ripped);
        saved.output_format = Some("mkv".into());
        saved.media_type = if episodes > 1 {
            MediaKind::Tv
        } else {
            MediaKind::Movie
        };
        saved.disc_name = "Show".into();
        saved.title = "Show".into();
        saved.iso_path = iso.to_string_lossy().into_owned();
        saved.mapfile_path = map.to_string_lossy().into_owned();
        saved.max_retries = 2;
        if episodes > 1 {
            saved.season = Some(1);
        }
        saved.outputs = (0..episodes)
            .map(|i| staging::Output {
                filename: if episodes > 1 {
                    format!("Show - S01E{:02}.mkv", i + 1)
                } else {
                    "Show.mkv".into()
                },
                title_index: i,
                title_identity: Some(crate::title_identity::TitleIdentity::of(&scanned.titles[i])),
                episode: (episodes > 1).then_some(i as u16 + 1),
                episode_name: format!("Episode {}", i + 1),
                moved: false,
            })
            .collect();
        staging::try_write_state(&dir, &saved).unwrap();
        let cfg = Arc::new(RwLock::new(Config {
            output_format: "mkv".into(),
            staging_dir: dir.parent().unwrap().to_string_lossy().into_owned(),
            keydb_path: Some(keydb.to_string_lossy().into_owned()),
            keep_iso: true,
            ..Default::default()
        }));
        Self {
            _temp: temp,
            dir,
            iso,
            cfg,
        }
    }

    fn run(&self) -> MuxHandoffOutcome {
        let marker = staging::read_state(&self.dir).unwrap().to_ripped_marker();
        super::super::test_trace::traced(|| remux_from_ripped_marker(&self.cfg, &self.dir, &marker))
            .0
    }

    fn muxed(&self) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = std::fs::read_dir(&self.dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "mkv"))
            .collect();
        out.sort();
        out
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        super::super::STATE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove("_mux");
        crate::server::muxer::MUX_ERRORS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(self.dir.to_str().unwrap());
    }
}

fn guards() -> (
    crate::server::log::EnvGuard,
    std::sync::MutexGuard<'static, ()>,
) {
    let env = crate::server::log::env_guard();
    let state = crate::server::mover::TEST_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    (env, state)
}

#[test]
fn a_saved_tv_image_muxes_every_planned_episode() {
    let _g = guards();
    let job = Job::new(2, Some(crate::ku_fixture::K1));
    let outcome = job.run();
    assert!(outcome.success, "{:?}", outcome.failure_reason);
    let muxed = job.muxed();
    assert_eq!(muxed.len(), 2, "{muxed:?}");
    for mkv in &muxed {
        assert!(
            std::fs::metadata(mkv).unwrap().len() > 0,
            "{}",
            mkv.display()
        );
    }
    let saved = staging::read_state(&job.dir).unwrap();
    assert_eq!(saved.outputs.len(), 2);
    assert!(job.iso.exists(), "keep_iso retains the image");
}

// The default output audio in force at the resume marks every output: the primary, muxed by
// the resume itself, and the episodes its loop muxes after it.
#[test]
fn the_default_audio_language_reaches_every_resumed_output() {
    let _g = guards();
    let job = Job::new(2, Some(crate::ku_fixture::K1));
    job.cfg.write().unwrap().default_audio_language = "de".into();
    let outcome = job.run();
    assert!(outcome.success, "{:?}", outcome.failure_reason);
    let muxed = job.muxed();
    assert_eq!(muxed.len(), 2, "{muxed:?}");
    for mkv in &muxed {
        assert_eq!(
            crate::ku_fixtures::audio_tracks(mkv),
            crate::ku_fixtures::german_default(),
            "{}",
            mkv.display()
        );
    }
}

#[test]
fn a_saved_movie_image_muxes_its_one_output() {
    let _g = guards();
    let job = Job::new(1, Some(crate::ku_fixture::K1));
    let outcome = job.run();
    assert!(outcome.success, "{:?}", outcome.failure_reason);
    assert_eq!(job.muxed().len(), 1);
}

// Keep ISO off: the finished resume frees the disc-sized image, whatever the plan's length.
#[test]
fn a_finished_resume_without_keep_iso_prunes_the_image() {
    let _g = guards();
    for episodes in [1, 2] {
        let job = Job::new(episodes, Some(crate::ku_fixture::K1));
        job.cfg.write().unwrap().keep_iso = false;
        let outcome = job.run();
        assert!(outcome.success, "{:?}", outcome.failure_reason);
        assert_eq!(job.muxed().len(), episodes);
        assert!(!job.iso.exists());
        assert!(!freemkv_engine::mapfile_path_for(&job.iso).exists());
    }
}

// Presses Stop as the `nth` mux of a run begins, on the run's own thread.
struct StopAtMux {
    device: &'static str,
    nth: usize,
    begun: std::sync::atomic::AtomicUsize,
    // Output bytes that mux has written by then.
    written: Option<PathBuf>,
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for StopAtMux {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        struct Begins(bool);
        impl tracing::field::Visit for Begins {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0 |= field.name() == "message" && format!("{value:?}") == "begin";
            }
        }
        let mut begins = Begins(false);
        event.record(&mut begins);
        if event.metadata().target() == "autorip::mux"
            && begins.0
            && self.begun.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1 == self.nth
        {
            if let Some(output) = &self.written {
                std::fs::write(output, b"a partial output").unwrap();
            }
            super::super::device_halt(self.device)
                .expect("a running mux can be stopped")
                .cancel();
        }
    }
}

// A Stop during the second episode is not a dropped episode: nothing is handed off, the image
// stays although Keep ISO is off, and the next resume makes both.
#[test]
fn a_resume_stopped_during_its_second_episode_hands_nothing_off() {
    use tracing_subscriber::layer::SubscriberExt as _;
    let _g = guards();
    let job = Job::new(2, Some(crate::ku_fixture::K1));
    job.cfg.write().unwrap().keep_iso = false;
    let marker = staging::read_state(&job.dir).unwrap().to_ripped_marker();
    let stop = StopAtMux {
        device: "_mux",
        nth: 2,
        begun: Default::default(),
        written: None,
    };
    // A second live dispatcher, for the reason `traced` keeps one.
    let _second = tracing::Dispatch::new(tracing_subscriber::registry());
    let stopped =
        tracing::subscriber::with_default(tracing_subscriber::registry().with(stop), || {
            remux_from_ripped_marker(&job.cfg, &job.dir, &marker)
        });
    assert!(!stopped.success);
    let first = job.dir.join("Show - S01E01.mkv");
    assert_eq!(
        job.muxed(),
        [first],
        "the stopped episode leaves no partial"
    );
    let saved = staging::read_state(&job.dir).unwrap();
    assert_eq!(saved.state, staging::StagingState::Ripped);
    assert_eq!(saved.outputs.len(), 2, "both stay planned");
    assert!(job.iso.exists());
    assert!(freemkv_engine::mapfile_path_for(&job.iso).exists());

    let outcome = job.run();
    assert!(outcome.success, "{:?}", outcome.failure_reason);
    assert_eq!(job.muxed().len(), 2);
}

#[test]
fn a_saved_image_with_no_key_keeps_the_capture_for_a_later_mux() {
    let _g = guards();
    for key in [None, Some(crate::ku_fixtures::K2)] {
        let job = Job::new(2, key);
        let before = std::fs::read(&job.iso).unwrap();
        let outcome = job.run();
        assert!(!outcome.success, "key {key:?}");
        assert_eq!(std::fs::read(&job.iso).unwrap(), before);
    }
}

// An episode that could not be made holds the whole job, its image kept although Keep ISO is
// off; once the operator accepts that, the rest deliver and the image goes.
#[test]
fn an_episode_that_cannot_be_written_holds_the_job_until_the_loss_is_accepted() {
    let _g = guards();
    let job = Job::new(2, Some(crate::ku_fixture::K1));
    {
        let mut cfg = job.cfg.write().unwrap();
        cfg.keep_iso = false;
        cfg.abort_on_lost_secs = 100_000;
    }
    std::fs::create_dir(job.dir.join("Show - S01E02.mkv")).unwrap();
    let outcome = job.run();
    assert!(!outcome.success);
    let reason = outcome.failure_reason.unwrap_or_default();
    assert!(reason.contains("Not made: Show - S01E02.mkv"), "{reason}");
    let held = staging::read_state(&job.dir).unwrap();
    assert_eq!(held.state, staging::StagingState::AbortedLoss);
    assert_eq!(held.outputs.len(), 2, "both stay planned");
    assert!(job.iso.exists() && freemkv_engine::mapfile_path_for(&job.iso).exists());

    staging::mutate_state_if_present(&job.dir, |s| {
        s.state = staging::StagingState::Ripped;
        s.accept_loss = true;
    });
    let outcome = job.run();
    assert!(outcome.success, "{:?}", outcome.failure_reason);
    let saved = staging::read_state(&job.dir).unwrap();
    assert_eq!(saved.outputs.len(), 1, "{:?}", saved.outputs);
    assert_eq!(saved.outputs[0].filename, "Show - S01E01.mkv");
    assert!(!job.iso.exists());
}

// Packs no key opened are blank in the image: the mux made from it says so, and the disc is
// not a clean rip though every sector was read.
#[test]
fn blank_packs_of_the_image_show_on_the_finished_job() {
    let _g = guards();
    let job = Job::new(1, Some(crate::ku_fixture::K1));
    let map = freemkv_engine::mapfile_path_for(&job.iso);
    let text = std::fs::read_to_string(&map).unwrap();
    std::fs::write(&map, format!("# freemkv-blanked: 2\n{text}")).unwrap();
    let outcome = job.run();
    assert!(outcome.success, "{:?}", outcome.failure_reason);
    assert!(
        outcome.notice.contains("2 encrypted packs"),
        "{}",
        outcome.notice
    );
    assert_eq!(outcome.errors, 6);
}

#[test]
fn a_primary_output_that_cannot_be_written_fails_and_keeps_the_capture() {
    let _g = guards();
    let job = Job::new(1, Some(crate::ku_fixture::K1));
    std::fs::create_dir(job.dir.join("Show.mkv")).unwrap();
    let before = std::fs::read(&job.iso).unwrap();
    let outcome = job.run();
    assert!(!outcome.success);
    assert!(outcome.failure_reason.is_some());
    assert_eq!(std::fs::read(&job.iso).unwrap(), before);
}

fn remux_cold(job: &Job, device: &str) {
    let map = freemkv_engine::mapfile_path_for(&job.iso);
    super::super::test_trace::traced(|| {
        resume_remux_within(
            &job.cfg,
            device,
            ResumeClass::Remux {
                iso_path: job.iso.clone(),
                mapfile_path: map,
                display_name: "Show".into(),
                title_confident: None,
            },
            std::time::Duration::ZERO,
            || (),
        )
    });
}

#[test]
fn a_cold_resume_holds_a_job_whose_state_cannot_be_read() {
    let _g = guards();
    let job = Job::new(1, Some(crate::ku_fixture::K1));
    let state = job.dir.join("state.json");
    std::fs::write(&state, b"{ not json").unwrap();
    let before = std::fs::read(&job.iso).unwrap();
    let device = "cold-resume-unreadable";
    remux_cold(&job, device);
    assert_eq!(std::fs::read(&state).unwrap(), b"{ not json");
    assert_eq!(std::fs::read(&job.iso).unwrap(), before);
    assert!(job.muxed().is_empty());
    super::super::STATE.lock().unwrap().remove(device);
}

#[test]
fn a_cold_resume_of_a_legacy_job_with_no_state_never_loses_the_image() {
    let _g = guards();
    let job = Job::new(1, Some(crate::ku_fixture::K1));
    std::fs::remove_file(job.dir.join("state.json")).unwrap();
    let device = "cold-resume-legacy";
    remux_cold(&job, device);
    assert!(job.iso.exists());
    assert!(freemkv_engine::mapfile_path_for(&job.iso).exists());
    super::super::STATE.lock().unwrap().remove(device);
}

#[test]
fn a_resume_stopped_before_its_mux_keeps_the_capture() {
    let _g = guards();
    let job = Job::new(2, Some(crate::ku_fixture::K1));
    let device = "resume-stopped-device";
    let halt = libfreemkv::Halt::new();
    halt.cancel();
    super::super::register_halt(device, halt);
    let before = std::fs::read(&job.iso).unwrap();
    remux_cold(&job, device);
    super::super::unregister_halt(device);
    assert!(job.muxed().is_empty());
    assert_eq!(std::fs::read(&job.iso).unwrap(), before);
    super::super::STATE.lock().unwrap().remove(device);
}

#[test]
fn a_resume_stopped_while_another_owner_holds_the_job_gives_up_quietly() {
    let _g = guards();
    let job = Job::new(1, Some(crate::ku_fixture::K1));
    let device = "resume-lease-stopped";
    let lease = staging::job_lease(&job.dir);
    let _owner = lease.lock().unwrap();
    let halt = libfreemkv::Halt::new();
    halt.cancel();
    super::super::register_halt(device, halt);
    super::super::test_trace::traced(|| {
        resume_remux_within(
            &job.cfg,
            device,
            ResumeClass::Remux {
                iso_path: job.iso.clone(),
                mapfile_path: freemkv_engine::mapfile_path_for(&job.iso),
                display_name: "Show".into(),
                title_confident: Some(true),
            },
            std::time::Duration::from_secs(5),
            || (),
        )
    });
    super::super::unregister_halt(device);
    let row = super::super::STATE.lock().unwrap().remove(device).unwrap();
    assert_eq!(row.status, "idle");
    assert!(job.muxed().is_empty());
}

#[test]
fn a_saved_plan_naming_an_output_outside_staging_is_refused() {
    let _g = guards();
    let job = Job::new(1, Some(crate::ku_fixture::K1));
    staging::mutate_state_if_present(&job.dir, |s| s.outputs[0].filename = "../Escape.mkv".into());
    let device = "resume-escaping-output";
    remux_cold(&job, device);
    let row = super::super::STATE.lock().unwrap().remove(device).unwrap();
    assert_eq!(row.status, "error");
    assert!(
        row.last_error.contains("outside its staging folder"),
        "{}",
        row.last_error
    );
    assert!(!job.dir.parent().unwrap().join("Escape.mkv").exists());
}

#[test]
fn an_accepted_loss_is_delivered_and_the_override_spent() {
    let _g = guards();
    let job = Job::new(1, Some(crate::ku_fixture::K1));
    staging::write_accept_loss_marker(&job.dir);
    assert!(staging::accept_loss_requested(&job.dir));
    let outcome = job.run();
    assert!(outcome.success, "{:?}", outcome.failure_reason);
    assert!(!staging::accept_loss_requested(&job.dir));
    assert_eq!(job.muxed().len(), 1);
}

// Whether a Stop token is still registered for the mux queue; clears it for the next test.
fn mux_token_left() -> bool {
    let left = super::super::device_halt("_mux").is_some();
    super::super::unregister_halt("_mux");
    left
}

// A hand-off a Stop ended: no failure, no output, the capture still queued for a mux.
fn assert_stopped(job: &Job, outcome: &MuxHandoffOutcome) {
    assert!(!outcome.success);
    assert_eq!(outcome.failure_reason, None, "a Stop is not a failure");
    assert!(!outcome.failure_retryable && !outcome.failure_finalize);
    assert!(job.muxed().is_empty(), "{:?}", job.muxed());
    let saved = staging::read_state(&job.dir).unwrap();
    assert_eq!(saved.state, staging::StagingState::Ripped);
    assert!(!saved.needs_disc);
    assert!(job.iso.exists());
}

// The image scan takes the Stop: one that landed before it ends the item there, so an image
// that would not even scan is not reported as damaged.
#[test]
fn a_stop_before_the_image_scan_ends_the_hand_off_there() {
    let _g = guards();
    let job = Job::new(1, Some(crate::ku_fixture::K1));
    let len = std::fs::metadata(&job.iso).unwrap().len() as usize;
    std::fs::write(&job.iso, vec![0u8; len]).unwrap();
    let halt = libfreemkv::Halt::new();
    halt.cancel();
    super::super::register_halt("_mux", halt);
    let outcome = job.run();
    let left = mux_token_left();
    assert_stopped(&job, &outcome);
    assert!(!left, "the Stop token outlived its item");
}

// The token is there from the start of a hand-off, while it still waits for its job.
#[test]
fn a_stop_reaches_a_hand_off_that_waits_for_its_job() {
    use std::time::{Duration, Instant};
    let _g = guards();
    let job = Job::new(1, Some(crate::ku_fixture::K1));
    LEASE_WAITERS.lock().unwrap().remove("_mux");
    let (held_tx, held) = std::sync::mpsc::channel();
    let dir = job.dir.clone();
    let owner = std::thread::spawn(move || {
        let lease = staging::job_lease(&dir);
        let _owner = lease.lock().unwrap();
        held_tx.send(()).unwrap();
        let give_up = Instant::now() + Duration::from_secs(20);
        while !LEASE_WAITERS.lock().unwrap().contains("_mux") && Instant::now() < give_up {
            std::thread::sleep(Duration::from_millis(5));
        }
        let token = super::super::device_halt("_mux");
        if let Some(halt) = &token {
            halt.cancel();
        }
        token.is_some()
    });
    held.recv().unwrap();
    let outcome = job.run();
    let stoppable = owner.join().unwrap();
    LEASE_WAITERS.lock().unwrap().remove("_mux");
    let left = mux_token_left();
    assert!(stoppable, "a waiting hand-off has no Stop token");
    assert_stopped(&job, &outcome);
    assert!(!left, "the Stop token outlived its item");
}

// What a stopped mux had written goes with it: the next mux starts the file over.
#[test]
fn a_mux_stopped_midway_leaves_no_output() {
    use tracing_subscriber::layer::SubscriberExt as _;
    let _g = guards();
    let job = Job::new(1, Some(crate::ku_fixture::K1));
    let marker = staging::read_state(&job.dir).unwrap().to_ripped_marker();
    let stop = StopAtMux {
        device: "_mux",
        nth: 1,
        begun: Default::default(),
        written: Some(job.dir.join("Show.mkv")),
    };
    // A second live dispatcher, for the reason `traced` keeps one.
    let _second = tracing::Dispatch::new(tracing_subscriber::registry());
    let outcome =
        tracing::subscriber::with_default(tracing_subscriber::registry().with(stop), || {
            remux_from_ripped_marker(&job.cfg, &job.dir, &marker)
        });
    let left = mux_token_left();
    assert_stopped(&job, &outcome);
    assert!(!left, "the Stop token outlived its item");
}

// The staged image's scan: a Stop is `Halted`, whatever the image; without one it scans.
#[test]
fn the_staged_scan_answers_a_stop_as_a_stop() {
    let _g = guards();
    let job = Job::new(1, Some(crate::ku_fixture::K1));
    let halt = libfreemkv::Halt::new();
    let scan = |iso: &Path| crate::server::keysource::scan_staged(iso, &halt);
    assert_eq!(scan(&job.iso).unwrap().titles.len(), 2);
    let gone = job.dir.join("gone.iso");
    assert!(!matches!(scan(&gone), Err(libfreemkv::Error::Halted)));
    halt.cancel();
    for iso in [&job.iso, &gone] {
        assert!(matches!(scan(iso), Err(libfreemkv::Error::Halted)));
    }
}
