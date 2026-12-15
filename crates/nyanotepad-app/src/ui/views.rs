use crate::editor_widget::{VirtualCodeEditor, editor_font};
use crate::state::{
    AppState, DiffPayload, DiffViewState, Message, PaneTarget, primary_editor_id, split_editor_id,
};
use crate::theme::{self, Palette};
use crate::ui::{format_bytes, h_divider};
use iced::widget::{Space, button, column, container, markdown, row, scrollable, text};
use iced::{Alignment, Element, Fill, Font, Length, Pixels, Theme};
use nyanotepad_core::diff::{ChunkDiffKind, DiffLineKind};
use nyanotepad_core::session::EditorFontPreference;

pub fn main_editor_area(state: &AppState, p: Palette) -> Element<'_, Message> {
    let Some(tab) = state.active_tab() else {
        return container(text("没有打开的标签页").color(p.text_muted))
            .width(Fill)
            .height(Fill)
            .into();
    };

    let is_active = state.active_pane == PaneTarget::Primary;
    let matches = if is_active {
        state.find_matches.as_slice()
    } else {
        &[]
    };
    let active_match = if is_active {
        state.find_current_idx
    } else {
        None
    };

    VirtualCodeEditor::new(
        &tab.id,
        &tab.doc,
        &tab.pane,
        tab.syntax_extension(),
        p,
        state.config.theme,
        state.config.font_size,
        state.config.editor_font,
        state.config.tab_width,
        state.config.word_wrap,
        matches,
        active_match,
        is_active,
        state.split_tab.is_some(),
        |cmd| Message::EditorCmd(PaneTarget::Primary, cmd),
    )
    .id(primary_editor_id())
    .into()
}

pub fn secondary_split_pane(state: &AppState, split_idx: usize, p: Palette) -> Element<'_, Message> {
    let mut tab_picker = row![text("分屏:").size(11.5).color(p.text_muted)]
        .spacing(4)
        .align_y(Alignment::Center);
    for (idx, tab) in state.tabs.iter().enumerate() {
        tab_picker = tab_picker.push(
            button(text(&tab.title).size(11.5))
                .padding([3, 7])
                .style(theme::pill_toggle(p, idx == split_idx))
                .on_press(Message::SelectSplitTab(idx)),
        );
    }

    let header = container(
        row![
            scrollable(tab_picker)
                .style(theme::custom_scrollable(p))
                .direction(scrollable::Direction::Horizontal(
                    scrollable::Scrollbar::new().width(2).scroller_width(2),
                ))
                .width(Fill),
            button(text("×").size(13).color(p.text_muted))
                .padding([2, 7])
                .style(theme::ghost_button(p))
                .on_press(Message::ToggleSplitView),
        ]
        .spacing(6)
        .align_y(Alignment::Center),
    )
    .style(theme::flat_surface(p.panel_bg))
    .padding([5, 10])
    .width(Fill);

    let editor_body: Element<'_, Message> = if let Some(tab) = state.tabs.get(split_idx) {
        let is_active = state.active_pane == PaneTarget::Split;
        let matches = if is_active {
            state.find_matches.as_slice()
        } else {
            &[]
        };
        let active_match = if is_active {
            state.find_current_idx
        } else {
            None
        };
        VirtualCodeEditor::new(
            &tab.id,
            &tab.doc,
            &state.split_pane,
            tab.syntax_extension(),
            p,
            state.config.theme,
            state.config.font_size,
            state.config.editor_font,
            state.config.tab_width,
            state.config.word_wrap,
            matches,
            active_match,
            is_active,
            true,
            |cmd| Message::EditorCmd(PaneTarget::Split, cmd),
        )
        .id(split_editor_id())
        .into()
    } else {
        container(text("未选择分屏标签").color(p.text_muted))
            .width(Fill)
            .height(Fill)
            .into()
    };

    column![header, h_divider(p), editor_body]
        .width(Fill)
        .height(Fill)
        .into()
}

pub fn diff_view_panel(
    dv: &DiffViewState,
    p: Palette,
    font_pref: EditorFontPreference,
) -> Element<'_, Message> {
    let summary = match &dv.payload {
        DiffPayload::Text(rep) => {
            let trunc = if rep.truncated { "（已限流）" } else { "" };
            format!("+{} / -{} 行{}", rep.added_count, rep.removed_count, trunc)
        }
        DiffPayload::LargeChunk(rep) => format!(
            "总块 {} · 相同块 {} · 差异区间 {} 处",
            rep.total_chunks,
            rep.identical_chunks,
            rep.changed_ranges.len()
        ),
    };

    let mut header = row![
        text(&dv.title).size(12.5).color(p.accent),
        text(format!("  [{summary}]")).size(11.5).color(p.text_muted),
        Space::new().width(Fill),
    ]
    .spacing(6)
    .align_y(Alignment::Center);

    if matches!(dv.payload, DiffPayload::Text(_)) {
        header = header.push(
            button(
                text(if dv.context_only {
                    "仅看差异上下文"
                } else {
                    "显示全文"
                })
                .size(11.5),
            )
            .padding([3, 8])
            .style(theme::pill_toggle(p, dv.context_only))
            .on_press(Message::ToggleDiffContextOnly),
        );
    }

    header = header.push(
        button(text("关闭对比 (Esc)").size(11.5).color(p.text_muted))
            .padding([3, 8])
            .style(theme::ghost_button(p))
            .on_press(Message::CloseDiffView),
    );

    let code_font = editor_font(font_pref);
    let body: Element<'_, Message> = match &dv.payload {
        DiffPayload::Text(rep) => {
            let mut lines_col = column![].spacing(1).width(Fill);
            if rep.lines.is_empty() {
                lines_col = lines_col.push(
                    container(text("两侧内容完全一致，没有差异 ✓").size(13).color(p.accent))
                        .padding(16),
                );
            } else {
                let lh = text::LineHeight::Absolute(Pixels(19.0));
                for line in rep.lines.iter().take(1500) {
                    let (prefix, bg, fg) = match line.kind {
                        DiffLineKind::Added => ("+", p.diff_add_bg, p.diff_add_fg),
                        DiffLineKind::Removed => ("-", p.diff_del_bg, p.diff_del_fg),
                        DiffLineKind::Equal => (" ", p.editor_bg, p.text_muted),
                    };
                    let lno = line
                        .left_line
                        .map(|n| n.to_string())
                        .unwrap_or_default();
                    let rno = line
                        .right_line
                        .map(|n| n.to_string())
                        .unwrap_or_default();

                    let row_el = row![
                        container(
                            text(lno)
                                .font(code_font)
                                .line_height(lh)
                                .size(11.5)
                                .color(p.text_muted)
                                .align_x(text::Alignment::Right)
                                .wrapping(text::Wrapping::None)
                                .width(Fill),
                        )
                        .width(Length::Fixed(46.0))
                        .clip(true),
                        container(
                            text(rno)
                                .font(code_font)
                                .line_height(lh)
                                .size(11.5)
                                .color(p.text_muted)
                                .align_x(text::Alignment::Right)
                                .wrapping(text::Wrapping::None)
                                .width(Fill),
                        )
                        .width(Length::Fixed(46.0))
                        .clip(true),
                        container(
                            text(prefix)
                                .font(code_font)
                                .line_height(lh)
                                .size(12.5)
                                .color(fg)
                                .wrapping(text::Wrapping::None),
                        )
                        .width(Length::Fixed(14.0))
                        .clip(true),
                        container(
                            text(&line.text)
                                .font(code_font)
                                .line_height(lh)
                                .size(12.5)
                                .color(fg)
                                .wrapping(text::Wrapping::None),
                        )
                        .width(Fill)
                        .clip(true),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center)
                    .width(Fill);

                    lines_col = lines_col.push(
                        container(row_el)
                            .style(theme::flat_surface(bg))
                            .padding([2, 12])
                            .width(Fill),
                    );
                }
            }
            scrollable(lines_col)
                .style(theme::custom_scrollable(p))
                .width(Fill)
                .height(Fill)
                .into()
        }
        DiffPayload::LargeChunk(rep) => {
            let mut list = column![
                text(format!(
                    "{} ({}) vs {} ({})",
                    dv.left_label,
                    format_bytes(rep.left_bytes),
                    dv.right_label,
                    format_bytes(rep.right_bytes),
                ))
                .size(12.5)
                .color(p.text_primary),
            ]
            .spacing(6);

            if rep.changed_ranges.is_empty() {
                list = list.push(
                    text("64 KiB 分块 BLAKE3 哈希校验：两份大文件逐字节完全一致 ✓")
                        .size(13)
                        .color(p.accent),
                );
            } else {
                for r in rep.changed_ranges.iter().take(500) {
                    let tag = match r.kind {
                        ChunkDiffKind::Modified => "已修改区间",
                        ChunkDiffKind::OnlyInLeft => "仅左侧存在",
                        ChunkDiffKind::OnlyInRight => "仅右侧存在",
                    };
                    list = list.push(
                        container(
                            text(format!(
                                "[{tag}] 字节 {} .. {} ({})",
                                r.start_byte,
                                r.end_byte,
                                format_bytes(r.end_byte.saturating_sub(r.start_byte))
                            ))
                            .font(Font::MONOSPACE)
                            .size(12.5)
                            .color(p.warning_border),
                        )
                        .style(theme::surface(p.panel_bg, p.border, 1.0))
                        .padding([5, 10])
                        .width(Fill),
                    );
                }
            }
            scrollable(container(list).padding(14))
                .style(theme::custom_scrollable(p))
                .width(Fill)
                .height(Fill)
                .into()
        }
    };

    column![
        container(header)
            .style(theme::flat_surface(p.panel_bg))
            .padding([6, 14])
            .width(Fill),
        h_divider(p),
        body,
    ]
    .width(Fill)
    .height(Fill)
    .into()
}

pub fn markdown_preview_pane(state: &AppState, p: Palette) -> Element<'_, Message> {
    let md_theme = if state.config.theme.is_dark() {
        Theme::Dark
    } else {
        Theme::Light
    };
    let header = container(
        row![
            text("Markdown 实时预览").size(12).color(p.accent),
            Space::new().width(Fill),
            button(text("×").size(13).color(p.text_muted))
                .padding([2, 7])
                .style(theme::ghost_button(p))
                .on_press(Message::ToggleMarkdownPreview),
        ]
        .align_y(Alignment::Center),
    )
    .style(theme::flat_surface(p.panel_bg))
    .padding([5, 12])
    .width(Fill);

    let preview = scrollable(
        container(
            markdown::view(state.markdown_preview.items(), md_theme)
                .map(Message::MarkdownLinkClicked),
        )
        .padding(18)
        .width(Fill),
    )
    .style(theme::custom_scrollable(p))
    .width(Fill)
    .height(Fill);

    column![
        header,
        h_divider(p),
        container(preview)
            .style(theme::flat_surface(p.panel_bg))
            .width(Fill)
            .height(Fill),
    ]
    .width(Fill)
    .height(Fill)
    .into()
}
