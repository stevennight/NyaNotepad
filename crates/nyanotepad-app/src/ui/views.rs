use crate::editor_widget::{VirtualCodeEditor, editor_font};
use crate::state::{
    AppState, DiffJumpSide, DiffPayload, DiffViewState, Message, PaneTarget, primary_editor_id,
    split_editor_id,
};
use crate::theme::{self, Palette};
use crate::ui::{format_bytes, h_divider};
use iced::widget::{Space, button, column, container, markdown, row, scrollable, text};
use iced::{Alignment, Element, Fill, Font, Length, Pixels, Theme};
use nyanotepad_core::diff::{ChunkDiffKind, DiffLine, DiffLineKind, LargeDiffStrategy};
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

fn render_diff_line<'a>(
    line: &'a DiffLine,
    left_base_line: Option<u64>,
    right_base_line: Option<u64>,
    show_relative_if_no_base: bool,
    p: Palette,
    code_font: Font,
) -> Element<'a, Message> {
    let lh = text::LineHeight::Absolute(Pixels(19.0));
    let (prefix, bg, fg) = match line.kind {
        DiffLineKind::Added => ("+", p.diff_add_bg, p.diff_add_fg),
        DiffLineKind::Removed => ("-", p.diff_del_bg, p.diff_del_fg),
        DiffLineKind::Equal => (" ", p.editor_bg, p.text_muted),
    };
    let lno = line
        .left_line
        .and_then(|n| match left_base_line {
            Some(base) => Some((base + n as u64 - 1).to_string()),
            None if show_relative_if_no_base => Some(n.to_string()),
            None => None,
        })
        .unwrap_or_default();
    let rno = line
        .right_line
        .and_then(|n| match right_base_line {
            Some(base) => Some((base + n as u64 - 1).to_string()),
            None if show_relative_if_no_base => Some(n.to_string()),
            None => None,
        })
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
        .width(Length::Fixed(56.0))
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
        .width(Length::Fixed(56.0))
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

    container(row_el)
        .style(theme::flat_surface(bg))
        .padding([2, 12])
        .width(Fill)
        .into()
}

pub fn diff_view_panel(
    dv: &DiffViewState,
    p: Palette,
    font_pref: EditorFontPreference,
) -> Element<'_, Message> {
    let summary = match &dv.payload {
        DiffPayload::Loading { .. } => "正在后台比对…".to_string(),
        DiffPayload::Text(rep) => {
            let trunc = if rep.truncated { "（已限流）" } else { "" };
            format!("+{} / -{} 行{}", rep.added_count, rep.removed_count, trunc)
        }
        DiffPayload::LargeChunk(rep) => {
            let strategy = match rep.strategy {
                LargeDiffStrategy::PieceTableDirtyRegions => "脏区快速对比",
                LargeDiffStrategy::StreamingChunked => "流式分块对比",
            };
            let trunc = if rep.truncated { "（已限流）" } else { "" };
            let timing = dv
                .elapsed_ms
                .map(|ms| format!(" · {ms:.1} ms"))
                .unwrap_or_default();
            format!(
                "{strategy} · 总块 {} · 相同块 {} · 差异区间 {} 处{trunc}{timing}",
                rep.total_chunks,
                rep.identical_chunks,
                rep.changed_ranges.len()
            )
        }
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
        DiffPayload::Loading { detail } => container(
            column![
                text(detail).size(13).color(p.text_primary),
                text("大文件差异计算在后台线程执行，内存受限且不会阻塞编辑。")
                    .size(11.5)
                    .color(p.text_muted),
            ]
            .spacing(6),
        )
        .padding(18)
        .width(Fill)
        .height(Fill)
        .into(),
        DiffPayload::Text(rep) => {
            let mut lines_col = column![].spacing(1).width(Fill);
            if rep.lines.is_empty() {
                lines_col = lines_col.push(
                    container(text("两侧内容完全一致，没有差异 ✓").size(13).color(p.accent))
                        .padding(16),
                );
            } else {
                for line in rep.lines.iter().take(1500) {
                    lines_col = lines_col.push(render_diff_line(
                        line,
                        None,
                        None,
                        true,
                        p,
                        code_font,
                    ));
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
            .spacing(10)
            .width(Fill);

            if rep.external_disk_changed {
                let warn_msg = if rep.in_place_external_warning {
                    "⚠ 磁盘文件在打开后已被外部程序原地修改：下方展示磁盘最新内容与内存未保存编辑的差异；未编辑区域直接读取磁盘最新字节。"
                } else {
                    "⚠ 磁盘文件在打开后已被外部程序替换，下方展示磁盘最新版本与当前编辑态的综合差异。"
                };
                list = list.push(
                    container(text(warn_msg).size(12).color(p.warning_border))
                        .style(theme::surface(p.warning_bg, p.warning_border, 1.0))
                        .padding([8, 12])
                        .width(Fill),
                );
            }

            if rep.changed_ranges.is_empty() {
                let empty_msg = if rep.external_disk_changed && rep.in_place_external_warning {
                    "磁盘文件已被外部程序原地修改；当前编辑器没有额外的未保存字节差异。"
                } else {
                    "两侧内容逐字节完全一致，没有差异 ✓"
                };
                let empty_color = if rep.external_disk_changed {
                    p.warning_border
                } else {
                    p.accent
                };
                list = list.push(text(empty_msg).size(13).color(empty_color));
            } else {
                let mut total_rendered_lines = 0usize;
                for (idx, r) in rep.changed_ranges.iter().take(200).enumerate() {
                    let (tag, tag_color) = match r.kind {
                        ChunkDiffKind::Modified => ("已修改", p.warning_border),
                        ChunkDiffKind::OnlyInLeft => ("仅左侧 / 已删除", p.diff_del_fg),
                        ChunkDiffKind::OnlyInRight => ("仅右侧 / 新增", p.diff_add_fg),
                    };

                    let left_len = r.left_end.saturating_sub(r.left_start);
                    let right_len = r.right_end.saturating_sub(r.right_start);
                    let line_hint = match (r.left_start_line, r.right_start_line) {
                        (Some(l), Some(rl)) => format!(" · 第 {l} / {rl} 行附近"),
                        (None, Some(rl)) => format!(" · 右侧第 {rl} 行附近"),
                        (Some(l), None) => format!(" · 左侧第 {l} 行附近"),
                        (None, None) => String::new(),
                    };

                    let mut hunk_hdr = row![
                        text(format!("#{} [{tag}]", idx + 1))
                            .font(Font::MONOSPACE)
                            .size(12)
                            .color(tag_color),
                        text(format!(
                            "{}: {}..{} ({}) → {}: {}..{} ({}){}",
                            dv.left_label,
                            r.left_start,
                            r.left_end,
                            format_bytes(left_len),
                            dv.right_label,
                            r.right_start,
                            r.right_end,
                            format_bytes(right_len),
                            line_hint,
                        ))
                        .font(Font::MONOSPACE)
                        .size(11.5)
                        .color(p.text_muted),
                        Space::new().width(Fill),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center)
                    .width(Fill);

                    let jump_target = match dv.jump_side {
                        DiffJumpSide::RightInTarget => Some((r.right_start, right_len as usize)),
                        DiffJumpSide::LeftInTarget => Some((r.left_start, left_len as usize)),
                        DiffJumpSide::None => None,
                    };
                    if let Some((byte_offset, byte_len)) = jump_target {
                        hunk_hdr = hunk_hdr.push(
                            button(text("定位到编辑器").size(11).color(p.accent))
                                .padding([2, 8])
                                .style(theme::ghost_button(p))
                                .on_press(Message::JumpToDiffByte {
                                    byte_offset,
                                    byte_len,
                                }),
                        );
                    }

                    let mut hunk_col = column![
                        container(hunk_hdr)
                            .style(theme::flat_surface(p.panel_bg))
                            .padding([6, 10])
                            .width(Fill),
                    ]
                    .spacing(1)
                    .width(Fill);

                    if let Some(preview) = &r.preview {
                        if preview.lines.is_empty() {
                            hunk_col = hunk_col.push(
                                container(
                                    text("（该区间仅包含换行符或不可见字节变化）")
                                        .size(11.5)
                                        .color(p.text_muted),
                                )
                                .padding([6, 12]),
                            );
                        } else if total_rendered_lines < 1500 {
                            let budget = (1500 - total_rendered_lines).min(120);
                            let mut shown = 0usize;
                            for line in preview.lines.iter().take(budget) {
                                hunk_col = hunk_col.push(render_diff_line(
                                    line,
                                    r.left_start_line,
                                    r.right_start_line,
                                    false,
                                    p,
                                    code_font,
                                ));
                                shown += 1;
                            }
                            total_rendered_lines += shown;
                            if preview.truncated || preview.lines.len() > shown {
                                hunk_col = hunk_col.push(
                                    container(
                                        text("…（该差异区间内容较多，已截断预览，可点击“定位到编辑器”查看全文）")
                                            .size(11)
                                            .color(p.text_muted),
                                    )
                                    .padding([4, 12]),
                                );
                            }
                        } else {
                            hunk_col = hunk_col.push(
                                container(
                                    text("（已达到行预览上限，可点击“定位到编辑器”跳转查看）")
                                        .size(11)
                                        .color(p.text_muted),
                                )
                                .padding([6, 12]),
                            );
                        }
                    } else {
                        hunk_col = hunk_col.push(
                            container(
                                text("（超出前 64 处局部行预览上限，可点击“定位到编辑器”跳转查看）")
                                    .size(11)
                                    .color(p.text_muted),
                            )
                            .padding([6, 12]),
                        );
                    }

                    list = list.push(
                        container(hunk_col)
                            .style(theme::surface(p.editor_bg, p.border, 1.0))
                            .width(Fill),
                    );
                }

                if rep.changed_ranges.len() > 200 || rep.truncated {
                    list = list.push(
                        text(format!(
                            "提示：当前共检测到 {} 处差异区间{}，仅展示前 200 处以保持界面流畅。",
                            rep.changed_ranges.len(),
                            if rep.truncated { "（扫描已限流）" } else { "" }
                        ))
                        .size(11.5)
                        .color(p.text_muted),
                    );
                }
            }
            scrollable(container(list).padding(14).width(Fill))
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
