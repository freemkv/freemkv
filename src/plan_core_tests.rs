use super::*;

fn keys(mode: KeyMode) -> KeySettings {
    KeySettings {
        keydb_path: Some("/k/keydb.cfg".into()),
        key_url: Some("https://keys.example/keys".into()),
        key_auth: Some("token".into()),
        mode,
    }
}

#[test]
fn one_key_rule_for_every_front_end() {
    let both = key_params(&keys(KeyMode::Both));
    assert_eq!(both.keydb_path.as_deref(), Some("/k/keydb.cfg"));
    assert_eq!(both.key_url.as_deref(), Some("https://keys.example/keys"));
    assert_eq!(both.key_auth.as_deref(), Some("token"));
    assert!(!both.online_only);

    let local = key_params(&keys(KeyMode::LocalOnly));
    assert!(local.key_url.is_none() && local.key_auth.is_none());
    assert!(local.keydb_path.is_some());

    let online = key_params(&keys(KeyMode::OnlineOnly));
    assert!(online.online_only, "the engine then skips the keydb");
}

// A drive's host certificates follow the key setting: no keydb for an online-only request.
#[test]
fn each_key_mode_gives_certificates_the_sources_of_its_keys() {
    for (mode, want) in [
        (KeyMode::Both, vec!["keydb", "online"]),
        (KeyMode::LocalOnly, vec!["keydb"]),
        (KeyMode::OnlineOnly, vec!["online"]),
    ] {
        let params = key_params(&keys(mode));
        let certs: Vec<_> = params.sources().iter().map(|s| s.label()).collect();
        assert_eq!(certs, want, "{mode:?}");
        let keys = freemkv_engine::key_source_factory(&params.params())();
        let keys: Vec<_> = keys.iter().map(|s| s.label()).collect();
        assert_eq!(keys, want, "{mode:?}");
    }
    // The CLI's flags: `--key-url` alone is the service alone, for both.
    let flags = CliKeys {
        key_url: Some("https://keys.example/keys".into()),
        ..Default::default()
    };
    let sources = key_params(&cli_key_settings(&flags, "/k/keydb.cfg")).sources();
    let labels: Vec<_> = sources.iter().map(|s| s.label()).collect();
    assert_eq!(labels, ["online"]);
}

#[test]
fn an_empty_url_or_token_asks_nothing_online() {
    let k = KeySettings {
        key_url: Some("  ".into()),
        key_auth: Some("token".into()),
        ..keys(KeyMode::Both)
    };
    let p = key_params(&k);
    assert!(p.key_url.is_none() && p.key_auth.is_none());
    let k = KeySettings {
        key_auth: Some(String::new()),
        ..keys(KeyMode::Both)
    };
    assert!(key_params(&k).key_auth.is_none());
}

// Whatever prints them, neither the settings nor the CLI's flags give the token away.
#[test]
fn the_key_token_is_never_printed() {
    let settings = KeySettings {
        key_auth: Some("s3cret-token".into()),
        ..keys(KeyMode::Both)
    };
    let flags = CliKeys {
        key_auth: Some("s3cret-token".into()),
        ..Default::default()
    };
    for shown in [format!("{settings:?}"), format!("{flags:?}")] {
        assert!(!shown.contains("s3cret"), "{shown}");
    }
}

// Nor the key service's address, which can carry credentials: only that one is set.
#[test]
fn the_key_service_url_is_never_printed() {
    let settings = keys(KeyMode::Both);
    let flags = CliKeys {
        key_url: Some("https://keys.example/keys".into()),
        ..Default::default()
    };
    for shown in [format!("{settings:?}"), format!("{flags:?}")] {
        assert!(!shown.contains("keys.example"), "{shown}");
        assert!(shown.contains("key_url: \"<redacted>\""), "{shown}");
    }
    let unset = format!("{:?}", CliKeys::default());
    assert!(unset.contains("key_url: \"\""), "{unset}");
}
