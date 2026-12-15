use crate::state::{AppState, Message, SidebarMode, folder_search_input_id};
use crate::theme::{self, Palette};
use crate::ui::{format_bytes, h_divider};
use iced::widget::{Space, button, column, container, row, scrollable, text, text_input};
use iced::{Alignment, Element, Fill, Length};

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
            let mut list = column![].spacing(1);
            if state.workspace_tree.is_empty() {
                list = list.push(
                    button(text("点击选择文件夹...").size(12).color(p.accent))
                        .padding([6, 8])
                        .style(theme::ghost_button(p))
                        .on_press(Message::OpenFolderDialog),
                );
            } else {
                for entry in &state.workspace_tree {
                    if state.is_entry_hidden_by_collapse(entry) {
                        continue;
                    }
                    let indent = "  ".repeat(entry.depth);
                    if entry.is_dir {
                        let collapsed = state.collapsed_dirs.contains(&entry.path);
                        let chev = if collapsed { "▸ " } else { "▾ " };
                        let label = format!("{indent}{chev}{}", entry.name);
                        list = list.push(
                            button(
                                text(label)
                                    .size(12)
                                    .color(p.text_muted)
                                    .wrapping(text::Wrapping::None),
                            )
                            .width(Fill)
                            .padding([3, 6])
                            .style(theme::ghost_button(p))
                            .on_press(Message::ToggleDirCollapsed(entry.path.clone())),
                        );
                    } else {
                        let label = format!("{indent}  {}", entry.name);
                        list = list.push(
                            button(
                                text(label)
                                    .size(12)
                                    .color(p.text_primary)
                                    .wrapping(text::Wrapping::None),
                            )
                            .width(Fill)
                            .padding([3, 6])
                            .style(theme::ghost_button(p))
                            .on_press(Message::OpenPath(entry.path.clone())),
                        );
                    }
                }
            }
            scrollable(list)
                .style(theme::custom_scrollable(p))
                .height(Fill)
                .into()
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

            let mut hits_col = column![].spacing(3);
            for hit in state.folder_search_hits.iter().take(150) {
                let fname = hit
                    .path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("file");
                hits_col = hits_col.push(
                    button(
                        column![
                            text(format!("{fname}:{}", hit.line_number))
                                .size(11.5)
                                .color(p.accent),
                            text(&hit.preview).size(11.5).color(p.text_muted),
                        ]
                        .spacing(1),
                    )
                    .width(Fill)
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
