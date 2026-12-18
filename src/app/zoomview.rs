//! Zoom and pan of a picture, shared by the viewer (F3) and quick view (Ctrl+Q).
//!
//! A toolbar with the zoom modes (fit, fill, fit width) and a zoom slider (the
//! + / − / 0 keys zoom too); on the picture itself the wheel and a touchpad pinch zoom towards the
//! pointer, a drag pans, a drag with Shift (or any drag while the picture fits)
//! selects an area to zoom to, and a double-click switches between "Fit" and 100 %.

use super::*;
use eframe::egui::{Pos2, Vec2};

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub(super) enum Mode {
    /// The whole picture in the view, never larger than its own size.
    #[default]
    Fit,
    /// The view filled, the picture cut at two edges.
    Fill,
    /// The picture as wide as the view, scrolled from the top.
    Width,
    /// The picture's own size.
    Actual,
    /// Whatever the wheel, pinch, buttons or slider set.
    Free,
}

/// Zoom limits relative to the picture's own size.
const MIN_ZOOM: f32 = 0.05;
const MAX_ZOOM: f32 = 32.0;
/// One step of the − / + keys.
const STEP: f32 = 1.25;

#[derive(Default)]
pub(super) struct ZoomView {
    mode: Mode,
    /// Screen points per texture pixel, as drawn last.
    zoom: f32,
    /// Shift of the picture's centre from the view's centre, in points.
    offset: Vec2,
    /// Zoom asked for in the toolbar (screen points per texture pixel), applied
    /// around the view's centre when the picture is drawn.
    pending: Option<f32>,
    /// Texture pixels per pixel of the original picture, as drawn last.
    ratio: f32,
    /// Where a drag that selects an area to zoom to began.
    select: Option<Pos2>,
}

impl ZoomView {
    /// Back to "Fit", for the next picture.
    pub(super) fn reset(&mut self) {
        *self = ZoomView::default();
    }

    fn set_mode(&mut self, mode: Mode) {
        self.mode = mode;
        self.pending = None;
        // "Fit width" starts at the top of the picture (clamped when drawn)
        self.offset = if mode == Mode::Width { Vec2::new(0.0, f32::INFINITY) } else { Vec2::ZERO };
    }

    fn ratio(&self) -> f32 {
        if self.ratio > 0.0 { self.ratio } else { 1.0 }
    }

    /// Zoom in percent of the picture's own size.
    fn percent(&self) -> f32 {
        self.zoom / self.ratio() * 100.0
    }

    /// Modes, then the zoom slider.
    pub(super) fn toolbar(&mut self, ui: &mut Ui) {
        ui.spacing_mut().item_spacing.x = 4.0;
        let modes = [
            (Mode::Fit, tr!("Вписать", "Fit"), tr!("Вся картинка в окне", "The whole picture in the window")),
            (Mode::Fill, tr!("Заполнить", "Fill"), tr!("Картинка заполняет окно, края обрезаются", "The picture fills the window, the edges are cut")),
            (Mode::Width, tr!("По ширине", "Width"), tr!("По ширине окна, с прокруткой сверху вниз", "As wide as the window, scrolled from the top")),
        ];
        for (mode, label, hint) in modes {
            if ui.selectable_label(self.mode == mode, label).on_hover_text(hint).clicked() {
                self.set_mode(mode);
            }
        }
        ui.add_space(8.0);
        let mut percent = self.percent();
        let slider = egui::Slider::new(&mut percent, MIN_ZOOM * 100.0..=MAX_ZOOM * 100.0)
            .logarithmic(true)
            .show_value(false);
        if ui.add(slider).on_hover_text(tr!("Масштаб", "Zoom")).changed() {
            self.pending = Some(percent / 100.0 * self.ratio());
        }
    }

    /// Draw `texture` in `view` and handle zooming and panning on it. `dims` is the
    /// picture's own size (0 when unknown); `keys` lets + / − / 0 zoom too.
    pub(super) fn show(&mut self, ui: &mut Ui, view: Rect, texture: &egui::TextureHandle, dims: (u32, u32), tint: Color32, keys: bool) -> Response {
        let native = texture.size_vec2();
        self.ratio = if dims.0 > 0 { native.x / dims.0 as f32 } else { 1.0 };
        let ratio = self.ratio;
        let (min, max) = (MIN_ZOOM * ratio, MAX_ZOOM * ratio);
        let actual = 1.0 / ratio;
        let fit = (view.width() / native.x).min(view.height() / native.y).min(1.0);
        match self.mode {
            Mode::Fit => self.zoom = fit,
            Mode::Fill => self.zoom = (view.width() / native.x).max(view.height() / native.y),
            Mode::Width => self.zoom = view.width() / native.x,
            Mode::Actual => self.zoom = actual,
            Mode::Free => {}
        }
        if !(self.zoom.is_finite() && self.zoom > 0.0) {
            self.zoom = fit;
        }

        let resp = ui.interact(view, ui.scope_id().with("zoom-view"), Sense::click_and_drag());
        let pointer = resp.hover_pos();
        let zoom_to = |this: &mut Self, target: f32, anchor: Option<Pos2>| {
            let target = target.clamp(min, max);
            let anchor = anchor.unwrap_or(view.center()) - view.center();
            // keep the point of the picture under `anchor` where it is
            if this.offset.is_finite() {
                this.offset = anchor - (anchor - this.offset) * (target / this.zoom);
            }
            this.zoom = target;
            this.mode = Mode::Free;
        };
        if let Some(target) = self.pending.take() {
            zoom_to(self, target, None);
        }
        if keys && !ui.ctx().egui_wants_keyboard_input() {
            let (plus, minus, zero) = ui.input(|i| {
                (
                    i.key_pressed(Key::Plus) || i.key_pressed(Key::Equals),
                    i.key_pressed(Key::Minus),
                    i.key_pressed(Key::Num0),
                )
            });
            if plus {
                zoom_to(self, self.zoom * STEP, None);
            } else if minus {
                zoom_to(self, self.zoom / STEP, None);
            } else if zero {
                self.set_mode(Mode::Actual);
                self.zoom = actual;
            }
        }
        if resp.double_clicked() {
            if self.mode == Mode::Fit || (self.zoom - fit).abs() < 1e-4 {
                zoom_to(self, actual.max(fit * 2.0), pointer);
            } else {
                self.set_mode(Mode::Fit);
                self.zoom = fit;
            }
        }
        if resp.hovered() {
            // pinch (and Ctrl+wheel) come as a zoom factor, the plain wheel as scroll;
            // the scroll is taken so nothing behind the picture scrolls with it
            let (pinch, wheel) = ui.input_mut(|i| {
                let wheel = i.smooth_scroll_delta.y;
                i.smooth_scroll_delta = Vec2::ZERO;
                (i.zoom_delta(), wheel)
            });
            let factor = pinch * (wheel * 0.0025).exp();
            if (factor - 1.0).abs() > 1e-4 {
                zoom_to(self, self.zoom * factor, pointer);
            }
        }

        // a drag with Shift, or any drag while the picture fits and there is nothing
        // to pan, selects an area; letting go zooms to it
        let fits = |zoom: f32| {
            let size = native * zoom;
            size.x <= view.width() + 0.5 && size.y <= view.height() + 0.5
        };
        let shift = ui.input(|i| i.modifiers.shift);
        if resp.drag_started_by(egui::PointerButton::Primary) && (shift || fits(self.zoom)) {
            self.select = ui.input(|i| i.pointer.press_origin());
        }
        let now = resp.interact_pointer_pos().or_else(|| ui.input(|i| i.pointer.latest_pos()));
        let selection = match (self.select, now) {
            (Some(start), Some(now)) => Some(Rect::from_two_pos(start, now)),
            _ => None,
        };
        if resp.drag_stopped() {
            if let (Some(sel), true) = (selection, self.offset.is_finite()) {
                let picture = Rect::from_center_size(view.center() + self.offset, native * self.zoom);
                let sel = sel.intersect(picture);
                if sel.width() > 6.0 && sel.height() > 6.0 {
                    let target = (self.zoom * (view.width() / sel.width()).min(view.height() / sel.height())).clamp(min, max);
                    // the selection's centre, in points of the picture from its centre
                    let at = (sel.center() - picture.center()) / self.zoom;
                    self.offset = -at * target;
                    self.zoom = target;
                    self.mode = Mode::Free;
                }
            }
            self.select = None;
        }
        let selecting = self.select.is_some();

        let size = native * self.zoom;
        let draggable = !fits(self.zoom);
        if resp.dragged() && draggable && !selecting {
            if !self.offset.is_finite() {
                self.offset = Vec2::ZERO;
            }
            self.offset += resp.drag_delta();
        }
        // the picture never leaves the view: centred along a side that fits, its
        // edges kept at the borders along a side that does not
        let slack = ((size - view.size()) * 0.5).max(Vec2::ZERO);
        let clamp = |v: f32, s: f32| if v.is_nan() { 0.0 } else { v.clamp(-s, s) };
        self.offset = Vec2::new(clamp(self.offset.x, slack.x), clamp(self.offset.y, slack.y));
        if selecting || (resp.hovered() && (shift || !draggable)) {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
        } else if draggable && resp.hovered() {
            ui.ctx().set_cursor_icon(if resp.dragged() { egui::CursorIcon::Grabbing } else { egui::CursorIcon::Grab });
        }

        let p = ui.painter_at(view);
        p.rect_filled(view, rad(8.0), INPUT_BG());
        let r = Rect::from_center_size(view.center() + self.offset, size);
        p.image(texture.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), tint);
        if let (true, Some(sel)) = (selecting, selection) {
            let accent = BLUE();
            p.rect_filled(sel, 0.0, accent.gamma_multiply(0.15));
            p.rect_stroke(sel, 0.0, egui::Stroke::new(1.5, accent), egui::StrokeKind::Inside);
        }
        resp
    }
}
