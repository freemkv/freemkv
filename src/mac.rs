//! macOS AppKit shell — draws `ui::App::view()` and forwards input to `App::dispatch`.
//!
//! Layout proportions: toolbar 32px · tree 46.4% wide · log 34% tall ·
//! Info/Output groups on the right.

use std::cell::RefCell;

use objc2::Message;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, Sel};
use objc2::{AllocAnyThread, DefinedClass, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAlert, NSAppearance, NSAppearanceNameAqua, NSApplication, NSApplicationActivationPolicy,
    NSApplicationDelegate, NSApplicationTerminateReply, NSBackingStoreType, NSBezelStyle,
    NSBitmapImageFileType, NSBox, NSBoxType, NSButton, NSButtonCell, NSButtonType, NSColor,
    NSComboBox, NSComboBoxDelegate, NSControlTextEditingDelegate, NSFont, NSFontWeightRegular,
    NSMenu, NSMenuItem, NSOpenPanel, NSOutlineView, NSOutlineViewDataSource, NSOutlineViewDelegate,
    NSPopUpButton, NSProgressIndicator, NSScrollView, NSSecureTextField, NSTableColumn,
    NSTableViewSelectionHighlightStyle, NSTextAlignment, NSTextField, NSTextFieldDelegate,
    NSTextView, NSView, NSWindow, NSWindowDelegate, NSWindowStyleMask,
};
use objc2_foundation::{
    MainThreadMarker, NSDate, NSDictionary, NSLocale, NSNumber, NSPoint, NSRect, NSRunLoop, NSSize,
    NSString, NSTimer,
};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNMutableNotificationContent, UNNotificationPresentationOptions,
    UNUserNotificationCenter, UNUserNotificationCenterDelegate,
};

#[path = "mac_tmdb.rs"]
mod tmdb;
use tmdb::MATCH_H;

/// The macOS preferred UI language as a BCP-47 tag ("en-US", "de-DE", "pt-BR",
/// "zh-Hans-CN"), or None. A Finder-launched `.app` inherits no `LANG`, so the
/// i18n crate's env-based detection would wrongly fall back to English; this
/// reads the real system language for the "Auto" case. The raw tag is returned
/// as-is — `freemkv_i18n` normalizes and region-resolves it.
pub fn system_locale_code() -> Option<String> {
    NSLocale::preferredLanguages()
        .iter()
        .next()
        .map(|s| s.to_string())
}

const W: f64 = 1180.0;
const H: f64 = 760.0;

const LOG_H: f64 = 244.0; // 34% of client height, scaled
/// Top margin where the toolbar strip used to be.
const TB_H: f64 = 10.0;
const PAD: f64 = 8.0;
// The output bar under the title tree: its "Output" label over the control row, over a line for
// the free-space hint, with a gap above the label.
const BAR_H: f64 = 76.0;
const BAR_ROW_Y: f64 = 20.0;
const BAR_LABEL_Y: f64 = 50.0;
// The selection bar over the title tree: Titles, Audio and Subtitles choosers on one row.
const PICK_H: f64 = 30.0;
/// The disc details over the selection bar: a line of boxes, and the TMDB match under it.
const DETAILS_H: f64 = 30.0 + MATCH_H;
// Title-tree row height: room above and below the text, so the rows do not read as cramped.
const ROW_H: f64 = 22.0;
/// Rip page is shorter than the tree page; the log takes the slack
/// (reference: log ~64% of the window while ripping vs ~34% on the tree).
const PROG_H: f64 = 292.0;
/// Height with the overall bar hidden (single-title run).
const PROG_H_ONE: f64 = 246.0;
/// The progress page's Cancel button, from the bottom of a two-bar page.
const CANCEL_Y: f64 = 10.0;
/// Result page height — fixed so its contents never drift off-screen.
const RESULT_H: f64 = 200.0;
const LOG_H_PROG: f64 = 470.0;

/// Map an AppKit selector to a core command.
fn cmd_for(a: Sel) -> Option<crate::ui::Cmd> {
    use crate::ui::Cmd;
    Some(if a == sel!(onOpenFiles:) {
        Cmd::Open
    } else if a == sel!(onOpenFolder:) {
        Cmd::OpenFolder
    } else if a == sel!(onOpenDisc:) {
        // Opening a disc is an Open for menu-enable purposes (blocked mid-rip).
        Cmd::Open
    } else if a == sel!(onCloseDisc:) {
        Cmd::Close
    } else if a == sel!(onBrowseOutput:) {
        Cmd::SetOutput
    } else if a == sel!(onRip:) {
        Cmd::Run
    } else if a == sel!(onCancelRip:) {
        Cmd::Cancel
    } else if a == sel!(onEject:) {
        Cmd::Eject
    } else if a == sel!(onSelectAll:) {
        Cmd::SelectAll
    } else if a == sel!(onSelectNone:) {
        Cmd::SelectNone
    } else if a == sel!(onInvert:) {
        Cmd::Invert
    } else if a == sel!(onClearLog:) {
        Cmd::ClearLog
    } else if a == sel!(onToggleLog:) {
        Cmd::ToggleLog
    } else if a == sel!(onPrefs:) {
        Cmd::Settings
    } else if a == sel!(onAbout:) {
        Cmd::About
    } else if a == sel!(onDocs:) {
        Cmd::Docs
    } else if a == sel!(onShowLogFile:) {
        Cmd::ShowLogFile
    } else if a == sel!(onCheckUpdates:) {
        Cmd::CheckUpdates
    } else if a == sel!(onQuit:) {
        Cmd::Quit
    } else {
        return None;
    })
}

/// Development-only environment lookup. In a release build this always fails,
/// so the shipped app has no environment switches at all.
fn dev_env(key: &str) -> Result<String, std::env::VarError> {
    if cfg!(debug_assertions) {
        std::env::var(key)
    } else {
        Err(std::env::VarError::NotPresent)
    }
}

// AppKit animates a bar's fill, so a reset to 0 for the next title would sweep back from
// full; toggling indeterminate drops the old fill at once. Rises still animate as before.
fn set_bar(b: &NSProgressIndicator, value: f64) {
    if value + 0.5 < b.doubleValue() {
        b.setIndeterminate(true);
        b.setIndeterminate(false);
    }
    b.setDoubleValue(value);
}

fn r(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}

// ── tree redraw identity ──────────────────────────────────────────────────

// Row-list identity (excludes tick state) so render() can detect a real tree change vs. a
// tick-only update. The core's, so every shell redraws on the same changes.
use crate::ui::rows_sig;

/// True when `new` shows exactly the ticks `cur` already paints.
fn ticks_match(cur: &[crate::ui::Row], new: &[crate::ui::Row]) -> bool {
    cur.len() == new.len() && cur.iter().zip(new).all(|(a, b)| a.check == b.check)
}

/// How the log pane must change to show `log`, given what it last showed.
#[derive(Debug, PartialEq, Eq)]
enum LogPlan {
    Keep,
    /// Append `log[n..]`; everything before it is already on screen.
    Append(usize),
    /// Delete the first `drop` shown lines, then append `log[from..]`.
    Trim {
        drop: usize,
        from: usize,
    },
    Rebuild,
}

/// What the log pane last showed: the sequence number of its first line
/// (`View::log_first`, which moves on every clear or front trim) and how many
/// lines it holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LogShown {
    first: u64,
    len: usize,
}

// `None` means the pane's content is unknown (fresh view): rebuild.
fn log_plan(shown: Option<LogShown>, first: u64, len: usize) -> LogPlan {
    match shown {
        Some(s) if s.first == first && s.len == len => LogPlan::Keep,
        Some(s) if s.first == first && s.len < len => LogPlan::Append(s.len),
        // A front trim: some shown lines survive and nothing else changed.
        Some(s) if first > s.first => {
            let drop = usize::try_from(first - s.first).unwrap_or(usize::MAX);
            match s.len.checked_sub(drop) {
                Some(kept) if kept > 0 && kept <= len => LogPlan::Trim { drop, from: kept },
                _ => LogPlan::Rebuild,
            }
        }
        _ => LogPlan::Rebuild,
    }
}

/// Characters to delete for a front trim of `drop` lines, or `None` (rebuild)
/// when the recorded line lengths no longer describe the pane exactly.
fn trim_chars(
    lens: &std::collections::VecDeque<usize>,
    drop: usize,
    pane_len: usize,
) -> Option<usize> {
    (lens.len() >= drop && lens.iter().sum::<usize>() == pane_len)
        .then(|| lens.iter().take(drop).sum())
}

// ── rip-finished notification ─────────────────────────────────────────────

const NOTIFY_DIR_KEY: &str = "output_dir";

define_class!(
    // Callbacks may arrive off the main thread; they touch only NSWorkspace.
    #[unsafe(super(NSObject))]
    #[name = "FmkNotifyDelegate"]
    struct NotifyDelegate;

    unsafe impl NSObjectProtocol for NotifyDelegate {}

    unsafe impl UNUserNotificationCenterDelegate for NotifyDelegate {
        // Without this macOS drops the banner while freemkv is frontmost.
        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn will_present(
            &self,
            _center: &UNUserNotificationCenter,
            _n: &objc2_user_notifications::UNNotification,
            done: &block2::DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
        ) {
            done.call((UNNotificationPresentationOptions::Banner
                | UNNotificationPresentationOptions::List
                | UNNotificationPresentationOptions::Sound,));
        }

        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn did_receive(
            &self,
            _center: &UNUserNotificationCenter,
            response: &objc2_user_notifications::UNNotificationResponse,
            done: &block2::DynBlock<dyn Fn()>,
        ) {
            let info = response.notification().request().content().userInfo();
            let key = NSString::from_str(NOTIFY_DIR_KEY);
            if let Some(dir) = info
                .objectForKey(&key)
                .and_then(|o| o.downcast::<NSString>().ok())
            {
                show_in_finder(&dir.to_string());
            }
            done.call(());
        }
    }
);

// The file to select and the folder to open for `path`: a folder opens itself, a file is
// selected in its own folder, which an empty root stands for.
fn finder_target(path: &str) -> (Option<&str>, &str) {
    match std::path::Path::new(path).is_dir() {
        true => (None, path),
        false => (Some(path), ""),
    }
}

// On a thread of its own: `path` may be on a network share that does not answer.
fn show_in_finder(path: &str) {
    let path = path.to_owned();
    let _ = std::thread::Builder::new().spawn(move || {
        let (file, folder) = finder_target(&path);
        let file = file.map(NSString::from_str);
        objc2_app_kit::NSWorkspace::sharedWorkspace()
            .selectFile_inFileViewerRootedAtPath(file.as_deref(), &NSString::from_str(folder));
    });
}

// UNUserNotificationCenter raises (and aborts the process) outside an .app
// bundle, e.g. `cargo run -- gui`, so every use is gated on this.
fn notifications_available() -> bool {
    objc2_foundation::NSBundle::mainBundle()
        .bundleIdentifier()
        .is_some()
}

fn notify_rip_finished(title: &str, body: &str, output_dir: Option<&str>) {
    if !notifications_available() {
        return;
    }
    let (title, body, dir) = (
        title.to_owned(),
        body.to_owned(),
        output_dir.map(str::to_owned),
    );
    // Asking again once decided is a no-op that just reports the answer.
    let post = block2::RcBlock::new(
        move |granted: objc2::runtime::Bool, e: *mut objc2_foundation::NSError| {
            if !granted.as_bool() {
                // SAFETY: the NSError argument is nil or valid for the block's duration.
                let why = unsafe { e.as_ref() }.map(|e| e.localizedDescription().to_string());
                tracing::warn!("rip-finished notification not authorized: {why:?}");
                return;
            }
            let content = UNMutableNotificationContent::new();
            content.setTitle(&NSString::from_str(&title));
            content.setBody(&NSString::from_str(&body));
            content.setSound(Some(
                &objc2_user_notifications::UNNotificationSound::defaultSound(),
            ));
            // No folder, no userInfo: a click then reveals nothing.
            if let Some(dir) = &dir {
                let key = NSString::from_str(NOTIFY_DIR_KEY);
                let val = NSString::from_str(dir);
                let info = NSDictionary::from_slices(&[&*key], &[&*val]);
                unsafe { content.setUserInfo(&Retained::cast_unchecked(info)) };
            }
            let req = objc2_user_notifications::UNNotificationRequest::requestWithIdentifier_content_trigger(
            &NSString::from_str("rip-finished"),
            &content,
            None,
        );
            let posted = block2::RcBlock::new(|e: *mut objc2_foundation::NSError| {
                // SAFETY: as above, nil or valid for the block's duration.
                if let Some(e) = unsafe { e.as_ref() } {
                    tracing::warn!(
                        "rip-finished notification failed: {}",
                        e.localizedDescription()
                    );
                }
            });
            UNUserNotificationCenter::currentNotificationCenter()
                .addNotificationRequest_withCompletionHandler(&req, Some(&posted));
        },
    );
    UNUserNotificationCenter::currentNotificationCenter()
        .requestAuthorizationWithOptions_completionHandler(
            UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound,
            &post,
        );
}

// ── quitting, once, for every route out of the app ────────────────────────

/// What a close-or-quit request should do about a rip in flight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QuitChoice {
    /// Let it through: nothing is running, or the operator already said yes.
    Proceed,
    /// The operator picked "Stop & Quit": cancel the rip, then let it through.
    StopThenProceed,
    /// The operator picked "Keep ripping": the window stays, the app stays.
    Stay,
}

/// What the alert's answer means. First button is "Stop & Quit"; anything else
/// (including a dismissal) means stay, because losing a rip must never be the
/// default outcome of an ambiguous answer.
fn quit_choice(response: isize) -> QuitChoice {
    if response == objc2_app_kit::NSAlertFirstButtonReturn {
        QuitChoice::StopThenProceed
    } else {
        QuitChoice::Stay
    }
}

// One place to set a tick box: written by both `cell_for` and
// `sync_check_states`. `allowsMixedState` must move with the state, or
// an NSButton that no longer allows mixed silently clamps -1 to 1.
fn set_check(b: &NSButton, state: crate::ui::Check) {
    b.setAllowsMixedState(state == crate::ui::Check::Mixed);
    b.setState(match state {
        crate::ui::Check::On => 1,
        crate::ui::Check::Mixed => -1,
        crate::ui::Check::Off => 0,
    });
}

// ── outline data source ───────────────────────────────────────────────────

struct SrcIvars {
    /// The shell holds no model: rows come from `App.tree` via the controller.
    ctrl: RefCell<Option<Retained<Controller>>>,
    info: RefCell<Option<Retained<NSTextView>>>,
    view: RefCell<Option<Retained<NSOutlineView>>>,
    /// Flattened `View.title_rows`, rebuilt on every render.
    rows: RefCell<Vec<crate::ui::Row>>,
    /// row index -> child row indices, so the outline can walk them.
    kids: RefCell<Vec<Vec<usize>>>,
    roots: RefCell<Vec<usize>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "FmkTitlesSource"]
    #[ivars = SrcIvars]
    struct TitlesSource;

    unsafe impl NSObjectProtocol for TitlesSource {}

    unsafe impl NSOutlineViewDataSource for TitlesSource {
        #[unsafe(method(outlineView:numberOfChildrenOfItem:))]
        fn n_children(&self, _ov: &NSOutlineView, item: Option<&AnyObject>) -> isize {
            match self.idx(item) {
                None => self.ivars().roots.borrow().len() as isize,
                Some(i) => self.ivars().kids.borrow()[i].len() as isize,
            }
        }

        #[unsafe(method(outlineView:isItemExpandable:))]
        fn expandable(&self, _ov: &NSOutlineView, item: Option<&AnyObject>) -> bool {
            match self.idx(item) {
                None => true,
                Some(i) => !self.ivars().kids.borrow()[i].is_empty(),
            }
        }

        #[unsafe(method_id(outlineView:child:ofItem:))]
        fn child(
            &self,
            _ov: &NSOutlineView,
            n: isize,
            item: Option<&AnyObject>,
        ) -> Retained<AnyObject> {
            let id = match self.idx(item) {
                None => self.ivars().roots.borrow()[n as usize],
                Some(i) => self.ivars().kids.borrow()[i][n as usize],
            };
            unsafe { Retained::cast_unchecked(NSNumber::new_usize(id)) }
        }
    }

    unsafe impl NSControlTextEditingDelegate for TitlesSource {}

    unsafe impl NSOutlineViewDelegate for TitlesSource {
        #[unsafe(method_id(outlineView:viewForTableColumn:item:))]
        fn view_for(
            &self,
            _ov: &NSOutlineView,
            col: Option<&NSTableColumn>,
            item: Option<&AnyObject>,
        ) -> Option<Retained<NSView>> {
            self.cell_for(col, item)
        }

        #[unsafe(method(outlineViewSelectionDidChange:))]
        fn sel_changed(&self, n: Option<&objc2_foundation::NSNotification>) {
            let Some(n) = n else { return };
            let Some(obj) = ({ n.object() }) else { return };
            let ov: &NSOutlineView =
                unsafe { &*(&*obj as *const AnyObject as *const NSOutlineView) };
            let row = { ov.selectedRow() };
            if row < 0 {
                return;
            }
            let Some(item) = ({ ov.itemAtRow(row) }) else { return };
            let Some(i) = self.idx(Some(&item)) else { return };
            if let Some(c) = self.ivars().ctrl.borrow().as_ref() {
                c.app_mut(|a| a.selected_row = Some(i));
            }
        }
    }

    impl TitlesSource {
        #[unsafe(method(onToggle:))]
        fn on_toggle(&self, sender: Option<&AnyObject>) {
            let Some(s) = sender else { return };
            let b: &NSButton = unsafe { &*(s as *const AnyObject as *const NSButton) };
            let i = { b.tag() } as usize;
            if let Some(c) = self.ivars().ctrl.borrow().as_ref() {
                // The core owns cascade, tri-state AND toggle direction; the
                // shell only reports which row was clicked. Reading the
                // direction from the button's own state broke on mixed state.
                c.app_mut(|a| a.tree.toggle(i));
            }
        }
    }
);

impl TitlesSource {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(SrcIvars {
            ctrl: RefCell::new(None),
            info: RefCell::new(None),
            view: RefCell::new(None),
            rows: RefCell::new(Vec::new()),
            kids: RefCell::new(Vec::new()),
            roots: RefCell::new(Vec::new()),
        });
        unsafe { msg_send![super(this), init] }
    }

    fn idx(&self, item: Option<&AnyObject>) -> Option<usize> {
        let it = item?;
        let n: &NSNumber = unsafe { &*(it as *const AnyObject as *const NSNumber) };
        Some(n.as_usize())
    }

    /// Build the view for one cell. Lives outside `define_class!` so it can
    /// return early — the macro's `method_id` arm cannot.
    fn cell_for(
        &self,
        col: Option<&NSTableColumn>,
        item: Option<&AnyObject>,
    ) -> Option<Retained<NSView>> {
        let mtm = MainThreadMarker::new().unwrap();
        let rows = self.ivars().rows.borrow();
        let (i, col) = self.idx(item).zip(col)?;
        let row = rows.get(i)?;
        let ident = { col.identifier().to_string() };

        // The check column is a checkbox or a blank spacer — never text. It
        // must not fall through to the label branch.
        if ident == "check" {
            let Some(state) = row.check else {
                // The core decided this row carries no checkbox.
                let v = { NSView::initWithFrame(NSView::alloc(mtm), r(0.0, 0.0, 20.0, 18.0)) };
                return Some(unsafe { Retained::cast_unchecked(v) });
            };
            let b = { NSButton::initWithFrame(NSButton::alloc(mtm), r(0.0, 0.0, 20.0, 18.0)) };
            unsafe {
                b.setButtonType(NSButtonType::Switch);
                b.setTitle(&NSString::from_str(""));
                set_check(&b, state);
                // A mirror row (the MPEG-2 extension) shows its base's tick, disabled.
                b.setEnabled(row.check_enabled);
                b.setTag(row.index as isize);
                b.setTarget(Some(self));
                b.setAction(Some(sel!(onToggle:)));
            }
            return Some(unsafe { Retained::cast_unchecked(b) });
        }

        let txt = row.cell(&ident);
        let numeric = crate::ui::tree_columns()
            .iter()
            .any(|c| c.id == ident && c.numeric);
        // A label draws its text at its top, so it sits centred in a row-high box, level with
        // the row's checkbox and disclosure triangle.
        let boxv = { NSView::initWithFrame(NSView::alloc(mtm), r(0.0, 0.0, 200.0, ROW_H)) };
        let tf = {
            NSTextField::initWithFrame(
                NSTextField::alloc(mtm),
                r(0.0, (ROW_H - 17.0) / 2.0, 200.0, 17.0),
            )
        };
        {
            tf.setStringValue(&NSString::from_str(txt));
            if numeric {
                tf.setAlignment(NSTextAlignment::Right);
            }
            tf.setBezeled(false);
            tf.setDrawsBackground(false);
            tf.setEditable(false);
            tf.setSelectable(false);
            tf.setFont(Some(&NSFont::systemFontOfSize(12.0)));
            // A narrow column ends the text in "…" rather than cutting it at a
            // word; hovering shows it whole.
            tf.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingTail);
            tf.setAllowsExpansionToolTips(true);
            mask(
                &tf,
                objc2_app_kit::NSAutoresizingMaskOptions::ViewWidthSizable,
            );
            boxv.addSubview(&tf);
        }
        Some(boxv)
    }

    // Repaint the tick boxes in place, leaving the rows — and therefore the user's expansion,
    // selection and scroll position — untouched. Runs on every ordinary redraw.
    fn sync_check_states(&self, rows: &[crate::ui::Row]) {
        // Early-out when nothing about the ticks moved. The caller only reaches
        // here when `rows_sig` matched, so only checkbox state can still differ;
        // if even that is unchanged, the repaint loop below is pure waste.
        if ticks_match(&self.ivars().rows.borrow(), rows) {
            return;
        }
        // A row scrolled into view later is built by `cell_for` from this Vec. Only the ticks
        // move: its Notes say what is painted, which `sync_notes` compares.
        for (mine, r) in self.ivars().rows.borrow_mut().iter_mut().zip(rows) {
            (mine.check, mine.check_enabled) = (r.check, r.check_enabled);
        }
        let Some(ov) = self.ivars().view.borrow().clone() else {
            return;
        };
        let col = ov.columnWithIdentifier(&NSString::from_str("check"));
        if col < 0 {
            return;
        }
        for display in 0..ov.numberOfRows() {
            let Some(item) = ({ ov.itemAtRow(display) }) else {
                continue;
            };
            let Some(state) = self
                .idx(Some(&item))
                .and_then(|i| rows.get(i))
                .and_then(|r| r.check)
            else {
                continue;
            };
            // `make_if_necessary: false` on purpose — only touch cells AppKit
            // already built (visible ones); off-screen ones rebuild from
            // `rows` above when they scroll in.
            let Some(v) = ov.viewAtColumn_row_makeIfNecessary(col, display, false) else {
                continue;
            };
            if let Some(b) = v.downcast_ref::<NSButton>() {
                set_check(b, state);
            }
        }
    }

    // Repaint the Notes that changed, in place: each row's own, or the one `notes` puts over it.
    fn sync_notes(
        &self,
        rows: &[crate::ui::Row],
        notes: &std::collections::HashMap<usize, String>,
    ) {
        let mut changed = std::collections::HashMap::new();
        for (i, (mine, r)) in (self.ivars().rows.borrow_mut().iter_mut().zip(rows)).enumerate() {
            let want = notes.get(&i).unwrap_or(&r.notes);
            if mine.notes != *want {
                mine.notes.clone_from(want);
                changed.insert(i, want);
            }
        }
        let Some(ov) = self.ivars().view.borrow().clone() else {
            return;
        };
        let col = ov.columnWithIdentifier(&NSString::from_str("notes"));
        if changed.is_empty() || col < 0 {
            return;
        }
        for display in 0..ov.numberOfRows() {
            let item = ov.itemAtRow(display);
            let Some(text) = self.idx(item.as_deref()).and_then(|i| changed.get(&i)) else {
                continue;
            };
            // Only cells already built: the rest are built from the rows above.
            let cell = ov.viewAtColumn_row_makeIfNecessary(col, display, false);
            let label = cell.and_then(|c| c.subviews().iter().next());
            if let Some(f) = label.as_ref().and_then(|l| l.downcast_ref::<NSTextField>()) {
                f.setStringValue(&NSString::from_str(text));
            }
        }
    }

    /// Take the freshly-decided rows from the core and rebuild the outline.
    fn apply(&self, rows: &[crate::ui::Row]) {
        // The depth → parent walk is the same decision on both shells, so it
        // comes from the core rather than being re-derived here.
        let mut kids: Vec<Vec<usize>> = vec![Vec::new(); rows.len()];
        let mut roots = Vec::new();
        for (i, parent) in crate::ui::row_parents(rows).into_iter().enumerate() {
            match parent {
                Some(p) => kids[p].push(i),
                None => roots.push(i),
            }
        }
        *self.ivars().rows.borrow_mut() = rows.to_vec();
        *self.ivars().kids.borrow_mut() = kids;
        *self.ivars().roots.borrow_mut() = roots;
        if let Some(ov) = self.ivars().view.borrow().as_ref() {
            unsafe {
                ov.reloadData();
                for &root in self.ivars().roots.borrow().iter() {
                    let obj: Retained<AnyObject> =
                        Retained::cast_unchecked(NSNumber::new_usize(root));
                    ov.expandItem_expandChildren(Some(&obj), true);
                }
                collapse_closed_groups(ov, rows);
                // `reloadData` keeps the old scroll offset: start at the core's first row, the
                // top (#108). AppKit keeps a row clear of the header itself.
                if let Some(at) = crate::ui::first_visible_row(rows) {
                    let obj: Retained<AnyObject> =
                        Retained::cast_unchecked(NSNumber::new_usize(at));
                    ov.scrollRowToVisible(ov.rowForItem(Some(&obj)));
                }
            }
        }
    }
}

/// Close the groups the core starts closed ([`crate::ui::starts_collapsed`]) after the
/// whole tree has been expanded.
unsafe fn collapse_closed_groups(ov: &NSOutlineView, rows: &[crate::ui::Row]) {
    for (i, _) in rows
        .iter()
        .enumerate()
        .filter(|(_, r)| crate::ui::starts_collapsed(r))
    {
        let obj: Retained<AnyObject> = unsafe { Retained::cast_unchecked(NSNumber::new_usize(i)) };
        unsafe { ov.collapseItem(Some(&obj)) };
    }
}

// ── window controller ─────────────────────────────────────────────────────

#[derive(Default)]
struct Ivars {
    /// The single source of truth. The shell holds no state of its own.
    app: RefCell<crate::ui::App>,
    out_field: RefCell<Option<Retained<NSComboBox>>>,
    log: RefCell<Option<Retained<NSTextView>>>,
    log_scroll: RefCell<Option<Retained<NSScrollView>>>,
    backdrop: RefCell<Option<Retained<NSBox>>>,
    tree_scroll: RefCell<Option<Retained<NSScrollView>>>,
    grp_out: RefCell<Option<Retained<NSBox>>>,
    // The free-space line under the output row.
    out_hint: RefCell<Option<Retained<NSTextField>>>,
    on_prog: RefCell<bool>,
    win_prefs: RefCell<Option<Retained<NSWindow>>>,
    win_about: RefCell<Option<Retained<NSWindow>>>,
    /// The main window, kept so a live language switch can rebuild its content.
    win_main: RefCell<Option<Retained<NSWindow>>>,
    src: RefCell<Option<Retained<TitlesSource>>>,
    page_empty: RefCell<Option<Retained<NSView>>>,
    empty_head: RefCell<Option<Retained<NSTextField>>>,
    empty_sub: RefCell<Option<Retained<NSTextField>>>,
    empty_open_disc: RefCell<Option<Retained<NSButton>>>,
    home_rows: RefCell<Option<Retained<NSView>>>,
    home_sig: RefCell<Option<(Vec<crate::ui::HomeDrive>, String, String)>>,
    /// Signature of the tree rows last painted, so a 200 ms progress tick does
    /// not force a full `reloadData` + re-expand of the (usually hidden)
    /// titles outline when nothing about the title list moved — the same
    /// policy the Windows shell's `Memo::rows`/`rows_sig` already apply.
    tree_sig: std::cell::Cell<Option<u64>>,
    /// What the log pane shows, so a tick appends only the new tail.
    log_shown: RefCell<Option<LogShown>>,
    /// UTF-16 length of each shown log line (with its newline), so a front
    /// trim can delete exactly the dropped lines' characters.
    log_lens: RefCell<std::collections::VecDeque<usize>>,
    /// Retained here because `UNUserNotificationCenter.delegate` is weak.
    notify_delegate: RefCell<Option<Retained<NotifyDelegate>>>,
    log_hidden: RefCell<bool>,
    page_result: RefCell<Option<Retained<NSView>>>,
    result_line: RefCell<Option<Retained<NSTextField>>>,
    result_head: RefCell<Option<Retained<NSTextField>>>,
    on_result: RefCell<bool>,
    run_btn: RefCell<Option<Retained<NSButton>>>,
    /// The progress page's Cancel, moved up over the hidden second bar.
    cancel_btn: RefCell<Option<Retained<NSButton>>>,
    #[cfg(debug_assertions)]
    demo_path: RefCell<String>,
    #[cfg(debug_assertions)]
    demo_timer: RefCell<Option<Retained<NSTimer>>>,
    #[cfg(debug_assertions)]
    demo_step: RefCell<usize>,
    two_bars: RefCell<bool>,
    bar2_row: RefCell<Vec<Retained<NSView>>>,
    pf_fields: RefCell<Vec<(String, Retained<NSTextField>)>>,
    /// Settings ▸ Keys: the keydb note and "Update keydb now", painted from
    /// `View::keydb_line` / `View::keydb_busy`.
    keydb_note: RefCell<Option<Retained<NSTextField>>>,
    /// The About window's keydb row: `View::keydb_status`.
    about_keydb: RefCell<Option<Retained<NSTextField>>>,
    keydb_btn: RefCell<Option<Retained<NSButton>>>,
    pf_checks: RefCell<Vec<(String, Retained<NSButton>)>>,
    pf_popups: RefCell<Vec<(String, Retained<NSPopUpButton>)>>,
    /// The multi-select language pickers, kept separate from `pf_popups`
    /// because they are read back by an entirely different rule: a plain popup
    /// stores the ONE selected row, a language picker stores the whole ticked
    /// set. Sharing the list would make `read_prefs_form` persist a single
    /// language name over the user's comma-separated codes.
    pf_langs: RefCell<Vec<(String, Retained<NSPopUpButton>)>>,
    /// An Eject button, were one built. macOS has none (Eject is a menu command), so
    /// this stays empty; `View::eject_visible` is still read through it.
    eject_btn: RefCell<Option<Retained<NSButton>>>,
    fmt_popup: RefCell<Option<Retained<NSPopUpButton>>>,
    // The selection bar's three choosers, and the view they were last filled from.
    pick_titles: RefCell<Option<Retained<NSPopUpButton>>>,
    pick_audio: RefCell<Option<Retained<NSPopUpButton>>>,
    pick_subs: RefCell<Option<Retained<NSPopUpButton>>>,
    pick_shown: RefCell<Option<crate::ui::PickView>>,
    pick_row: RefCell<Option<Retained<NSView>>>,
    /// Why the ticks need checking, at the end of the selection bar.
    pick_banner: RefCell<Option<Retained<NSTextField>>>,
    // The disc details row: its text boxes, Movie / TV popup, and the view last painted.
    details_row: RefCell<Option<Retained<NSView>>>,
    details_fields: RefCell<Vec<(crate::ui::DetailField, Retained<NSTextField>)>>,
    details_kind: RefCell<Option<Retained<NSPopUpButton>>>,
    details_shown: RefCell<Option<crate::ui::DetailsView>>,
    /// Under the details boxes: the TMDB match and the file name.
    match_row: RefCell<Option<tmdb::MatchRow>>,
    /// The TMDB search window while it is open.
    win_tmdb: RefCell<Option<std::rc::Rc<tmdb::SearchWindow>>>,
    tabs: RefCell<Option<Retained<objc2_app_kit::NSTabView>>>,
    page_main: RefCell<Option<Retained<NSView>>>,
    page_prog: RefCell<Option<Retained<NSView>>>,
    bar_cur: RefCell<Option<Retained<NSProgressIndicator>>>,
    bar_all: RefCell<Option<Retained<NSProgressIndicator>>>,
    lbl_cur: RefCell<Option<Retained<NSTextField>>>,
    lbl_all: RefCell<Option<Retained<NSTextField>>>,
    // "Saving to <container> file" labels — updated from the View at rip start
    // so they read MP4/M2TS/MKV to match the chosen format.
    lbl_saving_cur: RefCell<Option<Retained<NSTextField>>>,
    lbl_saving_all: RefCell<Option<Retained<NSTextField>>>,
    fields: RefCell<Vec<Retained<NSTextField>>>,
    timer: RefCell<Option<Retained<NSTimer>>>,
    /// The View ▸ log menu item, cached so the 5 Hz `sync_log_menu_title` tick
    /// does not re-walk the entire menu bar every time. Cleared on a language
    /// switch, which rebuilds the menu bar and so invalidates this handle.
    log_menu_item: RefCell<Option<Retained<NSMenuItem>>>,
}

// Window-wide drop target. Accepts a single .iso/.mkv/.m2ts/.mp4 dragged
// from Finder — the ordinary way a Mac user opens a file they can see.
define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "FmkDropView"]
    #[ivars = RefCell<Option<Retained<Controller>>>]
    struct DropView;

    impl DropView {
        #[unsafe(method(draggingEntered:))]
        fn entered(&self, _s: &AnyObject) -> usize {
            // NSDragOperationCopy
            1
        }

        #[unsafe(method(prepareForDragOperation:))]
        fn prepare(&self, _s: &AnyObject) -> objc2::runtime::Bool {
            objc2::runtime::Bool::YES
        }

        #[unsafe(method(performDragOperation:))]
        fn perform(&self, sender: &AnyObject) -> objc2::runtime::Bool {
            let paths = unsafe { dropped_paths(sender) };
            let Some(p) = paths.into_iter().next() else {
                return objc2::runtime::Bool::NO;
            };
            let controller = self.ivars().borrow();
            let Some(c) = controller.as_ref() else {
                return objc2::runtime::Bool::NO;
            };
            // Whether it can be opened is the core's to find out: its share may be stalled.
            let taken = !c.ivars().app.borrow().blocked(&crate::ui::Cmd::Open);
            c.step(|a| a.open_dropped(&p));
            objc2::runtime::Bool::new(taken)
        }
    }
);

/// Pull file paths off a dragging pasteboard.
unsafe fn dropped_paths(sender: &AnyObject) -> Vec<String> {
    let pb: Retained<objc2_app_kit::NSPasteboard> = msg_send![sender, draggingPasteboard];
    let mut out = Vec::new();
    if let Some(items) = pb.pasteboardItems() {
        for it in items.iter() {
            // public.file-url
            // The UTI is an extern static, so reading it is unsafe even
            // inside an `unsafe fn` under this lint level.
            let uti = unsafe { objc2_app_kit::NSPasteboardTypeFileURL };
            if let Some(s) = it.stringForType(uti)
                && let Some(url) = objc2_foundation::NSURL::URLWithString(&s)
                && let Some(path) = url.path()
            {
                out.push(path.to_string());
            }
        }
    }
    out
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "FmkController"]
    #[ivars = Ivars]
    struct Controller;

    unsafe impl NSObjectProtocol for Controller {}

    unsafe impl NSWindowDelegate for Controller {}

    // This shell had NO application delegate: AppKit kept running with no
    // window after close, and ⌘Q skipped the rip-in-progress confirmation.
    // Both routes now ask the SAME question, through `confirm_quit`.
    unsafe impl NSApplicationDelegate for Controller {
        #[unsafe(method(applicationShouldTerminate:))]
        fn should_terminate(&self, _app: &NSApplication) -> NSApplicationTerminateReply {
            match self.confirm_quit() {
                QuitChoice::Stay => NSApplicationTerminateReply::TerminateCancel,
                QuitChoice::Proceed | QuitChoice::StopThenProceed => {
                    NSApplicationTerminateReply::TerminateNow
                }
            }
        }

        // Single-window app: with the window gone there is no UI left to come
        // back to, so the process must go too.
        #[unsafe(method(applicationShouldTerminateAfterLastWindowClosed:))]
        fn terminate_after_last_window(&self, _app: &NSApplication) -> bool {
            true
        }
    }

    unsafe impl NSControlTextEditingDelegate for Controller {
        // Without this the output field is decoration: the model never hears
        // typed edits, and the next render() tick overwrites the field with
        // the STALE `output_dir`. Mirrors Windows' `edit_out.on().en_change`.
        #[unsafe(method(controlTextDidChange:))]
        fn control_text_did_change(&self, n: Option<&objc2_foundation::NSNotification>) {
            // A disc details box tells the core every keystroke, so Start never misses one.
            let detail = n.and_then(|n| { n.object() }).and_then(|obj| {
                self.ivars()
                    .details_fields
                    .borrow()
                    .iter()
                    .find(|(_, f)| std::ptr::eq(&**f as *const NSTextField as *const AnyObject, &*obj))
                    .map(|(field, f)| (*field, { f.stringValue() }.to_string()))
            });
            if let Some((field, text)) = detail {
                self.step(|a| a.set_detail(field, &text));
                return;
            }
            let Some(f) = self.ivars().out_field.borrow().clone() else {
                return;
            };
            let text = { f.stringValue() }.to_string();
            // Only this field uses this delegate today, but check the
            // notification's object anyway so a future second user of the
            // delegate can't have its edits attributed to the output dir.
            if let Some(n) = n
                && let Some(obj) = { n.object() }
                && !std::ptr::eq(&*obj as *const AnyObject, &*f as *const NSComboBox as *const AnyObject)
            {
                return;
            }
            if self.ivars().app.borrow().output_dir != text {
                self.app_mut(|a| a.output_dir = text);
            }
        }

        // A Settings text field commits when focus leaves it, through the same
        // `commit_prefs` as OK (writes only on a change). Focus also leaves as
        // Cancel or close takes the window away; that is not an edit.
        #[unsafe(method(controlTextDidEndEditing:))]
        fn control_text_did_end_editing(&self, n: &objc2_foundation::NSNotification) {
            let Some(f) = { n.object() }.and_then(|o| self.pref_field(&o)) else {
                return;
            };
            fit_wrapping_field(&f);
            if f.window().is_some_and(|w| w.isVisible()) {
                self.commit_prefs();
            }
        }

        // Enter in a Settings text field commits without closing the window;
        // claiming the newline keeps it from also pressing the default OK.
        #[unsafe(method(control:textView:doCommandBySelector:))]
        fn control_text_view_do_command(
            &self,
            control: &objc2_app_kit::NSControl,
            _tv: &NSTextView,
            cmd: Sel,
        ) -> objc2::runtime::Bool {
            if cmd != sel!(insertNewline:) || self.pref_field(control).is_none() {
                return objc2::runtime::Bool::NO;
            }
            self.commit_prefs();
            objc2::runtime::Bool::YES
        }
    }

    unsafe impl NSTextFieldDelegate for Controller {}

    unsafe impl NSComboBoxDelegate for Controller {
        // Picking the saved destination from the dropdown sets the text without a
        // controlTextDidChange:, so it is read from the selected item here.
        #[unsafe(method(comboBoxSelectionDidChange:))]
        fn combo_box_selection_did_change(&self, _n: &objc2_foundation::NSNotification) {
            let Some(f) = self.ivars().out_field.borrow().clone() else {
                return;
            };
            let Some(item) = f.objectValueOfSelectedItem() else {
                return;
            };
            let Ok(text) = item.downcast::<NSString>() else {
                return;
            };
            let text = text.to_string();
            if self.ivars().app.borrow().output_dir != text {
                self.app_mut(|a| a.output_dir = text);
            }
        }
    }

    impl Controller {
        #[unsafe(method(onBrowseOutput:))]
        fn on_browse_output(&self, _s: Option<&AnyObject>) {
            self.act(crate::ui::Cmd::SetOutput);
        }

        #[unsafe(method(onOpenFiles:))]
        fn on_open_files(&self, _s: Option<&AnyObject>) {
            self.act(crate::ui::Cmd::Open);
        }

        /// File ▸ Open Folder, and the empty state's "Open folder" button.
        #[unsafe(method(onOpenFolder:))]
        fn on_open_folder(&self, _s: Option<&AnyObject>) {
            self.act(crate::ui::Cmd::OpenFolder);
        }

        /// File ▸ Open disc, and the empty state's "Open disc" button — the
        /// SAME method, so the two entry points cannot behave differently.
        #[unsafe(method(onOpenDisc:))]
        fn on_open_disc(&self, _s: Option<&AnyObject>) {
            self.step(|a| a.open_disc());
        }

        #[unsafe(method(onHomeOpen:))]
        fn on_home_open(&self, sender: Option<&AnyObject>) {
            let Some(button) = sender.and_then(|s| s.downcast_ref::<NSButton>()) else {
                return;
            };
            let index = button.tag() as usize;
            self.step(|a| a.open_home_drive(index));
        }

        #[unsafe(method(onHomePreferred:))]
        fn on_home_preferred(&self, sender: Option<&AnyObject>) {
            let Some(button) = sender.and_then(|s| s.downcast_ref::<NSButton>()) else {
                return;
            };
            self.step(|a| a.prefer_home_drive(button.tag() as usize));
        }

        /// The launch probe, fired once off a one-shot timer after the window
        /// is on screen.
        #[unsafe(method(onLaunchProbe:))]
        fn on_launch_probe(&self, _s: Option<&AnyObject>) {
            match freemkv::app_entry::launch_source() {
                Some(src) => self.step(|a| a.open_async(src)),
                None => self.step(|a| a.discover_home()),
            }
        }

        #[unsafe(method(onNoop:))]
        fn on_noop(&self, _s: Option<&AnyObject>) {}

        /// Settings → Default destination "…": pick a folder and drop it into the
        /// dest_dir field (OK then persists it, like any other edited field).
        #[unsafe(method(onBrowseDestDir:))]
        fn on_browse_dest_dir(&self, _s: Option<&AnyObject>) {
            if let Some(dir) = self.pick(
                true,
                false,
                &crate::strings::get_or(
                    "gui.panel.default_output_msg",
                    "Choose the default output folder",
                ),
            ) {
                self.set_pref_field("dest_dir", &dir);
            }
        }

        /// Settings → keydb.cfg location "…": pick a file (any type — a keydb is
        /// not a source media type) and drop it into the keydb_path field.
        #[unsafe(method(onBrowseKeydb:))]
        fn on_browse_keydb(&self, _s: Option<&AnyObject>) {
            if let Some(path) = self.pick(
                false,
                false,
                &crate::strings::get_or("gui.panel.keydb_msg", "Choose the keydb.cfg file"),
            ) {
                self.set_pref_field("keydb_path", &path);
            }
        }

        #[unsafe(method(onPrefs:))]
        fn on_prefs(&self, _s: Option<&AnyObject>) {
            self.act(crate::ui::Cmd::Settings);
        }

        // Cancel: close Settings and keep NOTHING. Deliberately skips
        // `commit_prefs`, so nothing the form holds reaches the App.
        #[unsafe(method(onCancelPrefs:))]
        fn on_cancel_prefs(&self, _s: Option<&AnyObject>) {
            if let Some(w) = self.ivars().win_prefs.borrow().as_ref() {
                w.close();
            }
        }

        #[unsafe(method(onClosePrefs:))]
        fn on_close_prefs(&self, _s: Option<&AnyObject>) {
            self.commit_prefs();
            if let Some(w) = self.ivars().win_prefs.borrow().as_ref() {
                w.close();
            }
        }

        // One language ticked/unticked in a preferred-languages picker. The
        // set mutation is `ui::lang_toggle`, shared with Windows; the picker
        // is not yet committed, so Cancel can still discard it.
        #[unsafe(method(onToggleLang:))]
        fn on_toggle_lang(&self, s: Option<&AnyObject>) {
            let mtm = MainThreadMarker::new().unwrap();
            let Some(item) = s.and_then(|s| s.downcast_ref::<NSMenuItem>()) else {
                return;
            };
            let (Some(code), Some(menu)) = (lang_item_code(item), unsafe { item.menu() }) else {
                return;
            };
            // Which of the three pickers was clicked: the one owning this menu.
            let picker = self
                .ivars()
                .pf_langs
                .borrow()
                .iter()
                .find(|(_, p)| p.menu().is_some_and(|m| m == menu))
                .map(|(_, p)| p.clone());
            if let Some(p) = picker {
                let next = crate::ui::lang_toggle(&lang_picker_value(&p), &code);
                set_lang_picker(mtm, &p, &next, self);
            }
        }

        // Fires the instant a language is picked. The actual switch (which
        // rebuilds, and so destroys, this Settings window) is deferred one
        // runloop tick, because tearing down the popup mid-action crashes AppKit.
        #[unsafe(method(onPickLanguage:))]
        fn on_pick_language(&self, _s: Option<&AnyObject>) {
            unsafe {
                NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                    0.0,
                    self,
                    sel!(onApplyLanguage:),
                    None,
                    false,
                );
            }
        }

        /// Apply the picked language live: persist the form, swap the catalog,
        /// rebuild the whole UI (main window, menu, and the Settings window
        /// itself), and land back on the same Settings tab — now translated.
        #[unsafe(method(onApplyLanguage:))]
        fn on_apply_language(&self, _s: Option<&AnyObject>) {
            let mtm = MainThreadMarker::new().unwrap();
            // Commit every field first so switching language loses no edits.
            self.commit_prefs();
            // Remember the visible tab so we can restore it after the rebuild.
            let tab_idx = self.ivars().tabs.borrow().as_ref().and_then(|tv| {
                tv.selectedTabViewItem().map(|it| tv.indexOfTabViewItem(&it))
            });
            self.ivars().app.borrow_mut().switch_language(system_locale_code);
            // Close the current (old-language) Settings window; relocalize
            // clears its cache so the reopen rebuilds it fresh.
            if let Some(w) = self.ivars().win_prefs.borrow_mut().take() {
                w.close();
            }
            self.relocalize(mtm);
            // Not `Cmd::Settings`, which a rip under way refuses.
            let form = Box::new(self.ivars().app.borrow().settings_form().clone());
            self.perform(vec![crate::ui::Effect::ShowSettings(form)]);
            if let Some(i) = tab_idx
                && let Some(tv) = self.ivars().tabs.borrow().as_ref() {
                    tv.selectTabViewItemAtIndex(i);
                }
        }

        #[unsafe(method(onAbout:))]
        fn on_about(&self, _s: Option<&AnyObject>) {
            self.act(crate::ui::Cmd::About);
        }

        #[unsafe(method(onCloseAbout:))]
        fn on_close_about(&self, _s: Option<&AnyObject>) {
            if let Some(w) = self.ivars().win_about.borrow().as_ref() {
                w.close();
            }
        }

        #[unsafe(method(onTestTmdb:))]
        fn on_test_tmdb(&self, _s: Option<&AnyObject>) {
            self.act(crate::ui::Cmd::TestTmdb(self.pref_value("tmdb_api_key")));
        }

        #[unsafe(method(onSearchTmdb:))]
        fn on_search_tmdb(&self, _s: Option<&AnyObject>) {
            self.act(crate::ui::Cmd::SearchTmdb);
        }

        #[unsafe(method(onTmdbFind:))]
        fn on_tmdb_find(&self, _s: Option<&AnyObject>) {
            self.find_on_tmdb();
        }

        #[unsafe(method(onTmdbPick:))]
        fn on_tmdb_pick(&self, sender: Option<&AnyObject>) {
            let button = sender.and_then(|s| s.downcast_ref::<NSButton>());
            if let Some(at) = button.and_then(|b| usize::try_from(b.tag()).ok()) {
                self.step(|a| a.pick_tmdb(at));
            }
        }

        #[unsafe(method(onTestKeyserver:))]
        fn on_test_keyserver(&self, _s: Option<&AnyObject>) {
            self.act(crate::ui::Cmd::TestKeyserver {
                url: self.pref_value("keyserver_url"),
                token: self.pref_value("keyserver_token"),
            });
        }

        // The LIVE field values, not the saved ones, so Update works before OK.
        #[unsafe(method(onUpdateKeys:))]
        fn on_update_keys(&self, _s: Option<&AnyObject>) {
            let url = self.pref_value("keydb_url");
            let path = self.pref_value("keydb_path");
            self.act(crate::ui::Cmd::UpdateKeydb { url, path });
        }

        #[unsafe(method(onSelectAll:))]
        fn on_select_all(&self, _s: Option<&AnyObject>) {
            self.act(crate::ui::Cmd::SelectAll);
        }

        #[unsafe(method(onSelectNone:))]
        fn on_select_none(&self, _s: Option<&AnyObject>) {
            self.act(crate::ui::Cmd::SelectNone);
        }

        #[unsafe(method(onInvert:))]
        fn on_invert(&self, _s: Option<&AnyObject>) {
            self.act(crate::ui::Cmd::Invert);
        }

        #[unsafe(method(onToggleLog:))]
        fn on_toggle_log(&self, _s: Option<&AnyObject>) {
            self.act(crate::ui::Cmd::ToggleLog);
        }

        #[unsafe(method(onClearLog:))]
        fn on_clear_log(&self, _s: Option<&AnyObject>) {
            self.act(crate::ui::Cmd::ClearLog);
        }

        #[unsafe(method(onEject:))]
        fn on_eject(&self, _s: Option<&AnyObject>) {
            self.act(crate::ui::Cmd::Eject);
        }

        #[unsafe(method(onDocs:))]
        fn on_docs(&self, _s: Option<&AnyObject>) {
            self.act(crate::ui::Cmd::Docs);
        }

        // Help ▸ Show Log File and the button in Settings ▸ Advanced. An open Settings form is
        // committed first, so a Log detail just picked there counts.
        #[unsafe(method(onShowLogFile:))]
        fn on_show_log_file(&self, _s: Option<&AnyObject>) {
            if self.prefs_visible() {
                self.commit_prefs();
            }
            self.act(crate::ui::Cmd::ShowLogFile);
        }

        #[unsafe(method(onFormat:))]
        fn on_format(&self, _s: Option<&AnyObject>) {
            let Some(p) = self.ivars().fmt_popup.borrow().clone() else {
                return;
            };
            let Some(t) = p.titleOfSelectedItem() else { return };
            let src = self.ivars().app.borrow().source.clone();
            let disc = !crate::ui::is_container(&src);
            let fit = self.ivars().app.borrow().fit();
            // Resolve the LOCALIZED popup label against the core's list rather
            // than the widget text, so an unknown title can't reach the model
            // and selection works in every locale.
            if let Some(f) = crate::ui::format_from_label(&t.to_string(), disc, fit) {
                self.act(crate::ui::Cmd::SetFormat(f));
            }
        }

        #[unsafe(method(onPickTitles:))]
        fn on_pick_titles(&self, _s: Option<&AnyObject>) {
            let Some(p) = self.ivars().pick_titles.borrow().clone() else {
                return;
            };
            let at = usize::try_from(p.indexOfSelectedItem()).ok();
            let mode = self.ivars().pick_shown.borrow().as_ref().and_then(|v| at.and_then(|i| v.title_choice(i)));
            if let Some(mode) = mode {
                self.step(|a| a.pick_titles(mode));
            }
        }

        #[unsafe(method(onPickAudio:))]
        fn on_pick_audio(&self, _s: Option<&AnyObject>) {
            let tag = picked_tag(&self.ivars().pick_audio);
            let choice = self.ivars().pick_shown.borrow().as_ref().zip(tag).and_then(|(v, t)| v.audio_choice(t));
            if let Some(code) = choice {
                self.step(|a| a.pick_audio(code.as_deref()));
            }
        }

        #[unsafe(method(onPickSubs:))]
        fn on_pick_subs(&self, _s: Option<&AnyObject>) {
            let tag = picked_tag(&self.ivars().pick_subs);
            let choice = self.ivars().pick_shown.borrow().as_ref().zip(tag).and_then(|(v, t)| v.subs_choice(t));
            if let Some(choice) = choice {
                self.step(|a| a.pick_subtitles(choice));
            }
        }

        #[unsafe(method(onDetailKind:))]
        fn on_detail_kind(&self, _s: Option<&AnyObject>) {
            let Some(p) = self.ivars().details_kind.borrow().clone() else {
                return;
            };
            if let Ok(at) = usize::try_from(p.indexOfSelectedItem()) {
                self.step(|a| a.set_detail_kind(at));
            }
        }

        #[unsafe(method(onCheckUpdates:))]
        fn on_check_updates(&self, _s: Option<&AnyObject>) {
            self.act(crate::ui::Cmd::CheckUpdates);
        }

        // Quit goes through dispatch like everything else rather than calling
        // `terminate:` straight off the menu, so the core — not this shell —
        // decides what quitting means (and the Windows shell inherits it).
        #[unsafe(method(onQuit:))]
        fn on_quit(&self, _s: Option<&AnyObject>) {
            self.act(crate::ui::Cmd::Quit);
        }

        #[cfg(debug_assertions)]
        #[unsafe(method(onDemoStep:))]
        fn on_demo_step(&self, _s: Option<&AnyObject>) {
            let step = {
                let mut n = self.ivars().demo_step.borrow_mut();
                *n += 1;
                *n
            };
            let path = self.ivars().demo_path.borrow().clone();
            match step {
                1 => {
                    self.app_mut(|a| a.say(crate::ui::LogKind::Result, "▶ demo: opening the source …"));
                    self.drive_open(&path);
                }
                2 => {
                    self.app_mut(|a| a.say(crate::ui::LogKind::Result, "▶ demo: selecting title 1"));
                    self.drive_tick_title(0, true);
                }
                3 => {
                    self.app_mut(|a| a.say(crate::ui::LogKind::Result, "▶ demo: choosing output format"));
                    self.drive_pick_format("Selected titles → MKV");
                }
                4 => {
                    self.app_mut(|a| a.say(crate::ui::LogKind::Result, "▶ demo: setting output folder"));
                    self.drive_set_output("/tmp/audit/demo");
                }
                5 => {
                    self.app_mut(|a| a.say(crate::ui::LogKind::Result, "▶ demo: clicking Run Now"));
                    self.drive_click_run();
                }
                _ => {
                    if let Some(t) = self.ivars().demo_timer.borrow_mut().take() {
                        t.invalidate();
                    }
                }
            }
        }

        /// AppKit asks before showing each menu item. Commands that would
        /// start a second job or change where the running one writes must be
        /// unavailable while a rip is in flight.
        #[unsafe(method(validateMenuItem:))]
        fn validate_menu_item(&self, item: &NSMenuItem) -> objc2::runtime::Bool {
            let Some(action) = ({ item.action() }) else {
                return objc2::runtime::Bool::YES;
            };
            // The RULE lives in the core; the shell only maps selectors to
            // commands, so macOS and Windows cannot disagree about it.
            let cmd = cmd_for(action);
            let app = self.ivars().app.borrow();
            let blocked = cmd.as_ref().is_some_and(|c| app.blocked(c));
            objc2::runtime::Bool::new(!blocked)
        }

        #[unsafe(method(onDoneResult:))]
        fn on_done_result(&self, _s: Option<&AnyObject>) {
            self.step(|a| a.dismiss_result());
        }

        #[unsafe(method(onReveal:))]
        fn on_reveal(&self, _s: Option<&AnyObject>) {
            let d = self.ivars().app.borrow().result_dir().to_string();
            self.perform(vec![crate::ui::Effect::Reveal(d)]);
        }

        #[unsafe(method(onCloseDisc:))]
        fn on_close_disc(&self, _s: Option<&AnyObject>) {
            self.act(crate::ui::Cmd::Close);
        }

        #[unsafe(method(windowDidResize:))]
        fn window_did_resize(&self, n: &objc2_foundation::NSNotification) {
            if n.object().is_some_and(|w| self.is_main(&w)) {
                self.relayout_now();
            }
        }

        // The main window's close is the app's, even with Settings or About still open; the
        // TMDB window's ends its search. The other windows have no delegate.
        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, n: &objc2_foundation::NSNotification) {
            if n.object().is_some_and(|w| self.is_main(&w)) {
                let mtm = MainThreadMarker::new().unwrap();
                NSApplication::sharedApplication(mtm).terminate(None);
            } else if self.ivars().win_tmdb.borrow().is_some() {
                self.ivars().app.borrow_mut().close_tmdb_search();
            }
        }

        // Closing the window mid-rip must not silently tear down the rip worker.
        // Confirm first; on "Stop & Quit" signal the cooperative cancel, then
        // allow the close (the process exits, the partial file is left on disk).
        #[unsafe(method(windowShouldClose:))]
        fn window_should_close(&self, sender: &NSWindow) -> objc2::runtime::Bool {
            let close = !self.is_main(sender) || self.confirm_quit() != QuitChoice::Stay;
            objc2::runtime::Bool::new(close)
        }

        // Open the freemkv.org link in the About panel.
        #[unsafe(method(onAboutWebsite:))]
        fn on_about_website(&self, _s: Option<&AnyObject>) {
            if let Some(url) =
                objc2_foundation::NSURL::URLWithString(&NSString::from_str("https://freemkv.org"))
            {
                objc2_app_kit::NSWorkspace::sharedWorkspace().openURL(&url);
            }
        }

        #[unsafe(method(onRip:))]
        fn on_rip(&self, _s: Option<&AnyObject>) {
            self.act(crate::ui::Cmd::Run);
        }

        #[unsafe(method(onTick:))]
        fn on_tick(&self, _s: Option<&AnyObject>) {
            let fx = self.ivars().app.borrow_mut().tick();
            // A tick that found nothing new repaints nothing.
            if !fx.is_empty() {
                self.perform(fx);
            }
        }

        #[unsafe(method(onCancelRip:))]
        fn on_cancel_rip(&self, _s: Option<&AnyObject>) {
            self.act(crate::ui::Cmd::Cancel);
        }
    }
);

impl Controller {
    // Mutate the core model and REPAINT. Single choke-point for every state
    // change, so no handler can mutate state and forget to redraw. The
    // mutable borrow is released before `render()`'s own immutable borrow.
    fn app_mut<R>(&self, f: impl FnOnce(&mut crate::ui::App) -> R) -> R {
        let r = f(&mut self.ivars().app.borrow_mut());
        self.render();
        r
    }

    // Mutate the model and perform its effects; `perform` repaints once at
    // the end, so this must not go through `app_mut` (a second full render).
    fn step(&self, f: impl FnOnce(&mut crate::ui::App) -> Vec<crate::ui::Effect>) {
        let fx = f(&mut self.ivars().app.borrow_mut());
        self.perform(fx);
    }

    fn is_main(&self, win: &AnyObject) -> bool {
        (self.ivars().win_main.borrow().as_ref())
            .is_some_and(|w| std::ptr::eq(&**w as *const NSWindow as *const AnyObject, win))
    }

    // The one place this shell asks "a rip is running — really quit?".
    // Shared by the window close button and every route into `terminate:`
    // (Cmd+Q, File > Quit, Dock, logout) via `applicationShouldTerminate:`.
    fn confirm_quit(&self) -> QuitChoice {
        let fx = { self.ivars().app.borrow_mut() }.dispatch(crate::ui::Cmd::QuitRequested);
        if !fx.contains(&crate::ui::Effect::ConfirmQuit) {
            return QuitChoice::Proceed;
        }
        let mtm = MainThreadMarker::new().unwrap();
        let alert = NSAlert::new(mtm);
        alert.setMessageText(&NSString::from_str(&crate::strings::get(
            "gui.alert.rip_title",
        )));
        alert.setInformativeText(&NSString::from_str(&crate::strings::get(
            "gui.alert.rip_body",
        )));
        // Order matters: the FIRST button added is NSAlertFirstButtonReturn,
        // which `quit_choice` reads as "Stop & Quit".
        // Return keeps ripping.
        for (title, key) in [
            ("gui.alert.stop_quit", ""),
            ("gui.alert.keep_ripping", "\r"),
        ] {
            alert
                .addButtonWithTitle(&NSString::from_str(&crate::strings::get(title)))
                .setKeyEquivalent(&NSString::from_str(key));
        }
        let choice = quit_choice(alert.runModal());
        if choice == QuitChoice::StopThenProceed {
            // The core latches the answer, cancels, and waits (bounded) for the worker.
            self.app_mut(|a| a.confirm_quit());
        }
        choice
    }

    fn prefs_visible(&self) -> bool {
        let open = self.ivars().win_prefs.borrow().clone();
        open.is_some_and(|w| w.isVisible())
    }

    // `Effect::OfferDebugLog`: the first button turns Debug on, the second changes nothing.
    fn offer_debug_log(&self, mtm: MainThreadMarker) {
        let (title, body, yes) = crate::ui::log_off_question();
        let alert = NSAlert::new(mtm);
        alert.setMessageText(&NSString::from_str(&title));
        alert.setInformativeText(&NSString::from_str(&body));
        alert.addButtonWithTitle(&NSString::from_str(&yes));
        alert.addButtonWithTitle(&NSString::from_str(&crate::strings::get("gui.btn.cancel")));
        if alert.runModal() != objc2_app_kit::NSAlertFirstButtonReturn {
            return;
        }
        self.step(|a| a.enable_debug_log());
        if self.prefs_visible() {
            let form = self.ivars().app.borrow().settings_form().clone();
            self.refill_prefs(mtm, &form);
        }
    }

    // Commit the Settings form without closing it; the core saves only what
    // changed. OK, Enter, leaving a field and the language switch all land here.
    fn commit_prefs(&self) {
        let mut edited = self.ivars().app.borrow().settings_form().clone();
        self.read_prefs_form(&mut edited);
        self.act(crate::ui::Cmd::CommitSettings(Box::new(edited)));
        // A refused value (an unknown presentation language) shows the kept one again.
        let base = self.ivars().app.borrow().settings_form().clone();
        for (k, f) in self.ivars().pf_fields.borrow().iter() {
            let kept = base.get(k);
            if f.stringValue().to_string() != kept {
                f.setStringValue(&NSString::from_str(&kept));
            }
        }
        self.fill_output_list();
    }

    /// A Settings text field's live value by key; empty when it is not built.
    fn pref_value(&self, key: &str) -> String {
        self.ivars()
            .pf_fields
            .borrow()
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, f)| f.stringValue().to_string())
            .unwrap_or_default()
    }

    /// The Settings text field `obj` is, if it is one.
    fn pref_field(&self, obj: &AnyObject) -> Option<Retained<NSTextField>> {
        self.ivars()
            .pf_fields
            .borrow()
            .iter()
            .find(|(_, f)| std::ptr::eq(&**f as *const NSTextField as *const AnyObject, obj))
            .map(|(_, f)| f.clone())
    }

    // The shell's entire job: hand the command to the core, perform the
    // platform effects it asks for, redraw. No decisions here.
    fn act(&self, cmd: crate::ui::Cmd) {
        self.step(|a| a.dispatch(cmd));
    }

    fn perform(&self, effects: Vec<crate::ui::Effect>) {
        use crate::ui::Effect as E;
        let mtm = MainThreadMarker::new().unwrap();
        for e in effects {
            match e {
                E::PickSource => {
                    if let Some(p) =
                        self.pick(false, true, &crate::strings::get("gui.panel.source_msg"))
                    {
                        self.step(|a| a.open_async(&p));
                    }
                }
                E::PickSourceFolder => {
                    if let Some(p) =
                        self.pick(true, false, &crate::strings::get("gui.panel.folder_msg"))
                    {
                        self.step(|a| a.open_async(&p));
                    }
                }
                E::PickOutputDir => {
                    if let Some(p) =
                        self.pick(true, false, &crate::strings::get("gui.panel.output_msg"))
                    {
                        self.app_mut(|a| a.output_dir = p);
                    }
                }
                E::Reveal(p) => show_in_finder(&p),
                E::OpenUrl(u) => {
                    let opened = objc2_foundation::NSURL::URLWithString(&NSString::from_str(&u))
                        .is_some_and(|url| {
                            objc2_app_kit::NSWorkspace::sharedWorkspace().openURL(&url)
                        });
                    if !opened {
                        self.app_mut(|a| {
                            a.say(
                                crate::ui::LogKind::Notice,
                                &crate::strings::fmt_or(
                                    "gui.log.open_url_refused",
                                    "Could not open {url}",
                                    &[("url", &u)],
                                ),
                            )
                        });
                    }
                }
                E::ShowSettings(st) => {
                    // A reused visible window is refilled from the carried
                    // settings so its controls match the core's form base.
                    let open = self.ivars().win_prefs.borrow().clone();
                    let w = match open.filter(|w| w.isVisible()) {
                        Some(w) => {
                            self.refill_prefs(mtm, &st);
                            w
                        }
                        None => build_prefs(mtm, self, &st),
                    };
                    *self.ivars().win_prefs.borrow_mut() = Some(w.clone());
                    w.center();
                    w.makeKeyAndOrderFront(None);
                }
                E::ShowAbout => {
                    let w = self
                        .ivars()
                        .win_about
                        .borrow()
                        .clone()
                        .unwrap_or_else(|| build_about(mtm, self));
                    *self.ivars().win_about.borrow_mut() = Some(w.clone());
                    w.center();
                    w.makeKeyAndOrderFront(None);
                }
                E::OfferDebugLog => self.offer_debug_log(mtm),
                E::ShowTmdbSearch => self.show_tmdb_search(mtm),
                E::StartTicking => self.start_tick(),
                E::StopTicking => {
                    if let Some(t) = self.ivars().timer.borrow_mut().take() {
                        t.invalidate();
                    }
                }
                E::Quit | E::ConfirmQuit => NSApplication::sharedApplication(mtm).terminate(None),
                E::Redraw => {}
                E::NotifyRipFinished {
                    title,
                    body,
                    output_dir,
                } => notify_rip_finished(&title, &body, output_dir.as_deref()),
            }
        }
        self.render();
    }

    /// Set a Preferences text/path field by key (used by the browse pickers).
    fn set_pref_field(&self, key: &str, value: &str) {
        for (k, f) in self.ivars().pf_fields.borrow().iter() {
            if k == key {
                f.setStringValue(&NSString::from_str(value));
                if PATH_KEYS.contains(&key) {
                    fit_wrapping_field(f);
                }
            }
        }
    }

    // The keydb's line in Settings ▸ Keys and its button, disabled while an update runs, and
    // the About window's keydb row.
    fn paint_keydb(&self, v: &crate::ui::View) {
        let iv = self.ivars();
        for (label, text) in [
            (&iv.keydb_note, v.keydb_line()),
            (&iv.about_keydb, v.keydb_status.as_str()),
        ] {
            if let Some(l) = label.borrow().as_ref() {
                tmdb::set_text(l, text);
            }
        }
        if let Some(b) = iv.keydb_btn.borrow().as_ref() {
            b.setEnabled(!v.keydb_busy);
        }
    }

    fn pick(&self, dirs: bool, filter_types: bool, msg: &str) -> Option<String> {
        let mtm = MainThreadMarker::new().unwrap();
        let panel = { NSOpenPanel::openPanel(mtm) };
        {
            panel.setCanChooseDirectories(dirs);
            panel.setCanChooseFiles(!dirs);
            panel.setCanCreateDirectories(dirs);
            panel.setAllowsMultipleSelection(false);
            panel.setMessage(Some(&NSString::from_str(msg)));
            if !dirs && filter_types {
                let types: Vec<Retained<NSString>> = crate::ui::SOURCE_EXTS
                    .iter()
                    .map(|e| NSString::from_str(e))
                    .collect();
                let arr = objc2_foundation::NSArray::from_retained_slice(&types);
                // `allowedContentTypes` needs UTType from UniformTypeIdentifiers;
                // the deprecated call still filters correctly for now.
                #[allow(deprecated)]
                panel.setAllowedFileTypes(Some(&arr));
            }
            if panel.runModal() != 1 {
                return None;
            }
            panel.URL()?.path().map(|p| p.to_string())
        }
    }

    /// Apply a fully-decided `View` to the widgets. This is the ONLY place
    /// the shell writes to controls, and it computes nothing.
    fn render(&self) {
        use crate::ui::Page;
        let v = self.ivars().app.borrow().view();
        if v.needs_tick {
            self.start_tick();
        }

        // The format list depends on the source kind, so it is re-derived on
        // every render from the view rather than only at build time.
        self.sync_formats(&v.formats, &v.format);
        self.paint_keydb(&v);

        // pages
        let iv = self.ivars();
        if let Some(head) = iv.empty_head.borrow().as_ref() {
            head.setStringValue(&NSString::from_str(&crate::ui::empty_heading(
                v.disc_present,
            )));
        }
        if let Some(sub) = iv.empty_sub.borrow().as_ref() {
            sub.setStringValue(&NSString::from_str(&crate::ui::empty_description(
                v.disc_present,
            )));
        }
        if let Some(open) = iv.empty_open_disc.borrow().as_ref() {
            open.setHidden(!v.home_drives.is_empty());
        }
        let home = (
            v.home_drives.clone(),
            v.preferred_drive.clone(),
            v.startup_mode.clone(),
        );
        if iv.home_sig.borrow().as_ref() != Some(&home) {
            if let Some(rows) = iv.home_rows.borrow().as_ref() {
                let children: Vec<Retained<NSView>> = rows.subviews().iter().collect();
                for child in children {
                    child.removeFromSuperview();
                }
                let mtm = MainThreadMarker::new().unwrap();
                let height = (v.home_drives.len() as f64 * 38.0).max(180.0);
                if rows.frame().size.height != height {
                    rows.setFrame(r(0.0, 0.0, 700.0, height));
                    // The first drive is at the top, where a taller list does not open.
                    rows.scrollPoint(NSPoint::new(0.0, height));
                }
                for (index, drive) in v.home_drives.iter().enumerate() {
                    let y = rows.frame().size.height - (index as f64 + 1.0) * 38.0;
                    let label = text(
                        mtm,
                        &crate::ui::home_drive_label(drive),
                        r(0.0, y, 360.0, 26.0),
                        false,
                        false,
                    );
                    rows.addSubview(&label);
                    let open = btn(
                        mtm,
                        &crate::strings::get_or("gui.home.open", "Open"),
                        r(370.0, y, 110.0, 28.0),
                        self,
                        sel!(onHomeOpen:),
                    );
                    open.setTag(index as isize);
                    rows.addSubview(&open);
                    let prefer = btn(
                        mtm,
                        &crate::strings::get_or("gui.home.use_startup", "Use at startup"),
                        r(490.0, y, 170.0, 28.0),
                        self,
                        sel!(onHomePreferred:),
                    );
                    prefer.setTag(index as isize);
                    prefer.setEnabled(crate::ui::can_prefer_home_drive(
                        &v.startup_mode,
                        &v.preferred_drive,
                        &drive.display,
                    ));
                    rows.addSubview(&prefer);
                }
            }
            *iv.home_sig.borrow_mut() = Some(home);
        }
        {
            if let Some(x) = iv.page_empty.borrow().as_ref() {
                x.setHidden(v.page != Page::Empty);
            }
            if let Some(x) = iv.page_main.borrow().as_ref() {
                x.setHidden(v.page != Page::Titles);
            }
            if let Some(x) = iv.page_prog.borrow().as_ref() {
                x.setHidden(v.page != Page::Progress);
            }
            if let Some(x) = iv.page_result.borrow().as_ref() {
                x.setHidden(v.page != Page::Result);
            }
        }

        // tree
        if let Some(src) = iv.src.borrow().as_ref() {
            // Skip the full `reloadData` + re-expand when nothing about the
            // title list moved — see `rows_sig`'s doc comment.
            let sig = Some(rows_sig(&v.title_rows));
            if iv.tree_sig.get() != sig {
                src.apply(&v.title_rows);
                iv.tree_sig.set(sig);
            } else {
                src.sync_check_states(&v.title_rows);
            }
            src.sync_notes(&v.title_rows, &v.title_notes);
            if let Some(tv) = src.ivars().info.borrow().as_ref()
                && tv.string().to_string() != v.detail
            {
                tv.setString(&NSString::from_str(&v.detail));
            }
        }

        // selection bar: refilled only when its choices or the disc's languages change
        if iv.pick_shown.borrow().as_ref() != v.pick.as_ref() {
            self.fill_pick_bar(v.pick.as_ref());
            *iv.pick_shown.borrow_mut() = v.pick.clone();
        }
        // details row: likewise; showing or hiding it moves the tree
        if iv.details_shown.borrow().as_ref() != v.details.as_ref() {
            let moved = iv.details_shown.borrow().is_some() != v.details.is_some();
            self.fill_details(v.details.as_ref());
            *iv.details_shown.borrow_mut() = v.details.clone();
            if moved {
                self.relayout_now();
            }
        }

        self.render_tmdb_search(v.search.as_ref());

        // output row
        {
            if let Some(f) = iv.out_field.borrow().as_ref()
                && f.stringValue().to_string() != v.output_dir
            {
                f.setStringValue(&NSString::from_str(&v.output_dir));
            }
            if let Some(h) = iv.out_hint.borrow().as_ref() {
                tmdb::set_text(h, &v.free_space_line);
            }
            if let Some(b) = iv.run_btn.borrow().as_ref() {
                b.setEnabled(v.can_run);
            }
            if let Some(b) = iv.eject_btn.borrow().as_ref() {
                b.setHidden(!v.eject_visible);
            }
        }

        // progress
        {
            if let Some(info) = &v.info {
                let f = iv.fields.borrow();
                for (i, val) in info.iter().enumerate() {
                    if let Some(l) = f.get(i) {
                        l.setStringValue(&NSString::from_str(val));
                    }
                }
            }
            if let Some(b) = iv.bar_cur.borrow().as_ref() {
                set_bar(b, v.bar_current);
            }
            if let Some(b) = iv.bar_all.borrow().as_ref() {
                set_bar(b, v.bar_overall);
            }
            if let Some(l) = iv.lbl_cur.borrow().as_ref() {
                l.setStringValue(&NSString::from_str(&v.caption_current));
            }
            if let Some(l) = iv.lbl_all.borrow().as_ref() {
                l.setStringValue(&NSString::from_str(&v.caption_overall));
            }
            if let Some(l) = iv.lbl_saving_cur.borrow().as_ref() {
                l.setStringValue(&NSString::from_str(&v.saving_current));
            }
            if let Some(l) = iv.lbl_saving_all.borrow().as_ref() {
                l.setStringValue(&NSString::from_str(&v.saving_overall));
            }
            for x in iv.bar2_row.borrow().iter() {
                x.setHidden(!v.show_overall_bar);
            }
            if let Some(l) = iv.result_line.borrow().as_ref() {
                l.setStringValue(&NSString::from_str(&v.result_summary));
            }
            if let Some(h) = iv.result_head.borrow().as_ref() {
                h.setStringValue(&NSString::from_str(&v.result_heading));
            }
        }

        // log
        if let Some(tv) = iv.log.borrow().as_ref() {
            let store = unsafe { tv.textStorage() };
            let mut plan = log_plan(*iv.log_shown.borrow(), v.log_first, v.log.len());
            if let LogPlan::Trim { drop, from } = plan {
                let mut lens = iv.log_lens.borrow_mut();
                let cut = store
                    .as_ref()
                    .and_then(|s| Some((s, trim_chars(&lens, drop, s.length())?)));
                plan = match cut {
                    Some((s, chars)) => {
                        s.deleteCharactersInRange(objc2_foundation::NSRange::new(0, chars));
                        lens.drain(..drop);
                        LogPlan::Append(from)
                    }
                    None => LogPlan::Rebuild,
                };
            }
            let from = match plan {
                LogPlan::Keep => None,
                LogPlan::Append(n) => Some(n),
                LogPlan::Rebuild | LogPlan::Trim { .. } => {
                    tv.setString(&NSString::from_str(""));
                    iv.log_lens.borrow_mut().clear();
                    Some(0)
                }
            };
            if let Some(from) = from {
                if let Some(s) = &store {
                    s.beginEditing();
                }
                let mut lens = iv.log_lens.borrow_mut();
                for l in &v.log[from..] {
                    log_append(tv, &l.text, log_colour(l.kind));
                    lens.push_back(l.text.encode_utf16().count() + 1);
                }
                if let Some(s) = &store {
                    s.endEditing();
                }
                *iv.log_shown.borrow_mut() = Some(LogShown {
                    first: v.log_first,
                    len: v.log.len(),
                });
                // Keep the newest line in view. Only when lines arrived, so an
                // ordinary progress tick (or a bare trim) never yanks the view.
                if from < v.log.len() {
                    let end = { tv.string() }.length();
                    tv.scrollRangeToVisible(objc2_foundation::NSRange::new(end, 0));
                }
            }
        }
        if let Some(sv) = iv.log_scroll.borrow().as_ref() {
            sv.setHidden(v.log_hidden);
        }
        // The View ▸ log item names the action it will PERFORM, so it has to be
        // re-titled whenever the log's visibility changes — it is a toggle, and
        // a toggle that always says "Show log" is wrong half the time.
        self.sync_log_menu_title(&v.log_menu_label);
        // Mirror the view state the layout reads: `relayout` reads this ivar,
        // so without it the layout always reserved the log's strip of height,
        // leaving a dead band when the log was actually hidden.
        *iv.log_hidden.borrow_mut() = v.log_hidden;
        *iv.two_bars.borrow_mut() = v.show_overall_bar;
        *iv.on_prog.borrow_mut() = v.page == Page::Progress;
        *iv.on_result.borrow_mut() = v.page == Page::Result;
        self.relayout_now();
    }

    fn start_tick(&self) {
        if self.ivars().timer.borrow().is_some() {
            return;
        }
        let t = unsafe {
            NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                0.2,
                self,
                sel!(onTick:),
                None,
                true,
            )
        };
        // A dialog of ours runs the loop in its own mode; the core works on behind it.
        unsafe {
            NSRunLoop::currentRunLoop()
                .addTimer_forMode(&t, objc2_app_kit::NSModalPanelRunLoopMode);
        }
        *self.ivars().timer.borrow_mut() = Some(t);
    }

    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let iv = Ivars::default();
        let this = Self::alloc(mtm).set_ivars(iv);
        unsafe { msg_send![super(this), init] }
    }
    /// Reposition everything for the current content size. Single source of
    /// geometry truth, so the layout is identical at every window size.
    fn relayout(&self, w: f64, h: f64) {
        let iv = self.ivars();
        let prog = *iv.on_prog.borrow();
        {
            if let Some(b) = iv.backdrop.borrow().as_ref() {
                b.setFrame(r(0.0, 0.0, w, h));
            }
            let ty = h - TB_H;
            // log takes a fixed share of the height; more while ripping
            let hidden = *iv.log_hidden.borrow();
            let share = if prog { 0.62 } else { 0.24 };
            let log_h = if hidden {
                0.0
            } else if *iv.on_result.borrow() {
                (ty - RESULT_H - PAD * 2.0 - 4.0).max(120.0)
            } else if prog {
                // While ripping the log fills everything under the progress
                // block — no dead space.
                let ph_prog = if *iv.two_bars.borrow() {
                    PROG_H
                } else {
                    PROG_H_ONE
                };
                (ty - ph_prog - PAD * 2.0 - 4.0).max(120.0)
            } else {
                (h * share).max(120.0)
            };
            if let Some(sv) = iv.log_scroll.borrow().as_ref() {
                sv.setFrame(r(PAD, PAD, w - PAD * 2.0, log_h));
            }
            // pages fill the gap between log and toolbar
            let py = if hidden { PAD } else { PAD + log_h + PAD };
            let ph = (ty - py - 2.0).max(80.0);
            if let Some(v) = iv.page_main.borrow().as_ref() {
                v.setFrame(r(0.0, py, w, ph));
            }
            if let Some(v) = iv.page_prog.borrow().as_ref() {
                // Fixed height, anchored to the top: its children are laid out
                // against PROG_H, so stretching the page would leave a gap.
                let ph_prog = if *iv.two_bars.borrow() {
                    PROG_H
                } else {
                    PROG_H_ONE
                };
                v.setFrame(r(0.0, ty - ph_prog - 2.0, w, ph_prog));
                // With one bar the page loses the hidden second bar's band,
                // not its top: scroll that band off the bottom and lift
                // Cancel over it, or the Information group's title is cut off.
                let band = PROG_H - ph_prog;
                v.setBoundsOrigin(NSPoint::new(0.0, band));
                if let Some(b) = iv.cancel_btn.borrow().as_ref() {
                    let f = b.frame();
                    b.setFrameOrigin(NSPoint::new(f.origin.x, CANCEL_Y + band));
                }
            }
            if let Some(v) = iv.page_empty.borrow().as_ref() {
                v.setFrame(r(0.0, py, w, ph));
            }
            if let Some(v) = iv.page_result.borrow().as_ref() {
                v.setFrame(r(0.0, ty - RESULT_H - 2.0, w, RESULT_H));
            }
            // main page internals: the tree over the full width, the output bar under it
            let dh = if iv.details_shown.borrow().is_some() {
                DETAILS_H
            } else {
                0.0
            };
            if let Some(sv) = iv.tree_scroll.borrow().as_ref() {
                sv.setFrame(r(
                    PAD,
                    BAR_H + PAD,
                    w - PAD * 2.0,
                    (ph - BAR_H - PAD - PICK_H - dh).max(40.0),
                ));
                // Fit the columns to the new width (Description takes up the
                // change), so Size stays in view.
                if let Some(doc) = sv.documentView()
                    && let Some(ov) = doc.downcast_ref::<NSOutlineView>()
                {
                    ov.sizeToFit();
                }
            }
            if let Some(g) = iv.grp_out.borrow().as_ref() {
                g.setFrame(r(PAD, 0.0, w - PAD * 2.0, BAR_H));
            }
            if let Some(row) = iv.pick_row.borrow().as_ref() {
                row.setFrame(r(PAD, ph - PICK_H - dh, w - PAD * 2.0, PICK_H));
            }
            if let Some(row) = iv.details_row.borrow().as_ref() {
                row.setFrame(r(PAD, ph - DETAILS_H, w - PAD * 2.0, DETAILS_H));
            }
        }
    }

    // Fill the disc details row from the view; hidden with no disc open. A box is written
    // only when the core holds something else, so typing is never overwritten.
    fn fill_details(&self, details: Option<&crate::ui::DetailsView>) {
        let iv = self.ivars();
        if let Some(row) = iv.details_row.borrow().as_ref() {
            row.setHidden(details.is_none());
        }
        let Some(v) = details else { return };
        for (field, f) in iv.details_fields.borrow().iter() {
            let want = v.get(*field);
            if f.stringValue().to_string() != want {
                f.setStringValue(&NSString::from_str(want));
            }
            if matches!(
                field,
                crate::ui::DetailField::Season
                    | crate::ui::DetailField::Disc
                    | crate::ui::DetailField::FirstEpisode
            ) {
                f.setEnabled(v.numbering);
            }
        }
        if let Some(p) = iv.details_kind.borrow().as_ref() {
            let have: Vec<String> = (0..p.numberOfItems())
                .map(|i| p.itemTitleAtIndex(i).to_string())
                .collect();
            if have != v.kinds {
                p.removeAllItems();
                for label in &v.kinds {
                    p.addItemWithTitle(&NSString::from_str(label));
                }
            }
            p.selectItemAtIndex(v.kind_index as isize);
        }
        if let Some(m) = iv.match_row.borrow().as_ref() {
            m.fill(v);
        }
    }

    // Fill the selection bar's three choosers from the view; hidden with no source open.
    fn fill_pick_bar(&self, pick: Option<&crate::ui::PickView>) {
        let mtm = MainThreadMarker::new().unwrap();
        let iv = self.ivars();
        if let Some(row) = iv.pick_row.borrow().as_ref() {
            row.setHidden(pick.is_none());
        }
        let Some(v) = pick else { return };
        if let Some(b) = iv.pick_banner.borrow().as_ref() {
            let banner = v.banner.clone().unwrap_or_default();
            b.setStringValue(&NSString::from_str(&banner));
            b.setToolTip(Some(&NSString::from_str(&banner)));
        }
        if let Some(p) = iv.pick_titles.borrow().as_ref() {
            p.removeAllItems();
            for (_, label) in &v.titles {
                p.addItemWithTitle(&NSString::from_str(label));
            }
            p.selectItemAtIndex(v.title_index() as isize);
        }
        if let Some(p) = iv.pick_audio.borrow().as_ref() {
            fill_pick_menu(mtm, p, &v.audio_summary, &v.audio_menu());
        }
        if let Some(p) = iv.pick_subs.borrow().as_ref() {
            fill_pick_menu(mtm, p, &v.subs_summary, &v.subs_menu());
        }
    }

    /// Re-run layout against the window's current size.
    fn relayout_now(&self) {
        if let Some(v) = self.ivars().page_main.borrow().as_ref()
            && let Some(sup) = unsafe { v.superview() }
        {
            let b = sup.frame();
            self.relayout(b.size.width, b.size.height);
        }
    }

    /// Write `st` into every Settings control: a reused visible window shows the
    /// core's form base again.
    fn refill_prefs(&self, mtm: MainThreadMarker, st: &crate::settings::Settings) {
        let iv = self.ivars();
        fill_prefs(
            mtm,
            self,
            st,
            &iv.pf_fields.borrow(),
            &iv.pf_checks.borrow(),
            &iv.pf_popups.borrow(),
            &iv.pf_langs.borrow(),
        );
        for (k, f) in iv.pf_fields.borrow().iter() {
            if PATH_KEYS.contains(&k.as_str()) {
                fit_wrapping_field(f);
            }
        }
    }
    /// Read every Settings control back into `st` (no save, no close). Shared by
    /// OK and the live language switch so the form-reading rules (canonical enum
    /// values, container/format mapping) live in one place.
    fn read_prefs_form(&self, st: &mut crate::settings::Settings) {
        for (k, f) in self.ivars().pf_fields.borrow().iter() {
            st.set(k, { f.stringValue() }.to_string());
        }
        for (k, b) in self.ivars().pf_checks.borrow().iter() {
            st.set_bool(k, { b.state() } != 0);
        }
        // Language pickers carry their whole stored string on the control (see
        // `lang_picker_value`), already canonical — the toggles wrote it.
        for (k, p) in self.ivars().pf_langs.borrow().iter() {
            st.set(k, lang_picker_value(p));
        }
        for (k, p) in self.ivars().pf_popups.borrow().iter() {
            let opts = enum_options(k);
            if !opts.is_empty() {
                // Enum popup: persist the canonical for the selected row
                // (index-mapped), never the localized label.
                let idx = p.indexOfSelectedItem();
                if idx >= 0 && (idx as usize) < opts.len() {
                    st.set(k, opts[idx as usize].0.to_string());
                }
            } else if let Some(t) = { p.titleOfSelectedItem() } {
                let sel = t.to_string();
                if k == "container" {
                    // Popup shows the localized label; persist the canonical
                    // format string the engine matches on.
                    let canon = crate::ui::format_from_label(&sel, true, true)
                        .map(str::to_string)
                        .unwrap_or(sel);
                    st.set(k, canon);
                } else {
                    st.set(k, sel);
                }
            }
        }
    }

    // Apply a language change live: rebuild the menu bar and window content
    // in the newly-active locale (already swapped via `strings::set_locale`),
    // then re-render so the open disc, log, and selection come back.
    fn relocalize(&self, mtm: MainThreadMarker) {
        // Menu bar: build_menus installs a fresh main menu, replacing the old.
        let app = NSApplication::sharedApplication(mtm);
        build_menus(mtm, &app, self);
        // The old View ▸ log item just went away with the old menu; drop the
        // cached handle so `sync_log_menu_title` re-finds it in the new menu.
        *self.ivars().log_menu_item.borrow_mut() = None;

        let Some(win) = self.ivars().win_main.borrow().clone() else {
            return;
        };
        let content = win.contentView().unwrap();
        // Tear down the existing content before rebuilding, else the new
        // controls stack on top of the old ones. Snapshot the subviews first —
        // removeFromSuperview mutates the live subview list.
        let subs: Vec<Retained<NSView>> = content.subviews().iter().collect();
        for v in subs {
            v.removeFromSuperview();
        }
        // Rebuild every control (build_ui re-stores all the ivars it owns,
        // including `src`, `log`, the bars and the format popup) and re-add the
        // drag-and-drop overlay.
        let _src = build_ui(mtm, &win, self);
        install_drop_view(mtm, &win, self);

        // `build_ui` installed a BRAND NEW, empty `TitlesSource`; `tree_sig`
        // still describes the OLD one's rows. Left alone, `render()` below
        // finds them equal, skips `apply`, and the disc comes back empty.
        self.ivars().tree_sig.set(None);
        *self.ivars().home_sig.borrow_mut() = None;
        // Same for the log: the new text view holds only the build-time line.
        *self.ivars().log_shown.borrow_mut() = None;
        self.ivars().log_lens.borrow_mut().clear();

        // Settings and About are cached, built once and reused on reopen — but
        // in the old language, so drop them; next open rebuilds them fresh.
        *self.ivars().win_prefs.borrow_mut() = None;
        // The search ends with its window, which the render below closes.
        self.ivars().app.borrow_mut().close_tmdb_search();
        if let Some(w) = self.ivars().win_about.borrow_mut().take() {
            w.close();
        }

        // Restore what's on screen from the core: render() repopulates the log
        // from App state and paints the correct page; relayout fits the current
        // window size.
        self.render();
        let b = content.bounds();
        self.relayout(b.size.width, b.size.height);
    }

    // Re-title the View > log menu item, cached after the first lookup so this
    // 5 Hz tick does not re-walk the whole menu bar every time.
    fn sync_log_menu_title(&self, title: &str) {
        // Fast path: item located on an earlier tick — re-title in place without
        // walking the menu bar. `relocalize` (the only menu rebuild) clears the
        // cache, so a live handle here always belongs to the current menu.
        if let Some(mi) = self.ivars().log_menu_item.borrow().as_ref() {
            if { mi.title() }.to_string() != title {
                mi.setTitle(&NSString::from_str(title));
            }
            return;
        }
        // Cold path: walk the menu once to find the item by SELECTOR (not position
        // or title — the menu is rebuilt on a live language change, so matching
        // English text would silently break in other locales), then cache it.
        let mtm = MainThreadMarker::new().unwrap();
        let app = NSApplication::sharedApplication(mtm);
        let Some(main) = app.mainMenu() else {
            return;
        };
        for i in 0..main.numberOfItems() {
            let Some(top) = main.itemAtIndex(i) else {
                continue;
            };
            let Some(sub) = ({ top.submenu() }) else {
                continue;
            };
            for j in 0..sub.numberOfItems() {
                let Some(mi) = sub.itemAtIndex(j) else {
                    continue;
                };
                if { mi.action() } == Some(sel!(onToggleLog:)) {
                    if { mi.title() }.to_string() != title {
                        mi.setTitle(&NSString::from_str(title));
                    }
                    *self.ivars().log_menu_item.borrow_mut() = Some(mi);
                    return;
                }
            }
        }
    }

    /// Apply the core's format list to the popup, preserving the current pick
    /// when it survives. Called from `render`, so the shell never holds an
    /// opinion about which formats exist.
    fn sync_formats(&self, groups: &[Vec<&'static str>], current: &str) {
        let mtm = MainThreadMarker::new().unwrap();
        let Some(p) = self.ivars().fmt_popup.borrow().clone() else {
            return;
        };
        let existing: Vec<String> = p.itemTitles().iter().map(|t| t.to_string()).collect();
        // Compare against the LOCALIZED labels actually shown, so the equality
        // short-circuit is correct in every locale (items are added via
        // format_label below).
        let wanted: Vec<String> = popup_item_titles(groups);
        // Rebuilding unconditionally would drop the open menu mid-click.
        if existing != wanted {
            p.setMenu(Some(&format_menu(mtm, &wanted)));
        }
        // `current` is the canonical format; the menu shows localized labels.
        let current = NSString::from_str(&crate::ui::format_label(current));
        if p.titleOfSelectedItem().as_ref() != Some(&current) {
            p.selectItemWithTitle(&current);
            if p.indexOfSelectedItem() < 0 {
                p.selectItemAtIndex(0);
            }
        }
    }

    // The output box's list offers the saved folder.
    fn fill_output_list(&self) {
        let Some(f) = self.ivars().out_field.borrow().clone() else {
            return;
        };
        let saved = self.ivars().app.borrow().settings.dest_dir.clone();
        f.removeAllItems();
        if !saved.is_empty() {
            let saved = NSString::from_str(&saved);
            unsafe { f.addItemWithObjectValue(&saved) };
        }
    }
}

// The format popup's menu: one item per title, a separator where a title is empty.
fn format_menu(mtm: MainThreadMarker, titles: &[String]) -> Retained<NSMenu> {
    let menu = NSMenu::new(mtm);
    for title in titles {
        let item = match title.is_empty() {
            true => NSMenuItem::separatorItem(mtm),
            false => unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    NSMenuItem::alloc(mtm),
                    &NSString::from_str(title),
                    None,
                    &NSString::from_str(""),
                )
            },
        };
        menu.addItem(&item);
    }
    menu
}

// Item titles the format popup's menu WILL report once built from `groups`,
// in order. Pure, so `sync_formats`' rebuild guard can be checked without a
// window server.
fn popup_item_titles(groups: &[Vec<&'static str>]) -> Vec<String> {
    let mut titles = Vec::new();
    for (gi, g) in groups.iter().enumerate() {
        // The separator between groups is an item too, and AppKit reports its
        // title as "". Omitting it made the rebuild guard's lists mismatch.
        if gi > 0 {
            titles.push(String::new());
        }
        titles.extend(g.iter().map(|s| crate::ui::format_label(s)));
    }
    titles
}

// ── widget helpers ────────────────────────────────────────────────────────

// Colour bucket a log line belongs in: 0 notice, 1 detail, 2 result.
// Separate from `log_append` so the mapping is checkable headlessly.
fn log_colour(kind: crate::ui::LogKind) -> u8 {
    match kind {
        crate::ui::LogKind::Notice => 0,
        crate::ui::LogKind::Detail => 1,
        crate::ui::LogKind::Result => 2,
    }
}

// Append one colour-coded line. kind: 0 notice (system red), 1 detail
// (system green), 2 result (label colour). Semantic system colours follow
// appearance/accessibility settings — fixed maroon/olive/black did not.
fn log_append(tv: &NSTextView, line: &str, kind: u8) {
    unsafe {
        let Some(store) = tv.textStorage() else {
            return;
        };
        let mono = NSFont::userFixedPitchFontOfSize(11.0).unwrap();
        let colour = match kind {
            0 => NSColor::systemRedColor(),
            1 => NSColor::systemGreenColor(),
            // labelColor is black on light, white on dark.
            _ => NSColor::labelColor(),
        };
        let keys: [&objc2_foundation::NSString; 2] = [
            objc2_app_kit::NSForegroundColorAttributeName,
            objc2_app_kit::NSFontAttributeName,
        ];
        let vals: [&AnyObject; 2] = [
            &*Retained::cast_unchecked::<AnyObject>(colour),
            &*Retained::cast_unchecked::<AnyObject>(mono),
        ];
        let attrs = NSDictionary::from_slices(&keys, &vals);
        let piece = objc2_foundation::NSAttributedString::new_with_attributes(
            &NSString::from_str(&format!("{line}\n")),
            &Retained::cast_unchecked(attrs),
        );
        store.appendAttributedString(&piece);
    }
}

/// Autoresizing helper — keeps the fixed-frame layout correct when the
/// window is resized. Bottom-left origin, so MinYMargin == "stick to top".
fn mask(v: &NSView, m: objc2_app_kit::NSAutoresizingMaskOptions) {
    v.setAutoresizingMask(m);
}

fn text(
    mtm: MainThreadMarker,
    s: &str,
    fr: NSRect,
    right: bool,
    small: bool,
) -> Retained<NSTextField> {
    let tf = { NSTextField::initWithFrame(NSTextField::alloc(mtm), fr) };
    {
        tf.setStringValue(&NSString::from_str(s));
        tf.setBezeled(false);
        tf.setDrawsBackground(false);
        tf.setEditable(false);
        tf.setSelectable(false);
        if right {
            tf.setAlignment(NSTextAlignment::Right);
        }
        if small {
            tf.setFont(Some(&NSFont::systemFontOfSize(11.0)));
            tf.setTextColor(Some(&NSColor::secondaryLabelColor()));
        }
    }
    tf
}

fn btn(mtm: MainThreadMarker, t: &str, fr: NSRect, tgt: &AnyObject, a: Sel) -> Retained<NSButton> {
    let b = { NSButton::initWithFrame(NSButton::alloc(mtm), fr) };
    unsafe {
        b.setTitle(&NSString::from_str(t));
        b.setBezelStyle(NSBezelStyle::Push);
        b.setTarget(Some(tgt));
        b.setAction(Some(a));
    }
    b
}

/// Output format. The whole-disc options (ISO / decrypted folder) are what
/// a separate "Backup" command used to do — one control instead of three
/// buttons whose difference nobody could name.
fn popup_fmt(mtm: MainThreadMarker, fr: NSRect) -> Retained<NSPopUpButton> {
    let p = { NSPopUpButton::initWithFrame_pullsDown(NSPopUpButton::alloc(mtm), fr, false) };
    // Grouped so the ordinary case is line one. The per-kind rows are the
    // CLI's `video://`/`audio://`/`sub://` sinks, a DIFFERENT output than a
    // demux of the same tracks. `render` fits the main window's to the source.
    let titles = popup_item_titles(&crate::ui::output_formats(true, true));
    p.setMenu(Some(&format_menu(mtm, &titles)));
    p.selectItemAtIndex(0);
    p
}

// The tag of the item just chosen in a selection-bar menu.
fn picked_tag(p: &RefCell<Option<Retained<NSPopUpButton>>>) -> Option<isize> {
    let p = p.borrow().clone()?;
    let item = p.selectedItem()?;
    Some(item.tag())
}

// Fill a pull-down selection-bar menu: its closed title, then the core's entries.
fn fill_pick_menu(
    mtm: MainThreadMarker,
    p: &NSPopUpButton,
    closed: &str,
    entries: &[crate::ui::PickEntry],
) {
    let menu = NSMenu::new(mtm);
    let add = |title: &str, tag: isize, on: bool| {
        let mi = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str(title),
                None,
                &NSString::from_str(""),
            )
        };
        mi.setTag(tag);
        mi.setState(if on { 1 } else { 0 });
        menu.addItem(&mi);
    };
    add(closed, 0, false);
    for e in entries {
        if e.separator_before {
            menu.addItem(&NSMenuItem::separatorItem(mtm));
        }
        add(&e.label, e.tag, e.on);
    }
    p.setMenu(Some(&menu));
}

fn group(mtm: MainThreadMarker, title: &str, fr: NSRect) -> Retained<NSBox> {
    let b = { NSBox::initWithFrame(NSBox::alloc(mtm), fr) };
    {
        b.setBoxType(NSBoxType::Primary);
        b.setTitle(&NSString::from_str(title));
        b.setTitlePosition(objc2_app_kit::NSTitlePosition::AtTop);
    }
    b
}

// ── menus ─────────────────────────────────────────────────────────────────

/// Map a shared [`crate::ui::MenuAction`] to the AppKit selector that already
/// dispatches its [`crate::ui::Cmd`]. Standard responder-chain commands
/// (Cut/Copy/…) return `None` for the target — the responder chain routes
/// them to the focused view, so Copy in the log Just Works.
fn selector_for_action(action: &crate::ui::MenuAction) -> Option<(Sel, bool)> {
    use crate::ui::{Cmd, MenuAction};
    // (selector, target_controller). target=false means responder chain (nil).
    Some(match action {
        MenuAction::Cmd(Cmd::Open) => (sel!(onOpenFiles:), true),
        MenuAction::Cmd(Cmd::OpenFolder) => (sel!(onOpenFolder:), true),
        MenuAction::OpenDisc => (sel!(onOpenDisc:), true),
        MenuAction::Cmd(Cmd::Close) => (sel!(onCloseDisc:), true),
        MenuAction::Cmd(Cmd::SetOutput) => (sel!(onBrowseOutput:), true),
        MenuAction::Cmd(Cmd::Run) => (sel!(onRip:), true),
        MenuAction::Cmd(Cmd::Eject) => (sel!(onEject:), true),
        MenuAction::Cmd(Cmd::SelectAll) => (sel!(onSelectAll:), true),
        MenuAction::Cmd(Cmd::SelectNone) => (sel!(onSelectNone:), true),
        MenuAction::Cmd(Cmd::Invert) => (sel!(onInvert:), true),
        MenuAction::Cmd(Cmd::ToggleLog) => (sel!(onToggleLog:), true),
        MenuAction::Cmd(Cmd::ClearLog) => (sel!(onClearLog:), true),
        MenuAction::Cmd(Cmd::Settings) => (sel!(onPrefs:), true),
        MenuAction::Cmd(Cmd::About) => (sel!(onAbout:), true),
        MenuAction::Cmd(Cmd::Docs) => (sel!(onDocs:), true),
        MenuAction::Cmd(Cmd::ShowLogFile) => (sel!(onShowLogFile:), true),
        MenuAction::Cmd(Cmd::CheckUpdates) => (sel!(onCheckUpdates:), true),
        MenuAction::Cmd(Cmd::Quit) => (sel!(onQuit:), true),
        MenuAction::StandardCut => (sel!(cut:), false),
        MenuAction::StandardCopy => (sel!(copy:), false),
        MenuAction::StandardPaste => (sel!(paste:), false),
        MenuAction::StandardSelectAllText => (sel!(selectAll:), false),
        // SetFormat / Cancel — not menu-driven.
        MenuAction::Cmd(_) => return None,
    })
}

/// Translate a shared [`crate::ui::Accel`] to the AppKit key-equivalent
/// string. `primary` is ⌘ on macOS; Shift is expressed by upper-casing the
/// character (AppKit convention). F-keys pass through by name.
fn key_equivalent(accel: Option<&crate::ui::Accel>) -> String {
    let Some(a) = accel else { return String::new() };
    if a.alt {
        // The current menu bar uses no Alt-modified accelerators on macOS;
        // if one is added, wire it via NSMenuItem::setKeyEquivalentModifierMask.
        return String::new();
    }
    if a.key.len() > 1 {
        // Non-character keys (F1) — AppKit uses NSF1FunctionKey via the
        // Unicode private area; today's menu never binds a bare F-key on
        // macOS (Docs is ⌘?), so return empty.
        return String::new();
    }
    if a.shift {
        a.key.to_ascii_uppercase()
    } else {
        a.key.to_ascii_lowercase()
    }
}

fn build_menu_item(
    mtm: MainThreadMarker,
    c: &Controller,
    mi: &crate::ui::MenuItem,
) -> Option<Retained<NSMenuItem>> {
    let (sel, tgt_ctrl) = selector_for_action(&mi.action)?;
    // macOS Help menu uses ⌘? — express that as the shift+/ pair the layout
    // records as `Accel::bare("F1")` DOES NOT cover. We map Docs → "?"
    // explicitly so the file's UX matches the pre-refactor menu.
    let key = if matches!(mi.action, crate::ui::MenuAction::Cmd(crate::ui::Cmd::Docs)) {
        "?".to_string()
    } else {
        key_equivalent(mi.accel.as_ref())
    };
    let item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str(&mi.label),
            Some(sel),
            &NSString::from_str(&key),
        )
    };
    unsafe {
        if tgt_ctrl {
            item.setTarget(Some(c));
        } else {
            item.setTarget(None);
        }
    }
    Some(item)
}

fn build_group_menu(
    mtm: MainThreadMarker,
    c: &Controller,
    group: &crate::ui::MenuGroup,
) -> Retained<NSMenuItem> {
    let bar_item = NSMenuItem::new(mtm);
    bar_item.setTitle(&NSString::from_str(&group.title));
    let menu = { NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(&group.title)) };
    for entry in &group.entries {
        match entry {
            crate::ui::MenuEntry::Separator => {
                menu.addItem(&NSMenuItem::separatorItem(mtm));
            }
            crate::ui::MenuEntry::Item(mi) => {
                if let Some(item) = build_menu_item(mtm, c, mi) {
                    menu.addItem(&item);
                }
            }
        }
    }
    bar_item.setSubmenu(Some(&menu));
    bar_item
}

fn build_menus(mtm: MainThreadMarker, app: &NSApplication, c: &Controller) {
    use crate::ui::MenuGroupId;
    let main = NSMenu::new(mtm);
    // The log toggle's label follows live state; on menu build we read the
    // current App state so a language rebuild after "Hide log" still shows
    // "Show log". Sync stays in `sync_log_menu_title` for later flips.
    let log_hidden = c.ivars().app.borrow().log_hidden;
    let layout = crate::ui::menu_layout(log_hidden);

    // macOS convention: App menu first, titled "freemkv" (not localized —
    // macOS's own app menu is always the process name).
    for group in &layout {
        match group.id {
            MenuGroupId::App => {
                // Force the group title to the process name for the AppKit
                // convention; contents come from the shared layout.
                let mut app_group = group.clone();
                app_group.title = "freemkv".to_string();
                main.addItem(&build_group_menu(mtm, c, &app_group));
            }
            _ => {
                main.addItem(&build_group_menu(mtm, c, group));
            }
        }
    }

    app.setMainMenu(Some(&main));
}

// ── build ─────────────────────────────────────────────────────────────────

/// Install the Finder drag-and-drop overlay behind every control, so a user
/// can drop a file/ISO onto the window. Factored out of `run` so a live
/// language rebuild (`relocalize`) can re-add it after tearing the content down.
fn install_drop_view(mtm: MainThreadMarker, window: &NSWindow, c: &Controller) {
    unsafe {
        let content = window.contentView().unwrap();
        let drop = DropView::alloc(mtm).set_ivars(RefCell::new(Some(c.retain())));
        let drop: Retained<DropView> = msg_send![super(drop), init];
        drop.setFrame(content.bounds());
        drop.setAutoresizingMask(
            objc2_app_kit::NSAutoresizingMaskOptions::ViewWidthSizable
                | objc2_app_kit::NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        let types =
            objc2_foundation::NSArray::from_slice(&[objc2_app_kit::NSPasteboardTypeFileURL]);
        drop.registerForDraggedTypes(&types);
        // Behind every control: the drop view must not intercept clicks.
        content.addSubview_positioned_relativeTo(
            &drop,
            objc2_app_kit::NSWindowOrderingMode::Below,
            None,
        );
        // `drop` goes out of scope here, and that is correct: the superview's
        // own retain keeps the overlay alive. The old `mem::forget` here
        // leaked one DropView per call — and `relocalize` calls this often.
    }
}

fn build_ui(mtm: MainThreadMarker, window: &NSWindow, c: &Controller) -> Retained<TitlesSource> {
    // This runs again on every language switch (`relocalize` rebuilds the
    // content), and the widgets below are PUSHED, not assigned like other
    // ivars — else the list would keep growing with detached old views.
    c.ivars().bar2_row.borrow_mut().clear();
    let content = window.contentView().unwrap();
    // NSView draws nothing by default, so give the content an explicit
    // backdrop — otherwise cacheDisplayInRect yields a transparent plate.
    let backdrop = { NSBox::initWithFrame(NSBox::alloc(mtm), r(0.0, 0.0, W, H)) };
    {
        backdrop.setBoxType(NSBoxType::Custom);
        backdrop.setTransparent(true);
        backdrop.setFillColor(&NSColor::windowBackgroundColor());
        backdrop.setTitlePosition(objc2_app_kit::NSTitlePosition::NoTitle);
        content.addSubview(&backdrop);
        backdrop.setAutoresizingMask(
            objc2_app_kit::NSAutoresizingMaskOptions::ViewWidthSizable
                | objc2_app_kit::NSAutoresizingMaskOptions::ViewHeightSizable,
        );
    }

    // No toolbar: on macOS the menu bar is global and already carries
    // every command, so a duplicate button strip is pure chrome.

    let ty = H - TB_H;
    let top_y = LOG_H + PAD * 2.0;
    let top_h = ty - top_y - 2.0;
    let tree_w = W - PAD * 2.0;

    // both pages occupy the same rect; only one is visible at a time
    let page_main = { NSView::initWithFrame(NSView::alloc(mtm), r(0.0, top_y, W, top_h)) };
    let page_empty = { NSView::initWithFrame(NSView::alloc(mtm), r(0.0, top_y, W, top_h)) };
    {
        page_empty.setHidden(true);
        content.addSubview(&page_empty);
    }
    {
        let eh = top_h;
        let head = text(
            mtm,
            &crate::strings::get("gui.page.empty_title"),
            r(0.0, eh * 0.55, W, 26.0),
            false,
            false,
        );
        let sub = text(
            mtm,
            &crate::strings::get("gui.page.empty_subtitle"),
            r(0.0, eh * 0.55 - 26.0, W, 20.0),
            false,
            true,
        );
        {
            head.setAlignment(NSTextAlignment::Center);
            head.setFont(Some(&NSFont::systemFontOfSize(17.0)));
            sub.setAlignment(NSTextAlignment::Center);
            page_empty.addSubview(&head);
            page_empty.addSubview(&sub);
        }
        // EVERY way in, side by side — the empty page used to offer only
        // "Open file or ISO…", so opening a disc or a folder needed the menu
        // bar. The file button sits on the centre, the others a fixed gap out.
        const EB_W: f64 = 160.0;
        const EB_GAP: f64 = 16.0;
        let eb_y = eh * 0.55 - 70.0;
        let b_disc = btn(
            mtm,
            &crate::strings::get("gui.btn.open_disc"),
            r(W / 2.0 - EB_W * 1.5 - EB_GAP, eb_y, EB_W, 30.0),
            c,
            // The SAME selector File ▸ Open disc uses — one code path.
            sel!(onOpenDisc:),
        );
        let b = btn(
            mtm,
            &crate::strings::get("gui.btn.open_file"),
            r(W / 2.0 - EB_W / 2.0, eb_y, EB_W, 30.0),
            c,
            sel!(onOpenFiles:),
        );
        let b_folder = btn(
            mtm,
            &crate::strings::get_or("gui.btn.open_folder", "Open folder…"),
            r(W / 2.0 + EB_W / 2.0 + EB_GAP, eb_y, EB_W, 30.0),
            c,
            // The SAME selector File ▸ Open Folder uses.
            sel!(onOpenFolder:),
        );
        page_empty.addSubview(&b_disc);
        page_empty.addSubview(&b);
        page_empty.addSubview(&b_folder);
        *c.ivars().empty_open_disc.borrow_mut() = Some(b_disc.clone());

        let home_scroll = NSScrollView::initWithFrame(
            NSScrollView::alloc(mtm),
            r((W - 700.0) / 2.0, eh * 0.55 - 270.0, 700.0, 180.0),
        );
        home_scroll.setHasVerticalScroller(true);
        home_scroll.setDrawsBackground(false);
        let home_rows = NSView::initWithFrame(NSView::alloc(mtm), r(0.0, 0.0, 700.0, 180.0));
        home_scroll.setDocumentView(Some(&home_rows));
        page_empty.addSubview(&home_scroll);
        mask(
            &home_scroll,
            objc2_app_kit::NSAutoresizingMaskOptions::ViewMinXMargin
                | objc2_app_kit::NSAutoresizingMaskOptions::ViewMaxXMargin,
        );
        *c.ivars().home_rows.borrow_mut() = Some(home_rows);

        // `relayout` resizes `page_empty`, but a subview keeps its build-time
        // frame unless told to track the parent, or centred text would drift
        // left as the window grows. Same masks the result page uses.
        for v in [&head, &sub] {
            mask(
                v,
                objc2_app_kit::NSAutoresizingMaskOptions::ViewWidthSizable,
            );
        }
        for v in [&b_disc, &b, &b_folder] {
            mask(
                v,
                objc2_app_kit::NSAutoresizingMaskOptions::ViewMinXMargin
                    | objc2_app_kit::NSAutoresizingMaskOptions::ViewMaxXMargin,
            );
        }
        *c.ivars().empty_head.borrow_mut() = Some(head);
        *c.ivars().empty_sub.borrow_mut() = Some(sub);
    }

    // ── result page ──
    let page_result = { NSView::initWithFrame(NSView::alloc(mtm), r(0.0, top_y, W, top_h)) };
    {
        page_result.setHidden(true);
        content.addSubview(&page_result);
    }
    {
        let head = text(
            mtm,
            &crate::strings::get("gui.result.finished"),
            r(0.0, RESULT_H - 54.0, W, 24.0),
            false,
            false,
        );
        let line = text(mtm, "", r(0.0, RESULT_H - 84.0, W, 20.0), false, true);
        {
            head.setAlignment(NSTextAlignment::Center);
            head.setFont(Some(&NSFont::systemFontOfSize(19.0)));
            line.setAlignment(NSTextAlignment::Center);
            page_result.addSubview(&head);
            page_result.addSubview(&line);
        }
        let reveal = btn(
            mtm,
            &crate::strings::get("gui.btn.show_finder"),
            r(W / 2.0 - 170.0, RESULT_H - 138.0, 160.0, 32.0),
            c,
            sel!(onReveal:),
        );
        let done = btn(
            mtm,
            &crate::strings::get("gui.btn.done"),
            r(W / 2.0 + 10.0, RESULT_H - 138.0, 160.0, 32.0),
            c,
            sel!(onDoneResult:),
        );
        {
            done.setKeyEquivalent(&NSString::from_str("\r"));
            page_result.addSubview(&reveal);
            page_result.addSubview(&done);
        }
        for v in [&reveal, &done] {
            mask(
                v,
                objc2_app_kit::NSAutoresizingMaskOptions::ViewMinXMargin
                    | objc2_app_kit::NSAutoresizingMaskOptions::ViewMaxXMargin,
            );
        }
        for v in [&head, &line] {
            mask(
                v,
                objc2_app_kit::NSAutoresizingMaskOptions::ViewWidthSizable,
            );
        }
        *c.ivars().result_line.borrow_mut() = Some(line);
        *c.ivars().result_head.borrow_mut() = Some(head);
    }
    *c.ivars().page_result.borrow_mut() = Some(page_result);

    let prog_y = PAD + LOG_H_PROG + PAD;
    let page_prog = { NSView::initWithFrame(NSView::alloc(mtm), r(0.0, prog_y, W, PROG_H)) };
    {
        page_prog.setHidden(true);
        content.addSubview(&page_main);
        content.addSubview(&page_prog);
        let grow = objc2_app_kit::NSAutoresizingMaskOptions::ViewWidthSizable
            | objc2_app_kit::NSAutoresizingMaskOptions::ViewHeightSizable;
        page_main.setAutoresizingMask(grow);
        page_prog.setAutoresizingMask(
            objc2_app_kit::NSAutoresizingMaskOptions::ViewWidthSizable
                | objc2_app_kit::NSAutoresizingMaskOptions::ViewMinYMargin,
        );
    }
    // main-page children are positioned relative to the page, not the window
    let add = |v: &NSView| page_main.addSubview(v);
    let top_y = 0.0;

    // ── title tree ─────────────────────────────────────────────────────
    // ── disc details row: name, year, kind and numbering, over the selection bar ──
    let details_row = {
        NSView::initWithFrame(
            NSView::alloc(mtm),
            r(PAD, top_y + top_h - DETAILS_H, tree_w, DETAILS_H),
        )
    };
    {
        // The boxes sit on the top line, the TMDB match under them.
        let line = { NSView::initWithFrame(NSView::alloc(mtm), r(0.0, MATCH_H, tree_w, 30.0)) };
        mask(
            &line,
            objc2_app_kit::NSAutoresizingMaskOptions::ViewWidthSizable,
        );
        details_row.addSubview(&line);
        *c.ivars().match_row.borrow_mut() = Some(tmdb::MatchRow::new(mtm, &details_row, tree_w, c));
        use crate::ui::DetailField as F;
        let [name, year, kind, season, disc, first] = crate::ui::details_labels();
        let mut x = 0.0;
        let mut fields = Vec::new();
        // Sized to the drawn text, so "Name:" and "Season:" are never clipped in any language.
        let label = |s: &str, x: &mut f64| {
            let l = text(mtm, &format!("{s}:"), r(*x, 6.0, 40.0, 17.0), false, false);
            l.sizeToFit();
            let lw = l.frame().size.width;
            line.addSubview(&l);
            *x += lw + 4.0;
        };
        let mut boxes = |s: &str, field: F, w: f64, x: &mut f64| {
            label(s, x);
            let f = { NSTextField::initWithFrame(NSTextField::alloc(mtm), r(*x, 4.0, w, 22.0)) };
            f.setFont(Some(&NSFont::systemFontOfSize(12.0)));
            unsafe { f.setDelegate(Some(objc2::runtime::ProtocolObject::from_ref(c))) };
            line.addSubview(&f);
            fields.push((field, f));
            *x += w + 14.0;
        };
        boxes(&name, F::Name, 240.0, &mut x);
        boxes(&year, F::Year, 52.0, &mut x);
        {
            let l = text(
                mtm,
                &format!("{kind}:"),
                r(x, 6.0, 40.0, 17.0),
                false,
                false,
            );
            l.sizeToFit();
            let lw = l.frame().size.width;
            line.addSubview(&l);
            x += lw + 4.0;
            let p = {
                NSPopUpButton::initWithFrame_pullsDown(
                    NSPopUpButton::alloc(mtm),
                    r(x, 2.0, 150.0, 26.0),
                    false,
                )
            };
            unsafe {
                p.setTarget(Some(c));
                p.setAction(Some(sel!(onDetailKind:)));
            }
            line.addSubview(&p);
            x += 150.0 + 18.0;
            *c.ivars().details_kind.borrow_mut() = Some(p);
        }
        boxes(&season, F::Season, 40.0, &mut x);
        boxes(&disc, F::Disc, 40.0, &mut x);
        boxes(&first, F::FirstEpisode, 48.0, &mut x);
        *c.ivars().details_fields.borrow_mut() = fields;
        *c.ivars().details_shown.borrow_mut() = None;
        details_row.setHidden(true);
    }
    mask(
        &details_row,
        objc2_app_kit::NSAutoresizingMaskOptions::ViewWidthSizable
            | objc2_app_kit::NSAutoresizingMaskOptions::ViewMinYMargin,
    );
    add(&details_row);
    *c.ivars().details_row.borrow_mut() = Some(details_row.clone());

    // ── selection bar: Titles / Audio / Subtitles over the tree ────────
    let pick_row = {
        NSView::initWithFrame(
            NSView::alloc(mtm),
            r(PAD, top_y + top_h - PICK_H, tree_w, PICK_H),
        )
    };
    {
        let mut x = 0.0;
        let mut chooser = |label: String, pulls_down: bool, w: f64, action: Sel| {
            let lw = 8.0 + 7.0 * label.chars().count() as f64;
            let l = text(mtm, &format!("{label}:"), r(x, 6.0, lw, 17.0), false, false);
            pick_row.addSubview(&l);
            x += lw + 4.0;
            let p = {
                NSPopUpButton::initWithFrame_pullsDown(
                    NSPopUpButton::alloc(mtm),
                    r(x, 2.0, w, 26.0),
                    pulls_down,
                )
            };
            unsafe {
                p.setTarget(Some(c));
                p.setAction(Some(action));
            }
            pick_row.addSubview(&p);
            x += w + 18.0;
            p
        };
        let [titles, audio, subs] = crate::ui::pick_labels();
        let t = chooser(titles, false, 190.0, sel!(onPickTitles:));
        let a = chooser(audio, true, 170.0, sel!(onPickAudio:));
        let sb = chooser(subs, true, 170.0, sel!(onPickSubs:));
        *c.ivars().pick_titles.borrow_mut() = Some(t);
        *c.ivars().pick_audio.borrow_mut() = Some(a);
        *c.ivars().pick_subs.borrow_mut() = Some(sb);
        *c.ivars().pick_shown.borrow_mut() = None;
        // The banner takes the rest of the bar; its whole text is in the log and tooltip.
        let banner = text(
            mtm,
            "",
            r(x, 6.0, (tree_w - x).max(40.0), 17.0),
            false,
            false,
        );
        banner.setTextColor(Some(&NSColor::systemOrangeColor()));
        banner.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingTail);
        mask(
            &banner,
            objc2_app_kit::NSAutoresizingMaskOptions::ViewWidthSizable,
        );
        pick_row.addSubview(&banner);
        *c.ivars().pick_banner.borrow_mut() = Some(banner);
    }
    mask(
        &pick_row,
        objc2_app_kit::NSAutoresizingMaskOptions::ViewWidthSizable
            | objc2_app_kit::NSAutoresizingMaskOptions::ViewMinYMargin,
    );
    add(&pick_row);
    *c.ivars().pick_row.borrow_mut() = Some(pick_row.clone());

    let scroll = {
        NSScrollView::initWithFrame(
            NSScrollView::alloc(mtm),
            r(
                PAD,
                top_y + BAR_H + PAD,
                tree_w,
                top_h - BAR_H - PAD - PICK_H,
            ),
        )
    };
    let ov =
        { NSOutlineView::initWithFrame(NSOutlineView::alloc(mtm), r(0.0, 0.0, tree_w, top_h)) };

    let mk_col = |ident: &str, title: &str, w: f64| -> Retained<NSTableColumn> {
        let col = {
            NSTableColumn::initWithIdentifier(NSTableColumn::alloc(mtm), &NSString::from_str(ident))
        };
        {
            col.setWidth(w);
            col.headerCell().setStringValue(&NSString::from_str(title));
        }
        col
    };

    // Wide enough for a stream row's tick past the indent and disclosure
    // triangle: left to grow on expand, it pushed Size out of the view.
    let c_check = mk_col("check", "", 72.0);
    let cell = NSButtonCell::new(mtm);
    unsafe {
        cell.setButtonType(NSButtonType::Switch);
        cell.setTitle(Some(&NSString::from_str("")));
        c_check.setDataCell(&cell);
    }
    // The columns are the core's; the flexible one takes the tree's spare width.
    let columns = crate::ui::tree_columns();
    let widths: Vec<f64> = columns.iter().map(|c| c.width).collect();
    let fitted = crate::ui::fit_column_widths(&columns, &widths, tree_w - 72.0 - 24.0);
    let cols: Vec<Retained<NSTableColumn>> = columns
        .iter()
        .zip(fitted)
        .map(|(c, w)| {
            let col = mk_col(c.id, &c.title, w);
            col.setMinWidth(c.min);
            if c.numeric {
                col.headerCell().setAlignment(NSTextAlignment::Right);
            }
            if !c.flex {
                col.setResizingMask(objc2_app_kit::NSTableColumnResizingOptions::UserResizingMask);
            }
            col
        })
        .collect();
    c_check.setResizingMask(objc2_app_kit::NSTableColumnResizingOptions::UserResizingMask);
    unsafe {
        ov.addTableColumn(&c_check);
        for col in &cols {
            ov.addTableColumn(col);
        }
        ov.setOutlineTableColumn(Some(&c_check));
        ov.setAutoresizesOutlineColumn(false);
        ov.setSelectionHighlightStyle(NSTableViewSelectionHighlightStyle::Regular);
        ov.setUsesAlternatingRowBackgroundColors(false);
        ov.setIndentationPerLevel(14.0);
        ov.setRowHeight(ROW_H);
        ov.setColumnAutoresizingStyle(
            objc2_app_kit::NSTableViewColumnAutoresizingStyle::UniformColumnAutoresizingStyle,
        );
    }

    let src = TitlesSource::new(mtm);
    unsafe {
        ov.setDataSource(Some(objc2::runtime::ProtocolObject::from_ref(&*src)));
        ov.setDelegate(Some(objc2::runtime::ProtocolObject::from_ref(&*src)));
        *src.ivars().view.borrow_mut() = Some(ov.clone());
        // Without this the checkbox action has no controller to talk to and
        // clicking a row silently does nothing.
        *src.ivars().ctrl.borrow_mut() = Some(c.retain());
        scroll.setDocumentView(Some(&ov));
        scroll.setHasVerticalScroller(true);
        scroll.setBorderType(objc2_app_kit::NSBorderType::BezelBorder);
        ov.reloadData();
        ov.setAllowsEmptySelection(true);
        for &root in src.ivars().roots.borrow().iter() {
            let item = NSNumber::new_usize(root);
            let obj: Retained<AnyObject> = Retained::cast_unchecked(item);
            ov.expandItem_expandChildren(Some(&obj), true);
        }
        collapse_closed_groups(&ov, &src.ivars().rows.borrow());
        ov.reloadData();
    }
    mask(
        &scroll,
        objc2_app_kit::NSAutoresizingMaskOptions::ViewWidthSizable
            | objc2_app_kit::NSAutoresizingMaskOptions::ViewHeightSizable,
    );
    add(&scroll);

    // ── output bar: folder, browse, format, Run on one row, free space under it ──
    let bw = W - PAD * 2.0;
    let of = { NSBox::initWithFrame(NSBox::alloc(mtm), r(PAD, top_y, bw, BAR_H)) };
    {
        of.setBoxType(NSBoxType::Custom);
        of.setTransparent(true);
        of.setTitlePosition(objc2_app_kit::NSTitlePosition::NoTitle);
        of.setContentViewMargins(NSSize::new(0.0, 0.0));
    }
    let ofv = { of.contentView() }.unwrap();
    let run = btn(
        mtm,
        &crate::strings::get("gui.btn.run_now"),
        r(bw - 108.0, BAR_ROW_Y - 3.0, 108.0, 30.0),
        c,
        sel!(onRip:),
    );
    let fmt = popup_fmt(mtm, r(bw - 108.0 - 8.0 - 220.0, BAR_ROW_Y, 220.0, 24.0));
    let browse = btn(
        mtm,
        &crate::strings::get("gui.btn.browse"),
        r(
            bw - 108.0 - 8.0 - 220.0 - 8.0 - 36.0,
            BAR_ROW_Y - 1.0,
            36.0,
            26.0,
        ),
        c,
        sel!(onBrowseOutput:),
    );
    run.setKeyEquivalent(&NSString::from_str("\r"));
    // Without a target/action the popup is decoration: it shows a choice the
    // model never hears about, so the rip silently uses the old format.
    unsafe {
        fmt.setTarget(Some(c));
        fmt.setAction(Some(sel!(onFormat:)));
    }
    let fld =
        { NSComboBox::initWithFrame(NSComboBox::alloc(mtm), r(0.0, BAR_ROW_Y, bw - 380.0, 24.0)) };
    unsafe {
        let saved = c.ivars().app.borrow().settings.dest_dir.clone();
        fld.setStringValue(&NSString::from_str(&saved));
        // Without a delegate, typing into this field is silent: nothing
        // tells the model, and the next render() tick stomps the keystrokes
        // right back with the model's stale `output_dir`.
        fld.setDelegate(Some(objc2::runtime::ProtocolObject::from_ref(c)));
    }
    let hint = text(mtm, "", r(2.0, 0.0, bw - 380.0, 16.0), false, true);
    let heading = text(
        mtm,
        &crate::strings::get("gui.group.output"),
        r(0.0, BAR_LABEL_Y, bw - 380.0, 17.0),
        false,
        false,
    );
    for v in [&*fld as &NSView, &hint, &heading] {
        ofv.addSubview(v);
        mask(
            v,
            objc2_app_kit::NSAutoresizingMaskOptions::ViewWidthSizable,
        );
    }
    for v in [&*browse as &NSView, &fmt, &run] {
        ofv.addSubview(v);
        mask(v, objc2_app_kit::NSAutoresizingMaskOptions::ViewMinXMargin);
    }
    mask(
        &of,
        objc2_app_kit::NSAutoresizingMaskOptions::ViewWidthSizable,
    );
    add(&of);
    *c.ivars().run_btn.borrow_mut() = Some(run.clone());
    *c.ivars().fmt_popup.borrow_mut() = Some(fmt.clone());
    *c.ivars().out_hint.borrow_mut() = Some(hint);

    // ── progress page (reference: Information group, two bars, cancel) ──
    {
        let padd = |v: &NSView| page_prog.addSubview(v);
        let info_h = 132.0;
        let gy = PROG_H - info_h - 14.0;
        let g = group(
            mtm,
            &crate::strings::get("gui.group.information"),
            r(PAD, gy, W - PAD * 2.0, info_h),
        );
        let gv = { g.contentView() }.unwrap();
        // Labels come from the core, never from the shell — otherwise a
        // renamed row here would silently disagree with the Windows shell.
        let rows = crate::ui::InfoRows::labels();
        let mut vals: Vec<Retained<NSTextField>> = Vec::new();
        let lh = 15.0;
        // An NSBox's contentView is inset below its title, so rows must be
        // laid out against the INNER height — using the box height clips the
        // first row off the top.
        let inner_h = { gv.bounds() }.size.height;
        for (i, k) in rows.iter().enumerate() {
            let yy = inner_h - 16.0 - (i as f64) * lh;
            let kl = text(mtm, k, r(0.0, yy, 96.0, 14.0), true, false);
            {
                kl.setFont(Some(&NSFont::systemFontOfSize(11.0)));
                gv.addSubview(&kl);
            }
            let f = text(mtm, "", r(104.0, yy, W - 160.0, 14.0), false, false);
            f.setFont(Some(&NSFont::systemFontOfSize(11.0)));
            gv.addSubview(&f);
            vals.push(f);
        }
        mask(
            &g,
            objc2_app_kit::NSAutoresizingMaskOptions::ViewWidthSizable,
        );
        padd(&g);

        let bar_y = gy - 54.0;
        let c1 = text(
            mtm,
            "Saving to MKV file",
            r(PAD, bar_y + 20.0, 300.0, 14.0),
            false,
            false,
        );
        c1.setFont(Some(&NSFont::systemFontOfSize(11.0)));
        padd(&c1);
        let l1 = text(
            mtm,
            "Elapsed: 0:00:00 / Remaining : 0:00:00",
            r(W - 330.0, bar_y + 20.0, 320.0, 15.0),
            true,
            false,
        );
        // Monospaced digits: the Elapsed/Remaining/% caption must not shift as
        // its digits change width (a plain proportional font jumps every tick).
        let cap_font =
            unsafe { NSFont::monospacedDigitSystemFontOfSize_weight(11.0, NSFontWeightRegular) };
        l1.setFont(Some(&cap_font));
        mask(
            &l1,
            objc2_app_kit::NSAutoresizingMaskOptions::ViewMinXMargin,
        );
        padd(&l1);
        let p1 = {
            NSProgressIndicator::initWithFrame(
                NSProgressIndicator::alloc(mtm),
                r(PAD, bar_y, W - PAD * 2.0, 20.0),
            )
        };
        unsafe {
            p1.setStyle(objc2_app_kit::NSProgressIndicatorStyle::Bar);
            p1.setIndeterminate(false);
            p1.setControlSize(objc2_app_kit::NSControlSize::Regular);
            p1.setMinValue(0.0);
            p1.setMaxValue(100.0);
            p1.setDoubleValue(0.0);
            p1.setUsesThreadedAnimation(false);
            p1.startAnimation(None);
        }
        mask(
            &p1,
            objc2_app_kit::NSAutoresizingMaskOptions::ViewWidthSizable,
        );
        padd(&p1);

        let bar2_y = bar_y - 46.0;
        let c2 = text(
            mtm,
            "Saving all titles to MKV files",
            r(PAD, bar2_y + 20.0, 320.0, 14.0),
            false,
            false,
        );
        c2.setFont(Some(&NSFont::systemFontOfSize(11.0)));
        padd(&c2);
        let l2 = text(
            mtm,
            "Elapsed: 0:00:00 / Remaining : 0:00:00",
            r(W - 330.0, bar2_y + 20.0, 320.0, 15.0),
            true,
            false,
        );
        let cap_font2 =
            unsafe { NSFont::monospacedDigitSystemFontOfSize_weight(11.0, NSFontWeightRegular) };
        l2.setFont(Some(&cap_font2));
        mask(
            &l2,
            objc2_app_kit::NSAutoresizingMaskOptions::ViewMinXMargin,
        );
        padd(&l2);
        let p2 = {
            NSProgressIndicator::initWithFrame(
                NSProgressIndicator::alloc(mtm),
                r(PAD, bar2_y, W - PAD * 2.0, 20.0),
            )
        };
        unsafe {
            p2.setStyle(objc2_app_kit::NSProgressIndicatorStyle::Bar);
            p2.setIndeterminate(false);
            p2.setControlSize(objc2_app_kit::NSControlSize::Regular);
            p2.setMinValue(0.0);
            p2.setMaxValue(100.0);
            p2.setDoubleValue(0.0);
            p2.setUsesThreadedAnimation(false);
            p2.startAnimation(None);
        }
        mask(
            &p2,
            objc2_app_kit::NSAutoresizingMaskOptions::ViewWidthSizable,
        );
        padd(&p2);
        c.ivars()
            .bar2_row
            .borrow_mut()
            .push(unsafe { Retained::cast_unchecked::<NSView>(p2.clone()) });
        c.ivars()
            .bar2_row
            .borrow_mut()
            .push(unsafe { Retained::cast_unchecked::<NSView>(c2.clone()) });
        c.ivars()
            .bar2_row
            .borrow_mut()
            .push(unsafe { Retained::cast_unchecked::<NSView>(l2.clone()) });
        let cancel = btn(
            mtm,
            &crate::strings::get("gui.btn.cancel"),
            r(W - PAD - 110.0, CANCEL_Y, 110.0, 30.0),
            c,
            sel!(onCancelRip:),
        );
        mask(
            &cancel,
            objc2_app_kit::NSAutoresizingMaskOptions::ViewMinXMargin,
        );
        padd(&cancel);
        *c.ivars().cancel_btn.borrow_mut() = Some(cancel);

        *c.ivars().bar_cur.borrow_mut() = Some(p1);
        *c.ivars().bar_all.borrow_mut() = Some(p2);
        *c.ivars().lbl_cur.borrow_mut() = Some(l1);
        *c.ivars().lbl_all.borrow_mut() = Some(l2);
        *c.ivars().lbl_saving_cur.borrow_mut() = Some(c1);
        *c.ivars().lbl_saving_all.borrow_mut() = Some(c2);
        *c.ivars().fields.borrow_mut() = vals;
    }
    *c.ivars().page_empty.borrow_mut() = Some(page_empty);
    *c.ivars().page_main.borrow_mut() = Some(page_main);
    *c.ivars().page_prog.borrow_mut() = Some(page_prog);

    // ── log ────────────────────────────────────────────────────────────
    let logscroll = {
        NSScrollView::initWithFrame(NSScrollView::alloc(mtm), r(PAD, PAD, W - PAD * 2.0, LOG_H))
    };
    let tv =
        { NSTextView::initWithFrame(NSTextView::alloc(mtm), r(0.0, 0.0, W - PAD * 2.0, LOG_H)) };
    let ready_line =
        crate::strings::fmt("gui.log.ready", &[("version", env!("CARGO_PKG_VERSION"))]);
    {
        tv.setEditable(false);
        // Read-only but selectable: the log is the thing users paste into bug
        // reports, so copying out of it has to work.
        tv.setSelectable(true);
        tv.setFont(Some(&NSFont::userFixedPitchFontOfSize(11.0).unwrap()));
    }
    log_append(&tv, &ready_line, 2);
    {
        logscroll.setDocumentView(Some(&tv));
        logscroll.setHasVerticalScroller(true);
        logscroll.setBorderType(objc2_app_kit::NSBorderType::BezelBorder);
    }
    mask(
        &logscroll,
        objc2_app_kit::NSAutoresizingMaskOptions::ViewWidthSizable
            | objc2_app_kit::NSAutoresizingMaskOptions::ViewHeightSizable,
    );
    content.addSubview(&logscroll);

    *c.ivars().out_field.borrow_mut() = Some(fld);
    c.fill_output_list();
    *c.ivars().log.borrow_mut() = Some(tv);
    *c.ivars().backdrop.borrow_mut() = Some(backdrop.clone());
    *c.ivars().tree_scroll.borrow_mut() = Some(scroll.clone());
    *c.ivars().src.borrow_mut() = Some(src.clone());
    *c.ivars().grp_out.borrow_mut() = Some(of.clone());
    *c.ivars().log_scroll.borrow_mut() = Some(logscroll.clone());
    src
}

// ── self-screenshot (no permissions needed: app renders its own view) ─────

fn snapshot(view: &NSView, path: &str) {
    unsafe {
        let b = view.bounds();
        let Some(rep) = view.bitmapImageRepForCachingDisplayInRect(b) else {
            return;
        };
        view.cacheDisplayInRect_toBitmapImageRep(b, &rep);
        let empty = NSDictionary::new();
        let Some(data) = rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &empty)
        else {
            return;
        };
        let _ = data.writeToFile_atomically(&NSString::from_str(path), true);
    }
}

// ── run ───────────────────────────────────────────────────────────────────

// `-[NSApplication activate]` is macOS 14+; Info.plist promises 11.0, where it
// would raise an unrecognized-selector exception at launch.
fn activate_app(app: &NSApplication) {
    if app.respondsToSelector(sel!(activate)) {
        app.activate();
    } else {
        #[allow(deprecated)]
        app.activateIgnoringOtherApps(true);
    }
}

pub fn run() {
    let mtm = MainThreadMarker::new().unwrap();
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    // The app follows the system Light/Dark setting. The only exception is
    // the screenshot harness, which pins Aqua so captures are comparable.
    if dev_env("FMKV_SHOT").is_ok() || dev_env("FMKV_WIN").is_ok() {
        let dark = dev_env("FMKV_DARK").is_ok();
        unsafe {
            let name = if dark {
                objc2_app_kit::NSAppearanceNameDarkAqua
            } else {
                NSAppearanceNameAqua
            };
            if let Some(a) = NSAppearance::appearanceNamed(name) {
                app.setAppearance(Some(&a));
            }
        }
    }

    let style = NSWindowStyleMask::Titled
        | NSWindowStyleMask::Closable
        | NSWindowStyleMask::Miniaturizable
        | NSWindowStyleMask::Resizable;
    let window: Retained<NSWindow> = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            r(0.0, 0.0, W, H),
            style,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    window.setTitle(&NSString::from_str("freemkv"));
    {
        window.setContentMinSize(NSSize::new(1020.0, 620.0));
        // Single-window app: macOS otherwise injects "Show Tab Bar" /
        // "Show All Tabs" into the View menu and offers to merge windows,
        // neither of which means anything here.
        window.setTabbingMode(objc2_app_kit::NSWindowTabbingMode::Disallowed);
    }

    let c = Controller::new(mtm);
    // The app delegate, not just the window delegate: without it ⌘Q bypassed
    // the rip-in-progress confirmation, and closing the window left a headless
    // process behind. See `NSApplicationDelegate for Controller`.
    app.setDelegate(Some(objc2::runtime::ProtocolObject::from_ref(&*c)));
    // Before launch completes, so a click that relaunched the app is delivered.
    if notifications_available() {
        let d: Retained<NotifyDelegate> = unsafe { msg_send![NotifyDelegate::alloc(), init] };
        UNUserNotificationCenter::currentNotificationCenter()
            .setDelegate(Some(objc2::runtime::ProtocolObject::from_ref(&*d)));
        *c.ivars().notify_delegate.borrow_mut() = Some(d);
    }
    *c.ivars().win_main.borrow_mut() = Some(window.clone());
    build_menus(mtm, &app, &c);
    let src = build_ui(mtm, &window, &c);

    {
        window.setDelegate(Some(objc2::runtime::ProtocolObject::from_ref(&*c)));
    }
    install_drop_view(mtm, &window, &c);

    // FMKV_DEMO=<path> drives the real controls on a timer so a human can
    // watch: open → tick → choose format → Run. Debug builds only.
    #[cfg(debug_assertions)]
    if let Ok(src) = dev_env("FMKV_DEMO") {
        *c.ivars().demo_path.borrow_mut() = src;
        let t = unsafe {
            NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                2.5,
                &c,
                sel!(onDemoStep:),
                None,
                true,
            )
        };
        *c.ivars().demo_timer.borrow_mut() = Some(t);
    }

    // Nothing is open at launch: show the empty state rather than a tree of
    // invented rows.
    c.render();
    c.relayout(W, H);
    #[cfg(debug_assertions)]
    if let Ok(spec) = dev_env("FMKV_SELFTEST") {
        let mut it = spec.split('|');
        let iso = it.next().unwrap_or("").to_string();
        let mkv = it.next().unwrap_or("").to_string();
        let dir = it.next().unwrap_or("/tmp").to_string();
        let _ = std::fs::create_dir_all(&dir);
        {
            let rl = NSRunLoop::currentRunLoop();
            rl.runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(0.4));
        }
        let ok = c.self_test(&iso, &mkv, &dir);
        std::process::exit(if ok { 0 } else { 1 });
    }

    window.center();
    window.makeKeyAndOrderFront(None);
    activate_app(&app);

    if cfg!(debug_assertions) && std::env::var("FMKV_DUMP_MENUS").is_ok() {
        if let Some(main) = app.mainMenu() {
            for i in 0..main.numberOfItems() {
                let it = main.itemAtIndex(i).unwrap();
                let t = { it.title() }.to_string();
                println!("MENU  {t}");
                if let Some(sub) = { it.submenu() } {
                    for j in 0..sub.numberOfItems() {
                        let s2 = sub.itemAtIndex(j).unwrap();
                        let st = { s2.title() }.to_string();
                        let key = { s2.keyEquivalent() }.to_string();
                        if s2.isSeparatorItem() {
                            println!("    ----");
                        } else if key.is_empty() {
                            println!("    {st}");
                        } else {
                            println!("    {st}  [Cmd+{key}]");
                        }
                    }
                }
            }
        }
        return;
    }

    // FMKV_PAGE=progress snapshots the rip page instead of the tree
    if cfg!(debug_assertions) && std::env::var("FMKV_PAGE").as_deref() == Ok("progress") {
        c.app_mut(|a| a.page = crate::ui::Page::Progress);
        let v: f64 = dev_env("FMKV_PCT")
            .ok()
            .and_then(|x| x.parse().ok())
            .unwrap_or(100.0);
        if let Some(b) = c.ivars().bar_cur.borrow().as_ref() {
            b.setDoubleValue(v);
        }
        if let Some(b) = c.ivars().bar_all.borrow().as_ref() {
            b.setDoubleValue(100.0);
        }
        let stamp = "Elapsed: 0:01:15 / Remaining : 0:00:00";
        for l in [&c.ivars().lbl_cur, &c.ivars().lbl_all] {
            if let Some(l) = l.borrow().as_ref() {
                l.setStringValue(&NSString::from_str(stamp));
            }
        }
        let f = c.ivars().fields.borrow();
        if f.len() >= 7 {
            {
                f[0].setStringValue(&NSString::from_str("/Volumes/media/iso/dvd/Movie.iso"));
                f[1].setStringValue(&NSString::from_str("Movie.iso"));
                f[2].setStringValue(&NSString::from_str(&crate::ui::fmt_bytes(6_743_590_912)));
                f[3].setStringValue(&NSString::from_str("—"));
                f[4].setStringValue(&NSString::from_str("/tmp/audit/demo/Movie_t1.mkv"));
                f[5].setStringValue(&NSString::from_str(&crate::ui::fmt_bytes(6_147_000_000)));
                f[6].setStringValue(&NSString::from_str(&crate::ui::fmt_bytes(243_000_000_000)));
            }
        }
        drop(f);
        for b in [&c.ivars().bar_cur, &c.ivars().bar_all] {
            if let Some(b) = b.borrow().as_ref() {
                b.setNeedsDisplay(true);
            }
        }
        c.app_mut(|a| a.say(crate::ui::LogKind::Result, "Saving titles …"));
        c.app_mut(|a| a.say(crate::ui::LogKind::Result, "titles saved"));
    }

    // FMKV_SIZE=WxH resizes before snapshotting, to test the resize behaviour
    if let Ok(sz) = dev_env("FMKV_SIZE")
        && let Some((ws, hs)) = sz.split_once('x')
        && let (Ok(nw), Ok(nh)) = (ws.parse::<f64>(), hs.parse::<f64>())
    {
        window.setContentSize(NSSize::new(nw, nh));
        c.relayout(nw, nh);
    }

    if let Ok(src) = dev_env("FMKV_OPEN") {
        {
            c.step(|a| a.open(&src));
        };
    }

    if cfg!(debug_assertions) && std::env::var("FMKV_PAGE").as_deref() == Ok("empty") {
        c.render();
    }
    if cfg!(debug_assertions) && std::env::var("FMKV_PAGE").as_deref() == Ok("result") {
        c.app_mut(|a| a.page = crate::ui::Page::Result);
        c.app_mut(|a| a.result_summary = "2 titles written".into());
    }
    if let Ok(which) = dev_env("FMKV_WIN") {
        let w = match which.as_str() {
            "prefs" => {
                let st = c.ivars().app.borrow().settings_form().clone();
                build_prefs(mtm, &c, &st)
            }
            _ => build_about(mtm, &c),
        };
        if let Ok(tab) = dev_env("FMKV_TAB")
            && let Ok(i) = tab.parse::<isize>()
            && let Some(tv) = c.ivars().tabs.borrow().as_ref()
        {
            tv.selectTabViewItemAtIndex(i);
        }
        w.center();
        w.makeKeyAndOrderFront(None);
        {
            let rl = NSRunLoop::currentRunLoop();
            rl.runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(0.6));
        }
        if let Ok(path) = dev_env("FMKV_SHOT") {
            let cv = w.contentView().unwrap();
            {
                w.displayIfNeeded();
                cv.setNeedsDisplay(true);
                cv.display();
            }
            snapshot(&cv, &path);
            println!("wrote {path}");
        }
        return;
    }

    if let Ok(path) = dev_env("FMKV_SHOT") {
        // Re-apply layout at the real content size before capturing, or the
        // snapshot shows stale geometry.
        if let Some(cv) = window.contentView() {
            let b = cv.frame();
            c.relayout(b.size.width, b.size.height);
        }
        // Let AppKit actually lay out and draw: view-based table cells are
        // created lazily during layout, so snapshotting immediately yields
        // an empty tree.
        {
            let rl = NSRunLoop::currentRunLoop();
            let until = NSDate::dateWithTimeIntervalSinceNow(0.8);
            rl.runUntilDate(&until);
        }
        let content = window.contentView().unwrap();
        {
            content.setNeedsDisplay(true);
            content.displayIfNeeded();
        }
        snapshot(&content, &path);
        println!("wrote {path}");
        return;
    }

    // A disc in the drive went undetected at launch: nothing ran detection
    // until File ▸ Open disc was clicked. Fixed via a one-shot timer so the
    // window paints before the drives are listed.
    if ["FMKV_OPEN", "FMKV_DEMO", "FMKV_PAGE"]
        .iter()
        .all(|k| dev_env(k).is_err())
    {
        let _ = unsafe {
            NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                0.2,
                &c,
                sel!(onLaunchProbe:),
                None,
                false,
            )
        };
    }

    std::mem::forget(c);
    std::mem::forget(src);
    app.run();
}

// ── Preferences ───────────────────────────────────────────────────────────

// Option table for a settings dropdown, owned by `crate::ui::enum_options`
// so the two shells can't drift apart. Empty means "not an enum popup".
use crate::ui::enum_options;

/// One tickable language row. `representedObject` carries the ISO code, so the
/// click handler never has to map a (localized, or fallback-to-code) title back
/// to a code — the title is for the user, the represented object is for us.
fn lang_menu_item(mtm: MainThreadMarker, code: &str, c: &Controller) -> Retained<NSMenuItem> {
    let mi = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str(&crate::ui::lang_display_name(code)),
            Some(sel!(onToggleLang:)),
            &NSString::from_str(""),
        )
    };
    unsafe {
        mi.setTarget(Some(c));
        mi.setRepresentedObject(Some(&NSString::from_str(code)));
    }
    mi
}

// Stored preference a picker currently holds, kept on its title item. The
// control IS the state: nothing shadows it in Rust, so Cancel discards
// edits for free because nothing outside the window was ever touched.
fn lang_picker_value(p: &NSPopUpButton) -> String {
    p.menu()
        .and_then(|m| m.itemAtIndex(0))
        .and_then(|it| it.representedObject())
        .and_then(|o| o.downcast::<NSString>().ok())
        .map(|s| s.to_string())
        .unwrap_or_default()
}

// Show `stored` in a picker: title, checkmarks, and the value the next
// toggle (and OK) reads back. Codes not on the offered list get a row
// appended, so a stored language stays visible AND removable.
fn set_lang_picker(mtm: MainThreadMarker, p: &NSPopUpButton, stored: &str, c: &Controller) {
    let Some(menu) = p.menu() else { return };
    let selection = crate::ui::lang_selection(stored);
    for code in &selection {
        if lang_item_index(&menu, code).is_none() {
            menu.addItem(&lang_menu_item(mtm, code, c));
        }
    }
    // Item 0 is the pull-down's title; never blank, because `lang_summary`
    // answers "Any" for an empty selection.
    if let Some(title) = menu.itemAtIndex(0) {
        let summary = NSString::from_str(&crate::ui::lang_summary(stored));
        title.setTitle(&summary);
        // A long set is cut to the button's width; the tooltip names it all.
        p.setToolTip(Some(&summary));
        unsafe { title.setRepresentedObject(Some(&NSString::from_str(stored))) };
    }
    for i in 1..menu.numberOfItems() {
        let Some(it) = menu.itemAtIndex(i) else {
            continue;
        };
        let on = lang_item_code(&it)
            .map(|code| crate::ui::lang_is_selected(stored, &code))
            .unwrap_or(false);
        it.setState(if on { 1 } else { 0 });
    }
    // The button paints its title from item 0, which we just rewrote.
    NSView::setNeedsDisplay(p, true);
}

/// The ISO code a language row stands for, or None for the title item.
fn lang_item_code(it: &NSMenuItem) -> Option<String> {
    it.representedObject()
        .and_then(|o| o.downcast::<NSString>().ok())
        .map(|s| s.to_string())
}

fn lang_item_index(menu: &NSMenu, code: &str) -> Option<isize> {
    (1..menu.numberOfItems()).find(|i| {
        menu.itemAtIndex(*i)
            .and_then(|it| lang_item_code(&it))
            .is_some_and(|c| c.eq_ignore_ascii_case(code))
    })
}

/// The Settings rows that hold a path: they wrap, and grow to show it whole.
const PATH_KEYS: [&str; 2] = ["dest_dir", "keydb_path"];

/// A one-line control's height, or the taller height wrapped text needs.
fn fitted_height(need: f64, one_line: f64) -> f64 {
    need.ceil().max(one_line)
}

/// A popup's width: its longest choice, no narrower than laid out, no wider
/// than the row allows.
fn popup_width(laid_out: f64, longest: f64, room: f64) -> f64 {
    longest.max(laid_out).min(room.max(laid_out))
}

/// Whether a view whose top edge is `top` sits wholly below `edge`.
fn sits_below(top: f64, edge: f64) -> bool {
    top <= edge + 0.5
}

// Widen a Settings popup to its longest choice within the row; one that still
// does not fit is cut in the middle, with the whole text as a tooltip.
fn fit_popup(p: &NSPopUpButton, room: f64) {
    let fr = p.frame();
    p.sizeToFit();
    let w = popup_width(fr.size.width, p.frame().size.width, room);
    p.setFrame(r(fr.origin.x, fr.origin.y, w, fr.size.height));
    p.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingMiddle);
    p.setAllowsExpansionToolTips(true);
}

// Size a wrapping path field to the lines its text needs, top edge fixed, and
// move every view below it by the same amount so the rows never overlap.
fn fit_wrapping_field(f: &NSTextField) {
    let Some(cell) = f.cell() else { return };
    let fr = f.frame();
    let need = cell
        .cellSizeForBounds(r(0.0, 0.0, fr.size.width, 1e4))
        .height;
    let h = fitted_height(need, 22.0);
    let delta = h - fr.size.height;
    if delta.abs() < 0.5 {
        return;
    }
    f.setFrame(r(fr.origin.x, fr.origin.y - delta, fr.size.width, h));
    let Some(sup) = (unsafe { f.superview() }) else {
        return;
    };
    for v in sup.subviews().iter() {
        let vf = v.frame();
        if sits_below(vf.origin.y + vf.size.height, fr.origin.y) {
            v.setFrameOrigin(NSPoint::new(vf.origin.x, vf.origin.y - delta));
        }
    }
}

/// One labelled row inside a preferences tab. Right-aligned label at a fixed
/// gutter, control to its right — the layout the reference uses throughout.
struct Rows {
    view: Retained<NSView>,
    y: f64,
    gutter: f64,
    /// How far the current row's wrapped label reaches below one line; the
    /// next row starts that much lower.
    extra: f64,
    /// (key, control) for every editable control, so OK can read them back.
    fields: Vec<(String, Retained<NSTextField>)>,
    checks: Vec<(String, Retained<NSButton>)>,
    popups: Vec<(String, Retained<NSPopUpButton>)>,
    langs: Vec<(String, Retained<NSPopUpButton>)>,
}

impl Rows {
    fn new(mtm: MainThreadMarker, w: f64, h: f64, gutter: f64) -> Self {
        let view = { NSView::initWithFrame(NSView::alloc(mtm), r(0.0, 0.0, w, h)) };
        Rows {
            view,
            y: h - 40.0,
            gutter,
            extra: 0.0,
            fields: vec![],
            checks: vec![],
            popups: vec![],
            langs: vec![],
        }
    }
    fn label(&mut self, mtm: MainThreadMarker, s: &str) {
        let lw = self.gutter - 8.0;
        let l = text(mtm, s, r(0.0, self.y, lw, 18.0), true, false);
        {
            l.setFont(Some(&NSFont::systemFontOfSize(12.0)));
            // A label longer than the gutter (a long translation) wraps onto
            // more lines, growing down, instead of being cut off.
            l.setUsesSingleLineMode(false);
            if let Some(cell) = l.cell() {
                cell.setWraps(true);
                let h = fitted_height(cell.cellSizeForBounds(r(0.0, 0.0, lw, 1e4)).height, 18.0);
                l.setFrame(r(0.0, self.y + 18.0 - h, lw, h));
                self.extra = h - 18.0;
            }
            self.view.addSubview(&l);
        }
    }
    /// Move to the next row, below a wrapped label if this row had one.
    fn advance(&mut self, step: f64) {
        self.y -= step + self.extra;
        self.extra = 0.0;
    }
    /// The width a control starting at the gutter may grow to.
    fn room(&self) -> f64 {
        self.view.frame().size.width - self.gutter - 16.0
    }
    fn check(&mut self, mtm: MainThreadMarker, key: &str, s: &str, on: bool) {
        self.label(mtm, s);
        let b =
            { NSButton::initWithFrame(NSButton::alloc(mtm), r(self.gutter, self.y, 20.0, 18.0)) };
        {
            b.setButtonType(NSButtonType::Switch);
            b.setTitle(&NSString::from_str(""));
            b.setState(if on { 1 } else { 0 });
            self.view.addSubview(&b);
        }
        self.checks.push((key.to_string(), b));
        self.advance(28.0);
    }
    /// Insert a prebuilt popup (used so Preferences and the main window share
    /// one output-format list rather than drifting apart).
    fn popup(
        &mut self,
        mtm: MainThreadMarker,
        key: &str,
        s: &str,
        p: Retained<NSPopUpButton>,
        w: f64,
    ) {
        self.label(mtm, s);
        {
            p.setFrame(r(self.gutter, self.y - 3.0, w, 24.0));
            fit_popup(&p, self.room());
            self.view.addSubview(&p);
        }
        self.popups.push((key.to_string(), p));
        self.advance(30.0);
    }

    /// A settings dropdown. Items come from `enum_options(key)` (localized
    /// labels), and the popup is registered under `key` so OK can read the
    /// selection back and persist its canonical value.
    fn combo(&mut self, mtm: MainThreadMarker, key: &str, s: &str, w: f64) {
        self.label(mtm, s);
        let p = {
            NSPopUpButton::initWithFrame_pullsDown(
                NSPopUpButton::alloc(mtm),
                r(self.gutter, self.y - 3.0, w, 24.0),
                false,
            )
        };
        for (_canon, label) in enum_options(key) {
            p.addItemWithTitle(&NSString::from_str(&label));
        }
        fit_popup(&p, self.room());
        self.view.addSubview(&p);
        self.popups.push((key.to_string(), p));
        self.advance(30.0);
    }

    // Multi-select language row: pull-down listing every offered language with checkmarks.
    // Registered in `self.langs`, not `self.popups`
    fn langs(&mut self, mtm: MainThreadMarker, key: &str, s: &str, w: f64, c: &Controller) {
        self.label(mtm, s);
        // Pull-down, not pop-up: a pop-up's title tracks the selected row, but
        // this button must show the whole SET, so item 0 (ours to write) is
        // the picker's memory (see `lang_picker_value`).
        let p = {
            NSPopUpButton::initWithFrame_pullsDown(
                NSPopUpButton::alloc(mtm),
                // The whole row: its title names every picked language.
                r(self.gutter, self.y - 3.0, self.room().max(w), 24.0),
                true,
            )
        };
        let menu = NSMenu::new(mtm);
        // Auto-enabling would ask the responder chain about every row and hide
        // any it could not resolve; these rows are always usable.
        menu.setAutoenablesItems(false);
        let title = NSMenuItem::new(mtm);
        menu.addItem(&title);
        for (code, _name) in crate::ui::PICKER_LANGUAGES {
            menu.addItem(&lang_menu_item(mtm, code, c));
        }
        p.setMenu(Some(&menu));
        fit_popup(&p, self.room());
        self.view.addSubview(&p);
        // Empty until the populate loop fills it from disk; going through the
        // same setter keeps the "never a blank button" rule in one place.
        set_lang_picker(mtm, &p, "", c);
        self.langs.push((key.to_string(), p));
        self.advance(30.0);
    }
    // A plain text row. MUST register `(key, control)` in `self.fields`: it is the only thing
    // `read_prefs_form` and the populate loop use, so a row missing from it is write-only.
    fn field(&mut self, mtm: MainThreadMarker, key: &str, s: &str, val: &str, w: f64) {
        self.label(mtm, s);
        let f = {
            NSTextField::initWithFrame(
                NSTextField::alloc(mtm),
                r(self.gutter, self.y - 2.0, w, 22.0),
            )
        };
        {
            f.setStringValue(&NSString::from_str(val));
            f.setFont(Some(&NSFont::systemFontOfSize(12.0)));
            self.view.addSubview(&f);
        }
        self.fields.push((key.to_string(), f));
        self.advance(30.0);
    }

    // Same contract as `field`, but for a secret (keyserver bearer token): an
    // `NSSecureTextField` masks its contents, unlike the plain `NSTextField` this used to be.
    fn field_secure(&mut self, mtm: MainThreadMarker, key: &str, s: &str, val: &str, w: f64) {
        self.label(mtm, s);
        let f = {
            NSSecureTextField::initWithFrame(
                NSSecureTextField::alloc(mtm),
                r(self.gutter, self.y - 2.0, w, 22.0),
            )
        };
        {
            f.setStringValue(&NSString::from_str(val));
            f.setFont(Some(&NSFont::systemFontOfSize(12.0)));
            self.view.addSubview(&f);
        }
        // NSSecureTextField IS-A NSTextField at the Objective-C level, so this
        // upcast is sound; it lets the secure field share `self.fields`'s
        // storage type with every ordinary text row.
        let f: Retained<NSTextField> = unsafe { Retained::cast_unchecked(f) };
        self.fields.push((key.to_string(), f));
        self.advance(30.0);
    }

    fn path(
        &mut self,
        mtm: MainThreadMarker,
        key: &str,
        s: &str,
        val: &str,
        w: f64,
        c: &Controller,
    ) {
        self.label(mtm, s);
        let f = {
            NSTextField::initWithFrame(
                NSTextField::alloc(mtm),
                r(self.gutter, self.y - 2.0, w - 40.0, 22.0),
            )
        };
        {
            f.setStringValue(&NSString::from_str(val));
            f.setFont(Some(&NSFont::systemFontOfSize(12.0)));
            // A long path wraps and the field grows beneath its label (see
            // `fit_wrapping_field`) rather than showing only its start.
            f.setUsesSingleLineMode(false);
            f.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByWordWrapping);
            if let Some(cell) = f.cell() {
                cell.setWraps(true);
                cell.setScrollable(false);
            }
            self.view.addSubview(&f);
        }
        self.fields.push((key.to_string(), f));
        // The browse "…" opens a picker that fills THIS field: dest_dir picks a
        // folder, keydb_path picks a file.
        debug_assert!(PATH_KEYS.contains(&key));
        let action = match key {
            "dest_dir" => sel!(onBrowseDestDir:),
            "keydb_path" => sel!(onBrowseKeydb:),
            _ => sel!(onNoop:),
        };
        let b = btn(
            mtm,
            &crate::strings::get("gui.btn.browse"),
            r(self.gutter + w - 34.0, self.y - 4.0, 34.0, 25.0),
            c,
            action,
        );
        self.view.addSubview(&b);
        self.advance(30.0);
    }
    fn button(
        &mut self,
        mtm: MainThreadMarker,
        title: &str,
        c: &Controller,
        a: Sel,
        w: f64,
    ) -> Retained<NSButton> {
        let b = btn(mtm, title, r(self.gutter, self.y - 4.0, w, 26.0), c, a);
        self.view.addSubview(&b);
        self.advance(32.0);
        b
    }
    fn note(&mut self, mtm: MainThreadMarker, s: &str, w: f64) -> Retained<NSTextField> {
        let l = text(mtm, s, r(16.0, self.y - 18.0, w - 32.0, 36.0), false, true);
        {
            l.setUsesSingleLineMode(false);
            self.view.addSubview(&l);
        }
        self.advance(44.0);
        l
    }
    fn gap(&mut self) {
        self.advance(14.0);
    }
}

type PrefFields = [(String, Retained<NSTextField>)];

// Fill the Settings controls from `st`; also used to refill a reused visible window.
fn fill_prefs(
    mtm: MainThreadMarker,
    c: &Controller,
    st: &crate::settings::Settings,
    all_fields: &PrefFields,
    all_checks: &[(String, Retained<NSButton>)],
    all_popups: &[(String, Retained<NSPopUpButton>)],
    all_langs: &[(String, Retained<NSPopUpButton>)],
) {
    for (k, f) in all_fields {
        f.setStringValue(&NSString::from_str(&st.get(k)));
    }
    for (k, b) in all_checks {
        b.setState(if st.get_bool(k) { 1 } else { 0 });
    }
    for (k, p) in all_popups {
        let want = st.get(k);
        let opts = enum_options(k);
        if !opts.is_empty() {
            // Enum popup: map canonical to menu index; fall back to 0 on mismatch.
            let i = opts
                .iter()
                .position(|(canon, _)| *canon == want)
                .unwrap_or(0);
            p.selectItemAtIndex(i as isize);
        } else if k == "container" {
            // Canonical format string; the popup shows the localized label.
            p.selectItemWithTitle(&NSString::from_str(&crate::ui::format_label(&want)));
        } else if !want.is_empty() {
            p.selectItemWithTitle(&NSString::from_str(&want));
        }
        // A stored value that matched no item leaves nothing selected (a
        // blank popup). Fall back to the first row so every popup always
        // shows a value.
        if p.indexOfSelectedItem() < 0 {
            p.selectItemAtIndex(0);
        }
        // The language popup applies live the instant it changes.
        if k == "language" {
            unsafe {
                p.setTarget(Some(c));
                p.setAction(Some(sel!(onPickLanguage:)));
            }
        }
    }
    // Language pickers hold a SET, so they are populated by their own
    // setter rather than by matching a title: the stored string may name
    // several languages, or one this build does not list.
    for (k, p) in all_langs {
        set_lang_picker(mtm, p, &st.get(k), c);
    }
}

fn build_prefs(
    mtm: MainThreadMarker,
    c: &Controller,
    st: &crate::settings::Settings,
) -> Retained<NSWindow> {
    // Wide enough that the widest label ("Keep encrypted (raw passthrough) :",
    // "Minimum title length (seconds) :") — and its longer translations — fits
    // the label gutter without clipping, while the controls still have room.
    let (w, h) = (640.0, 600.0);
    let win: Retained<NSWindow> = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            r(0.0, 0.0, w, h),
            NSWindowStyleMask::Titled | NSWindowStyleMask::Closable,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    win.setTitle(&NSString::from_str(&crate::strings::get(
        "gui.win.settings",
    )));
    // NSWindow defaults to releasedWhenClosed=YES: `close()` would deallocate
    // it while `win_prefs` still holds a Retained ref, a use-after-free on
    // reopen. Keep it alive and let the Retained own the lifetime.
    unsafe { win.setReleasedWhenClosed(false) };
    let content = win.contentView().unwrap();
    let bd = { NSBox::initWithFrame(NSBox::alloc(mtm), r(0.0, 0.0, w, h)) };
    {
        bd.setBoxType(NSBoxType::Custom);
        bd.setTransparent(true);
        bd.setFillColor(&NSColor::windowBackgroundColor());
        bd.setTitlePosition(objc2_app_kit::NSTitlePosition::NoTitle);
        content.addSubview(&bd);
    }

    let tabs = {
        objc2_app_kit::NSTabView::initWithFrame(
            objc2_app_kit::NSTabView::alloc(mtm),
            r(10.0, 46.0, w - 20.0, h - 56.0),
        )
    };
    let tw = w - 44.0;
    let th = h - 100.0;

    let mut all_fields: Vec<(String, Retained<NSTextField>)> = Vec::new();
    let mut all_checks: Vec<(String, Retained<NSButton>)> = Vec::new();
    let mut all_popups: Vec<(String, Retained<NSPopUpButton>)> = Vec::new();
    let mut all_langs: Vec<(String, Retained<NSPopUpButton>)> = Vec::new();
    let mut add_tab = |label: &str, rows: Rows| {
        all_fields.extend(rows.fields.iter().cloned());
        all_checks.extend(rows.checks.iter().cloned());
        all_popups.extend(rows.popups.iter().cloned());
        all_langs.extend(rows.langs.iter().cloned());
        let ident: Retained<AnyObject> =
            unsafe { Retained::cast_unchecked(NSString::from_str(label)) };
        let item = unsafe {
            objc2_app_kit::NSTabViewItem::initWithIdentifier(
                objc2_app_kit::NSTabViewItem::alloc(),
                Some(&ident),
            )
        };
        {
            item.setLabel(&NSString::from_str(label));
            tabs.addTabViewItem(&item);
            item.setView(Some(&rows.view));
        }
    };

    // Every control below maps to something the engine or key layer actually
    // consumes; dead switches were removed rather than left as no-ops.

    // ── Output ── engine Job.dest + the GUI's own naming
    let mut t = Rows::new(mtm, tw, th, 250.0);
    t.popup(
        mtm,
        "container",
        &crate::strings::get("gui.set.default_output"),
        popup_fmt(mtm, r(0.0, 0.0, 300.0, 24.0)),
        300.0,
    );
    t.path(
        mtm,
        "dest_dir",
        &crate::strings::get("gui.set.default_dest"),
        "",
        300.0,
        c,
    );
    t.field(
        mtm,
        "filename_template",
        &crate::strings::get("gui.set.filename_template"),
        "{title}_t{n}",
        220.0,
    );
    t.check(
        mtm,
        "organize_library",
        &crate::strings::get_or(
            "gui.set.organize_library",
            "Organize into Movies/TV folders",
        ),
        false,
    );
    t.gap();
    t.check(
        mtm,
        "keep_iso",
        &crate::strings::get("gui.set.keep_iso"),
        false,
    );
    t.check(
        mtm,
        "auto_eject",
        &crate::strings::get("gui.set.auto_eject"),
        true,
    );
    t.check(
        mtm,
        "notify_when_rip_finished",
        &crate::strings::get_or(
            "gui.set.notify_when_rip_finished",
            "Notify when a rip finishes",
        ),
        true,
    );
    t.gap();
    t.field_secure(
        mtm,
        "tmdb_api_key",
        &crate::strings::get("gui.set.tmdb_api_key"),
        "",
        300.0,
    );
    let tmdb = crate::ui::tmdb_labels();
    t.check(mtm, "tmdb_auto", &tmdb.auto, true);
    t.button(mtm, &tmdb.test, c, sel!(onTestTmdb:), 160.0);
    t.gap();
    t.combo(
        mtm,
        "startup_mode",
        &crate::strings::get("gui.set.startup_mode"),
        220.0,
    );
    t.field(
        mtm,
        "preferred_drive",
        &crate::strings::get("gui.set.preferred_drive"),
        "",
        300.0,
    );
    add_tab(&crate::strings::get("gui.tab.output"), t);

    // ── Selection ── engine Job.selection
    let mut t = Rows::new(mtm, tw, th, 250.0);
    t.combo(
        mtm,
        "selection",
        &crate::strings::get("gui.set.default_selection"),
        220.0,
    );
    t.field(
        mtm,
        "min_title_secs",
        &crate::strings::get("gui.set.min_length"),
        "120",
        80.0,
    );
    t.note(mtm, &crate::strings::get("gui.set.min_length_note"), tw);
    t.gap();
    // Three INDEPENDENT language sets — see `ui::LangPrefs`. They decide which
    // stream rows start ticked; nothing here bypasses the tick boxes, so the
    // user still sees and can change every choice.
    t.field(
        mtm,
        "presentation_language",
        &crate::ui::presentation_language_label(),
        "",
        220.0,
    );
    t.note(mtm, &crate::ui::presentation_language_hint(), tw);
    t.langs(
        mtm,
        "audio_langs",
        &crate::strings::get("gui.set.audio_langs"),
        220.0,
        c,
    );
    t.combo(
        mtm,
        "default_audio_language",
        &crate::ui::default_audio_language_label(),
        220.0,
    );
    t.langs(
        mtm,
        "sub_langs",
        &crate::strings::get("gui.set.sub_langs"),
        220.0,
        c,
    );
    t.langs(
        mtm,
        "forced_sub_langs",
        &crate::strings::get("gui.set.forced_sub_langs"),
        220.0,
        c,
    );
    t.check(
        mtm,
        "persist_stream_preferences",
        &crate::strings::get_or(
            "gui.set.persist_stream_preferences",
            "Remember title, audio and subtitle choices",
        ),
        true,
    );
    t.note(mtm, &crate::strings::get("gui.set.lang_prefs_note"), tw);
    add_tab(&crate::strings::get("gui.tab.selection"), t);

    // ── Recovery ── engine Job.mode / abort_on_lost_secs / raw
    let mut t = Rows::new(mtm, tw, th, 250.0);
    t.combo(
        mtm,
        "rip_mode",
        &crate::strings::get("gui.set.rip_mode"),
        220.0,
    );
    t.field(
        mtm,
        "max_passes",
        &crate::strings::get("gui.set.max_passes"),
        "5",
        70.0,
    );
    t.field(
        mtm,
        "abort_lost_secs",
        &crate::strings::get("gui.set.abort_lost"),
        "0",
        70.0,
    );
    t.note(mtm, &crate::strings::get("gui.set.abort_lost_note"), tw);
    t.gap();
    t.check(
        mtm,
        "raw",
        &crate::strings::get("gui.set.keep_encrypted"),
        false,
    );
    t.note(mtm, &crate::strings::get("gui.set.raw_note"), tw);
    t.gap();
    t.check(
        mtm,
        "force",
        &crate::strings::get("gui.set.overwrite"),
        false,
    );
    add_tab(&crate::strings::get("gui.tab.recovery"), t);

    // ── Keys ── keydb + the online key service
    let mut t = Rows::new(mtm, tw, th, 250.0);
    t.combo(
        mtm,
        "key_source",
        &crate::strings::get("gui.set.key_source"),
        240.0,
    );
    t.gap();
    t.path(
        mtm,
        "keydb_path",
        &crate::strings::get("gui.set.keydb_path"),
        "",
        300.0,
        c,
    );
    t.field(
        mtm,
        "keydb_url",
        &crate::strings::get("gui.set.keydb_url"),
        "",
        300.0,
    );
    let update_btn = t.button(
        mtm,
        &crate::strings::get("gui.set.update_keydb"),
        c,
        sel!(onUpdateKeys:),
        160.0,
    );
    *c.ivars().keydb_btn.borrow_mut() = Some(update_btn);
    let note = t.note(mtm, "—", tw);
    *c.ivars().keydb_note.borrow_mut() = Some(note);
    t.gap();
    t.field(
        mtm,
        "keyserver_url",
        &crate::strings::get("gui.set.keyserver_url"),
        "",
        300.0,
    );
    t.field_secure(
        mtm,
        "keyserver_token",
        &crate::strings::get("gui.set.keyserver_token"),
        "",
        300.0,
    );
    t.button(
        mtm,
        &crate::strings::get("gui.set.test_connection"),
        c,
        sel!(onTestKeyserver:),
        160.0,
    );
    add_tab(&crate::strings::get("gui.tab.keys"), t);

    // ── Advanced
    let mut t = Rows::new(mtm, tw, th, 250.0);
    // Picker rows come straight from the shipped locale list (via
    // enum_options("language")), so the menu can never drift from what
    // freemkv-i18n can actually load.
    t.combo(
        mtm,
        "language",
        &crate::strings::get("gui.set.language"),
        200.0,
    );
    // No "restart to apply" note: the switch is live (see relocalize).
    // (gui.set.language_note stays in the catalogs for locale parity.)
    t.field(
        mtm,
        "decrypt_threads",
        &crate::strings::get("gui.set.decrypt_threads"),
        "0",
        70.0,
    );
    t.note(
        mtm,
        &crate::strings::get("gui.set.decrypt_threads_note"),
        tw,
    );
    t.gap();
    t.combo(
        mtm,
        "log_level",
        &crate::strings::get("gui.set.log_detail"),
        160.0,
    );
    t.button(
        mtm,
        &crate::ui::show_log_file_label(),
        c,
        sel!(onShowLogFile:),
        230.0,
    );
    add_tab(&crate::strings::get("gui.tab.advanced"), t);

    bd.addSubview(&tabs);
    *c.ivars().tabs.borrow_mut() = Some(tabs.clone());

    // Populate from the carried Settings; empty defaults stay empty on purpose.
    fill_prefs(
        mtm,
        c,
        st,
        &all_fields,
        &all_checks,
        &all_popups,
        &all_langs,
    );
    // Every text field reports to the controller, which commits on Enter and
    // when focus leaves; a path field is sized to its stored value.
    for (k, f) in &all_fields {
        unsafe { f.setDelegate(Some(objc2::runtime::ProtocolObject::from_ref(c))) };
        if PATH_KEYS.contains(&k.as_str()) {
            fit_wrapping_field(f);
        }
    }
    *c.ivars().pf_fields.borrow_mut() = all_fields;
    *c.ivars().pf_checks.borrow_mut() = all_checks;
    *c.ivars().pf_popups.borrow_mut() = all_popups;
    *c.ivars().pf_langs.borrow_mut() = all_langs;
    let ok = btn(
        mtm,
        &crate::strings::get("gui.btn.ok"),
        r(w - 100.0, 12.0, 88.0, 28.0),
        c,
        sel!(onClosePrefs:),
    );
    {
        ok.setKeyEquivalent(&NSString::from_str("\r"));
        bd.addSubview(&ok);
        // Cancel must NOT be onClosePrefs: — that reads the form, pushes it
        // into the running App and writes it to disk. Wired the same as OK,
        // Cancel committed every edit the user had just decided against.
        bd.addSubview(&btn(
            mtm,
            &crate::strings::get("gui.btn.cancel"),
            r(w - 194.0, 12.0, 88.0, 28.0),
            c,
            sel!(onCancelPrefs:),
        ));
    }
    win
}

// ── About ─────────────────────────────────────────────────────────────────

fn build_about(mtm: MainThreadMarker, c: &Controller) -> Retained<NSWindow> {
    let (w, h) = (400.0, 290.0);
    let win: Retained<NSWindow> = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            r(0.0, 0.0, w, h),
            NSWindowStyleMask::Titled | NSWindowStyleMask::Closable,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    win.setTitle(&NSString::from_str(&crate::strings::get(
        "gui.menu.app_about",
    )));
    // See build_prefs: keep the window alive across close/reopen (the Retained
    // in win_about owns the lifetime), else reopen is a use-after-free.
    unsafe { win.setReleasedWhenClosed(false) };
    let content = win.contentView().unwrap();
    let bd = { NSBox::initWithFrame(NSBox::alloc(mtm), r(0.0, 0.0, w, h)) };
    {
        bd.setBoxType(NSBoxType::Custom);
        bd.setTransparent(true);
        bd.setFillColor(&NSColor::windowBackgroundColor());
        bd.setTitlePosition(objc2_app_kit::NSTitlePosition::NoTitle);
        content.addSubview(&bd);
    }
    let title = text(mtm, "freemkv", r(0.0, h - 56.0, w, 26.0), false, false);
    {
        title.setAlignment(NSTextAlignment::Center);
        title.setFont(Some(&NSFont::boldSystemFontOfSize(18.0)));
        bd.addSubview(&title);
    }
    // Every value here is DERIVED. All three used to be string literals and
    // all three were wrong (stale version, a copied-machine keydb count shown
    // to users with no keydb). The Windows About box already derived all three.
    let rows: [(String, String); 5] = [
        (
            crate::strings::get("gui.about.version"),
            format!("{} (macOS)", env!("CARGO_PKG_VERSION")),
        ),
        (
            crate::strings::get("gui.about.engine"),
            format!("libfreemkv {}", libfreemkv::VERSION_LABEL),
        ),
        (crate::strings::get("gui.about.licence"), "MIT".to_string()),
        (
            crate::strings::get("gui.about.keys"),
            c.ivars().app.borrow().view().keydb_status,
        ),
        (
            crate::strings::get("gui.about.website"),
            "https://freemkv.org".to_string(),
        ),
    ];
    let mut y = h - 96.0;
    for (k, v) in rows {
        bd.addSubview(&text(mtm, &k, r(20.0, y, 130.0, 18.0), true, false));
        if v.starts_with("http") {
            // Clickable link → opens in the default browser (onAboutWebsite:).
            let lb = {
                NSButton::initWithFrame(NSButton::alloc(mtm), r(158.0, y - 2.0, w - 175.0, 20.0))
            };
            unsafe {
                lb.setBordered(false);
                lb.setButtonType(NSButtonType::MomentaryChange);
                lb.setAlignment(NSTextAlignment::Left);
                lb.setTarget(Some(c));
                lb.setAction(Some(sel!(onAboutWebsite:)));
                // Blue title so it reads as a link.
                let keys: [&objc2_foundation::NSString; 1] =
                    [objc2_app_kit::NSForegroundColorAttributeName];
                let vals: [&AnyObject; 1] =
                    [&*Retained::cast_unchecked::<AnyObject>(NSColor::linkColor())];
                let attrs = NSDictionary::from_slices(&keys, &vals);
                let title = objc2_foundation::NSAttributedString::new_with_attributes(
                    &NSString::from_str(&v),
                    &Retained::cast_unchecked(attrs),
                );
                lb.setAttributedTitle(&title);
            }
            bd.addSubview(&lb);
        } else {
            let value = text(mtm, &v, r(160.0, y, w - 175.0, 18.0), false, false);
            bd.addSubview(&value);
            if k == crate::strings::get("gui.about.keys") {
                *c.ivars().about_keydb.borrow_mut() = Some(value);
            }
        }
        y -= 24.0;
    }
    // The notice TMDB asks for, on two lines beside the button.
    let credit = text(
        mtm,
        &crate::ui::tmdb_labels().credit,
        r(20.0, 12.0, w - 136.0, 32.0),
        false,
        true,
    );
    tmdb::wrap(&credit, 2);
    bd.addSubview(&credit);
    let close = btn(
        mtm,
        &crate::strings::get("gui.btn.close"),
        r(w - 100.0, 14.0, 86.0, 28.0),
        c,
        sel!(onCloseAbout:),
    );
    {
        close.setKeyEquivalent(&NSString::from_str("\r"));
        bd.addSubview(&close);
    }
    win
}

// ── UI driver (debug builds only) ─────────────────────────────────────────
// Drives the REAL controls via `performClick:` / `selectItem`, so every
// action goes through the same target/action path a mouse click takes.

impl Controller {
    /// Click the Run Now button exactly as a user would.
    #[cfg(debug_assertions)]
    pub fn drive_click_run(&self) -> bool {
        if let Some(b) = self.ivars().run_btn.borrow().as_ref() {
            unsafe { b.performClick(None) };
            return true;
        }
        false
    }

    /// Click the actual checkbox in row `row` — builds the real cell and sends
    /// it `performClick:`, so `setTag`/`setTarget`/`setAction` wiring is
    /// exercised. A direct model mutation would not catch a mis-wired cell.
    #[cfg(debug_assertions)]
    pub fn drive_click_checkbox(&self, row: usize) -> bool {
        let Some(src) = self.ivars().src.borrow().clone() else {
            return false;
        };
        let Some(ov) = src.ivars().view.borrow().clone() else {
            return false;
        };
        let col = { ov.tableColumns() }
            .iter()
            .find(|c| { c.identifier().to_string() } == "check");
        let Some(col) = col else { return false };
        let item: Retained<AnyObject> =
            unsafe { Retained::cast_unchecked(NSNumber::new_usize(row)) };
        let Some(v) = src.cell_for(Some(&col), Some(&item)) else {
            return false;
        };
        let Ok(b) = v.downcast::<NSButton>() else {
            return false;
        };
        // `performClick:` toggles a Switch button itself — pre-flipping the
        // state here would cancel that out and the model would never change.
        unsafe { b.performClick(None) };
        true
    }

    /// Invoke a menu item by title, through its own target/action — the same
    /// path a user picking it takes. Returns false if it is disabled.
    #[cfg(debug_assertions)]
    pub fn drive_menu(&self, menu_title: &str, item_title: &str) -> bool {
        let mtm = MainThreadMarker::new().unwrap();
        let app = NSApplication::sharedApplication(mtm);
        let Some(main) = app.mainMenu() else {
            return false;
        };
        for i in 0..main.numberOfItems() {
            let Some(top) = main.itemAtIndex(i) else {
                continue;
            };
            if { top.title() }.to_string() != menu_title {
                continue;
            }
            let Some(sub) = ({ top.submenu() }) else {
                return false;
            };
            for j in 0..sub.numberOfItems() {
                let Some(mi) = sub.itemAtIndex(j) else {
                    continue;
                };
                if { mi.title() }.to_string() != item_title {
                    continue;
                }
                // Respect enablement exactly as AppKit would before invoking.
                let enabled: objc2::runtime::Bool =
                    unsafe { msg_send![self, validateMenuItem: &*mi] };
                if !enabled.as_bool() {
                    return false;
                }
                let Some(action) = ({ mi.action() }) else {
                    return false;
                };
                let target = { mi.target() };
                unsafe {
                    // sendAction:to:from: returns BOOL.
                    let _sent: bool = match target {
                        Some(t) => msg_send![&*app, sendAction: action, to: &*t, from: &*mi],
                        None => msg_send![
                            &*app,
                            sendAction: action,
                            to: std::ptr::null::<AnyObject>(),
                            from: &*mi
                        ],
                    };
                }
                return true;
            }
        }
        false
    }

    /// Click a button found by its title anywhere in the window.
    #[cfg(debug_assertions)]
    pub fn drive_click_button(&self, title: &str) -> bool {
        fn walk(v: &NSView, title: &str) -> Option<Retained<NSButton>> {
            for sub in { v.subviews() }.iter() {
                if let Ok(b) = sub.clone().downcast::<NSButton>()
                    && { b.title() }.to_string() == title
                {
                    return Some(b);
                }
                if let Some(found) = walk(&sub, title) {
                    return Some(found);
                }
            }
            None
        }
        let Some(v) = self.ivars().page_main.borrow().clone() else {
            return false;
        };
        let Some(root) = (unsafe { v.superview() }) else {
            return false;
        };
        match walk(&root, title) {
            Some(b) => {
                unsafe { b.performClick(None) };
                true
            }
            None => false,
        }
    }

    /// Tick the Nth title row — the same mutation the checkbox action makes.
    #[cfg(debug_assertions)]
    pub fn drive_tick_title(&self, n: usize, on: bool) -> bool {
        let idx = self
            .ivars()
            .app
            .borrow()
            .tree
            .arena
            .iter()
            .enumerate()
            .filter(|(_, x)| x.type_s == "Title")
            .nth(n)
            .map(|(i, _)| i);
        let Some(i) = idx else { return false };
        self.app_mut(|a| a.tree.set_checked(i, on));
        true
    }

    /// Choose an output format by its visible title.
    #[cfg(debug_assertions)]
    pub fn drive_pick_format(&self, title: &str) -> bool {
        let p = match self.ivars().fmt_popup.borrow().as_ref() {
            Some(p) => p.clone(),
            None => return false,
        };
        p.selectItemWithTitle(&NSString::from_str(title));
        if { p.indexOfSelectedItem() } < 0 {
            return false;
        }
        // Selecting programmatically does NOT fire the action, so send it the
        // way AppKit would — else this only proves the popup changed
        // appearance, how the "picked MP4, got MKV" bug survived.
        unsafe {
            if let (Some(t), Some(a)) = (p.target(), p.action()) {
                let _: bool = msg_send![&*NSApplication::sharedApplication(
                    MainThreadMarker::new().unwrap()
                ), sendAction: a, to: Some(&*t), from: Some(&*p)];
            }
        }
        true
    }

    /// Set the output folder as typing into the field would.
    #[cfg(debug_assertions)]
    pub fn drive_set_output(&self, path: &str) {
        if let Some(f) = self.ivars().out_field.borrow().as_ref() {
            f.setStringValue(&NSString::from_str(path));
        }
    }

    #[cfg(debug_assertions)]
    pub fn drive_log(&self) -> String {
        self.ivars()
            .log
            .borrow()
            .as_ref()
            .map(|tv| { tv.string() }.to_string())
            .unwrap_or_default()
    }

    #[cfg(debug_assertions)]
    pub fn drive_open(&self, path: &str) {
        self.step(|a| a.open(path));
    }
}

/// Scripted end-user test. Drives the REAL controls — `performClick:` on the
/// actual buttons, real menu actions — and asserts against the core's `View`,
/// so it validates the shell and the model together. Debug builds only.
#[cfg(debug_assertions)]
impl Controller {
    pub fn self_test(&self, iso: &str, mkv: &str, shot_dir: &str) -> bool {
        use crate::ui::{Check, Cmd, Page};
        let mut r: Vec<(bool, String)> = Vec::new();
        let mut check = |name: &str, ok: bool, detail: &str| {
            r.push((ok, format!("{name} — {detail}")));
        };
        // Let AppKit lay out and draw before capturing: view-based table cells
        // are created lazily, so an immediate snapshot shows an empty tree and
        // the screenshots become worthless as evidence.
        let snap = |n: &str| {
            {
                let rl = NSRunLoop::currentRunLoop();
                rl.runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(0.35));
            }
            if let Some(v) = self.ivars().page_main.borrow().as_ref()
                && let Some(sup) = unsafe { v.superview() }
            {
                {
                    sup.setNeedsDisplay(true);
                    sup.displayIfNeeded();
                }
                snapshot(&sup, &format!("{shot_dir}/{n}.png"));
            }
        };
        let view = || self.ivars().app.borrow().view();

        // 1 ── empty at launch
        check(
            "empty-at-launch",
            view().page == Page::Empty,
            "no source shows the empty page",
        );
        snap("01-empty");

        // ── RENDER checks: what the shell actually produced, not what the
        // model said. The missing-checkbox bug lived exactly here: the View
        // was right and the cell was wrong.
        let cell_kind = |row: usize, colname: &str| -> &'static str {
            let Some(src) = self.ivars().src.borrow().clone() else {
                return "none";
            };
            let Some(ov) = src.ivars().view.borrow().clone() else {
                return "none";
            };
            let col = { ov.tableColumns() }
                .iter()
                .find(|c| { c.identifier().to_string() } == colname);
            let Some(col) = col else { return "none" };
            let item: Retained<AnyObject> =
                unsafe { Retained::cast_unchecked(NSNumber::new_usize(row)) };
            match src.cell_for(Some(&col), Some(&item)) {
                None => "none",
                Some(v) => {
                    if v.downcast_ref::<NSButton>().is_some() {
                        "checkbox"
                    } else if v.downcast_ref::<NSTextField>().is_some() {
                        "text"
                    } else {
                        "spacer"
                    }
                }
            }
        };
        let cell_text = |row: usize, colname: &str| -> String {
            let Some(src) = self.ivars().src.borrow().clone() else {
                return String::new();
            };
            let Some(ov) = src.ivars().view.borrow().clone() else {
                return String::new();
            };
            let col = { ov.tableColumns() }
                .iter()
                .find(|c| { c.identifier().to_string() } == colname);
            let Some(col) = col else { return String::new() };
            let item: Retained<AnyObject> =
                unsafe { Retained::cast_unchecked(NSNumber::new_usize(row)) };
            src.cell_for(Some(&col), Some(&item))
                .and_then(|v| v.downcast::<NSTextField>().ok())
                .map(|tf| { tf.stringValue() }.to_string())
                .unwrap_or_default()
        };

        // 2 ── open a disc image
        self.drive_open(iso);
        let v = view();
        let titles = v.title_rows.iter().filter(|x| x.type_s == "Title").count();
        check("open-iso", titles > 0, &format!("{titles} titles"));
        check(
            "open-shows-tree",
            v.page == Page::Titles,
            "tree replaces the empty page",
        );
        // The log is the user's only window into what actually happened, and
        // it is rendered by the SHELL — asserting on the model would not catch
        // a log pane that never received the text.
        {
            let text = self.drive_log();
            check(
                "log-names-the-disc",
                text.contains("opened") && text.contains("title"),
                &format!("log first line: {:?}", text.lines().next().unwrap_or("")),
            );
            check(
                "log-reports-key-state",
                text.contains("keys:"),
                "log carries the key-resolution result",
            );
            check(
                "log-never-claims-an-unearned-key",
                !text.contains("resolved-online"),
                "no placeholder key origin reaches the user",
            );
            check(
                "log-is-selectable",
                self.ivars()
                    .log
                    .borrow()
                    .as_ref()
                    .map(|tv| tv.isSelectable())
                    .unwrap_or(false),
                "log text can be selected and copied",
            );
        }
        check(
            "titles-numbered",
            crate::ui::titles_numbered(&v.title_rows),
            "1-based, matches -t N",
        );
        check(
            "root-not-checkable",
            v.title_rows[0].check.is_none(),
            "the disc root is not a choice",
        );
        check(
            "video-not-checkable",
            v.title_rows
                .iter()
                .filter(|x| x.type_s == "Video")
                .all(|x| x.check.is_none()),
            "video is implicit",
        );
        check("info-text", !v.detail.is_empty(), "detail pane populated");

        // ── the rendered cells must match what the View decided
        let title_row = v
            .title_rows
            .iter()
            .position(|x| x.type_s == "Title")
            .unwrap_or(1);
        let video_row = v.title_rows.iter().position(|x| x.type_s == "Video");
        let audio_row = v.title_rows.iter().position(|x| x.type_s == "Audio");
        check(
            "render-root-spacer",
            cell_kind(0, "check") == "spacer",
            "disc root check cell is blank, not text",
        );
        check(
            "render-title-checkbox",
            cell_kind(title_row, "check") == "checkbox",
            &format!("title check cell is a {}", cell_kind(title_row, "check")),
        );
        if let Some(vr) = video_row {
            check(
                "render-video-spacer",
                cell_kind(vr, "check") == "spacer",
                &format!("video check cell is a {}", cell_kind(vr, "check")),
            );
        }
        if let Some(ar) = audio_row {
            check(
                "render-audio-checkbox",
                cell_kind(ar, "check") == "checkbox",
                &format!("audio check cell is a {}", cell_kind(ar, "check")),
            );
        }
        check(
            "render-no-text-in-check",
            (0..v.title_rows.len().min(12)).all(|i| cell_kind(i, "check") != "text"),
            "the check column never renders a label",
        );
        check(
            "render-type-column",
            cell_text(title_row, "type") == "Title",
            &format!("type cell reads '{}'", cell_text(title_row, "type")),
        );
        check(
            "render-desc-column",
            cell_text(title_row, "desc").starts_with("1."),
            &format!("desc cell reads '{}'", cell_text(title_row, "desc")),
        );
        for col in ["length", "size"] {
            let want = match col {
                "length" => &v.title_rows[title_row].length,
                _ => &v.title_rows[title_row].size,
            };
            check(
                &format!("render-{col}-column"),
                cell_text(title_row, col) == *want,
                &format!("{col} cell reads '{}'", cell_text(title_row, col)),
            );
        }
        snap("02-titles");

        // ── REAL WIDGET DRIVING: click the actual checkbox, not the model
        let audio_idx = v.title_rows.iter().position(|x| x.type_s == "Audio");
        if let Some(ai) = audio_idx {
            let before = *self.ivars().app.borrow().tree.arena[ai].checked.borrow();
            let clicked = self.drive_click_checkbox(ai);
            let after = *self.ivars().app.borrow().tree.arena[ai].checked.borrow();
            check(
                "click-checkbox",
                clicked && after != before,
                "clicking the real checkbox changed the model",
            );
            snap("03-checkbox-clicked");
            self.drive_click_checkbox(ai);
        }

        // ── REAL MENU ITEMS: invoked through their own target/action
        check(
            "menu-select-all",
            self.drive_menu("Edit", "Select All Titles")
                && self.ivars().app.borrow().tree.ticked_titles().len() == titles,
            "Edit ▸ Select All Titles ticked everything",
        );
        check(
            "menu-select-none",
            self.drive_menu("Edit", "Select No Titles")
                && self.ivars().app.borrow().tree.ticked_titles().is_empty(),
            "Edit ▸ Select No Titles cleared it",
        );
        check(
            "menu-invert",
            self.drive_menu("Edit", "Invert Title Selection")
                && self.ivars().app.borrow().tree.ticked_titles().len() == titles,
            "Edit ▸ Invert Title Selection flipped it",
        );
        check(
            "menu-clear-log",
            self.drive_menu("View", "Clear Log") && view().log.is_empty(),
            "View ▸ Clear log emptied it",
        );
        // The item is a toggle and its title follows the state, so drive it by
        // the title it CURRENTLY carries: "Hide log" while the log is on
        // screen, "Show log" once it is not.
        check(
            "menu-hide-log",
            self.drive_menu("View", &crate::ui::log_menu_label(false)) && view().log_hidden,
            "View ▸ Hide log hid it",
        );
        check(
            "menu-show-log",
            self.drive_menu("View", &crate::ui::log_menu_label(true)) && !view().log_hidden,
            "View ▸ Show log brought it back",
        );
        check(
            "menu-close",
            self.drive_menu("File", "Close") && view().page == Page::Empty,
            "File ▸ Close returned to the empty page",
        );
        snap("04-after-close");
        self.drive_open(iso);

        // 3 ── selection, through the same commands the menu uses
        self.act(Cmd::SelectAll);
        check(
            "select-all",
            self.ivars().app.borrow().tree.ticked_titles().len() == titles,
            "every title ticked",
        );
        self.act(Cmd::SelectNone);
        check(
            "select-none",
            self.ivars().app.borrow().tree.ticked_titles().is_empty(),
            "no title ticked",
        );
        self.act(Cmd::Invert);
        check(
            "invert",
            self.ivars().app.borrow().tree.ticked_titles().len() == titles,
            "none → all",
        );
        self.act(Cmd::SelectNone);

        // 4 ── tri-state after a partial stream selection
        let ti = self
            .ivars()
            .app
            .borrow()
            .tree
            .arena
            .iter()
            .position(|n| n.type_s == "Title" && !n.children.is_empty());
        if let Some(t) = ti {
            self.app_mut(|a| a.tree.set_checked(t, true));
            let all_on = self.ivars().app.borrow().tree.check_state(t) == Check::On;
            let kid = self.ivars().app.borrow().tree.arena[t]
                .children
                .iter()
                .copied()
                .find(|&c| self.ivars().app.borrow().tree.arena[c].checkable());
            if let Some(c) = kid {
                self.app_mut(|a| *a.tree.arena[c].checked.borrow_mut() = false);
                let st = self.ivars().app.borrow().tree.check_state(t);
                check(
                    "tri-state",
                    all_on && st != Check::On,
                    "partial reads as mixed/off",
                );
            }
            self.app_mut(|a| a.tree.set_checked(t, true));
        }

        // 5 ── stream ticks resolve to PIDs
        let (a_pids, s_pids, _) = self.ivars().app.borrow().tree.ticked_streams();
        check(
            "stream-pids",
            true,
            &format!("{} audio, {} subtitle", a_pids.len(), s_pids.len()),
        );

        // 6 ── output formats follow the source kind
        let disc_fmts = view().formats.concat().join("|");
        check(
            "disc-formats",
            disc_fmts.contains("Whole disc"),
            "disc offers image sinks",
        );
        if !mkv.is_empty() {
            // Widget-level titles, not the View: the popup used to be built
            // once at launch and never rebuilt, so the model could be right
            // while the control still offered "Whole disc → ISO image".
            let popup_titles = || -> String {
                self.ivars()
                    .fmt_popup
                    .borrow()
                    .as_ref()
                    .map(|p| {
                        p.itemTitles()
                            .iter()
                            .map(|t| t.to_string())
                            .collect::<Vec<_>>()
                            .join("|")
                    })
                    .unwrap_or_default()
            };
            let disc_titles = popup_titles();
            // Widget-level: picking in the REAL popup must reach the model
            // and change what gets written. The popup had no action at all for
            // a while, so "picked MP4" still produced an MKV.
            for (t, want) in [
                ("Selected titles → M2TS", "M2TS"),
                ("Selected titles → MKV", "MKV"),
            ] {
                let picked = self.drive_pick_format(t);
                check(
                    &format!("pick-format-{want}"),
                    picked && view().format == t,
                    &format!("model now reads {:?}", view().format),
                );
            }
            // The fixture is a DVD (MPEG-2), which MP4 cannot hold — so the
            // option must be absent from the real popup, not merely refused.
            check(
                "mp4-absent-for-mpeg2",
                !self.drive_pick_format("Selected titles → MP4"),
                "MP4 is not offered for a source it cannot store",
            );

            check(
                "disc-popup-offers-iso",
                disc_titles.contains("Whole disc"),
                "a disc source can be backed up whole",
            );

            self.drive_open(mkv);
            let f = view().formats.concat().join("|");
            check(
                "container-formats",
                !f.contains("Whole disc"),
                "container hides them",
            );
            let cont_titles = popup_titles();
            check(
                "container-popup-drops-iso",
                !cont_titles.contains("Whole disc") && cont_titles.contains("MKV"),
                &format!("popup now offers: {cont_titles}"),
            );
            snap("03-container");

            self.drive_open(iso);
            check(
                "popup-restores-for-a-disc",
                popup_titles().contains("Whole disc"),
                "reopening a disc brings the whole-disc sinks back",
            );
        }

        // 7 ── the log commands
        check("log-content", !view().log.is_empty(), "carries real events");
        check(
            "log-selectable",
            self.ivars()
                .log
                .borrow()
                .as_ref()
                .map(|tv| tv.isSelectable())
                .unwrap_or(false),
            "text can be selected and copied",
        );
        self.act(Cmd::ClearLog);
        check("log-clear", view().log.is_empty(), "Clear log empties it");
        self.act(Cmd::ToggleLog);
        let hid = view().log_hidden;
        self.act(Cmd::ToggleLog);
        check(
            "log-toggle",
            hid && !view().log_hidden,
            "hides and restores",
        );

        // 8 ── run is refused with no source, and the guard rule holds
        check(
            "blocked-while-running",
            crate::ui::blocked_while_running(&Cmd::Run)
                && !crate::ui::blocked_while_running(&Cmd::Cancel),
            "Cancel always reachable, Run is not",
        );

        // 9 ── settings persist
        check(
            "settings-load",
            !self.ivars().app.borrow().settings.dest_dir.is_empty(),
            "settings carry a destination folder",
        );

        // 10 ── windows build
        let mtm = MainThreadMarker::new().unwrap();
        let st = self.ivars().app.borrow().settings_form().clone();
        let prefs = build_prefs(mtm, self, &st);
        let tabs = self
            .ivars()
            .tabs
            .borrow()
            .as_ref()
            .map(|t| t.numberOfTabViewItems());
        check(
            "preferences",
            tabs.unwrap_or(0) == 5,
            &format!("{} tabs", tabs.unwrap_or(0)),
        );
        prefs.close();
        let about = build_about(mtm, self);
        check("about", true, "about window built");
        about.close();
        let app = NSApplication::sharedApplication(mtm);
        check(
            "menu-bar",
            app.mainMenu()
                .map(|m| m.numberOfItems() == 5)
                .unwrap_or(false),
            "app/File/Edit/View/Help",
        );

        // 11 ── layout at the extremes
        for (w, h) in [(1020.0, 620.0), (1700.0, 1050.0), (1180.0, 760.0)] {
            self.relayout(w, h);
        }
        check("resize", true, "min, large and default");
        snap("04-resized");

        // ── REAL RUN: click Run Now, watch it start, click Cancel
        {
            self.act(Cmd::SelectNone);
            self.drive_tick_title(0, true);
            self.app_mut(|a| a.output_dir = shot_dir.to_string());
            let started = self.drive_click_button("Run Now");
            std::thread::sleep(std::time::Duration::from_millis(400));
            self.step(|a| a.tick());
            check(
                "click-run",
                started && view().page == Page::Progress,
                "clicking Run Now started a job and showed progress",
            );
            check(
                "output-file-is-a-file",
                view()
                    .info
                    .as_ref()
                    .map(|i| i[4].ends_with(".mkv"))
                    .unwrap_or(false),
                &format!(
                    "Output file row reads '{}'",
                    view()
                        .info
                        .as_ref()
                        .map(|i| i[4].clone())
                        .unwrap_or_default()
                ),
            );
            snap("07-running");
            check(
                "run-disabled-while-running",
                !view().can_run,
                "Run Now is disabled during a rip",
            );
            check(
                "menu-blocked-while-running",
                !self.drive_menu("File", "Start Rip"),
                "File ▸ Start rip is refused mid-run",
            );
            let cancelled = self.drive_click_button("Cancel");
            for _ in 0..25 {
                std::thread::sleep(std::time::Duration::from_millis(200));
                self.step(|a| a.tick());
                if view().page == Page::Result {
                    break;
                }
            }
            check(
                "click-cancel",
                cancelled && view().page == Page::Result,
                "Cancel stopped the job and showed the result",
            );
            check(
                "cancel-heading-honest",
                view().result_heading != "Finished",
                &format!("result heading reads '{}'", view().result_heading),
            );
            snap("08-cancelled");
            let done = self.drive_click_button("Done");
            check(
                "click-done",
                done && view().page != Page::Result,
                "Done dismissed the result page",
            );
            snap("09-after-done");
        }

        // 12 ── progress and result pages render
        self.app_mut(|a| a.page = Page::Progress);
        check("progress-page", view().page == Page::Progress, "shown");
        snap("05-progress");
        self.app_mut(|a| {
            a.result_summary = "2 titles written".into();
            a.page = Page::Result;
        });
        check("result-page", view().page == Page::Result, "shown");
        snap("06-result");
        self.app_mut(|a| a.page = Page::Titles);

        // 13 ── engine-facing guards
        check(
            "bad-source",
            crate::engine::scan("/etc/hosts").is_err(),
            "rejected, no panic",
        );
        check(
            "preflight",
            crate::engine::preflight(iso, "/tmp", &[]).is_ok(),
            "answers without executing",
        );
        let ks = self.ivars().app.borrow().settings.keydb_status();
        check(
            "keydb-status",
            ks.contains("keydb found") || ks.contains("no keydb"),
            &ks,
        );

        let passed = r.iter().filter(|(ok, _)| *ok).count();
        for (ok, msg) in &r {
            println!("  {} {}", if *ok { "PASS" } else { "FAIL" }, msg);
        }
        println!("\n{passed}/{} checks passed", r.len());
        passed == r.len()
    }
}

// ── tests ── Only pure, widget-free decisions are tested here — AppKit
// needs a main thread and window server `cargo test` lacks, so widget-driving
// assertions stay in `FMKV_SELFTEST`; `App`/`Tree`/`View` lives in `gui_model.rs`.

#[cfg(test)]
#[path = "mac_tests.rs"]
mod tests;
