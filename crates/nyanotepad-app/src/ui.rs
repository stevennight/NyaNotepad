use crate::icons;
use crate::state::{
    AppState, DiffPayload, DiffViewState, Message, PendingModal, SidebarMode, TabViewMode,
    editor_scroll_id,
};
use crate::theme::{self, Palette};
use iced::highlighter;
use iced::widget::{
    Space, button, center, column, container, markdown, row, rule, scrollable, stack, text,
    text_editor, text_input, vertical_slider,
};
use iced::{Alignment, Element, Fill, Font, Length, Pixels, Theme};
use nyanotepad_core::diff::{ChunkDiffKind, DiffLineKind};
use nyanotepad_core::session::ThemePreference;

pub fn view(state: &AppState) -> Element<'_, Message> {
    let p = Palette::for_pref(state.config.theme);

    // Right side of the Activity Rail: Tab Bar + Breadcrumbs + Optional Toolbar/Banners + Workspace
    let mut right_col = column![tab_bar(state, p), h_divider(p), breadcrumbs_bar(state, p), h_divider(p)]
        .spacing(0)
        .width(Fill)
        .height(Fill);

    if state.config.show_compact_toolbar {
        right_col = right_col.push(compact_toolbar(state, p));
        right_col = right_col.push(h_divider(p));
    }

    if let Some(hovered) = &state.hovered_file {
        let name = hovered
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("文件");
        right_col = right_col.push(
            container(text(format!("松开鼠标即可打开: {name}")).size(12.5).color(p.accent))
                .style(theme::flat_surface(p.panel_bg))
                .padding([7, 14])
                .width(Fill),
        );
        right_col = right_col.push(h_divider(p));
    }

    if let Some(tab) = state.active_tab()
        && tab.external_change_pending
    {
        right_col = right_col.push(external_change_banner(p));
        right_col = right_col.push(h_divider(p));
    }

    if let Some(modal) = &state.pending_modal {
        right_col = right_col.push(confirm_modal(state, modal, p));
        right_col = right_col.push(h_divider(p));
    }

    // Center editor column (Find bar + Main Editor / Split / MD Preview / Diff + Search Results)
    let mut editor_col = column![].spacing(0).width(Fill).height(Fill);

    if state.show_find_bar {
        editor_col = editor_col.push(find_replace_bar(state, p));
        editor_col = editor_col.push(h_divider(p));
    }

    if let Some(dv) = &state.diff_view {
        editor_col = editor_col.push(diff_view_panel(dv, p));
    } else if state.show_markdown_preview {
        let left_pane = container(main_editor_area(state, p))
            .width(Length::FillPortion(1))
            .height(Fill);
        let right_pane = container(markdown_preview_pane(state, p))
            .width(Length::FillPortion(1))
            .height(Fill);
        editor_col = editor_col.push(
            row![left_pane, v_divider(p), right_pane]
                .spacing(0)
                .width(Fill)
                .height(Fill),
        );
    } else if let Some(split_idx) = state.split_tab {
        let left_pane = container(main_editor_area(state, p))
            .width(Length::FillPortion(1))
            .height(Fill);
        let right_pane = container(secondary_split_pane(state, split_idx, p))
            .width(Length::FillPortion(1))
            .height(Fill);
        editor_col = editor_col.push(
            row![left_pane, v_divider(p), right_pane]
                .spacing(0)
                .width(Fill)
                .height(Fill),
        );
    } else {
        editor_col = editor_col.push(main_editor_area(state, p));
    }

    if state.show_find_bar && !state.find_matches.is_empty() {
        editor_col = editor_col.push(h_divider(p));
        editor_col = editor_col.push(search_results_panel(state, p));
    }

    let workspace: Element<'_, Message> = if state.show_sidebar {
        row![sidebar_panel(state, p), v_divider(p), editor_col]
            .spacing(0)
            .width(Fill)
            .height(Fill)
            .into()
    } else {
        editor_col.into()
    };

    right_col = right_col.push(workspace);

    // Top shell: [Left Activity Rail] | [Right Workspace]
    let main_shell = row![activity_rail(state, p), v_divider(p), right_col]
        .spacing(0)
        .width(Fill)
        .height(Fill);

    let full_window = column![main_shell, h_divider(p), status_bar(state, p)]
        .spacing(0)
        .width(Fill)
        .height(Fill);

    let base = container(full_window)
        .style(theme::flat_surface(p.editor_bg))
        .width(Fill)
        .height(Fill);

    if state.show_command_palette {
        stack![base, floating_overlay(command_palette(state, p))].into()
    } else if state.show_settings {
        stack![base, floating_overlay(settings_panel(state, p))].into()
    } else if state.show_goto_line {
        stack![base, floating_overlay(goto_line_modal(state, p))].into()
    } else {
        base.into()
    }
}

fn h_divider<'a>(p: Palette) -> Element<'a, Message> {
    rule::horizontal(1).style(theme::hairline_rule(p)).into()
}

fn v_divider<'a>(p: Palette) -> Element<'a, Message> {
    rule::vertical(1).style(theme::hairline_rule(p)).into()
}

fn floating_overlay<'a>(content: Element<'a, Message>) -> Element<'a, Message> {
    container(center(content))
        .style(theme::modal_backdrop())
        .width(Fill)
        .height(Fill)
        .padding(32)
        .into()
}

/// Slim 44px Zed/VSCode-style left icon rail with crisp vector SVG icons.
fn activity_rail(state: &AppState, p: Palette) -> Element<'_, Message> {
    let files_active = state.show_sidebar && state.sidebar_mode == SidebarMode::Files;
    let search_active = state.show_sidebar && state.sidebar_mode == SidebarMode::FolderSearch;
    let history_active = state.show_sidebar && state.sidebar_mode == SidebarMode::History;
    let outline_active = state.show_sidebar && state.sidebar_mode == SidebarMode::Outline;

    let rail_icon = |icon: iced::widget::Svg<'static>, active: bool, msg: Message| {
        button(center(icon))
            .width(Length::Fixed(32.0))
            .height(Length::Fixed(32.0))
            .padding(0)
            .style(theme::rail_button(p, active))
            .on_press(msg)
    };

    let c = |active: bool| if active { p.accent } else { p.text_muted };

    container(
        column![
            rail_icon(
                icons::files(16.0, c(files_active)),
                files_active,
                if files_active {
                    Message::ToggleSidebar
                } else {
                    Message::SwitchSidebarMode(SidebarMode::Files)
                }
            ),
            rail_icon(
                icons::search(16.0, c(search_active)),
                search_active,
                if search_active {
                    Message::ToggleSidebar
                } else {
                    Message::OpenFolderSearch
                }
            ),
            rail_icon(
                icons::history(16.0, c(history_active)),
                history_active,
                if history_active {
                    Message::ToggleSidebar
                } else {
                    Message::OpenHistorySidebar
                }
            ),
            rail_icon(
                icons::outline(16.0, c(outline_active)),
                outline_active,
                if outline_active {
                    Message::ToggleSidebar
                } else {
                    Message::OpenMarkdownOutline
                }
            ),
            Space::new().height(Fill),
            rail_icon(
                icons::command(16.0, c(state.show_command_palette)),
                state.show_command_palette,
                Message::ToggleCommandPalette
            ),
            rail_icon(
                icons::settings(16.0, c(state.show_settings)),
                state.show_settings,
                Message::ToggleSettings
            ),
        ]
        .spacing(6)
        .align_x(Alignment::Center)
        .height(Fill),
    )
    .style(theme::flat_surface(p.rail_bg))
    .padding([8, 6])
    .width(Length::Fixed(44.0))
    .height(Fill)
    .into()
}

fn breadcrumbs_bar(state: &AppState, p: Palette) -> Element<'_, Message> {
    let crumb_text = if let Some(tab) = state.active_tab() {
        if let Some(path) = tab.doc.path() {
            let comps: Vec<String> = path
                .components()
                .rev()
                .take(5)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            comps.join("  ›  ")
        } else {
            format!("草稿工作区  ›  {}", tab.title)
        }
    } else {
        "NyaNotepad".into()
    };

    container(
        row![
            text(crumb_text).size(11.5).color(p.text_muted),
            Space::new().width(Fill),
        ]
        .align_y(Alignment::Center),
    )
    .style(theme::flat_surface(p.editor_bg))
    .padding([4, 14])
    .width(Fill)
    .into()
}

fn tab_bar(state: &AppState, p: Palette) -> Element<'_, Message> {
    let mut tabs_row = row![].spacing(4).align_y(Alignment::Center);

    for (idx, tab) in state.tabs.iter().enumerate() {
        let is_active = idx == state.active_tab;
        let dirty_dot = if tab.dirty { "● " } else { "" };
        let label = format!("{dirty_dot}{}", tab.title);
        let icon_color = icons::file_type_color(tab.syntax_extension(), p.text_muted);

        let item = container(
            row![
                button(
                    row![
                        icons::file(13.0, icon_color),
                        text(label).size(12.5),
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                )
                .padding([5, 8])
                .style(theme::tab_label_button(p, is_active))
                .on_press(Message::SelectTab(idx)),
                button(center(icons::close(11.0, p.text_muted)))
                    .width(Length::Fixed(20.0))
                    .height(Length::Fixed(20.0))
                    .padding(0)
                    .style(theme::ghost_button(p))
                    .on_press(Message::RequestCloseTab(idx)),
            ]
            .spacing(2)
            .align_y(Alignment::Center),
        )
        .style(theme::tab_container(p, is_active))
        .padding([1, 4]);

        tabs_row = tabs_row.push(item);
    }

    tabs_row = tabs_row.push(
        button(center(icons::plus(14.0, p.text_muted)))
            .width(Length::Fixed(26.0))
            .height(Length::Fixed(26.0))
            .padding(0)
            .style(theme::ghost_button(p))
            .on_press(Message::NewTab),
    );

    let tabs_scroll = scrollable(tabs_row)
        .style(theme::custom_scrollable(p))
        .direction(scrollable::Direction::Horizontal(
            scrollable::Scrollbar::new().width(3).scroller_width(3),
        ));

    // Crisp icon-only right-side actions (Zed/VSCode style)
    let is_md = state.active_tab().is_some_and(|t| t.is_markdown());
    let icon_btn = |svg_el: iced::widget::Svg<'static>, active: bool, msg: Message| {
        button(center(svg_el))
            .width(Length::Fixed(28.0))
            .height(Length::Fixed(26.0))
            .padding(0)
            .style(theme::rail_button(p, active))
            .on_press(msg)
    };
    let c = |active: bool| if active { p.accent } else { p.text_muted };

    let mut actions = row![].spacing(4).align_y(Alignment::Center);

    if is_md || state.show_markdown_preview {
        actions = actions.push(icon_btn(
            icons::preview(15.0, c(state.show_markdown_preview)),
            state.show_markdown_preview,
            Message::ToggleMarkdownPreview,
        ));
    }

    actions = actions
        .push(icon_btn(
            icons::search(14.5, c(state.show_find_bar)),
            state.show_find_bar,
            Message::OpenFindBar(false),
        ))
        .push(icon_btn(
            icons::split(15.0, c(state.split_tab.is_some())),
            state.split_tab.is_some(),
            Message::ToggleSplitView,
        ))
        .push(icon_btn(
            icons::diff(15.0, c(state.diff_view.is_some())),
            state.diff_view.is_some(),
            Message::CompareActiveWithDisk,
        ))
        .push(icon_btn(
            icons::open(15.0, p.text_muted),
            false,
            Message::OpenFileDialog,
        ))
        .push(icon_btn(
            icons::save(15.0, p.text_muted),
            false,
            Message::SaveActive,
        ));

    container(
        row![tabs_scroll.width(Fill), actions]
            .spacing(10)
            .align_y(Alignment::Center),
    )
    .style(theme::flat_surface(p.tab_bar_bg))
    .padding([5, 10])
    .width(Fill)
    .into()
}

fn compact_toolbar(state: &AppState, p: Palette) -> Element<'_, Message> {
    let wrap_label = if state.config.word_wrap {
        "换行: 开"
    } else {
        "换行: 关"
    };
    container(
        row![
            button(text("新建").size(11.5)).padding([3, 8]).style(theme::ghost_button(p)).on_press(Message::NewTab),
            button(text("打开文件").size(11.5)).padding([3, 8]).style(theme::ghost_button(p)).on_press(Message::OpenFileDialog),
            button(text("打开文件夹").size(11.5)).padding([3, 8]).style(theme::ghost_button(p)).on_press(Message::OpenFolderDialog),
            button(text("保存").size(11.5)).padding([3, 8]).style(theme::ghost_button(p)).on_press(Message::SaveActive),
            button(text("查找替换").size(11.5)).padding([3, 8]).style(theme::ghost_button(p)).on_press(Message::OpenFindBar(true)),
            button(text(wrap_label).size(11.5)).padding([3, 8]).style(theme::ghost_button(p)).on_press(Message::ToggleWordWrap),
            button(text("切换主题").size(11.5)).padding([3, 8]).style(theme::ghost_button(p)).on_press(Message::ToggleTheme),
        ]
        .spacing(4),
    )
    .style(theme::flat_surface(p.panel_bg))
    .padding([4, 10])
    .width(Fill)
    .into()
}

fn find_replace_bar(state: &AppState, p: Palette) -> Element<'_, Message> {
    let match_info = if state.find_query.is_empty() {
        String::new()
    } else if state.find_matches.is_empty() {
        "无匹配".into()
    } else {
        let cur = state.find_current_idx.map(|i| i + 1).unwrap_or(1);
        let suffix = if state.find_truncated { "+" } else { "" };
        format!("{cur} / {}{suffix}", state.find_matches.len())
    };

    let find_row = row![
        text_input("查找内容（Enter 搜索）...", &state.find_query)
            .on_input(Message::FindQueryChanged)
            .on_submit(Message::RunFindInActive)
            .style(theme::custom_input(p))
            .width(Length::Fixed(260.0))
            .size(12.5)
            .padding([5, 9]),
        button(text("Aa").size(11.5))
            .padding([4, 8])
            .style(theme::pill_toggle(p, state.find_case_sensitive))
            .on_press(Message::ToggleFindCase),
        button(text(".*").size(11.5))
            .padding([4, 8])
            .style(theme::pill_toggle(p, state.find_use_regex))
            .on_press(Message::ToggleFindRegex),
        button(text("全词").size(11.5))
            .padding([4, 8])
            .style(theme::pill_toggle(p, state.find_whole_word))
            .on_press(Message::ToggleFindWholeWord),
        button(center(icons::chev_up(14.0, p.text_primary)))
            .width(Length::Fixed(26.0))
            .height(Length::Fixed(26.0))
            .padding(0)
            .style(theme::ghost_button(p))
            .on_press(Message::FindPrevMatch),
        button(center(icons::chev_down(14.0, p.text_primary)))
            .width(Length::Fixed(26.0))
            .height(Length::Fixed(26.0))
            .padding(0)
            .style(theme::ghost_button(p))
            .on_press(Message::FindNextMatch),
        button(text(if state.show_replace_row { "收起替换" } else { "替换" }).size(11.5))
            .padding([4, 8])
            .style(theme::ghost_button(p))
            .on_press(Message::OpenFindBar(!state.show_replace_row)),
        text(match_info).size(11.5).color(p.accent),
        Space::new().width(Fill),
        button(center(icons::close(13.0, p.text_muted)))
            .width(Length::Fixed(24.0))
            .height(Length::Fixed(24.0))
            .padding(0)
            .style(theme::ghost_button(p))
            .on_press(Message::CloseFindBar),
    ]
    .spacing(5)
    .align_y(Alignment::Center);

    let mut bar = column![find_row].spacing(6);

    if state.show_replace_row {
        let replace_row = row![
            text_input("替换为...", &state.replace_text)
                .on_input(Message::ReplaceTextChanged)
                .on_submit(Message::RunReplaceAllInActive)
                .style(theme::custom_input(p))
                .width(Length::Fixed(260.0))
                .size(12.5)
                .padding([5, 9]),
            button(text("全部替换").size(11.5))
                .padding([4, 10])
                .style(theme::pill_toggle(p, true))
                .on_press(Message::RunReplaceAllInActive),
        ]
        .spacing(6)
        .align_y(Alignment::Center);
        bar = bar.push(replace_row);
    }

    container(bar)
        .style(theme::flat_surface(p.panel_bg))
        .padding([7, 12])
        .width(Fill)
        .into()
}

fn search_results_panel(state: &AppState, p: Palette) -> Element<'_, Message> {
    let mut list = column![].spacing(2);
    for (idx, m) in state.find_matches.iter().take(200).enumerate() {
        list = list.push(
            button(
                row![
                    text(format!("L{:<7} @{:<10}", m.line_number, m.byte_offset))
                        .font(Font::MONOSPACE)
                        .size(11.5)
                        .color(p.accent),
                    text(&m.preview).font(Font::MONOSPACE).size(12).color(p.text_primary),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            )
            .width(Fill)
            .padding([3, 8])
            .style(theme::ghost_button(p))
            .on_press(Message::JumpToSearchMatch(idx)),
        );
    }

    let header = row![
        text(format!(
            "查找结果（前 {} / {} 项，点击跳转）",
            state.find_matches.len().min(200),
            state.find_matches.len()
        ))
        .size(11.5)
        .color(p.text_muted),
        Space::new().width(Fill),
        button(text("关闭").size(11).color(p.text_muted))
            .padding([2, 6])
            .style(theme::ghost_button(p))
            .on_press(Message::CloseFindBar),
    ]
    .align_y(Alignment::Center);

    container(
        column![
            header,
            scrollable(list)
                .style(theme::custom_scrollable(p))
                .height(Length::Fixed(140.0)),
        ]
        .spacing(4)
        .width(Fill),
    )
    .style(theme::flat_surface(p.panel_bg))
    .padding([6, 12])
    .width(Fill)
    .into()
}

fn sidebar_panel(state: &AppState, p: Palette) -> Element<'_, Message> {
    let header_title = match state.sidebar_mode {
        SidebarMode::Files => "资源管理器",
        SidebarMode::FolderSearch => "文件夹搜索",
        SidebarMode::History => "历史存档点",
        SidebarMode::Outline => "Markdown 大纲",
    };

    let header = row![
        text(header_title).size(12).color(p.text_muted),
        Space::new().width(Fill),
        button(text("换目录").size(11).color(p.text_muted))
            .padding([2, 6])
            .style(theme::ghost_button(p))
            .on_press(Message::OpenFolderDialog),
    ]
    .align_y(Alignment::Center);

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
                    let indent = "  ".repeat(entry.depth);
                    let icon = if entry.is_dir { "▸ " } else { "  " };
                    let label = format!("{indent}{icon}{}", entry.name);
                    if entry.is_dir {
                        list = list.push(
                            container(text(label).size(12).color(p.text_muted)).padding([3, 6]),
                        );
                    } else {
                        list = list.push(
                            button(text(label).size(12).color(p.text_primary))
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
                    .on_input(Message::FolderSearchQueryChanged)
                    .on_submit(Message::RunFolderSearch)
                    .style(theme::custom_input(p))
                    .size(12)
                    .padding([5, 8]),
                button(text("搜").size(11.5))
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
            text(root_label).size(11).color(p.accent),
            h_divider(p),
            content,
        ]
        .spacing(6)
        .width(Fill)
        .height(Fill),
    )
    .style(theme::flat_surface(p.sidebar_bg))
    .padding(10)
    .width(Length::Fixed(250.0))
    .height(Fill)
    .into()
}

fn secondary_split_pane(state: &AppState, split_idx: usize, p: Palette) -> Element<'_, Message> {
    let mut tab_picker = row![text("对照:").size(11.5).color(p.text_muted)]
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

    let body_text = if let Some(tab) = state.tabs.get(split_idx) {
        match &tab.mode {
            TabViewMode::Normal { content, .. } | TabViewMode::LargeVirtual { content, .. } => {
                content.text()
            }
        }
    } else {
        String::new()
    };

    let wrapping = if state.config.word_wrap {
        text::Wrapping::WordOrGlyph
    } else {
        text::Wrapping::None
    };

    let body = scrollable(
        text(body_text)
            .font(Font::MONOSPACE)
            .line_height(1.45)
            .wrapping(wrapping)
            .size(state.config.font_size - 0.5)
            .color(p.text_primary),
    )
    .style(theme::custom_scrollable(p))
    .direction(scrollable::Direction::Both {
        vertical: scrollable::Scrollbar::new(),
        horizontal: scrollable::Scrollbar::new(),
    })
    .width(Fill)
    .height(Fill);

    column![
        header,
        h_divider(p),
        container(body)
            .style(theme::flat_surface(p.editor_bg))
            .padding([10, 14])
            .width(Fill)
            .height(Fill),
    ]
    .width(Fill)
    .height(Fill)
    .into()
}

fn external_change_banner(p: Palette) -> Element<'static, Message> {
    container(
        row![
            text("⚠ 磁盘上的文件已被外部程序修改，未保存内容已受保护")
                .size(12.5)
                .color(p.warning_border),
            Space::new().width(Fill),
            button(text("对比差异").size(11.5))
                .padding([4, 10])
                .style(theme::pill_toggle(p, true))
                .on_press(Message::CompareActiveWithDisk),
            button(text("重新加载（放弃改动）").size(11.5))
                .padding([4, 10])
                .style(button::danger)
                .on_press(Message::ReloadExternalActive),
            button(text("保留本地").size(11.5))
                .padding([4, 10])
                .style(theme::ghost_button(p))
                .on_press(Message::DismissExternalBanner),
        ]
        .spacing(8)
        .align_y(Alignment::Center),
    )
    .style(theme::flat_surface(p.warning_bg))
    .padding([7, 14])
    .width(Fill)
    .into()
}

fn diff_view_panel(dv: &DiffViewState, p: Palette) -> Element<'_, Message> {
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
            button(text(if dv.context_only { "仅看差异上下文" } else { "显示全文" }).size(11.5))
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

    let body: Element<'_, Message> = match &dv.payload {
        DiffPayload::Text(rep) => {
            let mut lines_col = column![].spacing(1);
            if rep.lines.is_empty() {
                lines_col = lines_col.push(
                    container(text("两侧内容完全一致，没有差异 ✓").size(13).color(p.accent)).padding(16),
                );
            } else {
                for line in rep.lines.iter().take(1500) {
                    let (prefix, bg, fg) = match line.kind {
                        DiffLineKind::Added => ("+", p.diff_add_bg, p.diff_add_fg),
                        DiffLineKind::Removed => ("-", p.diff_del_bg, p.diff_del_fg),
                        DiffLineKind::Equal => (" ", p.editor_bg, p.text_muted),
                    };
                    let lno = line
                        .left_line
                        .map(|n| format!("{n:>5}"))
                        .unwrap_or_else(|| "     ".into());
                    let rno = line
                        .right_line
                        .map(|n| format!("{n:>5}"))
                        .unwrap_or_else(|| "     ".into());

                    lines_col = lines_col.push(
                        container(
                            text(format!("{lno} {rno}  {prefix} {}", line.text))
                                .font(Font::MONOSPACE)
                                .line_height(1.4)
                                .size(12.5)
                                .color(fg),
                        )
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

fn command_palette(state: &AppState, p: Palette) -> Element<'_, Message> {
    let filtered = state.filtered_commands();
    let mut list = column![].spacing(2);

    for (idx, cmd) in filtered.iter().enumerate() {
        let selected = idx == state.command_selected_idx;
        let row_content = row![
            text(cmd.label)
                .size(13)
                .color(if selected { p.accent } else { p.text_primary }),
            Space::new().width(Fill),
            text(cmd.shortcut).size(11.5).color(p.text_muted),
        ]
        .align_y(Alignment::Center);

        list = list.push(
            button(row_content)
                .width(Fill)
                .padding([7, 10])
                .style(theme::rail_button(p, selected))
                .on_press(Message::ExecuteCommand(cmd.id)),
        );
    }

    container(
        column![
            row![
                text("命令面板（↑/↓ 选择 · Enter 执行）").size(12.5).color(p.accent),
                Space::new().width(Fill),
                button(text("Esc").size(11.5).color(p.text_muted))
                    .padding([2, 8])
                    .style(theme::ghost_button(p))
                    .on_press(Message::DismissOverlays),
            ]
            .align_y(Alignment::Center),
            text_input(
                "输入关键词过滤命令（查找、分屏、排序、JSON、主题、编码、设置）...",
                &state.command_query,
            )
            .on_input(Message::CommandQueryChanged)
            .on_submit(Message::CommandPaletteExecuteSelected)
            .style(theme::custom_input(p))
            .padding(9),
            scrollable(list)
                .style(theme::custom_scrollable(p))
                .height(Length::Fixed(300.0)),
        ]
        .spacing(10),
    )
    .style(theme::card(p.panel_bg, p.border))
    .padding(16)
    .width(Length::Fixed(620.0))
    .into()
}

fn goto_line_modal(state: &AppState, p: Palette) -> Element<'_, Message> {
    container(
        column![
            row![
                text("跳转到指定行号 (Go to Line)").size(13.5).color(p.accent),
                Space::new().width(Fill),
                button(text("Esc").size(11.5).color(p.text_muted))
                    .padding([2, 8])
                    .style(theme::ghost_button(p))
                    .on_press(Message::DismissOverlays),
            ]
            .align_y(Alignment::Center),
            row![
                text_input("输入行号（1 开始），按 Enter 跳转...", &state.goto_line_input)
                    .on_input(Message::GotoLineInputChanged)
                    .on_submit(Message::SubmitGotoLine)
                    .style(theme::custom_input(p))
                    .padding(9),
                button(text("跳转").size(12.5))
                    .padding([8, 14])
                    .style(theme::pill_toggle(p, true))
                    .on_press(Message::SubmitGotoLine),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        ]
        .spacing(10),
    )
    .style(theme::card(p.panel_bg, p.border))
    .padding(16)
    .width(Length::Fixed(440.0))
    .into()
}

fn settings_panel(state: &AppState, p: Palette) -> Element<'_, Message> {
    let theme_label = match state.config.theme {
        ThemePreference::Dark => "深色 (Dark)",
        ThemePreference::Light => "浅色 (Light)",
    };
    let exit_label = if state.config.prompt_on_exit_dirty {
        "退出时逐个询问"
    } else {
        "Notepad++ 无感持久会话（推荐）"
    };
    let reload_label = if state.config.auto_reload_clean_tabs {
        "自动静默重载"
    } else {
        "顶部横幅询问"
    };

    container(
        column![
            row![
                text("NyaNotepad 设置").size(15).color(p.accent),
                Space::new().width(Fill),
                button(text("关闭 (Esc)").size(12).color(p.text_muted))
                    .padding([3, 8])
                    .style(theme::ghost_button(p))
                    .on_press(Message::ToggleSettings),
            ]
            .align_y(Alignment::Center),
            h_divider(p),
            row![
                text("界面主题").size(13).color(p.text_primary),
                Space::new().width(Fill),
                button(text(theme_label).size(12))
                    .padding([4, 10])
                    .style(theme::pill_toggle(p, true))
                    .on_press(Message::ToggleTheme),
            ]
            .align_y(Alignment::Center),
            row![
                text(format!("编辑器字号 ({:.0} px)", state.config.font_size))
                    .size(13)
                    .color(p.text_primary),
                Space::new().width(Fill),
                button(text("A-").size(12))
                    .padding([4, 10])
                    .style(theme::pill_toggle(p, false))
                    .on_press(Message::AdjustFontSize(-1.0)),
                button(text("A+").size(12))
                    .padding([4, 10])
                    .style(theme::pill_toggle(p, false))
                    .on_press(Message::AdjustFontSize(1.0)),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
            row![
                text("退出软件时的未保存处理").size(13).color(p.text_primary),
                Space::new().width(Fill),
                button(text(exit_label).size(12))
                    .padding([4, 10])
                    .style(theme::pill_toggle(p, !state.config.prompt_on_exit_dirty))
                    .on_press(Message::TogglePromptOnExit),
            ]
            .align_y(Alignment::Center),
            row![
                text("干净标签页外部修改策略").size(13).color(p.text_primary),
                Space::new().width(Fill),
                button(text(reload_label).size(12))
                    .padding([4, 10])
                    .style(theme::pill_toggle(p, state.config.auto_reload_clean_tabs))
                    .on_press(Message::ToggleAutoReloadClean),
            ]
            .align_y(Alignment::Center),
            row![
                text("顶部紧凑工具栏").size(13).color(p.text_primary),
                Space::new().width(Fill),
                button(text(if state.config.show_compact_toolbar { "显示" } else { "隐藏" }).size(12))
                    .padding([4, 10])
                    .style(theme::pill_toggle(p, state.config.show_compact_toolbar))
                    .on_press(Message::ToggleCompactToolbar),
            ]
            .align_y(Alignment::Center),
            container(
                column![
                    text("数据、WAL 恢复日志与历史存档目录（可迁至非系统盘，缓解 C 盘空间）")
                        .size(12)
                        .color(p.accent),
                    text(state.paths.root.display().to_string())
                        .font(Font::MONOSPACE)
                        .size(11.5)
                        .color(p.text_muted),
                    row![
                        button(text("选择自定义数据目录...").size(12))
                            .padding([4, 10])
                            .style(theme::pill_toggle(p, true))
                            .on_press(Message::PickCustomDataDir),
                        button(text("恢复系统默认").size(12))
                            .padding([4, 10])
                            .style(theme::ghost_button(p))
                            .on_press(Message::ResetCustomDataDir),
                    ]
                    .spacing(8),
                ]
                .spacing(6),
            )
            .style(theme::surface(p.editor_bg, p.border, 1.0))
            .padding(12)
            .width(Fill),
        ]
        .spacing(12),
    )
    .style(theme::card(p.panel_bg, p.border))
    .padding(20)
    .width(Length::Fixed(600.0))
    .into()
}

fn markdown_preview_pane(state: &AppState, p: Palette) -> Element<'_, Message> {
    let md_theme = match state.config.theme {
        ThemePreference::Dark => Theme::Dark,
        ThemePreference::Light => Theme::Light,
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

fn confirm_modal<'a>(
    state: &'a AppState,
    modal: &'a PendingModal,
    p: Palette,
) -> Element<'a, Message> {
    match modal {
        PendingModal::CloseDirtyTab(idx) => {
            let name = state
                .tabs
                .get(*idx)
                .map(|t| t.title.as_str())
                .unwrap_or("当前标签");
            container(
                row![
                    text(format!("「{name}」有未保存的修改，关闭前是否保存？"))
                        .size(12.5)
                        .color(p.text_primary),
                    Space::new().width(Fill),
                    button(text("保存并关闭").size(11.5))
                        .padding([5, 10])
                        .style(button::primary)
                        .on_press(Message::ConfirmCloseSave),
                    button(text("不保存").size(11.5))
                        .padding([5, 10])
                        .style(button::danger)
                        .on_press(Message::ConfirmCloseDiscard),
                    button(text("取消").size(11.5))
                        .padding([5, 10])
                        .style(theme::ghost_button(p))
                        .on_press(Message::CancelModal),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            )
            .style(theme::flat_surface(p.warning_bg))
            .padding([8, 14])
            .width(Fill)
            .into()
        }
        PendingModal::ExitWithDirtyTabs(win_id) => container(
            row![
                text("存在未保存的标签页，退出前是否保存？")
                    .size(12.5)
                    .color(p.text_primary),
                Space::new().width(Fill),
                button(text("全部保存并退出").size(11.5))
                    .padding([5, 10])
                    .style(button::primary)
                    .on_press(Message::ConfirmExitSaveAll(*win_id)),
                button(text("直接退出（保留草稿）").size(11.5))
                    .padding([5, 10])
                    .style(button::danger)
                    .on_press(Message::ConfirmExitDiscardAll(*win_id)),
                button(text("取消").size(11.5))
                    .padding([5, 10])
                    .style(theme::ghost_button(p))
                    .on_press(Message::CancelModal),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        )
        .style(theme::flat_surface(p.warning_bg))
        .padding([8, 14])
        .width(Fill)
        .into(),
    }
}

fn is_code_syntax_ext(ext: &str) -> bool {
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
            | "sql"
            | "sh"
            | "bash"
            | "zsh"
            | "c"
            | "cpp"
            | "h"
            | "hpp"
            | "go"
            | "java"
            | "xml"
    )
}

fn main_editor_area(state: &AppState, p: Palette) -> Element<'_, Message> {
    let Some(tab) = state.active_tab() else {
        return container(text("没有打开的标签页").color(p.text_muted))
            .width(Fill)
            .height(Fill)
            .into();
    };

    // Exact integer pixel line-height shared by BOTH text_editor and single-text gutter.
    let font_size = state.config.font_size;
    let line_h_px = (font_size * 1.4).round();
    let abs_line_height = text::LineHeight::Absolute(Pixels(line_h_px));
    let editor_pad: f32 = 12.0;

    match &tab.mode {
        TabViewMode::Normal { content } => {
            let hl_theme = match state.config.theme {
                ThemePreference::Dark => highlighter::Theme::Base16Ocean,
                ThemePreference::Light => highlighter::Theme::InspiredGitHub,
            };
            let ext = tab.syntax_extension();
            let use_hl = is_code_syntax_ext(ext);
            let line_count = content.line_count().max(1);

            let max_display_cols = if state.config.word_wrap {
                0
            } else {
                content
                    .lines()
                    .map(|line| {
                        line.text
                            .chars()
                            .map(|c| if c.is_ascii() { 1usize } else { 2usize })
                            .sum::<usize>()
                    })
                    .max()
                    .unwrap_or(0)
            };

            let need_hscroll = !state.config.word_wrap && max_display_cols > 100;
            let wrapping = if state.config.word_wrap {
                text::Wrapping::WordOrGlyph
            } else {
                text::Wrapping::None
            };

            // CRITICAL: `height(Length::Shrink)` lets the single outer vertical `scrollable`
            // own vertical scrolling for BOTH gutter and text_editor in 100% pixel lockstep!
            let editor_pane: Element<'_, Message> = if need_hscroll {
                let char_px = font_size * 0.64;
                let content_width = ((max_display_cols as f32) * char_px + 160.0).max(1200.0);
                let inner: Element<'_, Message> = if use_hl {
                    text_editor(content)
                        .on_action(Message::EditorAction)
                        .line_height(abs_line_height)
                        .highlight(ext, hl_theme)
                        .style(theme::seamless_editor(p))
                        .wrapping(wrapping)
                        .size(font_size)
                        .padding(editor_pad)
                        .width(content_width)
                        .height(Length::Shrink)
                        .min_height(560.0)
                        .into()
                } else {
                    text_editor(content)
                        .on_action(Message::EditorAction)
                        .line_height(abs_line_height)
                        .style(theme::seamless_editor(p))
                        .wrapping(wrapping)
                        .size(font_size)
                        .padding(editor_pad)
                        .width(content_width)
                        .height(Length::Shrink)
                        .min_height(560.0)
                        .into()
                };
                scrollable(inner)
                    .style(theme::custom_scrollable(p))
                    .direction(scrollable::Direction::Horizontal(
                        scrollable::Scrollbar::new(),
                    ))
                    .width(Fill)
                    .into()
            } else if use_hl {
                text_editor(content)
                    .on_action(Message::EditorAction)
                    .line_height(abs_line_height)
                    .highlight(ext, hl_theme)
                    .style(theme::seamless_editor(p))
                    .wrapping(wrapping)
                    .size(font_size)
                    .padding(editor_pad)
                    .height(Length::Shrink)
                    .min_height(560.0)
                    .into()
            } else {
                text_editor(content)
                    .on_action(Message::EditorAction)
                    .line_height(abs_line_height)
                    .style(theme::seamless_editor(p))
                    .wrapping(wrapping)
                    .size(font_size)
                    .padding(editor_pad)
                    .height(Length::Shrink)
                    .min_height(560.0)
                    .into()
            };

            let content_row: Element<'_, Message> = if state.config.word_wrap {
                editor_pane
            } else {
                let gutter = build_unified_gutter(
                    1,
                    line_count,
                    font_size,
                    abs_line_height,
                    editor_pad,
                    56.0,
                    p,
                );
                row![gutter, v_divider(p), editor_pane]
                    .spacing(0)
                    .width(Fill)
                    .into()
            };

            scrollable(content_row)
                .id(editor_scroll_id())
                .style(theme::custom_scrollable(p))
                .direction(scrollable::Direction::Vertical(
                    scrollable::Scrollbar::new(),
                ))
                .width(Fill)
                .height(Fill)
                .into()
        }
        TabViewMode::LargeVirtual {
            content,
            approx_start_line,
            scroll_ratio,
            ..
        } => {
            let line_count = content.line_count().max(1);
            let start_ln = (*approx_start_line).max(1);

            let max_display_cols = if state.config.word_wrap {
                0
            } else {
                content
                    .lines()
                    .map(|line| {
                        line.text
                            .chars()
                            .map(|c| if c.is_ascii() { 1usize } else { 2usize })
                            .sum::<usize>()
                    })
                    .max()
                    .unwrap_or(0)
            };

            let need_hscroll = !state.config.word_wrap && max_display_cols > 100;
            let wrapping = if state.config.word_wrap {
                text::Wrapping::WordOrGlyph
            } else {
                text::Wrapping::None
            };

            let editor_pane: Element<'_, Message> = if need_hscroll {
                let char_px = font_size * 0.64;
                let content_width = ((max_display_cols as f32) * char_px + 160.0).max(1200.0);
                let editor = text_editor(content)
                    .on_action(Message::EditorAction)
                    .line_height(abs_line_height)
                    .style(theme::seamless_editor(p))
                    .wrapping(wrapping)
                    .size(font_size)
                    .padding(editor_pad)
                    .width(content_width)
                    .height(Length::Shrink)
                    .min_height(560.0);

                scrollable(editor)
                    .style(theme::custom_scrollable(p))
                    .direction(scrollable::Direction::Horizontal(
                        scrollable::Scrollbar::new(),
                    ))
                    .width(Fill)
                    .into()
            } else {
                text_editor(content)
                    .on_action(Message::EditorAction)
                    .line_height(abs_line_height)
                    .style(theme::seamless_editor(p))
                    .wrapping(wrapping)
                    .size(font_size)
                    .padding(editor_pad)
                    .height(Length::Shrink)
                    .min_height(560.0)
                    .into()
            };

            let content_row: Element<'_, Message> = if state.config.word_wrap {
                editor_pane
            } else {
                let gutter = build_unified_gutter(
                    start_ln,
                    line_count,
                    font_size,
                    abs_line_height,
                    editor_pad,
                    82.0,
                    p,
                );
                row![gutter, v_divider(p), editor_pane]
                    .spacing(0)
                    .width(Fill)
                    .into()
            };

            let main_scroller = scrollable(content_row)
                .id(editor_scroll_id())
                .style(theme::custom_scrollable(p))
                .direction(scrollable::Direction::Vertical(
                    scrollable::Scrollbar::new(),
                ))
                .on_scroll(|vp| Message::LargeViewportScrolled(vp.relative_offset().y))
                .width(Fill)
                .height(Fill);

            // Right-edge sleek global file-position bar (top = 0% start, bottom = 100% end)
            let v_bar = container(
                vertical_slider(0.0..=1.0, 1.0 - *scroll_ratio, |v| {
                    Message::LargeScrollChanged(1.0 - v)
                })
                .step(0.0001)
                .width(10.0)
                .style(theme::custom_vertical_scrollbar(p)),
            )
            .style(theme::flat_surface(p.gutter_bg))
            .padding([6, 2])
            .width(Length::Fixed(14.0))
            .height(Fill);

            row![main_scroller, v_divider(p), v_bar]
                .spacing(0)
                .width(Fill)
                .height(Fill)
                .into()
        }
    }
}

/// Single `text` widget gutter rendered by the exact same `cosmic-text` engine and
/// `LineHeight::Absolute` as `text_editor`, scrolling inside the same outer `scrollable`.
fn build_unified_gutter<'a>(
    start_line_num: u64,
    line_count: usize,
    font_size: f32,
    abs_line_height: text::LineHeight,
    pad: f32,
    width: f32,
    p: Palette,
) -> Element<'a, Message> {
    let mut buf = String::with_capacity(line_count * 6);
    for i in 0..line_count {
        if i > 0 {
            buf.push('\n');
        }
        buf.push_str(&(start_line_num + i as u64).to_string());
    }

    container(
        text(buf)
            .line_height(abs_line_height)
            .wrapping(text::Wrapping::None)
            .size(font_size)
            .align_x(Alignment::End)
            .width(Fill)
            .color(p.text_muted),
    )
    .style(theme::flat_surface(p.gutter_bg))
    .padding(iced::Padding {
        top: pad,
        right: 10.0,
        bottom: pad,
        left: 6.0,
    })
    .width(Length::Fixed(width))
    .into()
}

fn status_bar(state: &AppState, p: Palette) -> Element<'_, Message> {
    let Some(tab) = state.active_tab() else {
        return container(text("NyaNotepad").size(11.5).color(p.text_muted))
            .style(theme::flat_surface(p.status_bar_bg))
            .padding([4, 12])
            .width(Fill)
            .into();
    };

    let cursor_info = match &tab.mode {
        TabViewMode::Normal { content, .. } => {
            let pos = content.cursor().position;
            let sel = content
                .selection()
                .map(|s| format!(" (选中 {} 字符)", s.chars().count()))
                .unwrap_or_default();
            format!(
                "Ln {}, Col {}{} · 共 {} 行 · ",
                pos.line + 1,
                pos.column + 1,
                sel,
                content.line_count()
            )
        }
        TabViewMode::LargeVirtual {
            content,
            approx_start_line,
            scroll_ratio,
            last_read_us,
            ..
        } => {
            let pos = content.cursor().position;
            let sel = content
                .selection()
                .map(|s| format!(" (选中 {} 字符)", s.chars().count()))
                .unwrap_or_default();
            format!(
                "~Ln {}, Col {}{} ({:.1}%, {}µs) · ",
                approx_start_line + pos.line as u64,
                pos.column + 1,
                sel,
                scroll_ratio * 100.0,
                last_read_us
            )
        }
    };
    let mode_text = if tab.is_large_mode() {
        let cached_mib = tab
            .doc
            .buffer()
            .original_source()
            .map(|s| s.cached_bytes() as f64 / (1024.0 * 1024.0))
            .unwrap_or(0.0);
        format!("大文件窗口 ({cached_mib:.1} MiB缓存)")
    } else {
        tab.syntax_extension().to_string()
    };
    let size_text = format_bytes(tab.doc.total_bytes());
    let wrap_text = if state.config.word_wrap {
        "换行: 开"
    } else {
        "换行: 关"
    };
    let portable_tag = if state.paths.is_portable {
        " · 便携"
    } else {
        ""
    };

    container(
        row![
            text(format!("{cursor_info}{mode_text} · {size_text}{portable_tag}"))
                .size(11.5)
                .color(p.text_muted),
            Space::new().width(Fill),
            text(&state.status_toast).size(11.5).color(p.accent),
            button(text(if tab.tail_mode { "Tail: 开" } else { "Tail: 关" }).size(11))
                .padding([2, 7])
                .style(theme::pill_toggle(p, tab.tail_mode))
                .on_press(Message::ToggleTailMode),
            button(text(tab.doc.encoding().name()).size(11.5).color(p.text_primary))
                .padding([2, 7])
                .style(theme::ghost_button(p))
                .on_press(Message::CycleEncoding),
            button(text(tab.doc.line_ending().name()).size(11.5).color(p.text_primary))
                .padding([2, 7])
                .style(theme::ghost_button(p))
                .on_press(Message::CycleLineEnding),
            button(text(wrap_text).size(11.5).color(p.text_primary))
                .padding([2, 7])
                .style(theme::ghost_button(p))
                .on_press(Message::ToggleWordWrap),
            button(text("主题").size(11.5).color(p.text_primary))
                .padding([2, 7])
                .style(theme::ghost_button(p))
                .on_press(Message::ToggleTheme),
        ]
        .spacing(6)
        .align_y(Alignment::Center),
    )
    .style(theme::flat_surface(p.status_bar_bg))
    .padding([4, 12])
    .width(Fill)
    .into()
}

fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.2} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.2} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}
