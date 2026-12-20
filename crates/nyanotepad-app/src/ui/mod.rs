mod overlays;
mod results_widget;
mod sidebar;
mod views;

use crate::icons;
use crate::state::{AppState, Message, PaneTarget, SidebarMode, tab_bar_scroll_id};
use crate::theme::{self, Palette};
use iced::advanced::layout::{self, Layout};
use iced::advanced::mouse;
use iced::advanced::renderer::{self, Quad, Renderer as _};
use iced::advanced::widget::{self, Tree, Widget};
use iced::advanced::{Clipboard, Shell};
use iced::time::Duration;
use iced::widget::{
    Space, button, center, column, container, mouse_area, row, rule, scrollable, stack, text,
    tooltip,
};
use iced::{Alignment, Background, Element, Event, Fill, Length, Rectangle, Size, Theme};

pub fn view(state: &AppState) -> Element<'_, Message> {
    let p = Palette::for_pref(state.config.theme);

    let mut right_col = column![tab_bar(state, p), h_divider(p)]
        .spacing(0)
        .width(Fill)
        .height(Fill);

    if let Some(banner) = overlays::update_banner(state, p) {
        right_col = right_col.push(banner);
        right_col = right_col.push(h_divider(p));
    }

    right_col = right_col
        .push(breadcrumbs_bar(state, p))
        .push(h_divider(p));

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
            container(
                text(format!("松开鼠标即可打开: {name}"))
                    .size(12.5)
                    .color(p.accent),
            )
            .style(theme::flat_surface(p.panel_bg))
            .padding([7, 14])
            .width(Fill),
        );
        right_col = right_col.push(h_divider(p));
    }

    if let Some(tab) = state.active_tab()
        && tab.external_change_pending
    {
        right_col = right_col.push(overlays::external_change_banner(p));
        right_col = right_col.push(h_divider(p));
    }

    // Center editor column
    let mut editor_col = column![].spacing(0).width(Fill).height(Fill);

    if state.show_find_bar {
        editor_col = editor_col.push(overlays::find_replace_bar(state, p));
        editor_col = editor_col.push(h_divider(p));
    }

    if let Some(dv) = &state.diff_view {
        editor_col = editor_col.push(views::diff_view_panel(dv, p, state.config.editor_font));
    } else if state.show_markdown_preview {
        let left_pane = container(views::main_editor_area(state, p))
            .width(Length::FillPortion(1))
            .height(Fill);
        let right_pane = container(views::markdown_preview_pane(state, p))
            .width(Length::FillPortion(1))
            .height(Fill);
        editor_col = editor_col.push(
            row![left_pane, v_divider(p), right_pane]
                .spacing(0)
                .width(Fill)
                .height(Fill),
        );
    } else if let Some(split_idx) = state.split_tab {
        let left_pane = container(views::main_editor_area(state, p))
            .width(Length::FillPortion(1))
            .height(Fill);
        let right_pane = container(views::secondary_split_pane(state, split_idx, p))
            .width(Length::FillPortion(1))
            .height(Fill);
        editor_col = editor_col.push(
            row![left_pane, v_divider(p), right_pane]
                .spacing(0)
                .width(Fill)
                .height(Fill),
        );
    } else {
        editor_col = editor_col.push(views::main_editor_area(state, p));
    }

    if state.show_find_bar && !state.find_matches.is_empty() {
        editor_col = editor_col.push(h_divider(p));
        editor_col = editor_col.push(overlays::search_results_panel(state, p));
    }

    let workspace: Element<'_, Message> = if state.show_sidebar {
        row![
            sidebar::sidebar_panel(state, p),
            sidebar_drag_splitter(p),
            editor_col
        ]
        .spacing(0)
        .width(Fill)
        .height(Fill)
        .into()
    } else {
        editor_col.into()
    };

    right_col = right_col.push(workspace);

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

    // Centered modal overlays (topmost priority: confirm > palette > quick open > settings > shortcuts > goto line > context menu)
    if let Some(modal) = &state.pending_modal {
        stack![base, overlays::floating_overlay(overlays::confirm_modal(state, modal, p))].into()
    } else if state.show_command_palette {
        stack![base, overlays::floating_overlay(overlays::command_palette(state, p))].into()
    } else if state.show_quick_open {
        stack![base, overlays::floating_overlay(overlays::quick_open_modal(state, p))].into()
    } else if state.show_settings {
        stack![base, overlays::floating_overlay(overlays::settings_panel(state, p))].into()
    } else if state.show_shortcuts {
        stack![base, overlays::floating_overlay(overlays::shortcuts_modal(p))].into()
    } else if state.show_goto_line {
        stack![base, overlays::floating_overlay(overlays::goto_line_modal(state, p))].into()
    } else if state.show_tab_switcher {
        stack![base, overlays::tab_switcher_overlay(state, p)].into()
    } else if let Some(menu) = &state.context_menu {
        stack![base, overlays::context_menu_overlay(state, menu, p)].into()
    } else {
        base.into()
    }
}

pub(crate) fn h_divider<'a>(p: Palette) -> Element<'a, Message> {
    rule::horizontal(1).style(theme::hairline_rule(p)).into()
}

pub(crate) fn v_divider<'a>(p: Palette) -> Element<'a, Message> {
    rule::vertical(1).style(theme::hairline_rule(p)).into()
}

pub(crate) fn with_tooltip<'a>(
    content: impl Into<Element<'a, Message>>,
    tip: &'static str,
    pos: tooltip::Position,
    p: Palette,
) -> Element<'a, Message> {
    tooltip(
        content,
        container(text(tip).size(11.5).color(p.text_primary))
            .style(theme::card(p.panel_bg, p.border))
            .padding([5, 9]),
        pos,
    )
    .gap(6.0)
    .delay(Duration::from_millis(320))
    .into()
}

pub(crate) fn format_bytes(bytes: u64) -> String {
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

/// Slim 44px Zed/VSCode-style left icon rail with hover tooltips on every icon.
fn activity_rail(state: &AppState, p: Palette) -> Element<'_, Message> {
    let files_active = state.show_sidebar && state.sidebar_mode == SidebarMode::Files;
    let search_active = state.show_sidebar && state.sidebar_mode == SidebarMode::FolderSearch;
    let history_active = state.show_sidebar && state.sidebar_mode == SidebarMode::History;
    let outline_active = state.show_sidebar && state.sidebar_mode == SidebarMode::Outline;

    let rail_icon = |icon: iced::widget::Svg<'static>, active: bool, tip: &'static str, msg: Message| {
        let btn = button(center(icon))
            .width(Length::Fixed(32.0))
            .height(Length::Fixed(32.0))
            .padding(0)
            .style(theme::rail_button(p, active))
            .on_press(msg);
        with_tooltip(btn, tip, tooltip::Position::Right, p)
    };

    let c = |active: bool| if active { p.accent } else { p.text_muted };

    container(
        column![
            rail_icon(
                icons::files(16.0, c(files_active)),
                files_active,
                "资源管理器 (Cmd/Ctrl+B)",
                if files_active {
                    Message::ToggleSidebar
                } else {
                    Message::SwitchSidebarMode(SidebarMode::Files)
                }
            ),
            rail_icon(
                icons::search(16.0, c(search_active)),
                search_active,
                "在文件夹中搜索 (Cmd/Ctrl+Shift+F)",
                if search_active {
                    Message::ToggleSidebar
                } else {
                    Message::OpenFolderSearch
                }
            ),
            rail_icon(
                icons::history(16.0, c(history_active)),
                history_active,
                "历史存档点",
                if history_active {
                    Message::ToggleSidebar
                } else {
                    Message::OpenHistorySidebar
                }
            ),
            rail_icon(
                icons::outline(16.0, c(outline_active)),
                outline_active,
                "Markdown 文档大纲",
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
                "命令面板 (Cmd/Ctrl+Shift+P)",
                Message::ToggleCommandPalette
            ),
            rail_icon(
                icons::keyboard(16.0, c(state.show_shortcuts)),
                state.show_shortcuts,
                "快捷键速查表 (Cmd/Ctrl+?)",
                Message::ToggleShortcuts
            ),
            rail_icon(
                icons::settings(16.0, c(state.show_settings)),
                state.show_settings,
                "设置与数据目录 (Cmd/Ctrl+,)",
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
            text(crumb_text)
                .size(11.5)
                .color(p.text_muted)
                .wrapping(text::Wrapping::None),
            Space::new().width(Fill),
        ]
        .align_y(Alignment::Center),
    )
    .style(theme::flat_surface(p.editor_bg))
    .padding([4, 14])
    .width(Fill)
    .into()
}

fn truncate_tab_title(title: &str, max_units: f32) -> String {
    let mut used = 0.0f32;
    let mut out = String::new();
    let mut truncated = false;
    for ch in title.chars() {
        let w = if ch.is_ascii() { 1.0 } else { 1.75 };
        if used + w > max_units {
            truncated = true;
            break;
        }
        used += w;
        out.push(ch);
    }
    if truncated {
        while out.chars().count() > 1 && used + 1.2 > max_units {
            if let Some(last) = out.pop() {
                used -= if last.is_ascii() { 1.0 } else { 1.75 };
            }
        }
        out.push('…');
    }
    out
}

fn tab_bar(state: &AppState, p: Palette) -> Element<'_, Message> {
    const TAB_BAR_H: f32 = 42.0;
    const ACCENT_H: f32 = 2.0;

    let c = |active: bool| if active { p.accent } else { p.text_muted };

    // NyaTerminal-style left sidebar toggle button (40px wide, full height, right hairline divider)
    let sidebar_toggle = with_tooltip(
        button(center(if state.show_sidebar {
            icons::panel_left_close(16.0, p.text_muted)
        } else {
            icons::panel_left_open(16.0, p.text_muted)
        }))
        .width(Length::Fixed(40.0))
        .height(Length::Fixed(TAB_BAR_H))
        .padding(0)
        .style(theme::tabbar_action_button(p, false))
        .on_press(Message::ToggleSidebar),
        if state.show_sidebar {
            "收起侧边栏 (Cmd/Ctrl+B)"
        } else {
            "展开侧边栏 (Cmd/Ctrl+B)"
        },
        tooltip::Position::Bottom,
        p,
    );

    let mut tabs_row = row![].spacing(0).height(Length::Fixed(TAB_BAR_H));

    for (idx, tab) in state.tabs.iter().enumerate() {
        let is_active = idx == state.active_tab;
        let is_hovered = state.hovered_tab == Some(idx);
        let is_drop_target = state
            .dragging_tab
            .is_some_and(|from| from != idx)
            && state.drag_over_tab == Some(idx);
        let icon_color = icons::file_type_color(tab.syntax_extension(), p.text_muted);

        // Compute dynamic clamped width matching NyaTerminal's min-width: 130px; max-width: 210px
        let units: f32 = tab
            .title
            .chars()
            .map(|ch| if ch.is_ascii() { 1.0 } else { 1.75 })
            .sum();
        let dirty_extra = if tab.dirty { 14.0 } else { 0.0 };
        let tab_width = (68.0 + dirty_extra + units * 7.4).clamp(134.0, 210.0);
        let max_label_units = ((tab_width - 66.0 - dirty_extra) / 7.4).max(6.0);
        let display_title = truncate_tab_title(&tab.title, max_label_units);

        let accent_bar = container(Space::new().height(Length::Fixed(ACCENT_H)))
            .width(Fill)
            .style(theme::flat_surface(if is_active {
                p.accent
            } else {
                iced::Color::TRANSPARENT
            }));

        let mut label_row = row![icons::file(14.0, icon_color)]
            .spacing(7)
            .align_y(Alignment::Center);

        if tab.dirty {
            label_row = label_row.push(text("●").size(8.5).color(p.accent));
        }

        label_row = label_row.push(
            text(display_title)
                .size(12.0)
                .color(if is_active || is_hovered {
                    p.text_primary
                } else {
                    p.text_muted
                })
                .wrapping(text::Wrapping::None),
        );

        let label_area = mouse_area(
            container(label_row)
                .width(Fill)
                .height(Length::Fixed(TAB_BAR_H - ACCENT_H))
                .padding([0, 6])
                .align_y(Alignment::Center)
                .clip(true),
        )
        .on_press(Message::TabDragStart(idx))
        .on_release(Message::TabDragEnd);

        let close_btn = button(center(icons::close(12.0, p.text_muted)))
            .width(Length::Fixed(22.0))
            .height(Length::Fixed(22.0))
            .padding(0)
            .style(theme::tab_close_button(p))
            .on_press(Message::RequestCloseTab(idx));

        let tab_body = row![label_area, close_btn]
            .spacing(2)
            .padding([0, 6])
            .align_y(Alignment::Center)
            .width(Fill)
            .height(Length::Fixed(TAB_BAR_H - ACCENT_H));

        let tab_surface = container(column![accent_bar, tab_body].spacing(0).width(Fill))
            .style(theme::tab_container(p, is_active, is_hovered))
            .width(Length::Fixed(tab_width))
            .height(Length::Fixed(TAB_BAR_H));

        let tab_with_border: Element<'_, Message> = if is_drop_target {
            row![
                container(Space::new())
                    .width(Length::Fixed(2.0))
                    .height(Length::Fixed(TAB_BAR_H))
                    .style(theme::flat_surface(p.accent)),
                tab_surface,
                v_divider(p),
            ]
            .spacing(0)
            .into()
        } else {
            row![tab_surface, v_divider(p)].spacing(0).into()
        };

        let item = mouse_area(tab_with_border)
            .on_enter(if state.dragging_tab.is_some() {
                Message::TabDragHover(idx)
            } else {
                Message::TabHoverChanged(Some(idx))
            })
            .on_exit(Message::TabHoverChanged(None))
            .on_middle_press(Message::RequestCloseTab(idx))
            .on_right_press(Message::OpenTabContextMenu(idx));

        tabs_row = tabs_row.push(item);
    }

    // Flush trailing '+' new tab button
    let new_tab_btn = with_tooltip(
        button(center(icons::plus(15.0, p.text_muted)))
            .width(Length::Fixed(38.0))
            .height(Length::Fixed(TAB_BAR_H))
            .padding(0)
            .style(theme::tabbar_action_button(p, false))
            .on_press(Message::NewTab),
        "新建标签页 (Cmd/Ctrl+N)",
        tooltip::Position::Bottom,
        p,
    );
    tabs_row = tabs_row.push(row![new_tab_btn, v_divider(p)].spacing(0));

    let tabs_scroll = tab_wheel_scroll(
        scrollable(tabs_row)
            .id(tab_bar_scroll_id())
            .style(theme::custom_scrollable(p))
            .direction(scrollable::Direction::Horizontal(
                scrollable::Scrollbar::new().width(3).scroller_width(3),
            ))
            .width(Fill)
            .height(Length::Fixed(TAB_BAR_H))
            .into(),
    );

    // Right-side NyaTerminal-style `.tabbar-actions` with left hairline divider
    let is_md = state.active_tab().is_some_and(|t| t.is_markdown());
    let flush_btn = |svg_el: iced::widget::Svg<'static>, active: bool, tip: &'static str, msg: Message| {
        let btn = button(center(svg_el))
            .width(Length::Fixed(36.0))
            .height(Length::Fixed(TAB_BAR_H))
            .padding(0)
            .style(theme::tabbar_action_button(p, active))
            .on_press(msg);
        with_tooltip(btn, tip, tooltip::Position::Bottom, p)
    };

    let tab_switcher_btn = with_tooltip(
        button(center(icons::chev_down(15.0, c(state.show_tab_switcher))))
            .width(Length::Fixed(38.0))
            .height(Length::Fixed(TAB_BAR_H))
            .padding(0)
            .style(theme::tabbar_action_button(p, state.show_tab_switcher))
            .on_press(Message::ToggleTabSwitcher),
        "标签页列表",
        tooltip::Position::Bottom,
        p,
    );

    let mut actions = row![v_divider(p), tab_switcher_btn, v_divider(p)]
        .spacing(0)
        .align_y(Alignment::Center)
        .height(Length::Fixed(TAB_BAR_H));

    if is_md || state.show_markdown_preview {
        actions = actions.push(flush_btn(
            icons::preview(15.0, c(state.show_markdown_preview)),
            state.show_markdown_preview,
            "Markdown 侧边实时预览",
            Message::ToggleMarkdownPreview,
        ));
    }

    actions = actions
        .push(flush_btn(
            icons::search(14.5, c(state.show_find_bar)),
            state.show_find_bar,
            "查找与替换 (Cmd/Ctrl+F)",
            Message::OpenFindBar(false),
        ))
        .push(flush_btn(
            icons::split(15.0, c(state.split_tab.is_some())),
            state.split_tab.is_some(),
            "双栏可编辑分屏 (Cmd/Ctrl+\\)",
            Message::ToggleSplitView,
        ))
        .push(flush_btn(
            icons::diff(15.0, c(state.diff_view.is_some())),
            state.diff_view.is_some(),
            "与磁盘原文件对比差异 (Cmd/Ctrl+D)",
            Message::CompareActiveWithDisk,
        ))
        .push(flush_btn(
            icons::open(15.0, p.text_muted),
            false,
            "打开文件 (Cmd/Ctrl+O)",
            Message::OpenFileDialog,
        ))
        .push(flush_btn(
            icons::save(15.0, p.text_muted),
            false,
            "保存当前文件 (Cmd/Ctrl+S)",
            Message::SaveActive,
        ));

    container(
        row![sidebar_toggle, v_divider(p), tabs_scroll, actions]
            .spacing(0)
            .align_y(Alignment::Center)
            .width(Fill)
            .height(Length::Fixed(TAB_BAR_H)),
    )
    .style(theme::flat_surface(p.tab_bar_bg))
    .width(Fill)
    .height(Length::Fixed(TAB_BAR_H))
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
            button(text("撤销").size(11.5)).padding([3, 8]).style(theme::ghost_button(p)).on_press(Message::UndoActive),
            button(text("重做").size(11.5)).padding([3, 8]).style(theme::ghost_button(p)).on_press(Message::RedoActive),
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

fn status_bar(state: &AppState, p: Palette) -> Element<'_, Message> {
    let Some(tab) = state.active_tab() else {
        return container(text("NyaNotepad").size(11.5).color(p.text_muted))
            .style(theme::flat_surface(p.status_bar_bg))
            .padding([4, 12])
            .width(Fill)
            .into();
    };

    let (pane, target_tab) = match state.active_pane {
        PaneTarget::Primary => (&tab.pane, tab),
        PaneTarget::Split => {
            if let Some(st) = state.split_tab.and_then(|i| state.tabs.get(i)) {
                (&state.split_pane, st)
            } else {
                (&tab.pane, tab)
            }
        }
    };

    let (ln_0, col_0, exact) = target_tab
        .doc
        .line_and_col_at_byte(pane.cursor_byte)
        .unwrap_or((0, 0, false));
    let ln_prefix = if exact { "" } else { "~" };
    let total_lines = target_tab.doc.estimated_total_lines();
    let total_prefix = if target_tab.doc.is_indexed() { "" } else { "~" };
    let sel_info = pane
        .selection_range()
        .map(|(lo, hi)| {
            let bytes = hi - lo;
            if bytes <= 256 * 1024 {
                if let Ok((s, _)) = target_tab.doc.read_selection_capped(lo, hi, 256 * 1024) {
                    let chars = s.chars().count();
                    let newlines = s.bytes().filter(|&b| b == b'\n').count();
                    if newlines > 0 {
                        format!(" (选中 {} 行, {} 字符)", newlines + 1, chars)
                    } else {
                        format!(" (选中 {} 字符)", chars)
                    }
                } else {
                    format!(" (选中 {})", format_bytes(bytes))
                }
            } else {
                format!(" (选中 {})", format_bytes(bytes))
            }
        })
        .unwrap_or_default();

    let size_text = format_bytes(target_tab.doc.total_bytes());
    let bg_tag = if state.is_saving {
        " · 保存中…"
    } else if state.is_searching || state.is_folder_searching {
        " · 搜索中…"
    } else if state.any_tab_indexing() {
        " · 索引中…"
    } else {
        ""
    };

    let left_summary = format!(
        "{ln_prefix}Ln {}, Col {}{} · {total_prefix}{} 行 · {}{}",
        ln_0 + 1,
        col_0 + 1,
        sel_info,
        total_lines,
        size_text,
        bg_tag
    );

    let tab_label = if state.config.use_spaces_for_tab {
        format!("空格:{}", state.config.tab_width)
    } else {
        "Tab".into()
    };
    let wrap_text = if state.config.word_wrap {
        "换行:开"
    } else {
        "换行:关"
    };

    container(
        row![
            button(
                text(left_summary)
                    .size(11.5)
                    .color(p.text_muted)
                    .wrapping(text::Wrapping::None)
            )
            .padding([2, 6])
            .style(theme::ghost_button(p))
            .on_press(Message::OpenGotoLine),
            Space::new().width(Fill),
            text(&state.status_toast)
                .size(11.5)
                .color(p.accent)
                .wrapping(text::Wrapping::None),
            with_tooltip(
                button(text(if target_tab.tail_mode { "Tail:开" } else { "Tail" }).size(11))
                    .padding([2, 6])
                    .style(theme::pill_toggle(p, target_tab.tail_mode))
                    .on_press(Message::ToggleTailMode),
                "切换日志实时追踪 (tail -f)",
                tooltip::Position::Top,
                p,
            ),
            with_tooltip(
                button(text(tab_label).size(11.5).color(p.text_primary))
                    .padding([2, 6])
                    .style(theme::ghost_button(p))
                    .on_press(Message::CycleTabStyle),
                "切换 Tab 缩进风格（4空格 / 2空格 / 硬制表符）",
                tooltip::Position::Top,
                p,
            ),
            with_tooltip(
                button(text(target_tab.doc.encoding().name()).size(11.5).color(p.text_primary))
                    .padding([2, 6])
                    .style(theme::ghost_button(p))
                    .on_press(Message::CycleEncoding),
                "切换文档字符编码",
                tooltip::Position::Top,
                p,
            ),
            with_tooltip(
                button(text(target_tab.doc.line_ending().name()).size(11.5).color(p.text_primary))
                    .padding([2, 6])
                    .style(theme::ghost_button(p))
                    .on_press(Message::CycleLineEnding),
                "切换换行符格式 (LF / CRLF / CR)",
                tooltip::Position::Top,
                p,
            ),
            with_tooltip(
                button(text(wrap_text).size(11.5).color(p.text_primary))
                    .padding([2, 6])
                    .style(theme::ghost_button(p))
                    .on_press(Message::ToggleWordWrap),
                "切换自动换行（行号保持精准对齐）",
                tooltip::Position::Top,
                p,
            ),
            with_tooltip(
                button(
                    text(state.config.theme.display_name())
                        .size(11.5)
                        .color(p.text_primary),
                )
                .padding([2, 6])
                .style(theme::ghost_button(p))
                .on_press(Message::ToggleTheme),
                "切换界面主题（4 套精选配色循环）",
                tooltip::Position::Top,
                p,
            ),
        ]
        .spacing(4)
        .align_y(Alignment::Center),
    )
    .style(theme::flat_surface(p.status_bar_bg))
    .padding([3, 10])
    .width(Fill)
    .into()
}

/// Interactive 4px draggable vertical divider for smooth sidebar width resizing.
fn sidebar_drag_splitter<'a>(p: Palette) -> Element<'a, Message> {
    Element::new(DragSplitter { palette: p })
}

struct DragSplitter {
    palette: Palette,
}

#[derive(Default)]
struct SplitterState {
    dragging: bool,
}

impl Widget<Message, Theme, iced::Renderer> for DragSplitter {
    fn tag(&self) -> widget::tree::Tag {
        widget::tree::Tag::of::<SplitterState>()
    }

    fn state(&self) -> widget::tree::State {
        widget::tree::State::new(SplitterState::default())
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fixed(4.0), Length::Fill)
    }

    fn layout(
        &mut self,
        _tree: &mut Tree,
        _renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        layout::Node::new(limits.resolve(Length::Fixed(4.0), Length::Fill, Size::new(4.0, 100.0)))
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
        let state = tree.state.downcast_mut::<SplitterState>();
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                if cursor.is_over(layout.bounds()) {
                    state.dragging = true;
                    shell.capture_event();
                }
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                if state.dragging {
                    state.dragging = false;
                    shell.publish(Message::SaveSidebarWidth);
                }
            }
            Event::Mouse(mouse::Event::CursorMoved { .. }) => {
                if state.dragging
                    && let Some(pos) = cursor.position()
                {
                    // Activity rail is 44px + 1px divider
                    let new_w = (pos.x - 45.0).clamp(170.0, 520.0);
                    shell.publish(Message::ResizeSidebar(new_w));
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
        let state = tree.state.downcast_ref::<SplitterState>();
        if state.dragging || cursor.is_over(layout.bounds()) {
            mouse::Interaction::ResizingHorizontally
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
        let state = tree.state.downcast_ref::<SplitterState>();
        let bounds = layout.bounds();
        let active = state.dragging || cursor.is_over(bounds);
        let line_x = bounds.x + 1.0;
        let line_w = if active { 2.0 } else { 1.0 };
        let color = if active {
            self.palette.accent
        } else {
            self.palette.border
        };
        renderer.fill_quad(
            Quad {
                bounds: Rectangle::new(
                    iced::Point::new(line_x, bounds.y),
                    Size::new(line_w, bounds.height),
                ),
                ..Quad::default()
            },
            Background::Color(color),
        );
    }
}

/// Thin wrapper around the horizontal tab strip that converts vertical mouse-wheel
/// scrolling over the tab bar into horizontal scroll (matching NyaTerminal's `handleTabListWheel`).
fn tab_wheel_scroll<'a>(content: Element<'a, Message>) -> Element<'a, Message> {
    Element::new(TabWheelScroll { content })
}

struct TabWheelScroll<'a> {
    content: Element<'a, Message>,
}

impl<'a> Widget<Message, Theme, iced::Renderer> for TabWheelScroll<'a> {
    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.content)]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.content));
    }

    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        self.content
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits)
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        if let Event::Mouse(mouse::Event::WheelScrolled { delta }) = event
            && cursor.is_over(layout.bounds())
        {
            let (dx, dy) = match *delta {
                mouse::ScrollDelta::Lines { x, y } => (x * 48.0, y * 48.0),
                mouse::ScrollDelta::Pixels { x, y } => (x, y),
            };
            if dy.abs() > dx.abs() && dy.abs() > 0.01 {
                shell.publish(Message::TabBarWheelScroll(-dy));
                shell.capture_event();
                return;
            }
        }
        self.content.as_widget_mut().update(
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        );
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        self.content.as_widget().mouse_interaction(
            &tree.children[0],
            layout,
            cursor,
            viewport,
            renderer,
        )
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        self.content.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout,
            cursor,
            viewport,
        );
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &iced::Renderer,
        viewport: &Rectangle,
        translation: iced::Vector,
    ) -> Option<iced::advanced::overlay::Element<'b, Message, Theme, iced::Renderer>> {
        self.content.as_widget_mut().overlay(
            &mut tree.children[0],
            layout,
            renderer,
            viewport,
            translation,
        )
    }
}
