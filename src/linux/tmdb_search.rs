//! The TMDB search window: a search field over the core's results, one row each with its
//! poster and a "Use this" button. The core searches, fetches and applies the choice; this
//! window only shows `View::search` and closes when the core closes it.

use gtk4 as gtk;
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use super::Shell;
use crate::ui::{Poster, SearchView};

use std::cell::RefCell;
use std::rc::Rc;

/// The square a poster is fitted into, in points.
const POSTER: i32 = 72;

/// A poster image, hidden until its picture is here and decodes.
pub(super) fn poster_image(size: i32) -> gtk::Image {
    let image = gtk::Image::new();
    image.set_pixel_size(size);
    image.set_visible(false);
    image
}

pub(super) fn show_poster(image: &gtk::Image, poster: Option<&Poster>) {
    let texture =
        poster.and_then(|p| gtk::gdk::Texture::from_bytes(&glib::Bytes::from(&p[..])).ok());
    image.set_visible(texture.is_some());
    image.set_paintable(texture.as_ref());
}

pub(super) struct TmdbSearch {
    window: adw::Window,
    note: gtk::Label,
    list: gtk::ListBox,
    rows: RefCell<Vec<(adw::ActionRow, gtk::Image)>>,
    shown: RefCell<Option<SearchView>>,
}

/// Present the window for the search the core just opened.
pub(super) fn show(shell: &Rc<Shell>) {
    if let Some(open) = shell.tmdb.borrow().as_ref() {
        open.window.present();
        return;
    }
    let labels = crate::ui::tmdb_labels();
    let query = (shell.app.borrow().view().search).map_or_else(String::new, |s| s.query);

    let entry = gtk::SearchEntry::new();
    entry.set_text(&query);
    entry.set_hexpand(true);
    let find = gtk::Button::with_label(&labels.search);
    find.add_css_class("suggested-action");
    let top = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    top.append(&entry);
    top.append(&find);

    let note = gtk::Label::new(None);
    note.set_wrap(true);
    note.set_xalign(0.0);
    note.add_css_class("dim-label");
    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::None);
    list.add_css_class("boxed-list");
    list.set_valign(gtk::Align::Start);
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&list)
        .build();
    let credit = gtk::Label::new(Some(&labels.credit));
    credit.set_wrap(true);
    credit.set_xalign(0.0);
    credit.add_css_class("dim-label");
    credit.add_css_class("caption");

    let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
    body.set_margin_top(12);
    body.set_margin_bottom(12);
    body.set_margin_start(12);
    body.set_margin_end(12);
    body.append(&top);
    body.append(&note);
    body.append(&scroll);
    body.append(&credit);
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(&body));
    let window = adw::Window::builder()
        .title(&labels.title)
        .transient_for(&shell.window)
        .modal(true)
        .destroy_with_parent(true)
        .default_width(680)
        .default_height(620)
        .content(&toolbar)
        .build();

    let (me, text) = (shell.clone(), entry.clone());
    find.connect_clicked(move |_| {
        let query = text.text();
        me.apply(|a| a.search_tmdb(&query));
    });
    let me = shell.clone();
    entry.connect_activate(move |e| {
        let query = e.text();
        me.apply(|a| a.search_tmdb(&query));
    });
    // Escape in the field closes the window, like a dialog's.
    let win = window.downgrade();
    entry.connect_stop_search(move |_| {
        if let Some(w) = win.upgrade() {
            w.close();
        }
    });
    let me = shell.clone();
    window.connect_close_request(move |_| {
        me.tmdb.borrow_mut().take();
        me.app.borrow_mut().close_tmdb_search();
        glib::Propagation::Proceed
    });
    *shell.tmdb.borrow_mut() = Some(Rc::new(TmdbSearch {
        window: window.clone(),
        note,
        list,
        rows: RefCell::default(),
        shown: RefCell::default(),
    }));
    window.present();
    entry.grab_focus();
}

impl TmdbSearch {
    pub(super) fn close(&self) {
        self.window.close();
    }

    /// Rows are rebuilt for new results only; a poster that arrives is set in place.
    pub(super) fn render(&self, shell: &Rc<Shell>, view: &SearchView) {
        if self.shown.borrow().as_ref() == Some(view) {
            return;
        }
        self.note.set_text(&view.note);
        self.note.set_visible(!view.note.is_empty());
        let same = self.shown.borrow().as_ref().is_some_and(|old| {
            old.results.len() == view.results.len()
                && (old.results.iter().zip(&view.results))
                    .all(|(a, b)| (&a.heading, &a.overview) == (&b.heading, &b.overview))
        });
        if !same {
            for (row, _) in self.rows.borrow_mut().drain(..) {
                self.list.remove(&row);
            }
            let choose = crate::ui::tmdb_labels().choose;
            for (index, result) in view.results.iter().enumerate() {
                let row = adw::ActionRow::builder()
                    .use_markup(false)
                    .title(&result.heading)
                    .subtitle(&result.overview)
                    .subtitle_lines(3)
                    .build();
                let image = poster_image(POSTER);
                row.add_prefix(&image);
                let button = gtk::Button::with_label(&choose);
                button.set_valign(gtk::Align::Center);
                let me = shell.clone();
                button.connect_clicked(move |_| me.apply(|a| a.pick_tmdb(index)));
                row.add_suffix(&button);
                self.list.append(&row);
                self.rows.borrow_mut().push((row, image));
            }
        }
        self.list.set_visible(!view.results.is_empty());
        for ((_, image), result) in self.rows.borrow().iter().zip(&view.results) {
            if !image.is_visible() {
                show_poster(image, result.poster.as_ref());
            }
        }
        self.shown.replace(Some(view.clone()));
    }
}
