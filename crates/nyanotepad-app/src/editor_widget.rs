use crate::theme::Palette;
use iced::advanced::clipboard::{self, Clipboard};
use iced::advanced::graphics::text::Paragraph as GraphicsParagraph;
use iced::advanced::input_method::{self, InputMethod};
use iced::advanced::layout::{self, Layout};
use iced::advanced::mouse;
use iced::advanced::renderer::{self, Quad, Renderer as _};
use iced::advanced::text::{self, Paragraph as _, Renderer as _, Span, Text};
use iced::advanced::widget::operation::Focusable;
use iced::advanced::widget::{self, Id, Tree, Widget};
use iced::advanced::Shell;
use iced::highlighter;
use iced::keyboard::{self, key};
use iced::time::{Duration, Instant};
use iced::window;
use iced::{
    Background, Border, Color, Element, Event, Font, Length, Pixels, Point, Rectangle, Size, Theme,
};
use nyanotepad_core::search::SearchMatch;
use nyanotepad_core::session::{EditorFontPreference, ThemePreference};
use nyanotepad_core::{Document, ViewportLine};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

const MAX_DISPLAY_LINE_BYTES: usize = 8192;
const MAX_HIGHLIGHT_LINE_BYTES: usize = 4096;
const MAX_CLIPBOARD_COPY_BYTES: usize = 32 * 1024 * 1024;
const VBAR_WIDTH: f32 = 13.0;
const HBAR_HEIGHT: f32 = 11.0;
const TEXT_PAD_X: f32 = 12.0;
const TEXT_PAD_TOP: f32 = 8.0;

pub fn editor_font(pref: EditorFontPreference) -> Font {
    match pref {
        EditorFontPreference::AutoMonospace => {
            #[cfg(target_os = "macos")]
            {
                Font::with_name("Menlo")
            }
            #[cfg(target_os = "windows")]
            {
                Font::with_name("Consolas")
            }
            #[cfg(not(any(target_os = "macos", target_os = "windows")))]
            {
                Font::MONOSPACE
            }
        }
        EditorFontPreference::SystemSans => Font::DEFAULT,
    }
}

pub fn is_code_syntax_ext(ext: &str) -> bool {
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "rs" | "md"
            | "markdown"
            | "json"
            | "toml"
            | "yaml"
            | "yml"
            | "py"
            | "js"
            | "ts"
            | "jsx"
            | "tsx"
            | "html"
            | "css"
            | "scss"
            | "sql"
            | "sh"
            | "bash"
            | "zsh"
            | "c"
            | "cpp"
            | "cc"
            | "h"
            | "hpp"
            | "go"
            | "java"
            | "kt"
            | "swift"
            | "xml"
            | "ini"
            | "conf"
    )
}

pub fn comment_prefix_for_ext(ext: &str) -> &'static str {
    match ext.to_ascii_lowercase().as_str() {
        "py" | "toml" | "yaml" | "yml" | "sh" | "bash" | "zsh" | "ini" | "conf" | "rb" | "pl"
        | "r" | "dockerfile" => "#",
        "sql" | "lua" | "hs" => "--",
        _ => "//",
    }
}

/// Unified scroll upper bound: short files (`total_lines <= viewport_rows`) NEVER scroll off-screen;
/// longer files keep comfortable scroll-beyond-last-line padding like VS Code / Sublime.
pub fn max_scroll_lines(total_lines: u64, viewport_rows: usize) -> f64 {
    let rows = viewport_rows.max(1) as u64;
    if total_lines <= rows {
        0.0
    } else {
        let keep_visible = ((rows as f64) * 0.35).max(3.0).min(rows as f64);
        (total_lines as f64 - keep_visible).max(0.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClickKind {
    Single,
    Double,
    Triple,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoveKind {
    Left,
    Right,
    WordLeft,
    WordRight,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    DocStart,
    DocEnd,
}

#[derive(Debug, Clone)]
pub enum EditorCommand {
    Focus,
    Click {
        byte_offset: u64,
        extend_selection: bool,
        kind: ClickKind,
    },
    Drag {
        byte_offset: u64,
    },
    GutterSelectLine {
        line_start: u64,
        line_end_full: u64,
    },
    Scroll {
        delta_lines: f64,
        delta_x_px: f32,
    },
    ScrollToLine(f64),
    ScrollToX(f32),
    ViewportMetrics {
        width: f32,
        height: f32,
        rows: usize,
        max_line_width: f32,
    },
    InsertText(String),
    InsertNewline,
    Tab {
        shift: bool,
    },
    Backspace {
        word: bool,
        to_line_start: bool,
    },
    Delete {
        word: bool,
    },
    Move {
        kind: MoveKind,
        select: bool,
    },
    SelectAll,
    Copied {
        truncated: bool,
    },
    Cut,
    Paste(String),
    Undo,
    Redo,
    DuplicateLine,
    DeleteLine,
    ToggleComment,
    MoveLines {
        up: bool,
    },
    ZoomFont(f32),
    ContextMenu {
        x: f32,
        y: f32,
        byte_offset: u64,
    },
}

/// Persistent per-tab / per-pane viewport & cursor state (completely decoupled from widget tree).
#[derive(Debug, Clone)]
pub struct EditorPaneState {
    pub scroll_y_lines: f64,
    pub scroll_x_px: f32,
    pub cursor_byte: u64,
    pub anchor_byte: Option<u64>,
    pub preferred_col: Option<usize>,
    pub viewport_rows: usize,
    pub viewport_width: f32,
    pub viewport_height: f32,
    pub max_line_width: f32,
    /// Cached cursor `(line_0based, col_0based, is_exact)` updated lazily on cursor/doc change.
    pub cached_cursor_rev: u64,
    pub cached_cursor_byte: u64,
    pub cached_cursor_line: u64,
    pub cached_cursor_col: usize,
    pub cached_cursor_exact: bool,
}

impl Default for EditorPaneState {
    fn default() -> Self {
        Self {
            scroll_y_lines: 0.0,
            scroll_x_px: 0.0,
            cursor_byte: 0,
            anchor_byte: None,
            preferred_col: None,
            viewport_rows: 36,
            viewport_width: 900.0,
            viewport_height: 700.0,
            max_line_width: 0.0,
            cached_cursor_rev: u64::MAX,
            cached_cursor_byte: u64::MAX,
            cached_cursor_line: 0,
            cached_cursor_col: 0,
            cached_cursor_exact: true,
        }
    }
}

impl EditorPaneState {
    pub fn selection_range(&self) -> Option<(u64, u64)> {
        let anchor = self.anchor_byte?;
        if anchor == self.cursor_byte {
            None
        } else {
            Some((anchor.min(self.cursor_byte), anchor.max(self.cursor_byte)))
        }
    }

    pub fn clear_selection(&mut self) {
        self.anchor_byte = None;
    }

    pub fn clamp_to_doc(&mut self, doc: &Document) {
        let start = doc.content_start_byte();
        let total = doc.total_bytes();
        self.cursor_byte = self.cursor_byte.clamp(start, total);
        if let Some(a) = self.anchor_byte {
            self.anchor_byte = Some(a.clamp(start, total));
        }
        let max_scroll = max_scroll_lines(doc.estimated_total_lines(), self.viewport_rows);
        self.scroll_y_lines = self.scroll_y_lines.clamp(0.0, max_scroll);
        self.scroll_x_px = self.scroll_x_px.max(0.0);
    }

    pub fn cursor_line_col(&mut self, doc: &Document) -> (u64, usize, bool) {
        let rev = doc.revision();
        let indexed_flag = if doc.is_indexed() { 1 } else { 0 };
        let key_rev = rev.wrapping_mul(2).wrapping_add(indexed_flag);
        if self.cached_cursor_rev == key_rev && self.cached_cursor_byte == self.cursor_byte {
            return (
                self.cached_cursor_line,
                self.cached_cursor_col,
                self.cached_cursor_exact,
            );
        }
        let (line, col, exact) = doc
            .line_and_col_at_byte(self.cursor_byte)
            .unwrap_or((0, 0, false));
        self.cached_cursor_rev = key_rev;
        self.cached_cursor_byte = self.cursor_byte;
        self.cached_cursor_line = line;
        self.cached_cursor_col = col;
        self.cached_cursor_exact = exact;
        (line, col, exact)
    }

    /// Keep caret comfortably inside the visible viewport vertically and horizontally.
    pub fn ensure_cursor_visible(&mut self, doc: &Document, font_size: f32, word_wrap: bool) {
        let (cur_line, cur_col, _) = self.cursor_line_col(doc);
        let rows = self.viewport_rows.max(4) as f64;
        let margin = (rows * 0.12).clamp(1.0, 3.0).floor();
        let line_f = cur_line as f64;

        if line_f < self.scroll_y_lines + margin {
            self.scroll_y_lines = (line_f - margin).max(0.0);
        } else if line_f >= self.scroll_y_lines + rows - margin {
            self.scroll_y_lines = (line_f - rows + margin + 1.0).max(0.0);
        }

        let max_scroll = max_scroll_lines(doc.estimated_total_lines(), self.viewport_rows);
        self.scroll_y_lines = self.scroll_y_lines.clamp(0.0, max_scroll);

        if word_wrap {
            self.scroll_x_px = 0.0;
        } else {
            // Estimate pixel X using actual line prefix so CJK wide chars scroll cleanly too
            let approx_x = if let Ok(line) = doc.read_line_at_byte(self.cursor_byte, 8192) {
                let cols: f32 = line
                    .text
                    .chars()
                    .take(cur_col)
                    .map(|c| {
                        if c == '\t' {
                            4.0
                        } else if c.is_ascii() {
                            1.0
                        } else {
                            1.85
                        }
                    })
                    .sum();
                cols * (font_size * 0.62)
            } else {
                (cur_col as f32) * (font_size * 0.62)
            };
            let view_w = self.viewport_width.max(120.0);
            let h_margin = 48.0_f32.min(view_w * 0.2);
            if approx_x < self.scroll_x_px + h_margin {
                self.scroll_x_px = (approx_x - h_margin).max(0.0);
            } else if approx_x > self.scroll_x_px + view_w - h_margin {
                self.scroll_x_px = (approx_x - view_w + h_margin).max(0.0);
            }
        }
    }

    /// Center the target 0-based line roughly in the upper third of the viewport.
    pub fn center_on_line(&mut self, doc: &Document, line_0based: u64) {
        let rows = self.viewport_rows.max(4) as f64;
        let max_scroll = max_scroll_lines(doc.estimated_total_lines(), self.viewport_rows);
        self.scroll_y_lines = (line_0based as f64 - rows * 0.28).clamp(0.0, max_scroll);
        self.scroll_x_px = 0.0;
    }
}

/// Custom unified virtual-viewport code/text editor widget for Iced 0.14.
/// Renders pixel-locked gutter + syntax-highlighted text + active line + selection +
/// search highlights + IME preedit + integrated scrollbars for files of ANY size (0 B to GB+).
pub struct VirtualCodeEditor<'a, Message> {
    id: Option<Id>,
    doc_key: &'a str,
    doc: &'a Document,
    pane: &'a EditorPaneState,
    syntax_ext: &'a str,
    palette: Palette,
    theme_pref: ThemePreference,
    font_size: f32,
    font_pref: EditorFontPreference,
    tab_width: usize,
    word_wrap: bool,
    search_matches: &'a [SearchMatch],
    active_match_idx: Option<usize>,
    is_active_pane: bool,
    show_pane_focus_bar: bool,
    on_command: Box<dyn Fn(EditorCommand) -> Message + 'a>,
}

impl<'a, Message> VirtualCodeEditor<'a, Message> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        doc_key: &'a str,
        doc: &'a Document,
        pane: &'a EditorPaneState,
        syntax_ext: &'a str,
        palette: Palette,
        theme_pref: ThemePreference,
        font_size: f32,
        font_pref: EditorFontPreference,
        tab_width: usize,
        word_wrap: bool,
        search_matches: &'a [SearchMatch],
        active_match_idx: Option<usize>,
        is_active_pane: bool,
        show_pane_focus_bar: bool,
        on_command: impl Fn(EditorCommand) -> Message + 'a,
    ) -> Self {
        Self {
            id: None,
            doc_key,
            doc,
            pane,
            syntax_ext,
            palette,
            theme_pref,
            font_size,
            font_pref,
            tab_width: tab_width.clamp(2, 8),
            word_wrap,
            search_matches,
            active_match_idx,
            is_active_pane,
            show_pane_focus_bar,
            on_command: Box::new(on_command),
        }
    }

    pub fn id(mut self, id: Id) -> Self {
        self.id = Some(id);
        self
    }

    fn line_height_px(&self) -> f32 {
        (self.font_size * 1.44).round().max(14.0)
    }

    fn gutter_width_px(&self) -> f32 {
        let total_lines = self.doc.estimated_total_lines().max(1);
        let digits = total_lines.to_string().len().max(4);
        let prefix = if self.doc.is_indexed() { 0 } else { 1 };
        let char_w = (self.font_size * 0.62).ceil();
        ((digits + prefix) as f32 * char_w + 22.0).clamp(54.0, 110.0)
    }

    fn compute_rects(&self, bounds: Rectangle, max_line_width: f32) -> EditorRects {
        let gutter_w = self.gutter_width_px();
        let need_hbar = !self.word_wrap && max_line_width > (bounds.width - gutter_w - VBAR_WIDTH - TEXT_PAD_X * 2.0).max(1.0);
        let hbar_h = if need_hbar { HBAR_HEIGHT } else { 0.0 };
        let content_h = (bounds.height - hbar_h).max(1.0);
        let text_w = (bounds.width - gutter_w - 1.0 - VBAR_WIDTH).max(1.0);

        let gutter = Rectangle::new(bounds.position(), Size::new(gutter_w, content_h));
        let divider = Rectangle::new(
            Point::new(bounds.x + gutter_w, bounds.y),
            Size::new(1.0, content_h),
        );
        let text_area = Rectangle::new(
            Point::new(bounds.x + gutter_w + 1.0, bounds.y),
            Size::new(text_w, content_h),
        );
        let vbar = Rectangle::new(
            Point::new(bounds.x + bounds.width - VBAR_WIDTH, bounds.y),
            Size::new(VBAR_WIDTH, content_h),
        );
        let hbar = Rectangle::new(
            Point::new(bounds.x + gutter_w + 1.0, bounds.y + content_h),
            Size::new(text_w, hbar_h),
        );

        // Vertical scrollbar thumb geometry
        let total_lines_u64 = self.doc.estimated_total_lines().max(1);
        let total_lines = total_lines_u64 as f64;
        let line_h = self.line_height_px();
        let visible_rows_usize = ((content_h / line_h).floor() as usize).max(1);
        let visible_rows = visible_rows_usize as f64;
        let max_scroll = max_scroll_lines(total_lines_u64, visible_rows_usize);
        let need_vbar = max_scroll > 0.0;
        let track_h = (vbar.height - 8.0).max(1.0);
        let thumb_h = if !need_vbar {
            0.0
        } else {
            ((visible_rows / total_lines) as f32 * track_h)
                .max(28.0)
                .min(track_h)
        };
        let scroll_frac = if max_scroll > 0.0 {
            (self.pane.scroll_y_lines / max_scroll).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };
        let thumb_y = vbar.y + 4.0 + scroll_frac * (track_h - thumb_h).max(0.0);
        let vthumb = Rectangle::new(
            Point::new(vbar.x + 2.5, thumb_y),
            Size::new(VBAR_WIDTH - 5.0, thumb_h),
        );

        // Horizontal scrollbar thumb geometry
        let hthumb = if need_hbar {
            let track_w = (hbar.width - 8.0).max(1.0);
            let total_w = (max_line_width + 80.0).max(text_w);
            let thumb_w = ((text_w / total_w) * track_w).max(32.0).min(track_w);
            let max_sx = (total_w - text_w).max(1.0);
            let frac = (self.pane.scroll_x_px / max_sx).clamp(0.0, 1.0);
            let thumb_x = hbar.x + 4.0 + frac * (track_w - thumb_w).max(0.0);
            Rectangle::new(
                Point::new(thumb_x, hbar.y + 2.0),
                Size::new(thumb_w, HBAR_HEIGHT - 4.0),
            )
        } else {
            Rectangle::new(Point::ORIGIN, Size::ZERO)
        };

        EditorRects {
            gutter,
            divider,
            text_area,
            vbar,
            vthumb,
            need_vbar,
            max_scroll_y: max_scroll,
            hbar,
            hthumb,
            need_hbar,
            max_scroll_x: if need_hbar {
                (max_line_width + 80.0 - text_w).max(0.0)
            } else {
                0.0
            },
        }
    }

    fn input_method<'b>(&self, state: &'b EditorWidgetState, layout: Layout<'_>) -> InputMethod<&'b str> {
        let Some(focus) = &state.focus else {
            return InputMethod::Disabled;
        };
        if !focus.is_window_focused {
            return InputMethod::Disabled;
        }
        let caret = state
            .last_caret_screen_rect
            .unwrap_or_else(|| Rectangle::new(layout.bounds().position(), Size::new(2.0, self.line_height_px())));
        InputMethod::Enabled {
            cursor: caret,
            purpose: input_method::Purpose::Normal,
            preedit: state.preedit.as_ref().map(input_method::Preedit::as_ref),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct EditorRects {
    gutter: Rectangle,
    divider: Rectangle,
    text_area: Rectangle,
    vbar: Rectangle,
    vthumb: Rectangle,
    need_vbar: bool,
    max_scroll_y: f64,
    hbar: Rectangle,
    hthumb: Rectangle,
    need_hbar: bool,
    max_scroll_x: f32,
}

#[derive(Debug, Clone)]
struct FocusState {
    updated_at: Instant,
    now: Instant,
    is_window_focused: bool,
}

impl FocusState {
    const BLINK_MS: u128 = 530;

    fn now() -> Self {
        let now = Instant::now();
        Self {
            updated_at: now,
            now,
            is_window_focused: true,
        }
    }

    fn is_caret_visible(&self) -> bool {
        self.is_window_focused
            && ((self.now - self.updated_at).as_millis() / Self::BLINK_MS).is_multiple_of(2)
    }
}

struct CachedLine {
    line: ViewportLine,
    paragraph: GraphicsParagraph,
    /// Relative top Y from `text_area.y + TEXT_PAD_TOP` (before scroll fraction adjustment).
    base_y: f32,
    height: f32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CacheKey {
    doc_key_hash: u64,
    doc_rev: u64,
    doc_indexed: bool,
    top_line_floor: u64,
    visible_rows: usize,
    wrap_width_bits: u32,
    font_size_bits: u32,
    line_h_bits: u32,
    word_wrap: bool,
    syntax_ext: String,
    theme_pref: ThemePreference,
    font_pref: EditorFontPreference,
}

pub struct EditorWidgetState {
    focus: Option<FocusState>,
    preedit: Option<input_method::Preedit>,
    last_click: Option<mouse::Click>,
    modifiers: keyboard::Modifiers,
    dragging_text: bool,
    dragging_vbar: bool,
    vbar_grab_offset: f32,
    dragging_hbar: bool,
    hbar_grab_offset: f32,
    cache_key: Option<CacheKey>,
    cached_lines: Vec<CachedLine>,
    cached_max_line_width: f32,
    last_reported_size: (u32, u32, usize, u32),
    last_caret_screen_rect: Option<Rectangle>,
}

impl Default for EditorWidgetState {
    fn default() -> Self {
        Self {
            focus: None,
            preedit: None,
            last_click: None,
            modifiers: keyboard::Modifiers::empty(),
            dragging_text: false,
            dragging_vbar: false,
            vbar_grab_offset: 0.0,
            dragging_hbar: false,
            hbar_grab_offset: 0.0,
            cache_key: None,
            cached_lines: Vec::new(),
            cached_max_line_width: 0.0,
            last_reported_size: (0, 0, 0, 0),
            last_caret_screen_rect: None,
        }
    }
}

impl Focusable for EditorWidgetState {
    fn is_focused(&self) -> bool {
        self.focus.is_some()
    }

    fn focus(&mut self) {
        self.focus = Some(FocusState::now());
    }

    fn unfocus(&mut self) {
        self.focus = None;
        self.preedit = None;
    }
}

impl EditorWidgetState {
    fn ensure_cache(&mut self, widget: &VirtualCodeEditor<'_, impl Sized>, text_area_width: f32, text_area_height: f32) {
        let line_h = widget.line_height_px();
        let visible_rows = ((text_area_height / line_h).ceil() as usize).max(4);
        let top_line_floor = widget.pane.scroll_y_lines.floor().max(0.0) as u64;
        let wrap_width = if widget.word_wrap {
            (text_area_width - TEXT_PAD_X * 2.0).max(80.0)
        } else {
            f32::INFINITY
        };

        let mut hasher = DefaultHasher::new();
        widget.doc_key.hash(&mut hasher);
        let key = CacheKey {
            doc_key_hash: hasher.finish(),
            doc_rev: widget.doc.revision(),
            doc_indexed: widget.doc.is_indexed(),
            top_line_floor,
            visible_rows,
            wrap_width_bits: wrap_width.to_bits(),
            font_size_bits: widget.font_size.to_bits(),
            line_h_bits: line_h.to_bits(),
            word_wrap: widget.word_wrap,
            syntax_ext: widget.syntax_ext.to_ascii_lowercase(),
            theme_pref: widget.theme_pref,
            font_pref: widget.font_pref,
        };

        if self.cache_key.as_ref() == Some(&key) {
            return;
        }

        let lines = widget
            .doc
            .read_viewport_from_line(top_line_floor, visible_rows + 4, MAX_DISPLAY_LINE_BYTES)
            .unwrap_or_default();

        let font = editor_font(widget.font_pref);
        let wrapping = if widget.word_wrap {
            text::Wrapping::WordOrGlyph
        } else {
            text::Wrapping::None
        };
        let use_hl = is_code_syntax_ext(widget.syntax_ext);

        let mut hl_stream = if use_hl {
            let hl_theme = match widget.theme_pref {
                ThemePreference::Dark => highlighter::Theme::Base16Ocean,
                ThemePreference::OneDark => highlighter::Theme::Base16Eighties,
                ThemePreference::Light | ThemePreference::WarmPaper => {
                    highlighter::Theme::InspiredGitHub
                }
            };
            let mut stream = highlighter::Stream::new(&highlighter::Settings {
                theme: hl_theme,
                token: widget.syntax_ext.to_string(),
            });
            // Warm up up to 80 preceding lines so multi-line comments/strings highlight accurately
            if top_line_floor > 0 {
                let warm_start = top_line_floor.saturating_sub(80);
                let warm_count = (top_line_floor - warm_start) as usize;
                if let Ok(warm_lines) = widget
                    .doc
                    .read_viewport_from_line(warm_start, warm_count, 2048)
                {
                    for wl in &warm_lines {
                        let _ = stream.highlight_line(&wl.text).count();
                        stream.commit();
                    }
                }
            }
            Some(stream)
        } else {
            None
        };

        let mut cached = Vec::with_capacity(lines.len());
        let mut cur_y = 0.0f32;
        let mut max_w = 0.0f32;

        for line in lines {
            let paragraph = if let Some(stream) = hl_stream.as_mut()
                && line.text.len() <= MAX_HIGHLIGHT_LINE_BYTES
                && !line.text.is_empty()
            {
                let mut spans: Vec<Span<'_, (), Font>> = Vec::new();
                let mut covered = 0usize;
                let text_len = line.text.len();

                for (range, hl) in stream.highlight_line(&line.text) {
                    let s = range.start.min(text_len);
                    let e = range.end.min(text_len);
                    if s > covered && line.text.is_char_boundary(covered) && line.text.is_char_boundary(s) {
                        spans.push(Span::new(&line.text[covered..s]));
                    }
                    if e > s && line.text.is_char_boundary(s) && line.text.is_char_boundary(e) {
                        let mut sp = Span::new(&line.text[s..e]);
                        if let Some(c) = hl.color() {
                            sp = sp.color(c);
                        }
                        if let Some(hf) = hl.font() {
                            sp = sp.font(Font {
                                family: font.family,
                                weight: hf.weight,
                                style: hf.style,
                                stretch: font.stretch,
                            });
                        }
                        spans.push(sp);
                        covered = e;
                    }
                }
                stream.commit();

                if covered < text_len && line.text.is_char_boundary(covered) {
                    spans.push(Span::new(&line.text[covered..]));
                }
                if spans.is_empty() {
                    spans.push(Span::new(line.text.as_str()));
                }

                GraphicsParagraph::with_spans(Text {
                    content: spans.as_slice(),
                    bounds: Size::new(wrap_width, f32::INFINITY),
                    size: Pixels(widget.font_size),
                    line_height: text::LineHeight::Absolute(Pixels(line_h)),
                    font,
                    align_x: text::Alignment::Left,
                    align_y: iced::alignment::Vertical::Top,
                    shaping: text::Shaping::Advanced,
                    wrapping,
                })
            } else {
                if let Some(stream) = hl_stream.as_mut() {
                    let _ = stream.highlight_line("").count();
                    stream.commit();
                }
                GraphicsParagraph::with_text(Text {
                    content: line.text.as_str(),
                    bounds: Size::new(wrap_width, f32::INFINITY),
                    size: Pixels(widget.font_size),
                    line_height: text::LineHeight::Absolute(Pixels(line_h)),
                    font,
                    align_x: text::Alignment::Left,
                    align_y: iced::alignment::Vertical::Top,
                    shaping: text::Shaping::Advanced,
                    wrapping,
                })
            };

            let min_bounds = paragraph.min_bounds();
            let visual_rows = ((min_bounds.height / line_h).round() as usize).max(1);
            let h = visual_rows as f32 * line_h;
            max_w = max_w.max(min_bounds.width);

            cached.push(CachedLine {
                line,
                paragraph,
                base_y: cur_y,
                height: h,
            });
            cur_y += h;
        }

        self.cached_lines = cached;
        self.cached_max_line_width = max_w;
        self.cache_key = Some(key);
    }

    /// Hit-test a window-space mouse position into an exact document byte offset.
    fn hit_test_byte(
        &self,
        pos: Point,
        text_area: Rectangle,
        scroll_frac: f32,
        scroll_x_px: f32,
        line_h: f32,
    ) -> Option<u64> {
        if self.cached_lines.is_empty() {
            return Some(0);
        }
        let local_y = pos.y - (text_area.y + TEXT_PAD_TOP) + scroll_frac * line_h;
        let local_x = (pos.x - (text_area.x + TEXT_PAD_X) + scroll_x_px).max(0.0);

        let target = if local_y <= 0.0 {
            self.cached_lines.first()?
        } else if let Some(last) = self.cached_lines.last()
            && local_y >= last.base_y + last.height
        {
            return Some(last.line.byte_end_content);
        } else {
            self.cached_lines
                .iter()
                .find(|cl| local_y >= cl.base_y && local_y < cl.base_y + cl.height)
                .or_else(|| self.cached_lines.last())?
        };

        if target.line.text.is_empty() || local_x <= 1.0 {
            return Some(target.line.byte_start);
        }

        let rel_y = (local_y - target.base_y).clamp(0.0, (target.height - 1.0).max(0.0));
        if let Some(hit) = target.paragraph.hit_test(Point::new(local_x, rel_y)) {
            let disp_byte = hit.cursor().min(target.line.text.len());
            // Ensure valid UTF-8 boundary
            let mut safe_byte = disp_byte;
            while safe_byte > 0 && !target.line.text.is_char_boundary(safe_byte) {
                safe_byte -= 1;
            }
            return Some(target.line.byte_offset_for_display_byte(safe_byte));
        }

        // Clicked past the end of the line
        Some(target.line.byte_end_content)
    }

    fn hit_test_gutter_line(
        &self,
        pos: Point,
        gutter: Rectangle,
        scroll_frac: f32,
        line_h: f32,
    ) -> Option<(u64, u64)> {
        let local_y = pos.y - (gutter.y + TEXT_PAD_TOP) + scroll_frac * line_h;
        let target = self
            .cached_lines
            .iter()
            .find(|cl| local_y >= cl.base_y && local_y < cl.base_y + cl.height)?;
        Some((target.line.byte_start, target.line.byte_end_full))
    }
}

/// Compute exact pixel `(x, y)` inside a shaped `GraphicsParagraph` for a UTF-8 display byte offset.
fn caret_point_in_paragraph(para: &GraphicsParagraph, disp_byte: usize, line_h: f32) -> Point {
    let buffer = para.buffer();
    let mut last_run_y = 0.0f32;
    let mut last_run_w = 0.0f32;
    let mut had_run = false;

    for run in buffer.layout_runs() {
        had_run = true;
        last_run_y = run.line_top;
        last_run_w = run.line_w;

        let run_start = run.glyphs.first().map(|g| g.start).unwrap_or(0);
        let run_end = run.glyphs.last().map(|g| g.end).unwrap_or(0);

        if disp_byte <= run_start {
            return Point::new(0.0, run.line_top);
        }
        if disp_byte < run_end {
            for g in run.glyphs {
                if disp_byte <= g.start {
                    return Point::new(g.x, run.line_top);
                }
                if disp_byte < g.end {
                    let span = (g.end - g.start).max(1) as f32;
                    let frac = (disp_byte - g.start) as f32 / span;
                    return Point::new(g.x + g.w * frac, run.line_top);
                }
            }
            return Point::new(run.line_w, run.line_top);
        }
        if disp_byte == run_end {
            return Point::new(run.line_w, run.line_top);
        }
    }

    if had_run {
        Point::new(last_run_w, last_run_y)
    } else {
        let _ = line_h;
        Point::ORIGIN
    }
}

/// Compute exact highlight rectangles (handles single OR wrapped multi-row lines!) for `[start_b..end_b)`.
pub(crate) fn highlight_rects_in_paragraph(
    para: &GraphicsParagraph,
    start_b: usize,
    end_b: usize,
    line_h: f32,
) -> Vec<Rectangle> {
    if end_b <= start_b {
        return Vec::new();
    }
    let buffer = para.buffer();
    let mut rects = Vec::new();

    for run in buffer.layout_runs() {
        if run.glyphs.is_empty() {
            continue;
        }
        let run_start = run.glyphs.first().map(|g| g.start).unwrap_or(0);
        let run_end = run.glyphs.last().map(|g| g.end).unwrap_or(0);
        if end_b <= run_start || start_b >= run_end {
            continue;
        }

        let mut x0 = f32::INFINITY;
        let mut x1 = 0.0f32;
        for g in run.glyphs {
            if g.end <= start_b || g.start >= end_b {
                continue;
            }
            let span = (g.end - g.start).max(1) as f32;
            let gx0 = if start_b > g.start {
                g.x + g.w * ((start_b - g.start) as f32 / span)
            } else {
                g.x
            };
            let gx1 = if end_b < g.end {
                g.x + g.w * ((end_b - g.start) as f32 / span)
            } else {
                g.x + g.w
            };
            x0 = x0.min(gx0);
            x1 = x1.max(gx1);
        }
        if x1 > x0 {
            rects.push(Rectangle::new(
                Point::new(x0, run.line_top),
                Size::new(x1 - x0, run.line_height.max(line_h)),
            ));
        }
    }
    rects
}

impl<Message> Widget<Message, Theme, iced::Renderer> for VirtualCodeEditor<'_, Message> {
    fn tag(&self) -> widget::tree::Tag {
        widget::tree::Tag::of::<EditorWidgetState>()
    }

    fn state(&self) -> widget::tree::State {
        widget::tree::State::new(EditorWidgetState::default())
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        _renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let size = limits.resolve(Length::Fill, Length::Fill, Size::ZERO);
        let state = tree.state.downcast_mut::<EditorWidgetState>();
        let gutter_w = self.gutter_width_px();
        let text_w = (size.width - gutter_w - 1.0 - VBAR_WIDTH).max(80.0);
        let text_h = (size.height - HBAR_HEIGHT).max(40.0);
        state.ensure_cache(self, text_w, text_h);
        layout::Node::new(size)
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        _renderer: &iced::Renderer,
        operation: &mut dyn widget::Operation,
    ) {
        let state = tree.state.downcast_mut::<EditorWidgetState>();
        operation.focusable(self.id.as_ref(), layout.bounds(), state);
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _viewport: &Rectangle,
    ) {
        let state = tree.state.downcast_mut::<EditorWidgetState>();
        let bounds = layout.bounds();
        let line_h = self.line_height_px();
        let rects = self.compute_rects(bounds, state.cached_max_line_width);
        let scroll_frac = (self.pane.scroll_y_lines - self.pane.scroll_y_lines.floor()) as f32;

        // Report viewport metrics back to state whenever dimensions change
        let visible_rows = ((rects.text_area.height / line_h).floor() as usize).max(1);
        let metrics_sig = (
            rects.text_area.width.round() as u32,
            rects.text_area.height.round() as u32,
            visible_rows,
            state.cached_max_line_width.round() as u32,
        );
        if state.last_reported_size != metrics_sig {
            state.last_reported_size = metrics_sig;
            shell.publish((self.on_command)(EditorCommand::ViewportMetrics {
                width: (rects.text_area.width - TEXT_PAD_X * 2.0).max(80.0),
                height: rects.text_area.height,
                rows: visible_rows,
                max_line_width: state.cached_max_line_width,
            }));
        }

        // Keep `last_caret_screen_rect` synced for accurate IME candidate positioning
        let cursor_byte = self.pane.cursor_byte;
        state.last_caret_screen_rect = state.cached_lines.iter().find_map(|cl| {
            let is_cursor_line = cursor_byte >= cl.line.byte_start
                && (cursor_byte <= cl.line.byte_end_content
                    || (cl.line.byte_start == cl.line.byte_end_full
                        && cursor_byte == cl.line.byte_start));
            if !is_cursor_line {
                return None;
            }
            let draw_y = rects.text_area.y + TEXT_PAD_TOP + cl.base_y - scroll_frac * line_h;
            let disp_b = cl.line.display_byte_for_doc_byte(cursor_byte);
            let pt = caret_point_in_paragraph(&cl.paragraph, disp_b, line_h);
            Some(Rectangle::new(
                Point::new(
                    rects.text_area.x + TEXT_PAD_X - self.pane.scroll_x_px + pt.x,
                    draw_y + pt.y,
                ),
                Size::new(2.0, line_h),
            ))
        });

        match event {
            Event::Keyboard(keyboard::Event::ModifiersChanged(m)) => {
                state.modifiers = *m;
            }
            Event::Window(window::Event::Unfocused) => {
                if let Some(f) = &mut state.focus {
                    f.is_window_focused = false;
                }
            }
            Event::Window(window::Event::Focused) => {
                if let Some(f) = &mut state.focus {
                    f.is_window_focused = true;
                    f.updated_at = Instant::now();
                    shell.request_redraw();
                }
            }
            Event::Window(window::Event::RedrawRequested(now)) => {
                if let Some(f) = &mut state.focus
                    && f.is_window_focused
                {
                    f.now = *now;
                    let ms_left = FocusState::BLINK_MS
                        - (f.now - f.updated_at).as_millis() % FocusState::BLINK_MS;
                    shell.request_redraw_at(f.now + Duration::from_millis(ms_left as u64));
                }
                shell.request_input_method(&self.input_method(state, layout));
            }
            Event::Mouse(mouse_ev) => match mouse_ev {
                mouse::Event::ButtonPressed(mouse::Button::Left) => {
                    let Some(pos) = cursor.position() else {
                        return;
                    };
                    if !bounds.contains(pos) {
                        if state.focus.is_some() {
                            state.focus = None;
                            state.preedit = None;
                        }
                        return;
                    }

                    state.focus = Some(FocusState::now());
                    shell.publish((self.on_command)(EditorCommand::Focus));

                    // Vertical scrollbar click / thumb drag
                    if rects.need_vbar && rects.vbar.contains(pos) {
                        if rects.vthumb.contains(pos) {
                            state.dragging_vbar = true;
                            state.vbar_grab_offset = pos.y - rects.vthumb.y;
                        } else {
                            let track_h = (rects.vbar.height - 8.0 - rects.vthumb.height).max(1.0);
                            let frac = ((pos.y - rects.vbar.y - 4.0 - rects.vthumb.height * 0.5) / track_h)
                                .clamp(0.0, 1.0) as f64;
                            shell.publish((self.on_command)(EditorCommand::ScrollToLine(
                                frac * rects.max_scroll_y,
                            )));
                            state.dragging_vbar = true;
                            state.vbar_grab_offset = rects.vthumb.height * 0.5;
                        }
                        shell.capture_event();
                        return;
                    }

                    // Horizontal scrollbar click / thumb drag
                    if rects.need_hbar && rects.hbar.contains(pos) {
                        if rects.hthumb.contains(pos) {
                            state.dragging_hbar = true;
                            state.hbar_grab_offset = pos.x - rects.hthumb.x;
                        } else {
                            let track_w = (rects.hbar.width - 8.0 - rects.hthumb.width).max(1.0);
                            let frac = ((pos.x - rects.hbar.x - 4.0 - rects.hthumb.width * 0.5) / track_w)
                                .clamp(0.0, 1.0);
                            shell.publish((self.on_command)(EditorCommand::ScrollToX(
                                frac * rects.max_scroll_x,
                            )));
                            state.dragging_hbar = true;
                            state.hbar_grab_offset = rects.hthumb.width * 0.5;
                        }
                        shell.capture_event();
                        return;
                    }

                    // Gutter click -> select whole line
                    if rects.gutter.contains(pos) {
                        if let Some((ls, le)) =
                            state.hit_test_gutter_line(pos, rects.gutter, scroll_frac, line_h)
                        {
                            shell.publish((self.on_command)(EditorCommand::GutterSelectLine {
                                line_start: ls,
                                line_end_full: le,
                            }));
                        }
                        shell.capture_event();
                        return;
                    }

                    // Text canvas click
                    if rects.text_area.contains(pos) {
                        let click = mouse::Click::new(pos, mouse::Button::Left, state.last_click);
                        state.last_click = Some(click);
                        let kind = match click.kind() {
                            mouse::click::Kind::Single => ClickKind::Single,
                            mouse::click::Kind::Double => ClickKind::Double,
                            mouse::click::Kind::Triple => ClickKind::Triple,
                        };
                        if let Some(byte_offset) = state.hit_test_byte(
                            pos,
                            rects.text_area,
                            scroll_frac,
                            self.pane.scroll_x_px,
                            line_h,
                        ) {
                            state.dragging_text = kind == ClickKind::Single;
                            shell.publish((self.on_command)(EditorCommand::Click {
                                byte_offset,
                                extend_selection: state.modifiers.shift(),
                                kind,
                            }));
                        }
                        shell.capture_event();
                    }
                }
                mouse::Event::ButtonPressed(mouse::Button::Right) => {
                    let Some(pos) = cursor.position() else {
                        return;
                    };
                    if rects.text_area.contains(pos) || rects.gutter.contains(pos) {
                        state.focus = Some(FocusState::now());
                        shell.publish((self.on_command)(EditorCommand::Focus));
                        let byte_offset = state
                            .hit_test_byte(
                                pos,
                                rects.text_area,
                                scroll_frac,
                                self.pane.scroll_x_px,
                                line_h,
                            )
                            .unwrap_or(self.pane.cursor_byte);
                        shell.publish((self.on_command)(EditorCommand::ContextMenu {
                            x: pos.x,
                            y: pos.y,
                            byte_offset,
                        }));
                        shell.capture_event();
                    }
                }
                mouse::Event::ButtonReleased(mouse::Button::Left) => {
                    state.dragging_text = false;
                    state.dragging_vbar = false;
                    state.dragging_hbar = false;
                }
                mouse::Event::CursorMoved { .. } => {
                    let Some(pos) = cursor.position() else {
                        return;
                    };
                    if state.dragging_vbar && rects.need_vbar {
                        let track_h = (rects.vbar.height - 8.0 - rects.vthumb.height).max(1.0);
                        let frac = ((pos.y - rects.vbar.y - 4.0 - state.vbar_grab_offset) / track_h)
                            .clamp(0.0, 1.0) as f64;
                        shell.publish((self.on_command)(EditorCommand::ScrollToLine(
                            frac * rects.max_scroll_y,
                        )));
                        shell.capture_event();
                    } else if state.dragging_hbar && rects.need_hbar {
                        let track_w = (rects.hbar.width - 8.0 - rects.hthumb.width).max(1.0);
                        let frac = ((pos.x - rects.hbar.x - 4.0 - state.hbar_grab_offset) / track_w)
                            .clamp(0.0, 1.0);
                        shell.publish((self.on_command)(EditorCommand::ScrollToX(
                            frac * rects.max_scroll_x,
                        )));
                        shell.capture_event();
                    } else if state.dragging_text {
                        if let Some(byte_offset) = state.hit_test_byte(
                            pos,
                            rects.text_area,
                            scroll_frac,
                            self.pane.scroll_x_px,
                            line_h,
                        ) {
                            shell.publish((self.on_command)(EditorCommand::Drag { byte_offset }));
                        }
                        if pos.y < rects.text_area.y {
                            shell.publish((self.on_command)(EditorCommand::Scroll {
                                delta_lines: -2.0,
                                delta_x_px: 0.0,
                            }));
                        } else if pos.y > rects.text_area.y + rects.text_area.height {
                            shell.publish((self.on_command)(EditorCommand::Scroll {
                                delta_lines: 2.0,
                                delta_x_px: 0.0,
                            }));
                        }
                        shell.capture_event();
                    }
                }
                mouse::Event::WheelScrolled { delta } => {
                    if cursor.is_over(bounds) {
                        // Cmd/Ctrl + Wheel -> Zoom font size in/out
                        if state.modifiers.command() {
                            let dy = match delta {
                                mouse::ScrollDelta::Lines { y, .. } => *y,
                                mouse::ScrollDelta::Pixels { y, .. } => *y,
                            };
                            if dy.abs() > 0.01 {
                                shell.publish((self.on_command)(EditorCommand::ZoomFont(
                                    if dy > 0.0 { 1.0 } else { -1.0 },
                                )));
                            }
                            shell.capture_event();
                            return;
                        }
                        let (mut delta_lines, mut delta_x_px) = match delta {
                            mouse::ScrollDelta::Lines { x, y } => (-*y as f64 * 3.0, -*x * 48.0),
                            mouse::ScrollDelta::Pixels { x, y } => {
                                (-*y as f64 / line_h as f64, -*x)
                            }
                        };
                        // Shift + Vertical Wheel -> Horizontal scroll on standard mice!
                        if state.modifiers.shift() && delta_x_px.abs() < 0.01 && delta_lines.abs() > 0.0 {
                            delta_x_px = (delta_lines as f32) * line_h * 1.8;
                            delta_lines = 0.0;
                        }
                        if !rects.need_vbar {
                            delta_lines = 0.0;
                        }
                        if delta_lines.abs() > 0.0 || delta_x_px.abs() > 0.0 {
                            shell.publish((self.on_command)(EditorCommand::Scroll {
                                delta_lines,
                                delta_x_px,
                            }));
                        }
                        shell.capture_event();
                    }
                }
                _ => {}
            },
            Event::InputMethod(ime_ev) => match ime_ev {
                input_method::Event::Opened => {
                    if state.focus.is_some() {
                        state.preedit = Some(input_method::Preedit::new());
                        shell.request_redraw();
                    }
                }
                input_method::Event::Closed => {
                    state.preedit = None;
                    shell.request_redraw();
                }
                input_method::Event::Preedit(content, selection) if state.focus.is_some() => {
                    state.preedit = Some(input_method::Preedit {
                        content: content.clone(),
                        selection: selection.clone(),
                        text_size: Some(Pixels(self.font_size)),
                    });
                    shell.request_redraw();
                }
                input_method::Event::Commit(committed) if state.focus.is_some() => {
                    state.preedit = None;
                    if !committed.is_empty() {
                        if let Some(f) = &mut state.focus {
                            f.updated_at = Instant::now();
                        }
                        shell.publish((self.on_command)(EditorCommand::InsertText(
                            committed.clone(),
                        )));
                    }
                }
                _ => {}
            },
            Event::Keyboard(keyboard::Event::KeyPressed {
                key,
                physical_key,
                modifiers,
                text,
                ..
            }) => {
                if state.focus.is_none() {
                    return;
                }
                let cmd = modifiers.command();
                let shift = modifiers.shift();
                let alt = modifiers.alt();
                let ctrl = modifiers.control();

                // Command / Ctrl editing shortcuts handled directly inside editor
                if cmd {
                    if let Some(ch) = key.to_latin(*physical_key) {
                        match ch {
                            'c' if !shift => {
                                if let Some((lo, hi)) = self.pane.selection_range() {
                                    if let Ok((copied, truncated)) = self
                                        .doc
                                        .read_selection_capped(lo, hi, MAX_CLIPBOARD_COPY_BYTES)
                                    {
                                        clipboard.write(clipboard::Kind::Standard, copied);
                                        shell.publish((self.on_command)(EditorCommand::Copied {
                                            truncated,
                                        }));
                                    }
                                }
                                shell.capture_event();
                                return;
                            }
                            'x' if !shift => {
                                if let Some((lo, hi)) = self.pane.selection_range()
                                    && let Ok((copied, _)) = self
                                        .doc
                                        .read_selection_capped(lo, hi, MAX_CLIPBOARD_COPY_BYTES)
                                {
                                    clipboard.write(clipboard::Kind::Standard, copied);
                                    shell.publish((self.on_command)(EditorCommand::Cut));
                                }
                                shell.capture_event();
                                return;
                            }
                            'v' if !shift && !alt => {
                                if let Some(pasted) = clipboard.read(clipboard::Kind::Standard) {
                                    shell.publish((self.on_command)(EditorCommand::Paste(pasted)));
                                }
                                shell.capture_event();
                                return;
                            }
                            'a' if !shift => {
                                shell.publish((self.on_command)(EditorCommand::SelectAll));
                                shell.capture_event();
                                return;
                            }
                            'z' => {
                                if shift {
                                    shell.publish((self.on_command)(EditorCommand::Redo));
                                } else {
                                    shell.publish((self.on_command)(EditorCommand::Undo));
                                }
                                shell.capture_event();
                                return;
                            }
                            'y' if !shift => {
                                shell.publish((self.on_command)(EditorCommand::Redo));
                                shell.capture_event();
                                return;
                            }
                            'd' if shift => {
                                shell.publish((self.on_command)(EditorCommand::DuplicateLine));
                                shell.capture_event();
                                return;
                            }
                            'k' if shift => {
                                shell.publish((self.on_command)(EditorCommand::DeleteLine));
                                shell.capture_event();
                                return;
                            }
                            '/' if !shift => {
                                shell.publish((self.on_command)(EditorCommand::ToggleComment));
                                shell.capture_event();
                                return;
                            }
                            _ => {}
                        }
                    } else if matches!(key.as_ref(), keyboard::Key::Character("/")) && !shift {
                        shell.publish((self.on_command)(EditorCommand::ToggleComment));
                        shell.capture_event();
                        return;
                    }
                }

                // Named keys
                let mut handled = true;
                match key.as_ref() {
                    keyboard::Key::Named(key::Named::Enter) if !cmd && !ctrl => {
                        shell.publish((self.on_command)(EditorCommand::InsertNewline));
                    }
                    keyboard::Key::Named(key::Named::Tab) if !cmd && !ctrl => {
                        shell.publish((self.on_command)(EditorCommand::Tab { shift }));
                    }
                    keyboard::Key::Named(key::Named::Backspace) => {
                        let word = if cfg!(target_os = "macos") { alt } else { ctrl };
                        let to_line_start = cfg!(target_os = "macos") && cmd;
                        shell.publish((self.on_command)(EditorCommand::Backspace {
                            word,
                            to_line_start,
                        }));
                    }
                    keyboard::Key::Named(key::Named::Delete) => {
                        let word = if cfg!(target_os = "macos") { alt } else { ctrl };
                        shell.publish((self.on_command)(EditorCommand::Delete { word }));
                    }
                    keyboard::Key::Named(key::Named::ArrowLeft) => {
                        let kind = if cfg!(target_os = "macos") && cmd {
                            MoveKind::Home
                        } else if (cfg!(target_os = "macos") && alt)
                            || (!cfg!(target_os = "macos") && ctrl)
                        {
                            MoveKind::WordLeft
                        } else {
                            MoveKind::Left
                        };
                        shell.publish((self.on_command)(EditorCommand::Move {
                            kind,
                            select: shift,
                        }));
                    }
                    keyboard::Key::Named(key::Named::ArrowRight) => {
                        let kind = if cfg!(target_os = "macos") && cmd {
                            MoveKind::End
                        } else if (cfg!(target_os = "macos") && alt)
                            || (!cfg!(target_os = "macos") && ctrl)
                        {
                            MoveKind::WordRight
                        } else {
                            MoveKind::Right
                        };
                        shell.publish((self.on_command)(EditorCommand::Move {
                            kind,
                            select: shift,
                        }));
                    }
                    keyboard::Key::Named(key::Named::ArrowUp) => {
                        if alt && !cmd && !ctrl {
                            shell.publish((self.on_command)(EditorCommand::MoveLines { up: true }));
                        } else {
                            let kind = if cfg!(target_os = "macos") && cmd {
                                MoveKind::DocStart
                            } else {
                                MoveKind::Up
                            };
                            shell.publish((self.on_command)(EditorCommand::Move {
                                kind,
                                select: shift,
                            }));
                        }
                    }
                    keyboard::Key::Named(key::Named::ArrowDown) => {
                        if alt && !cmd && !ctrl {
                            shell.publish((self.on_command)(EditorCommand::MoveLines { up: false }));
                        } else {
                            let kind = if cfg!(target_os = "macos") && cmd {
                                MoveKind::DocEnd
                            } else {
                                MoveKind::Down
                            };
                            shell.publish((self.on_command)(EditorCommand::Move {
                                kind,
                                select: shift,
                            }));
                        }
                    }
                    keyboard::Key::Named(key::Named::Home) => {
                        let kind = if cmd || ctrl {
                            MoveKind::DocStart
                        } else {
                            MoveKind::Home
                        };
                        shell.publish((self.on_command)(EditorCommand::Move {
                            kind,
                            select: shift,
                        }));
                    }
                    keyboard::Key::Named(key::Named::End) => {
                        let kind = if cmd || ctrl {
                            MoveKind::DocEnd
                        } else {
                            MoveKind::End
                        };
                        shell.publish((self.on_command)(EditorCommand::Move {
                            kind,
                            select: shift,
                        }));
                    }
                    keyboard::Key::Named(key::Named::PageUp) => {
                        shell.publish((self.on_command)(EditorCommand::Move {
                            kind: MoveKind::PageUp,
                            select: shift,
                        }));
                    }
                    keyboard::Key::Named(key::Named::PageDown) => {
                        shell.publish((self.on_command)(EditorCommand::Move {
                            kind: MoveKind::PageDown,
                            select: shift,
                        }));
                    }
                    _ => {
                        if !cmd && !ctrl && let Some(t) = text {
                            let printable: String =
                                t.chars().filter(|c| !c.is_control()).collect();
                            if !printable.is_empty() {
                                shell.publish((self.on_command)(EditorCommand::InsertText(
                                    printable,
                                )));
                            } else {
                                handled = false;
                            }
                        } else {
                            handled = false;
                        }
                    }
                }

                if handled {
                    if let Some(f) = &mut state.focus {
                        f.updated_at = Instant::now();
                    }
                    shell.capture_event();
                }
            }
            _ => {}
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _viewport: &Rectangle,
        _renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        let state = tree.state.downcast_ref::<EditorWidgetState>();
        if state.dragging_vbar || state.dragging_hbar {
            return mouse::Interaction::Grabbing;
        }
        let Some(pos) = cursor.position() else {
            return mouse::Interaction::default();
        };
        let bounds = layout.bounds();
        if !bounds.contains(pos) {
            return mouse::Interaction::default();
        }
        let rects = self.compute_rects(bounds, state.cached_max_line_width);
        if rects.text_area.contains(pos) {
            mouse::Interaction::Text
        } else if rects.gutter.contains(pos) {
            mouse::Interaction::Pointer
        } else {
            mouse::Interaction::default()
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        _theme: &Theme,
        _style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _viewport: &Rectangle,
    ) {
        let state = tree.state.downcast_ref::<EditorWidgetState>();
        let bounds = layout.bounds();
        let p = self.palette;
        let line_h = self.line_height_px();
        let rects = self.compute_rects(bounds, state.cached_max_line_width);
        let scroll_frac = (self.pane.scroll_y_lines - self.pane.scroll_y_lines.floor()) as f32;
        let font = editor_font(self.font_pref);

        // 1. Background surfaces (editor, gutter, 1px hairline divider, scrollbar rails)
        renderer.fill_quad(
            Quad {
                bounds,
                ..Quad::default()
            },
            Background::Color(p.editor_bg),
        );
        renderer.fill_quad(
            Quad {
                bounds: rects.gutter,
                ..Quad::default()
            },
            Background::Color(p.gutter_bg),
        );
        renderer.fill_quad(
            Quad {
                bounds: rects.divider,
                ..Quad::default()
            },
            Background::Color(p.border),
        );

        let selection = self.pane.selection_range();
        let cursor_byte = self.pane.cursor_byte;

        // Smart Occurrence Highlighting (Notepad++ / VS Code style) when selecting a single-line token
        let smart_token: Option<String> = if self.search_matches.is_empty() {
            selected_token_for_smart_highlight(&state.cached_lines, selection)
        } else {
            None
        };

        // Matching Bracket Pair Highlighting (`()`, `[]`, `{}`) around cursor within visible lines
        let bracket_pair = if self.is_active_pane {
            find_matching_bracket_in_visible(&state.cached_lines, cursor_byte)
        } else {
            None
        };

        // Pre-filter search matches that could overlap the visible byte span (binary search!)
        let vis_byte_start = state
            .cached_lines
            .first()
            .map(|c| c.line.byte_start)
            .unwrap_or(0);
        let vis_byte_end = state
            .cached_lines
            .last()
            .map(|c| c.line.byte_end_full)
            .unwrap_or(0);
        let first_match_pos = self
            .search_matches
            .partition_point(|m| m.byte_offset + m.byte_len as u64 <= vis_byte_start);

        let mut caret_draw: Option<Rectangle> = None;
        let indent_guide_color = Color::from_rgba(p.border.r, p.border.g, p.border.b, 0.55);
        let smart_occ_bg = Color::from_rgba(p.accent.r, p.accent.g, p.accent.b, 0.14);
        let smart_occ_border = Color::from_rgba(p.accent.r, p.accent.g, p.accent.b, 0.42);
        let bracket_bg = Color::from_rgba(p.accent.r, p.accent.g, p.accent.b, 0.22);
        let bracket_border = Color::from_rgba(p.accent.r, p.accent.g, p.accent.b, 0.72);
        let approx_space_px = (self.font_size * 0.60).max(6.0);

        // 2. Unified per-visible-line pass: Active line + Indent Guides + Occurrences + Brackets + Search + Selection + Text + Gutter!
        for (cl_idx, cl) in state.cached_lines.iter().enumerate() {
            let draw_y = rects.text_area.y + TEXT_PAD_TOP + cl.base_y - scroll_frac * line_h;
            if draw_y + cl.height < rects.text_area.y || draw_y > rects.text_area.y + rects.text_area.height {
                continue;
            }

            let is_cursor_line = cursor_byte >= cl.line.byte_start
                && (cursor_byte <= cl.line.byte_end_content
                    || (cl.line.byte_start == cl.line.byte_end_full && cursor_byte == cl.line.byte_start));

            // 2a. Active line subtle full-width highlight (across BOTH gutter & text!)
            if is_cursor_line && self.is_active_pane {
                if let Some(bg_rect) = Rectangle::new(
                    Point::new(rects.text_area.x, draw_y),
                    Size::new(rects.text_area.width, cl.height),
                )
                .intersection(&rects.text_area)
                {
                    renderer.fill_quad(
                        Quad {
                            bounds: bg_rect,
                            ..Quad::default()
                        },
                        Background::Color(p.active_line_bg),
                    );
                }
                if let Some(g_rect) = Rectangle::new(
                    Point::new(rects.gutter.x, draw_y),
                    Size::new(rects.gutter.width, cl.height),
                )
                .intersection(&rects.gutter)
                {
                    renderer.fill_quad(
                        Quad {
                            bounds: g_rect,
                            ..Quad::default()
                        },
                        Background::Color(p.active_line_bg),
                    );
                }
            }

            let text_origin = Point::new(
                rects.text_area.x + TEXT_PAD_X - self.pane.scroll_x_px,
                draw_y,
            );

            // 2a-2. Subtle vertical indent guides on indented lines
            if !cl.line.text.is_empty() && self.tab_width >= 2 {
                let mut lead_cols = 0usize;
                for ch in cl.line.text.chars() {
                    if ch == ' ' {
                        lead_cols += 1;
                    } else if ch == '\t' {
                        lead_cols += self.tab_width;
                    } else {
                        break;
                    }
                }
                let levels = lead_cols / self.tab_width;
                for lvl in 1..=levels.min(16) {
                    let gx = text_origin.x + (lvl * self.tab_width) as f32 * approx_space_px;
                    let guide = Rectangle::new(Point::new(gx, draw_y), Size::new(1.0, cl.height));
                    if let Some(clipped) = guide.intersection(&rects.text_area) {
                        renderer.fill_quad(
                            Quad {
                                bounds: clipped,
                                ..Quad::default()
                            },
                            Background::Color(indent_guide_color),
                        );
                    }
                }
            }

            // 2a-3. Smart occurrence highlights (all visible occurrences of currently selected word)
            if let Some(tok) = &smart_token
                && !cl.line.text.is_empty()
            {
                let mut search_from = 0usize;
                while let Some(rel) = cl.line.text[search_from..].find(tok.as_str()) {
                    let s_disp = search_from + rel;
                    let e_disp = s_disp + tok.len();
                    let doc_s = cl.line.byte_offset_for_display_byte(s_disp);
                    let doc_e = cl.line.byte_offset_for_display_byte(e_disp);
                    let is_primary_sel = selection.is_some_and(|(slo, shi)| slo == doc_s && shi == doc_e);
                    if !is_primary_sel {
                        for r in highlight_rects_in_paragraph(&cl.paragraph, s_disp, e_disp, line_h) {
                            let shifted = Rectangle::new(
                                Point::new(text_origin.x + r.x, text_origin.y + r.y),
                                r.size(),
                            );
                            if let Some(clipped) = shifted.intersection(&rects.text_area) {
                                renderer.fill_quad(
                                    Quad {
                                        bounds: clipped,
                                        border: Border {
                                            color: smart_occ_border,
                                            width: 1.0,
                                            radius: 2.0.into(),
                                        },
                                        ..Quad::default()
                                    },
                                    Background::Color(smart_occ_bg),
                                );
                            }
                        }
                    }
                    search_from = e_disp;
                }
            }

            // 2a-4. Matching bracket pair highlights on this line
            if let Some(((l1, b1), (l2, b2))) = bracket_pair {
                for &(bl, bb) in &[(l1, b1), (l2, b2)] {
                    if bl == cl_idx && bb < cl.line.text.len() {
                        for r in highlight_rects_in_paragraph(&cl.paragraph, bb, bb + 1, line_h) {
                            let shifted = Rectangle::new(
                                Point::new(text_origin.x + r.x, text_origin.y + r.y),
                                r.size(),
                            );
                            if let Some(clipped) = shifted.intersection(&rects.text_area) {
                                renderer.fill_quad(
                                    Quad {
                                        bounds: clipped,
                                        border: Border {
                                            color: bracket_border,
                                            width: 1.0,
                                            radius: 2.0.into(),
                                        },
                                        ..Quad::default()
                                    },
                                    Background::Color(bracket_bg),
                                );
                            }
                        }
                    }
                }
            }

            // 2b. Search match highlights on this line
            for (m_idx, m) in self.search_matches.iter().enumerate().skip(first_match_pos) {
                if m.byte_offset > cl.line.byte_end_content || m.byte_offset > vis_byte_end {
                    break;
                }
                let m_end = m.byte_offset + m.byte_len as u64;
                if m_end <= cl.line.byte_start {
                    continue;
                }
                let s_disp = cl
                    .line
                    .display_byte_for_doc_byte(m.byte_offset.max(cl.line.byte_start));
                let e_disp = cl
                    .line
                    .display_byte_for_doc_byte(m_end.min(cl.line.byte_end_content));
                let is_active_match = self.active_match_idx == Some(m_idx);
                let fill_color = if is_active_match {
                    p.match_active_bg
                } else {
                    p.match_bg
                };
                for r in highlight_rects_in_paragraph(&cl.paragraph, s_disp, e_disp, line_h) {
                    let shifted = Rectangle::new(
                        Point::new(text_origin.x + r.x, text_origin.y + r.y),
                        r.size(),
                    );
                    if let Some(clipped) = shifted.intersection(&rects.text_area) {
                        renderer.fill_quad(
                            Quad {
                                bounds: clipped,
                                border: Border {
                                    radius: 2.0.into(),
                                    ..Border::default()
                                },
                                ..Quad::default()
                            },
                            Background::Color(fill_color),
                        );
                    }
                }
            }

            // 2c. Text selection highlight on this line
            if let Some((sel_lo, sel_hi)) = selection
                && sel_hi > cl.line.byte_start
                && sel_lo < cl.line.byte_end_full.max(cl.line.byte_start + 1)
            {
                let s_disp = cl
                    .line
                    .display_byte_for_doc_byte(sel_lo.max(cl.line.byte_start));
                let e_disp = cl
                    .line
                    .display_byte_for_doc_byte(sel_hi.min(cl.line.byte_end_content));
                for r in highlight_rects_in_paragraph(&cl.paragraph, s_disp, e_disp, line_h) {
                    let shifted = Rectangle::new(
                        Point::new(text_origin.x + r.x, text_origin.y + r.y),
                        r.size(),
                    );
                    if let Some(clipped) = shifted.intersection(&rects.text_area) {
                        renderer.fill_quad(
                            Quad {
                                bounds: clipped,
                                ..Quad::default()
                            },
                            Background::Color(p.selection_bg),
                        );
                    }
                }
                // Show trailing newline selection width when selection extends past this line
                if sel_hi > cl.line.byte_end_content {
                    let end_pt =
                        caret_point_in_paragraph(&cl.paragraph, cl.line.text.len(), line_h);
                    let nl_rect = Rectangle::new(
                        Point::new(text_origin.x + end_pt.x, text_origin.y + end_pt.y),
                        Size::new((self.font_size * 0.55).max(7.0), line_h),
                    );
                    if let Some(clipped) = nl_rect.intersection(&rects.text_area) {
                        renderer.fill_quad(
                            Quad {
                                bounds: clipped,
                                ..Quad::default()
                            },
                            Background::Color(p.selection_bg),
                        );
                    }
                }
            }

            // 2d. Draw shaped (syntax-highlighted) text paragraph!
            if !cl.line.text.is_empty() {
                renderer.fill_paragraph(&cl.paragraph, text_origin, p.text_primary, rects.text_area);
            } else if self.doc.total_bytes() == 0 && cl.line.line_index == 0 {
                renderer.fill_text(
                    Text {
                        content: "开始输入，或拖入任意大小的文件（支持 10 KB – GB+ 瞬开与流式编辑）..."
                            .to_string(),
                        bounds: Size::new((rects.text_area.width - TEXT_PAD_X * 2.0).max(60.0), line_h),
                        size: Pixels(self.font_size),
                        line_height: text::LineHeight::Absolute(Pixels(line_h)),
                        font,
                        align_x: text::Alignment::Left,
                        align_y: iced::alignment::Vertical::Top,
                        shaping: text::Shaping::Advanced,
                        wrapping: text::Wrapping::None,
                    },
                    text_origin,
                    Color::from_rgba(p.text_muted.r, p.text_muted.g, p.text_muted.b, 0.55),
                    rects.text_area,
                );
            }

            // 2e. Draw gutter line number at the EXACT SAME `draw_y`!
            let ln_label = if cl.line.line_index_exact {
                (cl.line.line_index + 1).to_string()
            } else {
                format!("~{}", cl.line.line_index + 1)
            };
            let ln_color = if is_cursor_line && self.is_active_pane {
                p.accent
            } else {
                p.text_muted
            };
            renderer.fill_text(
                Text {
                    content: ln_label,
                    bounds: Size::new((rects.gutter.width - 14.0).max(16.0), line_h),
                    size: Pixels(self.font_size * 0.92),
                    line_height: text::LineHeight::Absolute(Pixels(line_h)),
                    font,
                    align_x: text::Alignment::Right,
                    align_y: iced::alignment::Vertical::Top,
                    shaping: text::Shaping::Basic,
                    wrapping: text::Wrapping::None,
                },
                Point::new(rects.gutter.x + rects.gutter.width - 10.0, draw_y),
                ln_color,
                rects.gutter,
            );

            // 2f. Caret & IME preedit on active line
            if is_cursor_line {
                let disp_b = cl.line.display_byte_for_doc_byte(cursor_byte);
                let pt = caret_point_in_paragraph(&cl.paragraph, disp_b, line_h);
                let cx = text_origin.x + pt.x;
                let cy = text_origin.y + pt.y;
                caret_draw = Some(Rectangle::new(
                    Point::new(cx, cy + 1.0),
                    Size::new(2.0, (line_h - 2.0).max(10.0)),
                ));

                // Render live IME composition (Chinese/CJK Pinyin preedit) right at caret!
                if let Some(pre) = &state.preedit
                    && !pre.content.is_empty()
                {
                    let pre_w = (pre.content.chars().count() as f32 * self.font_size * 1.1)
                        .max(self.font_size * 2.0);
                    let pre_bg = Rectangle::new(Point::new(cx, cy), Size::new(pre_w, line_h));
                    if let Some(clipped) = pre_bg.intersection(&rects.text_area) {
                        renderer.fill_quad(
                            Quad {
                                bounds: clipped,
                                border: Border {
                                    color: p.accent,
                                    width: 1.0,
                                    radius: 2.0.into(),
                                },
                                ..Quad::default()
                            },
                            Background::Color(p.panel_bg),
                        );
                        renderer.fill_text(
                            Text {
                                content: pre.content.clone(),
                                bounds: Size::new(pre_w, line_h),
                                size: Pixels(self.font_size),
                                line_height: text::LineHeight::Absolute(Pixels(line_h)),
                                font,
                                align_x: text::Alignment::Left,
                                align_y: iced::alignment::Vertical::Top,
                                shaping: text::Shaping::Advanced,
                                wrapping: text::Wrapping::None,
                            },
                            Point::new(cx + 2.0, cy),
                            p.text_primary,
                            rects.text_area,
                        );
                    }
                }
            }
        }

        // 3. Draw blinking caret if focused
        if let Some(focus) = &state.focus
            && focus.is_caret_visible()
            && let Some(c_rect) = caret_draw
            && let Some(clipped) = c_rect.intersection(&rects.text_area)
        {
            renderer.fill_quad(
                Quad {
                    bounds: clipped,
                    border: Border {
                        radius: 1.0.into(),
                        ..Border::default()
                    },
                    ..Quad::default()
                },
                Background::Color(p.caret),
            );
        }

        // 4. Draw integrated vertical scrollbar (only show thumb when file exceeds viewport!)
        renderer.fill_quad(
            Quad {
                bounds: rects.vbar,
                ..Quad::default()
            },
            Background::Color(p.gutter_bg),
        );
        if rects.need_vbar {
            let v_hover = state.dragging_vbar || cursor.is_over(rects.vbar);
            let v_color = if state.dragging_vbar {
                p.accent
            } else if v_hover {
                Color::from_rgba(p.text_muted.r, p.text_muted.g, p.text_muted.b, 0.72)
            } else {
                Color::from_rgba(p.text_muted.r, p.text_muted.g, p.text_muted.b, 0.34)
            };
            renderer.fill_quad(
                Quad {
                    bounds: rects.vthumb,
                    border: Border {
                        radius: 4.0.into(),
                        ..Border::default()
                    },
                    ..Quad::default()
                },
                Background::Color(v_color),
            );
        }

        // 4b. Subtle 2px top focus indicator bar when in Split View
        if self.show_pane_focus_bar && self.is_active_pane {
            renderer.fill_quad(
                Quad {
                    bounds: Rectangle::new(bounds.position(), Size::new(bounds.width, 2.0)),
                    ..Quad::default()
                },
                Background::Color(p.accent),
            );
        }

        // 5. Draw integrated horizontal scrollbar when needed
        if rects.need_hbar {
            let h_hover = state.dragging_hbar || cursor.is_over(rects.hbar);
            let h_color = if state.dragging_hbar {
                p.accent
            } else if h_hover {
                Color::from_rgba(p.text_muted.r, p.text_muted.g, p.text_muted.b, 0.72)
            } else {
                Color::from_rgba(p.text_muted.r, p.text_muted.g, p.text_muted.b, 0.34)
            };
            renderer.fill_quad(
                Quad {
                    bounds: rects.hbar,
                    ..Quad::default()
                },
                Background::Color(p.gutter_bg),
            );
            renderer.fill_quad(
                Quad {
                    bounds: rects.hthumb,
                    border: Border {
                        radius: 4.0.into(),
                        ..Border::default()
                    },
                    ..Quad::default()
                },
                Background::Color(h_color),
            );
        }
    }
}

impl<'a, Message: 'a> From<VirtualCodeEditor<'a, Message>> for Element<'a, Message> {
    fn from(editor: VirtualCodeEditor<'a, Message>) -> Self {
        Element::new(editor)
    }
}

/// Extract a single-line non-whitespace token (2..=96 chars) from the active selection
/// for Notepad++ / VS Code style Smart Occurrence Highlighting.
fn selected_token_for_smart_highlight(
    lines: &[CachedLine],
    sel: Option<(u64, u64)>,
) -> Option<String> {
    let (lo, hi) = sel?;
    if hi <= lo || hi - lo > 256 {
        return None;
    }
    let cl = lines
        .iter()
        .find(|c| lo >= c.line.byte_start && hi <= c.line.byte_end_content)?;
    let s = cl.line.display_byte_for_doc_byte(lo);
    let e = cl.line.display_byte_for_doc_byte(hi);
    if e <= s || !cl.line.text.is_char_boundary(s) || !cl.line.text.is_char_boundary(e) {
        return None;
    }
    let slice = &cl.line.text[s..e];
    let char_count = slice.chars().count();
    if !(2..=96).contains(&char_count) || slice.trim().is_empty() {
        return None;
    }
    Some(slice.to_string())
}

/// Find a matching bracket pair (`()`, `[]`, `{}`) adjacent to `cursor_byte` within visible lines.
fn find_matching_bracket_in_visible(
    lines: &[CachedLine],
    cursor_byte: u64,
) -> Option<((usize, usize), (usize, usize))> {
    let cur_l_idx = lines.iter().position(|c| {
        cursor_byte >= c.line.byte_start && cursor_byte <= c.line.byte_end_content
    })?;
    let line_text = lines[cur_l_idx].line.text.as_bytes();
    let disp_b = lines[cur_l_idx]
        .line
        .display_byte_for_doc_byte(cursor_byte)
        .min(line_text.len());

    // Check char immediately before cursor, then char at cursor
    let candidates = [disp_b.checked_sub(1), Some(disp_b)];
    let (anchor_b, ch) = candidates.into_iter().flatten().find_map(|idx| {
        let b = *line_text.get(idx)?;
        if matches!(b, b'(' | b')' | b'[' | b']' | b'{' | b'}') {
            Some((idx, b))
        } else {
            None
        }
    })?;

    let (open, close, forward) = match ch {
        b'(' => (b'(', b')', true),
        b'[' => (b'[', b']', true),
        b'{' => (b'{', b'}', true),
        b')' => (b'(', b')', false),
        b']' => (b'[', b']', false),
        b'}' => (b'{', b'}', false),
        _ => return None,
    };

    let mut depth = 0i32;
    if forward {
        for (li, cl) in lines.iter().enumerate().skip(cur_l_idx) {
            let bytes = cl.line.text.as_bytes();
            let start = if li == cur_l_idx { anchor_b } else { 0 };
            for (bi, &b) in bytes.iter().enumerate().skip(start) {
                if b == open {
                    depth += 1;
                } else if b == close {
                    depth -= 1;
                    if depth == 0 {
                        return Some(((cur_l_idx, anchor_b), (li, bi)));
                    }
                }
            }
        }
    } else {
        for li in (0..=cur_l_idx).rev() {
            let bytes = lines[li].line.text.as_bytes();
            let end = if li == cur_l_idx {
                anchor_b + 1
            } else {
                bytes.len()
            };
            for bi in (0..end).rev() {
                let b = bytes[bi];
                if b == close {
                    depth += 1;
                } else if b == open {
                    depth -= 1;
                    if depth == 0 {
                        return Some(((cur_l_idx, anchor_b), (li, bi)));
                    }
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caret_and_highlight_geometry_work_on_ascii_cjk_and_wrapped_lines() {
        let text_str = "fn main() { println!(\"你好世界 NyaNotepad 虚拟视口测试\"); }";
        let font = editor_font(EditorFontPreference::AutoMonospace);
        let para = GraphicsParagraph::with_text(Text {
            content: text_str,
            bounds: Size::new(160.0, f32::INFINITY),
            size: Pixels(14.0),
            line_height: text::LineHeight::Absolute(Pixels(20.0)),
            font,
            align_x: text::Alignment::Left,
            align_y: iced::alignment::Vertical::Top,
            shaping: text::Shaping::Advanced,
            wrapping: text::Wrapping::WordOrGlyph,
        });

        // Wrapped into multiple rows
        assert!(para.min_bounds().height >= 40.0);

        let p0 = caret_point_in_paragraph(&para, 0, 20.0);
        assert_eq!(p0.x, 0.0);
        assert_eq!(p0.y, 0.0);

        let p_end = caret_point_in_paragraph(&para, text_str.len(), 20.0);
        assert!(p_end.y > 0.0 || p_end.x > 0.0);

        // Selection spanning from ASCII across CJK produces non-empty highlight rects
        let cjk_start = text_str.find("你好").unwrap();
        let cjk_end = cjk_start + "你好世界".len();
        let rects = highlight_rects_in_paragraph(&para, cjk_start, cjk_end, 20.0);
        assert!(!rects.is_empty());
        assert!(rects.iter().all(|r| r.width > 0.0 && r.height >= 20.0));
    }

    #[test]
    fn editor_pane_state_keeps_cursor_visible_and_clamps_safely() {
        let mut doc = Document::new_untitled();
        let mut text = String::new();
        for i in 1..=200 {
            text.push_str(&format!("line {i:03} content\n"));
        }
        doc.apply_text_edit(0, 0, &text, 0, None).unwrap();

        let mut pane = EditorPaneState {
            viewport_rows: 20,
            viewport_width: 600.0,
            viewport_height: 400.0,
            ..Default::default()
        };

        // Jump cursor to line 150 -> ensure_cursor_visible must scroll down so line 150 is in view!
        let (off_150, _, _) = doc.byte_offset_of_line_fast(149).unwrap();
        pane.cursor_byte = off_150;
        pane.ensure_cursor_visible(&doc, 14.0, false);
        assert!(pane.scroll_y_lines > 120.0 && pane.scroll_y_lines <= 149.0);

        // Jump back to line 2 -> must scroll back near top
        let (off_2, _, _) = doc.byte_offset_of_line_fast(1).unwrap();
        pane.cursor_byte = off_2;
        pane.ensure_cursor_visible(&doc, 14.0, false);
        assert!(pane.scroll_y_lines <= 1.0);

        // Short files (5 lines in 20-row viewport) MUST NEVER scroll!
        assert_eq!(max_scroll_lines(5, 20), 0.0);
        assert_eq!(max_scroll_lines(20, 20), 0.0);
        assert!(max_scroll_lines(200, 20) > 180.0);
    }

    #[test]
    fn compute_rects_handles_minimized_zero_and_tiny_bounds_without_panicking() {
        let mut doc = Document::new_untitled();
        let mut text = String::new();
        for i in 1..=200 {
            text.push_str(&format!("line {i:03} with some long horizontal content for hbar\n"));
        }
        doc.apply_text_edit(0, 0, &text, 0, None).unwrap();

        let pane = EditorPaneState::default();
        let palette = Palette::for_pref(ThemePreference::Dark);
        let editor = VirtualCodeEditor::new(
            "test-doc",
            &doc,
            &pane,
            "txt",
            palette,
            ThemePreference::Dark,
            14.0,
            EditorFontPreference::AutoMonospace,
            4,
            false,
            &[],
            None,
            true,
            false,
            |_cmd| (),
        );

        for (w, h) in [(0.0, 0.0), (1.0, 1.0), (10.0, 10.0), (80.0, 20.0), (800.0, 600.0)] {
            let rects = editor.compute_rects(Rectangle::new(Point::ORIGIN, Size::new(w, h)), 2000.0);
            assert!(rects.vthumb.height.is_finite() && rects.vthumb.height >= 0.0);
            assert!(rects.hthumb.width.is_finite() && rects.hthumb.width >= 0.0);
            assert!(rects.vthumb.height <= rects.vbar.height);
            if rects.need_hbar {
                assert!(rects.hthumb.width <= rects.hbar.width);
            }
        }
    }
}
