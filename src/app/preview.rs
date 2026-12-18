//! Background text, photo and PDF viewer, also for files inside ZIP folders, and
//! the audio / video player (see [`super::media`]).
use super::*;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, TryRecvError},
};
use std::time::Duration;
use super::markdown::{is_markdown_extension, TextView};
use super::pdf::{self, is_pdf_extension};
use super::media::{is_media_extension, MediaView};

pub(super) enum Content {
    Text(String),
    Photo {
        pixels: egui::ColorImage,
        dimensions: (u32, u32),
    },
    /// The first page of a PDF; `data` is the whole file, to draw the other pages.
    Pdf {
        pixels: egui::ColorImage,
        dimensions: (u32, u32),
        pages: u32,
        data: Arc<Vec<u8>>,
    },
    /// Audio or video, played from `file`; `temp` — a temporary copy (of a file
    /// in a ZIP folder or on a remote drive) deleted when playback ends.
    Media { file: PathBuf, temp: bool },
}

type PageResult = Result<(egui::ColorImage, (u32, u32)), String>;

/// Paging through a PDF in the viewer.
struct Pages {
    data: Arc<Vec<u8>>,
    count: u32,
    /// The page asked for (from 0); shown once drawn.
    wanted: u32,
    /// The page on screen.
    shown: u32,
    /// The page being drawn in the background.
    drawing: Option<(u32, Receiver<PageResult>)>,
    error: Option<String>,
}

pub(super) struct Preview {
    path: PathBuf,
    rx: Receiver<Result<(Content, String), String>>,
    cancel: Arc<AtomicBool>,
    texture: Option<egui::TextureHandle>,
    info: String,
    loading: bool,
    error: Option<String>,
    /// Original size of the photo (the texture may be reduced, or larger for SVG).
    dimensions: (u32, u32),
    zoom: super::zoomview::ZoomView,
    /// Text files: the text with Markdown / source switch and search.
    view: Option<TextView>,
    pages: Option<Pages>,
    player: Option<MediaView>,
    /// `info` as loaded, before the length and video size are added.
    base_info: String,
}

impl Drop for Preview {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Preview {
    pub(super) fn new(path: PathBuf) -> Self {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let file = path.clone();
        let spawned = std::thread::Builder::new()
            .name("quokka-preview".into())
            .spawn(move || {
                let result = load(&file, &flag, 4096).map_err(|e| e.to_string());
                if !flag.load(Ordering::Relaxed) {
                    let _ = tx.send(result);
                } else if let Ok((Content::Media { file, temp: true }, _)) = result {
                    let _ = std::fs::remove_file(file);
                }
            });
        let error = spawned.err().map(|e| e.to_string());
        let loading = error.is_none();
        Self {
            path,
            rx,
            cancel,
            texture: None,
            info: String::new(),
            loading,
            error,
            dimensions: (0, 0),
            zoom: Default::default(),
            view: None,
            pages: None,
            player: None,
            base_info: String::new(),
        }
    }

    pub(super) fn show(&mut self, ctx: &egui::Context, esc: bool) -> bool {
        if self.loading {
            match self.rx.try_recv() {
                Ok(Ok((content, info))) => {
                    self.info = info;
                    match content {
                        Content::Text(text) => {
                            let ext = self.path.extension().unwrap_or_default().to_string_lossy().to_ascii_lowercase();
                            self.view = Some(TextView::new(&text, is_markdown_extension(&ext), Id::unique("viewer-search"), true));
                        }
                        Content::Photo { pixels, dimensions } => {
                            self.info =
                                format!("{} × {} · {}", dimensions.0, dimensions.1, self.info);
                            self.dimensions = dimensions;
                            self.texture = Some(ctx.load_texture(
                                "photo-preview",
                                pixels,
                                egui::TextureOptions::LINEAR,
                            ));
                        }
                        Content::Pdf { pixels, dimensions, pages, data } => {
                            self.dimensions = dimensions;
                            self.texture = Some(ctx.load_texture("photo-preview", pixels, egui::TextureOptions::LINEAR));
                            self.pages = Some(Pages { data, count: pages, wanted: 0, shown: 0, drawing: None, error: None });
                        }
                        Content::Media { file, temp } => {
                            self.base_info = self.info.clone();
                            self.player = Some(MediaView::new(file, temp, ctx));
                        }
                    }
                    self.loading = false;
                }
                Ok(Err(e)) => {
                    self.error = Some(e);
                    self.loading = false;
                }
                Err(TryRecvError::Disconnected) => {
                    self.error = Some(tr!("Просмотр прерван", "Preview was interrupted").into());
                    self.loading = false;
                }
                Err(TryRecvError::Empty) => ctx.request_repaint_after(Duration::from_millis(40)),
            }
        }
        self.receive_page(ctx);
        // Esc first clears the search, then closes the viewer
        let clear_search = esc && self.view.as_ref().is_some_and(|v| v.esc_clears_search(ctx));
        let keys_close = !super::media::fullscreen() && ctx.input(|i| i.key_pressed(Key::F3) || i.key_pressed(Key::F10));
        let mut close = (esc && !clear_search) || keys_close;
        let screen = ctx.content_rect();
        let name = self.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let width = (screen.width() * 0.85).min(1200.0);
        dialog(ctx, "viewer", width, |ui| {
            dialog_header(ui, Glyph::Eye, BLUE(), &name, Some(&self.info));
            if self.loading {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(tr!("Загрузка…", "Loading…"));
                });
                ui.add_space(80.0);
            } else if let Some(error) = &self.error {
                ui.colored_label(RED, error);
            } else if self.player.is_some() {
                self.media(ui, (screen.height() * 0.62).max(160.0));
            } else if let Some(texture) = self.texture.clone() {
                self.photo(ui, &texture, (screen.height() * 0.62).max(120.0));
            } else if let Some(view) = &mut self.view {
                let find = ui.input(|i| i.modifiers.command && i.key_pressed(Key::F));
                view.ui(ui, (screen.height() * 0.62).max(160.0) + 36.0, find, false);
            }
            ui.add_space(12.0);
            buttons_row(ui, |ui| {
                if btn(ui, tr!("Закрыть", "Close"), BLUE(), Color32::WHITE).clicked() {
                    close = true;
                }
                ui.label(
                    RichText::new(if self.player.is_some() {
                        tr!(
                            "F3 / Esc — закрыть · Пробел — пауза · ← / → — 5 с · ↑ / ↓ — громкость · F — во весь экран",
                            "F3 / Esc — close · Space — pause · ← / → — 5 s · ↑ / ↓ — volume · F — full screen"
                        )
                    } else if self.view.is_some() {
                        tr!("F3 / Esc — закрыть · Ctrl+F — поиск", "F3 / Esc — close · Ctrl+F — search")
                    } else if self.pages.as_ref().is_some_and(|p| p.count > 1) {
                        tr!("F3 / Esc — закрыть · PgUp / PgDn, Home / End — страницы", "F3 / Esc — close · PgUp / PgDn, Home / End — pages")
                    } else {
                        tr!("F3 / Esc — закрыть", "F3 / Esc — close")
                    })
                        .color(MUTED())
                        .size(12.5),
                );
            });
        });
        !close
    }
}

impl Preview {
    /// The player: video picture or music card, and the playback controls.
    fn media(&mut self, ui: &mut Ui, height: f32) {
        let Some(view) = &mut self.player else { return };
        view.ui(ui, height, true);
        self.info = view.describe(&self.base_info);
    }

    /// The photo with its zoom toolbar (see [`super::zoomview`]).
    fn photo(&mut self, ui: &mut Ui, texture: &egui::TextureHandle, height: f32) {
        ui.horizontal(|ui| {
            self.page_bar(ui);
            self.zoom.toolbar(ui);
            ui.add_space(12.0);
            ui.label(
                RichText::new(tr!(
                    "Колесо или щипок — масштаб, перетаскивание — сдвиг, двойной щелчок — вписать / 100 %",
                    "Wheel or pinch — zoom, drag — pan, double-click — fit / 100 %"
                ))
                .color(MUTED())
                .size(12.0),
            );
        });
        ui.add_space(6.0);
        let (view, _) = ui.allocate_exact_size(vec2(ui.available_width().max(1.0), height), Sense::hover());
        self.zoom.show(ui, view, texture, self.dimensions, Color32::WHITE, true);
    }
}

impl Preview {
    /// Page buttons and counter for a PDF of more than one page; keys PgUp / PgDn / Home / End.
    fn page_bar(&mut self, ui: &mut Ui) {
        let Some(pages) = &mut self.pages else { return };
        if pages.count > 1 {
            let last = pages.count - 1;
            let mut wanted = pages.wanted;
            ui.input(|i| {
                if i.key_pressed(Key::PageDown) {
                    wanted = (wanted + 1).min(last);
                }
                if i.key_pressed(Key::PageUp) {
                    wanted = wanted.saturating_sub(1);
                }
                if i.key_pressed(Key::Home) {
                    wanted = 0;
                }
                if i.key_pressed(Key::End) {
                    wanted = last;
                }
            });
            ui.spacing_mut().item_spacing.x = 4.0;
            if ui.add_enabled(wanted > 0, egui::Button::new("◀")).on_hover_text(tr!("Предыдущая страница (PgUp)", "Previous page (PgUp)")).clicked() {
                wanted -= 1;
            }
            ui.label(format!("{} {} / {}", tr!("Стр.", "Page"), wanted + 1, pages.count));
            if ui.add_enabled(wanted < last, egui::Button::new("▶")).on_hover_text(tr!("Следующая страница (PgDn)", "Next page (PgDn)")).clicked() {
                wanted += 1;
            }
            if pages.wanted != wanted {
                pages.wanted = wanted;
                pages.error = None;
                if pages.drawing.is_none() {
                    pages.draw(ui.ctx());
                }
            }
            if pages.drawing.is_some() {
                ui.spinner();
            }
            if let Some(error) = &pages.error {
                ui.colored_label(RED, error);
            }
            ui.add_space(12.0);
        }
    }

    /// A page drawn in the background: show it, then draw the next one asked for meanwhile.
    fn receive_page(&mut self, ctx: &egui::Context) {
        let Some(pages) = &mut self.pages else { return };
        let Some((page, rx)) = &pages.drawing else { return };
        let page = *page;
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return ctx.request_repaint_after(Duration::from_millis(40)),
            Err(TryRecvError::Disconnected) => Err(tr!("Просмотр прерван", "Preview was interrupted").into()),
        };
        pages.drawing = None;
        match result {
            Ok((pixels, dimensions)) => {
                pages.shown = page;
                self.dimensions = dimensions;
                match &mut self.texture {
                    Some(texture) => texture.set(pixels, egui::TextureOptions::LINEAR),
                    None => self.texture = Some(ctx.load_texture("photo-preview", pixels, egui::TextureOptions::LINEAR)),
                }
            }
            Err(e) if page == pages.wanted => pages.error = Some(e),
            Err(_) => {}
        }
        if pages.wanted != pages.shown {
            pages.draw(ctx);
        }
    }
}

impl Pages {
    /// Start drawing the page asked for.
    fn draw(&mut self, ctx: &egui::Context) {
        let (tx, rx) = mpsc::channel();
        let (data, page, ctx2) = (self.data.clone(), self.wanted, ctx.clone());
        let spawned = std::thread::Builder::new().name("quokka-pdf-page".into()).spawn(move || {
            let never = AtomicBool::new(false);
            let result = pdf::render(&data, page, 4096, &never).map(|p| (p.pixels, p.dimensions)).map_err(|e| e.to_string());
            let _ = tx.send(result);
            ctx2.request_repaint();
        });
        match spawned {
            Ok(_) => self.drawing = Some((page, rx)),
            Err(e) => self.error = Some(e.to_string()),
        }
    }
}

/// Read and decode `path`; photos larger than `max_side` px are scaled down.
pub(super) fn load(
    path: &std::path::Path,
    cancel: &AtomicBool,
    max_side: u32,
) -> Result<(Content, String), Box<dyn std::error::Error>> {
    let ext = path
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    if is_media_extension(&ext) {
        return media_source(path, &ext, cancel);
    }
    if is_pdf_extension(&ext) {
        let (data, total) = if quokka_domain::remote::is_remote(path) {
            quokka_infra::xfer::read_limited(path, PDF_LIMIT)?
        } else {
            quokka_infra::archive::read(path, PDF_LIMIT, false, cancel)?
        };
        if total > PDF_LIMIT as u64 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::FileTooLarge,
                tr!("PDF больше 256 МБ — откройте его в программе для PDF", "The PDF is over 256 MB — open it in a PDF app"),
            )
            .into());
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(std::io::Error::from(std::io::ErrorKind::Interrupted).into());
        }
        let page = pdf::render(&data, 0, max_side, cancel)?;
        let info = format!(
            "{} · PDF · {}",
            format_size(total),
            if page.pages == 1 { tr!("1 страница", "1 page").to_owned() } else { format!("{} {}", page.pages, tr!("стр.", "pages")) }
        );
        let content = Content::Pdf { pixels: page.pixels, dimensions: page.dimensions, pages: page.pages, data: Arc::new(data) };
        return Ok((content, info));
    }
    let photo = is_photo_extension(&ext);
    if !photo && !is_text_extension(&ext) {
        return Err(unsupported_text_preview().into());
    }
    let limit = if photo { 64 * 1024 * 1024 } else { 512 * 1024 };
    let (data, total) = if quokka_domain::remote::is_remote(path) {
        quokka_infra::xfer::read_limited(path, limit)?
    } else {
        quokka_infra::archive::read(path, limit, !photo, cancel)?
    };
    if cancel.load(Ordering::Relaxed) {
        return Err(std::io::Error::from(std::io::ErrorKind::Interrupted).into());
    }
    if is_vector_extension(&ext) {
        let (pixels, dimensions) = render_svg(&data, max_side)?;
        if cancel.load(Ordering::Relaxed) {
            return Err(std::io::Error::from(std::io::ErrorKind::Interrupted).into());
        }
        let info = format!("{} · SVG", format_size(total));
        return Ok((Content::Photo { pixels, dimensions }, info));
    }
    if photo {
        use image::ImageDecoder;
        let mut reader =
            image::ImageReader::new(std::io::Cursor::new(data)).with_guessed_format()?;
        let mut limits = image::Limits::default();
        limits.max_alloc = Some(256 * 1024 * 1024);
        limits.max_image_width = Some(16384);
        limits.max_image_height = Some(16384);
        reader.limits(limits);
        let mut decoder = reader.into_decoder()?;
        let orientation = decoder.orientation().ok();
        let mut image = image::DynamicImage::from_decoder(decoder)?;
        if let Some(orientation) = orientation {
            image.apply_orientation(orientation);
        }
        let dimensions = (image.width(), image.height());
        // Bound GPU memory and texture dimensions independently of decoder limits.
        let reduced = dimensions.0 > max_side || dimensions.1 > max_side;
        if reduced {
            image = image.thumbnail(max_side, max_side);
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(std::io::Error::from(std::io::ErrorKind::Interrupted).into());
        }
        let rgba = image.into_rgba8();
        let pixels = egui::ColorImage::from_rgba_unmultiplied(
            [rgba.width() as usize, rgba.height() as usize],
            rgba.as_raw(),
        );
        let info = format!(
            "{}{}",
            format_size(total),
            if reduced && max_side >= 4096 {
                tr!(" · уменьшено до 4096 px", " · reduced to 4096 px")
            } else {
                ""
            }
        );
        Ok((Content::Photo { pixels, dimensions }, info))
    } else {
        let text = preview_text(&data, total > data.len() as u64)?;
        let info = format!(
            "{} · {}{}",
            format_size(total),
            tr!("текст", "text"),
            if total > limit as u64 {
                tr!(" · показано начало", " · showing the beginning")
            } else {
                ""
            }
        );
        Ok((Content::Text(text.to_owned()), info))
    }
}

/// Audio and video inside ZIP folders and on remote drives are copied to a
/// temporary file first, up to this size.
const MEDIA_COPY_LIMIT: usize = 512 * 1024 * 1024;

/// A file the media engine can open: the file itself on a local disk, otherwise a
/// temporary copy.
fn media_source(path: &std::path::Path, ext: &str, cancel: &AtomicBool) -> Result<(Content, String), Box<dyn std::error::Error>> {
    let kind = ext.to_ascii_uppercase();
    let remote = quokka_domain::remote::is_remote(path);
    if !remote && !quokka_infra::archive::is_member(path) {
        let size = std::fs::metadata(path)?.len();
        return Ok((Content::Media { file: path.to_path_buf(), temp: false }, format!("{} · {kind}", format_size(size))));
    }
    let (data, total) = if remote {
        quokka_infra::xfer::read_limited(path, MEDIA_COPY_LIMIT + 1)?
    } else {
        quokka_infra::archive::read(path, MEDIA_COPY_LIMIT + 1, false, cancel)?
    };
    if total > MEDIA_COPY_LIMIT as u64 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::FileTooLarge,
            tr!("Файл больше 512 МБ — скопируйте его на диск, чтобы воспроизвести", "The file is over 512 MB — copy it to a disk to play it"),
        )
        .into());
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(std::io::Error::from(std::io::ErrorKind::Interrupted).into());
    }
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let file = std::env::temp_dir().join(format!("quokka-media-{}-{n}.{ext}", std::process::id()));
    std::fs::write(&file, &data)?;
    Ok((Content::Media { file, temp: true }, format!("{} · {kind}", format_size(total))))
}

/// PDFs are read whole into memory, up to this size.
const PDF_LIMIT: usize = 256 * 1024 * 1024;

fn unsupported_text_preview() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        tr!(
            "Невозможно показать файл как текст: нетекстовый или неподдерживаемый формат",
            "Cannot preview this file as text: non-text or unsupported format"
        ),
    )
}

pub(super) fn is_photo_extension(ext: &str) -> bool {
    matches!(ext, "png" | "jpg" | "jpeg" | "bmp" | "gif" | "webp" | "ico") || is_vector_extension(ext)
}

/// Vector drawings shown as a picture (their source opens with F4).
pub(super) fn is_vector_extension(ext: &str) -> bool {
    matches!(ext, "svg" | "svgz")
}

/// System fonts for text in SVG drawings: read once, on the first drawing that needs them.
fn svg_fonts() -> Arc<resvg::usvg::fontdb::Database> {
    static FONTS: std::sync::OnceLock<Arc<resvg::usvg::fontdb::Database>> = std::sync::OnceLock::new();
    FONTS
        .get_or_init(|| {
            let mut db = resvg::usvg::fontdb::Database::new();
            db.load_system_fonts();
            Arc::new(db)
        })
        .clone()
}

/// Rasterise an SVG (or gzip-compressed SVGZ) drawing. Small drawings such as icons
/// are drawn larger so they stay sharp when fitted to the window; the longest side
/// never exceeds `max_side`. Returns the pixels and the drawing's own size.
fn render_svg(data: &[u8], max_side: u32) -> Result<(egui::ColorImage, (u32, u32)), Box<dyn std::error::Error>> {
    use resvg::{tiny_skia, usvg};
    let needs_fonts = data.windows(5).any(|w| w == b"<text") || data.starts_with(&[0x1f, 0x8b]);
    let mut opt = usvg::Options::default();
    if needs_fonts {
        opt.fontdb = svg_fonts();
    }
    let tree = usvg::Tree::from_data(data, &opt)?;
    let size = tree.size();
    let (w, h) = (size.width(), size.height());
    let longest = w.max(h).max(1.0);
    let target = longest.max(1024.0).min(max_side.max(1) as f32);
    let scale = target / longest;
    let (pw, ph) = (((w * scale).round() as u32).max(1), ((h * scale).round() as u32).max(1));
    let mut pixmap = tiny_skia::Pixmap::new(pw, ph).ok_or("invalid SVG size")?;
    resvg::render(&tree, tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    let pixels = egui::ColorImage::from_rgba_premultiplied([pw as usize, ph as usize], pixmap.data());
    Ok((pixels, (w.round() as u32, h.round() as u32)))
}

pub(super) fn is_text_extension(ext: &str) -> bool {
    matches!(
        ext,
        "" | "txt"
            | "text"
            | "log"
            | "md"
            | "markdown"
            | "rst"
            | "csv"
            | "tsv"
            | "json"
            | "jsonl"
            | "xml"
            | "html"
            | "htm"
            | "css"
            | "scss"
            | "sass"
            | "less"
            | "yaml"
            | "yml"
            | "toml"
            | "ini"
            | "cfg"
            | "conf"
            | "config"
            | "properties"
            | "env"
            | "gitignore"
            | "gitattributes"
            | "editorconfig"
            | "rs"
            | "c"
            | "h"
            | "cpp"
            | "hpp"
            | "cc"
            | "cxx"
            | "cs"
            | "java"
            | "kt"
            | "kts"
            | "go"
            | "py"
            | "pyw"
            | "rb"
            | "php"
            | "js"
            | "jsx"
            | "mjs"
            | "cjs"
            | "ts"
            | "tsx"
            | "vue"
            | "svelte"
            | "sh"
            | "bash"
            | "zsh"
            | "fish"
            | "ps1"
            | "psm1"
            | "psd1"
            | "bat"
            | "cmd"
            | "sql"
            | "lua"
            | "r"
            | "swift"
            | "dart"
            | "ex"
            | "exs"
            | "erl"
            | "hrl"
            | "hs"
            | "pl"
            | "pm"
            | "cmake"
            | "mk"
            | "gradle"
            | "tex"
            | "bib"
            | "srt"
            | "vtt"
            | "diff"
            | "patch"
            | "lock"
    )
}

fn preview_text(data: &[u8], truncated: bool) -> std::io::Result<&str> {
    let text = match std::str::from_utf8(data) {
        Ok(text) => text,
        // A bounded read may split the last UTF-8 character.
        Err(error) if truncated && error.error_len().is_none() => {
            std::str::from_utf8(&data[..error.valid_up_to()])
                .map_err(|_| unsupported_text_preview())?
        }
        Err(_) => return Err(unsupported_text_preview()),
    };
    if text
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t' | '\u{c}'))
    {
        return Err(unsupported_text_preview());
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn previews_photos_from_disk_and_zip_and_reports_invalid_images() {
        let root = std::env::temp_dir().join(format!("quokka-preview-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("photo.png");
        image::RgbaImage::from_pixel(32, 16, image::Rgba([10, 20, 30, 255]))
            .save(&path)
            .unwrap();
        let cancel = AtomicBool::new(false);
        match load(&path, &cancel, 4096).unwrap().0 {
            Content::Photo { pixels, dimensions } => {
                assert_eq!(dimensions, (32, 16));
                assert_eq!(pixels.size, [32, 16]);
            }
            _ => panic!("expected photo"),
        }
        let archive = root.join("photos.zip");
        let mut writer = quokka_infra::zip::ZipWriter::create(&archive).unwrap();
        writer
            .add_file(
                "photos/photo.png",
                &mut fs::File::open(&path).unwrap(),
                None,
                |_| Ok(()),
            )
            .unwrap();
        writer.finish().unwrap();
        assert!(matches!(
            load(&archive.join("photos/photo.png"), &cancel, 4096).unwrap().0,
            Content::Photo {
                dimensions: (32, 16),
                ..
            }
        ));
        fs::write(&path, b"invalid image").unwrap();
        assert!(load(&path, &cancel, 4096).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn svg_is_drawn_as_a_picture() {
        let path = std::env::temp_dir().join(format!("quokka-preview-{}.svg", std::process::id()));
        fs::write(&path, r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><rect width="20" height="10" fill="#f00"/></svg>"##).unwrap();
        let cancel = AtomicBool::new(false);
        match load(&path, &cancel, 4096).unwrap().0 {
            Content::Photo { pixels, dimensions } => {
                assert_eq!(dimensions, (20, 10), "the drawing's own size is reported");
                assert_eq!(pixels.size, [1024, 512], "small drawings are drawn large to stay sharp");
                assert_eq!(pixels.pixels[0], egui::Color32::RED);
            }
            _ => panic!("expected a picture"),
        }
        match load(&path, &cancel, 256).unwrap().0 {
            Content::Photo { pixels, .. } => assert_eq!(pixels.size, [256, 128], "never above the limit"),
            _ => panic!("expected a picture"),
        }
        fs::write(&path, "<svg").unwrap();
        assert!(load(&path, &cancel, 4096).is_err(), "broken SVG");
        fs::remove_file(path).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn pdf_shows_its_first_page_from_disk_and_zip() {
        let root = std::env::temp_dir().join(format!("quokka-preview-pdf-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("document.PDF");
        fs::write(&path, crate::app::pdf::tests::sample(2)).unwrap();
        let cancel = AtomicBool::new(false);
        match load(&path, &cancel, 1024).unwrap() {
            (Content::Pdf { pixels, dimensions, pages, data }, info) => {
                assert_eq!((pages, dimensions), (2, (267, 133)));
                assert_eq!(pixels.size, [1024, 512]);
                assert_eq!(data.len() as u64, fs::metadata(&path).unwrap().len());
                assert!(info.contains("PDF"), "{info}");
            }
            _ => panic!("expected a PDF"),
        }
        let archive = root.join("docs.zip");
        let mut writer = quokka_infra::zip::ZipWriter::create(&archive).unwrap();
        writer.add_file("docs/document.pdf", &mut fs::File::open(&path).unwrap(), None, |_| Ok(())).unwrap();
        writer.finish().unwrap();
        assert!(matches!(load(&archive.join("docs/document.pdf"), &cancel, 1024).unwrap().0, Content::Pdf { pages: 2, .. }));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn text_binary_and_cancelled_previews() {
        let path =
            std::env::temp_dir().join(format!("quokka-preview-text-{}.txt", std::process::id()));
        let cancel = AtomicBool::new(false);
        fs::write(&path, "Текст").unwrap();
        assert!(matches!(load(&path, &cancel, 4096).unwrap().0, Content::Text(text) if text == "Текст"));
        fs::write(&path, b"\0abc").unwrap();
        assert!(load(&path, &cancel, 4096).is_err());
        cancel.store(true, Ordering::Relaxed);
        assert!(load(&path, &cancel, 4096).is_err());
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn media_is_played_from_disk_or_from_a_temporary_copy() {
        let root = std::env::temp_dir().join(format!("quokka-preview-media-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let cancel = AtomicBool::new(false);
        let song = root.join("song.MP3");
        fs::write(&song, b"not really audio").unwrap();
        match load(&song, &cancel, 4096).unwrap() {
            (Content::Media { file, temp: false }, info) => {
                assert_eq!(file, song);
                assert!(info.ends_with("MP3"), "{info}");
            }
            _ => panic!("a local file is played in place"),
        }
        let archive = root.join("media.zip");
        let mut writer = quokka_infra::zip::ZipWriter::create(&archive).unwrap();
        writer.add_file("clip.mp4", &mut std::io::Cursor::new(b"video bytes".as_slice()), None, |_| Ok(())).unwrap();
        writer.finish().unwrap();
        match load(&archive.join("clip.mp4"), &cancel, 4096).unwrap() {
            (Content::Media { file, temp: true }, _) => {
                assert_eq!(fs::read(&file).unwrap(), b"video bytes");
                assert_eq!(file.extension().unwrap(), "mp4", "the engine picks the format by extension");
                fs::remove_file(file).unwrap();
            }
            _ => panic!("a file in a ZIP folder is copied out"),
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_archives_and_unsupported_files_on_disk_and_in_zip() {
        let root =
            std::env::temp_dir().join(format!("quokka-preview-types-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let cancel = AtomicBool::new(false);
        for name in [
            "archive.ZIP",
            "archive.7z",
            "archive.tar",
            "document.pdf",
            "document.docx",
            "app.exe",
            "unknown.xyz",
        ] {
            let path = root.join(name);
            // Unsupported formats must be rejected even with text-like or empty content.
            fs::write(&path, b"plain text").unwrap();
            assert!(load(&path, &cancel, 4096).is_err(), "{name}");
        }
        let archive = root.join("files.zip");
        let mut writer = quokka_infra::zip::ZipWriter::create(&archive).unwrap();
        for (name, data) in [
            ("nested.zip", b"plain text".as_slice()),
            ("binary.txt", b"abc\0def".as_slice()),
            ("readme.txt", "Текст".as_bytes()),
        ] {
            writer
                .add_file(name, &mut std::io::Cursor::new(data), None, |_| Ok(()))
                .unwrap();
        }
        writer.finish().unwrap();
        assert!(load(&archive, &cancel, 4096).is_err());
        assert!(load(&archive.join("nested.zip"), &cancel, 4096).is_err());
        assert!(load(&archive.join("binary.txt"), &cancel, 4096).is_err());
        assert!(
            matches!(load(&archive.join("readme.txt"), &cancel, 4096).unwrap().0, Content::Text(text) if text == "Текст")
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn validates_all_text_bytes_and_handles_utf8_at_preview_limit() {
        assert_eq!(
            preview_text("Текст\n\t".as_bytes(), false).unwrap(),
            "Текст\n\t"
        );
        assert_eq!(preview_text(b"", false).unwrap(), "");
        assert!(preview_text(b"text\xff", false).is_err());
        assert!(preview_text(b"text\x01", false).is_err());
        let mut data = vec![b'a'; 8192];
        data.push(0);
        assert!(preview_text(&data, false).is_err());
        assert_eq!(preview_text(b"text\xd0", true).unwrap(), "text");
        assert!(preview_text(b"text\xd0", false).is_err());
        assert!(preview_text(b"text\xff", true).is_err());
    }
}
