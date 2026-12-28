//! The shell contract: every `Cmd` produces the same `Effect` set no matter
//! which platform shell is driving it, because the core does the dispatch.
//! When the Linux GTK4 shell lands next to `mac.rs` and `windows.rs`, this
//! test is what keeps all three from drifting: a bug fix or new command
//! passes through the shared `App::dispatch` and every shell sees the same
//! effect stream, or a shell's handler is wrong and any user-visible
//! divergence is a shell bug, not a semantics bug.
//!
//! This SKELETON only covers `App::new()` — the fresh, no-source state —
//! and pins one property per `Cmd`: the KINDS of effects it emits. It is
//! deliberately not a full state-machine walk (that would need synthetic
//! scans à la `gui_model.rs`); it exists so a new `Cmd` variant added
//! without a corresponding shell handler fails an integration test
//! instead of shipping a menu item that does nothing on Linux.
//!
//! A new `Cmd` won't compile until listed in `every_cmd!` (its `_listed` match),
//! `expected_default_kinds` and `in_menu_bar`. A new `Effect` changes a line only where it is emitted.

use freemkv::ui::{App, Cmd, Effect, MenuAction, MenuEntry, MenuGroupId, menu_layout};

/// Structural label for an `Effect`, ignoring payload — the shell contract
/// pins WHICH effects fire, not the exact strings inside them (which are
/// covered by `strings.rs` locale tests and the model tests in `gui_model.rs`).
fn kind(e: &Effect) -> &'static str {
    match e {
        Effect::PickSource => "PickSource",
        Effect::PickSourceFolder => "PickSourceFolder",
        Effect::PickOutputDir => "PickOutputDir",
        Effect::Reveal(_) => "Reveal",
        Effect::OpenUrl(_) => "OpenUrl",
        Effect::ShowSettings(_) => "ShowSettings",
        Effect::ConfirmQuit => "ConfirmQuit",
        Effect::OfferDebugLog => "OfferDebugLog",
        Effect::ShowAbout => "ShowAbout",
        Effect::ShowTmdbSearch => "ShowTmdbSearch",
        Effect::Redraw => "Redraw",
        Effect::StartTicking => "StartTicking",
        Effect::StopTicking => "StopTicking",
        Effect::NotifyRipFinished { .. } => "NotifyRipFinished",
        Effect::Quit => "Quit",
    }
}

fn kinds(app: &mut App, cmd: Cmd) -> Vec<&'static str> {
    app.dispatch(cmd).iter().map(kind).collect()
}

/// Every `Cmd`, from ONE list that is also an exhaustive `match`: a new
/// variant not named here is a compile error, so the loops below cannot drift.
/// `CommitSettings` carries `app`'s own form, unchanged, so no test writes Settings.
macro_rules! every_cmd {
    ($($v:ident),* $(,)?) => {
        fn every_cmd(fmt: &'static str, app: &App) -> Vec<Cmd> {
            fn _listed(c: Cmd) {
                match c {
                    $(Cmd::$v)|*
                    | Cmd::SetFormat(_)
                    | Cmd::CommitSettings(_)
                    | Cmd::UpdateKeydb { .. }
                    | Cmd::TestKeyserver { .. }
                    | Cmd::TestTmdb(_) => {}
                }
            }
            vec![
                $(Cmd::$v,)*
                Cmd::SetFormat(fmt),
                Cmd::CommitSettings(Box::new(app.settings_form().clone())),
                Cmd::UpdateKeydb { url: String::new(), path: String::new() },
                Cmd::TestKeyserver {
            url: String::new(),
            token: String::new(),
        },
                Cmd::TestTmdb(String::new()),
            ]
        }
    };
}
every_cmd!(
    Open,
    OpenFolder,
    Close,
    SetOutput,
    Run,
    Cancel,
    Eject,
    SelectAll,
    SelectNone,
    Invert,
    ClearLog,
    ToggleLog,
    ShowLogFile,
    Settings,
    About,
    Docs,
    CheckUpdates,
    SearchTmdb,
    Quit,
    QuitRequested,
);

/// A format string `output_formats` really offers (the model rejects others).
fn a_real_format() -> &'static str {
    freemkv::ui::output_formats(false, false)
        .into_iter()
        .flatten()
        .next()
        .expect("at least one output format must be offered")
}

/// `CheckUpdates` asks api.github.com and `UpdateKeydb` downloads from the stored
/// keydb URL, so the hermetic loops skip them; their expected sets stay pinned below.
fn touches_the_network(cmd: &Cmd) -> bool {
    matches!(cmd, Cmd::CheckUpdates | Cmd::UpdateKeydb { .. })
}

/// Where each `Cmd` is reached from. Exhaustive, so a new `Cmd` must be placed.
fn in_menu_bar(cmd: &Cmd) -> bool {
    match cmd {
        // Main-window controls: Cancel, the format dropdown and the disc page's TMDB search.
        Cmd::Cancel | Cmd::SetFormat(_) | Cmd::SearchTmdb => false,
        // The Settings window's controls, and the platform's own close request.
        Cmd::CommitSettings(_)
        | Cmd::UpdateKeydb { .. }
        | Cmd::TestKeyserver { .. }
        | Cmd::TestTmdb(_)
        | Cmd::QuitRequested => false,
        Cmd::Open
        | Cmd::OpenFolder
        | Cmd::Close
        | Cmd::SetOutput
        | Cmd::Run
        | Cmd::Eject
        | Cmd::SelectAll
        | Cmd::SelectNone
        | Cmd::Invert
        | Cmd::ClearLog
        | Cmd::ToggleLog
        | Cmd::ShowLogFile
        | Cmd::Settings
        | Cmd::About
        | Cmd::Docs
        | Cmd::CheckUpdates
        | Cmd::Quit => true,
    }
}

/// The default-state answer for every `Cmd`. If you add a `Cmd`, the match
/// below breaks and you must decide what its default-state effect set is.
/// Changing an existing line is a deliberate contract change — check that
/// every shell (mac.rs, windows.rs, linux.rs) still does the right thing.
fn expected_default_kinds(cmd: &Cmd) -> Vec<&'static str> {
    match cmd {
        Cmd::Open => vec!["PickSource"],
        Cmd::OpenFolder => vec!["PickSourceFolder"],
        Cmd::SetOutput => vec!["PickOutputDir"],
        Cmd::Settings => vec!["ShowSettings"],
        Cmd::About => vec!["ShowAbout"],
        Cmd::Docs => vec!["OpenUrl"],
        // Log detail is Normal and there is no log file: the shell asks about Debug.
        Cmd::ShowLogFile => vec!["OfferDebugLog"],
        // CheckUpdates runs the check itself and logs the outcome — the shell
        // just re-renders. It does not open a browser (that would surprise a
        // user who clicked "check for updates" and expected an in-app answer).
        Cmd::CheckUpdates => vec!["Redraw"],
        Cmd::Quit => vec!["Quit"],
        // No rip to ask about: the close goes ahead.
        Cmd::QuitRequested => vec!["Quit"],
        // The form as it was opened: nothing to save, nothing to say.
        Cmd::CommitSettings(_) => vec![],
        // No URL (and no stored one): only the note, nothing starts.
        Cmd::UpdateKeydb { .. } => vec!["Redraw"],
        // The rest all do state-changing work that a fresh, source-less
        // `App` collapses to a single redraw — no source to close, no tree
        // to select, no run to cancel, no disc to eject.
        Cmd::Close
        | Cmd::SetFormat(_)
        | Cmd::Run
        | Cmd::Cancel
        | Cmd::Eject
        | Cmd::SelectAll
        | Cmd::SelectNone
        | Cmd::Invert
        | Cmd::ClearLog
        | Cmd::ToggleLog
        | Cmd::TestKeyserver { .. }
        | Cmd::TestTmdb(_)
        | Cmd::SearchTmdb => vec!["Redraw"],
    }
}

/// With no URL given or stored, UpdateKeydb starts nothing: no network, just the note.
#[test]
fn a_keydb_update_with_no_url_only_redraws() {
    let mut app = App::new();
    app.settings.keydb_url = String::new();
    let cmd = Cmd::UpdateKeydb {
        url: String::new(),
        path: String::new(),
    };
    assert_eq!(kinds(&mut app, cmd.clone()), expected_default_kinds(&cmd));
}

#[test]
fn every_cmd_from_a_fresh_app_emits_the_same_effect_set_for_every_shell() {
    for i in 0..every_cmd(a_real_format(), &App::new()).len() {
        // `Quit` is included: dispatch only returns `Effect::Quit`, nothing exits.
        let mut app = App::new();
        let cmd = every_cmd(a_real_format(), &app).swap_remove(i);
        if touches_the_network(&cmd) {
            continue;
        }
        assert_eq!(
            kinds(&mut app, cmd.clone()),
            expected_default_kinds(&cmd),
            "Cmd::{cmd:?} produced an unexpected effect set from a fresh App — \
             either a shell change dropped a handler or the contract needs \
             updating (do all three shells still do the right thing?)",
        );
    }
}

/// The other half of the shell contract: every `Cmd` whose `in_menu_bar` is the
/// menu bar is actually IN `menu_layout`. Add a new `Cmd` and it must be placed
/// in `in_menu_bar`; place it in the menu bar and forget the layout → this fails.
#[test]
fn every_user_driveable_cmd_that_belongs_in_a_menu_is_in_the_layout() {
    let mut in_layout: Vec<Cmd> = Vec::new();
    for group in menu_layout(false) {
        for entry in group.entries {
            if let MenuEntry::Item(mi) = entry
                && let MenuAction::Cmd(c) = mi.action
            {
                in_layout.push(c);
            }
        }
    }

    for c in every_cmd(a_real_format(), &App::new()) {
        if in_menu_bar(&c) {
            assert!(
                in_layout.contains(&c),
                "Cmd::{c:?} is a user-visible menu command but is missing from \
                 ui::menu_layout — every shell would silently omit its menu row"
            );
        } else {
            assert!(
                !in_layout.contains(&c),
                "Cmd::{c:?} is a main-window control but also has a menu row"
            );
        }
    }
}

/// Windows and Linux merge macOS's App group into File+Help; a menu bar with
/// NO App group would leave Mac without an About/Settings/Quit item at all.
/// Pin that the group exists and contains the three expected entries.
#[test]
fn the_app_group_carries_about_settings_and_quit_for_the_mac_menu() {
    let groups = menu_layout(false);
    let app = groups
        .iter()
        .find(|g| g.id == MenuGroupId::App)
        .expect("App group must exist so the Mac shell can populate its app menu");
    let cmds: Vec<Cmd> = app
        .entries
        .iter()
        .filter_map(|e| match e {
            MenuEntry::Item(mi) => match &mi.action {
                MenuAction::Cmd(c) => Some(c.clone()),
                _ => None,
            },
            _ => None,
        })
        .collect();
    assert!(cmds.contains(&Cmd::About), "App group missing About");
    assert!(cmds.contains(&Cmd::Settings), "App group missing Settings");
    assert!(cmds.contains(&Cmd::Quit), "App group missing Quit");
}

/// The Linux shell's half of the contract, checkable on every OS because the
/// action table lives in the toolkit-free `linux_glue`: every menu row the
/// layout names rides on a `gio` action, every action that can start or
/// redirect work is greyed out mid-rip by the core's rule, and Cancel — the
/// one command that must always work — is never behind a menu action at all.
#[test]
fn every_layout_row_has_a_linux_action_with_the_cores_running_rule() {
    use freemkv::linux_glue::{ACTIONS, action_name_for, gating_cmd, is_standard_text_action};
    use freemkv::ui::blocked_while_running;

    for group in menu_layout(false) {
        for entry in group.entries {
            let MenuEntry::Item(mi) = entry else { continue };
            if is_standard_text_action(&mi.action) {
                continue;
            }
            assert!(
                action_name_for(&mi.action).is_some(),
                "{:?} is in ui::menu_layout but the Linux hamburger has no action for it",
                mi.action
            );
        }
    }
    for (name, action) in ACTIONS {
        let gate = gating_cmd(action).expect("every Linux action maps to a Cmd");
        assert_ne!(
            gate,
            Cmd::Cancel,
            "{name}: Cancel must not be a menu action"
        );
        if matches!(action, MenuAction::OpenDisc) {
            assert!(
                blocked_while_running(&gate),
                "open-disc must be blocked mid-rip"
            );
        }
    }
    // Each action's dispatch path, from a fresh App, emits the same effect set
    // the other shells see — the Linux handler adds no effect of its own.
    for (_, action) in ACTIONS {
        if let MenuAction::Cmd(cmd) = action
            && !touches_the_network(cmd)
        {
            let mut app = App::new();
            assert_eq!(kinds(&mut app, cmd.clone()), expected_default_kinds(cmd));
        }
    }
}
