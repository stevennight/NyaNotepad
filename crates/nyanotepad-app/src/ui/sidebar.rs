use crate::editor_widget::editor_font;
use crate::icons;
use crate::state::{AppState, Message, SidebarMode, folder_search_input_id, fuzzy_score};
use crate::theme::{self, Palette};
use crate::ui::{format_bytes, h_divider};
use iced::widget::{Space, button, column, container, row, scrollable, text, text_input};
use iced::{Alignment, Element, Fill, Length, Padding, Pixels};

pub fn sidebar_panel(state: &AppState, p: Palette) -> Element<'_, Message> {
    let header_title = match state.sidebar_mode {
        SidebarMode::Files => "资源管理器",
        SidebarMode::FolderSearch => "文件夹搜索",
        SidebarMode::History => "历史存档点",
        SidebarMode::Outline => "Markdown 大纲",
    };

    let mut header = row![text(header_title).size(12).color(p.text_muted), Space::new().width(Fill)]
        .spacing(4)
        .align_y(Alignment::Center);

    if state.sidebar_mode == SidebarMode::Files && state.workspace_root.is_some() {
        header = header.push(
            button(text("刷新").size(11).color(p.text_muted))
                .padding([2, 6])
                .style(theme::ghost_button(p))
                .on_press(Message::RefreshWorkspace),
        );
    }
    header = header.push(
        button(text("换目录").size(11).color(p.text_muted))
            .padding([2, 6])
            .style(theme::ghost_button(p))
            .on_press(Message::OpenFolderDialog),
    );

    let root_label = state
        .workspace_root
        .as_ref()
        .and_then(|d| d.file_name().and_then(|s| s.to_str()))
        .unwrap_or("未打开文件夹");

    let content: Element<'_, Message> = match state.sidebar_mode {
        SidebarMode::Files => {
            if state.workspace_tree.is_empty() {
                let list = column![
                    button(text("点击选择文件夹...").size(12).color(p.accent))
                        .padding([6, 8])
                        .style(theme::ghost_button(p))
                        .on_press(Message::OpenFolderDialog),
                ]
                .spacing(2);
                scrollable(list)
                    .style(theme::custom_scrollable(p))
                    .height(Fill)
                    .into()
            } else {
                let active_path = state.active_tab().and_then(|t| t.doc.path());
                let q = state.sidebar_filter.trim().to_ascii_lowercase();
                let mut list = column![].spacing(1);

                if q.is_empty() {
                    for entry in &state.workspace_tree {
                        if state.is_entry_hidden_by_collapse(entry) {
                            continue;
                        }
                        let indent_px = (entry.depth as f32) * 12.0;
                        if entry.is_dir {
                            let collapsed = state.collapsed_dirs.contains(&entry.path);
                            let chev = if collapsed { "▸" } else { "▾" };
                            let row_el = row![
                                Space::new().width(Length::Fixed(indent_px)),
                                text(chev).size(11).color(p.text_muted),
                                icons::files(12.5, p.text_muted),
                                text(&entry.name)
                                    .size(12)
                                    .color(p.text_muted)
                                    .wrapping(text::Wrapping::None),
                            ]
                            .spacing(5)
                            .align_y(Alignment::Center);

                            list = list.push(
                                button(row_el)
                                    .width(Fill)
                                    .padding([3, 6])
                                    .style(theme::ghost_button(p))
                                    .on_press(Message::ToggleDirCollapsed(entry.path.clone())),
                            );
                        } else {
                            let is_active = active_path.is_some_and(|ap| ap == entry.path.as_path());
                            let ext = entry
                                .path
                                .extension()
                                .and_then(|e| e.to_str())
                                .unwrap_or("");
                            let icon_col = icons::file_type_color(ext, p.text_muted);
                            let row_el = row![
                                Space::new().width(Length::Fixed(indent_px + 10.0)),
                                icons::file(12.5, icon_col),
                                text(&entry.name)
                                    .size(12)
                                    .color(if is_active { p.accent } else { p.text_primary })
                                    .wrapping(text::Wrapping::None),
                            ]
                            .spacing(5)
                            .align_y(Alignment::Center);

                            list = list.push(
                                button(row_el)
                                    .width(Fill)
                                    .padding([3, 6])
                                    .style(theme::rail_button(p, is_active))
                                    .on_press(Message::OpenPath(entry.path.clone())),
                            );
                        }
                    }
                } else {
                    let mut matched: Vec<(i32, &nyanotepad_core::search::TreeEntry)> = state
                        .workspace_tree
                        .iter()
                        .filter(|e| !e.is_dir)
                        .filter_map(|e| {
                            let name_l = e.name.to_ascii_lowercase();
                            let rel_l = state
                                .workspace_root
                                .as_ref()
                                .and_then(|r| e.path.strip_prefix(r).ok())
                                .map(|p| p.to_string_lossy().to_ascii_lowercase())
                                .unwrap_or_else(|| name_l.clone());
                            let score = fuzzy_score(&q, &name_l)
                                .map(|s| s + 50)
                                .or_else(|| fuzzy_score(&q, &rel_l))?;
                            Some((score, e))
                        })
                        .collect();
                    matched.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));

                    if matched.is_empty() {
                        list = list.push(
                            container(text("未找到匹配文件").size(11.5).color(p.text_muted))
                                .padding([8, 6]),
                        );
                    } else {
                        for (_, entry) in matched.into_iter().take(120) {
                            let is_active = active_path.is_some_and(|ap| ap == entry.path.as_path());
                            let ext = entry
                                .path
                                .extension()
                                .and_then(|e| e.to_str())
                                .unwrap_or("");
                            let icon_col = icons::file_type_color(ext, p.text_muted);
                            let rel_parent = state
                                .workspace_root
                                .as_ref()
                                .and_then(|r| entry.path.strip_prefix(r).ok())
                                .and_then(|rel| rel.parent())
                                .map(|par| par.to_string_lossy().into_owned())
                                .unwrap_or_default();

                            let mut text_col = column![
                                text(&entry.name)
                                    .size(12)
                                    .color(if is_active { p.accent } else { p.text_primary })
                                    .wrapping(text::Wrapping::None),
                            ]
                            .spacing(0);
                            if !rel_parent.is_empty() {
                                text_col = text_col.push(
                                    text(rel_parent)
                                        .size(10.5)
                                        .color(p.text_muted)
                                        .wrapping(text::Wrapping::None),
                                );
                            }

                            let row_el = row![icons::file(12.5, icon_col), text_col]
                                .spacing(6)
                                .align_y(Alignment::Center);

                            list = list.push(
                                button(row_el)
                                    .width(Fill)
                                    .padding([3, 6])
                                    .style(theme::rail_button(p, is_active))
                                    .on_press(Message::OpenPath(entry.path.clone())),
                            );
                        }
                    }
                }

                let mut filter_row = row![
                    text_input("过滤文件名...", &state.sidebar_filter)
                        .on_input(Message::SidebarFilterChanged)
                        .style(theme::custom_input(p))
                        .size(11.5)
                        .padding([4, 8]),
                ]
                .spacing(4)
                .align_y(Alignment::Center);

                if !state.sidebar_filter.is_empty() {
                    filter_row = filter_row.push(
                        button(text("×").size(12).color(p.text_muted))
                            .padding([3, 7])
                            .style(theme::ghost_button(p))
                            .on_press(Message::SidebarFilterChanged(String::new())),
                    );
                }

                column![
                    filter_row,
                    scrollable(list)
                        .style(theme::custom_scrollable(p))
                        .height(Fill),
                ]
                .spacing(6)
                .height(Fill)
                .into()
            }
        }
        SidebarMode::FolderSearch => {
            let search_row = row![
                text_input("在文件夹中搜索...", &state.folder_search_query)
                    .id(folder_search_input_id())
                    .on_input(Message::FolderSearchQueryChanged)
                    .on_submit(Message::RunFolderSearch)
                    .style(theme::custom_input(p))
                    .size(12)
                    .padding([5, 8]),
                button(text(if state.is_folder_searching { "…" } else { "搜" }).size(11.5))
                    .padding([5, 9])
                    .style(theme::pill_toggle(p, true))
                    .on_press(Message::RunFolderSearch),
            ]
            .spacing(4);

            let code_font = editor_font(state.config.editor_font);
            let mut hits_col = column![]
                .spacing(3)
                .padding(Padding {
                    right: 10.0,
                    ..Padding::ZERO
                })
                .width(Fill);
            for hit in state.folder_search_hits.iter().take(150) {
                let fname = hit
                    .path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("file");
                hits_col = hits_col.push(
                    button(
                        column![
                            container(
                                text(format!("{fname}:{}", hit.line_number))
                                    .size(11.5)
                                    .line_height(text::LineHeight::Absolute(Pixels(16.0)))
                                    .color(p.accent)
                                    .wrapping(text::Wrapping::None),
                            )
                            .width(Fill)
                            .clip(true),
                            container(
                                text(&hit.preview)
                                    .font(code_font)
                                    .size(11.5)
                                    .line_height(text::LineHeight::Absolute(Pixels(16.0)))
                                    .color(p.text_muted)
                                    .wrapping(text::Wrapping::None),
                            )
                            .width(Fill)
                            .clip(true),
                        ]
                        .spacing(2)
                        .width(Fill),
                    )
                    .width(Fill)
                    .clip(true)
                    .padding([4, 6])
                    .style(theme::ghost_button(p))
                    .on_press(Message::OpenFolderHit(
                        hit.path.clone(),
                        hit.byte_offset,
                        hit.line_number,
                    )),
                );
            }

            column![
                search_row,
                text(&state.folder_search_summary).size(11).color(p.text_muted),
                scrollable(hits_col)
                    .style(theme::custom_scrollable(p))
                    .height(Fill),
            ]
            .spacing(6)
            .height(Fill)
            .into()
        }
        SidebarMode::History => {
            let create_row = row![
                text_input("存档备注（可选）...", &state.checkpoint_label_input)
                    .on_input(Message::CheckpointLabelChanged)
                    .on_submit(Message::CreateManualCheckpoint)
                    .style(theme::custom_input(p))
                    .size(12)
                    .padding([5, 7]),
                button(text("+ 存档").size(11.5))
                    .padding([5, 8])
                    .style(theme::pill_toggle(p, true))
                    .on_press(Message::CreateManualCheckpoint),
            ]
            .spacing(4);

            let mut list = column![].spacing(5);
            if state.checkpoints.is_empty() {
                list = list.push(
                    text("暂无历史存档点。点击「+ 存档」或执行保存将自动留存增量节点。")
                        .size(11.5)
                        .color(p.text_muted),
                );
            } else {
                for (idx, cp) in state.checkpoints.iter().enumerate() {
                    let badge = if cp.is_manual { "★ 手动" } else { "自动" };
                    list = list.push(
                        container(
                            column![
                                row![
                                    text(format!("[{badge}] {}", cp.label))
                                        .size(12)
                                        .color(p.text_primary),
                                    Space::new().width(Fill),
                                    text(format_bytes(cp.byte_len as u64))
                                        .size(11)
                                        .color(p.text_muted),
                                ],
                                row![
                                    button(text("对比当前").size(11))
                                        .padding([2, 7])
                                        .style(theme::pill_toggle(p, false))
                                        .on_press(Message::CompareWithCheckpoint(idx)),
                                    button(text("恢复到此点").size(11))
                                        .padding([2, 7])
                                        .style(theme::pill_toggle(p, true))
                                        .on_press(Message::RestoreCheckpoint(idx)),
                                ]
                                .spacing(6),
                            ]
                            .spacing(4),
                        )
                        .style(theme::surface(p.panel_bg, p.border, 1.0))
                        .padding(7)
                        .width(Fill),
                    );
                }
            }

            column![
                create_row,
                text(format!("共 {} 个节点（手动点永久保护）", state.checkpoints.len()))
                    .size(11)
                    .color(p.text_muted),
                scrollable(list)
                    .style(theme::custom_scrollable(p))
                    .height(Fill),
            ]
            .spacing(6)
            .height(Fill)
            .into()
        }
        SidebarMode::Outline => {
            let mut list = column![].spacing(2);
            if state.markdown_outline.is_empty() {
                list = list.push(
                    text("当前文档未检测到 Markdown 标题（# ～ ######）。")
                        .size(11.5)
                        .color(p.text_muted),
                );
            } else {
                for h in &state.markdown_outline {
                    let indent = "  ".repeat(h.level.saturating_sub(1) as usize);
                    list = list.push(
                        button(
                            row![
                                text(format!("{indent}H{} {}", h.level, h.title))
                                    .size(12)
                                    .color(p.text_primary),
                                Space::new().width(Fill),
                                text(format!("L{}", h.line_number))
                                    .size(11)
                                    .color(p.text_muted),
                            ]
                            .align_y(Alignment::Center),
                        )
                        .style(theme::ghost_button(p))
                        .padding([3, 6])
                        .width(Fill)
                        .on_press(Message::JumpToLine(h.line_number as u64)),
                    );
                }
            }
            column![
                text(format!("{} 个标题", state.markdown_outline.len()))
                    .size(11)
                    .color(p.text_muted),
                scrollable(list)
                    .style(theme::custom_scrollable(p))
                    .height(Fill),
            ]
            .spacing(6)
            .height(Fill)
            .into()
        }
    };

    container(
        column![
            header,
            text(root_label)
                .size(11)
                .color(p.accent)
                .wrapping(text::Wrapping::None),
            h_divider(p),
            content,
        ]
        .spacing(6)
        .width(Fill)
        .height(Fill),
    )
    .style(theme::flat_surface(p.sidebar_bg))
    .padding(10)
    .width(Length::Fixed(state.config.sidebar_width.clamp(170.0, 520.0)))
    .height(Fill)
    .into()
}
