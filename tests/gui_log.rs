//! The desktop app's log file, applied live: what a Log detail writes, and what the app says
//! about it. The subscriber and the folders belong to the process, so each test runs in a child
//! process with a home of its own.

use freemkv::app_entry::{gui_log_path, init_gui_logging, set_gui_log_level};
use freemkv::ui::{App, Cmd, Effect};

fn in_own_process(name: &str, body: fn()) {
    const CHILD: &str = "FMKV_GUI_LOG_CHILD";
    if std::env::var_os(CHILD).is_some() {
        return body();
    }
    let home = tempfile::tempdir().unwrap();
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args([name, "--exact", "--test-threads=1"])
        .env(CHILD, "1")
        .env("HOME", home.path())
        .env("XDG_DATA_HOME", home.path().join("data"))
        .env("USERPROFILE", home.path())
        .env("APPDATA", home.path().join("Roaming"))
        .env("LOCALAPPDATA", home.path().join("Local"))
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "child run failed:\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

// Lines reach the file from a thread of their own.
fn wait_for_line(line: &str) {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let read = || std::fs::read_to_string(gui_log_path()).unwrap_or_default();
    while !read().contains(line) {
        assert!(std::time::Instant::now() < until, "{line:?}: {:?}", read());
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

fn pick_log_detail(app: &mut App, level: &str) {
    let mut form = app.settings_form().clone();
    form.log_level = level.into();
    app.dispatch(Cmd::CommitSettings(Box::new(form)));
    assert_eq!(app.settings.log_level, level);
}

#[test]
fn a_log_detail_picked_in_settings_applies_at_once() {
    in_own_process("a_log_detail_picked_in_settings_applies_at_once", || {
        init_gui_logging("Normal");
        assert!(!gui_log_path().exists(), "Normal writes no log");
        let mut app = App::new();
        app.settings.log_level = "Normal".into();
        pick_log_detail(&mut app, "Debug");
        assert!(gui_log_path().is_file());
        tracing::trace!(target: "freemkv::app", "the problem again");
        wait_for_line("the problem again");
        pick_log_detail(&mut app, "Verbose");
        assert!(tracing::enabled!(target: "freemkv::app", tracing::Level::DEBUG));
        assert!(!tracing::enabled!(target: "freemkv::app", tracing::Level::TRACE));
        assert!(tracing::enabled!(target: "udf", tracing::Level::DEBUG));
        pick_log_detail(&mut app, "Quiet");
        assert!(!tracing::enabled!(target: "freemkv::app", tracing::Level::ERROR));
    });
}

#[test]
fn turning_debug_on_says_so_only_when_the_log_file_opens() {
    in_own_process(
        "turning_debug_on_says_so_only_when_the_log_file_opens",
        || {
            init_gui_logging("Normal");
            let path = gui_log_path();
            let shown = path.display().to_string();
            let text = |key, english| freemkv::strings::fmt_or(key, english, &[("path", &shown)]);
            let on = text(
                "gui.log.log_file_on",
                "Log detail is now Debug. The log file is {path}",
            );
            let failed = text(
                "gui.log.log_file_failed",
                "The log file could not be created: {path}",
            );
            let said = |app: &App, line: &str| app.log.iter().any(|l| l.text == line);

            // A folder where the file belongs.
            std::fs::create_dir_all(&path).unwrap();
            let mut app = App::new();
            app.enable_debug_log();
            assert!(!said(&app, &on), "{:?}", app.log);
            assert!(said(&app, &failed), "{:?}", app.log);

            std::fs::remove_dir(&path).unwrap();
            app.enable_debug_log();
            assert!(said(&app, &on), "{:?}", app.log);
            assert!(path.is_file());
        },
    );
}

#[test]
fn a_log_file_deleted_while_the_app_runs_is_opened_again() {
    in_own_process(
        "a_log_file_deleted_while_the_app_runs_is_opened_again",
        || {
            init_gui_logging("Debug");
            let path = gui_log_path();
            assert!(path.is_file());
            let mut app = App::new();
            app.settings.log_level = "Debug".into();

            std::fs::remove_file(&path).unwrap();
            let fx = app.dispatch(Cmd::ShowLogFile);
            let reveal = Effect::Reveal(path.display().to_string());
            assert!(fx.contains(&reveal), "{fx:?} {:?}", app.log);
            tracing::debug!(target: "freemkv::app", "after Show Log File");
            wait_for_line("after Show Log File");

            std::fs::remove_file(&path).unwrap();
            set_gui_log_level("Verbose");
            tracing::debug!(target: "freemkv::app", "after a new Log detail");
            wait_for_line("after a new Log detail");
        },
    );
}

// Before 1.8.15 the log was beside the settings: a user who has gone back to Normal since still
// finds it with Show Log File.
#[cfg(windows)]
#[test]
fn the_old_windows_log_is_moved_when_nothing_is_written() {
    in_own_process(
        "the_old_windows_log_is_moved_when_nothing_is_written",
        || {
            let old = freemkv::platform::support_dir().join("log.txt");
            std::fs::create_dir_all(old.parent().unwrap()).unwrap();
            std::fs::write(&old, "before").unwrap();
            init_gui_logging("Normal");
            assert!(!old.exists());
            let kept = std::fs::read_to_string(gui_log_path()).unwrap_or_default();
            assert_eq!(kept, "before");
        },
    );
}
