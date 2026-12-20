use crate::icons;
use crate::state::{
    AppState, ContextMenuKind, ContextMenuState, Message, PendingModal, find_input_id,
    goto_line_input_id, palette_input_id, palette_scroll_id, quick_open_input_id,
    quick_open_scroll_id,
};
use crate::theme::{self, Palette};
use crate::ui::{h_divider, results_widget, with_tooltip};
use crate::updater::{self, UpdateCheckResult};
use iced::widget::{
    Space, button, center, column, container, mouse_area, opaque, row, scrollable, stack, text,
    text_input, tooltip,
};
use iced::{Alignment, Element, Fill, Font, Length};
use nyanotepad_core::session::{EditorFontPreference, ThemePreference, UpdateChannel};

/// Centered modal overlay with click-outside backdrop dismissal and opaque dialog card.
pub fn floating_overlay<'a>(content: Element<'a, Message>) -> Element<'a, Message> {
    let backdrop = mouse_area(
        container(Space::new())
            .style(theme::modal_backdrop())
            .width(Fill)
            .height(Fill),
    )
    .on_press(Message::DismissOverlays);

    stack![backdrop, center(opaque(content)).padding(32)].into()
}

pub fn update_banner(state: &AppState, p: Palette) -> Option<Element<'_, Message>> {
    if state.update_banner_dismissed {
        return None;
    }
    let Some(UpdateCheckResult::Available {
        current_version,
        latest_version,
        channel,
        release_url,
        can_auto_update,
        ..
    }) = &state.update_check_result
    else {
        return None;
    };

    let action_btn: Element<'_, Message> = if *can_auto_update {
        let label = if state.update_install_busy {
            "正在下载并校验…"
        } else {
            "下载并静默更新"
        };
        let mut btn = button(
            row![
                icons::download(13.5, p.accent),
                text(label).size(11.5).color(p.accent),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        )
        .padding([5, 11])
        .style(theme::pill_toggle(p, true));
        if !state.update_install_busy {
            btn = btn.on_press(Message::DownloadAndInstallUpdate);
        }
        btn.into()
    } else {
        button(
            row![
                icons::external_link(13.5, p.accent),
                text("打开 Release").size(11.5).color(p.accent),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        )
        .padding([5, 11])
        .style(theme::pill_toggle(p, true))
        .on_press(Message::OpenUpdateReleaseUrl(release_url.clone()))
        .into()
    };

    let banner = container(
        row![
            icons::info(16.0, p.accent),
            column![
                text(format!("发现 NyaNotepad v{latest_version}"))
                    .size(12.5)
                    .color(p.text_primary),
                text(format!(
                    "当前版本 v{current_version} · {}通道{}",
                    channel.display_name(),
                    if *can_auto_update {
                        " · 更新前将自动保护所有未保存草稿"
                    } else {
                        ""
                    }
                ))
                .size(10.5)
                .color(p.text_muted),
            ]
            .spacing(2),
            Space::new().width(Fill),
            action_btn,
            button(center(icons::close(13.0, p.text_muted)))
                .width(Length::Fixed(24.0))
                .height(Length::Fixed(24.0))
                .padding(0)
                .style(theme::ghost_button(p))
                .on_press(Message::DismissUpdateBanner),
        ]
        .spacing(10)
        .align_y(Alignment::Center),
    )
    .style(theme::update_banner_surface(p))
    .padding([7, 14])
    .width(Fill);

    Some(banner.into())
}

pub fn external_change_banner(p: Palette) -> Element<'static, Message> {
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

pub fn find_replace_bar(state: &AppState, p: Palette) -> Element<'_, Message> {
    let match_info = if state.is_searching {
        "搜索中…".into()
    } else if state.find_query.is_empty() {
        String::new()
    } else if state.find_matches.is_empty() {
        "无匹配".into()
    } else {
        let cur = state.find_current_idx.map(|i| i + 1).unwrap_or(1);
        let suffix = if state.find_truncated { "+" } else { "" };
        format!("{cur} / {}{suffix}", state.find_matches.len())
    };

    let find_row = row![
        text_input("查找内容（Enter 下一个匹配）...", &state.find_query)
            .id(find_input_id())
            .on_input(Message::FindQueryChanged)
            .on_submit(Message::FindSubmit)
            .style(theme::custom_input(p))
            .width(Length::Fixed(260.0))
            .size(12.5)
            .padding([5, 9]),
        with_tooltip(
            button(text("Aa").size(11.5))
                .padding([4, 8])
                .style(theme::pill_toggle(p, state.find_case_sensitive))
                .on_press(Message::ToggleFindCase),
            "区分大小写",
            tooltip::Position::Bottom,
            p,
        ),
        with_tooltip(
            button(text(".*").size(11.5))
                .padding([4, 8])
                .style(theme::pill_toggle(p, state.find_use_regex))
                .on_press(Message::ToggleFindRegex),
            "使用正则表达式",
            tooltip::Position::Bottom,
            p,
        ),
        with_tooltip(
            button(text("全词").size(11.5))
                .padding([4, 8])
                .style(theme::pill_toggle(p, state.find_whole_word))
                .on_press(Message::ToggleFindWholeWord),
            "全词匹配",
            tooltip::Position::Bottom,
            p,
        ),
        with_tooltip(
            button(center(icons::chev_up(14.0, p.text_primary)))
                .width(Length::Fixed(26.0))
                .height(Length::Fixed(26.0))
                .padding(0)
                .style(theme::ghost_button(p))
                .on_press(Message::FindPrevMatch),
            "上一个匹配 (Shift+F3)",
            tooltip::Position::Bottom,
            p,
        ),
        with_tooltip(
            button(center(icons::chev_down(14.0, p.text_primary)))
                .width(Length::Fixed(26.0))
                .height(Length::Fixed(26.0))
                .padding(0)
                .style(theme::ghost_button(p))
                .on_press(Message::FindNextMatch),
            "下一个匹配 (F3)",
            tooltip::Position::Bottom,
            p,
        ),
        button(text(if state.show_replace_row { "收起替换" } else { "替换" }).size(11.5))
            .padding([4, 8])
            .style(theme::ghost_button(p))
            .on_press(Message::OpenFindBar(!state.show_replace_row)),
        text(match_info).size(11.5).color(p.accent),
        Space::new().width(Fill),
        with_tooltip(
            button(center(icons::close(13.0, p.text_muted)))
                .width(Length::Fixed(24.0))
                .height(Length::Fixed(24.0))
                .padding(0)
                .style(theme::ghost_button(p))
                .on_press(Message::CloseFindBar),
            "关闭查找栏 (Esc)",
            tooltip::Position::Bottom,
            p,
        ),
    ]
    .spacing(5)
    .align_y(Alignment::Center);

    let mut bar = column![find_row].spacing(6);

    if state.show_replace_row {
        let replace_row = row![
            text_input("替换为...", &state.replace_text)
                .on_input(Message::ReplaceTextChanged)
                .on_submit(Message::ReplaceCurrentMatch)
                .style(theme::custom_input(p))
                .width(Length::Fixed(260.0))
                .size(12.5)
                .padding([5, 9]),
            button(text("替换").size(11.5))
                .padding([4, 10])
                .style(theme::pill_toggle(p, false))
                .on_press(Message::ReplaceCurrentMatch),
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

pub fn search_results_panel(state: &AppState, p: Palette) -> Element<'_, Message> {
    let suffix = if state.find_truncated { "+" } else { "" };
    let header = row![
        text(format!(
            "查找结果（共 {}{} 项，点击或 F3 跳转）",
            state.find_matches.len(),
            suffix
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
            container(results_widget::search_results_list(
                &state.find_matches,
                state.find_current_idx,
                p,
                state.config.editor_font,
                150.0,
            ))
            .style(theme::surface(p.editor_bg, p.border, 1.0))
            .width(Fill),
        ]
        .spacing(4)
        .width(Fill),
    )
    .style(theme::flat_surface(p.panel_bg))
    .padding([6, 12])
    .width(Fill)
    .into()
}

pub fn command_palette(state: &AppState, p: Palette) -> Element<'_, Message> {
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
                "输入关键词过滤命令（查找、分屏、撤销、排序、JSON、主题、编码、设置）...",
                &state.command_query,
            )
            .id(palette_input_id())
            .on_input(Message::CommandQueryChanged)
            .on_submit(Message::CommandPaletteExecuteSelected)
            .style(theme::custom_input(p))
            .padding(9),
            scrollable(list)
                .id(palette_scroll_id())
                .style(theme::custom_scrollable(p))
                .height(Length::Fixed(310.0)),
        ]
        .spacing(10),
    )
    .style(theme::card(p.panel_bg, p.border))
    .padding(16)
    .width(Length::Fixed(620.0))
    .into()
}

pub fn quick_open_modal(state: &AppState, p: Palette) -> Element<'_, Message> {
    let items = state.filtered_quick_open_items();
    let mut list = column![].spacing(2);

    if items.is_empty() {
        list = list.push(
            container(
                text("未找到匹配文件（可先打开工作区文件夹，或输入关键词过滤已开/最近文件）")
                    .size(12)
                    .color(p.text_muted),
            )
            .padding(12),
        );
    } else {
        for (idx, item) in items.into_iter().enumerate() {
            let selected = idx == state.quick_open_selected_idx;
            let row_content = row![
                column![
                    text(item.title)
                        .size(13)
                        .color(if selected { p.accent } else { p.text_primary }),
                    text(item.subtitle)
                        .size(11)
                        .color(p.text_muted)
                        .wrapping(text::Wrapping::None),
                ]
                .spacing(1)
                .width(Fill),
                container(text(item.badge).size(10.5).color(if selected {
                    p.accent
                } else {
                    p.text_muted
                }))
                .style(theme::surface(p.editor_bg, p.border, 1.0))
                .padding([2, 6]),
            ]
            .spacing(8)
            .align_y(Alignment::Center);

            list = list.push(
                button(row_content)
                    .width(Fill)
                    .padding([6, 10])
                    .style(theme::rail_button(p, selected))
                    .on_press(Message::QuickOpenActivate(item.target)),
            );
        }
    }

    container(
        column![
            row![
                text("快速打开文件（↑/↓ 选择 · Enter 打开）")
                    .size(12.5)
                    .color(p.accent),
                Space::new().width(Fill),
                button(text("Esc").size(11.5).color(p.text_muted))
                    .padding([2, 8])
                    .style(theme::ghost_button(p))
                    .on_press(Message::DismissOverlays),
            ]
            .align_y(Alignment::Center),
            text_input(
                "输入文件名模糊搜索（支持首字母跳跃匹配，如 edw → editor_widget.rs）...",
                &state.quick_open_query,
            )
            .id(quick_open_input_id())
            .on_input(Message::QuickOpenQueryChanged)
            .on_submit(Message::QuickOpenExecuteSelected)
            .style(theme::custom_input(p))
            .padding(9),
            scrollable(list)
                .id(quick_open_scroll_id())
                .style(theme::custom_scrollable(p))
                .height(Length::Fixed(320.0)),
        ]
        .spacing(10),
    )
    .style(theme::card(p.panel_bg, p.border))
    .padding(16)
    .width(Length::Fixed(640.0))
    .into()
}

pub fn goto_line_modal(state: &AppState, p: Palette) -> Element<'_, Message> {
    let total = state
        .active_tab()
        .map(|t| t.doc.estimated_total_lines())
        .unwrap_or(1);

    container(
        column![
            row![
                text(format!("跳转到指定行号（1 ～ {total}）"))
                    .size(13.5)
                    .color(p.accent),
                Space::new().width(Fill),
                button(text("Esc").size(11.5).color(p.text_muted))
                    .padding([2, 8])
                    .style(theme::ghost_button(p))
                    .on_press(Message::DismissOverlays),
            ]
            .align_y(Alignment::Center),
            row![
                text_input("输入行号，按 Enter 跳转...", &state.goto_line_input)
                    .id(goto_line_input_id())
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

pub fn settings_panel(state: &AppState, p: Palette) -> Element<'_, Message> {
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

    let mut theme_pills = row![].spacing(6).align_y(Alignment::Center);
    for &pref in ThemePreference::ALL {
        let active = state.config.theme == pref;
        theme_pills = theme_pills.push(
            button(text(pref.display_name()).size(11.5))
                .padding([4, 9])
                .style(theme::pill_toggle(p, active))
                .on_press(Message::SetTheme(pref)),
        );
    }

    let settings_body = column![
            row![
                text("界面主题").size(13).color(p.text_primary),
                Space::new().width(Fill),
                theme_pills,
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
                text("编辑器字体").size(13).color(p.text_primary),
                Space::new().width(Fill),
                button(
                    text(match state.config.editor_font {
                        EditorFontPreference::AutoMonospace => "等宽代码字体 (Menlo/Consolas)",
                        EditorFontPreference::SystemSans => "系统默认字体",
                    })
                    .size(12)
                )
                .padding([4, 10])
                .style(theme::pill_toggle(
                    p,
                    state.config.editor_font == EditorFontPreference::AutoMonospace
                ))
                .on_press(Message::ToggleEditorFont),
            ]
            .align_y(Alignment::Center),
            row![
                text("Tab 缩进风格").size(13).color(p.text_primary),
                Space::new().width(Fill),
                button(
                    text(if state.config.use_spaces_for_tab {
                        format!("{} 空格", state.config.tab_width)
                    } else {
                        "硬制表符 (Tab)".into()
                    })
                    .size(12)
                )
                .padding([4, 10])
                .style(theme::pill_toggle(p, true))
                .on_press(Message::CycleTabStyle),
            ]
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
                button(
                    text(if state.config.show_compact_toolbar {
                        "显示"
                    } else {
                        "隐藏"
                    })
                    .size(12)
                )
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
            update_settings_section(state, p),
        ]
        .spacing(11)
        .padding(iced::Padding {
            top: 0.0,
            right: 6.0,
            bottom: 0.0,
            left: 0.0,
        });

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
            scrollable(settings_body)
                .style(theme::custom_scrollable(p))
                .height(Length::Shrink)
                .width(Fill),
        ]
        .spacing(11),
    )
    .style(theme::card(p.panel_bg, p.border))
    .padding(20)
    .width(Length::Fixed(640.0))
    .max_height(680.0)
    .into()
}

fn update_settings_section(state: &AppState, p: Palette) -> Element<'_, Message> {
    let channel = state.effective_update_channel();
    let current_ver = updater::app_version();
    let support_reason = updater::automatic_update_support_reason(current_ver, state.paths.is_portable);

    let mut check_btn = button(
        row![
            icons::refresh(13.0, p.accent),
            text(if state.update_check_busy {
                "正在检查…"
            } else {
                "立即检查更新"
            })
            .size(11.5)
            .color(p.accent),
        ]
        .spacing(6)
        .align_y(Alignment::Center),
    )
    .padding([4, 10])
    .style(theme::pill_toggle(p, true));
    if !state.update_check_busy && !state.update_install_busy {
        check_btn = check_btn.on_press(Message::CheckForUpdates { manual: true });
    }

    let mut col = column![
        row![
            text(format!("软件更新与自动静默更新（当前 v{current_ver}）"))
                .size(12)
                .color(p.accent),
            Space::new().width(Fill),
            check_btn,
        ]
        .align_y(Alignment::Center),
        row![
            text("更新通道").size(12).color(p.text_primary),
            Space::new().width(Fill),
            button(text("正式版 (Stable)").size(11.5))
                .padding([3, 9])
                .style(theme::pill_toggle(p, channel == UpdateChannel::Stable))
                .on_press(Message::SetUpdateChannel(UpdateChannel::Stable)),
            button(text("测试版 (Beta)").size(11.5))
                .padding([3, 9])
                .style(theme::pill_toggle(p, channel == UpdateChannel::Beta))
                .on_press(Message::SetUpdateChannel(UpdateChannel::Beta)),
        ]
        .spacing(6)
        .align_y(Alignment::Center),
        row![
            text("启动时自动检查更新").size(12).color(p.text_primary),
            Space::new().width(Fill),
            button(
                text(if state.config.auto_check_updates {
                    "已开启"
                } else {
                    "已关闭"
                })
                .size(11.5)
            )
            .padding([3, 9])
            .style(theme::pill_toggle(p, state.config.auto_check_updates))
            .on_press(Message::ToggleAutoCheckUpdates),
        ]
        .align_y(Alignment::Center),
    ]
    .spacing(8);

    if let Some(reason) = support_reason {
        col = col.push(
            text(reason.description())
                .size(11)
                .color(p.text_muted),
        );
    } else {
        col = col.push(
            text("当前为安装包安装版本，支持 SHA-256 校验后的后台下载与静默自动更新。")
                .size(11)
                .color(p.text_muted),
        );
    }

    if let Some(err) = &state.update_error {
        col = col.push(text(format!("更新提示：{err}")).size(11.5).color(p.warning_border));
    } else if let Some(res) = &state.update_check_result {
        match res {
            UpdateCheckResult::UpToDate {
                current_version,
                channel,
                ..
            } => {
                col = col.push(
                    text(format!(
                        "当前已是{}通道最新版本 v{current_version} ✓",
                        channel.display_name()
                    ))
                    .size(11.5)
                    .color(p.accent),
                );
            }
            UpdateCheckResult::Available {
                latest_version,
                release_name,
                release_notes,
                release_url,
                can_auto_update,
                ..
            } => {
                let mut action_row = row![
                    text(format!("发现新版本：{release_name} (v{latest_version})"))
                        .size(12)
                        .color(p.text_primary),
                    Space::new().width(Fill),
                ]
                .spacing(8)
                .align_y(Alignment::Center);

                if *can_auto_update {
                    let mut install_btn = button(
                        row![
                            icons::download(13.0, p.accent),
                            text(if state.update_install_busy {
                                "正在下载更新…"
                            } else {
                                "下载并静默更新"
                            })
                            .size(11.5)
                            .color(p.accent),
                        ]
                        .spacing(5)
                        .align_y(Alignment::Center),
                    )
                    .padding([4, 10])
                    .style(theme::pill_toggle(p, true));
                    if !state.update_install_busy {
                        install_btn = install_btn.on_press(Message::DownloadAndInstallUpdate);
                    }
                    action_row = action_row.push(install_btn);
                }

                action_row = action_row.push(
                    button(
                        row![
                            icons::external_link(12.5, p.text_muted),
                            text("Release 页面").size(11.5).color(p.text_muted),
                        ]
                        .spacing(5)
                        .align_y(Alignment::Center),
                    )
                    .padding([4, 9])
                    .style(theme::ghost_button(p))
                    .on_press(Message::OpenUpdateReleaseUrl(release_url.clone())),
                );

                col = col.push(action_row);

                if !release_notes.is_empty() {
                    let preview: String = release_notes
                        .lines()
                        .take(4)
                        .collect::<Vec<_>>()
                        .join("\n");
                    col = col.push(
                        text(preview)
                            .size(11)
                            .color(p.text_muted),
                    );
                }
            }
        }
    }

    container(col)
        .style(theme::surface(p.editor_bg, p.border, 1.0))
        .padding(12)
        .width(Fill)
        .into()
}

/// 2-column scannable Keyboard Shortcuts cheat-sheet modal (`Cmd/Ctrl+?`).
pub fn shortcuts_modal<'a>(p: Palette) -> Element<'a, Message> {
    let section = |title: &'static str, rows: &'static [(&'static str, &'static str)]| {
        let mut col = column![text(title).size(12.5).color(p.accent)].spacing(5);
        for &(keys, desc) in rows {
            col = col.push(
                row![
                    text(desc).size(12).color(p.text_primary),
                    Space::new().width(Fill),
                    container(text(keys).font(Font::MONOSPACE).size(11).color(p.text_muted))
                        .style(theme::surface(p.editor_bg, p.border, 1.0))
                        .padding([2, 6]),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            );
        }
        container(col)
            .style(theme::surface(p.panel_bg, p.border, 1.0))
            .padding(11)
            .width(Fill)
    };

    let left_col = column![
        section(
            "编辑与代码",
            &[
                ("Cmd/Ctrl+Z", "撤销"),
                ("Cmd/Ctrl+Shift+Z", "重做"),
                ("Alt+↑ / ↓", "上移 / 下移当前行或选区"),
                ("Cmd/Ctrl+/", "切换行注释"),
                ("Cmd/Ctrl+Shift+D", "复制当前行"),
                ("Cmd/Ctrl+Shift+K", "删除当前行"),
                ("Tab / Shift+Tab", "块缩进 / 反向缩进"),
            ],
        ),
        section(
            "查找与替换",
            &[
                ("Cmd/Ctrl+F", "智能选区查找"),
                ("Cmd/Ctrl+H", "查找并替换"),
                ("Enter / F3", "下一个匹配"),
                ("Shift+F3", "上一个匹配"),
                ("Cmd/Ctrl+Shift+F", "在文件夹中搜索"),
            ],
        ),
    ]
    .spacing(10)
    .width(Length::FillPortion(1));

    let right_col = column![
        section(
            "导航与视图",
            &[
                ("Cmd/Ctrl+P", "快速打开文件 / 最近文件"),
                ("Cmd/Ctrl+Shift+P", "命令面板（全功能直达）"),
                ("Cmd/Ctrl+G", "跳转到指定行号"),
                ("Cmd/Ctrl+B", "显示 / 隐藏侧边栏"),
                ("Cmd/Ctrl+\\", "双栏可编辑分屏"),
                ("Cmd/Ctrl+D", "与磁盘原文件差异对比"),
                ("Cmd/Ctrl+,", "设置与数据目录"),
            ],
        ),
        section(
            "标签页与缩放",
            &[
                ("Cmd/Ctrl+N / O / S", "新建 / 打开 / 保存"),
                ("Cmd/Ctrl+W / Shift+T", "关闭 / 恢复刚关闭标签"),
                ("Ctrl+Tab / Cmd+Shift+[/]", "循环切换标签页"),
                ("中键 / 右键标签", "快速关闭 / 标签菜单"),
                ("Cmd/Ctrl+± / 滚轮", "缩放编辑器字号"),
                ("Shift+滚轮", "横向平滑滚动"),
            ],
        ),
    ]
    .spacing(10)
    .width(Length::FillPortion(1));

    container(
        column![
            row![
                text("NyaNotepad 快捷键速查表").size(15).color(p.accent),
                Space::new().width(Fill),
                button(text("关闭 (Esc)").size(12).color(p.text_muted))
                    .padding([3, 8])
                    .style(theme::ghost_button(p))
                    .on_press(Message::ToggleShortcuts),
            ]
            .align_y(Alignment::Center),
            h_divider(p),
            row![left_col, right_col].spacing(12).width(Fill),
        ]
        .spacing(12),
    )
    .style(theme::card(p.panel_bg, p.border))
    .padding(18)
    .width(Length::Fixed(720.0))
    .into()
}

/// Proper centered modal confirmation card for closing dirty tabs or exiting.
pub fn confirm_modal<'a>(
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
                column![
                    text("保存未保存的修改？").size(15).color(p.warning_border),
                    text(format!(
                        "标签页「{name}」包含尚未保存到磁盘的修改。若选择「不保存」，这些修改将被永久丢弃。"
                    ))
                    .size(13)
                    .color(p.text_primary),
                    row![
                        Space::new().width(Fill),
                        button(text("取消").size(12.5))
                            .padding([6, 14])
                            .style(theme::ghost_button(p))
                            .on_press(Message::CancelModal),
                        button(text("不保存").size(12.5))
                            .padding([6, 14])
                            .style(button::danger)
                            .on_press(Message::ConfirmCloseDiscard),
                        button(text("保存并关闭").size(12.5))
                            .padding([6, 14])
                            .style(button::primary)
                            .on_press(Message::ConfirmCloseSave),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                ]
                .spacing(14),
            )
            .style(theme::card(p.panel_bg, p.border))
            .padding(22)
            .width(Length::Fixed(460.0))
            .into()
        }
        PendingModal::ExitWithDirtyTabs(win_id) => container(
            column![
                text("退出前是否保存修改？").size(15).color(p.warning_border),
                text("当前有未保存的标签页。选择「直接退出」仍会通过增量 WAL 保留草稿以便下次恢复。")
                    .size(13)
                    .color(p.text_primary),
                row![
                    Space::new().width(Fill),
                    button(text("取消").size(12.5))
                        .padding([6, 14])
                        .style(theme::ghost_button(p))
                        .on_press(Message::CancelModal),
                    button(text("直接退出（保留 WAL）").size(12.5))
                        .padding([6, 14])
                        .style(button::danger)
                        .on_press(Message::ConfirmExitDiscardAll(*win_id)),
                    button(text("全部保存并退出").size(12.5))
                        .padding([6, 14])
                        .style(button::primary)
                        .on_press(Message::ConfirmExitSaveAll(*win_id)),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            ]
            .spacing(14),
        )
        .style(theme::card(p.panel_bg, p.border))
        .padding(22)
        .width(Length::Fixed(480.0))
        .into(),
    }
}

/// Crisp floating right-click context menu positioned at cursor `(x, y)` with click-outside dismiss.
pub fn context_menu_overlay<'a>(
    state: &'a AppState,
    menu: &'a ContextMenuState,
    p: Palette,
) -> Element<'a, Message> {
    let menu_item = |label: &'static str, shortcut: &'static str, msg: Message| {
        button(
            row![
                text(label).size(12.5).color(p.text_primary),
                Space::new().width(Fill),
                text(shortcut).size(11).color(p.text_muted),
            ]
            .align_y(Alignment::Center),
        )
        .width(Fill)
        .padding([5, 10])
        .style(theme::ghost_button(p))
        .on_press(msg)
    };

    let items: Element<'a, Message> = match menu.kind {
        ContextMenuKind::Editor => column![
            menu_item("复制", "Cmd/Ctrl+C", Message::ContextCopy),
            menu_item("剪切", "Cmd/Ctrl+X", Message::ContextCut),
            menu_item("粘贴", "Cmd/Ctrl+V", Message::ContextPasteRequest),
            h_divider(p),
            menu_item("撤销", "Cmd/Ctrl+Z", Message::UndoActive),
            menu_item("重做", "Cmd/Ctrl+Shift+Z", Message::RedoActive),
            h_divider(p),
            menu_item("切换行注释", "Cmd/Ctrl+/", Message::ToggleCommentActive),
            menu_item("复制当前行", "Cmd/Ctrl+Shift+D", Message::DuplicateCurrentLine),
            menu_item("删除当前行", "Cmd/Ctrl+Shift+K", Message::DeleteCurrentLine),
            menu_item("上移当前行", "Alt+↑", Message::MoveLinesActive(true)),
            menu_item("下移当前行", "Alt+↓", Message::MoveLinesActive(false)),
            h_divider(p),
            menu_item("查找当前选中词", "Cmd/Ctrl+F", Message::ContextFindSelection),
            menu_item("与磁盘原文件对比差异", "Cmd/Ctrl+D", Message::CompareActiveWithDisk),
        ]
        .spacing(2)
        .into(),
        ContextMenuKind::Tab { idx } => {
            let has_path = state.tabs.get(idx).and_then(|t| t.doc.path()).is_some();
            let tab_count = state.tabs.len();
            let mut col = column![
                menu_item("关闭当前标签", "Cmd/Ctrl+W", Message::RequestCloseTab(idx)),
                menu_item("关闭其他已保存标签", "", Message::CloseOtherTabs(idx)),
                menu_item("关闭所有已保存标签", "", Message::CloseSavedTabs),
                h_divider(p),
                menu_item("在右侧分屏中打开", "", Message::OpenTabInSplit(idx)),
                menu_item("恢复刚关闭的标签", "Cmd/Ctrl+Shift+T", Message::ReopenClosedTab),
            ]
            .spacing(2);
            if tab_count > 1 {
                col = col.push(h_divider(p));
                if idx > 0 {
                    col = col.push(menu_item(
                        "向左移动标签",
                        "",
                        Message::MoveTab(idx, idx - 1),
                    ));
                }
                if idx + 1 < tab_count {
                    col = col.push(menu_item(
                        "向右移动标签",
                        "",
                        Message::MoveTab(idx, idx + 1),
                    ));
                }
            }
            if has_path {
                col = col
                    .push(h_divider(p))
                    .push(menu_item("复制文件完整路径", "", Message::CopyTabPath(idx)));
            }
            col.into()
        }
    };

    let card = container(items)
        .style(theme::card(p.panel_bg, p.border))
        .padding(6)
        .width(Length::Fixed(230.0));

    let left_pad = menu.x.clamp(8.0, 960.0);
    let top_pad = menu.y.clamp(8.0, 420.0);

    let dismiss_layer = mouse_area(container(Space::new()).width(Fill).height(Fill))
        .on_press(Message::CloseContextMenu)
        .on_right_press(Message::CloseContextMenu);

    let positioned = container(opaque(card))
        .padding(iced::Padding {
            top: top_pad,
            left: left_pad,
            right: 0.0,
            bottom: 0.0,
        })
        .width(Fill)
        .height(Fill);

    stack![dismiss_layer, positioned].into()
}

/// NyaTerminal-style floating tab switcher dropdown anchored beneath the right side of the tab bar.
pub fn tab_switcher_overlay<'a>(state: &'a AppState, p: Palette) -> Element<'a, Message> {
    let mut list = column![].spacing(4).width(Fill);

    if state.tabs.is_empty() {
        list = list.push(
            container(text("暂无打开的标签页").size(12).color(p.text_muted))
                .padding([16, 14])
                .center_x(Fill),
        );
    } else {
        for (idx, tab) in state.tabs.iter().enumerate() {
            let is_active = idx == state.active_tab;
            let icon_color = icons::file_type_color(tab.syntax_extension(), p.text_muted);
            let title_text = if tab.dirty {
                format!("● {}", tab.title)
            } else {
                tab.title.clone()
            };
            let subtitle_text = if let Some(path) = tab.doc.path() {
                path.display().to_string()
            } else {
                format!(
                    "未保存草稿 · {} · {}",
                    tab.doc.encoding().name(),
                    tab.doc.line_ending().name()
                )
            };

            let select_btn = button(
                row![
                    icons::file(15.0, icon_color),
                    column![
                        text(title_text)
                            .size(12.5)
                            .color(if is_active { p.accent } else { p.text_primary })
                            .wrapping(text::Wrapping::None),
                        text(subtitle_text)
                            .size(10.5)
                            .color(p.text_muted)
                            .wrapping(text::Wrapping::None),
                    ]
                    .spacing(2)
                    .width(Fill),
                ]
                .spacing(10)
                .align_y(Alignment::Center)
                .width(Fill),
            )
            .width(Fill)
            .padding([7, 8])
            .style(theme::ghost_button(p))
            .on_press(Message::SelectTabFromSwitcher(idx));

            let split_btn = with_tooltip(
                button(center(icons::split(13.5, p.text_muted)))
                    .width(Length::Fixed(30.0))
                    .height(Length::Fixed(30.0))
                    .padding(0)
                    .style(theme::ghost_button(p))
                    .on_press(Message::OpenTabInSplit(idx)),
                "在分屏中打开",
                tooltip::Position::Left,
                p,
            );

            let close_btn = with_tooltip(
                button(center(icons::close(13.5, p.text_muted)))
                    .width(Length::Fixed(30.0))
                    .height(Length::Fixed(30.0))
                    .padding(0)
                    .style(theme::tab_close_button(p))
                    .on_press(Message::RequestCloseTab(idx)),
                "关闭标签页",
                tooltip::Position::Left,
                p,
            );

            let item_row = container(
                row![select_btn, split_btn, close_btn]
                    .spacing(4)
                    .align_y(Alignment::Center)
                    .width(Fill),
            )
            .style(theme::tab_switcher_row(p, is_active))
            .padding([4, 6])
            .width(Fill);

            list = list.push(item_row);
        }
    }

    let header = row![
        text(format!("打开的标签页 ({})", state.tabs.len()))
            .size(11.5)
            .color(p.text_muted),
        Space::new().width(Fill),
        button(
            row![icons::plus(12.0, p.accent), text("新建").size(11.5).color(p.accent)]
                .spacing(4)
                .align_y(Alignment::Center)
        )
        .padding([3, 8])
        .style(theme::ghost_button(p))
        .on_press(Message::NewTab),
    ]
    .align_y(Alignment::Center)
    .width(Fill);

    let card = container(
        column![
            container(header).padding([8, 12]),
            h_divider(p),
            scrollable(container(list).padding(8).width(Fill))
                .style(theme::custom_scrollable(p))
                .height(Length::Shrink)
                .width(Fill),
        ]
        .spacing(0)
        .max_width(380.0),
    )
    .style(theme::tab_switcher_card(p))
    .width(Length::Fixed(360.0))
    .max_height(420.0);

    let dismiss_layer = mouse_area(container(Space::new()).width(Fill).height(Fill))
        .on_press(Message::ToggleTabSwitcher)
        .on_right_press(Message::ToggleTabSwitcher);

    let positioned = container(opaque(card))
        .padding(iced::Padding {
            top: 48.0,
            left: 0.0,
            right: 16.0,
            bottom: 0.0,
        })
        .align_x(Alignment::End)
        .align_y(Alignment::Start)
        .width(Fill)
        .height(Fill);

    stack![dismiss_layer, positioned].into()
}
