//! The front ends' one key rule (pipeline design §2.5; anti-drift measures 1–3). The CLI,
//! the desktop app and the server each build the engine's `Plan` directly, taking its keys
//! from [`key_params`](crate::plan_core::key_params), so which key sources a request asks is written once.
//!
//! Every front end also logs the plan it runs through [`plan_line`](crate::plan_core::plan_line).

use freemkv_engine::KeyParamsData;

/// Which key sources a request may ask.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KeyMode {
    /// The local keydb, then the online service when one is configured.
    #[default]
    Both,
    /// Only the local keydb.
    LocalOnly,
    /// Only the online service.
    OnlineOnly,
}

/// A key service's URL or token as `Debug` output shows it: whether there is one, never what
/// it is.
pub(crate) fn redacted(value: Option<&str>) -> &'static str {
    match value {
        None | Some("") => "",
        Some(_) => "<redacted>",
    }
}

/// Where a request's keys are looked up (never the keys themselves).
#[derive(Clone, Default, PartialEq, Eq)]
pub struct KeySettings {
    /// The local keydb, already resolved to a path by the front end.
    pub keydb_path: Option<String>,
    /// The online key service URL.
    pub key_url: Option<String>,
    /// Its bearer token.
    pub key_auth: Option<String>,
    /// Which of the two the request may ask.
    pub mode: KeyMode,
}

impl std::fmt::Debug for KeySettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeySettings")
            .field("keydb_path", &self.keydb_path)
            .field("key_url", &redacted(self.key_url.as_deref()))
            .field("key_auth", &redacted(self.key_auth.as_deref()))
            .field("mode", &self.mode)
            .finish()
    }
}

/// The CLI's key flags (`--keydb`, `--key-url`, `--key-auth`).
#[derive(Clone, Default, PartialEq, Eq)]
pub struct CliKeys {
    /// `--keydb PATH`: the local keydb (else the standard location).
    pub keydb_path: Option<String>,
    /// `--key-url URL`: the online key service.
    pub key_url: Option<String>,
    /// `--key-auth TOKEN`: its bearer token.
    pub key_auth: Option<String>,
}

impl std::fmt::Debug for CliKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CliKeys")
            .field("keydb_path", &self.keydb_path)
            .field("key_url", &redacted(self.key_url.as_deref()))
            .field("key_auth", &redacted(self.key_auth.as_deref()))
            .finish()
    }
}

/// The CLI's key flags as settings: `--key-url` with no `--keydb` asks only the key service;
/// otherwise the keydb (`--keydb`, else `default_keydb`) and then the service.
pub fn cli_key_settings(k: &CliKeys, default_keydb: &str) -> KeySettings {
    let online_only = k.key_url.is_some() && k.keydb_path.is_none();
    KeySettings {
        keydb_path: Some(
            k.keydb_path
                .clone()
                .unwrap_or_else(|| default_keydb.to_string()),
        ),
        key_url: k.key_url.clone(),
        key_auth: k.key_auth.clone(),
        mode: if online_only {
            KeyMode::OnlineOnly
        } else {
            KeyMode::Both
        },
    }
}

/// The key-source parameters of `k`, by one rule for every front end: the keydb (skipped
/// by the engine when the request is online-only), the online service and its token unless
/// the request is local-only or has no URL. A drive's host certificates come from the same
/// sources ([`KeyParamsData::sources`]).
pub fn key_params(k: &KeySettings) -> KeyParamsData {
    let nonempty = |s: &Option<String>| s.as_ref().filter(|s| !s.trim().is_empty()).cloned();
    let url = nonempty(&k.key_url).filter(|_| k.mode != KeyMode::LocalOnly);
    let online_only = k.mode == KeyMode::OnlineOnly;
    KeyParamsData {
        keydb_path: nonempty(&k.keydb_path),
        key_auth: url.as_ref().and_then(|_| nonempty(&k.key_auth)),
        key_url: url,
        online_only,
        cert_keydb: None,
    }
}

/// The CLI's plan for a whole-disc output: its key flags (the keydb defaulting to
/// `default_keydb`) and `(raw, multipass, force)`, titles and streams as the engine defaults
/// them. The CLI runs this plan; the parity tests compare the app's and server's against it.
pub fn cli_plan(
    source: &str,
    dest: &str,
    keys: &CliKeys,
    default_keydb: &str,
    flags: (bool, bool, bool),
) -> freemkv_engine::Plan {
    let (raw, multipass, force) = flags;
    freemkv_engine::Plan {
        source: source.to_string(),
        dest: dest.to_string(),
        titles: freemkv_engine::Selection::default(),
        streams: freemkv_engine::StreamChoice::default(),
        raw,
        multipass,
        keys: key_params(&cli_key_settings(keys, default_keydb)),
        force,
    }
}

/// The log line for the plan a run carries out. Exhaustive on purpose (anti-drift §2): a field
/// added to the engine's `Plan` fails to compile here until the front ends handle it.
pub fn plan_line(p: &freemkv_engine::Plan) -> String {
    let freemkv_engine::Plan {
        source,
        dest,
        titles,
        streams,
        raw,
        multipass,
        keys,
        force,
    } = p;
    let KeyParamsData {
        keydb_path,
        key_url,
        key_auth,
        online_only,
        // Not read by the engine: the sources above give the certificates too.
        cert_keydb: _,
    } = keys;
    format!(
        "plan: {source} -> {dest} titles={titles:?} streams_all={} raw={raw} multipass={multipass} \
         force={force} keydb={} online={} auth={} online_only={online_only}",
        streams.is_all(),
        keydb_path.is_some(),
        key_url.is_some(),
        key_auth.is_some(),
    )
}

#[cfg(test)]
#[path = "plan_core_tests.rs"]
mod tests;
