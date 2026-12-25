//! qa's GUI gate on the GTK shell (`crate::gui_gate`), run by a debug build with
//! `FMKV_GATE=<dir>` over the source `FMKV_OPEN` opened: the disc page's layout (the tree's
//! share of the height, the four choosers in one row), the title tree's Length and Size
//! columns, the ready screen's drive rows, and the Settings path and dropdowns, measured in
//! the widgets themselves and checked for ink in a render of the real window. Writes
//! `<dir>/gate.txt` and the captures (`disc-page.png` and `home-drives.png` among them), then
//! takes the review tour (`gate_tour`) and exits with the verdict.

use gtk4 as gtk;
use gtk4::prelude::*;
use gtk4::{gdk, glib};
use libadwaita as adw;
use libadwaita::prelude::*;

use super::Shell;
use crate::gui_gate::{Gate, LONG_DEST, Region, has_ink};
use crate::ui::{Cmd, Page};

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

/// How long a step waits for GTK to lay out and draw before it measures.
const SETTLE: Duration = Duration::from_millis(800);

/// Wait (up to a minute) for the fixture's scan, then run the gate.
pub(super) fn start(shell: &Rc<Shell>, dir: String) {
    // The same pixels on every run, for the screenshot diff: a steady caret, no transitions.
    if let Some(s) = gtk::Settings::default() {
        s.set_gtk_cursor_blink(false);
        s.set_gtk_enable_animations(false);
    }
    let me = shell.clone();
    let mut waited = Duration::ZERO;
    glib::timeout_add_local(Duration::from_millis(200), move || {
        waited += Duration::from_millis(200);
        if me.app.borrow().view().page != Page::Titles && waited < Duration::from_secs(60) {
            return glib::ControlFlow::Continue;
        }
        let (me, dir) = (me.clone(), dir.clone());
        // Its free space is measured off this thread; the render below shows the answer.
        me.app_mut(|a| a.output_dir = crate::gui_gate::REVIEW_DEST.into());
        // Repaint with that folder first, so the settle below covers the redraw.
        me.render();
        // The disc page as it opens, log and all, before anything is moved for a check.
        settle(SETTLE, move || {
            let _ = std::fs::create_dir_all(&dir);
            register_app_icon(&dir);
            let g = Rc::new(RefCell::new(Gate::default()));
            disc_page(&me, &dir, &mut g.borrow_mut());
            // Give both fixture titles room before checking their rendered cells.
            let log_visible = !me.app.borrow().view().log_hidden;
            if log_visible {
                me.act(Cmd::ToggleLog);
            }
            if let Some(main) = me.main.borrow().as_ref() {
                scroll_to(main.tree.widget.upcast_ref());
            }
            settle(SETTLE, move || run(&me, dir, g));
        });
        glib::ControlFlow::Break
    });
}

/// The disc page's layout (#98): the title tree takes at least half the window's content
/// height, and the Kind, Titles, Audio and Subtitles choosers share one row at one width.
/// Captured as `disc-page.png`.
fn disc_page(shell: &Rc<Shell>, dir: &str, g: &mut Gate) {
    let Some(main) = shell.main.borrow().clone() else {
        g.check("disc-page-present", false, "no main view");
        return;
    };
    let win: gtk::Widget = shell.window.clone().upcast();
    let content = shell.toast_overlay.height();
    let tree = main.tree.widget.height();
    g.check(
        "disc-tree-fills-page",
        content > 0 && tree * 2 >= content,
        format!("title tree {tree}px of {content}px window content"),
    );
    let mut columns = Vec::new();
    let mut child = main.pick_bar.row.first_child();
    while let Some(c) = child {
        if c.is_mapped()
            && let Some(b) = c.compute_bounds(&win)
        {
            columns.push((b.y(), b.width()));
        }
        child = c.next_sibling();
    }
    let ys: Vec<f32> = columns.iter().map(|c| c.0).collect();
    let widths: Vec<f32> = columns.iter().map(|c| c.1).collect();
    g.check(
        "disc-choosers-one-row",
        columns.len() == 4 && within(&ys, 1.0),
        format!("{} choosers, (y, width) {columns:?}", columns.len()),
    );
    g.check(
        "disc-choosers-equal-width",
        columns.len() == 4 && within(&widths, 2.0),
        format!("{} choosers, (y, width) {columns:?}", columns.len()),
    );
    save(&win, &format!("{dir}/disc-page.png"), g);
}

// Every value within `slack` of the first.
fn within(values: &[f32], slack: f32) -> bool {
    values
        .first()
        .is_some_and(|first| values.iter().all(|v| (v - first).abs() <= slack))
}

/// The ready screen (#102) with three drives (a disc, empty, status unknown): one
/// `AdwActionRow` per drive in the Drives list. Captured as `home-drives.png`; the disc page
/// is put back afterwards.
fn home_page(shell: &Rc<Shell>, dir: String, g: Rc<RefCell<Gate>>, done: Box<dyn FnOnce()>) {
    let drives = crate::gui_gate::fake_drives();
    let want = drives.len();
    let want_ready = crate::ui::ready_line();
    let (page, log_hidden, saved_log, saved_log_first) = {
        let a = shell.app.borrow();
        (
            a.page,
            a.log_hidden,
            std::sync::Arc::clone(&a.log),
            a.log_first,
        )
    };
    // The ready screen with its single-line launch log, as it opens (#110).
    if log_hidden {
        shell.act(Cmd::ToggleLog);
    }
    shell.app_mut(|a| {
        a.page = Page::Empty;
        a.home_drives = drives;
        a.log = std::sync::Arc::new(vec![crate::ui::LogLine {
            kind: crate::ui::LogKind::Result,
            text: want_ready.clone(),
        }]);
        a.log_first = saved_log_first + 1;
    });
    let me = shell.clone();
    settle(SETTLE, move || {
        let win: gtk::Widget = me.window.clone().upcast();
        let rows = me.main.borrow().as_ref().map_or(0, |main| {
            descendants(main.drives.upcast_ref())
                .into_iter()
                .filter(|w| w.is::<adw::ActionRow>() && w.is_mapped())
                .count()
        });
        let (ready_ok, ready_detail) = me.main.borrow().as_ref().map_or_else(
            || (false, "no main view".to_string()),
            |main| {
                let buf = main.log_view.buffer();
                let text = buf.text(&buf.start_iter(), &buf.end_iter(), false);
                let scroll = main.log_scroll.vadjustment().value();
                let (w, h) = (main.log_view.width(), main.log_view.height());
                let mapped = main.log_view.is_mapped();
                let inked = capture(main.log_view.upcast_ref()).is_some_and(|(cw, ch, px)| {
                    has_ink(
                        &px,
                        cw,
                        ch,
                        false,
                        Region {
                            x: 0,
                            y: 0,
                            w: cw,
                            h: ch,
                        },
                    )
                });
                let ok = text.as_str() == want_ready
                    && scroll == 0.0
                    && mapped
                    && w > 0
                    && h > 0
                    && inked;
                (
                    ok,
                    format!(
                        "text={:?} scroll={scroll:.1} size={w}x{h} mapped={mapped} inked={inked}",
                        text.as_str()
                    ),
                )
            },
        );
        {
            let mut gate = g.borrow_mut();
            gate.check(
                "home-one-row-per-drive",
                rows == want,
                format!("{rows} drive rows for {want} drives"),
            );
            gate.check("home-ready-line-visible", ready_ok, ready_detail);
            page_buttons_visible(&me, "home", &mut gate);
            save(&win, &format!("{dir}/home-drives.png"), &mut gate);
        }
        me.app_mut(|a| {
            a.page = page;
            a.home_drives.clear();
            a.log = saved_log;
            a.log_first = saved_log_first + 2;
        });
        if log_hidden {
            me.act(Cmd::ToggleLog);
        }
        settle(SETTLE, done);
    });
}

fn run(shell: &Rc<Shell>, dir: String, g: Rc<RefCell<Gate>>) {
    environment(shell, &mut g.borrow_mut());
    icons_resolve(&mut g.borrow_mut());
    titles(shell, &dir, &mut g.borrow_mut());

    let Some(main) = shell.main.borrow().clone() else {
        g.borrow_mut().check("tree-present", false, "no main view");
        return finish(&dir, &g.borrow());
    };
    let me = shell.clone();
    super::tree::visual_gate(&main.tree, dir.clone(), move |ok| {
        g.borrow_mut().check(
            "tree-visual-scenarios",
            ok,
            "see tree-gate.txt and tree-*.png",
        );
        run_after_tree(&me, dir, g);
    });
}

// Assert what GTK and the app actually applied, not just the driver's folder name.
fn environment(shell: &Shell, g: &mut Gate) {
    if let Ok(language) = super::dev_env("FMKV_GATE_LANGUAGE") {
        // Arabic is deliberately a fallback/RTL case: no Arabic catalog ships yet.
        let catalog = crate::strings::bundled_locale_json(&language)
            .or_else(|| crate::strings::bundled_locale_json("en"))
            .and_then(|json| serde_json::from_str::<serde_json::Value>(json).ok());
        let expected = catalog
            .as_ref()
            .and_then(|json| json.pointer("/gui/menu/file"))
            .and_then(serde_json::Value::as_str);
        let actual = crate::strings::get("gui.menu.file");
        g.check(
            "gate-applied-language",
            expected == Some(actual.as_str()),
            format!("requested {language}, rendered menu label {actual:?}"),
        );
        let expected_rtl = language == "ar";
        let actual_rtl = shell.window.direction() == gtk::TextDirection::Rtl;
        g.check(
            "gate-applied-direction",
            actual_rtl == expected_rtl,
            format!("requested RTL={expected_rtl}, GTK RTL={actual_rtl}"),
        );
    }
    if let Ok(scale) = super::dev_env("FMKV_GATE_SCALE") {
        let actual = shell.window.scale_factor();
        g.check(
            "gate-applied-scale",
            scale.parse::<i32>().ok() == Some(actual),
            format!("requested {scale}, GTK scale factor {actual}"),
        );
    }
}

fn run_after_tree(shell: &Rc<Shell>, dir: String, g: Rc<RefCell<Gate>>) {
    let me = shell.clone();
    chooser_activation(
        shell,
        g.clone(),
        Box::new(move || main_chooser_checks(&me, dir, g)),
    );
}

/// Exercise the real GTK signal through Choice and into the app, then repaint.
/// Merely checking the tick/subtitle would miss a disconnected Choice callback.
fn chooser_activation(shell: &Rc<Shell>, g: Rc<RefCell<Gate>>, done: Box<dyn FnOnce()>) {
    let root: gtk::Widget = shell.window.clone().upcast();
    let Some(row) = chooser_rows(&root)
        .into_iter()
        .find(|row| row.title() == crate::strings::get("gui.set.default_output"))
    else {
        g.borrow_mut().check(
            "chooser-activation-present",
            false,
            "no output-format chooser",
        );
        return done();
    };
    let checks: Vec<_> = descendants(row.upcast_ref())
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::CheckButton>().ok())
        .collect();
    let (original, view) = {
        let app = shell.app.borrow();
        (app.format.clone(), app.view())
    };
    let formats: Vec<_> = view.formats.into_iter().flatten().collect();
    // Use an unrestricted container so the probe cannot add mismatch notices
    // to the fixture's log when it temporarily changes format.
    let next = formats.iter().position(|format| {
        *format != view.format && !format.contains("MP4") && !format.contains("MPG")
    });
    g.borrow_mut().check(
        "chooser-activation-present",
        checks.len() == formats.len() && next.is_some(),
        format!("{} checkbuttons, {} formats", checks.len(), formats.len()),
    );
    let Some(index) = next.filter(|_| checks.len() == formats.len()) else {
        return done();
    };
    let expected = formats[index];
    let Some(pop) = popover_of(&row) else {
        return done();
    };
    let was_open = pop.is_visible();
    pop.popup();
    scroll_to(row.upcast_ref());
    let me = shell.clone();
    settle(SETTLE, move || {
        checks[index].set_active(true);
        // Force a model-driven repaint even if the callback failed to dispatch.
        me.render();
        settle(SETTLE, move || {
            {
                let app = me.app.borrow();
                g.borrow_mut().check(
                    "chooser-activation-updates-model",
                    app.format == expected && app.view().format == expected,
                    format!("selected {expected:?}, app format {:?}", app.format),
                );
            }
            let active = checks.iter().filter(|check| check.is_active()).count();
            g.borrow_mut().check(
                "chooser-activation-single-selection",
                active == 1
                    && checks[index].is_active()
                    && row.subtitle().as_deref()
                        == Some(crate::ui::format_label(expected).as_str()),
                format!("{active} active ticks after repaint, expected {expected:?}"),
            );
            // Toggling the current option off must keep that option selected.
            checks[index].set_active(false);
            me.render();
            settle(SETTLE, move || {
                let active = checks.iter().filter(|check| check.is_active()).count();
                g.borrow_mut().check(
                    "chooser-current-option-stays-selected",
                    active == 1 && checks[index].is_active() && me.app.borrow().format == expected,
                    format!("{active} active ticks after toggling the current option"),
                );
                // This diagnostic changes only the in-memory format. Restore it
                // even on failure so the existing captures retain their fixture.
                me.app_mut(|app| app.format = original);
                if !was_open {
                    pop.popdown();
                }
                settle(SETTLE, done);
            });
        });
    });
}

fn main_chooser_checks(shell: &Rc<Shell>, dir: String, g: Rc<RefCell<Gate>>) {
    let root: gtk::Widget = shell.window.clone().upcast();
    let rows = chooser_rows(&root);
    g.borrow_mut().check(
        "main-chooser-inventory",
        rows.len() == 5,
        format!("{} of 5 selectors", rows.len()),
    );
    let tree = shell.main.borrow().as_ref().map(|m| m.tree.widget.clone());
    let me = shell.clone();
    let next_dir = dir.clone();
    let next_g = g.clone();
    chooser_sequence(
        root,
        dir,
        Scope {
            name: "disc-page".into(),
            tree: tree.map(|t| t.upcast()),
        },
        g,
        rows,
        0,
        Box::new(move || {
            let (then, then_dir, then_g) = (me.clone(), next_dir.clone(), next_g.clone());
            home_page(
                &me,
                next_dir,
                next_g,
                Box::new(move || menu_checks(&then, then_dir, then_g)),
            );
        }),
    );
}

fn menu_checks(shell: &Rc<Shell>, dir: String, g: Rc<RefCell<Gate>>) {
    let content_before = shell.toast_overlay.compute_bounds(&shell.window);
    shell.menu_btn.set_active(true);
    let me = shell.clone();
    settle(SETTLE, move || {
        let Some(popover) = me.menu_btn.popover() else {
            g.borrow_mut()
                .check("menu-panel", false, "menu has no popover");
            return finish(&dir, &g.borrow());
        };
        let root: gtk::Widget = popover.upcast();
        {
            let mut gate = g.borrow_mut();
            gate.check(
                "menu-keeps-content-in-place",
                content_before == me.toast_overlay.compute_bounds(&me.window),
                "opening the menu must not move or shrink the main content",
            );
            gate.check(
                "menu-native",
                me.menu_btn.menu_model().is_some() && root.is::<gtk::PopoverMenu>(),
                "primary menu must be a native GtkPopoverMenu built from a menu model",
            );
        }
        save(&root, &format!("{dir}/menu.png"), &mut g.borrow_mut());
        me.menu_btn.set_active(false);
        // Settings with a destination long enough to be cut off.
        let mut st = me.app.borrow().settings_form().clone();
        st.dest_dir = LONG_DEST.into();
        super::prefs::show(&me, &st, None);
        settings_page(
            me.clone(),
            dir,
            g,
            vec![
                "gui.tab.output",
                "gui.tab.selection",
                "gui.tab.recovery",
                "gui.tab.keys",
                "gui.tab.advanced",
            ],
        );
    });
}

/// Which disc-page chooser `row` is, for its capture's name: the same in every language.
fn chooser_role(row: &adw::ActionRow) -> Option<String> {
    let title = row.title().to_string();
    let [_, _, kind, _, _, _] = crate::ui::details_labels();
    let [titles, audio, subtitles] = crate::ui::pick_labels();
    [
        (kind, "kind"),
        (titles, "titles"),
        (audio, "audio"),
        (subtitles, "subtitles"),
        (crate::strings::get("gui.set.default_output"), "format"),
    ]
    .into_iter()
    .find(|(label, _)| *label == title)
    .map(|(_, role)| role.to_string())
}

fn chooser_rows(root: &gtk::Widget) -> Vec<adw::ActionRow> {
    descendants(root)
        .into_iter()
        .filter_map(|w| w.downcast::<adw::ActionRow>().ok())
        .filter(|w| w.is_mapped() && w.has_css_class("freemkv-chooser"))
        .collect()
}

/// Bring the field to the top of each enclosing viewport, without changing focus
/// or activating anything. This works for both the main window and Preferences.
fn scroll_to(widget: &gtk::Widget) {
    let mut parent = widget.parent();
    while let Some(w) = parent {
        if let Some(scroll) = w.downcast_ref::<gtk::ScrolledWindow>()
            && let Some(bounds) = widget.compute_bounds(scroll)
        {
            let adjustment = scroll.vadjustment();
            adjustment.set_value(adjustment.value() + f64::from(bounds.y()) - 12.0);
        }
        parent = w.parent();
    }
}

/// Where a run of choosers lives: its capture prefix and, on the disc page, the title tree.
struct Scope {
    name: String,
    tree: Option<gtk::Widget>,
}

/// The popover holding a chooser field's options.
fn popover_of(row: &adw::ActionRow) -> Option<gtk::Popover> {
    descendants(row.upcast_ref())
        .into_iter()
        .find_map(|w| w.downcast::<gtk::Popover>().ok())
}

/// Where `pop` sits in `root`'s coordinates, whatever shadow the window's surface carries.
fn popover_origin(pop: &gtk::Popover, root: &gtk::Widget) -> Option<(f32, f32)> {
    let popup = pop.surface()?.downcast::<gdk::Popup>().ok()?;
    let (dx, dy) = root.native()?.surface_transform();
    Some((
        (f64::from(popup.position_x()) - dx) as f32,
        (f64::from(popup.position_y()) - dy) as f32,
    ))
}

/// Scroll `widget` to the top of its nearest scrolled window only.
fn scroll_within(widget: &gtk::Widget) {
    let mut parent = widget.parent();
    while let Some(w) = parent {
        if let Some(scroll) = w.downcast_ref::<gtk::ScrolledWindow>() {
            if let Some(bounds) = widget.compute_bounds(scroll) {
                let adjustment = scroll.vadjustment();
                adjustment.set_value(adjustment.value() + f64::from(bounds.y()));
            }
            return;
        }
        parent = w.parent();
    }
}

/// Open each real control's popover, measure its option geometry and capture the actual
/// window with the popover showing. Never infer success from widget types alone.
fn chooser_sequence(
    root: gtk::Widget,
    dir: String,
    scope: Scope,
    g: Rc<RefCell<Gate>>,
    mut rows: Vec<adw::ActionRow>,
    index: usize,
    done: Box<dyn FnOnce()>,
) {
    if rows.is_empty() {
        done();
        return;
    }
    let row = rows.remove(0);
    // The disc page's choosers are named for what they choose; Settings' by position.
    let slug = (scope.name == "disc-page")
        .then(|| chooser_role(&row))
        .flatten()
        .unwrap_or_else(|| format!("chooser-{index}"));
    let Some(pop) = popover_of(&row) else {
        g.borrow_mut()
            .check("chooser-options-present", false, "chooser has no popover");
        return chooser_sequence(root, dir, scope, g, rows, index + 1, done);
    };
    scroll_to(row.upcast_ref());
    settle(SETTLE, move || {
        let tree_before = scope
            .tree
            .as_ref()
            .and_then(|t| t.compute_bounds(&root).map(|b| (b, t.height())));
        pop.popup();
        settle(SETTLE, move || {
            let options: Vec<_> = descendants(pop.upcast_ref())
                .into_iter()
                .filter(|w| w.has_css_class("freemkv-choice"))
                .collect();
            let field = row.compute_bounds(&root);
            let field_width = row.width() as f32;
            let origin = popover_origin(&pop, &root);
            // The popover's own width counts its shadow margin; its child is what the user sees.
            let content = pop.child().map_or(0, |c| c.width()) as f32;
            let below = pop.is_mapped()
                && pop.position() == gtk::PositionType::Bottom
                && !pop.has_arrow()
                && (content - field_width).abs() <= 40.0
                && origin.zip(field).is_some_and(|((x, y), f)| {
                    let bottom = f.y() + f.height();
                    y >= bottom - 24.0 && y <= bottom + 24.0 && (x - f.x()).abs() <= 24.0
                });
            let placement = format!(
                "mapped {}, popover {}px ({content}px content) at {origin:?}, field {field_width}px ending at {:?}",
                pop.is_mapped(),
                pop.width(),
                field.map(|f| (f.x(), f.y() + f.height())),
            );
            let full_width = options.iter().all(|option| {
                option
                    .compute_bounds(&pop)
                    .is_some_and(|b| b.width() >= field_width - 48.0)
            });
            let description = format!(
                "{}: #{index}: {:?}, {} options",
                scope.name,
                row.title(),
                options.len()
            );
            {
                let mut gate = g.borrow_mut();
                gate.check("chooser-options-present", !options.is_empty(), &description);
                gate.check(
                    "chooser-labels-keep-words",
                    options.iter().flat_map(labels_under).all(|label| {
                        label.text().split_whitespace().all(|word| {
                            let layout = label.layout().copy();
                            layout.set_width(-1);
                            layout.set_text(word);
                            layout.pixel_size().0 <= label.width()
                        })
                    }),
                    &description,
                );
                let under = descendants(pop.upcast_ref());
                let radios = under.iter().filter(|w| w.css_name() == "radio").count();
                if row.has_css_class("freemkv-single-choice") {
                    let active = under
                        .iter()
                        .filter_map(|w| w.downcast_ref::<gtk::CheckButton>())
                        .filter(|check| check.is_active())
                        .count();
                    gate.check("chooser-single-selection", active == 1, &description);
                    gate.check(
                        "chooser-single-choice-radio",
                        radios == options.len(),
                        format!("{description}; {radios} radio indicators"),
                    );
                } else {
                    gate.check(
                        "chooser-multi-choice-checks",
                        radios == 0,
                        format!("{description}; {radios} radio indicators"),
                    );
                }
                gate.check(
                    "chooser-expands-below",
                    below,
                    format!("{description}; {placement}"),
                );
                gate.check("chooser-options-full-width", full_width, &description);
                gate.check(
                    "chooser-options-spacious",
                    options.iter().all(|w| w.height() >= 40),
                    &description,
                );
                if let (Some(tree), Some((before, height))) = (&scope.tree, tree_before) {
                    let after = tree.compute_bounds(&root);
                    gate.check(
                        "disc-tree-stays-put",
                        after.is_some_and(|a| {
                            (a.x() - before.x()).abs() < 0.5
                                && (a.y() - before.y()).abs() < 0.5
                                && tree.height() == height
                        }),
                        &description,
                    );
                }
                let shot = format!("{dir}/{}-{slug}-open.png", scope.name);
                gate.check("capture", save_png_with(&root, &pop, &shot), &shot);
            }
            // Capture the tail too: long language lists must remain reachable.
            if let Some(last) = options.last() {
                scroll_within(last);
            }
            settle(SETTLE, move || {
                let shot = format!("{dir}/{}-{slug}-open-end.png", scope.name);
                let ok = save_png_with(&root, &pop, &shot);
                g.borrow_mut().check("capture", ok, &shot);
                pop.popdown();
                chooser_sequence(root, dir, scope, g, rows, index + 1, done);
            });
        });
    });
}

// Each page in turn: show it, let it draw, check and capture it; then report and exit.
fn settings_page(
    shell: Rc<Shell>,
    dir: String,
    g: Rc<RefCell<Gate>>,
    mut pages: Vec<&'static str>,
) {
    let Some(win) = prefs_window() else {
        g.borrow_mut()
            .check("settings-opens", false, "no Settings window");
        return finish(&dir, &g.borrow());
    };
    if pages.is_empty() {
        win.close();
        settle(SETTLE, move || super::gate_tour::start(&shell, dir, g));
        return;
    }
    let page = pages.remove(0);
    win.set_visible_page_name(page);
    settle(SETTLE, move || {
        settings_checks(&win, page, &dir, &mut g.borrow_mut());
        let root: gtk::Widget = win.clone().upcast();
        let rows = chooser_rows(&root);
        let expected = match page {
            "gui.tab.output" => 2,
            "gui.tab.selection" => 5,
            "gui.tab.advanced" => 2,
            _ => 1,
        };
        g.borrow_mut().check(
            "settings-chooser-inventory",
            rows.len() == expected,
            format!("{page}: {} of {expected}", rows.len()),
        );
        let scope = format!("settings-{}", page.trim_start_matches("gui.tab."));
        let next_dir = dir.clone();
        let next_g = g.clone();
        chooser_sequence(
            root,
            dir,
            Scope {
                name: scope,
                tree: None,
            },
            g,
            rows,
            0,
            Box::new(move || {
                settings_page(shell, next_dir, next_g, pages);
            }),
        );
    });
}

pub(super) fn finish(dir: &str, g: &Gate) {
    let _ = std::fs::write(format!("{dir}/gate.txt"), g.report());
    std::process::exit(if g.passed() { 0 } else { 1 });
}

fn titles(shell: &Rc<Shell>, dir: &str, g: &mut Gate) {
    let v = shell.app.borrow().view();
    let titles: Vec<_> = v.title_rows.iter().filter(|r| r.depth == 1).collect();
    g.check(
        "fixture-opens",
        v.page == Page::Titles && titles.len() >= 2,
        format!("page {:?}, {} titles", v.page, titles.len()),
    );
    g.check(
        "titles-carry-length-and-size",
        !titles.is_empty()
            && titles
                .iter()
                .all(|r| !r.length.is_empty() && !r.size.is_empty()),
        format!(
            "{:?}",
            titles
                .iter()
                .map(|r| (&r.length, &r.size))
                .collect::<Vec<_>>()
        ),
    );

    let win: gtk::Widget = shell.window.clone().upcast();
    let labels = labels_under(&win);
    let shown = |text: &str| {
        labels
            .iter()
            .find(|l| l.is_mapped() && l.text() == text)
            .cloned()
    };
    let heads = [
        crate::strings::get_or("gui.col.duration", "Length"),
        crate::strings::get_or("gui.col.size", "Size"),
    ];
    let mut cells: Vec<(String, Option<gtk::Label>)> = heads
        .iter()
        .map(|h| (format!("header {h:?}"), shown(h)))
        .collect();
    for r in &titles {
        for text in [&r.length, &r.size] {
            cells.push((format!("cell {text:?}"), shown(text)));
        }
    }
    let px = capture(&win);
    for (what, label) in &cells {
        g.check(
            "column-text-shown-whole",
            label.as_ref().is_some_and(|l| !l.layout().is_ellipsized()),
            format!(
                "{what}: {}",
                match label {
                    None => "not on screen",
                    Some(l) if l.layout().is_ellipsized() => "ellipsized",
                    Some(_) => "whole",
                }
            ),
        );
        let ink = match (label, &px) {
            (Some(l), Some((w, h, px))) => {
                region(l, &win).is_some_and(|r| has_ink(px, *w, *h, false, r))
            }
            _ => false,
        };
        g.check("column-text-has-ink", ink, what);
    }
    save(&win, &format!("{dir}/titles.png"), g);
}

fn settings_checks(win: &adw::PreferencesWindow, page: &str, dir: &str, g: &mut Gate) {
    let root: gtk::Widget = win.clone().upcast();
    let all = descendants(&root);
    // Every dropdown on the page shows its choice in full under its title.
    for row in all
        .iter()
        .filter_map(|w| w.downcast_ref::<adw::ActionRow>())
        .filter(|r| r.is_mapped() && r.has_css_class("freemkv-chooser"))
    {
        let choice = row.subtitle().map(|s| s.to_string()).unwrap_or_default();
        let label = labels_under(row.upcast_ref())
            .into_iter()
            .find(|l| l.is_mapped() && l.text() == choice);
        g.check(
            "dropdown-choice-reads-whole",
            !choice.is_empty() && label.as_ref().is_some_and(|l| !l.layout().is_ellipsized()),
            format!(
                "{page} {:?}: {choice:?} {}",
                row.title(),
                match &label {
                    None => "not shown",
                    Some(l) if l.layout().is_ellipsized() => "ellipsized",
                    Some(_) => "whole",
                }
            ),
        );
    }
    // The long destination fits its field.
    if page == "gui.tab.output" {
        let entry = all
            .iter()
            .filter_map(|w| w.downcast_ref::<adw::EntryRow>())
            .find(|r| r.text() == LONG_DEST);
        let text = entry.and_then(|r| {
            descendants(r.upcast_ref())
                .into_iter()
                .find_map(|w| w.downcast::<gtk::Text>().ok())
        });
        let (need, have) = text.as_ref().map_or((0, 0), |t| {
            (
                t.create_pango_layout(Some(LONG_DEST)).pixel_size().0,
                t.width(),
            )
        });
        g.check(
            "long-destination-reads-whole",
            text.is_some() && need <= have,
            format!("{need} px of path in a {have} px field"),
        );
    }
    let name = page.trim_start_matches("gui.tab.");
    save(&root, &format!("{dir}/settings-{name}.png"), g);
}

fn prefs_window() -> Option<adw::PreferencesWindow> {
    gtk::Window::list_toplevels()
        .into_iter()
        .find_map(|w| w.downcast::<adw::PreferencesWindow>().ok())
}

pub(super) fn descendants(w: &gtk::Widget) -> Vec<gtk::Widget> {
    let mut out = Vec::new();
    let mut child = w.first_child();
    while let Some(c) = child {
        out.extend(descendants(&c));
        child = c.next_sibling();
        out.push(c);
    }
    out
}

pub(super) fn labels_under(w: &gtk::Widget) -> Vec<gtk::Label> {
    descendants(w)
        .into_iter()
        .filter_map(|w| w.downcast::<gtk::Label>().ok())
        .collect()
}

// `w`'s bounds within `root`, in the capture's pixels.
fn region(w: &gtk::Label, root: &gtk::Widget) -> Option<Region> {
    let b = w.compute_bounds(root)?;
    Some(Region {
        x: b.x().floor() as i32,
        y: b.y().floor() as i32,
        w: b.width().ceil() as i32,
        h: b.height().ceil() as i32,
    })
}

/// Runs `then` after `wait`, once every window on screen has been drawn: a busy machine may
/// need longer than `wait`, and an undrawn window has no picture to check. After 5 s more it
/// runs anyway, and the capture fails.
pub(super) fn settle(wait: Duration, then: impl FnOnce() + 'static) {
    glib::timeout_add_local_once(wait, move || when_drawn(20, Box::new(then)));
}

fn when_drawn(tries: u8, then: Box<dyn FnOnce()>) {
    let undrawn = gtk::Window::list_toplevels()
        .iter()
        .any(|w| w.is_mapped() && !drawn(w));
    if tries == 0 || !undrawn {
        return then();
    }
    glib::timeout_add_local_once(Duration::from_millis(250), move || {
        when_drawn(tries - 1, then)
    });
}

fn drawn(w: &gtk::Widget) -> bool {
    let snap = gtk::Snapshot::new();
    gtk::WidgetPaintable::new(Some(w)).snapshot(&snap, f64::from(w.width()), f64::from(w.height()));
    snap.to_node().is_some()
}

// A render of `w` as GTK draws it.
fn texture(w: &gtk::Widget) -> Option<gdk::Texture> {
    let paintable = gtk::WidgetPaintable::new(Some(w));
    let snap = gtk::Snapshot::new();
    paintable.snapshot(&snap, f64::from(w.width()), f64::from(w.height()));
    let node = snap.to_node()?;
    // The widget's own box, so pixel (0, 0) is its top-left whatever the node's bounds.
    let area = gtk::graphene::Rect::new(0.0, 0.0, w.width() as f32, w.height() as f32);
    Some(w.native()?.renderer()?.render_texture(node, Some(&area)))
}

// `(width, height, 32-bit rows top-down)` of `w`'s render.
pub(super) fn capture(w: &gtk::Widget) -> Option<(i32, i32, Vec<u8>)> {
    let t = texture(w)?;
    let (cw, ch) = (t.width(), t.height());
    let mut px = vec![0u8; cw as usize * ch as usize * 4];
    t.download(&mut px, cw as usize * 4);
    Some((cw, ch, px))
}

pub(super) fn save(w: &gtk::Widget, path: &str, g: &mut Gate) {
    g.check("capture", save_png(w, path), path);
}

/// Write `w`'s render to `path`; whether it was written.
pub(super) fn save_png(w: &gtk::Widget, path: &str) -> bool {
    texture(w).is_some_and(|t| t.save_to_png(path).is_ok())
}

// A render of `root` with `pop`'s own surface drawn over it where it is on screen.
fn texture_with(root: &gtk::Widget, pop: &gtk::Popover) -> Option<gdk::Texture> {
    let snap = gtk::Snapshot::new();
    gtk::WidgetPaintable::new(Some(root)).snapshot(
        &snap,
        f64::from(root.width()),
        f64::from(root.height()),
    );
    if let Some((x, y)) = popover_origin(pop, root) {
        snap.save();
        snap.translate(&gtk::graphene::Point::new(x, y));
        gtk::WidgetPaintable::new(Some(pop)).snapshot(
            &snap,
            f64::from(pop.width()),
            f64::from(pop.height()),
        );
        snap.restore();
    }
    let node = snap.to_node()?;
    let area = gtk::graphene::Rect::new(0.0, 0.0, root.width() as f32, root.height() as f32);
    Some(root.native()?.renderer()?.render_texture(node, Some(&area)))
}

/// Write the window with the popover showing to `path`; whether it was written.
fn save_png_with(root: &gtk::Widget, pop: &gtk::Popover, path: &str) -> bool {
    texture_with(root, pop).is_some_and(|t| t.save_to_png(path).is_ok())
}

/// Whether `button` sits inside a scrolled list of the page (not the status page's own
/// scrolling), where being scrolled out of view is normal.
fn in_page_scroller(button: &gtk::Widget) -> bool {
    let mut parent = button.parent();
    while let Some(w) = parent {
        if w.is::<gtk::ScrolledWindow>() && !w.parent().is_some_and(|p| p.is::<adw::StatusPage>()) {
            return true;
        }
        parent = w.parent();
    }
    false
}

/// With the log shown, every button of the visible page is drawn whole inside the page's
/// pane and the window: the log gives way, never the page.
pub(super) fn page_buttons_visible(shell: &Rc<Shell>, label: &str, g: &mut Gate) {
    let Some(main) = shell.main.borrow().clone() else {
        return;
    };
    if shell.app.borrow().view().log_hidden {
        return;
    }
    let Some(page) = main.stack.visible_child() else {
        return;
    };
    let window: gtk::Widget = shell.window.clone().upcast();
    let (pane, win) = (main.stack.width() as f32, window.height() as f32);
    let (pane_h, win_w) = (main.stack.height() as f32, window.width() as f32);
    let hidden: Vec<String> = descendants(&page)
        .into_iter()
        .filter(|w| w.is::<gtk::Button>() && w.is_mapped() && !in_page_scroller(w))
        .filter(|w| {
            let in_window = w.compute_bounds(&window);
            let in_pane = w.compute_bounds(&main.stack);
            let fits = |b: Option<gtk::graphene::Rect>, bw: f32, bh: f32| {
                b.is_some_and(|b| {
                    b.height() > 0.0
                        && b.width() > 0.0
                        && b.x() >= -0.5
                        && b.y() >= -0.5
                        && b.x() + b.width() <= bw + 0.5
                        && b.y() + b.height() <= bh + 0.5
                })
            };
            !(fits(in_window, win_w, win) && fits(in_pane, pane, pane_h))
        })
        .map(|w| {
            let text = w.downcast_ref::<gtk::Button>().and_then(|b| b.label());
            let bounds = w
                .compute_bounds(&main.stack)
                .map(|b| (b.x(), b.y(), b.width(), b.height()));
            format!("{} {text:?} at {bounds:?}", w.widget_name())
        })
        .collect();
    g.check(
        "page-buttons-visible",
        hidden.is_empty(),
        format!(
            "{label}: {} clipped buttons {hidden:?} in a {pane}x{pane_h} pane",
            hidden.len()
        ),
    );
}

/// Every icon name the shell asks the theme for; `icons-resolve` fails on a wrong one.
const ICONS: &[&str] = &[
    "pan-down-symbolic",
    "media-optical-symbolic",
    "folder-symbolic",
    "folder-open-symbolic",
    "document-open-symbolic",
    "folder-videos-symbolic",
    "object-select-symbolic",
    "folder-download-symbolic",
    "network-transmit-receive-symbolic",
    "dialog-password-symbolic",
    "preferences-system-symbolic",
    "view-more-symbolic",
    "open-menu-symbolic",
    "org.freemkv.FreeMKV",
];

/// Make the app icon resolve without an install: write it into an icon-theme folder under
/// the gate's output and add that to the search path.
fn register_app_icon(dir: &str) {
    let apps = format!("{dir}/icons/hicolor/scalable/apps");
    let svg = include_str!("../../res/freemkv-icon.svg");
    if std::fs::create_dir_all(&apps).is_ok()
        && std::fs::write(format!("{apps}/org.freemkv.FreeMKV.svg"), svg).is_ok()
        && let Some(display) = gdk::Display::default()
    {
        gtk::IconTheme::for_display(&display).add_search_path(format!("{dir}/icons"));
    }
}

fn icons_resolve(g: &mut Gate) {
    let theme = gdk::Display::default().map(|d| gtk::IconTheme::for_display(&d));
    let missing: Vec<&str> = ICONS
        .iter()
        .copied()
        .filter(|name| !theme.as_ref().is_some_and(|t| t.has_icon(name)))
        .collect();
    g.check(
        "icons-resolve",
        theme.is_some() && missing.is_empty(),
        format!("missing from the icon theme: {missing:?}"),
    );
}
