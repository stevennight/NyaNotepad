use crate::editor_widget::{editor_font, highlight_rects_in_paragraph};
use crate::state::Message;
use crate::theme::Palette;
use iced::advanced::graphics::text::Paragraph as GraphicsParagraph;
use iced::advanced::layout::{self, Layout};
use iced::advanced::mouse;
use iced::advanced::renderer::{self, Quad, Renderer as _};
use iced::advanced::text::{self, Paragraph as _, Renderer as _, Text};
use iced::advanced::widget::{self, Tree, Widget};
use iced::advanced::{Clipboard, Shell};
use iced::{
    Background, Border, Color, Element, Event, Length, Pixels, Point, Rectangle, Size, Theme,
};
use nyanotepad_core::search::SearchMatch;
use nyanotepad_core::session::EditorFontPreference;

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

const ROW_H: f32 = 24.0;
const FONT_SIZE: f32 = 12.0;
const META_FONT_SIZE: f32 = 11.5;
const LINE_H: f32 = 18.0;
const VBAR_W: f32 = 10.0;

/// Pixel-locked virtualized search results list.
/// Guarantees zero column/row misalignment, strict clipping, CJK-safe absolute pixel line height,
/// inline match highlighting, O(visible) rendering for 2,000+ results, and auto-scroll on F3/Enter.
pub fn search_results_list<'a>(
    matches: &'a [SearchMatch],
    active_idx: Option<usize>,
    palette: Palette,
    font_pref: EditorFontPreference,
    height: f32,
) -> Element<'a, Message> {
    Element::new(SearchResultsList {
        matches,
        active_idx,
        palette,
        font_pref,
        height,
    })
}

struct SearchResultsList<'a> {
    matches: &'a [SearchMatch],
    active_idx: Option<usize>,
    palette: Palette,
    font_pref: EditorFontPreference,
    height: f32,
}

#[derive(Clone, PartialEq, Eq)]
struct ResultsCacheKey {
    match_sig: u64,
    first_row: usize,
    end_row: usize,
    font_pref: EditorFontPreference,
}

struct CachedResultRow {
    idx: usize,
    paragraph: GraphicsParagraph,
}

#[derive(Default)]
struct ResultsWidgetState {
    scroll_y: f32,
    dragging_vbar: bool,
    vbar_grab_offset: f32,
    last_active_idx: Option<usize>,
    last_match_sig: u64,
    /// Strong references to visible rows' `GraphicsParagraph`s so `iced_wgpu`'s `Weak` handles
    /// inside `draw_paragraph` remain 100% alive through the GPU render pass!
    cache_key: Option<ResultsCacheKey>,
    cached_rows: Vec<CachedResultRow>,
}

impl ResultsWidgetState {
    fn compute_sig(matches: &[SearchMatch]) -> u64 {
        let mut h = DefaultHasher::new();
        matches.len().hash(&mut h);
        if let Some(first) = matches.first() {
            first.byte_offset.hash(&mut h);
            first.byte_len.hash(&mut h);
            first.line_number.hash(&mut h);
            first.preview.hash(&mut h);
        }
        if let Some(last) = matches.last() {
            last.byte_offset.hash(&mut h);
            last.byte_len.hash(&mut h);
            last.line_number.hash(&mut h);
            last.preview.hash(&mut h);
        }
        h.finish()
    }

    fn sync_and_clamp(
        &mut self,
        matches: &[SearchMatch],
        active_idx: Option<usize>,
        viewport_h: f32,
        font_pref: EditorFontPreference,
    ) {
        let sig = Self::compute_sig(matches);
        if sig != self.last_match_sig {
            self.last_match_sig = sig;
            self.scroll_y = 0.0;
            self.last_active_idx = None;
            self.cache_key = None;
            self.cached_rows.clear();
        }

        let max_scroll = max_scroll_y(matches.len(), viewport_h);
        if active_idx != self.last_active_idx {
            self.last_active_idx = active_idx;
            if let Some(idx) = active_idx {
                self.scroll_y =
                    scroll_to_keep_row_visible(self.scroll_y, idx, viewport_h, max_scroll);
            }
        }
        self.scroll_y = self.scroll_y.clamp(0.0, max_scroll);
        self.ensure_cache(matches, viewport_h, font_pref);
    }

    fn ensure_cache(
        &mut self,
        matches: &[SearchMatch],
        viewport_h: f32,
        font_pref: EditorFontPreference,
    ) {
        let first_row = (self.scroll_y / ROW_H).floor().max(0.0) as usize;
        let visible_rows = (viewport_h / ROW_H).ceil().max(1.0) as usize + 2;
        let end_row = (first_row + visible_rows).min(matches.len());

        let key = ResultsCacheKey {
            match_sig: Self::compute_sig(matches),
            first_row,
            end_row,
            font_pref,
        };
        if self.cache_key.as_ref() == Some(&key) {
            return;
        }

        let font = editor_font(font_pref);
        let mut rows = Vec::with_capacity(end_row.saturating_sub(first_row));
        for idx in first_row..end_row {
            let m = &matches[idx];
            let paragraph = GraphicsParagraph::with_text(Text {
                content: m.preview.as_str(),
                bounds: Size::new(f32::INFINITY, f32::INFINITY),
                size: Pixels(FONT_SIZE),
                line_height: text::LineHeight::Absolute(Pixels(LINE_H)),
                font,
                align_x: text::Alignment::Left,
                align_y: iced::alignment::Vertical::Top,
                shaping: text::Shaping::Advanced,
                wrapping: text::Wrapping::None,
            });
            rows.push(CachedResultRow { idx, paragraph });
        }
        self.cached_rows = rows;
        self.cache_key = Some(key);
    }
}

fn max_scroll_y(count: usize, viewport_h: f32) -> f32 {
    (count as f32 * ROW_H - viewport_h).max(0.0)
}

fn scroll_to_keep_row_visible(
    scroll_y: f32,
    row_idx: usize,
    viewport_h: f32,
    max_scroll: f32,
) -> f32 {
    let row_top = row_idx as f32 * ROW_H;
    let row_bot = row_top + ROW_H;
    if row_top < scroll_y {
        (row_top - ROW_H * 0.5).clamp(0.0, max_scroll)
    } else if row_bot > scroll_y + viewport_h {
        (row_bot + ROW_H * 0.5 - viewport_h).clamp(0.0, max_scroll)
    } else {
        scroll_y.clamp(0.0, max_scroll)
    }
}

fn hit_test_row(rel_y: f32, scroll_y: f32, count: usize) -> Option<usize> {
    if rel_y < 0.0 || count == 0 {
        return None;
    }
    let idx = ((rel_y + scroll_y) / ROW_H).floor() as usize;
    (idx < count).then_some(idx)
}

struct Columns {
    line_x: f32,
    line_w: f32,
    off_x: f32,
    off_w: f32,
    divider_x: f32,
    preview_x: f32,
    preview_w: f32,
    content_w: f32,
    vbar_rect: Option<Rectangle>,
}

impl<'a> SearchResultsList<'a> {
    fn compute_columns(&self, bounds: Rectangle) -> Columns {
        let max_line = self
            .matches
            .last()
            .map(|m| m.line_number)
            .unwrap_or(1)
            .max(1);
        let max_off = self.matches.last().map(|m| m.byte_offset).unwrap_or(0);

        let line_digits = max_line.to_string().len().max(4);
        let off_digits = max_off.to_string().len().max(4);

        let line_w = ((line_digits + 1) as f32 * 7.6 + 14.0).ceil();
        let off_w = ((off_digits + 1) as f32 * 7.4 + 14.0).ceil();

        let has_vbar = max_scroll_y(self.matches.len(), bounds.height) > 0.5;
        let vbar_rect = if has_vbar {
            Some(Rectangle::new(
                Point::new(bounds.x + bounds.width - VBAR_W, bounds.y),
                Size::new(VBAR_W, bounds.height),
            ))
        } else {
            None
        };

        let content_w = (bounds.width - if has_vbar { VBAR_W + 4.0 } else { 0.0 }).max(0.0);
        let line_x = bounds.x + 8.0;
        let off_x = line_x + line_w + 6.0;
        let divider_x = off_x + off_w + 8.0;
        let preview_x = divider_x + 10.0;
        let preview_w = (bounds.x + content_w - preview_x - 6.0).max(0.0);

        Columns {
            line_x,
            line_w,
            off_x,
            off_w,
            divider_x,
            preview_x,
            preview_w,
            content_w,
            vbar_rect,
        }
    }

    fn vbar_thumb(&self, vbar: Rectangle, scroll_y: f32) -> Rectangle {
        let total_h = (self.matches.len() as f32 * ROW_H)
            .max(vbar.height)
            .max(1.0);
        let ratio = (vbar.height / total_h).clamp(0.08, 1.0);
        let thumb_h = (vbar.height * ratio).max(24.0).min(vbar.height);
        let max_s = max_scroll_y(self.matches.len(), vbar.height).max(1.0);
        let travel = (vbar.height - thumb_h).max(0.0);
        let thumb_y = vbar.y + (scroll_y / max_s).clamp(0.0, 1.0) * travel;
        Rectangle::new(
            Point::new(vbar.x + 2.0, thumb_y),
            Size::new((vbar.width - 4.0).max(4.0), thumb_h),
        )
    }
}

impl Widget<Message, Theme, iced::Renderer> for SearchResultsList<'_> {
    fn tag(&self) -> widget::tree::Tag {
        widget::tree::Tag::of::<ResultsWidgetState>()
    }

    fn state(&self) -> widget::tree::State {
        widget::tree::State::new(ResultsWidgetState::default())
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fixed(self.height))
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        _renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let size = limits.resolve(
            Length::Fill,
            Length::Fixed(self.height),
            Size::new(400.0, self.height),
        );
        let state = tree.state.downcast_mut::<ResultsWidgetState>();
        state.sync_and_clamp(self.matches, self.active_idx, size.height, self.font_pref);
        layout::Node::new(size)
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _renderer: &iced::Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _viewport: &Rectangle,
    ) {
        let state = tree.state.downcast_mut::<ResultsWidgetState>();
        let bounds = layout.bounds();
        let cols = self.compute_columns(bounds);
        let max_scroll = max_scroll_y(self.matches.len(), bounds.height);

        match event {
            Event::Mouse(mouse::Event::WheelScrolled { delta }) => {
                if cursor.is_over(bounds) {
                    if max_scroll <= 0.0 {
                        return;
                    }
                    let dy = match delta {
                        mouse::ScrollDelta::Lines { y, .. } => -y * ROW_H * 2.5,
                        mouse::ScrollDelta::Pixels { y, .. } => -y,
                    };
                    let new_scroll = (state.scroll_y + dy).clamp(0.0, max_scroll);
                    if (new_scroll - state.scroll_y).abs() > 0.01 {
                        state.scroll_y = new_scroll;
                        state.ensure_cache(self.matches, bounds.height, self.font_pref);
                        shell.request_redraw();
                    }
                    shell.capture_event();
                }
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                let Some(pos) = cursor.position_over(bounds) else {
                    return;
                };
                if let Some(vbar) = cols.vbar_rect
                    && pos.x >= vbar.x
                {
                    let thumb = self.vbar_thumb(vbar, state.scroll_y);
                    state.dragging_vbar = true;
                    if pos.y >= thumb.y && pos.y <= thumb.y + thumb.height {
                        state.vbar_grab_offset = pos.y - thumb.y;
                    } else {
                        state.vbar_grab_offset = thumb.height * 0.5;
                        let travel = (vbar.height - thumb.height).max(1.0);
                        let frac =
                            ((pos.y - vbar.y - state.vbar_grab_offset) / travel).clamp(0.0, 1.0);
                        state.scroll_y = frac * max_scroll;
                    }
                    state.ensure_cache(self.matches, bounds.height, self.font_pref);
                    shell.capture_event();
                    shell.request_redraw();
                    return;
                }

                if let Some(idx) =
                    hit_test_row(pos.y - bounds.y, state.scroll_y, self.matches.len())
                {
                    shell.publish(Message::JumpToSearchMatch(idx));
                    shell.capture_event();
                }
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                if state.dragging_vbar {
                    state.dragging_vbar = false;
                    shell.capture_event();
                }
            }
            Event::Mouse(mouse::Event::CursorMoved { .. }) => {
                if state.dragging_vbar
                    && let (Some(vbar), Some(pos)) = (cols.vbar_rect, cursor.position())
                {
                    let thumb = self.vbar_thumb(vbar, state.scroll_y);
                    let travel = (vbar.height - thumb.height).max(1.0);
                    let frac =
                        ((pos.y - vbar.y - state.vbar_grab_offset) / travel).clamp(0.0, 1.0);
                    state.scroll_y = frac * max_scroll;
                    state.ensure_cache(self.matches, bounds.height, self.font_pref);
                    shell.capture_event();
                    shell.request_redraw();
                } else if cursor.is_over(bounds) {
                    shell.request_redraw();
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
        let state = tree.state.downcast_ref::<ResultsWidgetState>();
        let bounds = layout.bounds();
        if state.dragging_vbar {
            return mouse::Interaction::Grabbing;
        }
        if let Some(pos) = cursor.position_over(bounds) {
            let cols = self.compute_columns(bounds);
            if let Some(vbar) = cols.vbar_rect
                && pos.x >= vbar.x
            {
                return mouse::Interaction::Pointer;
            }
            if hit_test_row(pos.y - bounds.y, state.scroll_y, self.matches.len()).is_some() {
                return mouse::Interaction::Pointer;
            }
        }
        mouse::Interaction::default()
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        _theme: &Theme,
        _style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let bounds = layout.bounds();
        let Some(visible_bounds) = bounds.intersection(viewport) else {
            return;
        };
        let state = tree.state.downcast_ref::<ResultsWidgetState>();
        let p = self.palette;
        let font = editor_font(self.font_pref);
        let cols = self.compute_columns(bounds);

        // Clean background
        renderer.fill_quad(
            Quad {
                bounds: visible_bounds,
                ..Quad::default()
            },
            Background::Color(p.editor_bg),
        );

        // Subtle column divider between line/offset metadata and preview text
        let div_rect = Rectangle::new(
            Point::new(cols.divider_x, bounds.y),
            Size::new(1.0, bounds.height),
        );
        if let Some(clipped) = div_rect.intersection(&visible_bounds) {
            renderer.fill_quad(
                Quad {
                    bounds: clipped,
                    ..Quad::default()
                },
                Background::Color(Color { a: 0.55, ..p.border }),
            );
        }

        let hovered_idx = cursor.position_over(bounds).and_then(|pos| {
            if cols.vbar_rect.is_some_and(|v| pos.x >= v.x) {
                None
            } else {
                hit_test_row(pos.y - bounds.y, state.scroll_y, self.matches.len())
            }
        });

        let text_y_offset = ((ROW_H - LINE_H) * 0.5).floor();
        let line_clip_base = Rectangle::new(
            Point::new(cols.line_x, bounds.y),
            Size::new(cols.line_w + 2.0, bounds.height),
        );
        let off_clip_base = Rectangle::new(
            Point::new(cols.off_x, bounds.y),
            Size::new(cols.off_w + 2.0, bounds.height),
        );
        let preview_clip_base = Rectangle::new(
            Point::new(cols.preview_x, bounds.y),
            Size::new(cols.preview_w, bounds.height),
        );

        for cached in &state.cached_rows {
            let idx = cached.idx;
            let Some(m) = self.matches.get(idx) else {
                continue;
            };
            let row_y = bounds.y + idx as f32 * ROW_H - state.scroll_y;
            let row_rect = Rectangle::new(
                Point::new(bounds.x + 2.0, row_y),
                Size::new((cols.content_w - 4.0).max(0.0), ROW_H - 1.0),
            );
            let Some(row_clipped) = row_rect.intersection(&visible_bounds) else {
                continue;
            };

            let is_active = self.active_idx == Some(idx);
            let is_hovered = hovered_idx == Some(idx);

            if is_active {
                renderer.fill_quad(
                    Quad {
                        bounds: row_clipped,
                        border: Border {
                            color: Color { a: 0.45, ..p.accent },
                            width: 1.0,
                            radius: 4.0.into(),
                        },
                        ..Quad::default()
                    },
                    Background::Color(p.accent_soft),
                );
                let accent_bar = Rectangle::new(
                    Point::new(bounds.x + 2.0, row_y + 2.0),
                    Size::new(2.5, (ROW_H - 5.0).max(0.0)),
                );
                if let Some(bar_clipped) = accent_bar.intersection(&visible_bounds) {
                    renderer.fill_quad(
                        Quad {
                            bounds: bar_clipped,
                            border: Border {
                                radius: 1.5.into(),
                                ..Border::default()
                            },
                            ..Quad::default()
                        },
                        Background::Color(p.accent),
                    );
                }
            } else if is_hovered {
                renderer.fill_quad(
                    Quad {
                        bounds: row_clipped,
                        border: Border {
                            radius: 4.0.into(),
                            ..Border::default()
                        },
                        ..Quad::default()
                    },
                    Background::Color(p.tab_hover_bg),
                );
            }

            let text_y = row_y + text_y_offset;

            // Column 1: Right-aligned fixed-width Line Number (L1234)
            if let Some(l_clip) = line_clip_base.intersection(&row_clipped) {
                renderer.fill_text(
                    Text {
                        content: format!("L{}", m.line_number),
                        bounds: Size::new((cols.line_w * 2.0).max(64.0), LINE_H),
                        size: Pixels(META_FONT_SIZE),
                        line_height: text::LineHeight::Absolute(Pixels(LINE_H)),
                        font,
                        align_x: text::Alignment::Right,
                        align_y: iced::alignment::Vertical::Top,
                        shaping: text::Shaping::Basic,
                        wrapping: text::Wrapping::None,
                    },
                    Point::new(cols.line_x + cols.line_w, text_y),
                    p.accent,
                    l_clip,
                );
            }

            // Column 2: Right-aligned fixed-width Byte Offset (@12345)
            if let Some(o_clip) = off_clip_base.intersection(&row_clipped) {
                renderer.fill_text(
                    Text {
                        content: format!("@{}", m.byte_offset),
                        bounds: Size::new((cols.off_w * 2.0).max(64.0), LINE_H),
                        size: Pixels(META_FONT_SIZE),
                        line_height: text::LineHeight::Absolute(Pixels(LINE_H)),
                        font,
                        align_x: text::Alignment::Right,
                        align_y: iced::alignment::Vertical::Top,
                        shaping: text::Shaping::Basic,
                        wrapping: text::Wrapping::None,
                    },
                    Point::new(cols.off_x + cols.off_w, text_y),
                    p.text_muted,
                    o_clip,
                );
            }

            // Column 3: Strictly clipped single-line preview with inline match highlight
            if cols.preview_w > 4.0
                && let Some(p_clip) = preview_clip_base.intersection(&row_clipped)
            {
                let hl_start = m.preview_match_start;
                let hl_end = m.preview_match_end;
                if hl_end > hl_start && hl_end <= m.preview.len() {
                    let hl_color = if is_active {
                        p.match_active_bg
                    } else {
                        p.match_bg
                    };
                    for r in
                        highlight_rects_in_paragraph(&cached.paragraph, hl_start, hl_end, LINE_H)
                    {
                        let quad_rect = Rectangle::new(
                            Point::new(cols.preview_x + r.x, text_y + r.y),
                            r.size(),
                        );
                        if let Some(q_clip) = quad_rect.intersection(&p_clip) {
                            renderer.fill_quad(
                                Quad {
                                    bounds: q_clip,
                                    border: Border {
                                        radius: 2.0.into(),
                                        ..Border::default()
                                    },
                                    ..Quad::default()
                                },
                                Background::Color(hl_color),
                            );
                        }
                    }
                }

                if !m.preview.is_empty() {
                    renderer.fill_paragraph(
                        &cached.paragraph,
                        Point::new(cols.preview_x, text_y),
                        p.text_primary,
                        p_clip,
                    );
                }
            }
        }

        // Sleek right-side vertical scrollbar (never overlaps preview text)
        if let Some(vbar) = cols.vbar_rect
            && let Some(vbar_clip) = vbar.intersection(&visible_bounds)
        {
            renderer.fill_quad(
                Quad {
                    bounds: vbar_clip,
                    ..Quad::default()
                },
                Background::Color(p.panel_bg),
            );
            let thumb = self.vbar_thumb(vbar, state.scroll_y);
            if let Some(thumb_clip) = thumb.intersection(&visible_bounds) {
                let active_thumb = state.dragging_vbar || cursor.is_over(vbar);
                let thumb_color = if active_thumb {
                    p.text_muted
                } else {
                    Color {
                        a: 0.55,
                        ..p.text_muted
                    }
                };
                renderer.fill_quad(
                    Quad {
                        bounds: thumb_clip,
                        border: Border {
                            radius: 3.0.into(),
                            ..Border::default()
                        },
                        ..Quad::default()
                    },
                    Background::Color(thumb_color),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn virtual_results_list_scroll_clamp_hit_test_and_auto_scroll_are_exact() {
        // Short list (3 items, 72px) inside 150px viewport -> never scrolls!
        assert_eq!(max_scroll_y(3, 150.0), 0.0);
        assert_eq!(hit_test_row(0.0, 0.0, 3), Some(0));
        assert_eq!(hit_test_row(23.9, 0.0, 3), Some(0));
        assert_eq!(hit_test_row(24.0, 0.0, 3), Some(1));
        assert_eq!(hit_test_row(71.9, 0.0, 3), Some(2));
        assert_eq!(hit_test_row(72.0, 0.0, 3), None);

        // Long list (2000 items) auto-scrolls smoothly to keep active match visible
        let max_s = max_scroll_y(2000, 144.0);
        assert_eq!(max_s, 2000.0 * ROW_H - 144.0);
        let scrolled = scroll_to_keep_row_visible(0.0, 100, 144.0, max_s);
        let row_top = 100.0 * ROW_H;
        assert!(row_top >= scrolled && row_top + ROW_H <= scrolled + 144.0);
        assert_eq!(
            hit_test_row(row_top - scrolled + 5.0, scrolled, 2000),
            Some(100)
        );

        // Scrolling back up to row 5 keeps row 5 inside viewport
        let scrolled_up = scroll_to_keep_row_visible(scrolled, 5, 144.0, max_s);
        assert!(5.0 * ROW_H >= scrolled_up && 6.0 * ROW_H <= scrolled_up + 144.0);

        // Cached paragraphs stay strongly owned in ResultsWidgetState so iced_wgpu Weak handles stay alive
        let matches = vec![
            SearchMatch {
                byte_offset: 0,
                byte_len: 4,
                line_number: 1,
                preview: "hello 中文日志测试".into(),
                preview_match_start: 6,
                preview_match_end: 12,
            },
            SearchMatch {
                byte_offset: 40,
                byte_len: 5,
                line_number: 2,
                preview: "second line match".into(),
                preview_match_start: 12,
                preview_match_end: 17,
            },
        ];
        let mut st = ResultsWidgetState::default();
        st.sync_and_clamp(&matches, Some(0), 150.0, EditorFontPreference::AutoMonospace);
        assert_eq!(st.cached_rows.len(), 2);
        let weak = st.cached_rows[0].paragraph.downgrade();
        assert!(weak.upgrade().is_some());
        assert!(st.cached_rows[0].paragraph.min_bounds().width > 0.0);
        let rects = highlight_rects_in_paragraph(&st.cached_rows[0].paragraph, 6, 12, LINE_H);
        assert!(!rects.is_empty());
    }
}
