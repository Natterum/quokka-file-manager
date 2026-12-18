//! Markdown in the viewer (F3) and quick view: the source is parsed with
//! pulldown-cmark into blocks of styled text, each drawn as one selectable galley,
//! so search hits can be highlighted in the rendered text as well as in the source.

use super::*;
use eframe::egui::text::{CCursor, LayoutJob, TextFormat};
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use std::ops::Range;

/// Search stops counting after this many hits.
const MAX_HITS: usize = 10_000;

/// Whether Markdown opens as source text; the last choice holds until the app closes,
/// shared by the viewer and quick view.
static SHOW_SOURCE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A text file with a toolbar: Markdown / source switch and search in the text.
/// Used by the viewer (F3) and quick view (Ctrl+Q).
pub(super) struct TextView {
    plain: Doc,
    rendered: Option<Doc>,
    /// Id of the search field.
    id: Id,
    query: String,
    hits: Vec<Hit>,
    current: usize,
    /// Query and mode the hits were found for.
    found_for: Option<(String, bool)>,
    scroll: bool,
    focus: bool,
}

impl TextView {
    /// `markdown`: also offer the rendered view. `focus`: put the cursor into the search field.
    pub(super) fn new(text: &str, markdown: bool, id: Id, focus: bool) -> Self {
        TextView {
            plain: Doc::plain(text),
            rendered: markdown.then(|| Doc::markdown(text)),
            id,
            query: String::new(),
            hits: Vec::new(),
            current: 0,
            found_for: None,
            scroll: false,
            focus,
        }
    }

    /// Whether Esc should clear the search rather than close what holds the view.
    pub(super) fn esc_clears_search(&self, ctx: &egui::Context) -> bool {
        !self.query.is_empty() && ctx.memory(|m| m.has_focus(self.id))
    }

    fn source(&self) -> bool {
        self.rendered.is_none() || SHOW_SOURCE.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Draw into `height` points: the toolbar, then the text. `find_key`: Ctrl+F was pressed.
    /// Returns how far the text is scrolled.
    pub(super) fn ui(&mut self, ui: &mut Ui, height: f32, find_key: bool, dim: bool) -> f32 {
        const BAR: f32 = 34.0;
        // The toolbar is drawn after the text into space kept for it: a focused search
        // field asks to be scrolled into view, and the text's scroll area must not take that.
        let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), BAR), Sense::hover());
        ui.add_space(6.0);
        let source = self.source();
        let key = (self.query.clone(), source);
        if self.found_for.as_ref() != Some(&key) {
            let doc = if source { &self.plain } else { self.rendered.as_ref().unwrap_or(&self.plain) };
            self.hits = doc.find(&self.query);
            self.current = 0;
            self.scroll = !self.hits.is_empty();
            self.found_for = Some(key);
        }
        let current = (!self.hits.is_empty()).then_some(self.current);
        let scroll = std::mem::take(&mut self.scroll);
        let doc = if source { &self.plain } else { self.rendered.as_ref().unwrap_or(&self.plain) };
        let hits = &self.hits;
        let offset = ui.scope(|ui| {
            if dim {
                ui.multiply_opacity(0.45);
            }
            egui::Frame::new().fill(if source { INPUT_BG() } else { CARD() }).corner_radius(rad(8.0)).inner_margin(Margin::same(10)).show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt((self.id, "text", source))
                    .max_height((height - BAR - 6.0 - 20.0).max(40.0))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        // room for borders at the edges, and for the scroll bar that floats over the right edge
                        egui::Frame::new().inner_margin(Margin { left: 2, right: 12, top: 2, bottom: 0 }).show(ui, |ui| {
                            doc.show(ui, hits, current, scroll);
                        });
                        ui.add_space(8.0);
                    })
                    .state
                    .clamped_offset()
                    .y
            })
            .inner
        })
        .inner;
        // a child that leaves the layout of `ui` alone: what follows goes below the text
        let mut bar_ui = ui.new_child(egui::UiBuilder::new().max_rect(bar).layout(Layout::left_to_right(Align::Center)));
        // a little above and below the strip, so focus outlines are not cut
        bar_ui.set_clip_rect(bar.expand2(vec2(0.0, 3.0)).intersect(ui.clip_rect()));
        self.toolbar(&mut bar_ui, find_key);
        offset
    }

    fn toolbar(&mut self, ui: &mut Ui, find_key: bool) {
        let before = (self.query.clone(), self.current, self.source());
        if self.rendered.is_some() {
            let items = [tr!("Markdown", "Markdown"), tr!("Текст", "Text")];
            if let Some(i) = segmented(ui, &items, usize::from(self.source())) {
                SHOW_SOURCE.store(i == 1, std::sync::atomic::Ordering::Relaxed);
            }
            ui.add_space(12.0);
        }
        let (prev, next) = ui
            .with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let next = icon_btn(ui, Glyph::ArrowDown, TEXT_SOFT(), tr!("Следующее (Enter)", "Next (Enter)")).clicked();
                let prev = icon_btn(ui, Glyph::ArrowUp, TEXT_SOFT(), tr!("Предыдущее (Shift+Enter)", "Previous (Shift+Enter)")).clicked();
                ui.add_space(4.0);
                let count = match (self.query.is_empty(), self.hits.len()) {
                    (true, _) => String::new(),
                    (false, 0) => tr!("Не найдено", "No matches").to_string(),
                    (false, n) if n >= MAX_HITS => format!("{} / {n}+", self.current + 1),
                    (false, n) => format!("{} / {n}", self.current + 1),
                };
                let color = if !self.query.is_empty() && self.hits.is_empty() { RED } else { MUTED() };
                ui.add_sized(vec2(84.0, 24.0), egui::Label::new(RichText::new(count).size(12.5).color(color)).truncate());
                let field = ui.add(
                    egui::TextEdit::singleline(&mut self.query)
                        .id(self.id)
                        .hint_text(tr!("Поиск в тексте", "Search in text"))
                        .desired_width(ui.available_width().clamp(80.0, 260.0))
                        .margin(vec2(8.0, 5.0))
                        .font(regular(13.5)),
                );
                if std::mem::take(&mut self.focus) || find_key {
                    field.request_focus();
                }
                let (enter, esc, shift) = ui.input(|i| (i.key_pressed(Key::Enter), i.key_pressed(Key::Escape), i.modifiers.shift));
                let left = field.lost_focus();
                if left && esc {
                    self.query.clear();
                }
                let enter = left && enter;
                if enter {
                    field.request_focus();
                }
                (prev || (enter && shift), next || (enter && !shift))
            })
            .inner;
        let n = self.hits.len();
        if n > 0 && (prev || next) {
            self.current = if next { (self.current + 1) % n } else { (self.current + n - 1) % n };
            self.scroll = true;
        }
        if (self.query.clone(), self.current, self.source()) != before {
            // the text above was drawn with the old state
            ui.ctx().request_repaint();
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
struct Style {
    bold: bool,
    italic: bool,
    strike: bool,
    code: bool,
    link: bool,
    muted: bool,
}

/// What plain text in a run is drawn with.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
enum Base {
    #[default]
    Body,
    Heading(u8),
    /// A fenced or indented code block, or raw HTML.
    Code,
    /// The file's source, as is.
    Raw,
}

/// Text with inline styles, drawn as one galley.
#[derive(Default, Debug)]
pub(super) struct Run {
    pub text: String,
    /// Cover the whole text, in order.
    styles: Vec<(Range<usize>, Style)>,
    links: Vec<(Range<usize>, String)>,
    base: Base,
}

impl Run {
    fn push(&mut self, text: &str, style: Style) {
        if text.is_empty() {
            return;
        }
        let start = self.text.len();
        self.text.push_str(text);
        let end = self.text.len();
        match self.styles.last_mut() {
            Some((r, s)) if *s == style && r.end == start => r.end = end,
            _ => self.styles.push((start..end, style)),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Marker {
    Bullet(usize),
    Number(u64),
    Task(bool),
}

#[derive(Debug)]
enum Block {
    Text { run: usize, indent: usize, quote: usize, marker: Option<Marker> },
    Heading { run: usize, level: u8 },
    Code { run: usize, indent: usize, quote: usize },
    Rule,
    /// Rows of cells (runs); the first row is the header.
    Table { rows: Vec<Vec<usize>> },
}

/// A document ready to draw: the rendered Markdown, or a plain text file.
#[derive(Default, Debug)]
pub(super) struct Doc {
    runs: Vec<Run>,
    blocks: Vec<Block>,
}

/// A search hit: a byte range in one run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Hit {
    run: usize,
    range: Range<usize>,
}

pub(super) fn is_markdown_extension(ext: &str) -> bool {
    matches!(ext, "md" | "markdown" | "mdown" | "mkd")
}

impl Doc {
    /// The text as is, in a monospace font.
    pub(super) fn plain(text: &str) -> Doc {
        let mut run = Run { base: Base::Raw, ..Default::default() };
        run.push(text, Style::default());
        Doc { runs: vec![run], blocks: vec![Block::Text { run: 0, indent: 0, quote: 0, marker: None }] }
    }

    pub(super) fn markdown(src: &str) -> Doc {
        let opts = Options::ENABLE_TABLES
            | Options::ENABLE_STRIKETHROUGH
            | Options::ENABLE_TASKLISTS
            | Options::ENABLE_FOOTNOTES
            | Options::ENABLE_YAML_STYLE_METADATA_BLOCKS;
        let mut b = Builder::default();
        for event in Parser::new_ext(src, opts) {
            b.event(event);
        }
        b.flush();
        b.doc
    }

    /// Case-insensitive hits of `query`, in reading order.
    pub(super) fn find(&self, query: &str) -> Vec<Hit> {
        let mut out = Vec::new();
        for (run, r) in self.runs.iter().enumerate() {
            for range in find_in(&r.text, query, MAX_HITS - out.len()) {
                out.push(Hit { run, range });
            }
            if out.len() >= MAX_HITS {
                break;
            }
        }
        out
    }

    /// Draw the document; `current` is the hit to stand out, and to scroll to when `scroll`.
    pub(super) fn show(&self, ui: &mut Ui, hits: &[Hit], current: Option<usize>, scroll: bool) {
        let mut per_run: Vec<Vec<(Range<usize>, bool)>> = vec![Vec::new(); self.runs.len()];
        for (i, h) in hits.iter().enumerate() {
            if let Some(v) = per_run.get_mut(h.run) {
                v.push((h.range.clone(), Some(i) == current));
            }
        }
        let target = current.filter(|_| scroll).and_then(|i| hits.get(i));
        let draw = |ui: &mut Ui, run: usize, wrap: f32| {
            let at = target.filter(|h| h.run == run).map(|h| h.range.start);
            self.draw_run(ui, run, &per_run[run], wrap, at);
        };
        ui.spacing_mut().item_spacing.y = 6.0;
        for (i, block) in self.blocks.iter().enumerate() {
            match block {
                Block::Heading { run, level } => {
                    if i > 0 {
                        ui.add_space(if *level <= 2 { 12.0 } else { 6.0 });
                    }
                    draw(ui, *run, ui.available_width());
                    if *level <= 2 {
                        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
                        ui.painter().rect_filled(r, 0.0, BORDER());
                    }
                    ui.add_space(2.0);
                }
                Block::Text { run, indent, quote, marker } => {
                    indented(ui, *indent, *quote, *marker, |ui| draw(ui, *run, ui.available_width()));
                }
                Block::Code { run, indent, quote } => {
                    indented(ui, *indent, *quote, None, |ui| {
                        egui::Frame::new().fill(INPUT_BG()).stroke(Stroke::new(1.0, BORDER())).corner_radius(rad(6.0)).inner_margin(Margin::same(10)).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            draw(ui, *run, ui.available_width());
                        });
                    });
                }
                Block::Rule => {
                    ui.add_space(4.0);
                    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 2.0), Sense::hover());
                    ui.painter().rect_filled(r, 1.0, BORDER());
                    ui.add_space(4.0);
                }
                Block::Table { rows } => {
                    egui::ScrollArea::horizontal().id_salt(("md-table", i)).auto_shrink([false, true]).show(ui, |ui| {
                        egui::Frame::new().stroke(Stroke::new(1.0, BORDER())).corner_radius(rad(6.0)).inner_margin(Margin::same(8)).outer_margin(Margin { left: 1, right: 1, top: 1, bottom: 10 }).show(ui, |ui| {
                            egui::Grid::new(("md-grid", i)).striped(true).spacing(vec2(18.0, 6.0)).show(ui, |ui| {
                                for row in rows {
                                    for &cell in row {
                                        draw(ui, cell, 360.0);
                                    }
                                    ui.end_row();
                                }
                            });
                        });
                    });
                }
            }
        }
    }

    fn draw_run(&self, ui: &mut Ui, run: usize, hits: &[(Range<usize>, bool)], wrap: f32, scroll_to: Option<usize>) {
        let r = &self.runs[run];
        let mut job = layout(r, hits);
        job.wrap.max_width = wrap.max(40.0);
        let galley = ui.painter().layout_job(job);
        let resp = ui.add(egui::Label::new(galley.clone()).selectable(true).sense(Sense::click()));
        let origin = resp.rect.min.to_vec2();
        let byte_at = |pos: egui::Pos2| {
            let c = galley.cursor_from_pos(pos.to_vec2() - origin).index;
            r.text.char_indices().nth(c.0).map_or(r.text.len(), |(b, _)| b)
        };
        if !r.links.is_empty() {
            if let Some(pos) = resp.hover_pos() {
                let b = byte_at(pos);
                if let Some((_, url)) = r.links.iter().find(|(lr, _)| lr.contains(&b)) {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    if resp.clicked() && is_web_link(url) {
                        ui.ctx().open_url(egui::OpenUrl::new_tab(url.clone()));
                    }
                }
            }
        }
        if let Some(b) = scroll_to {
            let c = r.text[..b.min(r.text.len())].chars().count();
            let rect = galley.pos_from_cursor(CCursor::new(c)).translate(origin);
            ui.scroll_to_rect(rect.expand(24.0), Some(Align::Center));
        }
    }
}

fn is_web_link(url: &str) -> bool {
    let u = url.trim_start().to_ascii_lowercase();
    u.starts_with("https://") || u.starts_with("http://") || u.starts_with("mailto:")
}

/// Leave room for list levels and quotes, then draw the marker and the content.
fn indented(ui: &mut Ui, indent: usize, quote: usize, marker: Option<Marker>, add: impl FnOnce(&mut Ui)) {
    const LIST: f32 = 24.0;
    const QUOTE: f32 = 16.0;
    let left = ui.cursor().left();
    let resp = ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        let pad = quote as f32 * QUOTE + indent.saturating_sub(1) as f32 * LIST;
        if pad > 0.0 {
            ui.add_space(pad);
        }
        if indent > 0 {
            let (r, _) = ui.allocate_exact_size(vec2(LIST, 20.0), Sense::hover());
            if let Some(m) = marker {
                paint_marker(ui, r, m);
            }
        }
        ui.vertical(add);
    });
    let rect = resp.response.rect;
    for q in 0..quote {
        let x = left + q as f32 * QUOTE + 2.0;
        let bar = Rect::from_min_max(pos2(x, rect.top()), pos2(x + 3.0, rect.bottom()));
        ui.painter().rect_filled(bar, 1.5, FIELD_BORDER());
    }
}

fn paint_marker(ui: &Ui, r: Rect, m: Marker) {
    let p = ui.painter();
    let c = pos2(r.left() + 9.0, r.center().y);
    match m {
        Marker::Bullet(depth) => match depth % 3 {
            0 => {
                p.circle_filled(c, 2.8, TEXT_SOFT());
            }
            1 => {
                p.circle_stroke(c, 2.8, Stroke::new(1.2, TEXT_SOFT()));
            }
            _ => {
                p.rect_filled(Rect::from_center_size(c, vec2(5.0, 5.0)), 0.0, TEXT_SOFT());
            }
        },
        Marker::Number(n) => {
            p.text(pos2(r.right() - 6.0, r.center().y), Align2::RIGHT_CENTER, format!("{n}."), regular(14.5), TEXT_SOFT());
        }
        Marker::Task(done) => {
            let b = Rect::from_center_size(pos2(r.left() + 9.0, r.center().y), vec2(13.0, 13.0));
            if done {
                p.rect_filled(b, rad(3.0), BLUE());
                let pts = vec![pos2(b.left() + 3.0, b.center().y), pos2(b.left() + 5.5, b.bottom() - 3.5), pos2(b.right() - 3.0, b.top() + 3.5)];
                p.add(egui::Shape::line(pts, Stroke::new(1.6, Color32::WHITE)));
            } else {
                p.rect_stroke(b, rad(3.0), Stroke::new(1.2, FIELD_BORDER()), egui::StrokeKind::Inside);
            }
        }
    }
}

/// The layout job of a run: its styles, links and search hits.
fn layout(r: &Run, hits: &[(Range<usize>, bool)]) -> LayoutJob {
    let mut cuts: Vec<usize> = Vec::with_capacity(2 * (r.styles.len() + r.links.len() + hits.len()) + 2);
    cuts.push(0);
    cuts.push(r.text.len());
    for (x, _) in &r.styles {
        cuts.extend([x.start, x.end]);
    }
    for (x, _) in &r.links {
        cuts.extend([x.start, x.end]);
    }
    for (x, _) in hits {
        cuts.extend([x.start, x.end]);
    }
    cuts.sort_unstable();
    cuts.dedup();
    let mut job = LayoutJob { text: r.text.clone(), ..Default::default() };
    let (mut si, mut li, mut hi) = (0, 0, 0);
    for w in cuts.windows(2) {
        let (a, b) = (w[0], w[1]);
        if a >= b || b > r.text.len() {
            continue;
        }
        while si + 1 < r.styles.len() && r.styles[si].0.end <= a {
            si += 1;
        }
        while li < r.links.len() && r.links[li].0.end <= a {
            li += 1;
        }
        while hi < hits.len() && hits[hi].0.end <= a {
            hi += 1;
        }
        let style = r.styles.get(si).filter(|(x, _)| x.contains(&a)).map(|(_, s)| *s).unwrap_or_default();
        let link = r.links.get(li).is_some_and(|(x, _)| x.contains(&a));
        let hit = hits.get(hi).filter(|(x, _)| x.contains(&a)).map(|(_, cur)| *cur);
        job.sections.push(egui::text::LayoutSection { leading_space: 0.0, byte_range: egui::text::ByteIndex(a)..egui::text::ByteIndex(b), format: format(r.base, style, link, hit) });
    }
    job
}

fn format(base: Base, s: Style, link: bool, hit: Option<bool>) -> TextFormat {
    let size = match base {
        Base::Heading(1) => 26.0,
        Base::Heading(2) => 21.0,
        Base::Heading(3) => 18.0,
        Base::Heading(4) => 16.0,
        Base::Heading(_) | Base::Body => 14.5,
        Base::Code | Base::Raw => 13.0,
    };
    let heading = matches!(base, Base::Heading(_));
    let font_id = if matches!(base, Base::Code | Base::Raw) {
        mono(size)
    } else if s.code {
        mono(size * 0.9)
    } else if s.bold || heading {
        semibold(size)
    } else {
        regular(size)
    };
    let mut color = if link {
        BLUE()
    } else if s.muted {
        MUTED()
    } else if matches!(base, Base::Heading(6)) {
        TEXT_SOFT()
    } else {
        TEXT()
    };
    let mut background = if s.code && !matches!(base, Base::Code | Base::Raw) { INPUT_BG() } else { Color32::TRANSPARENT };
    match hit {
        Some(true) => {
            background = ORANGE;
            color = Color32::from_rgb(33, 39, 55);
        }
        Some(false) => background = SEARCH_HIT(),
        None => {}
    }
    TextFormat {
        font_id,
        color,
        background,
        italics: s.italic,
        underline: if link { Stroke::new(1.0, BLUE().gamma_multiply(0.6)) } else { Stroke::NONE },
        strikethrough: if s.strike { Stroke::new(1.0, TEXT_SOFT()) } else { Stroke::NONE },
        line_height: matches!(base, Base::Body).then_some(22.0),
        ..Default::default()
    }
}

/// Lower case of one character, kept to one character so byte offsets map back.
fn fold(c: char) -> char {
    let mut l = c.to_lowercase();
    match (l.next(), l.next()) {
        (Some(x), None) => x,
        _ => c,
    }
}

/// Case-insensitive, non-overlapping byte ranges of `query` in `text`.
pub(super) fn find_in(text: &str, query: &str, limit: usize) -> Vec<Range<usize>> {
    let q: Vec<char> = query.chars().map(fold).collect();
    let mut out = Vec::new();
    if q.is_empty() || limit == 0 {
        return out;
    }
    let chars: Vec<(usize, char)> = text.char_indices().map(|(i, c)| (i, fold(c))).collect();
    let mut i = 0;
    while i + q.len() <= chars.len() {
        if chars[i].1 == q[0] && chars[i..i + q.len()].iter().zip(&q).all(|(a, b)| a.1 == *b) {
            let end = chars.get(i + q.len()).map_or(text.len(), |c| c.0);
            out.push(chars[i].0..end);
            if out.len() >= limit {
                break;
            }
            i += q.len();
        } else {
            i += 1;
        }
    }
    out
}

#[derive(Default)]
struct Builder {
    doc: Doc,
    run: Run,
    bold: u32,
    italic: u32,
    strike: u32,
    image: u32,
    links: Vec<(usize, String)>,
    /// The next number of each open list (`None` for bullets).
    lists: Vec<Option<u64>>,
    marker: Option<Marker>,
    quote: usize,
    code_block: bool,
    html_block: bool,
    metadata: bool,
    rows: Option<Vec<Vec<usize>>>,
    row: Vec<usize>,
}

impl Builder {
    fn style(&self) -> Style {
        Style {
            bold: self.bold > 0,
            italic: self.italic > 0 || self.image > 0,
            strike: self.strike > 0,
            code: false,
            link: !self.links.is_empty(),
            muted: self.image > 0,
        }
    }

    fn text(&mut self, t: &str) {
        let s = self.style();
        self.run.push(t, s);
    }

    fn take_run(&mut self) -> usize {
        self.doc.runs.push(std::mem::take(&mut self.run));
        self.doc.runs.len() - 1
    }

    /// End the paragraph being built, if any.
    fn flush(&mut self) {
        if self.rows.is_some() {
            return;
        }
        if self.run.text.trim().is_empty() && self.marker.is_none() {
            self.run = Run::default();
            return;
        }
        while self.run.text.ends_with(['\n', ' ']) {
            self.run.text.pop();
            if let Some((r, _)) = self.run.styles.last_mut() {
                r.end = r.end.min(self.run.text.len());
            }
        }
        self.run.styles.retain(|(r, _)| r.start < r.end);
        let (indent, quote, marker) = (self.lists.len(), self.quote, self.marker.take());
        let run = self.take_run();
        self.doc.blocks.push(Block::Text { run, indent, quote, marker });
    }

    fn event(&mut self, event: Event) {
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(t) => {
                if self.metadata {
                } else if self.code_block || self.html_block {
                    self.run.push(&t, Style { muted: self.html_block, ..Default::default() });
                } else {
                    self.text(&t);
                }
            }
            Event::Code(t) | Event::InlineMath(t) | Event::DisplayMath(t) => {
                let s = Style { code: true, ..self.style() };
                self.run.push(&t, s);
            }
            Event::Html(t) => {
                if !t.trim_start().starts_with("<!--") {
                    self.run.push(&t, Style { muted: true, ..Default::default() });
                }
            }
            Event::InlineHtml(t) => {
                let tag = t.trim().to_ascii_lowercase();
                if tag.starts_with("<br") {
                    self.text("\n");
                }
            }
            Event::FootnoteReference(label) => {
                let s = Style { link: true, ..self.style() };
                self.run.push(&format!("[{label}]"), s);
            }
            Event::SoftBreak => self.text(" "),
            Event::HardBreak => self.text("\n"),
            Event::Rule => {
                self.flush();
                self.doc.blocks.push(Block::Rule);
            }
            Event::TaskListMarker(done) => self.marker = Some(Marker::Task(done)),
        }
    }

    fn start(&mut self, tag: Tag) {
        match tag {
            Tag::Paragraph => {
                if !self.run.text.is_empty() {
                    self.flush();
                }
            }
            Tag::Heading { level, .. } => {
                self.flush();
                self.run.base = Base::Heading(level as u8);
            }
            Tag::BlockQuote(_) => {
                self.flush();
                self.quote += 1;
            }
            Tag::CodeBlock(_) => {
                self.flush();
                self.code_block = true;
                self.run.base = Base::Code;
            }
            Tag::HtmlBlock => {
                self.flush();
                self.html_block = true;
                self.run.base = Base::Code;
            }
            Tag::List(start) => {
                self.flush();
                self.lists.push(start);
            }
            Tag::Item => {
                self.flush();
                let depth = self.lists.len().saturating_sub(1);
                self.marker = Some(match self.lists.last_mut() {
                    Some(Some(n)) => {
                        *n += 1;
                        Marker::Number(*n - 1)
                    }
                    _ => Marker::Bullet(depth),
                });
            }
            Tag::FootnoteDefinition(label) => {
                self.flush();
                let s = Style { muted: true, ..Default::default() };
                self.run.push(&format!("[{label}] "), s);
            }
            Tag::Table(_) => {
                self.flush();
                self.rows = Some(Vec::new());
            }
            Tag::TableHead => {
                self.row.clear();
                self.bold += 1;
            }
            Tag::TableRow => self.row.clear(),
            Tag::TableCell => self.run = Run::default(),
            Tag::Emphasis => self.italic += 1,
            Tag::Strong => self.bold += 1,
            Tag::Strikethrough => self.strike += 1,
            Tag::Link { dest_url, .. } => self.links.push((self.run.text.len(), dest_url.to_string())),
            Tag::Image { .. } => {
                self.image += 1;
                self.text("[");
            }
            Tag::MetadataBlock(_) => self.metadata = true,
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph | TagEnd::Item | TagEnd::FootnoteDefinition => self.flush(),
            TagEnd::Heading(level) => {
                let run = self.take_run();
                self.doc.blocks.push(Block::Heading { run, level: level as u8 });
            }
            TagEnd::BlockQuote(_) => {
                self.flush();
                self.quote = self.quote.saturating_sub(1);
            }
            TagEnd::CodeBlock | TagEnd::HtmlBlock => {
                while self.run.text.ends_with('\n') {
                    self.run.text.pop();
                }
                self.run.styles.iter_mut().for_each(|(r, _)| r.end = r.end.min(self.run.text.len()));
                self.run.styles.retain(|(r, _)| r.start < r.end);
                self.code_block = false;
                self.html_block = false;
                if self.run.text.trim().is_empty() {
                    self.run = Run::default();
                } else {
                    let (indent, quote) = (self.lists.len(), self.quote);
                    let run = self.take_run();
                    self.doc.blocks.push(Block::Code { run, indent, quote });
                }
            }
            TagEnd::List(_) => {
                self.flush();
                self.lists.pop();
            }
            TagEnd::TableCell => {
                let cell = self.take_run();
                self.row.push(cell);
            }
            TagEnd::TableHead => {
                self.bold = self.bold.saturating_sub(1);
                let row = std::mem::take(&mut self.row);
                self.rows.get_or_insert_default().push(row);
            }
            TagEnd::TableRow => {
                let row = std::mem::take(&mut self.row);
                self.rows.get_or_insert_default().push(row);
            }
            TagEnd::Table => {
                let rows = self.rows.take().unwrap_or_default();
                self.doc.blocks.push(Block::Table { rows });
            }
            TagEnd::Emphasis => self.italic = self.italic.saturating_sub(1),
            TagEnd::Strong => self.bold = self.bold.saturating_sub(1),
            TagEnd::Strikethrough => self.strike = self.strike.saturating_sub(1),
            TagEnd::Link => {
                if let Some((start, url)) = self.links.pop() {
                    let end = self.run.text.len();
                    if start < end {
                        self.run.links.push((start..end, url));
                    }
                }
            }
            TagEnd::Image => {
                self.text("]");
                self.image = self.image.saturating_sub(1);
            }
            TagEnd::MetadataBlock(_) => self.metadata = false,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn view_opens_at_the_top_and_search_scrolls_to_the_hit() {
        let ctx = egui::Context::default();
        theme::apply(&ctx, &theme::Appearance::default());
        let mut src = String::from("# Top\n\n");
        for i in 0..200 {
            src.push_str(&format!("Paragraph number {i} with some words.\n\n"));
        }
        src.push_str("The needle is here.\n");
        let mut view = TextView::new(&src, true, Id::unique("test-search"), true);
        let time = std::cell::Cell::new(0.0);
        let frame = |view: &mut TextView, events: Vec<egui::Event>| {
            let mut offset = 0.0;
            time.set(time.get() + 0.5);
            ctx.run_ui(egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1000.0, 700.0))),
                time: Some(time.get()),
                events,
                ..Default::default()
            }, |ui| {
                egui::CentralPanel::default().show(ui, |ui| offset = view.ui(ui, 500.0, false, false));
            }).textures_delta.clear();
            offset
        };
        for _ in 0..4 {
            assert_eq!(frame(&mut view, vec![]), 0.0, "opens at the top with the search field focused");
        }
        assert!(ctx.memory(|m| m.has_focus(Id::unique("test-search"))));
        let mut offset = frame(&mut view, vec![egui::Event::Text("NEEDLE".into())]);
        for _ in 0..4 {
            offset = frame(&mut view, vec![]);
        }
        assert_eq!(view.hits.len(), 1);
        assert!(offset > 1000.0, "scrolled to the hit at the end: {offset}");
        // the source view finds the same word
        SHOW_SOURCE.store(true, std::sync::atomic::Ordering::Relaxed);
        frame(&mut view, vec![]);
        SHOW_SOURCE.store(false, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(view.found_for, Some(("NEEDLE".to_string(), true)));
        assert_eq!(view.hits.len(), 1);
    }

    fn texts(doc: &Doc) -> Vec<&str> {
        doc.runs.iter().map(|r| r.text.as_str()).collect()
    }

    #[test]
    fn markdown_is_turned_into_blocks_without_markup() {
        let doc = Doc::markdown("# Title\n\nSome **bold** and *it* with [link](https://x.y).\n\n- one\n- two\n  1. nested\n\n> quote\n\n```rust\nfn main() {}\n```\n\n---\n\n| A | B |\n|---|---|\n| 1 | 2 |\n");
        assert_eq!(texts(&doc), ["Title", "Some bold and it with link.", "one", "two", "nested", "quote", "fn main() {}", "A", "B", "1", "2"]);
        assert!(matches!(doc.blocks[0], Block::Heading { level: 1, .. }));
        assert!(matches!(doc.blocks[2], Block::Text { indent: 1, marker: Some(Marker::Bullet(0)), .. }));
        assert!(matches!(doc.blocks[4], Block::Text { indent: 2, marker: Some(Marker::Number(1)), .. }));
        assert!(matches!(doc.blocks[5], Block::Text { quote: 1, .. }));
        assert!(matches!(doc.blocks[6], Block::Code { .. }));
        assert!(matches!(doc.blocks[7], Block::Rule));
        assert!(matches!(&doc.blocks[8], Block::Table { rows } if rows.len() == 2));
        let para = &doc.runs[1];
        assert_eq!(para.links, vec![(22..26, "https://x.y".to_string())]);
        assert!(para.styles.iter().any(|(r, s)| s.bold && &para.text[r.clone()] == "bold"));
        assert!(para.styles.iter().any(|(r, s)| s.italic && &para.text[r.clone()] == "it"));
    }

    #[test]
    fn task_lists_and_front_matter() {
        let doc = Doc::markdown("---\ntitle: x\n---\n\n- [x] done\n- [ ] todo\n");
        assert_eq!(texts(&doc), ["done", "todo"]);
        assert!(matches!(doc.blocks[0], Block::Text { marker: Some(Marker::Task(true)), .. }));
        assert!(matches!(doc.blocks[1], Block::Text { marker: Some(Marker::Task(false)), .. }));
    }

    #[test]
    fn search_ignores_case_and_keeps_byte_offsets() {
        assert_eq!(find_in("Привет, привет! ПРИВЕТ", "привет", 100), vec![0..12, 14..26, 28..40]);
        assert_eq!(find_in("aaaa", "aa", 100), vec![0..2, 2..4], "hits do not overlap");
        assert_eq!(find_in("abc", "", 100), Vec::<Range<usize>>::new());
        assert_eq!(find_in("a a a", "a", 2).len(), 2, "limit");
        let doc = Doc::markdown("# Readme\n\nread **me** please");
        let hits = doc.find("READ");
        assert_eq!(hits, vec![Hit { run: 0, range: 0..4 }, Hit { run: 1, range: 0..4 }]);
        assert_eq!(Doc::plain("# Readme").find("readme"), vec![Hit { run: 0, range: 2..8 }]);
    }

    #[test]
    fn layout_covers_text_and_marks_hits() {
        let doc = Doc::markdown("plain **bold** end");
        let job = layout(&doc.runs[0], &[(2..8, false), (11..14, true)]);
        let mut at = 0;
        for s in &job.sections {
            assert_eq!(s.byte_range.start.0, at);
            at = s.byte_range.end.0;
        }
        assert_eq!(at, doc.runs[0].text.len());
        let bg = |b: usize| job.sections.iter().find(|s| (s.byte_range.start.0..s.byte_range.end.0).contains(&b)).unwrap().format.background;
        assert_eq!(bg(11), ORANGE);
        assert_ne!(bg(0), bg(3));
    }
}
