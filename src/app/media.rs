//! Audio and video playback in the viewer (F3), by the Media Foundation media
//! engine built into Windows: nothing to ship with the app, and it plays what
//! Windows itself plays (MP3, AAC, FLAC, WAV, WMA, MP4/H.264, MKV, AVI, WMV …,
//! more with codec extensions from the Store).
//!
//! The engine lives on a thread of its own. Video frames are drawn by the engine
//! into a Direct3D texture, copied to memory and handed to the UI as pictures,
//! scaled down to at most [`MAX_FRAME`] — enough for the viewer, and cheap to copy.

use super::*;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::Duration;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, Weak};

/// Video frames are scaled to fit this size (width, height).
const MAX_FRAME: (u32, u32) = (1280, 800);

pub(super) fn is_audio_extension(ext: &str) -> bool {
    matches!(ext, "mp3" | "wav" | "flac" | "m4a" | "aac" | "wma" | "ogg" | "oga" | "opus" | "aif" | "aiff" | "ac3" | "amr" | "mka")
}

pub(super) fn is_video_extension(ext: &str) -> bool {
    // not "ts": that is TypeScript far more often than an MPEG stream
    matches!(ext, "mp4" | "m4v" | "mov" | "mkv" | "avi" | "wmv" | "webm" | "3gp" | "3g2" | "mpg" | "mpeg" | "m2ts" | "mts" | "asf" | "flv")
}

pub(super) fn is_media_extension(ext: &str) -> bool {
    is_audio_extension(ext) || is_video_extension(ext)
}

/// Player volume (0…1): the last one set, so the next file starts at the same
/// level. Loaded from and saved to the settings (`Settings::media_volume`).
static VOLUME: AtomicU32 = AtomicU32::new(0x3F80_0000); // 1.0

pub(super) fn saved_volume() -> f32 {
    f32::from_bits(VOLUME.load(Ordering::Relaxed))
}

/// Start playing as soon as a file is opened (`Settings::media_autoplay`).
static AUTOPLAY: AtomicBool = AtomicBool::new(true);

pub(super) fn set_autoplay(on: bool) {
    AUTOPLAY.store(on, Ordering::Relaxed);
}

pub(super) fn autoplay() -> bool {
    AUTOPLAY.load(Ordering::Relaxed)
}

/// Play the file again and again (`Settings::media_loop`): the repeat button.
static REPEAT: AtomicBool = AtomicBool::new(false);

pub(super) fn set_repeat(on: bool) {
    REPEAT.store(on, Ordering::Relaxed);
}

pub(super) fn repeat() -> bool {
    REPEAT.load(Ordering::Relaxed)
}

/// Show the music visualiser (`Settings::media_visualizer`): its button on the player.
static VISUALIZER: AtomicBool = AtomicBool::new(true);

pub(super) fn set_visualizer(on: bool) {
    VISUALIZER.store(on, Ordering::Relaxed);
}

pub(super) fn visualizer() -> bool {
    VISUALIZER.load(Ordering::Relaxed)
}

pub(super) fn set_saved_volume(volume: f32) {
    let volume = if volume.is_finite() { volume.clamp(0.0, 1.0) } else { 1.0 };
    VOLUME.store(volume.to_bits(), Ordering::Relaxed);
}

/// What the UI shows about the playback.
#[derive(Clone, Default)]
pub(super) struct State {
    /// The file was opened: duration and the kind of streams are known.
    pub ready: bool,
    /// Seconds; 0 while unknown.
    pub duration: f64,
    pub position: f64,
    pub paused: bool,
    pub ended: bool,
    pub has_video: bool,
    /// The video's own size in pixels.
    pub video_size: (u32, u32),
    pub error: Option<String>,
}

#[derive(Default)]
struct Shared {
    state: State,
    /// A new video frame not yet taken by the UI.
    frame: Option<egui::ColorImage>,
}

pub(super) enum Cmd {
    Play,
    Pause,
    Seek(f64),
    Volume(f32),
    Repeat(bool),
}

/// One file being played; dropping it stops the playback.
pub(super) struct Player {
    id: u64,
    tx: Sender<Cmd>,
    shared: Arc<Mutex<Shared>>,
    /// The music's spectrum for the visualiser; `None` for videos.
    spectrum: Option<Arc<spectrum::Spectrum>>,
}

/// The player that plays now. Only one plays at a time: when another one starts
/// (the viewer F3 opened over quick view Ctrl+Q, or play pressed in the other
/// one), the previous one pauses.
struct Active {
    id: u64,
    tx: Sender<Cmd>,
    shared: Weak<Mutex<Shared>>,
}

static ACTIVE: Mutex<Option<Active>> = Mutex::new(None);
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn active() -> std::sync::MutexGuard<'static, Option<Active>> {
    ACTIVE.lock().unwrap_or_else(|e| e.into_inner())
}

impl Player {
    /// Start playing `file`. `temp` — a temporary copy to delete once the engine
    /// has let go of it (files from ZIP folders and remote drives).
    /// `play` — start at once, otherwise wait paused on the first frame.
    pub(super) fn start(file: PathBuf, temp: bool, play: bool, ctx: egui::Context) -> Self {
        let (tx, rx) = mpsc::channel();
        let shared = Arc::new(Mutex::new(Shared::default()));
        shared.lock().unwrap_or_else(|e| e.into_inner()).state.paused = !play;
        let state = shared.clone();
        let audio = file.extension().is_some_and(|e| is_audio_extension(&e.to_string_lossy().to_ascii_lowercase()));
        let spectrum = audio.then(|| Arc::new(spectrum::Spectrum::default()));
        let analysis = spectrum.clone();
        let spawned = std::thread::Builder::new().name("quokka-media".into()).spawn(move || {
            let decoder = analysis.clone().and_then(|s| {
                let file = file.clone();
                std::thread::Builder::new().name("quokka-spectrum".into()).spawn(move || spectrum::analyse(&file, &s)).ok()
            });
            let result = engine::run(&file, play, rx, &state, &ctx);
            if let Err(e) = result {
                lock(&state).state.error = Some(e);
                ctx.request_repaint();
            }
            // the decoder must let go of the file before a temporary copy is deleted
            if let (Some(s), Some(decoder)) = (&analysis, decoder) {
                s.stop();
                let _ = decoder.join();
            }
            if temp {
                let _ = std::fs::remove_file(&file);
            }
        });
        if let Err(e) = spawned {
            lock(&shared).state.error = Some(e.to_string());
        }
        let _ = tx.send(Cmd::Volume(saved_volume()));
        let _ = tx.send(Cmd::Repeat(repeat()));
        let player = Self { id: NEXT_ID.fetch_add(1, Ordering::Relaxed), tx, shared, spectrum };
        if play {
            player.make_active();
        }
        player
    }

    /// Pause the player that played until now, if it is another one, and become
    /// the one that plays.
    fn make_active(&self) {
        let mut active = active();
        if let Some(prev) = active.as_ref()
            && prev.id != self.id
        {
            let _ = prev.tx.send(Cmd::Pause);
            if let Some(shared) = prev.shared.upgrade() {
                lock(&shared).state.paused = true;
            }
        }
        *active = Some(Active { id: self.id, tx: self.tx.clone(), shared: Arc::downgrade(&self.shared) });
    }

    pub(super) fn state(&self) -> State {
        lock(&self.shared).state.clone()
    }

    pub(super) fn take_frame(&self) -> Option<egui::ColorImage> {
        lock(&self.shared).frame.take()
    }

    pub(super) fn play(&self) {
        self.make_active();
        let _ = self.tx.send(Cmd::Play);
        let mut s = lock(&self.shared);
        s.state.paused = false;
        s.state.ended = false;
    }

    pub(super) fn pause(&self) {
        let _ = self.tx.send(Cmd::Pause);
        lock(&self.shared).state.paused = true;
    }

    pub(super) fn toggle(&self) {
        let s = self.state();
        if s.paused || s.ended {
            if s.ended {
                self.seek(0.0);
            }
            self.play();
        } else {
            self.pause();
        }
    }

    pub(super) fn seek(&self, seconds: f64) {
        let mut s = lock(&self.shared);
        let to = if s.state.duration > 0.0 { seconds.clamp(0.0, s.state.duration) } else { seconds.max(0.0) };
        s.state.position = to;
        s.state.ended = false;
        drop(s);
        let _ = self.tx.send(Cmd::Seek(to));
    }

    pub(super) fn set_repeat(&self, on: bool) {
        set_repeat(on);
        let _ = self.tx.send(Cmd::Repeat(on));
    }

    pub(super) fn set_volume(&self, volume: f32) {
        set_saved_volume(volume);
        let _ = self.tx.send(Cmd::Volume(saved_volume()));
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let mut active = active();
        if active.as_ref().is_some_and(|a| a.id == self.id) {
            // the stored sender would keep the engine thread alive
            *active = None;
        }
    }
}

fn lock(shared: &Mutex<Shared>) -> std::sync::MutexGuard<'_, Shared> {
    shared.lock().unwrap_or_else(|e| e.into_inner())
}

/// The player as drawn in the viewer (F3) and in quick view (Ctrl+Q): the video
/// picture or a music card, and the playback controls under it.
pub(super) struct MediaView {
    player: Player,
    /// The latest video frame.
    frame: Option<egui::TextureHandle>,
    /// Where the seek slider is held while it is dragged.
    drag: Option<f64>,
    /// A seek asked for and when: the slider stays there until the engine
    /// reports it, rather than jumping back to the old position for a moment.
    seeking: Option<(f64, std::time::Instant)>,
    /// Filling the screen (see [`Fullscreen`]).
    fullscreen: Option<Fullscreen>,
    ctx: egui::Context,
    /// The music visualiser.
    bars: spectrum::Bars,
    /// A click on the video waiting to be told from a double-click: it plays or
    /// pauses only once no second click came (a double-click is full screen).
    click: Option<std::time::Instant>,
}

impl MediaView {
    pub(super) fn new(file: PathBuf, temp: bool, ctx: &egui::Context) -> Self {
        Self {
            player: Player::start(file, temp, autoplay(), ctx.clone()),
            frame: None,
            drag: None,
            seeking: None,
            fullscreen: None,
            ctx: ctx.clone(),
            bars: spectrum::Bars::default(),
            click: None,
        }
    }

    /// `base` (size and type) with the video size and the length once known.
    pub(super) fn describe(&self, base: &str) -> String {
        let state = self.player.state();
        let mut info = base.to_string();
        if state.has_video && state.video_size.0 > 0 {
            info = format!("{} × {} · {info}", state.video_size.0, state.video_size.1);
        }
        if state.duration > 0.0 {
            info = format!("{info} · {}", format_time(state.duration));
        }
        info
    }

    /// Fill the whole screen with the player, or go back.
    fn set_fullscreen(&mut self, on: bool) {
        match (on, &self.fullscreen) {
            (true, None) => {
                // the window may already be full screen (F11): then leave it so
                let window = self.ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
                if !window {
                    self.ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(true));
                }
                self.fullscreen = Some(Fullscreen { window: !window, active: std::time::Instant::now() });
                FULLSCREEN.store(true, Ordering::Relaxed);
            }
            (false, Some(f)) => {
                if f.window {
                    self.ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
                }
                self.fullscreen = None;
                FULLSCREEN.store(false, Ordering::Relaxed);
            }
            _ => {}
        }
        self.ctx.request_repaint();
    }

    /// Draw the player in at most `height`. `keys` — Space, arrows control it (the
    /// viewer; in quick view those keys move through the file list). In full
    /// screen the player covers the window and takes the keys in both.
    pub(super) fn ui(&mut self, ui: &mut Ui, height: f32, keys: bool) {
        let ctx = ui.ctx().clone();
        if let Some(image) = self.player.take_frame() {
            match &mut self.frame {
                Some(t) => t.set(image, egui::TextureOptions::LINEAR),
                None => self.frame = Some(ctx.load_texture("video-frame", image, egui::TextureOptions::LINEAR)),
            }
        }
        let mut state = self.player.state();
        if let Some((to, at)) = self.seeking {
            if (state.position - to).abs() < 0.5 || at.elapsed() > Duration::from_millis(1500) {
                self.seeking = None;
            } else {
                state.position = to;
            }
        }
        if let Some(to) = self.drag {
            state.position = to;
        }
        let full = self.fullscreen.is_some();
        let keys = keys || full;
        let mut seek_to = None;
        if keys {
            let (space, left, right, up, down, f, esc) = ui.input_mut(|i| {
                (
                    i.key_pressed(Key::Space),
                    i.key_pressed(Key::ArrowLeft),
                    i.key_pressed(Key::ArrowRight),
                    i.key_pressed(Key::ArrowUp),
                    i.key_pressed(Key::ArrowDown),
                    i.modifiers.is_none() && i.key_pressed(Key::F),
                    full && i.consume_key(Modifiers::NONE, Key::Escape),
                )
            });
            if space {
                self.player.toggle();
            }
            if left || right {
                seek_to = Some(state.position + if right { 5.0 } else { -5.0 });
            }
            if up || down {
                self.player.set_volume(saved_volume() + if up { 0.1 } else { -0.1 });
            }
            if (f && state.has_video) || esc {
                self.set_fullscreen(!full);
            }
        }

        let full = self.fullscreen.is_some();
        let seek_w;
        if full {
            // the place in the viewer or the pane keeps its size and says where the picture went
            let (area, _) = ui.allocate_exact_size(vec2(ui.available_width().max(1.0), height.clamp(60.0, 150.0)), Sense::hover());
            let p = ui.painter_at(area);
            p.rect_filled(area, rad(8.0), INPUT_BG());
            p.text(area.center(), Align2::CENTER_CENTER, tr!("Во весь экран · Esc — выйти", "Full screen · Esc to exit"), egui::FontId::proportional(13.0), MUTED());

            let screen = ctx.content_rect();
            let moved = ctx.input(|i| i.pointer.delta() != egui::Vec2::ZERO || i.pointer.any_down() || !i.events.is_empty());
            let fs = self.fullscreen.as_mut().expect("checked");
            if moved {
                fs.active = std::time::Instant::now();
            }
            let idle = fs.active.elapsed();
            let show_controls = idle < CONTROLS_SHOWN || state.paused || state.ended || self.drag.is_some();
            let layer = egui::LayerId::new(egui::Order::Foreground, Id::unique("media-fullscreen"));
            let mut w = 100.0;
            egui::Area::new(layer.id).order(egui::Order::Foreground).fixed_pos(screen.min).show(&ctx, |ui| {
                ui.set_min_size(screen.size());
                let (rect, picture) = ui.allocate_exact_size(screen.size(), Sense::click());
                ui.painter().rect_filled(rect, 0.0, Color32::BLACK);
                self.picture(ui, rect, &state, true);
                self.clicks(&picture, &state);
                if show_controls {
                    // a floating panel at the bottom centre, as in video players
                    let panel_w = (rect.width() - 80.0).clamp(320.0, 820.0);
                    let bar = Rect::from_center_size(pos2(rect.center().x, rect.bottom() - 40.0 - 30.0), vec2(panel_w, 60.0));
                    ui.painter().rect(bar, rad(14.0), Color32::from_black_alpha(190), Stroke::new(1.0, Color32::from_white_alpha(28)), egui::StrokeKind::Inside);
                    // clicks on the panel do not reach the picture under it
                    ui.interact(bar, Id::unique("media-fullscreen-panel"), Sense::click());
                    #[allow(deprecated)]
                    ui.scope_builder(egui::UiBuilder::new().max_rect(bar.shrink2(vec2(14.0, 13.0))).layout(egui::Layout::left_to_right(egui::Align::Center)), |ui| {
                        let (to, sw) = self.controls(ui, &state, true);
                        seek_to = seek_to.or(to);
                        w = sw;
                    });
                } else {
                    ctx.set_cursor_icon(egui::CursorIcon::None);
                }
            });
            ctx.move_to_top(layer);
            if show_controls && !(state.paused || state.ended) {
                // hide the controls once the mouse rests
                ctx.request_repaint_after(CONTROLS_SHOWN.saturating_sub(idle) + Duration::from_millis(20));
            }
            seek_w = w;
        } else {
            let mut height = height;
            if let Some(error) = &state.error {
                let r = ui.colored_label(RED, error);
                height -= r.rect.height() + 8.0;
                ui.add_space(8.0);
            }
            // room for the controls under the picture
            let picture_h = (height - 50.0).max(60.0);
            let video = state.has_video && state.video_size.0 > 0;
            // music fills the height, as a video does, whether its visualiser is on or off
            let visualiser = self.player.spectrum.is_some() && state.error.is_none();
            let area_h = if video || visualiser { picture_h } else { picture_h.min(150.0) };
            let (area, response) = ui.allocate_exact_size(vec2(ui.available_width().max(1.0), area_h), Sense::click());
            self.picture(ui, area, &state, false);
            self.clicks(&response, &state);
            ui.add_space(8.0);
            let (to, w) = ui.horizontal(|ui| self.controls(ui, &state, keys)).inner;
            seek_to = seek_to.or(to);
            seek_w = w;
        }

        if let Some(to) = seek_to {
            let to = if state.duration > 0.0 { to.clamp(0.0, state.duration) } else { to.max(0.0) };
            self.player.seek(to);
            self.seeking = Some((to, std::time::Instant::now()));
        }
        if !state.paused && !state.ended && state.error.is_none() {
            // the slider moves: redraw as often as it moves by a pixel, at most 60
            // times a second (video frames repaint on their own)
            let px = seek_w.max(1.0) as f64;
            let per_px = if state.duration > 0.0 { state.duration / px } else { 0.25 };
            ctx.request_repaint_after(Duration::from_secs_f64(per_px.clamp(1.0 / 60.0, 0.25)));
        }
    }

    /// The video picture (or the music card) in `area`.
    fn picture(&mut self, ui: &Ui, area: Rect, state: &State, full: bool) {
        let painter = ui.painter_at(area);
        let video = state.has_video && state.video_size.0 > 0;
        if video {
            painter.rect_filled(area, if full { rad(0.0) } else { rad(8.0) }, Color32::BLACK);
            if let Some(texture) = &self.frame {
                let (w, h) = (state.video_size.0 as f32, state.video_size.1 as f32);
                let scale = (area.width() / w).min(area.height() / h);
                let rect = Rect::from_center_size(area.center(), vec2(w * scale, h * scale));
                painter.image(texture.id(), rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
            }
            if state.paused && !state.ended {
                // a big play sign over the paused picture
                let c = area.center();
                painter.circle_filled(c, 28.0, Color32::from_black_alpha(140));
                play_sign(&painter, c, 1.6, Color32::WHITE);
            }
        } else {
            if !full {
                painter.rect_filled(area, rad(8.0), INPUT_BG());
            }
            if let Some(spectrum) = self.player.spectrum.as_ref().filter(|_| visualizer() && state.error.is_none()) {
                let playing = !state.paused && !state.ended;
                let target = if playing { spectrum.at(state.position) } else { None };
                if self.bars.step(target) {
                    ui.ctx().request_repaint();
                }
                self.bars.paint(&painter, area);
            } else {
                let icon = Rect::from_center_size(area.center(), vec2(64.0, 64.0));
                icons::glyph(&painter, icon, Glyph::Music, BLUE());
            }
            if !state.ready && state.error.is_none() {
                painter.text(area.center() + vec2(0.0, 48.0), Align2::CENTER_CENTER, tr!("Открытие…", "Opening…"), egui::FontId::proportional(13.0), MUTED());
            }
        }
    }

    /// Clicks on the picture: one plays or pauses, two switch full screen. For a
    /// video the single click waits out the double-click time, so going full
    /// screen does not pause it; music has no full screen and reacts at once.
    fn clicks(&mut self, response: &egui::Response, state: &State) {
        let video = state.has_video && state.video_size.0 > 0;
        if !video {
            self.click = None;
            if response.clicked() {
                self.player.toggle();
            }
            return;
        }
        // egui's own limit for the second click of a double-click
        let delay = Duration::from_secs_f64(self.ctx.options(|o| o.input_options.max_double_click_delay));
        if response.double_clicked() {
            self.click = None;
            self.set_fullscreen(self.fullscreen.is_none());
        } else if response.clicked() {
            self.click = Some(std::time::Instant::now());
        }
        if let Some(at) = self.click {
            let waited = at.elapsed();
            if waited >= delay {
                self.click = None;
                self.player.toggle();
            } else {
                self.ctx.request_repaint_after(delay - waited + Duration::from_millis(10));
            }
        }
    }

    /// The row of controls: play, repeat, time, seek bar, volume, full screen.
    /// Returns the seek asked for and the seek bar's width.
    fn controls(&mut self, ui: &mut Ui, state: &State, keys: bool) -> (Option<f64>, f32) {
        let full = self.fullscreen.is_some();
        let mut seek_to = None;
        let player = &self.player;
        let playing = !state.paused && !state.ended;
        let (r, b) = round_button(ui, true);
        let c = r.center();
        if playing {
            for dx in [-4.5, 4.5] {
                ui.painter().rect_filled(Rect::from_center_size(c + vec2(dx, 0.0), vec2(4.0, 13.0)), rad(1.0), BLUE());
            }
        } else {
            play_sign(ui.painter(), c, 1.0, BLUE());
        }
        let tip = match (playing, keys) {
            (true, true) => tr!("Пауза (пробел)", "Pause (Space)"),
            (true, false) => tr!("Пауза", "Pause"),
            (false, true) => tr!("Воспроизвести (пробел)", "Play (Space)"),
            (false, false) => tr!("Воспроизвести", "Play"),
        };
        if b.on_hover_text(tip).clicked() {
            player.toggle();
        }
        ui.add_space(4.0);
        let on = repeat();
        let (r, b) = round_button(ui, on);
        icons::glyph(ui.painter(), r.shrink(9.0), Glyph::Refresh, if on { BLUE() } else { MUTED() });
        let tip = if on { tr!("Повтор: вкл.", "Repeat: on") } else { tr!("Повтор: выкл.", "Repeat: off") };
        if b.on_hover_text(tip).clicked() {
            player.set_repeat(!on);
        }
        if player.spectrum.is_some() && state.error.is_none() {
            ui.add_space(4.0);
            let on = visualizer();
            let (r, b) = round_button(ui, on);
            spectrum_sign(ui.painter(), r.center(), if on { BLUE() } else { MUTED() });
            let tip = if on { tr!("Визуализация: вкл.", "Visualizer: on") } else { tr!("Визуализация: выкл.", "Visualizer: off") };
            if b.on_hover_text(tip).clicked() {
                set_visualizer(!on);
                self.bars = spectrum::Bars::default();
                ui.ctx().request_repaint();
            }
        }
        ui.add_space(6.0);
        let time = format!("{} / {}", format_time(state.position), format_time(state.duration));
        let time_color = if full { Color32::from_gray(220) } else { MUTED() };
        ui.label(RichText::new(time).monospace().color(time_color));
        ui.add_space(6.0);
        let video = state.has_video && state.video_size.0 > 0;
        let volume_w = if ui.available_width() < 420.0 { 70.0 } else { 100.0 };
        let full_w = if video { BUTTON + 8.0 } else { 0.0 };
        let seek_w = (ui.available_width() - volume_w - 50.0 - full_w).max(40.0);
        let mut position = state.position;
        let seek = bar(ui, &mut position, state.duration, seek_w);
        if seek.dragged() {
            self.drag = Some(position);
        } else {
            self.drag = None;
        }
        if seek.changed() {
            seek_to = Some(position);
        }
        ui.add_space(10.0);
        let mut volume = saved_volume();
        let (r, mute) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::click());
        icons::glyph(ui.painter(), r.shrink(3.0), Glyph::Music, if volume > 0.0 { MUTED() } else { RED });
        if mute.on_hover_text(tr!("Без звука / вернуть звук", "Mute / unmute")).clicked() {
            volume = if volume > 0.0 { 0.0 } else { 1.0 };
            self.player.set_volume(volume);
        }
        let mut v = volume as f64;
        if bar(ui, &mut v, 1.0, volume_w).on_hover_text(format!("{:.0} %", v * 100.0)).changed() {
            self.player.set_volume(v as f32);
        }
        if video {
            ui.add_space(8.0);
            let (r, b) = round_button(ui, false);
            fullscreen_sign(ui.painter(), r.shrink(10.0), full, if full { Color32::from_gray(220) } else { MUTED() });
            let tip = if full {
                tr!("Выйти из полноэкранного режима (Esc, F, двойной щелчок)", "Exit full screen (Esc, F, double-click)")
            } else if keys {
                tr!("Во весь экран (F, двойной щелчок)", "Full screen (F, double-click)")
            } else {
                tr!("Во весь экран (двойной щелчок)", "Full screen (double-click)")
            };
            if b.on_hover_text(tip).clicked() {
                self.set_fullscreen(!full);
            }
        }
        (seek_to, seek_w)
    }
}

impl Drop for MediaView {
    fn drop(&mut self) {
        // the viewer closed or quick view moved to another file in full screen
        self.set_fullscreen(false);
    }
}

/// The controls stay in full screen this long after the mouse last moved.
const CONTROLS_SHOWN: Duration = Duration::from_millis(2500);

/// A player fills the screen: the file panels and the viewer leave the keys
/// (Esc, arrows, Space) to it.
static FULLSCREEN: AtomicBool = AtomicBool::new(false);

pub(super) fn fullscreen() -> bool {
    FULLSCREEN.load(Ordering::Relaxed)
}

/// Full screen mode of a player.
struct Fullscreen {
    /// The window was put in full screen by the player (and is put back on exit).
    window: bool,
    /// The mouse last moved or a key was pressed.
    active: std::time::Instant,
}

/// Four corners: pointing out to enter full screen, in to leave it.
fn fullscreen_sign(p: &egui::Painter, r: Rect, inward: bool, color: Color32) {
    let s = Stroke::new(1.8, color);
    let l = r.width() * 0.38;
    for (corner, dx, dy) in [(r.left_top(), 1.0, 1.0), (r.right_top(), -1.0, 1.0), (r.left_bottom(), 1.0, -1.0), (r.right_bottom(), -1.0, -1.0)] {
        // the corner of the bracket: at the rect's corner, or moved in for "leave"
        let c = if inward { corner + vec2(dx * l, dy * l) } else { corner };
        let (ax, ay) = if inward { (-dx, -dy) } else { (dx, dy) };
        p.line_segment([c, c + vec2(ax * l, 0.0)], s);
        p.line_segment([c, c + vec2(0.0, ay * l)], s);
    }
}

/// The size of the round buttons under the player (play, repeat).
const BUTTON: f32 = 34.0;

/// A round button of the player: filled with the accent tint when `on`, a lighter
/// tint on hover. The caller draws its sign.
fn round_button(ui: &mut Ui, on: bool) -> (Rect, egui::Response) {
    let (r, b) = ui.allocate_exact_size(vec2(BUTTON, BUTTON), Sense::click());
    let fill = match (on, b.hovered()) {
        (true, true) => Some(mix(BLUE(), CARD(), 0.75)),
        (true, false) => Some(mix(BLUE(), CARD(), 0.86)),
        (false, true) => Some(mix(BLUE(), CARD(), 0.92)),
        (false, false) => None,
    };
    if let Some(fill) = fill {
        ui.painter().rect_filled(r, rad(BUTTON / 2.0), fill);
    }
    (r, b)
}

/// A thin bar without a knob: the played (or set) part in the accent colour, the
/// rest dim. It thickens under the mouse; a click or drag sets `value` (0…`max`).
/// Disabled while `max` is 0.
fn bar(ui: &mut Ui, value: &mut f64, max: f64, width: f32) -> egui::Response {
    let enabled = max > 0.0;
    let sense = if enabled { Sense::click_and_drag() } else { Sense::hover() };
    let (rect, mut response) = ui.allocate_exact_size(vec2(width, 20.0), sense);
    if enabled && (response.dragged() || response.clicked())
        && let Some(p) = response.interact_pointer_pos()
    {
        let t = ((p.x - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0) as f64;
        let new = t * max;
        if (new - *value).abs() > f64::EPSILON {
            *value = new;
            response.mark_changed();
        }
    }
    let active = enabled && (response.hovered() || response.dragged());
    let h = if active { 6.0 } else { 4.0 };
    let track = Rect::from_center_size(rect.center(), vec2(rect.width(), h));
    let p = ui.painter();
    p.rect_filled(track, rad(h / 2.0), mix(MUTED(), CARD(), 0.7));
    if enabled {
        let t = (*value / max).clamp(0.0, 1.0) as f32;
        if t > 0.0 {
            let done = Rect::from_min_max(track.min, pos2(track.left() + track.width() * t, track.bottom()));
            p.rect_filled(done, rad(h / 2.0), BLUE());
        }
    }
    if enabled {
        response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    response
}

/// Four bars of different heights centred at `c`: the visualiser button's sign.
fn spectrum_sign(p: &egui::Painter, c: egui::Pos2, color: Color32) {
    for (i, h) in [7.0, 14.0, 10.0, 5.0].into_iter().enumerate() {
        let x = c.x + (i as f32 - 1.5) * 4.5;
        p.rect_filled(Rect::from_center_size(pos2(x, c.y), vec2(3.0, h)), rad(1.5), color);
    }
}

/// ▶ centred at `c`; `scale` 1 fits a 34 px button.
fn play_sign(p: &egui::Painter, c: egui::Pos2, scale: f32, color: Color32) {
    let pts = vec![c + vec2(-4.0, -7.5) * scale, c + vec2(8.0, 0.0) * scale, c + vec2(-4.0, 7.5) * scale];
    p.add(egui::Shape::convex_polygon(pts, color, Stroke::NONE));
}

/// «1:05», «12:00», «1:02:03».
pub(super) fn format_time(seconds: f64) -> String {
    let total = if seconds.is_finite() { seconds.max(0.0) as u64 } else { 0 };
    let (h, m, s) = (total / 3600, total / 60 % 60, total % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// The largest size within [`MAX_FRAME`] with the video's proportions.
fn fit_frame(native: (u32, u32)) -> (u32, u32) {
    let (w, h) = (native.0.max(1) as f64, native.1.max(1) as f64);
    let scale = (MAX_FRAME.0 as f64 / w).min(MAX_FRAME.1 as f64 / h).min(1.0);
    // even sizes: some video processors refuse odd ones
    let even = |v: f64| ((v * scale).round() as u32 & !1).max(2);
    (even(w), even(h))
}

#[cfg(windows)]
mod engine {
    use super::{fit_frame, lock, Cmd, Shared};
    use eframe::egui;
    use quokka_domain::tr;
    use std::path::Path;
    use std::sync::mpsc::{Receiver, RecvTimeoutError};
    use std::sync::Mutex;
    use std::time::Duration;
    use windows::core::{implement, Interface, BSTR};
    use windows::Win32::Foundation::{HMODULE, RECT};
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;
    use windows::Win32::Graphics::Direct3D11::*;
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::Win32::Media::MediaFoundation::*;
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};

    /// The engine wants someone to tell about its events; the state is polled instead.
    #[implement(IMFMediaEngineNotify)]
    struct Notify;

    impl IMFMediaEngineNotify_Impl for Notify_Impl {
        fn EventNotify(&self, _event: u32, _param1: usize, _param2: u32) -> windows::core::Result<()> {
            Ok(())
        }
    }

    /// Direct3D objects the video frames pass through.
    struct Video {
        device: ID3D11Device,
        context: ID3D11DeviceContext,
        manager: IMFDXGIDeviceManager,
        /// (target the engine draws into, copy readable by the CPU, their size)
        textures: Option<(ID3D11Texture2D, ID3D11Texture2D, (u32, u32))>,
    }

    fn create_video() -> windows::core::Result<Video> {
        let flags = D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT;
        let mut device = None;
        let mut context = None;
        let mut created = Err(windows::core::Error::empty());
        for driver in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
            created = unsafe {
                D3D11CreateDevice(None, driver, HMODULE::default(), flags, None, D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut context))
            };
            if created.is_ok() {
                break;
            }
        }
        created?;
        let (device, context) = (device.ok_or_else(windows::core::Error::empty)?, context.ok_or_else(windows::core::Error::empty)?);
        // the engine uses the device from its own threads
        if let Ok(mt) = device.cast::<ID3D11Multithread>() {
            unsafe {
                let _ = mt.SetMultithreadProtected(true);
            }
        }
        let mut token = 0u32;
        let mut manager = None;
        unsafe { MFCreateDXGIDeviceManager(&mut token, &mut manager)? };
        let manager = manager.ok_or_else(windows::core::Error::empty)?;
        unsafe { manager.ResetDevice(&device, token)? };
        Ok(Video { device, context, manager, textures: None })
    }

    impl Video {
        /// Draw the current frame at `size` and read it back.
        fn frame(&mut self, engine: &IMFMediaEngine, size: (u32, u32)) -> windows::core::Result<egui::ColorImage> {
            if self.textures.as_ref().is_none_or(|t| t.2 != size) {
                let mut desc = D3D11_TEXTURE2D_DESC {
                    Width: size.0,
                    Height: size.1,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                };
                let mut target = None;
                unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut target))? };
                desc.Usage = D3D11_USAGE_STAGING;
                desc.BindFlags = 0;
                desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                let mut staging = None;
                unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut staging))? };
                let missing = windows::core::Error::empty;
                self.textures = Some((target.ok_or_else(missing)?, staging.ok_or_else(missing)?, size));
            }
            let (target, staging, _) = self.textures.as_ref().expect("created above");
            let rect = RECT { left: 0, top: 0, right: size.0 as i32, bottom: size.1 as i32 };
            let black = MFARGB { rgbBlue: 0, rgbGreen: 0, rgbRed: 0, rgbAlpha: 255 };
            unsafe {
                engine.TransferVideoFrame(target, None, &rect, Some(&black))?;
                self.context.CopyResource(staging, target);
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                self.context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
                let (w, h) = (size.0 as usize, size.1 as usize);
                let mut pixels = Vec::with_capacity(w * h);
                for y in 0..h {
                    let row = std::slice::from_raw_parts((mapped.pData as *const u8).add(y * mapped.RowPitch as usize), w * 4);
                    pixels.extend(row.as_chunks::<4>().0.iter().map(|p| egui::Color32::from_rgb(p[2], p[1], p[0])));
                }
                self.context.Unmap(staging, 0);
                Ok(egui::ColorImage::new([w, h], pixels))
            }
        }
    }

    fn error_text(code: u16) -> String {
        match code {
            // MF_MEDIA_ENGINE_ERR_SRC_NOT_SUPPORTED, MF_MEDIA_ENGINE_ERR_DECODE
            3 | 4 => tr!(
                "Windows не умеет воспроизводить этот файл: формат или кодек не поддерживается (некоторые ставятся из Microsoft Store — например, «Расширения для видео HEVC»)",
                "Windows cannot play this file: the format or codec is not supported (some can be added from the Microsoft Store, such as “HEVC Video Extensions”)"
            )
            .into(),
            2 => tr!("Не удалось прочитать файл", "Could not read the file").into(),
            _ => tr!("Ошибка воспроизведения", "Playback error").into(),
        }
    }

    pub(super) fn run(file: &Path, autoplay: bool, rx: Receiver<Cmd>, shared: &Mutex<Shared>, ctx: &egui::Context) -> Result<(), String> {
        unsafe {
            // already initialised in another mode is fine for us
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let result = match MFStartup(MF_VERSION, MFSTARTUP_FULL) {
                Ok(()) => {
                    let played = play(file, autoplay, rx, shared, ctx).map_err(|e| e.message());
                    let _ = MFShutdown();
                    played
                }
                Err(e) => Err(e.message()),
            };
            CoUninitialize();
            result
        }
    }

    unsafe fn play(file: &Path, autoplay: bool, rx: Receiver<Cmd>, shared: &Mutex<Shared>, ctx: &egui::Context) -> windows::core::Result<()> {
        unsafe {
            // without Direct3D only the sound plays
            let mut video = create_video().ok();
            let notify: IMFMediaEngineNotify = Notify.into();
            let mut attributes = None;
            MFCreateAttributes(&mut attributes, 3)?;
            let attributes = attributes.ok_or_else(windows::core::Error::empty)?;
            attributes.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &notify)?;
            if let Some(v) = &video {
                attributes.SetUnknown(&MF_MEDIA_ENGINE_DXGI_MANAGER, &v.manager)?;
            }
            attributes.SetUINT32(&MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM.0 as u32)?;
            let factory: IMFMediaEngineClassFactory = CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER)?;
            let engine = factory.CreateInstance(0, &attributes)?;
            // without autoplay the engine still loads the file and shows its first frame
            engine.SetPreload(MF_MEDIA_ENGINE_PRELOAD_AUTOMATIC)?;
            engine.SetSource(&BSTR::from(file.to_string_lossy().as_ref()))?;
            if autoplay {
                engine.Play()?;
            }

            let mut last_frame: Option<i64> = None;
            let mut reported = super::State::default();
            loop {
                match rx.recv_timeout(Duration::from_millis(8)) {
                    Ok(cmd) => {
                        let _ = match cmd {
                            Cmd::Play => engine.Play(),
                            Cmd::Pause => engine.Pause(),
                            Cmd::Seek(t) => {
                                last_frame = None;
                                engine.SetCurrentTime(t)
                            }
                            Cmd::Volume(v) => engine.SetVolume(v as f64),
                            Cmd::Repeat(on) => engine.SetLoop(on),
                        };
                        // handle every waiting command before drawing
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                    Err(RecvTimeoutError::Timeout) => {}
                }
                let mut state = super::State {
                    // MF_MEDIA_ENGINE_READY_HAVE_METADATA
                    ready: engine.GetReadyState() >= 1,
                    duration: engine.GetDuration(),
                    position: engine.GetCurrentTime(),
                    paused: engine.IsPaused().as_bool(),
                    ended: engine.IsEnded().as_bool(),
                    has_video: engine.HasVideo().as_bool(),
                    video_size: (0, 0),
                    error: None,
                };
                if !state.duration.is_finite() {
                    state.duration = 0.0;
                }
                if let Ok(error) = engine.GetError() {
                    let code = error.GetErrorCode();
                    if code != 0 {
                        state.error = Some(error_text(code));
                    }
                }
                if state.ready && state.has_video {
                    let (mut w, mut h) = (0u32, 0u32);
                    if engine.GetNativeVideoSize(Some(&mut w), Some(&mut h)).is_ok() {
                        state.video_size = (w, h);
                    }
                }
                let mut frame = None;
                if let Some(v) = &mut video
                    && state.video_size.0 > 0
                    && let Ok(pts) = engine.OnVideoStreamTick()
                    && last_frame != Some(pts)
                    && let Ok(image) = v.frame(&engine, fit_frame(state.video_size))
                {
                    last_frame = Some(pts);
                    frame = Some(image);
                }
                let changed = frame.is_some()
                    || state.ready != reported.ready
                    || state.paused != reported.paused
                    || state.ended != reported.ended
                    || state.has_video != reported.has_video
                    || state.video_size != reported.video_size
                    || state.error != reported.error
                    || (state.duration - reported.duration).abs() > 0.01;
                {
                    let mut s = lock(shared);
                    s.state = state.clone();
                    if frame.is_some() {
                        s.frame = frame;
                    }
                }
                if changed {
                    reported = state;
                    ctx.request_repaint();
                }
            }
            let _ = engine.Shutdown();
            Ok(())
        }
    }
}

#[cfg(not(windows))]
mod engine {
    use super::{Cmd, Shared};
    use eframe::egui;
    use std::path::Path;
    use std::sync::mpsc::Receiver;
    use std::sync::Mutex;

    pub(super) fn run(_: &Path, _: bool, _: Receiver<Cmd>, _: &Mutex<Shared>, _: &egui::Context) -> Result<(), String> {
        Err(quokka_domain::tr!("Воспроизведение доступно только в Windows", "Playback is only available on Windows").into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_and_frame_sizes() {
        assert_eq!(format_time(0.0), "0:00");
        assert_eq!(format_time(65.9), "1:05");
        assert_eq!(format_time(3723.0), "1:02:03");
        assert_eq!(format_time(f64::NAN), "0:00");
        assert_eq!(fit_frame((640, 360)), (640, 360), "small videos keep their size");
        assert_eq!(fit_frame((3840, 2160)), (1280, 720));
        assert_eq!(fit_frame((1080, 1920)), (450, 800), "portrait videos fit the height");
        assert_eq!(fit_frame((0, 0)), (2, 2));
    }

    /// Plays a real file through the media engine:
    /// `QUOKKA_TEST_MEDIA=clip.mp4 cargo test plays_a_real_file -- --ignored`
    #[test]
    #[ignore]
    fn plays_a_real_file() {
        let file = PathBuf::from(std::env::var("QUOKKA_TEST_MEDIA").expect("QUOKKA_TEST_MEDIA"));
        let video = is_video_extension(&file.extension().unwrap().to_string_lossy().to_ascii_lowercase());
        let player = Player::start(file, false, true, egui::Context::default());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut frame = None;
        loop {
            let s = player.state();
            assert!(s.error.is_none(), "{:?}", s.error);
            if let Some(f) = player.take_frame() {
                frame = Some(f);
            }
            if s.ready && s.position > 0.5 && (!video || frame.is_some()) {
                assert!(s.duration > 2.0, "duration {}", s.duration);
                if video {
                    assert_eq!(s.video_size, (1920, 1080));
                    let frame = frame.unwrap();
                    assert_eq!(frame.size, [1280, 720]);
                    let lit = frame.pixels.iter().filter(|p| p.r() as u32 + p.g() as u32 + p.b() as u32 > 60).count();
                    assert!(lit > frame.pixels.len() / 4, "the picture is drawn, not black");
                }
                break;
            }
            assert!(std::time::Instant::now() < deadline, "no playback: {:?}", (s.ready, s.position, s.has_video));
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        player.pause();
        player.seek(2.0);
        std::thread::sleep(std::time::Duration::from_millis(300));
        let s = player.state();
        assert!(s.paused && (s.position - 2.0).abs() < 0.2, "{:?}", (s.paused, s.position));
    }

    /// Without autoplay a video waits paused, showing its first frame:
    /// `QUOKKA_TEST_MEDIA=clip.mp4 cargo test first_frame_without_autoplay -- --ignored`
    #[test]
    #[ignore]
    fn first_frame_without_autoplay() {
        let file = PathBuf::from(std::env::var("QUOKKA_TEST_MEDIA").expect("QUOKKA_TEST_MEDIA"));
        let player = Player::start(file, false, false, egui::Context::default());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let s = player.state();
            assert!(s.error.is_none(), "{:?}", s.error);
            if player.take_frame().is_some() {
                std::thread::sleep(std::time::Duration::from_millis(500));
                let s = player.state();
                assert!(s.paused && s.position < 0.1, "still waiting at the start: {:?}", (s.paused, s.position));
                break;
            }
            assert!(std::time::Instant::now() < deadline, "no first frame: {:?}", (s.ready, s.has_video, s.video_size));
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        player.play();
        std::thread::sleep(std::time::Duration::from_millis(800));
        assert!(player.state().position > 0.3, "plays after Play");
    }

    #[test]
    fn media_extensions() {
        assert!(is_audio_extension("mp3") && is_audio_extension("flac"));
        assert!(is_video_extension("mp4") && is_video_extension("mkv"));
        assert!(!is_media_extension("ts"), "TypeScript stays text");
        assert!(!is_media_extension("txt"));
    }
}
