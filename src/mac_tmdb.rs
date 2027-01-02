//! The TMDB parts of the macOS shell: the disc page's match row and the search window. The
//! core searches, fetches the posters and applies the choice; these only show it.

use super::*;
use crate::ui::{DetailsView, Poster, SEARCH_RESULTS, SearchView};
use objc2_app_kit::{NSImage, NSImageView};
use objc2_foundation::NSData;
use std::rc::Rc;

/// The match row's height, under the details boxes: a small poster fits it.
pub(super) const MATCH_H: f64 = 50.0;
/// A poster's shape in the match row; TMDB's are 2:3.
const THUMB: (f64, f64) = (32.0, 48.0);

/// A search result's height, poster included.
const RESULT_ROW_H: f64 = 62.0;

fn poster_view(mtm: MainThreadMarker, fr: NSRect) -> Retained<NSImageView> {
    // Its default scaling shrinks an image to fit, keeping its shape.
    let v = { NSImageView::initWithFrame(NSImageView::alloc(mtm), fr) };
    v.setHidden(true);
    v
}

// Hidden until there is a picture that decodes.
fn show_poster(view: &NSImageView, poster: Option<&Poster>) {
    let image =
        poster.and_then(|p| NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(p)));
    view.setHidden(image.is_none());
    view.setImage(image.as_deref());
}

pub(super) fn set_text(l: &NSTextField, s: &str) {
    if l.stringValue().to_string() != s {
        l.setStringValue(&NSString::from_str(s));
    }
}

/// The disc page's TMDB button, the match and its poster, and the name the rip saves as.
pub(super) struct MatchRow {
    view: Retained<NSView>,
    image: Retained<NSImageView>,
    status: Retained<NSTextField>,
    saves_as: Retained<NSTextField>,
    /// Where the texts start when there is no poster.
    left: f64,
    shown: RefCell<Option<Poster>>,
}

impl MatchRow {
    /// Built into the bottom of the details row `parent`, `w` wide.
    pub(super) fn new(mtm: MainThreadMarker, parent: &NSView, w: f64, c: &Controller) -> Self {
        let view = { NSView::initWithFrame(NSView::alloc(mtm), r(0.0, 0.0, w, MATCH_H)) };
        let open = btn(
            mtm,
            &crate::ui::tmdb_labels().open,
            r(0.0, (MATCH_H - 26.0) / 2.0, 140.0, 26.0),
            c,
            sel!(onSearchTmdb:),
        );
        open.sizeToFit();
        let bw = open.frame().size.width.max(120.0);
        open.setFrame(r(0.0, (MATCH_H - 26.0) / 2.0, bw, 26.0));
        view.addSubview(&open);
        let left = bw + 12.0;
        let image = poster_view(mtm, r(left, (MATCH_H - THUMB.1) / 2.0, THUMB.0, THUMB.1));
        view.addSubview(&image);
        let line = |y: f64, small: bool| {
            let l = text(mtm, "", r(left, y, w - left, 17.0), false, small);
            l.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingMiddle);
            mask(
                &l,
                objc2_app_kit::NSAutoresizingMaskOptions::ViewWidthSizable,
            );
            view.addSubview(&l);
            l
        };
        let (status, saves_as) = (line(26.0, false), line(7.0, true));
        mask(
            &view,
            objc2_app_kit::NSAutoresizingMaskOptions::ViewWidthSizable,
        );
        parent.addSubview(&view);
        MatchRow {
            view,
            image,
            status,
            saves_as,
            left,
            shown: RefCell::new(None),
        }
    }

    pub(super) fn fill(&self, v: &DetailsView) {
        if *self.shown.borrow() != v.poster {
            show_poster(&self.image, v.poster.as_ref());
            *self.shown.borrow_mut() = v.poster.clone();
        }
        let left = match self.image.isHidden() {
            true => self.left,
            false => self.left + THUMB.0 + 10.0,
        };
        let w = (self.view.frame().size.width - left).max(40.0);
        for (l, s, tip) in [
            (&self.status, &v.tmdb, &v.tmdb),
            (&self.saves_as, &v.saves_as, &v.files),
        ] {
            set_text(l, s);
            l.setToolTip(Some(&NSString::from_str(tip)));
            l.setFrame(r(left, l.frame().origin.y, w, 17.0));
        }
    }
}

struct ResultRow {
    view: Retained<NSView>,
    image: Retained<NSImageView>,
    heading: Retained<NSTextField>,
    overview: Retained<NSTextField>,
}

/// The search window: a field, the core's note, and a fixed row per possible result.
pub(super) struct SearchWindow {
    win: Retained<NSWindow>,
    field: Retained<NSTextField>,
    note: Retained<NSTextField>,
    rows: Vec<ResultRow>,
    shown: RefCell<Option<SearchView>>,
}

impl SearchWindow {
    fn new(mtm: MainThreadMarker, query: &str, c: &Controller) -> Self {
        let labels = crate::ui::tmdb_labels();
        let list_h = RESULT_ROW_H * SEARCH_RESULTS as f64;
        let (w, h) = (660.0, list_h + 122.0);
        let win: Retained<NSWindow> = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                r(0.0, 0.0, w, h),
                NSWindowStyleMask::Titled | NSWindowStyleMask::Closable,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        win.setTitle(&NSString::from_str(&labels.title));
        // See build_prefs: the Retained here owns the window's lifetime.
        unsafe { win.setReleasedWhenClosed(false) };
        let page = { NSView::initWithFrame(NSView::alloc(mtm), r(0.0, 0.0, w, h)) };

        let field = {
            NSTextField::initWithFrame(NSTextField::alloc(mtm), r(16.0, h - 40.0, w - 148.0, 24.0))
        };
        field.setStringValue(&NSString::from_str(query));
        page.addSubview(&field);
        let find = btn(
            mtm,
            &labels.search,
            r(w - 122.0, h - 42.0, 110.0, 28.0),
            c,
            sel!(onTmdbFind:),
        );
        // Enter in the field presses it.
        find.setKeyEquivalent(&NSString::from_str("\r"));
        page.addSubview(&find);
        let note = text(mtm, "", r(16.0, h - 78.0, w - 32.0, 32.0), false, false);
        wrap(&note, 2);
        page.addSubview(&note);

        let mut rows = Vec::new();
        for i in 0..SEARCH_RESULTS {
            let y = 40.0 + list_h - RESULT_ROW_H * (i as f64 + 1.0);
            let view =
                { NSView::initWithFrame(NSView::alloc(mtm), r(16.0, y, w - 32.0, RESULT_ROW_H)) };
            let image = poster_view(mtm, r(0.0, 2.0, 39.0, RESULT_ROW_H - 4.0));
            let tw = w - 32.0 - 50.0 - 120.0;
            let heading = text(
                mtm,
                "",
                r(50.0, RESULT_ROW_H - 20.0, tw, 17.0),
                false,
                false,
            );
            heading.setFont(Some(&NSFont::boldSystemFontOfSize(12.0)));
            heading.setLineBreakMode(objc2_app_kit::NSLineBreakMode::ByTruncatingTail);
            let overview = text(mtm, "", r(50.0, 4.0, tw, RESULT_ROW_H - 26.0), false, true);
            wrap(&overview, 2);
            let choose = btn(
                mtm,
                &labels.choose,
                r(w - 32.0 - 112.0, (RESULT_ROW_H - 26.0) / 2.0, 112.0, 26.0),
                c,
                sel!(onTmdbPick:),
            );
            choose.setTag(i as isize);
            view.addSubview(&image);
            view.addSubview(&heading);
            view.addSubview(&overview);
            view.addSubview(&choose);
            view.setHidden(true);
            page.addSubview(&view);
            rows.push(ResultRow {
                view,
                image,
                heading,
                overview,
            });
        }
        let credit = text(
            mtm,
            &labels.credit,
            r(16.0, 12.0, w - 32.0, 16.0),
            false,
            true,
        );
        page.addSubview(&credit);
        win.setContentView(Some(&page));
        // No size, so never seen: Escape presses it, from the field too, as a Cancel button.
        let close = btn(
            mtm,
            &crate::strings::get("gui.btn.cancel"),
            r(0.0, 0.0, 0.0, 0.0),
            &win,
            sel!(performClose:),
        );
        close.setKeyEquivalent(&NSString::from_str("\u{1b}"));
        close.setRefusesFirstResponder(true);
        page.addSubview(&close);
        // `windowWillClose:` ends the search.
        win.setDelegate(Some(objc2::runtime::ProtocolObject::from_ref(c)));
        SearchWindow {
            win,
            field,
            note,
            rows,
            shown: RefCell::new(None),
        }
    }

    fn fill(&self, v: &SearchView) {
        if self.shown.borrow().as_ref() == Some(v) {
            return;
        }
        set_text(&self.note, &v.note);
        let old = self.shown.replace(Some(v.clone()));
        for (i, row) in self.rows.iter().enumerate() {
            let now = v.results.get(i);
            row.view.setHidden(now.is_none());
            let Some(now) = now else { continue };
            set_text(&row.heading, &now.heading);
            set_text(&row.overview, &now.overview);
            row.overview
                .setToolTip(Some(&NSString::from_str(&now.overview)));
            let before = old.as_ref().and_then(|o| o.results.get(i));
            if before.is_none_or(|b| b.poster != now.poster) {
                show_poster(&row.image, now.poster.as_ref());
            }
        }
    }
}

// Let a label wrap onto up to `lines` lines, the last ending in "…".
pub(super) fn wrap(l: &NSTextField, lines: isize) {
    l.setUsesSingleLineMode(false);
    l.setMaximumNumberOfLines(lines);
    if let Some(cell) = l.cell() {
        cell.setWraps(true);
        cell.setTruncatesLastVisibleLine(true);
    }
}

impl Controller {
    /// Present a fresh window for the search the core just opened.
    pub(super) fn show_tmdb_search(&self, mtm: MainThreadMarker) {
        self.close_tmdb_window();
        let view = self.ivars().app.borrow().view().search;
        let query = view.map_or_else(String::new, |v| v.query);
        let w = Rc::new(SearchWindow::new(mtm, &query, self));
        *self.ivars().win_tmdb.borrow_mut() = Some(w.clone());
        w.win.center();
        w.win.makeKeyAndOrderFront(None);
        w.win.makeFirstResponder(Some(&w.field));
    }

    /// Follow the core: its results while the search is open, closed once it is done.
    pub(super) fn render_tmdb_search(&self, view: Option<&SearchView>) {
        match view {
            Some(v) => {
                let open = self.ivars().win_tmdb.borrow().clone();
                if let Some(w) = open {
                    w.fill(v);
                }
            }
            None => self.close_tmdb_window(),
        }
    }

    pub(super) fn close_tmdb_window(&self) {
        let open = self.ivars().win_tmdb.borrow_mut().take();
        if let Some(w) = open {
            w.win.close();
        }
    }

    /// Search for what the window's field holds.
    pub(super) fn find_on_tmdb(&self) {
        let open = self.ivars().win_tmdb.borrow().clone();
        if let Some(w) = open {
            let query = w.field.stringValue().to_string();
            self.step(|a| a.search_tmdb(&query));
        }
    }
}
