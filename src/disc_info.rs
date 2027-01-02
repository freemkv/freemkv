// freemkv info disc:// — Show disc titles, streams, and sizes. MIT — freemkv project.
// CLI is dumb — all logic in libfreemkv. This file only formats output.

use crate::output::{Level::Normal, Output};
use crate::strings;
use crate::unlocker::matched_unlocker;
use libfreemkv::aacs::MediaSerial;
use libfreemkv::aacs::cci::{BasicCci, CopyControl};
use libfreemkv::disc::{BdRegion, DiscRegion};
use libfreemkv::{
    AacsFacts, AudioStream, Codec, ColorSpace, Disc, HdrFormat, LabelQualifier, ScanOptions,
    Stream, SubtitleStream, VideoStream,
};

// Strip control/escape chars from untrusted on-disc metadata (title, volume
// label, stream labels) so a crafted disc can't inject terminal escapes
// (color/cursor/OSC) via those fields.
pub(crate) fn sanitize(s: &str) -> String {
    // One implementation, two targets: this was declared only by `main.rs`, so
    // desktop shells (lib target) couldn't call it and went unsanitised. Now lives
    // in `engine`, shared by both.
    crate::strings::sanitize_display(s)
}

/// Flags accepted by `freemkv info <url>`, for every URL scheme.
#[derive(Default, Debug, PartialEq, Eq)]
pub(crate) struct InfoFlags {
    pub quiet: bool,
    pub verbose: bool,
    pub full: bool,
    pub basic: bool,
    /// Where `-v` looks up the disc's keys and a drive's host certificates, as a rip does.
    pub keys: crate::pipe::KeyConfig,
}

/// Outcome of parsing an `info` flag list. `Help` and `Unknown` are returned
/// rather than acted on so the parser stays testable — the caller prints and
/// exits.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum InfoParse {
    Ok(Box<InfoFlags>),
    Help,
    /// An option the `info` route does not accept, carrying the offending token.
    Unknown(String),
}

// One parser for every scheme: `iso://` used to scan args for `--full` and
// ignore everything else, so a typo there silently dropped the request
// instead of exiting 1 like `disc://`. Same vocabulary, same rejection.
pub(crate) fn parse_info_flags(args: &[String]) -> InfoParse {
    let mut f = InfoFlags::default();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--quiet" | "-q" => f.quiet = true,
            "--verbose" | "-v" => f.verbose = true,
            // The key flags of a rip, used on `-v` for the crypto block and on a loose clip.
            // Their values are taken on every path, so none is mistaken for an unknown option.
            flag @ ("--keydb" | "--key-url" | "--key-auth") => {
                // Only a real value, never the next flag: `info --keydb
                // --full` used to set the keydb path to "--full" and drop the
                // `--full`. See `cli_entry::is_flag_token`.
                if let Some(v) = args
                    .get(i + 1)
                    .filter(|v| !crate::cli_entry::is_flag_token(v))
                {
                    let value = match flag {
                        "--keydb" => &mut f.keys.keydb_path,
                        "--key-url" => &mut f.keys.key_url,
                        _ => &mut f.keys.key_auth,
                    };
                    *value = Some(v.clone());
                    i += 1;
                }
            }
            // `--log-level N` sets the tracing level (in main::init_logging);
            // here it also widens stdout detail at level >= 2. Accept + skip
            // its value so it isn't treated as a positional / unknown option.
            "--log-level" => {
                if let Some(v) = args
                    .get(i + 1)
                    .filter(|v| !crate::cli_entry::is_flag_token(v))
                {
                    // One that is no number was reported when logging started.
                    f.verbose |= v.parse::<u8>().is_ok_and(|n| n >= 2);
                    i += 1;
                }
            }
            "--log-file" => {
                // Skip the path value — but only if there IS one, or the flag
                // that follows is swallowed instead.
                if args
                    .get(i + 1)
                    .is_some_and(|v| !crate::cli_entry::is_flag_token(v))
                {
                    i += 1;
                }
            }
            "--full" | "-f" => f.full = true,
            "--basic" | "-b" => f.basic = true,
            "--share" | "-s" | "--mask" | "-m" => {
                // Drive-profile capture: meaningful only for `disc://`, consumed by
                // `info::run` earlier. Listed so it's reported unsupported-here on
                // an `iso://` URL rather than silently accepted.
                return InfoParse::Unknown(args[i].clone());
            }
            "--help" | "-h" => return InfoParse::Help,
            other => return InfoParse::Unknown(other.to_string()),
        }
        i += 1;
    }
    InfoParse::Ok(Box::new(f))
}

/// Print the offending option and exit 1 — the shared unknown-flag behaviour
/// for every `info` route.
pub(crate) fn reject_unknown_option(opt: &str) -> ! {
    let opt = crate::cli_entry::flag_name(opt);
    eprintln!("{}", strings::fmt("app.unknown_option", &[("opt", opt)]));
    crate::cli_entry::exit(1);
}

/// The flags of an `info` command; `None` once `--help` has been answered. An unknown one exits.
pub(crate) fn info_flags(args: &[String]) -> Option<Box<InfoFlags>> {
    match parse_info_flags(args) {
        InfoParse::Ok(f) => Some(f),
        InfoParse::Help => {
            println!("{}", strings::get("disc.usage"));
            None
        }
        InfoParse::Unknown(opt) => reject_unknown_option(&opt),
    }
}

pub(crate) fn run(device: Option<&str>, args: &[String]) {
    let Some(flags) = info_flags(args) else {
        return;
    };
    let InfoFlags {
        quiet,
        verbose,
        full,
        basic,
        keys,
    } = *flags;

    let out = Output::new(verbose, quiet);

    out.raw(Normal, &format!("freemkv {}", env!("CARGO_PKG_VERSION")));
    out.blank(Normal);
    out.print(Normal, "disc.scanning");
    out.blank(Normal);

    let target = match device {
        Some(p) => libfreemkv::DeviceTarget::Path(std::path::PathBuf::from(p)),
        None => libfreemkv::DeviceTarget::Autodetect,
    };
    // Open's bring-up is advisory/non-fatal — `session.scan` below is the authoritative gate.
    let keyspec = libfreemkv::KeySpec {
        key_sources: scan_sources(&keys, verbose),
        ..Default::default()
    };
    let session = freemkv_engine::drive::open_session(target, keyspec).unwrap_or_else(|e| {
        match &e {
            // Autodetect with no drive surfaces as an empty-path DeviceNotFound;
            // keep the dedicated "no drive" message. Any other open failure (or a
            // real path that won't open) renders through the E-code humanizer.
            libfreemkv::Error::DeviceNotFound { path } if path.is_empty() => {
                eprintln!("{}", strings::get("error.no_drive"));
            }
            _ => eprintln!("{}", crate::pipe::fmt_err(&e)),
        }
        crate::cli_entry::exit(1);
    });

    report_session(session, &out, verbose, full, basic, &keys);
}

// The sources `info`'s drive scan may ask for a host certificate: on `-v` those of a rip, for
// the Volume ID a locked drive gives only then. Without `-v` none: a fast keyless scan.
fn scan_sources(keys: &crate::pipe::KeyConfig, verbose: bool) -> crate::rip_keys::Sources {
    match verbose {
        true => crate::pipe::cert_sources(keys),
        false => Vec::new(),
    }
}

// Scan an opened session and print the report. Split from `run` so tests can drive a fake.
pub(crate) fn report_session(
    mut session: libfreemkv::DiscSession,
    out: &Output,
    verbose: bool,
    full: bool,
    basic: bool,
    keys: &crate::pipe::KeyConfig,
) {
    // Reads PGS streams to detect forced subtitles from content, matching a rip's
    // muxer. Gated to verbose: it needs AACS keys for encrypted UHD subtitles and
    // reads the clip (slow) — keyless `info` stays fast, using vendor-label forced.
    let scan_opts = ScanOptions {
        probe_forced_subtitles: verbose,
        ..Default::default()
    };
    if let Err(e) = session.scan(scan_opts) {
        eprintln!(
            "{}",
            strings::fmt(
                "error.scan_failed",
                &[("detail", &crate::pipe::fmt_err(&e))]
            )
        );
        crate::cli_entry::exit(1);
    }
    // Decompose the session into the owned disc + drive the rest of this command
    // already worked with, so downstream rendering is untouched.
    let Some(disc) = session.take_disc() else {
        eprintln!(
            "{}",
            strings::fmt(
                "error.scan_failed",
                &[(
                    "detail",
                    &crate::pipe::fmt_err(&libfreemkv::Error::NoStreams)
                )]
            )
        );
        crate::cli_entry::exit(1);
    };
    // into_drive is fallible: stage_drive_as_reader moves the drive out, so an
    // empty slot is reachable through ordinary API use. Match the local style
    // the session open above uses.
    let mut drive = session.into_drive().unwrap_or_else(|e| {
        eprintln!("{}", crate::pipe::fmt_err(&e));
        crate::cli_entry::exit(1);
    });

    // Disc title
    if let Some(ref title) = disc.meta_title {
        out.raw(
            Normal,
            &format!("{}: {}", strings::get("disc.disc"), sanitize(title)),
        );
    } else if !disc.volume_id.is_empty() {
        out.raw(
            Normal,
            &format!(
                "{}: {}",
                strings::get("disc.disc"),
                sanitize(&format_volume_id(&disc.volume_id))
            ),
        );
    }

    // Format and capacity. An unclassified disc must NOT masquerade as Blu-ray
    // — report it distinctly so data/future/unknown discs aren't misread.
    let format = freemkv::engine::format_name(&disc.format);
    let gb = disc.capacity_bytes as f64 / 1_000_000_000.0; // decimal GB, matches disc-marketed capacity
    out.raw(
        Normal,
        &format!(
            "{}: {} ({}L, {:.1} GB)",
            strings::get("disc.format"),
            format,
            disc.layers,
            gb
        ),
    );
    for line in freemkv::engine::layer_lines(&disc) {
        out.raw(Normal, &line);
    }
    emit_encryption_line(out, &disc);

    // Report the unlocker that actually handled this rip. Keep the matrix as the
    // source of truth, but do not expose the internal capability list here.
    out.raw(Normal, &unlocker_line(&disc.unlocker_matrix(&drive)));

    // Verbose: hardware/disc facts, blank line, then the AACS crypto block. Key
    // resolution runs only here (`-v`): sample ciphertext from the live drive and
    // resolve under the key flags, so the crypto block shows a real unit-key set.
    if verbose {
        let status = if disc.aacs.is_some() {
            crate::pipe::resolve_info_keys(&mut drive, &disc, keys, out)
        } else {
            None
        };

        // Named as everywhere else (OS name, then `VENDOR MODEL (rev FW)`). INQUIRY strings
        // are untrusted firmware bytes, so control characters are stripped.
        let path = drive.device_path().to_string();
        let name = libfreemkv::drive_info(&path)
            .map(|d| sanitize(d.name()))
            .unwrap_or_else(|| sanitize(&path));
        out.raw(
            Normal,
            &format!(
                "Drive: {name}  {} {} (rev {})",
                sanitize(drive.drive_id.vendor_id.trim()),
                sanitize(drive.drive_id.product_id.trim()),
                sanitize(drive.drive_id.product_revision.trim())
            ),
        );
        if name != sanitize(&path) {
            out.raw(Normal, &format!("Device: {}", sanitize(&path)));
        }
        out.raw(Normal, &format!("Region: {}", region_name(&disc.region)));

        if let Some(ref aacs) = disc.aacs {
            emit_aacs_block(out, aacs, status.as_ref());
            let facts = disc.aacs_facts(&mut drive).unwrap_or_default();
            // Last of all reads: its login ends the one that the scan made.
            let certs = ScanOptions {
                key_sources: scan_sources(keys, verbose),
                ..Default::default()
            };
            let serial = disc.read_media_serial(&mut drive, &certs);
            for line in facts_lines(&facts, serial.as_ref()) {
                out.raw(Normal, &line);
            }
        } else if let Some(e) = &disc.aacs_error {
            out.raw(Normal, &crate::pipe::fmt_err(e));
        }
    }

    // Release the drive fd before printing titles
    drive.close();

    out.blank(Normal);

    print_titles(out, &disc, full, verbose, basic);
}

/// The report's `Unlocker:` line, in the active locale.
pub(crate) fn unlocker_line(matrix: &[(&'static str, bool)]) -> String {
    let name = match matched_unlocker(matrix) {
        Some(name) => name.to_string(),
        None => strings::get_or("disc.unlocker_none", "none"),
    };
    strings::fmt_or("disc.unlocker", "Unlocker: {name}", &[("name", &name)])
}

/// Print a full, localized title list for an already-scanned `Disc` using a
/// fresh `Normal`-level `Output`. This is the entry point for callers that have
/// a scanned disc but no `Output`/verbosity context of their own — notably the
/// `info iso://` path, which scans an ISO **keylessly** (no AACS key needed to
/// list titles) and reuses the exact per-title formatting the drive (`disc://`)
/// path produces: duration, size, clip count, and video/audio/subtitle streams.
///
/// `full` shows every title (otherwise the first 5, with a "+N more" footer).
/// `facts` are those of an AACS disc, for `-v`.
pub(crate) fn print_disc_titles(disc: &Disc, facts: Option<&AacsFacts>, flags: &InfoFlags) {
    let out = Output::new(flags.verbose, flags.quiet);
    let full = flags.full;
    // iso:// is keyless, but format/MKB generation are read at scan time, so state
    // the encryption generation with the SAME renderer the drive path uses
    // (`emit_encryption_line`) — no duplicated match. Unencrypted discs print no line.
    if emit_encryption_line(&out, disc) {
        // The keydb lookup key, read from the image without any key.
        if let Some(aacs) = disc.aacs.as_ref().filter(|a| !a.disc_hash.is_empty()) {
            out.raw(Normal, &format!("Disc hash: {}", aacs.disc_hash));
        }
        for line in facts.map(|f| facts_lines(f, None)).unwrap_or_default() {
            out.raw(Normal, &line);
        }
        out.blank(Normal);
    }
    print_titles(&out, disc, full, flags.verbose, flags.basic);
}

// Shared renderer for `run` (drive scan) and `print_disc_titles` (ISO scan):
// builds lines via `title_lines` then emits them through `out` at `Normal`.
fn print_titles(out: &Output, disc: &Disc, full: bool, verbose: bool, basic: bool) {
    for line in title_lines(disc, full, verbose, basic) {
        out.raw(Normal, &line);
    }
}

// Pure formatter: builds the localized title-list as lines (empty = blank
// separator), no I/O, so it's unit-testable against a synthetic `Disc`. The
// single source of truth for `disc://` and `iso://` per-title layout.
fn title_lines(disc: &Disc, full: bool, verbose: bool, basic: bool) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();

    if disc.titles.is_empty() {
        lines.push(strings::get("disc.no_titles"));
        return lines;
    }

    lines.push(strings::get("disc.titles"));
    lines.push(String::new());

    let max_titles = if full { disc.titles.len() } else { 5 };

    // Stream rows align to one shared indent, derived from the widest of the three
    // (localized) labels, so layout holds for any locale instead of hardcoding
    // English widths. Labels don't vary per title, so compute once; skipped in `--basic`.
    let indent = if basic {
        0
    } else {
        [
            strings::get("disc.video"),
            strings::get("disc.audio"),
            strings::get("disc.subtitle"),
        ]
        .iter()
        .map(|l| label_indent(l))
        .max()
        .unwrap_or(17)
    };

    for (idx, title) in disc.titles.iter().take(max_titles).enumerate() {
        // Truncate to whole seconds once, then split with integer math — exact
        // and avoids float-precision display artifacts on the h/m breakdown.
        let total_secs = title.duration_secs as u64;
        let hours = total_secs / 3600;
        let mins = (total_secs % 3600) / 60;
        let gb = title.size_bytes as f64 / 1_000_000_000.0; // decimal GB, matches disc-marketed capacity
        // Only a Blu-ray title is made of clips; a DVD or HD DVD title would read "0 clips".
        let clips = match title.clips.len() {
            0 => String::new(),
            1 => format!("  1 {}", strings::get("disc.clip")),
            n => format!("  {n} {}", strings::get("disc.clips")),
        };

        lines.push(format!(
            "  {:2}. {:14}  {:2}h {:02}m  {:>5.1} GB{}",
            idx + 1,
            sanitize(&title.playlist),
            hours,
            mins,
            gb,
            clips
        ));

        if basic {
            continue;
        }

        let streams = title.streams.iter();
        let videos = streams.clone().filter_map(|s| match s {
            Stream::Video(v) => Some(format_video(v, verbose)),
            _ => None,
        });
        let audios = streams.clone().filter_map(|s| match s {
            Stream::Audio(a) => Some(format_audio(a, verbose)),
            _ => None,
        });
        let subtitles = streams.filter_map(|s| match s {
            Stream::Subtitle(s) => Some(format_subtitle(s, verbose)),
            _ => None,
        });
        let numbered = |(i, row): (usize, String)| format!("{}. {row}", i + 1);
        push_group(&mut lines, "disc.video", indent, videos);
        push_group(
            &mut lines,
            "disc.audio",
            indent,
            audios.enumerate().map(numbered),
        );
        push_group(
            &mut lines,
            "disc.subtitle",
            indent,
            subtitles.enumerate().map(numbered),
        );

        lines.push(String::new());
    }

    if disc.titles.len() > max_titles {
        lines.push(strings::fmt(
            "disc.more_titles",
            &[("count", &(disc.titles.len() - max_titles).to_string())],
        ));
        lines.push(String::new());
    }

    lines
}

// The rows of one kind of stream under its label, after a blank line; nothing without any.
fn push_group(
    lines: &mut Vec<String>,
    label: &str,
    indent: usize,
    rows: impl Iterator<Item = String>,
) {
    for (i, row) in rows.enumerate() {
        if i == 0 {
            lines.push(String::new());
            lines.push(format!(
                "{}{row}",
                label_prefix(&strings::get(label), indent)
            ));
        } else {
            lines.push(format!("{:indent$}{row}", ""));
        }
    }
}

// Column where a stream's value starts: 6-space lead + label + colon + gap.
// Max across Video/Audio/Subtitle labels reproduces the old hardcoded English
// layout (col 17) while staying correct for wider localized labels.
fn label_indent(label: &str) -> usize {
    6 + label.chars().count() + 1 + 2
}

/// First-line prefix for a stream group: 6-space lead, the label, a colon, then
/// padding so the value text begins exactly at `indent`.
fn label_prefix(label: &str, indent: usize) -> String {
    let head = format!("      {}:", label);
    let pad = indent.saturating_sub(head.chars().count());
    format!("{head}{:pad$}", "", pad = pad)
}

// ── Formatting ──────────────────────────────────────────────────────────────

fn format_video(v: &VideoStream, verbose: bool) -> String {
    let mut parts = vec![codec_name(v.codec).to_string(), v.resolution.to_string()];
    if v.frame_rate != libfreemkv::FrameRate::Unknown {
        parts.push(format!("{}fps", v.frame_rate));
    }
    if v.hdr != HdrFormat::Sdr {
        parts.push(v.hdr.name().to_string());
    }
    if v.color_space == ColorSpace::Bt2020 {
        parts.push("BT.2020".into());
    }
    // A secondary Dolby Vision video stream is the enhancement layer (the
    // library no longer carries the English descriptor — it's localized here).
    if v.secondary && v.hdr == HdrFormat::DolbyVision {
        parts.push(strings::get("disc.dolby_vision_el"));
    } else if v.secondary && !v.label.is_empty() {
        parts.push(sanitize(&v.label));
    }
    if verbose {
        parts.push(format!("[PID 0x{:04X}]", v.pid));
    }
    parts.join(" ")
}

fn format_audio(a: &AudioStream, verbose: bool) -> String {
    let lang = lang_name(&a.language);
    let codec = codec_name(a.codec);
    let mut s = format!("{} {} {}", lang, codec, a.channels);
    if verbose {
        s.push_str(&format!(" {} [PID 0x{:04X}]", a.sample_rate, a.pid));
    }

    let tags = strings::audio_tags(a);
    if !tags.is_empty() {
        s.push_str(&format!(" ({})", tags.join(", ")));
    }
    s
}

fn format_subtitle(s: &SubtitleStream, verbose: bool) -> String {
    let lang = lang_name(&s.language);
    let mut tags: Vec<String> = Vec::new();
    if s.forced {
        tags.push(strings::get("disc.forced"));
    }
    if let Some(key) = qualifier_key(s.qualifier) {
        tags.push(strings::get(key));
    }
    let mut line = if tags.is_empty() {
        lang.to_string()
    } else {
        format!("{} ({})", lang, tags.join(", "))
    };
    if verbose {
        line.push_str(&format!(" [PID 0x{:04X}]", s.pid));
    }
    line
}

/// The encryption-status line to render for a disc.
#[derive(Debug, PartialEq, Eq)]
enum EncLabel {
    /// CSS (DVD) — resolved or a CSS disc whose key crack failed.
    Css,
    /// AACS with a generation label (BD / UHD / FMTS).
    Aacs(String),
    /// Encrypted, but neither CSS nor a known AACS carrier resolved.
    GenericAacs,
}

fn emit_encryption_line(out: &Output, disc: &Disc) -> bool {
    match encryption_label(disc) {
        Some(EncLabel::Css) => out.print(Normal, "disc.css_encrypted"),
        Some(EncLabel::Aacs(label)) => out.raw(Normal, &format!("{label} encrypted")),
        Some(EncLabel::GenericAacs) => out.print(Normal, "disc.aacs_encrypted"),
        None => return false,
    }
    if let Some(aacs) = &disc.aacs {
        let word = freemkv::engine::bus_encryption_word(aacs);
        out.raw(Normal, &format!("Bus Encryption Required: {word}"));
    }
    true
}

// `None` for an unencrypted disc; the library's label rendered (CSS wins over AACS, and
// encryption on no known AACS carrier stays generic).
fn encryption_label(disc: &Disc) -> Option<EncLabel> {
    match disc.protection_label() {
        libfreemkv::ProtectionLabel::Clear => None,
        libfreemkv::ProtectionLabel::Css => Some(EncLabel::Css),
        libfreemkv::ProtectionLabel::Aacs { major, minor } => {
            Some(EncLabel::Aacs(format!("AACS {major}.{minor}")))
        }
        _ => Some(EncLabel::GenericAacs),
    }
}

/// Human-readable region: "Region-free", the Blu-ray region letters (e.g.
/// "A/B/C"), the DVD region numbers (e.g. "1, 2"; "None" when every region is
/// prohibited), or "Unknown" when the disc records none a scan can read.
fn region_name(region: &DiscRegion) -> String {
    match region {
        DiscRegion::Free => "Region-free".to_string(),
        DiscRegion::BluRay(rs) if rs.is_empty() => "Region-free".to_string(),
        DiscRegion::Dvd(rs) if rs.is_empty() => "None".to_string(),
        DiscRegion::BluRay(rs) => rs
            .iter()
            .map(|r| match r {
                BdRegion::A => "A",
                BdRegion::B => "B",
                BdRegion::C => "C",
            })
            .collect::<Vec<_>>()
            .join("/"),
        DiscRegion::Dvd(rs) => rs
            .iter()
            .map(|r| r.to_string())
            .collect::<Vec<_>>()
            .join(", "),
        DiscRegion::Unknown => "Unknown".to_string(),
    }
}

/// The `info -v` AACS crypto block: MKB, disc hash, VID, and the resolved set's source and
/// key count (KU §3.3: `info` reads the set's `status()`); `None` when it refused.
fn emit_aacs_block(
    out: &Output,
    aacs: &libfreemkv::AacsState,
    status: Option<&libfreemkv::keys::KeySetStatus>,
) {
    out.blank(Normal);
    // The crypto block leads with the MKB generation.
    if let Some(version) = aacs.mkb_version {
        out.raw(Normal, &format!("MKB v{version}"));
    }
    out.raw(Normal, &format!("Disc hash: {}", aacs.disc_hash));
    // Volume ID (from the SCSI AACS handshake). Absent on an ISO scan
    // (no handshake) — the 16 bytes stay zero there, so only show it
    // when the disc actually yielded one.
    if aacs.volume_id.iter().any(|&b| b != 0) {
        out.raw(Normal, &format!("VID: 0x{}", hex_bytes(&aacs.volume_id)));
    }
    // Keys: source + count only. Key bytes never render — this output is pasted into
    // public bug reports.
    let origin = status.and_then(|s| s.origin).unwrap_or("none");
    let proven = status.map_or(0, |s| s.proven);
    out.raw(Normal, &format!("Keys: {origin} ({proven} unit keys)"));
    if let Some(note) = status.and_then(crate::rip_keys::best_effort_note) {
        out.raw(Normal, &note);
    }
}

/// What an AACS disc says about itself, one line for each thing it has. The serial number
/// can identify the user's copy of the disc: it goes to this output and nowhere else.
fn facts_lines(facts: &AacsFacts, serial: Option<&MediaSerial>) -> Vec<String> {
    let hex = |bytes: &[u8]| format!("0x{}", hex_bytes(bytes));
    // CPS units with the same flags share their lines.
    let mut sets: Vec<(Vec<String>, Vec<String>)> = Vec::new();
    for (unit, flags) in &facts.copy_flags {
        let texts = copy_lines(flags.as_ref());
        match sets.iter_mut().find(|set| set.0 == texts) {
            Some(set) => set.1.push(unit.to_string()),
            None => sets.push((texts, vec![unit.to_string()])),
        }
    }
    let differ = sets.len() > 1;
    let mut lines = Vec::new();
    for (texts, units) in sets {
        let units = match differ {
            true => format!(" [CPS {}]", units.join(", ")),
            false => String::new(),
        };
        lines.extend(texts.iter().map(|text| format!("{text}{units}")));
    }
    if let Some(id) = &facts.content_cert_id {
        lines.push(strings::fmt("disc.aacs_certificate", &[("id", &hex(id))]));
    }
    if let Some(hash) = &facts.bdj_root_hash {
        lines.push(strings::fmt("disc.aacs_bdj_root", &[("hash", &hex(hash))]));
    }
    for (key, list) in [
        ("disc.aacs_revoked_hosts", &facts.revoked_hosts),
        ("disc.aacs_revoked_drives", &facts.revoked_drives),
    ] {
        if let Some(list) = list {
            let (count, version) = (list.entries.to_string(), list.version.to_string());
            lines.push(strings::fmt(
                key,
                &[("count", &count), ("version", &version)],
            ));
        }
    }
    if let Some(MediaSerial(serial)) = serial {
        lines.push(strings::fmt(
            "disc.aacs_serial",
            &[("serial", &hex(serial))],
        ));
    }
    lines
}

/// The copy control flags of one CPS unit; `None` for one whose flags are not known.
fn copy_lines(flags: Option<&BasicCci>) -> Vec<String> {
    let Some(flags) = flags else {
        return vec![strings::get("disc.aacs_copy_unknown")];
    };
    let mut lines = vec![strings::get(match flags.copy_control {
        CopyControl::Free if flags.epn => "disc.aacs_copy_encrypted",
        CopyControl::Free => "disc.aacs_copy_free",
        CopyControl::NoMoreCopies => "disc.aacs_copy_no_more",
        CopyControl::OneGeneration => "disc.aacs_copy_once",
        CopyControl::Never => "disc.aacs_copy_never",
    })];
    if flags.digital_only {
        lines.push(strings::get("disc.aacs_analog_none"));
    } else {
        if flags.image_constraint {
            lines.push(strings::get("disc.aacs_analog_reduced"));
        }
        // 4 and 5 are reserved.
        if matches!(flags.analog_protection, 1..=3 | 6..=7) {
            lines.push(strings::get("disc.aacs_analog_protected"));
        }
    }
    if flags.enhanced_titles > 0 {
        let count = flags.enhanced_titles.to_string();
        lines.push(strings::fmt(
            "disc.aacs_server_titles",
            &[("count", &count)],
        ));
    }
    lines
}

/// Lower-case hex of a byte slice, no separators (for VID / hash-style fields).
fn hex_bytes(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut acc, b| {
        let _ = write!(acc, "{b:02x}");
        acc
    })
}

/// Map `LabelQualifier` to its locale string key. `Forced` is rendered via
/// `disc.forced` from the existing forced flag, so we skip it here.
fn qualifier_key(q: LabelQualifier) -> Option<&'static str> {
    match q {
        LabelQualifier::Sdh => Some("stream.qualifier.sdh"),
        LabelQualifier::DescriptiveService => Some("stream.qualifier.descriptive_service"),
        LabelQualifier::None | LabelQualifier::Forced => None,
    }
}

fn codec_name(c: Codec) -> String {
    match c {
        Codec::Ac3 => "DD".into(),
        Codec::Ac3Plus => "DD+".into(),
        Codec::DvdSub => "DVD Sub".into(),
        Codec::Unknown(ct) => format!("0x{:02x}", ct),
        other => other.name().into(),
    }
}

fn lang_name(code: &str) -> String {
    if code.is_empty() {
        return "?".to_string();
    }
    // The engine's table knows every form of a code, such as a Blu-ray's `ger` for `deu`.
    let known = freemkv_engine::canonical_language_code(code);
    isolang::Language::from_639_3(known.as_deref().unwrap_or(code))
        .map(|l| l.to_name().to_string())
        // An unrecognized code falls back to the raw on-disc bytes; sanitize it,
        // as these come from an untrusted MPLS/IFO language field and could carry
        // terminal-escape sequences (same defense as the other printed fields).
        .unwrap_or_else(|| sanitize(code))
}

fn format_volume_id(vol_id: &str) -> String {
    vol_id
        .replace('_', " ")
        .split_whitespace()
        .map(|w| {
            let mut c = w.chars();
            match c.next() {
                Some(ch) => format!("{}{}", ch.to_uppercase(), c.as_str().to_lowercase()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
#[path = "disc_info_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "disc_info_session_tests.rs"]
mod session_tests;
