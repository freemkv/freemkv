//! Settings as an `AdwPreferencesWindow`: the same five tabs and fields as
//! the macOS/Windows Settings windows, read back by the same keys. GNOME
//! preference windows have no OK/Cancel, so the form is committed when the
//! window closes (only if something changed); the interface language applies
//! the moment it is picked, as on the other shells.

use gtk4 as gtk;
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use super::Shell;
use super::chooser::{self, Choice};
use crate::linux_glue::{self as glue, row_title};
use crate::ui::Cmd;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// A multi-select language picker: a popover field with one tick per
/// language. The stored string lives on the picker, so nothing reaches
/// `Settings` until the window commits.
struct LangRow {
    row: chooser::Field,
    value: RefCell<String>,
    checks: RefCell<Vec<(String, gtk::CheckButton)>>,
    painting: Cell<bool>,
}

impl LangRow {
    fn new(title: &str) -> Rc<Self> {
        let row = chooser::Field::new(&row_title(title));
        Rc::new(LangRow {
            row,
            value: RefCell::new(String::new()),
            checks: RefCell::new(Vec::new()),
            painting: Cell::new(false),
        })
    }

    fn add_code(self: &Rc<Self>, code: &str) {
        let cb = gtk::CheckButton::new();
        // Plain text: an unknown stored tag is shown verbatim, `&` and all.
        let r = chooser::option(&crate::ui::lang_display_name(code), &cb);
        let weak = Rc::downgrade(self);
        let c = code.to_string();
        cb.connect_toggled(move |_| {
            let Some(me) = weak.upgrade() else { return };
            if me.painting.get() {
                return;
            }
            let next = crate::ui::lang_toggle(&me.value.borrow(), &c);
            me.set(&next);
        });
        self.row.add_row(&r);
        self.checks.borrow_mut().push((code.to_string(), cb));
    }

    fn set(self: &Rc<Self>, stored: &str) {
        for code in glue::lang_picker_codes(stored) {
            let known = self
                .checks
                .borrow()
                .iter()
                .any(|(c, _)| c.eq_ignore_ascii_case(&code));
            if !known {
                self.add_code(&code);
            }
        }
        *self.value.borrow_mut() = stored.to_string();
        self.row.set_subtitle(&crate::ui::lang_summary(stored));
        self.painting.set(true);
        for (code, cb) in self.checks.borrow().iter() {
            cb.set_active(crate::ui::lang_is_selected(stored, code));
        }
        self.painting.set(false);
    }
}

pub(super) struct Prefs {
    window: adw::PreferencesWindow,
    entries: Vec<(&'static str, adw::EntryRow)>,
    switches: Vec<(&'static str, adw::SwitchRow)>,
    combos: Vec<(&'static str, Rc<Choice>)>,
    langs: Vec<(&'static str, Rc<LangRow>)>,
    keydb_row: adw::ActionRow,
    /// Test was pressed: the key-service verdict is toasted when it lands.
    awaiting_verdict: Cell<bool>,
    /// Likewise for the TMDB key test.
    awaiting_tmdb: Cell<bool>,
}

/// Collects rows while the pages are built, so the form can be read back by
/// key — a row missing from here would be write-only.
#[derive(Default)]
struct Form {
    entries: Vec<(&'static str, adw::EntryRow)>,
    switches: Vec<(&'static str, adw::SwitchRow)>,
    combos: Vec<(&'static str, Rc<Choice>)>,
    langs: Vec<(&'static str, Rc<LangRow>)>,
}

fn g(key: &str) -> String {
    crate::strings::get(key)
}

/// A settings section: a heading (catalog key) over its rows, as GNOME apps lay
/// them out, with an optional note under the heading.
fn group(title: &str, desc: Option<&str>) -> adw::PreferencesGroup {
    let grp = adw::PreferencesGroup::new();
    grp.set_title(&glib::markup_escape_text(&g(title)));
    if let Some(d) = desc {
        grp.set_description(Some(&glib::markup_escape_text(d)));
    }
    grp
}

impl Form {
    fn entry(
        &mut self,
        grp: &adw::PreferencesGroup,
        key: &'static str,
        label: &str,
    ) -> adw::EntryRow {
        let r = adw::EntryRow::builder().title(row_title(label)).build();
        grp.add(&r);
        self.entries.push((key, r.clone()));
        r
    }

    fn secret(&mut self, grp: &adw::PreferencesGroup, key: &'static str, label: &str) {
        let r = adw::PasswordEntryRow::builder()
            .title(row_title(label))
            .build();
        grp.add(&r);
        self.entries.push((key, r.upcast()));
    }

    fn switch(&mut self, grp: &adw::PreferencesGroup, key: &'static str, label: &str) {
        let r = adw::SwitchRow::builder().title(row_title(label)).build();
        grp.add(&r);
        self.switches.push((key, r));
    }

    fn combo(&mut self, grp: &adw::PreferencesGroup, key: &'static str, label: &str) -> Rc<Choice> {
        let labels: Vec<String> = glue::settings_options(key)
            .into_iter()
            .map(|(_, l)| l)
            .collect();
        let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
        let r = Choice::new(&row_title(label), &gtk::StringList::new(&refs));
        r.row.set_widget_name(key);
        grp.add(&r.row.row);
        self.combos.push((key, r.clone()));
        r
    }

    fn langs(&mut self, grp: &adw::PreferencesGroup, key: &'static str, label: &str) {
        let l = LangRow::new(label);
        l.row.set_widget_name(key);
        grp.add(&l.row.row);
        self.langs.push((key, l));
    }

    /// A text row with a chooser button that fills it: a folder for the
    /// destination, any file for the keydb.
    fn path(
        &mut self,
        shell: &Rc<Shell>,
        grp: &adw::PreferencesGroup,
        key: &'static str,
        label: &str,
        folder: bool,
    ) {
        let r = self.entry(grp, key, label);
        let btn = gtk::Button::from_icon_name(if folder {
            "folder-open-symbolic"
        } else {
            "document-open-symbolic"
        });
        btn.set_valign(gtk::Align::Center);
        btn.add_css_class("flat");
        let title = if folder {
            g("gui.panel.output_msg")
        } else {
            row_title(&g("gui.set.keydb_path"))
        };
        btn.set_tooltip_text(Some(&title));
        let me = shell.clone();
        let target = r.downgrade();
        btn.connect_clicked(move |_| {
            let Some(t) = target.upgrade() else { return };
            let initial = if folder {
                t.text().to_string()
            } else {
                String::new()
            };
            me.pick(folder, &title, false, &initial, move |p| t.set_text(&p));
        });
        r.add_suffix(&btn);
    }
}

/// `name` is the tab's catalog key, not its (translated) title, so a language
/// switch can reopen the same tab.
fn page(name: &str, icon: &str, groups: &[adw::PreferencesGroup]) -> adw::PreferencesPage {
    let p = adw::PreferencesPage::builder()
        .title(g(name))
        .name(name)
        .icon_name(icon)
        .build();
    for grp in groups {
        p.add(grp);
    }
    p
}

/// Open Settings, rebuilt fresh from `st` (the core's form) so it is always in
/// the current language. `page` reopens on a given tab (the language switch).
pub(super) fn show(shell: &Rc<Shell>, st: &crate::settings::Settings, page_name: Option<String>) {
    if let Some(p) = shell.prefs.borrow().as_ref() {
        p.window.present();
        return;
    }
    let window = adw::PreferencesWindow::builder()
        .title(g("gui.win.settings"))
        .transient_for(&shell.window)
        .modal(true)
        .destroy_with_parent(true)
        .search_enabled(false)
        .default_width(760)
        .default_height(640)
        .build();
    let mut f = Form::default();

    // ── Output
    let o1 = group("gui.set.group_files", None);
    f.combo(&o1, "container", &g("gui.set.default_output"));
    f.path(shell, &o1, "dest_dir", &g("gui.set.default_dest"), true);
    f.entry(&o1, "filename_template", &g("gui.set.filename_template"));
    f.switch(
        &o1,
        "organize_library",
        &crate::strings::get_or(
            "gui.set.organize_library",
            "Organize into Movies/TV folders",
        ),
    );
    f.combo(&o1, "startup_mode", &g("gui.set.startup_mode"));
    f.entry(&o1, "preferred_drive", &g("gui.set.preferred_drive"));
    // TMDB gets its own section: key, matching switch, key test, and the notice it asks for.
    let tmdb = crate::ui::tmdb_labels();
    let o3 = adw::PreferencesGroup::builder()
        .title("TMDB")
        .description(glib::markup_escape_text(&tmdb.credit))
        .build();
    f.secret(&o3, "tmdb_api_key", &g("gui.set.tmdb_api_key"));
    f.switch(&o3, "tmdb_auto", &tmdb.auto);
    let tmdb_row = adw::ActionRow::builder()
        .title(&tmdb.test)
        .activatable(true)
        .build();
    tmdb_row.add_suffix(&gtk::Image::from_icon_name(
        "network-transmit-receive-symbolic",
    ));
    o3.add(&tmdb_row);
    let o2 = group("gui.set.group_after_rip", None);
    f.switch(&o2, "keep_iso", &g("gui.set.keep_iso"));
    f.switch(&o2, "auto_eject", &g("gui.set.auto_eject"));
    f.switch(
        &o2,
        "notify_when_rip_finished",
        &crate::strings::get_or(
            "gui.set.notify_when_rip_finished",
            "Notify when a rip finishes",
        ),
    );
    window.add(&page(
        "gui.tab.output",
        "folder-videos-symbolic",
        &[o1, o2, o3],
    ));

    // ── Selection
    let s1 = group("gui.set.group_titles", Some(&g("gui.set.min_length_note")));
    f.combo(&s1, "selection", &g("gui.set.default_selection"));
    f.entry(&s1, "min_title_secs", &g("gui.set.min_length"));
    let s2 = group(
        "gui.set.group_languages",
        Some(&g("gui.set.lang_prefs_note")),
    );
    f.entry(
        &s2,
        "presentation_language",
        &crate::ui::presentation_language_label(),
    );
    f.langs(&s2, "audio_langs", &g("gui.set.audio_langs"));
    f.combo(
        &s2,
        "default_audio_language",
        &crate::ui::default_audio_language_label(),
    );
    f.langs(&s2, "sub_langs", &g("gui.set.sub_langs"));
    f.langs(&s2, "forced_sub_langs", &g("gui.set.forced_sub_langs"));
    f.switch(
        &s2,
        "persist_stream_preferences",
        &crate::strings::get_or(
            "gui.set.persist_stream_preferences",
            "Remember title, audio and subtitle choices",
        ),
    );
    window.add(&page(
        "gui.tab.selection",
        "object-select-symbolic",
        &[s1, s2],
    ));

    // ── Recovery
    let r1 = group(
        "gui.set.group_recovery",
        Some(&g("gui.set.abort_lost_note")),
    );
    f.combo(&r1, "rip_mode", &g("gui.set.rip_mode"));
    f.entry(&r1, "max_passes", &g("gui.set.max_passes"));
    f.entry(&r1, "abort_lost_secs", &g("gui.set.abort_lost"));
    let r2 = group("gui.set.group_raw", Some(&g("gui.set.raw_note")));
    f.switch(&r2, "raw", &g("gui.set.keep_encrypted"));
    let r3 = group("gui.set.group_existing", None);
    f.switch(&r3, "force", &g("gui.set.overwrite"));
    window.add(&page(
        "gui.tab.recovery",
        "media-optical-symbolic",
        &[r1, r2, r3],
    ));

    // ── Keys
    let k1 = group("gui.set.group_key_source", None);
    f.combo(&k1, "key_source", &g("gui.set.key_source"));
    let k2 = group("gui.set.group_keydb", None);
    f.path(shell, &k2, "keydb_path", &g("gui.set.keydb_path"), false);
    f.entry(&k2, "keydb_url", &g("gui.set.keydb_url"));
    let keydb_row = adw::ActionRow::builder()
        .title(g("gui.set.update_keydb"))
        .subtitle(glib::markup_escape_text(&st.keydb_status()))
        .activatable(true)
        .build();
    keydb_row.add_suffix(&gtk::Image::from_icon_name("folder-download-symbolic"));
    k2.add(&keydb_row);
    let k3 = group("gui.set.group_key_service", None);
    f.entry(&k3, "keyserver_url", &g("gui.set.keyserver_url"));
    f.secret(&k3, "keyserver_token", &g("gui.set.keyserver_token"));
    let test_row = adw::ActionRow::builder()
        .title(g("gui.set.test_connection"))
        .activatable(true)
        .build();
    test_row.add_suffix(&gtk::Image::from_icon_name(
        "network-transmit-receive-symbolic",
    ));
    k3.add(&test_row);
    window.add(&page(
        "gui.tab.keys",
        "dialog-password-symbolic",
        &[k1, k2, k3],
    ));

    // ── Advanced
    let a1 = group("gui.set.group_interface", None);
    let language = f.combo(&a1, "language", &g("gui.set.language"));
    let a2 = group(
        "gui.set.group_performance",
        Some(&g("gui.set.decrypt_threads_note")),
    );
    f.entry(&a2, "decrypt_threads", &g("gui.set.decrypt_threads"));
    let a3 = group("gui.set.group_logging", None);
    f.combo(&a3, "log_level", &g("gui.set.log_detail"));
    let log_row = adw::ActionRow::builder()
        .title(row_title(&crate::ui::show_log_file_label()))
        .activatable(true)
        .build();
    log_row.add_suffix(&gtk::Image::from_icon_name("folder-open-symbolic"));
    a3.add(&log_row);
    window.add(&page(
        "gui.tab.advanced",
        "preferences-system-symbolic",
        &[a1, a2, a3],
    ));

    let prefs = Rc::new(Prefs {
        window: window.clone(),
        entries: f.entries,
        switches: f.switches,
        combos: f.combos,
        langs: f.langs,
        keydb_row: keydb_row.clone(),
        awaiting_verdict: Cell::new(false),
        awaiting_tmdb: Cell::new(false),
    });
    prefs.populate(st);
    let v = shell.app.borrow().view();
    prefs.paint_keydb(v.keydb_note.as_deref(), v.keydb_busy);
    if let Some(name) = page_name {
        window.set_visible_page_name(&name);
    }

    // Weak: the form owns the rows that own these handlers.
    let on = |f: fn(&Prefs, &Rc<Shell>)| {
        let (me, p) = (shell.clone(), Rc::downgrade(&prefs));
        move || {
            if let Some(p) = p.upgrade() {
                f(&p, &me);
            }
        }
    };
    let update = on(Prefs::update_keydb);
    keydb_row.connect_activated(move |_| update());
    let test = on(Prefs::test_keyserver);
    test_row.connect_activated(move |_| test());
    // The form first, so a Log detail just picked counts.
    let show_log = on(|p, me| {
        p.commit(me);
        me.act(Cmd::ShowLogFile);
    });
    log_row.connect_activated(move |_| show_log());
    let test = on(|p, me| {
        p.awaiting_tmdb.set(true);
        me.act(Cmd::TestTmdb(p.field("tmdb_api_key")));
    });
    tmdb_row.connect_activated(move |_| test());
    // A text field commits on Enter and when focus leaves it, through the
    // same `commit` as closing, which writes only when something changed.
    // Focus also leaves while the window is torn down; that is not an edit.
    for (_, r) in &prefs.entries {
        let entered = on(|p, me| {
            p.commit(me);
            gtk::prelude::GtkWindowExt::set_focus(&p.window, None::<&gtk::Widget>);
        });
        r.connect_entry_activated(move |_| entered());
        let focus = gtk::EventControllerFocus::new();
        let left = on(|p, me| {
            if p.window.is_visible() {
                p.commit(me);
            }
        });
        focus.connect_leave(move |_| left());
        r.add_controller(focus);
    }
    // Blank space has no focus target of its own. Finish editing there too,
    // without claiming the gesture: buttons and other fields still receive it.
    let click = gtk::GestureClick::new();
    click.set_button(1);
    click.set_propagation_phase(gtk::PropagationPhase::Capture);
    let p = Rc::downgrade(&prefs);
    click.connect_pressed(move |_, _, x, y| {
        let Some(p) = p.upgrade() else { return };
        let focused = gtk::prelude::GtkWindowExt::focus(&p.window);
        let editing = focused.is_some_and(|w| in_entry_row(&w));
        let target = p.window.pick(x, y, gtk::PickFlags::DEFAULT);
        if editing && !target.is_some_and(|w| in_entry_row(&w)) {
            gtk::prelude::GtkWindowExt::set_focus(&p.window, None::<&gtk::Widget>);
        }
    });
    prefs.window.add_controller(click);
    // Connected after `populate`, so filling the form is not a language pick.
    let (me, p) = (Rc::downgrade(shell), Rc::downgrade(&prefs));
    language.connect_selected_notify(move |_| {
        let (me, p) = (me.clone(), p.clone());
        // Deferred: the rebuild destroys the row whose signal is running.
        glib::idle_add_local_once(move || {
            if let (Some(me), Some(p)) = (me.upgrade(), p.upgrade()) {
                p.apply_language(&me);
            }
        });
    });
    let close = on(|p, me| {
        p.commit(me);
        me.prefs.borrow_mut().take();
    });
    window.connect_close_request(move |_| {
        close();
        glib::Propagation::Proceed
    });

    *shell.prefs.borrow_mut() = Some(prefs);
    window.present();
}

fn in_entry_row(widget: &gtk::Widget) -> bool {
    let mut at = Some(widget.clone());
    while let Some(widget) = at {
        if widget.is::<adw::EntryRow>() {
            return true;
        }
        at = widget.parent();
    }
    false
}

impl Prefs {
    pub(super) fn window(&self) -> gtk::Window {
        self.window.clone().upcast()
    }

    pub(super) fn populate(&self, st: &crate::settings::Settings) {
        for (k, r) in &self.entries {
            r.set_text(&st.get(k));
        }
        for (k, r) in &self.switches {
            r.set_active(st.get_bool(k));
        }
        for (k, r) in &self.combos {
            r.set_selected(glue::option_index(&glue::settings_options(k), &st.get(k)));
        }
        for (k, l) in &self.langs {
            l.set(&st.get(k));
        }
    }

    /// Every control back into `st` — canonical values, never labels.
    fn read_form(&self, st: &mut crate::settings::Settings) {
        for (k, r) in &self.entries {
            st.set(k, r.text().to_string());
        }
        for (k, r) in &self.switches {
            st.set_bool(k, r.is_active());
        }
        for (k, r) in &self.combos {
            let opts = glue::settings_options(k);
            if let Some((canon, _)) = opts.get(r.selected() as usize) {
                st.set(k, (*canon).to_string());
            }
        }
        for (k, l) in &self.langs {
            st.set(k, l.value.borrow().clone());
        }
    }

    fn field(&self, key: &str) -> String {
        self.entries
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, r)| r.text().to_string())
            .unwrap_or_default()
    }

    /// Commit the form to the core, which applies it at once and saves only
    /// what changed.
    pub(super) fn commit(&self, shell: &Rc<Shell>) {
        let mut edited = shell.app.borrow().settings_form().clone();
        self.read_form(&mut edited);
        shell.act(Cmd::CommitSettings(Box::new(edited)));
        // A refused value (an unknown presentation language) shows the kept one again.
        let base = shell.app.borrow().settings_form().clone();
        for (k, r) in &self.entries {
            let kept = base.get(k);
            if r.text() != kept.as_str() {
                r.set_text(&kept);
            }
        }
    }

    /// The language applies at once: commit, swap the catalog, rebuild the
    /// main window, and reopen Settings on the same tab — now translated.
    fn apply_language(self: &Rc<Self>, shell: &Rc<Shell>) {
        let tab = self.window.visible_page_name().map(|s| s.to_string());
        self.commit(shell);
        let lang = shell.app.borrow().settings.language.clone();
        // The LIVE switch; "auto" makes freemkv-i18n re-detect from the
        // environment, exactly as the CLI and the startup path do.
        crate::strings::set_locale(crate::ui::locale_code(&lang));
        self.window.close();
        shell.relocalize();
        let form = shell.app.borrow().settings_form().clone();
        show(shell, &form, tab);
    }

    fn toast(&self, text: &str) {
        self.window
            .add_toast(adw::Toast::new(&glib::markup_escape_text(text)));
    }

    // The core tests the live URL and token off the UI thread and logs its verdict; `paint_keyserver` toasts it here too once it lands.
    fn test_keyserver(&self, shell: &Rc<Shell>) {
        self.awaiting_verdict.set(true);
        shell.act(Cmd::TestKeyserver {
            url: self.field("keyserver_url"),
            token: self.field("keyserver_token"),
        });
    }

    /// Toast the verdict of the Test pressed in this window, once it lands.
    pub(super) fn paint_keyserver(&self, verdict: Option<&str>) {
        if let Some(text) = verdict.filter(|_| self.awaiting_verdict.get()) {
            self.awaiting_verdict.set(false);
            self.toast(text);
        }
    }

    /// Toast the verdict of the TMDB key test pressed in this window, once it lands.
    pub(super) fn paint_tmdb_key(&self, verdict: Option<&str>) {
        if let Some(text) = verdict.filter(|_| self.awaiting_tmdb.get()) {
            self.awaiting_tmdb.set(false);
            self.toast(text);
        }
    }

    /// Download the keydb from the LIVE fields (works before the window is
    /// closed); the core runs it and reports through the view.
    fn update_keydb(&self, shell: &Rc<Shell>) {
        let url = self.field("keydb_url");
        let path = self.field("keydb_path");
        shell.act(Cmd::UpdateKeydb { url, path });
    }

    /// The Keys row from the view: the update's note (else the status it was
    /// built with), insensitive while one runs.
    pub(super) fn paint_keydb(&self, note: Option<&str>, busy: bool) {
        if let Some(text) = note {
            let escaped = glib::markup_escape_text(text);
            if self.keydb_row.subtitle().as_deref() != Some(escaped.as_str()) {
                self.keydb_row.set_subtitle(&escaped);
            }
        }
        self.keydb_row.set_sensitive(!busy);
    }
}
