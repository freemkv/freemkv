//! The TMDB parts of the Windows shell: the disc page's match row and the search window. The
//! core searches, fetches the posters and applies the choice; these only show it.

use super::*;
use crate::ui::{DetailsView, Poster, SEARCH_RESULTS, SearchView};

use std::cell::Cell;

fn rect(r: lay::Rect) -> w::RECT {
    w::RECT {
        left: r.x,
        top: r.y,
        right: r.x + r.w,
        bottom: r.y + r.h,
    }
}

/// A poster decoded for painting. Windows' own picture loader reads JPEG, which TMDB serves
/// nearly every poster as, but not PNG: such an entry shows without a poster here.
#[derive(Default)]
struct Picture {
    poster: Option<Poster>,
    decoded: Option<w::IPicture>,
}

impl Picture {
    // Whether `poster` was a change.
    fn set(&mut self, poster: Option<&Poster>) -> bool {
        if self.poster.as_ref() == poster {
            return false;
        }
        self.poster = poster.cloned();
        self.decoded = poster.and_then(|p| {
            let stream = w::SHCreateMemStream(p).ok()?;
            w::OleLoadPicture(&stream, None, true).ok()
        });
        true
    }

    fn paint(&self, hdc: &w::HDC, r: lay::Rect) {
        if let Some(picture) = &self.decoded {
            let _ = hdc.SetStretchBltMode(co::STRETCH_MODE::HALFTONE);
            let (at, size) = (w::POINT::with(r.x, r.y), w::SIZE::with(r.w, r.h));
            let _ = picture.Render(hdc, Some(at), Some(size), None, None, None);
        }
    }
}

// A one-line text whose `&` is shown, not an accelerator.
fn line(parent: &(impl GuiParent + 'static), text: &str, size: (i32, i32)) -> gui::Label {
    gui::Label::new(
        parent,
        gui::LabelOpts {
            text,
            size,
            control_style: co::SS::LEFT | co::SS::ENDELLIPSIS | co::SS::NOPREFIX,
            ..Default::default()
        },
    )
}

fn set_text(l: &gui::Label, text: &str) {
    if l.hwnd().GetWindowText().unwrap_or_default() != text {
        let _ = l.hwnd().SetWindowText(text);
    }
}

/// The disc page's TMDB button, the match and its poster, and the name the rip saves as.
#[derive(Clone)]
pub(super) struct MatchRow {
    btn: gui::Button,
    status: gui::Label,
    saves_as: gui::Label,
    picture: Rc<RefCell<Picture>>,
    /// Where the poster is painted; `None` while the row is hidden.
    at: Rc<Cell<Option<lay::Rect>>>,
}

impl MatchRow {
    pub(super) fn new(wnd: &gui::WindowMain, s: lay::Scale) -> Self {
        let btn = gui::Button::new(
            wnd,
            gui::ButtonOpts {
                text: &crate::ui::tmdb_labels().open,
                width: s.px(140),
                height: s.px(26),
                ctrl_id: ID_SEARCH_TMDB,
                ..Default::default()
            },
        );
        MatchRow {
            btn,
            status: line(wnd, "", (s.px(400), s.px(16))),
            saves_as: line(wnd, "", (s.px(400), s.px(16))),
            picture: Rc::default(),
            at: Rc::default(),
        }
    }

    pub(super) fn events(&self, shell: &Shell) {
        let sh = shell.clone();
        self.btn.on().bn_clicked(move || {
            sh.act(Cmd::SearchTmdb);
            Ok(())
        });
        let (me, wnd) = (self.clone(), shell.wnd.clone());
        shell.wnd.on().wm_paint(move || {
            let hdc = wnd.hwnd().BeginPaint()?;
            if let Some(r) = me.at.get() {
                me.picture.borrow().paint(&hdc, r);
            }
            Ok(())
        });
    }

    /// Lay the row out in `area` (empty while the details are hidden).
    pub(super) fn relayout(&self, dpi: u32, area: lay::Rect, wnd: &gui::WindowMain) {
        let label = self.btn.hwnd().GetWindowText().unwrap_or_default();
        let btn_w = text_width(self.btn.hwnd(), &label) + lay::Scale::new(dpi).px(28);
        let poster = self.picture.borrow().decoded.is_some();
        let l = lay::match_row(dpi, area, btn_w, poster);
        put(&self.btn, l.btn);
        put(&self.status, l.status);
        put(&self.saves_as, l.saves_as);
        let at = (area.h > 0 && poster).then_some(l.poster);
        let was = self.at.replace(at);
        if was != at {
            for r in [was, at].into_iter().flatten() {
                let _ = wnd.hwnd().InvalidateRect(Some(&rect(r)), true);
            }
        }
    }

    pub(super) fn show(&self, visible: bool) {
        show(&self.btn, visible);
        show(&self.status, visible);
        show(&self.saves_as, visible);
    }

    pub(super) fn fill(&self, v: Option<&DetailsView>, wnd: &gui::WindowMain) {
        if let Some(v) = v {
            set_text(&self.status, &v.tmdb);
            set_text(&self.saves_as, &v.saves_as);
        }
        let changed = (self.picture.borrow_mut()).set(v.and_then(|v| v.poster.as_ref()));
        if let Some(r) = self.at.get().filter(|_| changed) {
            let _ = wnd.hwnd().InvalidateRect(Some(&rect(r)), true);
        }
    }

    pub(super) fn relocalize(&self) {
        let _ = (self.btn.hwnd()).SetWindowText(&crate::ui::tmdb_labels().open);
    }
}

#[derive(Clone)]
struct ResultRow {
    heading: gui::Label,
    overview: gui::Label,
    choose: gui::Button,
}

/// The search window: a field, the core's note, and a fixed row per possible result. Built
/// once with the main window and hidden, like Settings and About.
#[derive(Clone)]
pub(super) struct SearchWindow {
    wnd: gui::WindowModeless,
    field: gui::Edit,
    find: gui::Button,
    note: gui::Label,
    credit: gui::Label,
    rows: Vec<ResultRow>,
    pictures: Rc<RefCell<Vec<Picture>>>,
    shown: Rc<RefCell<Option<SearchView>>>,
}

impl SearchWindow {
    pub(super) fn new(parent: &gui::WindowMain) -> Self {
        let labels = crate::ui::tmdb_labels();
        // As with Settings: built before the main window exists, at the system DPI.
        let dpi = system_dpi();
        let s = lay::Scale::new(dpi);
        let l = lay::search_window(dpi, SEARCH_RESULTS);
        let wnd = gui::WindowModeless::new(
            parent,
            gui::WindowModelessOpts {
                title: &labels.title,
                class_name: "FmkvTmdbSearch",
                size: l.size,
                style: co::WS::CAPTION | co::WS::SYSMENU | co::WS::CLIPCHILDREN | co::WS::BORDER,
                ex_style: co::WS_EX::LEFT | co::WS_EX::DLGMODALFRAME,
                ..Default::default()
            },
        );
        let field = gui::Edit::new(
            &wnd,
            gui::EditOpts {
                position: (l.field.x, l.field.y),
                width: l.field.w,
                height: l.field.h,
                ..Default::default()
            },
        );
        let find = gui::Button::new(
            &wnd,
            gui::ButtonOpts {
                text: &labels.search,
                position: (l.find.x, l.find.y),
                width: l.find.w,
                height: l.find.h,
                ..Default::default()
            },
        );
        let label = |text: &str, r: lay::Rect, style: co::SS| {
            gui::Label::new(
                &wnd,
                gui::LabelOpts {
                    text,
                    position: (r.x, r.y),
                    size: (r.w, r.h),
                    control_style: co::SS::LEFT | co::SS::NOPREFIX | style,
                    ..Default::default()
                },
            )
        };
        let note = label("", l.note, co::SS::LEFT);
        let rows = (l.rows.iter())
            .map(|r| ResultRow {
                heading: label("", r.heading, co::SS::ENDELLIPSIS),
                overview: label("", r.overview, co::SS::EDITCONTROL),
                choose: gui::Button::new(
                    &wnd,
                    gui::ButtonOpts {
                        text: &labels.choose,
                        position: (r.choose.x, r.choose.y),
                        width: r.choose.w,
                        height: s.px(26),
                        ..Default::default()
                    },
                ),
            })
            .collect();
        let credit = label(&labels.credit, l.credit, co::SS::LEFT);
        SearchWindow {
            wnd,
            field,
            find,
            note,
            credit,
            rows,
            pictures: Rc::new(RefCell::new(
                (0..SEARCH_RESULTS).map(|_| Picture::default()).collect(),
            )),
            shown: Rc::default(),
        }
    }

    pub(super) fn events(&self, shell: &Shell) {
        let (me, sh) = (self.clone(), shell.clone());
        self.find.on().bn_clicked(move || {
            me.search(&sh);
            Ok(())
        });
        // Enter in the field arrives as the dialog's default command, Escape as its cancel.
        let (me, sh) = (self.clone(), shell.clone());
        (self.wnd.on()).wm_command(co::DLGID::OK.raw(), co::BN::CLICKED, move || {
            if w::HWND::GetFocus().as_ref() == Some(me.field.hwnd()) {
                me.search(&sh);
            }
            Ok(())
        });
        let (me, sh) = (self.clone(), shell.clone());
        (self.wnd.on()).wm_command(co::DLGID::CANCEL.raw(), co::BN::CLICKED, move || {
            me.dismiss(&sh);
            Ok(())
        });
        // Hidden, not destroyed: it is built once and reused.
        let (me, sh) = (self.clone(), shell.clone());
        self.wnd.on().wm_close(move || {
            me.dismiss(&sh);
            Ok(())
        });
        for (index, row) in self.rows.iter().enumerate() {
            let sh = shell.clone();
            row.choose.on().bn_clicked(move || {
                let fx = sh.app_mut(|a| a.pick_tmdb(index));
                sh.perform(fx);
                Ok(())
            });
        }
        let me = self.clone();
        self.wnd.on().wm_paint(move || {
            let hdc = me.wnd.hwnd().BeginPaint()?;
            let l = lay::search_window(system_dpi(), SEARCH_RESULTS);
            for (picture, row) in me.pictures.borrow().iter().zip(&l.rows) {
                picture.paint(&hdc, row.poster);
            }
            Ok(())
        });
    }

    fn search(&self, sh: &Shell) {
        let query = self.field.text().unwrap_or_default();
        let fx = sh.app_mut(|a| a.search_tmdb(&query));
        sh.perform(fx);
    }

    fn dismiss(&self, sh: &Shell) {
        self.hide();
        sh.app_mut(|a| a.close_tmdb_search());
    }

    fn hide(&self) {
        let _ = self.wnd.hwnd().ShowWindow(co::SW::HIDE);
    }

    /// Present it for the search the core just opened.
    pub(super) fn show(&self, query: &str) {
        let _ = self.field.set_text(query);
        let _ = self.wnd.hwnd().ShowWindow(co::SW::SHOW);
        apply_ui_font(self.wnd.hwnd(), system_dpi());
        self.wnd.hwnd().SetForegroundWindow();
        let _ = self.field.focus();
    }

    /// Follow the core: its results while the search is open, hidden once it is done.
    pub(super) fn render(&self, view: Option<&SearchView>) {
        if self.shown.borrow().as_ref() == view {
            return;
        }
        *self.shown.borrow_mut() = view.cloned();
        let Some(v) = view else {
            self.hide();
            return;
        };
        set_text(&self.note, &v.note);
        let mut repaint = false;
        for (i, row) in self.rows.iter().enumerate() {
            let result = v.results.get(i);
            if let Some(r) = result {
                set_text(&row.heading, &r.heading);
                set_text(&row.overview, &r.overview);
            }
            show(&row.heading, result.is_some());
            show(&row.overview, result.is_some());
            show(&row.choose, result.is_some());
            if let Some(picture) = self.pictures.borrow_mut().get_mut(i) {
                repaint |= picture.set(result.and_then(|r| r.poster.as_ref()));
            }
        }
        if repaint {
            let _ = self.wnd.hwnd().InvalidateRect(None, true);
        }
    }

    pub(super) fn relocalize(&self) {
        let labels = crate::ui::tmdb_labels();
        let _ = self.wnd.hwnd().SetWindowText(&labels.title);
        let _ = self.find.hwnd().SetWindowText(&labels.search);
        let _ = self.credit.hwnd().SetWindowText(&labels.credit);
        for row in &self.rows {
            let _ = row.choose.hwnd().SetWindowText(&labels.choose);
        }
    }
}
