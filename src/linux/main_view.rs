//! The main window's content: the four pages the core switches between
//! (empty / titles / progress / result) over the log, in a vertical `GtkPaned` so the
//! log can be dragged taller or shorter. Built once per locale; `render` only assigns
//! `View` fields to it.
//!
//! The disc page, top to bottom: the details line, the four choosers in one row, the
//! title tree taking the remaining height, the output action bar. The ready screen: the
//! status page, a "Drives" list with one row per drive, and Open file or ISO.

use gtk4 as gtk;
use gtk4::prelude::*;
use gtk4::{gio, glib};
use libadwaita as adw;
use libadwaita::prelude::*;

use super::Shell;
use super::chooser::{self, Choice};
use super::pick_bar::{DetailsBar, PickBar};
use super::tree::TitleTree;
use crate::linux_glue::{self as glue, LogDelta, LogMemo};
use crate::ui::{Cmd, Effect, LogKind, LogLine, View};

use std::rc::Rc;

/// What was last painted — never model state, only "has this changed?".
#[derive(Default)]
pub(super) struct Memo {
    rows: Option<u64>,
    formats: String,
    /// The free-space line last shown.
    hint_shown: Option<String>,
    log: LogMemo,
    home: Option<(Vec<crate::ui::HomeDrive>, String, String)>,
    /// Whether the log was last laid out to take the spare height (`glue::log_fills`).
    log_fills: Option<bool>,
}

/// The log's height when the window opens, before any drag.
const LOG_HEIGHT: i32 = 120;

pub(super) struct MainView {
    shell: std::rc::Weak<Shell>,
    pub root: gtk::Box,
    pub(super) stack: gtk::Stack,
    /// The page over the log.
    paned: gtk::Paned,
    pub(super) pick_bar: PickBar,
    details_bar: DetailsBar,
    pub(super) tree: TitleTree,
    titles_scroll: gtk::ScrolledWindow,
    empty: adw::StatusPage,
    open_disc: gtk::Button,
    /// The ready screen's "Drives" list and the rows it holds, one per drive.
    pub(super) drives: adw::PreferencesGroup,
    pub(super) drive_rows: std::cell::RefCell<Vec<adw::ActionRow>>,
    out_entry: gtk::Entry,
    out_hint: gtk::Label,
    fmt_drop: Rc<Choice>,
    fmt_list: gtk::StringList,
    run_btn: gtk::Button,
    eject_btn: gtk::Button,
    info_vals: Vec<gtk::Label>,
    saving_cur: gtk::Label,
    cap_cur: gtk::Label,
    bar_cur: gtk::ProgressBar,
    all_row: gtk::Box,
    saving_all: gtk::Label,
    cap_all: gtk::Label,
    bar_all: gtk::ProgressBar,
    result: adw::StatusPage,
    pub(super) log_scroll: gtk::ScrolledWindow,
    pub(super) log_view: gtk::TextView,
    log_end: gtk::TextMark,
    tags: [gtk::TextTag; 3],
    /// On the process-wide StyleManager, so it must go with this view.
    dark_handler: std::cell::Cell<Option<glib::SignalHandlerId>>,
}

fn g(key: &str) -> String {
    crate::strings::get(key)
}

/// Round a panel with libadwaita's `card` (12px radius) and clip its child
/// to it, so a `view`-backed TextView/ColumnView can't square the corners.
pub(super) fn card(w: &impl IsA<gtk::Widget>) {
    w.add_css_class("card");
    w.set_overflow(gtk::Overflow::Hidden);
}

/// A titled section: `heading` label above a card, the libadwaita idiom
/// in place of a `GtkFrame` label.
fn section(title: &str, child: &impl IsA<gtk::Widget>) -> gtk::Box {
    let head = gtk::Label::new(Some(title));
    head.set_xalign(0.0);
    head.add_css_class("heading");
    let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
    body.append(child);
    card(&body);
    let b = gtk::Box::new(gtk::Orientation::Vertical, 6);
    b.append(&head);
    b.append(&body);
    b
}

fn padded_box(orientation: gtk::Orientation, spacing: i32) -> gtk::Box {
    let b = gtk::Box::new(orientation, spacing);
    b.set_margin_top(8);
    b.set_margin_bottom(8);
    b.set_margin_start(8);
    b.set_margin_end(8);
    b
}

/// A caption whose digits do not jiggle as they tick (tabular figures).
fn caption() -> gtk::Label {
    let l = gtk::Label::new(None);
    l.set_xalign(1.0);
    l.add_css_class("numeric");
    l
}

fn tag_index(kind: LogKind) -> usize {
    match kind {
        LogKind::Notice => 0,
        LogKind::Detail => 1,
        LogKind::Result => 2,
    }
}

/// Notice red / detail green like the macOS log, in the libadwaita palette's
/// light or dark shade so both stay readable.
fn paint_tags(tags: &[gtk::TextTag; 3], dark: bool) {
    let (red, green) = if dark {
        ("#ff7b63", "#8ff0a4")
    } else {
        ("#c01c28", "#1b8553")
    };
    tags[0].set_foreground(Some(red));
    tags[1].set_foreground(Some(green));
}

pub(super) fn build(shell: &Rc<Shell>) -> Rc<MainView> {
    let stack = gtk::Stack::new();
    stack.set_vhomogeneous(false);
    stack.set_transition_type(gtk::StackTransitionType::None);

    // ── empty page: the drives, one row each, then the ways in ──
    let open_disc = gtk::Button::with_label(&g("gui.btn.open_disc"));
    open_disc.add_css_class("pill");
    open_disc.add_css_class("suggested-action");
    let me = shell.clone();
    open_disc.connect_clicked(move |_| me.open_disc(true));
    let open_file = gtk::Button::with_label(&g("gui.btn.open_file"));
    open_file.add_css_class("pill");
    let me = shell.clone();
    open_file.connect_clicked(move |_| me.act(Cmd::Open));
    let open_folder = gtk::Button::with_label(&crate::strings::get_or(
        "gui.btn.open_folder",
        "Open folder…",
    ));
    open_folder.add_css_class("pill");
    let me = shell.clone();
    open_folder.connect_clicked(move |_| me.act(Cmd::OpenFolder));
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    buttons.set_halign(gtk::Align::Center);
    buttons.append(&open_disc);
    buttons.append(&open_file);
    buttons.append(&open_folder);
    let drives = adw::PreferencesGroup::builder()
        .title(crate::strings::get_or("gui.home.drives", "Drives"))
        .build();
    drives.set_visible(false);
    let home_actions = gtk::Box::new(gtk::Orientation::Vertical, 24);
    home_actions.append(&drives);
    home_actions.append(&buttons);
    let empty = adw::StatusPage::builder()
        .icon_name("media-optical-symbolic")
        .title(g("gui.page.empty_title"))
        .description(glib::markup_escape_text(&g("gui.page.empty_subtitle")))
        .child(&home_actions)
        .vexpand(true)
        .build();
    stack.add_named(&empty, Some(glue::page_name(crate::ui::Page::Empty)));

    // ── titles page: selection bar, tree, output ──
    let pick_bar = PickBar::new(shell);
    let details_bar = DetailsBar::new(shell);
    let me_sel = shell.clone();
    let me_tog = shell.clone();
    let tree = TitleTree::new(
        Rc::new(move |i| me_sel.select_row(i)),
        Rc::new(move |i| me_tog.toggle_row(i)),
    );

    let out_entry = gtk::Entry::new();
    out_entry.set_hexpand(true);
    out_entry.set_valign(gtk::Align::Center);
    // The bar has no room for a heading: the folder icon and the tooltip say what it is.
    out_entry.set_primary_icon_name(Some("folder-symbolic"));
    out_entry.set_tooltip_text(Some(&g("gui.group.output")));
    let me = shell.clone();
    out_entry.connect_changed(move |e| {
        if me.painting.get() {
            return;
        }
        let t = e.text().to_string();
        if me.app.borrow().output_dir != t {
            me.app.borrow_mut().output_dir = t;
        }
    });
    let browse = gtk::Button::with_label(&g("gui.btn.browse"));
    browse.set_tooltip_text(Some(&g("gui.panel.output_msg")));
    let me = shell.clone();
    browse.connect_clicked(move |_| me.act(Cmd::SetOutput));

    let fmt_list = gtk::StringList::new(&[]);
    let fmt_drop = Choice::new(&g("gui.set.default_output"), &fmt_list);
    let me = shell.clone();
    let list = fmt_list.clone();
    fmt_drop.connect_selected_notify(move |d| {
        if me.painting.get() {
            return;
        }
        let Some(label) = list.string(d.selected()) else {
            return;
        };
        let (disc, fit) = {
            let a = me.app.borrow();
            (!crate::ui::is_container(&a.source), a.fit())
        };
        if let Some(f) = crate::ui::format_from_label(&label, disc, fit) {
            me.act(Cmd::SetFormat(f));
        }
    });
    let eject_btn = gtk::Button::with_label(&g("gui.menu.eject"));
    let me = shell.clone();
    eject_btn.connect_clicked(move |_| me.act(Cmd::Eject));
    let run_btn = gtk::Button::with_label(&g("gui.btn.run_now"));
    run_btn.add_css_class("suggested-action");
    let me = shell.clone();
    run_btn.connect_clicked(move |_| me.act(Cmd::Run));

    let out_hint = gtk::Label::new(None);
    out_hint.add_css_class("dim-label");
    out_hint.add_css_class("caption");
    out_hint.add_css_class("numeric");
    out_hint.set_ellipsize(gtk::pango::EllipsizeMode::End);
    out_hint.set_max_width_chars(24);
    out_hint.set_valign(gtk::Align::Center);
    // The format chooser stays compact: one line while closed, a fixed column wide, and,
    // like the choosers over the tree, opening a popover below itself.
    fmt_drop.row.set_title_lines(1);
    fmt_drop.row.set_subtitle_lines(1);
    let fmt_column = chooser::surface(&fmt_drop.row);
    fmt_column.set_valign(gtk::Align::Start);
    fmt_column.set_size_request(260, -1);
    for b in [&browse, &eject_btn, &run_btn] {
        b.set_valign(gtk::Align::Center);
    }

    // ── the action bar: one line under the tree ──
    let out_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    out_row.append(&out_entry);
    out_row.append(&out_hint);
    out_row.append(&browse);
    out_row.append(&fmt_column);
    out_row.append(&eject_btn);
    out_row.append(&run_btn);

    let titles = gtk::Box::new(gtk::Orientation::Vertical, 8);
    titles.append(&details_bar.widget);
    titles.append(&pick_bar.widget);
    // The tree takes every pixel the rows above and the bar below leave.
    tree.widget.set_min_content_height(160);
    tree.widget.set_vexpand(true);
    titles.append(&tree.widget);
    titles.append(&out_row);
    titles.set_vexpand(true);
    // An open chooser can be taller than the window: the page scrolls then, and the tree
    // keeps its minimum.
    let titles_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&titles)
        .vexpand(true)
        .build();
    stack.add_named(
        &titles_scroll,
        Some(glue::page_name(crate::ui::Page::Titles)),
    );

    // ── progress page: Information, one or two bars, Cancel ──
    let info_grid = gtk::Grid::new();
    info_grid.set_column_spacing(12);
    info_grid.set_row_spacing(2);
    info_grid.set_margin_top(8);
    info_grid.set_margin_bottom(8);
    info_grid.set_margin_start(8);
    info_grid.set_margin_end(8);
    let mut info_vals = Vec::new();
    for (i, k) in crate::ui::InfoRows::labels().iter().enumerate() {
        let key = gtk::Label::new(Some(k));
        key.set_xalign(1.0);
        key.add_css_class("dim-label");
        let val = gtk::Label::new(None);
        val.set_xalign(0.0);
        val.set_hexpand(true);
        val.set_selectable(true);
        val.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        info_grid.attach(&key, 0, i as i32, 1, 1);
        info_grid.attach(&val, 1, i as i32, 1, 1);
        info_vals.push(val);
    }
    let bar_row = |saving: &gtk::Label, cap: &gtk::Label, bar: &gtk::ProgressBar| {
        let head = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        saving.set_xalign(0.0);
        saving.set_hexpand(true);
        head.append(saving);
        head.append(cap);
        let col = gtk::Box::new(gtk::Orientation::Vertical, 4);
        col.append(&head);
        col.append(bar);
        col
    };
    let (saving_cur, cap_cur, bar_cur) =
        (gtk::Label::new(None), caption(), gtk::ProgressBar::new());
    let (saving_all, cap_all, bar_all) =
        (gtk::Label::new(None), caption(), gtk::ProgressBar::new());
    let cur_row = bar_row(&saving_cur, &cap_cur, &bar_cur);
    let all_row = bar_row(&saving_all, &cap_all, &bar_all);
    let cancel = gtk::Button::with_label(&g("gui.btn.cancel"));
    cancel.add_css_class("destructive-action");
    cancel.set_halign(gtk::Align::End);
    let me = shell.clone();
    cancel.connect_clicked(move |_| me.act(Cmd::Cancel));
    let progress = gtk::Box::new(gtk::Orientation::Vertical, 12);
    progress.append(&section(&g("gui.group.information"), &info_grid));
    progress.append(&cur_row);
    progress.append(&all_row);
    progress.append(&cancel);
    stack.add_named(&progress, Some(glue::page_name(crate::ui::Page::Progress)));

    // ── result page ──
    let reveal = gtk::Button::with_label(&super::show_folder_label());
    reveal.add_css_class("pill");
    let me = shell.clone();
    reveal.connect_clicked(move |_| {
        let d = me.app.borrow().result_dir().to_string();
        me.perform(vec![Effect::Reveal(d)]);
    });
    let done = gtk::Button::with_label(&g("gui.btn.done"));
    done.add_css_class("pill");
    done.add_css_class("suggested-action");
    let me = shell.clone();
    done.connect_clicked(move |_| me.apply(|a| a.dismiss_result()));
    let result_btns = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    result_btns.set_halign(gtk::Align::Center);
    result_btns.append(&reveal);
    result_btns.append(&done);
    let result = adw::StatusPage::builder().child(&result_btns).build();
    result.add_css_class("compact");
    stack.add_named(&result, Some(glue::page_name(crate::ui::Page::Result)));

    // ── log ──
    let log_view = gtk::TextView::new();
    log_view.set_editable(false);
    log_view.set_cursor_visible(false);
    log_view.set_monospace(true);
    log_view.set_wrap_mode(gtk::WrapMode::WordChar);
    log_view.set_left_margin(8);
    log_view.set_right_margin(8);
    log_view.set_top_margin(6);
    log_view.set_bottom_margin(6);
    let buf = log_view.buffer();
    let tags = [
        gtk::TextTag::new(Some("notice")),
        gtk::TextTag::new(Some("detail")),
        gtk::TextTag::new(Some("result")),
    ];
    for t in &tags {
        buf.tag_table().add(t);
    }
    let style = adw::StyleManager::default();
    paint_tags(&tags, style.is_dark());
    let dark_tags = tags.clone();
    let dark_handler = style.connect_dark_notify(move |s| paint_tags(&dark_tags, s.is_dark()));
    let log_end = buf.create_mark(None, &buf.end_iter(), false);
    let log_scroll = gtk::ScrolledWindow::builder()
        .child(&log_view)
        .min_content_height(LOG_HEIGHT)
        .build();
    card(&log_scroll);
    log_scroll.set_margin_top(8);
    // Keep a single-line launch log visible at the top once the view maps (#110).
    let weak_scroll = log_scroll.downgrade();
    log_view.connect_map(move |tv| {
        if tv.buffer().line_count() <= 1 {
            if let Some(scroll) = weak_scroll.upgrade() {
                scroll.vadjustment().set_value(0.0);
            }
            tv.queue_draw();
        }
    });

    // The page over the log. Unmoved, the paned keeps the log at its own height and gives
    // the page the rest; a drag sets the split, and "Hide log" hides the log's side.
    let paned = gtk::Paned::builder()
        .orientation(gtk::Orientation::Vertical)
        .start_child(&stack)
        .end_child(&log_scroll)
        .resize_start_child(true)
        .resize_end_child(false)
        .shrink_start_child(false)
        .shrink_end_child(true)
        .vexpand(true)
        .build();

    let root = padded_box(gtk::Orientation::Vertical, 8);
    root.append(&paned);

    Rc::new(MainView {
        shell: Rc::downgrade(shell),
        root,
        stack,
        paned,
        pick_bar,
        details_bar,
        empty,
        open_disc,
        drives,
        drive_rows: std::cell::RefCell::default(),
        tree,
        titles_scroll,
        out_entry,
        out_hint,
        fmt_drop,
        fmt_list,
        run_btn,
        eject_btn,
        info_vals,
        saving_cur,
        cap_cur,
        bar_cur,
        all_row,
        saving_all,
        cap_all,
        bar_all,
        result,
        log_scroll,
        log_view,
        log_end,
        tags,
        dark_handler: std::cell::Cell::new(Some(dark_handler)),
    })
}

impl MainView {
    /// Disconnect from the shared StyleManager before this view is dropped.
    pub(super) fn detach(&self) {
        if let Some(id) = self.dark_handler.take() {
            adw::StyleManager::default().disconnect(id);
        }
    }

    /// Assign the view. Computes nothing the core already decided.
    pub(super) fn render(&self, v: &View, memo: &mut Memo) {
        self.stack.set_visible_child_name(glue::page_name(v.page));
        self.open_disc.set_visible(v.home_drives.is_empty());
        self.empty
            .set_title(&crate::ui::empty_heading(v.disc_present));
        self.empty
            .set_description(Some(&crate::ui::empty_description(v.disc_present)));
        let home = (
            v.home_drives.clone(),
            v.preferred_drive.clone(),
            v.startup_mode.clone(),
        );
        // Rebuilt whenever the core's drive list changes: the ready screen's watch lists the
        // drives again every couple of seconds, so an inserted or removed disc shows here.
        if memo.home.as_ref() != Some(&home) {
            for row in self.drive_rows.borrow_mut().drain(..) {
                self.drives.remove(&row);
            }
            for (index, drive) in v.home_drives.iter().enumerate() {
                let row = self.drive_row(index, drive, v);
                self.drives.add(&row);
                self.drive_rows.borrow_mut().push(row);
            }
            self.drives.set_visible(!v.home_drives.is_empty());
            memo.home = Some(home);
        }
        // Measured after the heading and drive rows above are set, so it is this view's
        // height: the log gives way, never the page, and its buttons stay in the top pane.
        let need = self
            .stack
            .visible_child()
            .map_or(0, |p| status_content_height(&p));
        self.stack.set_size_request(-1, need);
        // While ripping and on the result page the log takes the spare height; elsewhere the
        // page does and the log keeps its own. Re-laid out only when that changes, so a drag
        // holds until then.
        let log_fills = glue::log_fills(v.page);
        if memo.log_fills != Some(log_fills) {
            self.paned.set_resize_start_child(!log_fills);
            self.paned.set_resize_end_child(log_fills);
            self.paned.set_property("position-set", false);
            memo.log_fills = Some(log_fills);
        }
        self.log_scroll.set_visible(!v.log_hidden);

        let sig = glue::rows_sig(&v.title_rows);
        if memo.rows != Some(sig) {
            self.tree.rebuild(&v.title_rows);
            self.titles_scroll.vadjustment().set_value(0.0);
            memo.rows = Some(sig);
        } else {
            self.tree.sync_checks(&v.title_rows);
        }
        self.tree.sync_notes(&v.title_rows, &v.title_notes);
        self.pick_bar.render(v.pick.as_ref(), v.details.as_ref());
        self.details_bar.render(v.details.as_ref());

        if self.out_entry.text() != v.output_dir {
            self.out_entry.set_text(&v.output_dir);
        }
        // Set only when the line changes; the core measures it off this thread.
        if memo.hint_shown.as_deref() != Some(v.free_space_line.as_str()) {
            self.out_hint.set_text(&v.free_space_line);
            memo.hint_shown = Some(v.free_space_line.clone());
        }
        self.run_btn.set_sensitive(v.can_run);
        self.eject_btn.set_visible(v.eject_visible);

        let labels = glue::flat_format_labels(&v.formats);
        let fsig = labels.join("\n");
        if memo.formats != fsig {
            let rows: Vec<&str> = labels.iter().map(String::as_str).collect();
            self.fmt_list.splice(0, self.fmt_list.n_items(), &rows);
            memo.formats = fsig;
        }
        let want = crate::ui::format_label(&v.format);
        let idx = labels.iter().position(|l| *l == want).unwrap_or(0) as u32;
        if self.fmt_drop.selected() != idx {
            self.fmt_drop.set_selected(idx);
        }

        if let Some(info) = &v.info {
            for (l, val) in self.info_vals.iter().zip(info.iter()) {
                l.set_text(val);
            }
        }
        self.saving_cur.set_text(&v.saving_current);
        self.cap_cur.set_text(&v.caption_current);
        self.bar_cur
            .set_fraction((v.bar_current / 100.0).clamp(0.0, 1.0));
        self.all_row.set_visible(v.show_overall_bar);
        self.saving_all.set_text(&v.saving_overall);
        self.cap_all.set_text(&v.caption_overall);
        self.bar_all
            .set_fraction((v.bar_overall / 100.0).clamp(0.0, 1.0));

        self.result.set_title(&v.result_heading);
        self.result
            .set_description(Some(&glib::markup_escape_text(&v.result_summary)));

        self.render_log(&v.log, v.log_first, memo);
    }

    /// One ready-screen drive: its model over `path · status`, an optical-drive icon, Open
    /// (only with a disc in it), and a menu with "Use at startup" and "Eject".
    fn drive_row(&self, index: usize, drive: &crate::ui::HomeDrive, v: &View) -> adw::ActionRow {
        use crate::strings::get_or;
        let (title, subtitle) = crate::ui::home_drive_lines(drive);
        let row = adw::ActionRow::builder()
            .title(title)
            .subtitle(subtitle)
            .use_markup(false)
            .build();
        row.add_prefix(&gtk::Image::from_icon_name("media-optical-symbolic"));

        // An empty tray has nothing to open. A drive whose status could not be read keeps
        // Open, so a failed presence check never locks the user out of the drive.
        let loaded = drive.present != Some(false);
        let open = gtk::Button::with_label(&get_or("gui.home.open", "Open"));
        open.set_valign(gtk::Align::Center);
        open.set_sensitive(loaded);
        let shell = self.shell.clone();
        open.connect_clicked(move |_| {
            if let Some(shell) = shell.upgrade() {
                let source = shell.app.borrow().home_drive_source(index);
                if let Some(source) = source {
                    shell.open_path(&source);
                }
            }
        });
        row.add_suffix(&open);

        let actions = gio::SimpleActionGroup::new();
        let prefer = gio::SimpleAction::new("use-startup", None);
        prefer.set_enabled(crate::ui::can_prefer_home_drive(
            &v.startup_mode,
            &v.preferred_drive,
            &drive.display,
        ));
        let shell = self.shell.clone();
        prefer.connect_activate(move |_, _| {
            if let Some(shell) = shell.upgrade() {
                shell.apply(|a| a.prefer_home_drive(index));
            }
        });
        actions.add_action(&prefer);
        let eject = gio::SimpleAction::new("eject", None);
        eject.set_enabled(loaded);
        let shell = self.shell.clone();
        eject.connect_activate(move |_, _| {
            if let Some(shell) = shell.upgrade() {
                shell.apply(|a| a.eject_home_drive(index));
            }
        });
        actions.add_action(&eject);
        row.insert_action_group("drive", Some(&actions));

        let menu = gio::Menu::new();
        menu.append(
            Some(&get_or("gui.home.use_startup", "Use at startup")),
            Some("drive.use-startup"),
        );
        menu.append(
            Some(&get_or("gui.home.eject", "Eject")),
            Some("drive.eject"),
        );
        let more = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .menu_model(&menu)
            .valign(gtk::Align::Center)
            .tooltip_text(get_or("gui.home.drive_actions", "Drive actions"))
            .build();
        more.add_css_class("flat");
        row.add_suffix(&more);
        row
    }

    fn append_log(&self, lines: &[LogLine]) {
        let buf = self.log_view.buffer();
        for l in lines {
            let mut end = buf.end_iter();
            // Separate lines without a trailing newline so a 1-line log has no blank row.
            if buf.char_count() > 0 {
                buf.insert(&mut end, "\n");
            }
            buf.insert_with_tags(&mut end, &l.text, &[&self.tags[tag_index(l.kind)]]);
        }
    }

    // Append while `log_first` holds, rebuild when a trim or clear moved it,
    // and keep the newest line in view either way.
    fn render_log(&self, log: &[LogLine], log_first: u64, memo: &mut Memo) {
        let now = LogMemo {
            first: log_first,
            len: log.len(),
        };
        // Rebuilding/relocalizing the GTK buffer can empty it without changing
        // the model memo. Repaint then, even when the normal delta is Same.
        let buffer_empty = self.log_view.buffer().char_count() == 0;
        let delta = if buffer_empty && !log.is_empty() {
            LogDelta::Rewrite
        } else {
            glue::log_delta(&memo.log, &now)
        };
        match delta {
            LogDelta::Same => return,
            LogDelta::Append(from) => self.append_log(&log[from..]),
            LogDelta::Rewrite => {
                self.log_view.buffer().set_text("");
                self.append_log(log);
            }
        }
        memo.log = now;
        self.log_view.queue_draw();
        if log.len() <= 1 {
            self.log_scroll.vadjustment().set_value(0.0);
            let scroll = self.log_scroll.clone();
            let tv = self.log_view.clone();
            glib::idle_add_local_once(move || {
                scroll.vadjustment().set_value(0.0);
                tv.queue_draw();
            });
        } else {
            let tv = self.log_view.clone();
            let mark = self.log_end.clone();
            glib::idle_add_local_once(move || tv.scroll_to_mark(&mark, 0.0, false, 0.0, 1.0));
        }
    }
}

/// A status page scrolls its content internally, so its own minimum height ignores the
/// content. This is the content's height, which the paned must keep for the page.
fn status_content_height(page: &gtk::Widget) -> i32 {
    if !page.is::<adw::StatusPage>() {
        return 0;
    }
    let content = page
        .first_child()
        .and_then(|w| w.downcast::<gtk::ScrolledWindow>().ok())
        .and_then(|s| s.child())
        .and_then(|v| v.downcast::<gtk::Viewport>().ok())
        .and_then(|v| v.child());
    let width = if page.width() > 0 { page.width() } else { -1 };
    content.map_or(0, |c| c.measure(gtk::Orientation::Vertical, width).1 + 24)
}
