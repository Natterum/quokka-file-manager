//! Quick view (Ctrl+Q): the other pane shows the file under the cursor and follows it
//! as the cursor moves. Photos are decoded off the UI thread at screen size, the last
//! few stay in memory and the neighbours of the current photo are decoded ahead, so
//! stepping through a folder of pictures with the arrow keys is instant. Text files
//! show their beginning; audio and video play in the pane (see [`super::media`]);
//! anything else gets a card with its icon, size and date.

use quokka_domain::{tr, trf};
use super::markdown::TextView;
use super::preview::{self, Content};
use super::media::{is_media_extension, MediaView};
use super::*;
use quokka_domain::entry::Entry;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant, SystemTime};

/// Photos are scaled down to this many pixels on the longer side: sharp in a pane
/// even on a 4K screen, and much lighter to upload than the full picture.
const MAX_SIDE: u32 = 2048;
/// Decoded files kept in memory (most recently shown last).
const CACHE: usize = 12;
/// While a decode is already running, wait this long after the cursor stops before
/// starting the next one, so holding an arrow key does not decode every photo passed.
const SETTLE: Duration = Duration::from_millis(90);
/// Decoder threads at most, including the ones still finishing a cancelled request.
const MAX_RUNNING: usize = 3;
/// How many rows to look past the cursor for the next / previous photo to decode ahead.
const LOOKAHEAD: usize = 12;
/// Text shown for a text file (the viewer, F3, shows more).
const TEXT_LIMIT: usize = 64 * 1024;

enum Shown {
    /// The texture and the photo's own size.
    Photo(egui::TextureHandle, (u32, u32)),
    /// Text with Markdown / source switch and search.
    Text(Box<TextView>),
    Error(String),
}

/// Id of the search field in quick view (the app lets it keep keyboard focus).
pub(super) fn search_id() -> Id {
    Id::unique("quick-view-search")
}

/// What a file looked like when it was decoded: a file renamed or saved over under the
/// same name gets a new stamp, so the old file's picture is not shown for it.
type Stamp = (u64, Option<SystemTime>);

fn stamp(e: &Entry) -> Stamp {
    (e.size, e.modified)
}

struct Loaded {
    path: PathBuf,
    stamp: Stamp,
    shown: Shown,
    info: String,
}

struct Job {
    path: PathBuf,
    stamp: Stamp,
    cancel: Arc<AtomicBool>,
}

type Result = std::result::Result<(Content, String), String>;

/// The audio or video file under the cursor. Not cached like photos: it plays only
/// while the cursor is on it.
struct Media {
    path: PathBuf,
    stamp: Stamp,
    /// Size and type, from the loader.
    base: String,
    /// Finding the file to play (a file in a ZIP folder is copied out first).
    loading: Option<Receiver<Result>>,
    view: Option<MediaView>,
    error: Option<String>,
}

pub(super) struct QuickView {
    /// The pane it takes the place of.
    pub side: usize,
    ctx: egui::Context,
    target: Option<PathBuf>,
    target_since: Instant,
    /// The last photo or text drawn: kept on screen, dimmed, while the next one loads.
    last: Option<PathBuf>,
    cache: VecDeque<Loaded>,
    jobs: Vec<Job>,
    running: Arc<AtomicUsize>,
    tx: Sender<(PathBuf, Stamp, Result)>,
    rx: Receiver<(PathBuf, Stamp, Result)>,
    /// Zoom of the photo shown; back to "Fit" for every new photo.
    zoom: super::zoomview::ZoomView,
    zoom_path: Option<(PathBuf, Stamp)>,
    media: Option<Media>,
}

impl Drop for QuickView {
    fn drop(&mut self) {
        for j in &self.jobs {
            j.cancel.store(true, Ordering::Relaxed);
        }
    }
}

/// Whether quick view can draw the contents of this file.
fn previewable(e: &Entry) -> bool {
    !e.is_dir && !e.is_drive && !e.is_parent && (is_photo(e) || preview::is_text_extension(&e.ext) || super::pdf::is_pdf_extension(&e.ext))
}

fn is_media(e: &Entry) -> bool {
    !e.is_dir && !e.is_drive && !e.is_parent && is_media_extension(&e.ext)
}

fn is_photo(e: &Entry) -> bool {
    !e.is_dir && preview::is_photo_extension(&e.ext)
}

impl QuickView {
    pub(super) fn new(ctx: &egui::Context, side: usize) -> Self {
        let (tx, rx) = mpsc::channel();
        QuickView {
            side,
            ctx: ctx.clone(),
            target: None,
            target_since: Instant::now(),
            last: None,
            cache: VecDeque::new(),
            jobs: Vec::new(),
            running: Arc::new(AtomicUsize::new(0)),
            tx,
            rx,
            zoom: Default::default(),
            zoom_path: None,
            media: None,
        }
    }

    fn cached(&self, path: &Path, stamp: Stamp) -> Option<&Loaded> {
        self.cache.iter().find(|l| l.path == path && l.stamp == stamp)
    }

    fn loading(&self, path: &Path, stamp: Stamp) -> bool {
        self.jobs.iter().any(|j| j.path == path && j.stamp == stamp)
    }

    /// Follow the cursor with the player: open the audio or video file under it,
    /// stop when the cursor leaves it.
    fn update_media(&mut self, entry: Option<&Entry>) {
        let Some(e) = entry.filter(|e| is_media(e)) else {
            self.media = None;
            return;
        };
        if let Some(m) = &mut self.media
            && m.path == e.path
            && m.stamp == stamp(e)
        {
            if let Some(rx) = &m.loading {
                match rx.try_recv() {
                    Ok(Ok((Content::Media { file, temp }, info))) => {
                        m.base = info;
                        m.view = Some(MediaView::new(file, temp, &self.ctx));
                        m.loading = None;
                    }
                    Ok(Ok(_)) => m.loading = None,
                    Ok(Err(err)) => {
                        m.error = Some(err);
                        m.loading = None;
                    }
                    Err(mpsc::TryRecvError::Empty) => {}
                    Err(mpsc::TryRecvError::Disconnected) => {
                        m.error = Some(tr!("Просмотр прерван", "Preview was interrupted").into());
                        m.loading = None;
                    }
                }
            }
            return;
        }
        let (tx, rx) = mpsc::channel();
        let (file, ctx) = (e.path.clone(), self.ctx.clone());
        let spawned = std::thread::Builder::new().name("quokka-quick-media".into()).spawn(move || {
            let never = AtomicBool::new(false);
            let result = preview::load(&file, &never, MAX_SIDE).map_err(|e| e.to_string());
            match tx.send(result) {
                Ok(()) => ctx.request_repaint(),
                // the cursor moved on: drop the copy nobody will play
                Err(mpsc::SendError(Ok((Content::Media { file, temp: true }, _)))) => {
                    let _ = std::fs::remove_file(file);
                }
                Err(_) => {}
            }
        });
        let (loading, error) = match spawned {
            Ok(_) => (Some(rx), None),
            Err(err) => (None, Some(err.to_string())),
        };
        self.media = Some(Media { path: e.path.clone(), stamp: stamp(e), base: format_size(e.size), loading, view: None, error });
    }

    /// Decoded results that came in: turn photos into textures and cache them.
    fn receive(&mut self) {
        while let Ok((path, stamp, result)) = self.rx.try_recv() {
            let Some(at) = self.jobs.iter().position(|j| j.path == path && j.stamp == stamp) else { continue };
            self.jobs.remove(at);
            let (shown, info) = match result {
                Ok((Content::Photo { pixels, dimensions }, info)) => {
                    let texture = self.ctx.load_texture(format!("quick-view:{}", path.display()), pixels, egui::TextureOptions::LINEAR);
                    (Shown::Photo(texture, dimensions), format!("{} × {} · {info}", dimensions.0, dimensions.1))
                }
                Ok((Content::Pdf { pixels, dimensions, .. }, info)) => {
                    let texture = self.ctx.load_texture(format!("quick-view:{}", path.display()), pixels, egui::TextureOptions::LINEAR);
                    (Shown::Photo(texture, dimensions), info)
                }
                Ok((Content::Text(mut text), info)) => {
                    if text.len() > TEXT_LIMIT {
                        let mut end = TEXT_LIMIT;
                        while !text.is_char_boundary(end) {
                            end -= 1;
                        }
                        text.truncate(end);
                    }
                    let markdown = super::markdown::is_markdown_extension(&path.extension().unwrap_or_default().to_string_lossy().to_ascii_lowercase());
                    (Shown::Text(Box::new(TextView::new(&text, markdown, search_id(), false))), info)
                }
                // not asked for: quick view does not play media (see `previewable`)
                Ok((Content::Media { file, temp }, _)) => {
                    if temp {
                        let _ = std::fs::remove_file(file);
                    }
                    (Shown::Error(tr!("Откройте файл по F3, чтобы воспроизвести", "Press F3 to play this file").into()), String::new())
                }
                Err(e) => (Shown::Error(e), String::new()),
            };
            self.cache.retain(|l| l.path != path);
            if self.cache.len() >= CACHE {
                self.cache.pop_front();
            }
            self.cache.push_back(Loaded { path, stamp, shown, info });
        }
    }

    fn start(&mut self, path: PathBuf, stamp: Stamp) {
        let cancel = Arc::new(AtomicBool::new(false));
        let (flag, tx, ctx, running, file) = (cancel.clone(), self.tx.clone(), self.ctx.clone(), self.running.clone(), path.clone());
        running.fetch_add(1, Ordering::Relaxed);
        let spawned = std::thread::Builder::new().name("quokka-quick-view".into()).spawn(move || {
            let result = preview::load(&file, &flag, MAX_SIDE).map_err(|e| e.to_string());
            running.fetch_sub(1, Ordering::Relaxed);
            if !flag.load(Ordering::Relaxed) && tx.send((file, stamp, result)).is_ok() {
                ctx.request_repaint();
            }
        });
        match spawned {
            Ok(_) => self.jobs.push(Job { path, stamp, cancel }),
            Err(e) => {
                self.running.fetch_sub(1, Ordering::Relaxed);
                self.cache.retain(|l| l.path != path);
                self.cache.push_back(Loaded { path, stamp, shown: Shown::Error(e.to_string()), info: String::new() });
            }
        }
    }

    /// The nearest photos before and after the cursor, to decode ahead of time.
    fn neighbours(panel: &Panel) -> Vec<(PathBuf, Stamp)> {
        let mut out = Vec::new();
        let c = panel.cursor;
        let after = (c + 1..panel.visible.len()).take(LOOKAHEAD);
        let before = (0..c).rev().take(LOOKAHEAD);
        for range in [after.collect::<Vec<_>>(), before.collect()] {
            if let Some(e) = range.into_iter().filter_map(|i| panel.entry_at(i)).find(|e| is_photo(e)) {
                out.push((e.path.clone(), stamp(e)));
            }
        }
        out
    }

    /// Decide what to decode now: the file under the cursor first, then its neighbours.
    fn schedule(&mut self, panel: &Panel) {
        let current = panel.current().filter(|e| previewable(e)).map(|e| (e.path.clone(), stamp(e)));
        // a request nobody needs any more is dropped (the thread finishes on its own)
        let mut wanted: Vec<(PathBuf, Stamp)> = current.iter().cloned().collect();
        let remote = quokka_domain::remote::is_remote(&panel.path);
        let current_ready = current.as_ref().map_or(true, |(p, s)| self.cached(p, *s).is_some());
        if current_ready && !remote {
            wanted.extend(Self::neighbours(panel));
        }
        let is_wanted = |j: &Job| wanted.iter().any(|(p, s)| *p == j.path && *s == j.stamp);
        for j in &self.jobs {
            if !is_wanted(j) {
                j.cancel.store(true, Ordering::Relaxed);
            }
        }
        self.jobs.retain(|j| is_wanted(j));
        for (path, stamp) in wanted {
            if self.cached(&path, stamp).is_some() || self.loading(&path, stamp) {
                continue;
            }
            if self.running.load(Ordering::Relaxed) >= MAX_RUNNING {
                // a decoder will free up and ask for a repaint
                break;
            }
            let is_current = current.as_ref().is_some_and(|(p, s)| *p == path && *s == stamp);
            if is_current && self.running.load(Ordering::Relaxed) > 0 {
                let waited = self.target_since.elapsed();
                if waited < SETTLE {
                    self.ctx.request_repaint_after(SETTLE - waited);
                    break;
                }
            }
            self.start(path, stamp);
            if !is_current {
                // one look-ahead at a time keeps the current photo first in line
                break;
            }
        }
    }

    pub(super) fn ui(&mut self, ui: &mut Ui, rect: Rect, panel: &Panel, file_icons: Option<&mut crate::file_icons::FileIcons>) {
        self.receive();
        let entry = panel.current().filter(|e| !e.is_parent).cloned();
        let path = entry.as_ref().map(|e| e.path.clone());
        if path != self.target {
            self.target = path;
            self.target_since = Instant::now();
        }
        self.schedule(panel);
        self.update_media(entry.as_ref());
        if let Some(e) = entry.as_ref().filter(|e| previewable(e) && self.cached(&e.path, stamp(e)).is_some()) {
            self.last = Some(e.path.clone());
        }

        let p = ui.painter_at(rect);
        p.rect_filled(rect, 0.0, CARD());
        let inner = rect.shrink2(vec2(14.0, 12.0));
        // header: file name and what it is
        let head = Rect::from_min_size(inner.min, vec2(inner.width(), 40.0));
        p.rect_filled(head, rad(8.0), HEADER_BG());
        let title = entry.as_ref().map_or_else(|| tr!("Быстрый просмотр", "Quick view").to_string(), |e| e.name.clone());
        // borrows only the cache, so the player below can still be used
        let cache = &self.cache;
        let ready = entry.as_ref().and_then(|e| cache.iter().find(|l| l.path == e.path && l.stamp == stamp(e)));
        let info = match (&entry, ready) {
            (Some(_), _) if self.media.is_some() => {
                let m = self.media.as_ref().expect("checked");
                m.view.as_ref().map_or_else(|| m.base.clone(), |v| v.describe(&m.base))
            }
            (_, Some(l)) if !l.info.is_empty() => l.info.clone(),
            (Some(e), _) if e.is_dir => e.type_name.to_string(),
            (Some(e), _) => format_size(e.size),
            (None, _) => String::new(),
        };
        let name_w = (head.width() - 24.0) * if info.is_empty() { 1.0 } else { 0.62 };
        let shown = elide_right(&p, &title, &semibold(13.0), name_w);
        p.text(pos2(head.left() + 12.0, head.center().y), Align2::LEFT_CENTER, shown, semibold(13.0), TEXT());
        p.text(pos2(head.right() - 12.0, head.center().y), Align2::RIGHT_CENTER, &info, regular(11.5), TEXT_SOFT());
        // footer: how to leave
        let foot_h = 22.0;
        let foot = Rect::from_min_max(pos2(inner.left(), inner.bottom() - foot_h), inner.max);
        let key = super::hotkeys::menu_key(&Action::QuickView, "Ctrl+Q");
        let view = super::hotkeys::menu_key(&Action::View, "F3");
        let hint = trf!("{key} — закрыть быстрый просмотр · {view} — открыть в просмотрщике", "{key} — close quick view · {view} — open in the viewer");
        let hint = elide_right(&p, &hint, &regular(11.5), foot.width());
        p.text(foot.center(), Align2::CENTER_CENTER, hint, regular(11.5), MUTED());
        let body = Rect::from_min_max(pos2(inner.left(), head.bottom() + 10.0), pos2(inner.right(), foot.top() - 8.0));
        if body.height() < 20.0 {
            return;
        }

        let Some(e) = entry else {
            p.text(body.center(), Align2::CENTER_CENTER, tr!("Нет файла под курсором", "No file under the cursor"), regular(12.5), MUTED());
            return;
        };
        if let Some(m) = &mut self.media {
            if let Some(view) = &mut m.view {
                #[allow(deprecated)]
                ui.scope_builder(eframe::egui::UiBuilder::new().max_rect(body), |ui| {
                    ui.set_clip_rect(body);
                    view.ui(ui, body.height(), false);
                });
            } else {
                card(&p, body, &e, file_icons);
                let (text, color) = match &m.error {
                    Some(err) => (err.as_str(), RED),
                    None => (tr!("Загрузка…", "Loading…"), MUTED()),
                };
                p.text(pos2(body.center().x, body.center().y + 64.0), Align2::CENTER_CENTER, text, regular(12.0), color);
            }
            return;
        }
        if !previewable(&e) {
            card(&p, body, &e, file_icons);
            return;
        }
        // the file itself, or the previous one dimmed while it loads
        let (loaded, stale) = match ready {
            Some(l) => (Some(l), false),
            None => (self.last.as_deref().and_then(|l| self.cache.iter().find(|c| c.path == l)), true),
        };
        let photo = match loaded {
            Some(Loaded { shown: Shown::Photo(texture, dims), path, stamp, .. }) => Some((texture.clone(), *dims, (path.clone(), *stamp))),
            _ => None,
        };
        if let Some((texture, dims, path)) = photo {
            if stale {
                // the previous photo, dimmed and fitted, while the next one loads
                p.rect_filled(body, rad(8.0), INPUT_BG());
                let native = texture.size_vec2();
                let scale = (body.width() / native.x).min(body.height() / native.y).min(1.0);
                let r = Rect::from_center_size(body.center(), native * scale);
                p.image(texture.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::from_white_alpha(90));
            } else {
                if self.zoom_path.as_ref() != Some(&path) {
                    self.zoom.reset();
                    self.zoom_path = Some(path);
                }
                // zoom toolbar above the photo
                let bar = Rect::from_min_size(body.min, vec2(body.width(), 28.0));
                #[allow(deprecated)]
                ui.scope_builder(eframe::egui::UiBuilder::new().max_rect(bar).layout(Layout::left_to_right(Align::Center)), |ui| {
                    ui.set_clip_rect(bar);
                    self.zoom.toolbar(ui);
                });
                let view = Rect::from_min_max(pos2(body.left(), bar.bottom() + 6.0), body.max);
                #[allow(deprecated)]
                ui.scope_builder(eframe::egui::UiBuilder::new().max_rect(view), |ui| {
                    self.zoom.show(ui, view, &texture, dims, Color32::WHITE, false);
                });
            }
        } else {
            let mut text_path = None;
            match loaded {
                Some(Loaded { shown: Shown::Text(_), .. }) => text_path = loaded.map(|l| l.path.clone()),
                Some(Loaded { shown: Shown::Error(err), .. }) if !stale => {
                    card(&p, body, &e, file_icons);
                    p.text(pos2(body.center().x, body.center().y + 64.0), Align2::CENTER_CENTER, err, regular(12.0), RED);
                }
                _ => {}
            }
            if let Some(path) = text_path {
                if let Some(Loaded { shown: Shown::Text(view), .. }) = self.cache.iter_mut().find(|l| l.path == path) {
                    #[allow(deprecated)]
                    ui.scope_builder(eframe::egui::UiBuilder::new().max_rect(body), |ui| {
                        // the previous file, while the next one loads, is only shown
                        ui.add_enabled_ui(!stale, |ui| view.ui(ui, body.height(), false, false));
                    });
                }
            }
        }
        if stale {
            let c = body.center();
            let a = ui.input(|i| i.time) as f32 * 6.0;
            let points = (0..=24).map(|k| {
                let t = a + k as f32 / 24.0 * std::f32::consts::PI * 1.5;
                c + vec2(t.cos(), t.sin()) * 14.0
            }).collect();
            p.add(egui::Shape::line(points, Stroke::new(2.5, BLUE())));
            ui.ctx().request_repaint_after(Duration::from_millis(16));
        }
    }
}

/// A file quick view cannot draw: its icon, type, size and date.
fn card(p: &egui::Painter, body: Rect, e: &Entry, file_icons: Option<&mut crate::file_icons::FileIcons>) {
    let c = body.center() - vec2(0.0, 30.0);
    let ir = Rect::from_center_size(c, vec2(64.0, 64.0));
    if e.is_drive {
        icons::drive(p, ir);
    } else if e.is_dir {
        icons::folder(p, ir);
    } else {
        crate::file_icons::paint(file_icons, p, ir, &e.path, e.kind, &e.ext);
    }
    let mut lines = vec![e.type_name.to_string()];
    if !e.is_dir {
        lines.push(format_size(e.size));
    }
    if e.modified.is_some() {
        lines.push(format_time(e.modified));
    }
    p.text(pos2(c.x, ir.bottom() + 18.0), Align2::CENTER_CENTER, lines.join(" · "), regular(12.0), TEXT_SOFT());
}
