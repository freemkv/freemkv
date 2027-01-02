//! The one definition of every operator setting.
//!
//! [`FIELDS`] lists each setting's key, label, type, help, group and default.
//! The same table drives:
//! - [`Config::default`](crate::server::config::Config) (the defaults),
//! - loading `settings.json` ([`load_into`], every field tolerated on its own),
//! - `GET /api/settings` redaction ([`redacted`]) and `/api/settings/schema`,
//! - `POST /api/settings` validation ([`parse_patch`]) and application ([`apply`]),
//! - the Settings form, which the web UI builds from the schema JSON.
//!
//! Adding a setting means adding a `Config` field and one [`Field`] here.

use crate::server::config::{Config, WebhookEntry};
use serde_json::{Value, json};

/// Placeholder GET returns in place of a stored secret; POSTed back it means "unchanged".
pub const SECRET_SENTINEL: &str = "********";

/// Where a setting sits on the Settings page.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub enum Group {
    Disc,
    Ripping,
    Recovery,
    Output,
    Library,
    Keys,
    Metadata,
    Notifications,
    Performance,
    Advanced,
    /// Loaded from settings.json and kept, but never shown and never set by a
    /// save: settings this server does not offer (it always rips the main movie).
    Hidden,
}

impl Group {
    pub const ALL: [Group; 10] = [
        Group::Disc,
        Group::Ripping,
        Group::Recovery,
        Group::Output,
        Group::Library,
        Group::Keys,
        Group::Metadata,
        Group::Notifications,
        Group::Performance,
        Group::Advanced,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Group::Disc => "Disc",
            Group::Ripping => "Ripping",
            Group::Recovery => "Recovery",
            Group::Output => "Output folders",
            Group::Library => "Library",
            Group::Keys => "Keys",
            Group::Metadata => "Metadata",
            Group::Notifications => "Notifications",
            Group::Performance => "Performance",
            Group::Advanced => "Advanced",
            Group::Hidden => "",
        }
    }
}

/// Which absolute-path rule a folder setting follows on save.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathRule {
    /// A mount root or library folder: absolute, no `..`. Empty = unset.
    Absolute,
    /// A folder under the output folder: relative or absolute, no `..`.
    Under,
}

/// Which outbound check a URL setting gets on save.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UrlRule {
    /// Fetched by the daemon (keydb download): http(s) and a reachable address (LAN allowed).
    Fetch,
    /// The key service: the keysources crate's https + address rule.
    Keyserver,
}

/// One choice: its stored value, its label, and one line on what it does.
pub type Opt = (&'static str, &'static str, &'static str);

/// A setting's type, which fixes how it loads, validates, redacts and renders.
#[derive(Clone, Copy, Debug)]
pub enum Kind {
    Text,
    /// Blank, or a language tag title selection understands; anything else is refused.
    Language,
    Path(PathRule),
    /// Shown as the sentinel once set; the sentinel posted back means "unchanged".
    Secret,
    /// Shown with its path masked (tokens live there); the mask posted back means "unchanged".
    Url(UrlRule),
    /// A bare `host:port` the rip streams to, behind libfreemkv's address rule.
    Target,
    Bool,
    /// Clamped to `max` on load and on save.
    Number {
        max: u64,
    },
    /// One of `(value, label)`; anything else is refused on save, defaulted on load.
    Choice(&'static [Opt]),
    /// `Option<String>` shown as its file name only.
    KeydbPath,
    Webhooks,
    /// Derived, never stored: the rip mode shown over `max_retries`.
    RipMode,
    /// Read-only line the GET fills in (for example the resolved keydb path).
    Info,
    /// A button that POSTs to `endpoint`.
    Action {
        endpoint: &'static str,
        button: &'static str,
    },
}

impl Kind {
    fn type_name(self) -> &'static str {
        match self {
            Kind::Text | Kind::Language | Kind::Target => "text",
            Kind::Path(_) => "path",
            Kind::Secret => "secret",
            Kind::Url(_) => "url",
            Kind::Bool => "bool",
            Kind::Number { .. } => "number",
            Kind::Choice(_) | Kind::RipMode => "choice",
            Kind::KeydbPath => "path",
            Kind::Webhooks => "webhooks",
            Kind::Info => "info",
            Kind::Action { .. } => "action",
        }
    }

    // Whether `v` has this kind's JSON type (its rules are checked separately).
    fn accepts(self, v: &Value) -> bool {
        match self {
            Kind::Bool => v.is_boolean(),
            Kind::Number { .. } => v.is_u64(),
            Kind::Webhooks => v.is_array(),
            Kind::Info | Kind::Action { .. } => false,
            _ => v.is_string(),
        }
    }

    // Stored in settings.json (false for derived and display-only kinds).
    fn stored(self) -> bool {
        !matches!(self, Kind::RipMode | Kind::Info | Kind::Action { .. })
    }
}

/// A field's default, typed the way it is stored.
#[derive(Clone, Copy, Debug)]
pub enum Def {
    Str(&'static str),
    Bool(bool),
    Num(u64),
    /// `null`: an unset optional (only `keydb_path`).
    Unset,
    /// An empty list (only `webhook_urls`).
    Empty,
    /// Not stored.
    None,
}

impl Def {
    fn value(self) -> Option<Value> {
        match self {
            Def::Str(s) => Some(json!(s)),
            Def::Bool(b) => Some(json!(b)),
            Def::Num(n) => Some(json!(n)),
            Def::Unset => Some(Value::Null),
            Def::Empty => Some(json!([])),
            Def::None => None,
        }
    }
}

/// Show a field only while another field has (or lacks) a value.
#[derive(Clone, Copy, Debug)]
pub struct When {
    pub key: &'static str,
    pub value: &'static str,
}

/// One operator setting.
#[derive(Clone, Copy, Debug)]
pub struct Field {
    pub key: &'static str,
    pub label: &'static str,
    pub group: Group,
    pub help: &'static str,
    pub kind: Kind,
    pub default: Def,
    pub placeholder: &'static str,
    pub show_if: Option<When>,
    pub hide_if: Option<When>,
}

const fn field(
    key: &'static str,
    label: &'static str,
    group: Group,
    kind: Kind,
    default: Def,
    help: &'static str,
) -> Field {
    Field {
        key,
        label,
        group,
        help,
        kind,
        default,
        placeholder: "",
        show_if: None,
        hide_if: None,
    }
}

impl Field {
    const fn placeholder(mut self, p: &'static str) -> Self {
        self.placeholder = p;
        self
    }
    const fn show_if(mut self, key: &'static str, value: &'static str) -> Self {
        self.show_if = Some(When { key, value });
        self
    }
    const fn hide_if(mut self, key: &'static str, value: &'static str) -> Self {
        self.hide_if = Some(When { key, value });
        self
    }
}

const MAX_DURATION_SECS: u64 = 30 * 24 * 3600;
const MAX_RETENTION_DAYS: u64 = 3650;

use Def::{Bool as B, Num as N, Str as S};
use Group as G;

const ON_INSERT: &[Opt] = &[
    ("nothing", "Do nothing", "Wait until you press Rip."),
    ("scan", "Scan", "Read the disc's titles and wait for you."),
    ("rip", "Rip", "Always start a fresh rip."),
    (
        "resume",
        "Resume",
        "Carry on this disc's unfinished rip; otherwise start a fresh one.",
    ),
];
const OUTPUT_FORMAT: &[Opt] = &[
    (
        "mkv",
        "MKV",
        "One video file per title, playable almost anywhere.",
    ),
    ("m2ts", "M2TS", "The disc's own video format, unchanged."),
    ("iso", "ISO (disc copy)", "An exact copy of the whole disc."),
    (
        "network",
        "Network",
        "Send the video to another machine instead of saving a file.",
    ),
];
const ON_READ_ERROR: &[Opt] = &[
    (
        "stop",
        "Stop",
        "Stop the rip at the first spot that can't be read.",
    ),
    ("skip", "Skip", "Leave that spot blank and keep going."),
];
const RIP_MODE: &[Opt] = &[
    (
        "single",
        "Single pass",
        "Read the disc once, straight to the file. Fastest; best for discs in good shape.",
    ),
    (
        "multi",
        "Multi pass",
        "Copy the disc, go back over the parts that didn't read, then make the file. For scratched discs.",
    ),
];
const KEY_SOURCE: &[Opt] = &[
    ("local", "Keys file", "Use the keys file on this server."),
    ("online", "Online key service", "Ask an online key service."),
];

/// Every setting, in the order the Settings page shows them.
pub static FIELDS: &[Field] = &[
    field("on_insert", "When a disc goes in", G::Disc, Kind::Choice(ON_INSERT), S("scan"),
        ""),
    field("auto_eject", "Eject when done", G::Disc, Kind::Bool, B(true),
        "Eject the disc when its rip is done."),
    field("output_format", "What to make", G::Ripping, Kind::Choice(OUTPUT_FORMAT), S("mkv"),
        "The output container or image format. Title outputs follow the shared selection plan; supported TV sources may produce multiple outputs. TV episodes that cannot be told apart, or whose numbering is unconfirmed, are held for review."),
    field("network_target", "Network address", G::Ripping, Kind::Target, S(""),
        "The other machine's address and port, for example nas.example.com:9000.")
        .placeholder("nas.example.com:9000").show_if("output_format", "network"),
    field("main_feature", "Main movie only", G::Hidden, Kind::Bool, B(true),
        "Rip only the movie itself, not the extras.").hide_if("output_format", "iso"),
    field("presentation_language", "Presentation language", G::Ripping, Kind::Language, S(""),
        "Prefer the version of the main movie in this language (for example de or en) when the disc has the movie in more than one language, without removing audio tracks. Empty keeps the disc's first title."),
    field("default_audio_language", "Default output audio", G::Ripping, Kind::Language, S(""),
        "Default audio language in output MKV files (leave blank to keep the disc's own default)."),
    field("min_length_secs", "Shortest title to rip (seconds)", G::Hidden, Kind::Number { max: MAX_DURATION_SECS }, N(600),
        "Skip titles shorter than this (600 = 10 minutes).").hide_if("output_format", "iso"),
    field("tv_auto", "Rip TV seasons automatically", G::Ripping, Kind::Bool, B(true),
        "Rip every episode of a TV disc (matched as TV on TMDB, or whose label names a season) and name them from TMDB. A disc whose episode titles cannot be told apart, or whose episode numbering is unconfirmed, is held for review. Off: a TV disc is ripped as one movie-style output instead of being held for its episodes."),
    field("rip_mode", "Reading", G::Recovery, Kind::RipMode, Def::None,
        ""),
    field("on_read_error", "When part of the disc can't be read", G::Recovery, Kind::Choice(ON_READ_ERROR), S("stop"),
        "")
        .show_if("rip_mode", "single"),
    field("max_retries", "Retries", G::Recovery, Kind::Number { max: 10 }, N(1),
        "How many times to go back over the parts that didn't read. 5 recovers most damage.")
        .show_if("rip_mode", "multi"),
    field("abort_on_lost_secs", "Missing movie time allowed (seconds)", G::Recovery, Kind::Number { max: MAX_DURATION_SECS }, N(0),
        "If more of the movie than this still can't be read after every retry, the rip stops so you can decide. 0 = the movie must be complete.")
        .show_if("rip_mode", "multi").hide_if("output_format", "iso"),
    field("keep_iso", "Keep a copy of the whole disc", G::Recovery, Kind::Bool, B(false),
        "Also keep the disc copy (an ISO) beside the finished file.")
        .show_if("rip_mode", "multi"),
    field("staging_dir", "Working folder", G::Output, Kind::Path(PathRule::Absolute), S("/staging"),
        "Where rips are made before they move to your library. A fast local disk is best."),
    field("output_dir", "Output folder", G::Output, Kind::Path(PathRule::Absolute), S("/output"),
        "Where finished rips are saved."),
    field("movie_dir", "Movies", G::Output, Kind::Path(PathRule::Under), S(""),
        "Folder for movies, inside the output folder. Blank = the output folder.").placeholder("Same as the output folder"),
    field("tv_dir", "TV shows", G::Output, Kind::Path(PathRule::Under), S(""),
        "Folder for TV shows, inside the output folder. Blank = the output folder.").placeholder("Same as the output folder"),
    field("iso_dir", "Disc copies", G::Output, Kind::Path(PathRule::Under), S(""),
        "Folder for kept disc copies (ISOs). Blank = next to each movie.")
        .placeholder("Beside the title"),
    field("library_dir", "Library folder", G::Library, Kind::Path(PathRule::Absolute), S(""),
        "The folder with your movie files. Blank = the Movies folder.").placeholder("The Movies folder"),
    field("library_iso_dir", "Disc copy folder", G::Library, Kind::Path(PathRule::Absolute), S(""),
        "The folder with your disc copies (ISOs). Blank = the Disc copies folder.").placeholder("The ISO folder"),
    field("library_iso_subfolders", "Look in sub-folders too", G::Library, Kind::Bool, B(false),
        "Also find disc copies one folder down, for example dvd/ or bd/."),
    field("deep_audit", "Deep audit", G::Library, Kind::Bool, B(false),
        "Play every movie file through in full, in the background, to find damage the quick audit can't see. Slow: one file at a time, paused while ripping or remuxing."),
    field("key_source", "Keys come from", G::Keys, Kind::Choice(KEY_SOURCE), S("local"),
        "Blu-ray discs need keys to unlock them."),
    field("keydb_path", "Keys file location", G::Keys, Kind::KeydbPath, Def::Unset,
        "Blank = keydb.cfg in the config folder.").placeholder("/config/keydb.cfg").show_if("key_source", "local"),
    field("keydb_resolved", "Keys file in use", G::Keys, Kind::Info, Def::None,
        "The keys file the server reads right now.").show_if("key_source", "local"),
    field("keydb_url", "Keys file download address", G::Keys, Kind::Url(UrlRule::Fetch), S(""),
        "Where to download a fresh keys file from.").show_if("key_source", "local"),
    field("update_keydb", "", G::Keys, Kind::Action { endpoint: "/api/update-keydb", button: "Download keys now" }, Def::None,
        "Download the keys file from the address above now.").show_if("key_source", "local"),
    field("keyserver_url", "Key service address", G::Keys, Kind::Url(UrlRule::Keyserver), S(""),
        "The key service's base address, such as https://keys.example.").show_if("key_source", "online"),
    field("keyserver_secret", "Key service password", G::Keys, Kind::Secret, S(""),
        "The password or token, if the key service needs one.").show_if("key_source", "online"),
    field("test_keyserver", "", G::Keys, Kind::Action { endpoint: "/api/system/keyserver-test", button: "Test the keyserver" }, Def::None,
        "Check that the key service answers.").show_if("key_source", "online"),
    field("capture_without_keys", "Copy discs without keys", G::Keys, Kind::Bool, B(false),
        "When no keys are found, copy the disc now and finish it when keys arrive. Off: the disc is skipped."),
    field("tmdb_api_key", "TMDB API key", G::Metadata, Kind::Secret, S(""),
        "Lets the server look up movie names, years and posters on themoviedb.org."),
    field("webhook_urls", "Webhooks", G::Notifications, Kind::Webhooks, Def::Empty,
        "Tell other apps (Discord, Jellyfin, …) when a disc is read, a file is made, or it reaches your library."),
    field("decrypt_threads", "CPU cores for unlocking", G::Performance, Kind::Number { max: 256 }, N(0),
        "How many CPU cores unlock discs. 0 = all of them."),
    field("log_retention_days", "Keep logs for (days)", G::Performance, Kind::Number { max: MAX_RETENTION_DAYS }, N(30),
        "Drive logs older than this are deleted. 0 keeps them for ever."),
    field("max_rip_duration_secs", "Rip time limit (seconds)", G::Hidden, Kind::Number { max: MAX_DURATION_SECS }, N(28_800),
        "Longest a rip may run across every pass."),
    field("min_pass_budget_secs", "Minimum pass budget (seconds)", G::Hidden, Kind::Number { max: MAX_DURATION_SECS }, N(5_400),
        "Per-pass time budget when the disc runtime is unknown."),
    field("remux_staged_max_age_days", "Kept remux age limit (days)", G::Hidden, Kind::Number { max: MAX_RETENTION_DAYS }, N(0),
        "Days a finished remux kept on local staging waits for the output folder. 0 = 7 days."),
    field("remux_staged_max_gb", "Kept remux space limit (GB)", G::Hidden, Kind::Number { max: 1_000_000 }, N(0),
        "Space the kept remuxes may take on local staging. 0 = a quarter of that disk, at most 500 GB."),
    field("transport_recovery_delay_secs", "USB drive reconnect wait (seconds)", G::Hidden, Kind::Number { max: MAX_DURATION_SECS }, N(5),
        "How long to wait for a USB drive to come back after it drops out."),
];

/// The field named `key`.
pub fn get(key: &str) -> Option<&'static Field> {
    FIELDS.iter().find(|f| f.key == key)
}

/// The stored defaults as a JSON object; `Config::default` deserializes it.
pub fn defaults() -> serde_json::Map<String, Value> {
    FIELDS
        .iter()
        .filter(|f| f.kind.stored())
        .filter_map(|f| Some((f.key.to_string(), f.default.value()?)))
        .collect()
}

/// Whether a value is checked for loading an old file or for a save.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// `settings.json`: a bad value keeps the default; paths are not policed.
    Load,
    /// `POST /api/settings`: a bad value refuses the whole save.
    Save,
}

fn has_parent_dir(p: &std::path::Path) -> bool {
    p.components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
}

// Dots left in a changed secret would be stored as part of it.
fn refuse_part_masked(key: &str, s: &str) -> Result<(), String> {
    if s.contains(SECRET_SENTINEL) {
        return Err(format!(
            "{key}: the hidden part cannot be edited. Clear the field and enter the whole value"
        ));
    }
    Ok(())
}

impl Field {
    /// Check `v` for this field. `Ok(None)` means "leave the stored value".
    pub fn parse(&self, v: &Value, mode: Mode, current: &Config) -> Result<Option<Value>, String> {
        let key = self.key;
        let text = || v.as_str().ok_or_else(|| format!("{key}: expected text"));
        match self.kind {
            Kind::Text => Ok(Some(json!(text()?))),
            Kind::Language => {
                let s = text()?;
                if crate::strings::is_presentation_language(s) {
                    Ok(Some(json!(s)))
                } else {
                    Err(format!("{key}: '{s}' is not a language"))
                }
            }
            Kind::Path(rule) => {
                let s = text()?;
                // A folder with a default is needed; any other blank means "the usual place".
                if mode == Mode::Save
                    && s.trim().is_empty()
                    && matches!(self.default, Def::Str(d) if !d.is_empty())
                {
                    return Err(format!("{key} must not be empty"));
                }
                if mode == Mode::Save && !s.is_empty() {
                    let p = std::path::Path::new(s);
                    match rule {
                        PathRule::Absolute if !p.is_absolute() || has_parent_dir(p) => {
                            return Err(format!("{key} must be an absolute path with no '..'"));
                        }
                        PathRule::Under if has_parent_dir(p) => {
                            return Err(format!("{key} must not contain '..'"));
                        }
                        _ => {}
                    }
                }
                Ok(Some(json!(s)))
            }
            Kind::Secret => {
                let s = text()?.trim();
                if s == SECRET_SENTINEL {
                    return Ok(None);
                }
                if mode == Mode::Save {
                    refuse_part_masked(key, s)?;
                }
                Ok(Some(json!(s)))
            }
            Kind::Url(rule) => {
                let s = text()?;
                if mode == Mode::Load {
                    return Ok(Some(json!(s)));
                }
                refuse_part_masked(key, s)?;
                let s = s.trim();
                if !s.is_empty() {
                    let checked = match rule {
                        UrlRule::Fetch => crate::server::web::validate_fetch_url(s).map(|_| ()),
                        UrlRule::Keyserver => freemkv_keysources::validate_keyserver_url(s),
                    };
                    checked.map_err(|e| format!("{key} rejected: {e}"))?;
                }
                Ok(Some(json!(s)))
            }
            Kind::Target => {
                let s = text()?;
                if mode == Mode::Save && !s.trim().is_empty() {
                    crate::server::web::validate_network_target(s)
                        .map_err(|e| format!("{key} rejected: {e}"))?;
                }
                Ok(Some(json!(s)))
            }
            Kind::Bool => v
                .as_bool()
                .map(|b| Some(json!(b)))
                .ok_or_else(|| format!("{key}: expected true or false")),
            Kind::Number { max } => v
                .as_u64()
                .map(|n| Some(json!(n.min(max))))
                .ok_or_else(|| format!("{key}: expected a whole number")),
            Kind::Choice(options) => match v.as_str() {
                Some(s) if options.iter().any(|(o, _, _)| *o == s) => Ok(Some(json!(s))),
                _ => Err(format!("invalid value for {key}")),
            },
            Kind::RipMode => match v.as_str() {
                Some(s @ ("single" | "multi")) => Ok(Some(json!(s))),
                _ => Err(format!("invalid value for {key}")),
            },
            Kind::KeydbPath => {
                let s = text()?;
                if mode == Mode::Load {
                    return Ok(Some(json!(s)));
                }
                if s.is_empty() {
                    return Ok(Some(Value::Null));
                }
                let p = std::path::Path::new(s);
                if !p.is_absolute()
                    || has_parent_dir(p)
                    || p.extension().and_then(|e| e.to_str()) != Some("cfg")
                {
                    return Err("keydb_path must be an absolute .cfg path with no '..'".into());
                }
                Ok(Some(json!(s)))
            }
            Kind::Webhooks => {
                let arr = v
                    .as_array()
                    .ok_or_else(|| format!("{key}: expected a list"))?;
                let entries: Vec<WebhookEntry> = match mode {
                    Mode::Load => arr
                        .iter()
                        .enumerate()
                        .filter_map(|(i, v)| WebhookEntry::from_json(i, v))
                        .collect(),
                    Mode::Save => {
                        let incoming = arr
                            .iter()
                            .enumerate()
                            .map(|(i, v)| WebhookEntry::parse(i, v))
                            .collect::<Result<Vec<_>, _>>()
                            .map_err(|f| format!("{f}: flags must be booleans and url a string"))?;
                        crate::server::web::resolve_webhook_entries(
                            &incoming,
                            &current.webhook_urls,
                        )?
                    }
                };
                Ok(Some(
                    serde_json::to_value(entries).unwrap_or_else(|_| json!([])),
                ))
            }
            Kind::Info | Kind::Action { .. } => Ok(None),
        }
    }
}

/// Overlay `saved` (a parsed `settings.json`) onto `cfg`, one field at a time:
/// a missing, mistyped or out-of-vocabulary value keeps what `cfg` had.
pub fn load_into(cfg: &mut Config, saved: &Value) {
    let Ok(mut v) = serde_json::to_value(&*cfg) else {
        return;
    };
    let current = cfg.clone();
    for f in FIELDS.iter().filter(|f| f.kind.stored()) {
        let Some(raw) = saved.get(f.key).filter(|x| !x.is_null()) else {
            continue;
        };
        match f.parse(raw, Mode::Load, &current) {
            Ok(Some(x)) => v[f.key] = x,
            Ok(None) => {}
            Err(e) => {
                tracing::warn!(field = f.key, error = %e, "settings.json value ignored - using default")
            }
        }
    }
    // An old file's `abort_on_error` stands in for a missing `on_read_error`.
    if saved.get("on_read_error").and_then(Value::as_str).is_none()
        && let Some(stop) = saved.get("abort_on_error").and_then(Value::as_bool)
    {
        v["on_read_error"] = json!(if stop { "stop" } else { "skip" });
    }
    match serde_json::from_value::<Config>(v) {
        Ok(mut next) => {
            next.port = cfg.port;
            *cfg = next;
        }
        Err(e) => tracing::warn!(error = %e, "settings.json could not be applied - using defaults"),
    }
}

/// A validated `POST /api/settings` body, ready for [`apply`].
#[derive(Debug, Default)]
pub struct Patch {
    values: Vec<(&'static str, Value)>,
    port: Option<u16>,
    legacy_on_read_error: Option<&'static str>,
}

/// Validate every known key of a POST body against `current`. Any bad value
/// refuses the whole patch, so nothing lands half-applied. This runs the URL
/// checks (DNS), so call it before taking the config write lock.
pub fn parse_patch(body: &Value, current: &Config) -> Result<Patch, String> {
    let mut patch = Patch::default();
    // What the form was filled with: a value posted back as it was shown is unchanged.
    let shown = redacted(current);
    let in_use = |w: When| {
        let posted = body.get(w.key).and_then(Value::as_str);
        posted.or(shown[w.key].as_str()) == Some(w.value)
    };
    for f in FIELDS.iter().filter(|f| f.group != Group::Hidden) {
        let target = f.show_if.filter(|_| matches!(f.kind, Kind::Target));
        let raw = match body.get(f.key) {
            Some(x) if x.is_null() => continue,
            Some(x) if *x != shown[f.key] || matches!(f.kind, Kind::RipMode) => x,
            // A stored target put into use now was never checked.
            _ if target.is_some_and(|w| in_use(w) && shown[w.key] != w.value) => &shown[f.key],
            _ => continue,
        };
        // A value of the wrong type is skipped and the rest saved, as 1.7.7
        // did; only a value of the right type that breaks a rule refuses the save.
        if !f.kind.accepts(raw) {
            tracing::debug!(field = f.key, "settings POST: wrong-typed value ignored");
            continue;
        }
        // A stream target that is not in use (an old one kept from autorip) is
        // stored as it is, not checked, so it cannot block every other save.
        let mode = if target.is_some_and(|w| !in_use(w)) {
            Mode::Load
        } else {
            Mode::Save
        };
        if let Some(v) = f.parse(raw, mode, current)? {
            patch.values.push((f.key, v));
        }
    }
    // Bootstrap-only and never stored, but a running server still takes it.
    if let Some(p) = body.get("port").and_then(Value::as_u64) {
        patch.port = Some(
            u16::try_from(p)
                .ok()
                .filter(|p| *p != 0)
                .ok_or("port must be 1..=65535")?,
        );
    }
    if body.get("on_read_error").and_then(Value::as_str).is_none() {
        patch.legacy_on_read_error = match body.get("abort_on_error").and_then(Value::as_bool) {
            Some(true) => Some("stop"),
            Some(false) => Some("skip"),
            None => None,
        };
    }
    Ok(patch)
}

/// Write a validated patch into `cfg`. Infallible: [`parse_patch`] checked it.
pub fn apply(cfg: &mut Config, patch: &Patch) {
    let Ok(mut v) = serde_json::to_value(&*cfg) else {
        return;
    };
    let mut rip_mode = None;
    for (key, value) in &patch.values {
        if *key == "rip_mode" {
            rip_mode = value.as_str().map(str::to_owned);
        } else {
            v[*key] = value.clone();
        }
    }
    if let Some(mode) = patch.legacy_on_read_error {
        v["on_read_error"] = json!(mode);
    }
    let port = patch.port.unwrap_or(cfg.port);
    if let Ok(mut next) = serde_json::from_value::<Config>(v) {
        next.port = port;
        match rip_mode.as_deref() {
            Some("single") => next.max_retries = 0,
            Some(_) if next.max_retries == 0 => next.max_retries = 1,
            _ => {}
        }
        *cfg = next;
    }
}

/// `GET /api/settings`: the stored settings with secrets masked, plus the
/// derived `rip_mode` and the resolved KEYDB line.
pub fn redacted(c: &Config) -> Value {
    let mut v = serde_json::to_value(c).unwrap_or_else(|_| json!({}));
    for f in FIELDS {
        let cur = v.get(f.key).cloned().unwrap_or(Value::Null);
        let shown = match f.kind {
            Kind::Secret => match cur.as_str() {
                Some(s) if !s.is_empty() => json!(SECRET_SENTINEL),
                _ => cur,
            },
            Kind::Url(_) => match cur.as_str() {
                Some(s) if !s.is_empty() => json!(crate::server::web::mask_webhook_url(s)),
                _ => cur,
            },
            Kind::KeydbPath => match cur.as_str() {
                Some(s) if !s.is_empty() => json!(
                    std::path::Path::new(s)
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default()
                ),
                _ => cur,
            },
            Kind::Webhooks => {
                let mut list = cur;
                if let Some(arr) = list.as_array_mut() {
                    for (i, entry) in arr.iter_mut().enumerate() {
                        if let Some(headers) =
                            entry.get_mut("headers").and_then(Value::as_object_mut)
                        {
                            for value in headers.values_mut() {
                                *value = json!(SECRET_SENTINEL);
                            }
                        }
                        if let Some(u) = entry.get("url").and_then(Value::as_str)
                            && !u.is_empty()
                        {
                            entry["url"] =
                                json!(crate::server::web::mask_webhook_url_indexed(u, i));
                        }
                    }
                }
                list
            }
            Kind::RipMode => json!(if c.max_retries > 0 { "multi" } else { "single" }),
            Kind::Info if f.key == "keydb_resolved" => {
                let p = crate::server::keysource::keydb_path(c);
                json!(format!(
                    "{}  —  {}",
                    p.display(),
                    if p.exists() {
                        "file present"
                    } else {
                        "NOT FOUND (discs that need it will report no key)"
                    }
                ))
            }
            _ => continue,
        };
        v[f.key] = shown;
    }
    v
}

fn options_json(opts: &[Opt]) -> Value {
    opts.iter()
        .map(|(v, l, h)| json!({"value": v, "label": l, "help": h}))
        .collect()
}

/// `GET /api/settings/schema`: the groups and fields the Settings form renders.
pub fn schema_json() -> Value {
    let fields: Vec<Value> = FIELDS
        .iter()
        .filter(|f| f.group != Group::Hidden)
        .map(|f| {
            let mut o = json!({
                "key": f.key,
                "label": f.label,
                "group": f.group,
                "help": f.help,
                "type": f.kind.type_name(),
                "placeholder": f.placeholder,
                "default": f.default.value(),
                "show_if": f.show_if.map(|w| json!({"key": w.key, "value": w.value})),
                "hide_if": f.hide_if.map(|w| json!({"key": w.key, "value": w.value})),
            });
            match f.kind {
                Kind::Choice(opts) => o["options"] = options_json(opts),
                Kind::RipMode => o["options"] = options_json(RIP_MODE),
                Kind::Number { max } => o["max"] = json!(max),
                Kind::Action { endpoint, button } => {
                    o["endpoint"] = json!(endpoint);
                    o["button"] = json!(button);
                }
                _ => {}
            }
            o
        })
        .collect();
    let groups: Vec<Value> = Group::ALL
        .iter()
        .map(|g| json!({"id": g, "title": g.title()}))
        .collect();
    json!({ "groups": groups, "fields": fields })
}

#[cfg(test)]
#[path = "settings_schema_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "settings_schema_builder_tests.rs"]
mod builder_tests;
