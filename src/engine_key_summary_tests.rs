use super::key_summary;

pub(super) fn disc(encrypted: bool) -> libfreemkv::Disc {
    libfreemkv::Disc {
        volume_id: "T".into(),
        meta_title: None,
        format: libfreemkv::DiscFormat::BluRay,
        capacity_sectors: 1,
        capacity_bytes: 2048,
        layers: 1,
        titles: vec![],
        region: libfreemkv::disc::DiscRegion::Free,
        aacs: None,
        css: None,
        encrypted,
        aacs_error: None,
        css_error: None,
        layer_map: None,
        content_format: libfreemkv::ContentFormat::BdTs,
    }
}

// A scanned disc's AACS state: it carries no key (KU-X2).
pub(super) fn aacs() -> libfreemkv::AacsState {
    libfreemkv::test_util::aacs_state().build()
}

#[test]
fn unencrypted_disc_is_named_so() {
    assert_eq!(key_summary(&disc(false), None), "unencrypted");
}

#[test]
fn css_dvd_is_named_so() {
    let mut d = disc(true);
    d.css = Some(libfreemkv::css::CssState {
        title_key: [0u8; 5],
        crack_span: None,
    });
    assert_eq!(key_summary(&d, None), "CSS (DVD)");
}

/// The regression that started this: `ExternalUk` + empty `unit_keys` is the
/// pre-resolution placeholder. With no resolved set it must never read as unlocked,
/// and must never name a source.
#[test]
fn placeholder_origin_with_no_keys_reads_as_locked() {
    let mut d = disc(true);
    d.aacs = Some(aacs());
    let s = key_summary(&d, None);
    assert_eq!(s, "locked — no key yet");
    assert!(!s.contains("online") && !s.contains("keydb"));
}

/// KU §11.6: the key state "comes from the resolved set". Keys banked on the disc
/// (a resume-injected unit key, a VUK) never read as unlocked without one.
#[test]
fn banked_keys_never_unlock_without_a_set() {
    let mut d = disc(true);
    d.aacs = Some(aacs());
    assert_eq!(key_summary(&d, None), "locked — no key yet");
    let none = libfreemkv::keys::KeyRing::none();
    assert_eq!(key_summary(&d, Some(&none)), "locked — no key yet");
}

// The engine's error_code, which the per-title log lines go by, must parse the digit run, not
// the whole Display string. Regression: trim_start_matches('E').parse() returned 0 for every
// error that carries data after the code (E7022's disc hash, etc).
#[test]
fn error_code_parses_codes_that_carry_data() {
    let code = |s: &str| freemkv_engine::error_code(&std::io::Error::other(s.to_string()));
    let c = |s: &str| code(s).unwrap_or(0);
    // Bare form (already worked).
    assert_eq!(c("E9048"), 9048);
    // Data-carrying forms — all of these used to yield 0.
    assert_eq!(c("E7022: 8f3a1c0d"), 7022);
    assert_eq!(c("E8005: /path/to/keydb.cfg"), 8005);
    assert_eq!(c("E6000: 12345 0x02"), 6000);
    assert_eq!(c("E6014: 0x1100"), 6014);
    // Same range as the libs: u16 boundary kept, wider is no code (not saturated).
    assert_eq!(c("E65535"), 65535);
    assert_eq!(c("E65536"), 0);
    assert_eq!(c("E99999: x"), 0);
    // Not a library code.
    assert_eq!(c("No drive found"), 0);
    assert_eq!(c("E"), 0);
    assert_eq!(c("Eabc"), 0);
}

#[test]
fn recovery_job_carries_the_picked_titles() {
    let j = super::recovery_job("/dev/sr0", "/x/a.iso", &[2, 0]);
    assert!(matches!(j.selection, freemkv_engine::Selection::Titles(ref t) if t == &[2, 0]));
}

#[test]
fn removing_the_staging_iso_removes_its_sidecars() {
    let dir = std::env::temp_dir().join(format!("fmkv-stg-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let iso = dir.join("L.iso");
    let d = disc(false);
    let map = d.mapfile_for(&iso);
    std::fs::write(&iso, b"x").unwrap();
    std::fs::write(&map, b"m").unwrap();
    let undo = dir.join("L.iso.names-undo");
    std::fs::write(&undo, b"u").unwrap();
    super::remove_staging_iso(iso.to_str().unwrap());
    assert!(!iso.exists() && !map.exists());
    assert!(!undo.exists(), "the undo of its name change goes too");
    let _ = std::fs::remove_dir_all(&dir);
}

// All three key_source values must produce distinct key sources.
// Regression: key_url was derived only from "is the URL non-empty", so
// "Local keydb only" leaked disc ciphertext to the configured key service.
#[test]
fn key_source_setting_controls_whether_the_online_service_is_used() {
    let cfg = |src: &str| {
        super::KeyConfig::from_settings(&crate::settings::Settings {
            key_source: src.into(),
            keydb_path: "/tmp/keydb.cfg".into(),
            keyserver_url: "https://keys.example/decode".into(),
            keyserver_token: "t".into(),
            ..Default::default()
        })
    };

    // A drive's host certificates follow the setting too.
    for (setting, want) in [
        ("Local keydb only", vec!["keydb"]),
        ("keydb, then online", vec!["keydb", "online"]),
        ("Online key service only", vec!["online"]),
    ] {
        let certs = crate::rip_keys::labels(&super::cert_sources(&cfg(setting)));
        assert_eq!(certs, want, "{setting}");
        let keys = crate::rip_keys::labels(&super::key_sources(&cfg(setting))());
        assert_eq!(keys, want, "{setting}");
    }

    let local = super::key_params(&cfg("Local keydb only"));
    assert!(
        local.key_url.is_none(),
        "Local keydb only must NOT consult the online service"
    );
    assert!(local.keydb_path.is_some());

    let both = super::key_params(&cfg("keydb, then online"));
    assert!(
        both.key_url.is_some(),
        "keydb, then online must consult the online service"
    );
    assert!(both.keydb_path.is_some());
    assert!(!both.online_only);

    let online = super::key_params(&cfg("Online key service only"));
    assert!(online.key_url.is_some());
    assert!(online.online_only, "Online-only must set online_only");
}

// Key settings can end up in a log line or a failed assertion: the key service's URL and token
// cannot, only that they are set.
#[test]
fn key_settings_never_print_the_key_service_or_its_token() {
    let keys = super::KeyConfig {
        keyserver_url: "https://keys.example/decode".into(),
        keyserver_token: "s3cret-token".into(),
        ..Default::default()
    };
    let snapshot = super::KeySnapshot::of(&keys);
    let settings = super::key_settings(&keys);
    for shown in [
        format!("{keys:?}"),
        format!("{snapshot:?}"),
        format!("{settings:?}"),
    ] {
        assert!(!shown.contains("s3cret"), "{shown}");
        assert!(!shown.contains("keys.example"), "{shown}");
        assert_eq!(shown.matches("<redacted>").count(), 2, "{shown}");
    }
}

// A lookup refused without the key service says why it was not asked: the log used to end at
// the keydb's miss, which reads as a fallback that failed.
#[test]
fn a_refusal_says_why_the_key_service_was_not_asked() {
    use libfreemkv::aacs::trace::{KeyNode, KeyOutcome, KeyStep};
    let walk = |who: &[&str]| {
        let mut t = crate::rip_keys::Trace::new();
        t.keys = who
            .iter()
            .map(|w| KeyStep {
                who: w.to_string(),
                path: vec![KeyNode::NoEntry],
                outcome: KeyOutcome::NoKey,
                matched_entry: None,
                store_entries: None,
            })
            .collect();
        t
    };
    let cfg = |url: &str, local_only: bool| super::KeyConfig {
        keydb_path: "/tmp/keydb.cfg".into(),
        keyserver_url: url.into(),
        keyserver_token: "s3cret-token".into(),
        online_only: false,
        local_only,
    };
    let url = "https://keys.example/decode";
    let missing = libfreemkv::Error::WholeDiscKeyMissing;
    let said =
        |c: &super::KeyConfig, who: &[&str]| super::online_not_asked(c, Some(&missing), &walk(who));
    for (c, why) in [
        (cfg(url, true), "local keydb only"),
        (cfg("", false), "no key service URL"),
        (cfg("http://keys.example/decode", false), "not usable"),
        (cfg(url, false), "too little encrypted content"),
    ] {
        let line = said(&c, &["keydb"]).expect(why);
        assert!(line.starts_with("key: online > not asked: "), "{line}");
        assert!(line.contains(why), "{line}");
        assert!(!line.contains("s3cret") && !line.contains("keys.example"));
    }
    // Every "no key" verdict, not only the whole disc's.
    let no_key = libfreemkv::Error::NoDiscKey {
        disc_hash: String::new(),
    };
    for e in [no_key, libfreemkv::Error::FmtsKeyMissing] {
        let line = super::online_not_asked(&cfg(url, true), Some(&e), &walk(&["keydb"]));
        assert!(line.is_some_and(|l| l.contains("local keydb only")), "{e}");
    }
    assert_eq!(said(&cfg(url, false), &["keydb", "online"]), None, "asked");
    assert_eq!(said(&cfg("", true), &["keydb"]), None, "no service set up");
    let halted = libfreemkv::Error::Halted;
    let both = cfg(url, false);
    for e in [None, Some(&halted)] {
        assert_eq!(super::online_not_asked(&both, e, &walk(&["keydb"])), None);
    }
}

// A keydb that is not there reads "no entry" in the walk: the log names the file looked for,
// and says nothing of the kind for a keydb that was read.
#[test]
fn a_missing_keydb_is_named_in_the_log() {
    use libfreemkv::aacs::trace::{KeyNode, KeyOutcome, KeyStep};
    let walk = |store_entries| {
        let mut t = crate::rip_keys::Trace::new();
        t.keys = vec![KeyStep {
            who: "keydb".into(),
            path: vec![KeyNode::NoEntry],
            outcome: KeyOutcome::NoKey,
            matched_entry: None,
            store_entries,
        }];
        t
    };
    let cfg = |path: &std::path::Path| super::KeyConfig {
        keydb_path: path.display().to_string(),
        ..Default::default()
    };
    let dir = tempfile::tempdir().unwrap();
    let there = dir.path().join("there.cfg");
    std::fs::write(&there, b"").unwrap();
    let gone = dir.path().join("keydb.cfg");
    let said = super::keydb_not_there(&cfg(&gone), &walk(None)).expect("named");
    assert!(said.contains(&gone.display().to_string()), "{said}");
    for (path, entries) in [(&there, None), (&there, Some(5)), (&gone, Some(5))] {
        assert_eq!(super::keydb_not_there(&cfg(path), &walk(entries)), None);
    }
    let unasked = crate::rip_keys::Trace::new();
    assert_eq!(super::keydb_not_there(&cfg(&gone), &unasked), None);
}
