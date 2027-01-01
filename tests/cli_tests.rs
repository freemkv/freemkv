//! CLI integration tests — run the freemkv binary and check behavior.
//!
//! These tests don't require hardware or disc images. They test error handling,
//! argument parsing, and output formatting.

use std::process::Command;

fn freemkv() -> Command {
    // The assertions read the English catalogue; the child must not pick up
    // the host's language.
    let mut c = Command::new(env!("CARGO_BIN_EXE_freemkv"));
    c.env("LC_ALL", "en_US.UTF-8").env_remove("LANGUAGE");
    c
}

fn combined_output(out: &std::process::Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

// With `stdio://`, stdout is the ripped stream: a message about a wrong flag goes to stderr.
#[test]
fn a_wrong_flag_keeps_a_stdio_stream_clean() {
    let args = ["iso://absent.iso", "stdio://", "--bogus"];
    let out = freemkv().args(args).output().expect("failed to run");
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty(), "{:?}", out.stdout);
    assert!(String::from_utf8_lossy(&out.stderr).contains("--bogus"));
}

// A reader that has gone (`freemkv --help | head -1`) ends the output, not the program.
#[test]
fn a_closed_stdout_is_not_a_panic() {
    let (reader, writer) = std::io::pipe().expect("pipe");
    drop(reader);
    let out = freemkv()
        .arg("--help")
        .stdout(writer)
        .output()
        .expect("ran");
    assert!(out.status.success(), "{out:?}");
}

// An argument that is no text is an error that shows it, not a panic.
#[cfg(unix)]
#[test]
fn an_argument_that_is_not_utf8_is_refused() {
    use std::os::unix::ffi::OsStrExt;
    let arg = std::ffi::OsStr::from_bytes(b"iso://Am\xe9lie.iso");
    let out = freemkv().arg("info").arg(arg).output().expect("ran");
    let combined = combined_output(&out);
    assert_eq!(out.status.code(), Some(1), "{combined}");
    assert!(
        combined.contains("lie.iso") && !combined.contains("panicked"),
        "{combined}"
    );
}

// ── No arguments ────────────────────────────────────────────────────────────

// CLI build only: a bare launch of the app build opens the window (see tests/launch.rs).
#[cfg(not(feature = "gui"))]
#[test]
fn no_args_shows_usage() {
    // Bare invocation prints usage but exits non-zero (2) so a scripted
    // `freemkv; echo $?` sees a failure rather than a false success. Explicit
    // `help`/`--help` is the success path (see `help_shows_usage`).
    let out = freemkv().output().expect("failed to run");
    assert!(!out.status.success());
    assert_eq!(out.status.code(), Some(2));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("freemkv"));
}

#[test]
fn help_shows_usage() {
    let out = freemkv().arg("help").output().expect("failed to run");
    assert!(out.status.success());
}

// A flag the parser ACTS on must be findable in `--help`; the list is written out (not scraped
// from the parser) so adding a flag without documenting it fails here.
#[test]
fn every_flag_the_rip_parser_accepts_is_named_in_the_help() {
    // NOTE ON SCOPE: `--share`/`--mask` are NOT rip-parser flags (they belong
    // to `info`, and `pipe::parse_flags` rejects them) but are listed here
    // because the assertion covers every flag the TOOL accepts in `--help`.
    const FLAGS: &[&str] = &[
        "--title",
        "--audio",
        "--subtitles",
        "--keydb",
        "--key-url",
        "--key-auth",
        "--log-level",
        "--log-file",
        "--quiet",
        "--raw",
        "--multipass",
        "--force",
        "--share",
        "--mask",
    ];
    let out = freemkv().arg("--help").output().expect("failed to run");
    assert!(out.status.success());
    let help = combined_output(&out);
    for f in FLAGS {
        assert!(
            help.contains(f),
            "`{f}` is accepted by the parser but named nowhere in --help"
        );
    }
}

#[test]
fn version_shows_version() {
    let out = freemkv().arg("--version").output().expect("failed to run");
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.trim().chars().next().unwrap().is_ascii_digit());
}

// ── Error handling ──────────────────────────────────────────────────────────

#[test]
fn no_scheme_url_errors() {
    // A schemeless destination is caught up front with clear guidance to add a
    // scheme — never silently turned into a `.unknown` file / `unknown://` URL.
    let out = freemkv()
        .args(["/dev/sr0", "output.mkv"])
        .output()
        .expect("failed to run");
    assert!(!out.status.success());
    let combined = combined_output(&out);
    assert!(
        combined.contains("no URL scheme"),
        "expected schemeless-dest guidance, got: {combined}"
    );
}

#[test]
fn schemeless_dest_with_valid_source_errors() {
    // A valid scheme source but schemeless dest must error clearly, not produce
    // a `name_t1.unknown` file or an `unknown://` URL.
    let out = freemkv()
        .args(["iso:///nonexistent.iso", "/path/out.mkv"])
        .output()
        .expect("failed to run");
    assert!(!out.status.success());
    let combined = combined_output(&out);
    assert!(
        combined.contains("no URL scheme"),
        "expected schemeless-dest guidance, got: {combined}"
    );
    assert!(
        !combined.contains("unknown://") && !combined.contains(".unknown"),
        "must not emit unknown scheme/extension, got: {combined}"
    );
}

#[test]
fn bad_scheme_errors() {
    let out = freemkv()
        .args(["foo://bar", "mkv://out.mkv"])
        .output()
        .expect("failed to run");
    assert!(!out.status.success());
    let combined = combined_output(&out);
    // An unrecognized SOURCE scheme (`foo://`) is caught up front by
    // `preflight_validate`, naming the offending URL. No raw error code
    // may reach the user.
    assert!(
        combined.contains("not a usable source URL") && combined.contains("foo://bar"),
        "expected the source-scheme guidance message, got: {combined}"
    );
    assert!(
        !combined.contains("E9002") && !combined.contains("E90"),
        "raw error code must not leak to the user, got: {combined}"
    );
}

#[test]
fn missing_iso_errors() {
    let out = freemkv()
        .args(["iso:///nonexistent_test_file.iso", "mkv://out.mkv"])
        .output()
        .expect("failed to run");
    assert!(!out.status.success());
}

#[test]
fn nonexistent_drive_errors() {
    let out = freemkv()
        .args(["disc:///dev/sg99", "mkv://out.mkv"])
        .output()
        .expect("failed to run");
    assert!(!out.status.success());
}

#[test]
fn null_input_errors() {
    let out = freemkv()
        .args(["null://", "mkv://out.mkv"])
        .output()
        .expect("failed to run");
    assert!(!out.status.success());
    let combined = combined_output(&out);
    // `fmt_err` renders E9001 (StreamWriteOnly) to English. The `E9001`
    // token is shown as a prefix ahead of the message, not stripped.
    assert!(
        combined.contains("Stream is write-only"),
        "expected the English E9001 message, got: {combined}"
    );
    assert!(
        combined.contains("E9001"),
        "expected the code-forward E9001 token, got: {combined}"
    );
    assert!(
        combined.contains("Error: E9001"),
        "expected the WS2 level+code render, got: {combined}"
    );
}

// ── --raw + mux rejection ───────────────────────────────────────────────────

#[test]
fn raw_into_mkv_is_rejected() {
    // --raw is iso://-output-only (it writes a raw, still-encrypted disc image).
    // A non-ISO mux destination + --raw is rejected up front before any work —
    // no disc/ISO needed. The message names the flag and points at iso://.
    let out = freemkv()
        .args(["disc:///dev/sg99", "mkv://out.mkv", "--raw"])
        .output()
        .expect("failed to run");
    assert!(!out.status.success());
    let combined = combined_output(&out);
    assert!(
        combined.contains("--raw") && combined.contains("iso://"),
        "expected raw-iso-only rejection naming the flag + iso://, got: {combined}"
    );
}

#[test]
fn raw_into_m2ts_is_rejected() {
    let out = freemkv()
        .args(["disc:///dev/sg99", "m2ts://out.m2ts", "--raw"])
        .output()
        .expect("failed to run");
    assert!(!out.status.success());
    let combined = combined_output(&out);
    assert!(
        combined.contains("--raw") && combined.contains("iso://"),
        "expected raw-iso-only rejection naming the flag + iso://, got: {combined}"
    );
}

#[test]
fn multipass_into_mkv_is_rejected() {
    // --multipass is iso://-output-only too (multi-pass recovery writes a disc
    // image with a mapfile). A non-ISO destination + --multipass is a hard,
    // early error — replacing the old silent warn-and-ignore.
    let out = freemkv()
        .args(["disc:///dev/sg99", "mkv://out.mkv", "--multipass"])
        .output()
        .expect("failed to run");
    assert!(!out.status.success());
    let combined = combined_output(&out);
    assert!(
        combined.contains("--multipass") && combined.contains("iso://"),
        "expected multipass-iso-only rejection, got: {combined}"
    );
}

// ── WS3: dropped `-k` short flag (rc.6 — `--keydb` long form only) ──────────

#[test]
fn dropped_short_k_flag_is_rejected_end_to_end() {
    // `-k` was removed; through the real CLI dispatch it must surface the
    // unknown-flag error (naming `-k`) and exit non-zero — never silently
    // consume `keydb.cfg` as a keydb path and proceed against the default.
    let out = freemkv()
        .args(["disc:///dev/sg99", "mkv://out.mkv", "-k", "keydb.cfg"])
        .output()
        .expect("failed to run");
    assert!(!out.status.success());
    let combined = combined_output(&out);
    assert!(
        combined.contains("unknown flag") && combined.contains("-k"),
        "expected unknown-flag error naming -k, got: {combined}"
    );
    // No raw error code leaks (the message is a CLI validation string).
    assert!(
        !combined.contains("E70"),
        "no raw code expected: {combined}"
    );
}

#[test]
fn dropped_device_flag_is_rejected_end_to_end() {
    // Sibling of the `-k` case: `--device` (removed; device now comes via
    // `disc:///dev/sgN`) also took a value, which must be stepped over so the
    // user is told WHICH flag is gone, not handed the bare usage hint.
    let out = freemkv()
        .args(["--device", "/dev/sg99", "disc://", "mkv://out.mkv"])
        .output()
        .expect("failed to run");
    assert!(!out.status.success());
    let combined = combined_output(&out);
    assert!(
        combined.contains("unknown flag") && combined.contains("--device"),
        "expected unknown-flag error naming --device, got: {combined}"
    );
}

// ── WS3: dir:// routing pre-flight (byte-stream source rejected) ────────────

#[test]
fn dir_dest_byte_stream_source_rejected_end_to_end() {
    // A byte-stream source (mkv://) into a dir:// target has no UDF file tree —
    // the CLI must reject it up front with the localized guidance, exit non-zero,
    // and never create the target folder.
    let target = std::env::temp_dir().join(format!("freemkv_ws3_dir_{}", std::process::id()));
    let dest = format!("dir://{}/", target.display());
    let out = freemkv()
        .args(["mkv://in.mkv", &dest])
        .output()
        .expect("failed to run");
    let target_made = target.exists();
    let _ = std::fs::remove_dir_all(&target);
    assert!(!out.status.success());
    let combined = combined_output(&out);
    assert!(
        combined.contains("dir://") && combined.contains("mkv://in.mkv"),
        "expected dir:// source guidance naming the bad source, got: {combined}"
    );
    assert!(
        !target_made,
        "a rejected dir:// source must not create the target folder"
    );
}

#[test]
fn dir_dest_existing_file_rejected_end_to_end() {
    // A dir:// target that is an existing regular FILE must be rejected. Uses
    // auto-detect `disc://` so the cheap dest-file check is reached; explicit
    // `disc:///dev/sgN` would trip the device-reachability gate first.
    let f = std::env::temp_dir().join(format!("freemkv_ws3_isfile_{}", std::process::id()));
    std::fs::write(&f, b"i am a file").unwrap();
    let dest = format!("dir://{}", f.display());
    let out = freemkv()
        .args(["disc://", &dest])
        .output()
        .expect("failed to run");
    let _ = std::fs::remove_file(&f);
    assert!(!out.status.success());
    let combined = combined_output(&out);
    // Match a substring unique to the dir_dest_is_file message (en.json) rather
    // than the broad "file"/"folder" check, so a wrong-reason failure (e.g. a
    // reordered check or a different error string) can't silently pass.
    assert!(
        combined.contains("not a folder"),
        "expected dir:// dest-is-file guidance, got: {combined}"
    );
}

// ── Quiet mode ──────────────────────────────────────────────────────────────

#[test]
fn quiet_mode_suppresses_output() {
    // The same run without -q prints the banner on stdout, so the quiet
    // assertion below can only hold if -q is honoured.
    let loud = freemkv()
        .args(["iso:///nonexistent.iso", "mkv://out.mkv"])
        .output()
        .expect("failed to run");
    assert!(String::from_utf8_lossy(&loud.stdout).contains("freemkv"));
    let out = freemkv()
        .args(["iso:///nonexistent.iso", "mkv://out.mkv", "-q"])
        .output()
        .expect("failed to run");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(!stdout.contains("freemkv"));
}

// ── The destination must never BE the source ────────────────────────────────
// `mkv://Movie.mkv` -> itself used to destroy the copy: sink's `File::create`
// truncated the still-open input. Fix refuses at preflight; tests below use non-media files.

/// One scratch directory per test, removed on drop.
struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let d = std::env::temp_dir().join(format!(
            "freemkv_cli_dest_is_source_{}_{}",
            name,
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("scratch dir");
        Scratch(d)
    }
    fn file(&self, name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let p = self.0.join(name);
        std::fs::write(&p, bytes).expect("write fixture");
        p
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn ripping_a_file_onto_itself_is_refused_end_to_end() {
    const BODY: &[u8] = b"the user's only copy of the movie -- do not truncate me";
    let s = Scratch::new("self");
    for (scheme, name) in [
        ("mkv", "Movie.mkv"),
        ("m2ts", "Movie.m2ts"),
        ("mp4", "Movie.mp4"),
        ("iso", "Disc.iso"),
    ] {
        let p = s.file(name, BODY);
        let url = format!("{scheme}://{}", p.display());
        let out = freemkv()
            .args([&url, &url])
            .output()
            .expect("failed to run");
        let combined = combined_output(&out);
        assert!(
            !out.status.success(),
            "{scheme}://X {scheme}://X exited 0: {combined}"
        );
        assert!(
            combined.contains("overwrite the source"),
            "expected the dest-is-source refusal for {scheme}://, got ({}): {combined}",
            out.status
        );
        // Contents, not existence — a truncated file still exists.
        assert_eq!(
            std::fs::read(&p).expect("the source must still be there"),
            BODY,
            "{scheme}://X {scheme}://X destroyed the source"
        );
    }
}

#[test]
fn ripping_a_file_onto_a_second_spelling_of_itself_is_refused_end_to_end() {
    // `./Movie.mkv` vs `Movie.mkv`: one file, two strings. A string compare
    // accepts this and the rip eats the source.
    const BODY: &[u8] = b"one file, two spellings";
    let s = Scratch::new("spelling");
    let p = s.file("Movie.mkv", BODY);
    std::fs::create_dir_all(s.0.join("sub")).expect("subdir");
    let detour = s.0.join("sub").join("..").join("Movie.mkv");
    let out = freemkv()
        .args([
            format!("mkv://{}", p.display()),
            format!("mkv://{}", detour.display()),
        ])
        .output()
        .expect("failed to run");
    let combined = combined_output(&out);
    assert!(!out.status.success(), "accepted a detoured self-dest");
    assert!(
        combined.contains("overwrite the source"),
        "expected the dest-is-source refusal, got: {combined}"
    );
    assert_eq!(std::fs::read(&p).expect("source survives"), BODY);
}

#[test]
fn two_different_files_are_still_rippable_end_to_end() {
    // The guard must not refuse the ordinary invocation. This source is not
    // real media, so the rip fails LATER — on the demux, with its own error.
    // What matters is that it is not the same-file refusal.
    let s = Scratch::new("distinct");
    let a = s.file("a.mkv", b"not real media, but not the destination either");
    let b = s.0.join("b.mkv");
    let out = freemkv()
        .args([
            format!("mkv://{}", a.display()),
            format!("mkv://{}", b.display()),
        ])
        .output()
        .expect("failed to run");
    let combined = combined_output(&out);
    assert!(
        !combined.contains("overwrite the source"),
        "two different files were refused as the same file: {combined}"
    );
}

// ── `info dir://` — an extracted disc FOLDER ────────────────────────────────
// `cli_entry`'s info dispatch merges `Dir` with `Iso` so a folder enumerates
// like an image via `scan_dir`; pre-merge it fell through, uncovered by any test.

/// A folder that looks like a disc backup: `scan_dir` synthesizes a UDF volume
/// over it, `scan_iso` cannot read it at all. That asymmetry is what makes the
/// selector observable from outside the process.
fn bdmv_folder(s: &Scratch, name: &str) -> std::path::PathBuf {
    let root = s.0.join(name);
    std::fs::create_dir_all(root.join("BDMV").join("PLAYLIST")).expect("BDMV skeleton");
    std::fs::create_dir_all(root.join("BDMV").join("STREAM")).expect("BDMV skeleton");
    root
}

#[test]
fn info_on_a_disc_folder_enumerates_it_like_an_image() {
    let s = Scratch::new("info_dir");
    let root = bdmv_folder(&s, "backup");
    let out = freemkv()
        .args(["info", &format!("dir://{}", root.display())])
        .output()
        .expect("failed to run");
    let combined = combined_output(&out);
    // Exit 0: the folder was scanned. An empty BDMV has no titles, which is a
    // successful listing of zero titles — not a failure to read the folder.
    assert!(
        out.status.success(),
        "info dir:// on a disc folder must succeed, got {:?}: {combined}",
        out.status.code()
    );
    // The title-listing header, i.e. `disc_info::print_disc_titles` ran.
    assert!(
        combined.contains("No titles found"),
        "expected the title listing, got: {combined}"
    );
    // NOT the catch-all this route used to fall through to.
    assert!(
        !combined.contains("Cannot get info"),
        "dir:// fell through to the unsupported-URL arm: {combined}"
    );
}

#[test]
fn info_on_a_disc_folder_uses_scan_dir_not_scan_iso() {
    // The same folder through `iso://` MUST fail: `scan_iso` opens it as a file
    // and cannot. If the `Dir | Iso` arm ever picked one scan for both, the
    // `dir://` case above would fail with exactly this error instead.
    let s = Scratch::new("info_dir_iso");
    let root = bdmv_folder(&s, "backup");
    let out = freemkv()
        .args(["info", &format!("iso://{}", root.display())])
        .output()
        .expect("failed to run");
    assert!(
        !out.status.success(),
        "iso:// on a directory must fail — otherwise the dir:// case above \
         proves nothing about which scan ran"
    );
}

#[test]
fn info_on_a_folder_that_is_not_a_backup_says_so() {
    // An ordinary folder is a clean, specific refusal from `scan_dir` — not the
    // catch-all, and not a panic.
    let s = Scratch::new("info_dir_plain");
    let root = s.0.join("just-a-folder");
    std::fs::create_dir_all(&root).expect("plain dir");
    let out = freemkv()
        .args(["info", &format!("dir://{}", root.display())])
        .output()
        .expect("failed to run");
    let combined = combined_output(&out);
    assert!(!out.status.success(), "got: {combined}");
    assert!(
        combined.contains("not a disc backup"),
        "expected scan_dir's own diagnosis, got: {combined}"
    );
    assert!(
        !combined.contains("Cannot get info"),
        "dir:// fell through to the unsupported-URL arm: {combined}"
    );
}

#[test]
fn info_on_a_disc_folder_rejects_an_unknown_flag() {
    // The route runs the SAME `parse_info_flags` the `disc://` route does, so a
    // typo'd flag exits 1 here too rather than silently producing output that
    // dropped what the user asked for.
    let s = Scratch::new("info_dir_flag");
    let root = bdmv_folder(&s, "backup");
    let out = freemkv()
        .args(["info", &format!("dir://{}", root.display()), "--bogus"])
        .output()
        .expect("failed to run");
    let combined = combined_output(&out);
    assert!(!out.status.success(), "got: {combined}");
    assert!(
        combined.contains("--bogus"),
        "the rejection must name the flag, got: {combined}"
    );
}

// `info iso:// | dir:// --share` parses its flags like `disc:// --share`: an unknown
// flag exits 1 naming it, and `--help` prints help instead of capturing.
#[test]
fn info_share_on_a_folder_rejects_an_unknown_flag() {
    let s = Scratch::new("info_share_flag");
    let root = bdmv_folder(&s, "backup");
    let out = freemkv()
        .current_dir(&s.0)
        .args([
            "info",
            &format!("dir://{}", root.display()),
            "--share",
            "--bogus",
        ])
        .output()
        .expect("failed to run");
    let combined = combined_output(&out);
    assert_eq!(out.status.code(), Some(1), "got: {combined}");
    assert!(
        combined.contains("--bogus"),
        "must name the flag: {combined}"
    );
    assert!(!s.0.join("disc-profile-backup").exists(), "captured anyway");
}

#[test]
fn info_share_on_a_folder_honours_help() {
    let s = Scratch::new("info_share_help");
    let root = bdmv_folder(&s, "backup");
    let out = freemkv()
        .current_dir(&s.0)
        .args([
            "info",
            &format!("dir://{}", root.display()),
            "--share",
            "--help",
        ])
        .output()
        .expect("failed to run");
    let combined = combined_output(&out);
    assert!(out.status.success(), "got: {combined}");
    assert!(
        combined.contains("--share"),
        "expected the help text: {combined}"
    );
    assert!(!s.0.join("disc-profile-backup").exists(), "captured anyway");
}

#[test]
fn presentation_language_diagnostic_cannot_inject_terminal_controls() {
    let out = freemkv()
        .args([
            "iso://unused.iso",
            "mkv://unused.mkv",
            "--presentation-language",
            "xx\u{1b}[31m\r\nforged\t\u{7f}\u{85}\u{202e}\u{2066}\u{2069}",
        ])
        .output()
        .expect("failed to run");
    let combined = combined_output(&out);
    assert_eq!(out.status.code(), Some(1), "{combined:?}");
    assert!(
        combined.contains("Unknown presentation language \"xx[31mforged\""),
        "{combined:?}"
    );
    assert!(
        !combined
            .trim_end_matches('\n')
            .chars()
            .any(freemkv::strings::is_unsafe_display_char),
        "{combined:?}"
    );
}

// `--presentation-language` is checked as the flag is read; it is a title selection flag,
// so a stream source (no titles) refuses it like -t/-a/-s.
#[test]
fn presentation_language_is_validated_and_needs_no_scan() {
    let s = Scratch::new("presentation");
    let iso = s.file("junk.iso", b"not a disc image");
    let mkv = s.0.join("out.mkv");
    let run = |language: &str| {
        freemkv()
            .args([
                format!("iso://{}", iso.display()),
                format!("mkv://{}", mkv.display()),
                "--presentation-language".into(),
                language.into(),
            ])
            .output()
            .expect("failed to run")
    };
    let bad = run("xx");
    let combined = combined_output(&bad);
    assert_ne!(bad.status.code(), Some(0), "{combined}");
    assert!(
        combined.contains("Unknown presentation language \"xx\"") && !combined.contains("E9083"),
        "{combined}"
    );
    // On an image the keyless scan cannot read, the flag is not what fails.
    let combined = combined_output(&run("de"));
    assert!(combined.contains("E6020"), "{combined}");
    // A stream source has no titles, so the flag is refused like -t/-a/-s.
    let stream = freemkv()
        .args([
            "m2ts://in.m2ts".to_string(),
            format!("mkv://{}", mkv.display()),
            "--presentation-language".into(),
            "de".into(),
        ])
        .output()
        .expect("failed to run");
    let combined = combined_output(&stream);
    assert_eq!(stream.status.code(), Some(1), "{combined}");
    // The selection refusal itself (error.selection_disc_only), not a later open failure.
    assert!(
        combined.contains("(-t / -a / -s) applies only to a disc:// or iso:// source")
            && combined.contains("'m2ts://in.m2ts' is a stream/file source"),
        "{combined}"
    );
    assert!(!combined.contains("Opening m2ts://"), "{combined}");
}

// `--key-auth=TOKEN` is no flag of `info`: the error names the flag, not the token.
#[test]
fn info_names_an_unknown_flag_without_its_value() {
    let s = Scratch::new("info_flag_value");
    let root = bdmv_folder(&s, "backup");
    let out = freemkv()
        .args(["info", &format!("dir://{}", root.display())])
        .arg("--key-auth=s3cret")
        .output()
        .expect("failed to run");
    let combined = combined_output(&out);
    assert_eq!(out.status.code(), Some(1), "got: {combined}");
    assert!(combined.contains("--key-auth"), "got: {combined}");
    assert!(!combined.contains("s3cret"), "got: {combined}");
}
