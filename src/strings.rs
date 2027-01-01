// freemkv — i18n string loader. MIT — freemkv project.

// Loader lives in the shared `freemkv-i18n` crate (reused by `autorip`); this
// is a thin re-export so existing call sites keep working unchanged.
pub use freemkv_i18n::*;

/// A catalog string with a compiled-in English fallback, for keys this crate
/// knows that the pinned `freemkv-i18n` tag does not ship yet.
///
/// `freemkv_i18n::get` answers a catalog miss by returning the dotted path
/// itself, which is right for a translator and wrong for a user; `get_or`
/// returns `english` instead whenever `key` did not resolve. Once the key
/// ships in a tagged catalog, the `english` argument stops being reachable
/// and the call can collapse to a plain [`get`].
pub fn get_or(key: &str, english: &str) -> String {
    match get(key) {
        s if s == key => english.to_string(),
        s => s,
    }
}

/// [`get_or`] with `{placeholder}` substitution — the fallback half of
/// [`fmt`]. The substitution runs on whichever text won, so the English
/// stopgap and the translation take the same arguments and cannot drift.
pub fn fmt_or(key: &str, english: &str, args: &[(&str, &str)]) -> String {
    let mut s = get_or(key, english);
    for (name, value) in args {
        s = s.replace(&format!("{{{name}}}"), value);
    }
    s
}

/// A catalog string about a path (`{path}`).
pub fn path_text(key: &str, path: &std::path::Path) -> String {
    fmt(key, &[("path", &path.display().to_string())])
}

/// [`path_text`] with why it failed (`{error}`).
pub fn path_io_error(key: &str, path: &std::path::Path, error: &dyn std::fmt::Display) -> String {
    fmt(
        key,
        &[
            ("path", &path.display().to_string()),
            ("error", &error.to_string()),
        ],
    )
}

/// `one` when `n` is 1, else `many`: the noun after a count, so a message reads
/// "1 title" and "2 titles" rather than "title(s)".
#[allow(dead_code)]
pub fn plural<'a>(n: usize, one: &'a str, many: &'a str) -> &'a str {
    if n == 1 { one } else { many }
}

/// Localized sentence for an engine selection-review reason. Exhaustive over the engine's
/// enum, so a new reason fails to compile until it has text.
// The GUI and server render reviews; the CLI binary compiles this module but has none to show.
#[allow(dead_code)]
pub fn review_reason_text(reason: freemkv_engine::SelectionReviewReason) -> String {
    use freemkv_engine::SelectionReviewReason as R;
    let english = match reason {
        R::MissingEpisodeRoster => "the disc has no authored episode list",
        R::IncompleteEpisodeRoster => "the disc's authored episode list is incomplete",
        R::ConflictingEpisodeRoster => "the disc's authored episode lists conflict",
        R::InvalidEpisodeRoster => "the disc's authored episode list is invalid",
    };
    get_or(
        &format!(
            "error.selection_review_reason.{}",
            reason.key().replace('-', "_")
        ),
        english,
    )
}

/// The one rendering of a selection that needs review: `E9086 <localized reason>`.
#[allow(dead_code)]
pub fn selection_review_text(review: &freemkv_engine::SelectionReview) -> String {
    format!(
        "E{} {}",
        libfreemkv::error::E_SELECTION_REVIEW_REQUIRED,
        review_reason_text(review.reason)
    )
}

// Lives here (not in `engine`) because this is the only module both the CLI
// (`disc_info`) and `engine` compile — putting it in `engine` broke the
// Linux CLI build, since `engine` is macOS-only under `main.rs`.
/// Strip control/escape characters from untrusted on-disc metadata (volume
/// label, title name, stream labels) before it is displayed.
///
/// Distinct from `engine::sanitize_label`, which makes a label safe as a
/// filename component and is lossier on purpose. This one removes only what
/// cannot be safely rendered, so a Japanese or Cyrillic label survives whole.
pub fn sanitize_display(s: &str) -> String {
    s.chars().filter(|&c| !is_unsafe_display_char(c)).collect()
}

/// Characters to strip before display: C0/C1 controls (including ESC, and the
/// newlines that would let a crafted disc forge a whole log line) AND the
/// Unicode format (Cf) characters `char::is_control()` misses —
/// bidirectional overrides/isolates (U+202A-202E, U+2066-2069), zero-width
/// spaces/joiners (U+200B-200F, U+2060-2064) and the BOM (U+FEFF), which can
/// reorder or hide how the rest of a line renders.
pub fn is_unsafe_display_char(c: char) -> bool {
    c.is_control()
        || matches!(c,
            '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}')
}

/// The catalog key of an audio track's purpose; `None` for a normal track, which shows no tag.
pub fn purpose_key(p: libfreemkv::LabelPurpose) -> Option<&'static str> {
    use libfreemkv::LabelPurpose as P;
    match p {
        P::Commentary => Some("stream.purpose.commentary"),
        P::Descriptive => Some("stream.purpose.descriptive"),
        P::Score => Some("stream.purpose.score"),
        P::Ime => Some("stream.purpose.ime"),
        P::Normal => None,
    }
}

/// What sets an audio track apart: its purpose, "secondary" and the library's label (codec or
/// variant, no English in it).
pub fn audio_tags(a: &libfreemkv::AudioStream) -> Vec<String> {
    let purpose = purpose_key(a.purpose).map(get);
    let secondary = a.secondary.then(|| get("stream.secondary"));
    let label = (!a.label.is_empty()).then(|| sanitize_display(&a.label));
    [purpose, secondary, label].into_iter().flatten().collect()
}

/// One line per stream: `info` of a stream file, and the note before a mux. Labels and
/// languages come from the disc, so each is sanitized.
pub fn stream_info_lines(streams: &[libfreemkv::Stream], indent: &str) -> Vec<String> {
    use libfreemkv::Stream;
    let tagged = |tags: Vec<String>| match tags.is_empty() {
        true => String::new(),
        false => format!(" — {}", tags.join(", ")),
    };
    let (mut audio, mut subtitle) = (0, 0);
    let line = |s: &Stream| match s {
        Stream::Video(v) => {
            let label = (!v.label.is_empty()).then(|| sanitize_display(&v.label));
            let label = tagged(label.into_iter().collect());
            format!("{indent}{} {}{label}", v.codec, v.resolution)
        }
        Stream::Audio(a) => {
            audio += 1;
            let (language, tags) = (sanitize_display(&a.language), tagged(audio_tags(a)));
            format!(
                "{indent}{audio}. {} {} {language}{tags}",
                a.codec, a.channels
            )
        }
        Stream::Subtitle(s) => {
            subtitle += 1;
            format!(
                "{indent}{subtitle}. {} {}",
                s.codec,
                sanitize_display(&s.language)
            )
        }
    };
    streams.iter().map(line).collect()
}

/// A running time as `H:MM:SS`.
pub fn fmt_dur(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    format!("{}:{:02}:{:02}", s / 3600, (s % 3600) / 60, s % 60)
}

/// How much playing time a loss amounts to.
pub fn fmt_damage_time(secs: f64) -> String {
    if secs >= 3600.0 {
        format!("{:.1}h", secs / 3600.0)
    } else if secs >= 60.0 {
        format!("{:.0}m", secs / 60.0)
    } else if secs >= 1.0 {
        format!("{:.0}s", secs)
    } else if secs >= 0.01 {
        format!("{:.2}s", secs)
    } else {
        format!("{:.0}ms", secs * 1000.0)
    }
}

/// Whether a typed presentation language is usable: blank (no preference) or a language tag
/// title selection understands. `all` and `none` are audio/subtitle words; as ISO 639-3 `all`
/// is "Allar", so both are refused here.
#[allow(dead_code)]
pub fn is_presentation_language(tag: &str) -> bool {
    let t = tag.trim();
    t.is_empty()
        || (!t.eq_ignore_ascii_case("all")
            && !t.eq_ignore_ascii_case("none")
            // ISO 639-2 special codes: not languages a title can be in.
            && !["und", "mul", "zxx", "mis"]
                .iter()
                .any(|c| t.eq_ignore_ascii_case(c))
            && freemkv_engine::is_language_tag(t))
}

/// The refusal text for a presentation language that is not a language. Not `E9083`: its
/// `all/none` advice does not apply to this field.
#[allow(dead_code)]
pub fn presentation_language_unknown(value: &str) -> String {
    fmt_or(
        "error.presentation_language_unknown",
        "Unknown presentation language \"{value}\". Use an ISO 639 language code such as en, de or fra.",
        &[("value", &sanitize_display(value))],
    )
}

/// The refusal text for a value of `option` (as typed, `--flag`) that is not a language.
#[allow(dead_code)]
pub fn option_language_unknown(option: &str, value: &str) -> String {
    fmt_or(
        "error.option_language_unknown",
        "Unknown language \"{value}\" for {option}. Use an ISO 639 language code such as en, de or fra.",
        &[("option", option), ("value", &sanitize_display(value))],
    )
}

/// A drive's `VENDOR MODEL (rev FW)`, control characters replaced. One form in every locale:
/// the GUI saves [`drive_display`] as the preferred drive, so it must not change with language.
// The GUI and server name drives; the CLI binary compiles this module but has none to show.
#[allow(dead_code)]
pub fn drive_label(d: &libfreemkv::DriveInfo) -> String {
    let printable = |s: &str| -> String {
        s.chars()
            .map(|c| {
                if is_unsafe_display_char(c) {
                    '\u{fffd}'
                } else {
                    c
                }
            })
            .collect()
    };
    format!(
        "{} {} (rev {})",
        printable(&d.vendor),
        printable(&d.model),
        printable(&d.firmware)
    )
}

/// `"{name}  {label}"` (two spaces): the OS name and model, which tell identical drives apart.
#[allow(dead_code)]
pub fn drive_display(d: &libfreemkv::DriveInfo) -> String {
    format!("{}  {}", sanitize_display(d.name()), drive_label(d))
}

/// One listing line: [`drive_display`], plus the device path when it differs from the name.
#[allow(dead_code)]
pub fn drive_list_line(d: &libfreemkv::DriveInfo) -> String {
    if d.name() == d.path {
        drive_display(d)
    } else {
        format!("{}  {}", drive_display(d), sanitize_display(&d.path))
    }
}

#[cfg(test)]
#[path = "strings_drive_tests.rs"]
mod drive_tests;
