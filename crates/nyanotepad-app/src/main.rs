#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod crash_log;
mod editor_widget;
mod icons;
mod jobs;
mod state;
mod theme;
mod ui;
mod updater;

use iced::keyboard::{self, Key, Modifiers};
use iced::{Event, Subscription, Task, Theme, event, time, window};
use state::{AppState, Message};
use std::time::Duration;

fn app_window_icon() -> Option<window::Icon> {
    const ICON_RGBA: &[u8] = include_bytes!("../assets/window_icon_64.rgba");
    window::icon::from_rgba(ICON_RGBA.to_vec(), 64, 64).ok()
}

fn main() -> iced::Result {
    if let Some(code) = updater::handle_cli_flags() {
        std::process::exit(code);
    }

    let _ = crash_log::init_crash_logging();

    let res = iced::application(AppState::boot, AppState::update, ui::view)
        .title(AppState::window_title)
        .theme(AppState::theme)
        .subscription(subscription)
        .window(window::Settings {
            icon: app_window_icon(),
            ..Default::default()
        })
        .exit_on_close_request(false)
        .run();

    if let Err(ref err) = res {
        crash_log::log_event("iced_run_error", &format!("{err:?}"));
    }
    res
}

fn subscription(state: &AppState) -> Subscription<Message> {
    // IMPORTANT: Never use unfiltered `event::listen()` — always filter out `RedrawRequested`!
    let events = if state.show_command_palette {
        event::listen_with(filter_event_with_palette)
    } else if state.show_quick_open {
        event::listen_with(filter_event_with_quick_open)
    } else {
        event::listen_with(filter_event)
    };

    let mut subs = vec![events];
    if state.dragging_tab.is_some() {
        subs.push(event::listen_with(filter_tab_drag_release));
    }
    // Pause background polling when the window is unfocused/minimized so iced_winit
    // does not trigger periodic redraws while the window is hidden or minimized.
    // Returning to the window fires `WindowFocused`, which immediately checks disk changes.
    if state.window_focused {
        if state.any_tail_active() {
            subs.push(time::every(Duration::from_millis(700)).map(|_| Message::ExternalWatchTick));
        } else if state.has_disk_tabs() {
            subs.push(
                time::every(Duration::from_millis(1600)).map(|_| Message::ExternalWatchTick),
            );
        }
    }
    Subscription::batch(subs)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ModalKeyMode {
    Normal,
    CommandPalette,
    QuickOpen,
}

fn filter_event(ev: Event, status: event::Status, win_id: window::Id) -> Option<Message> {
    dispatch_event(ev, status, win_id, ModalKeyMode::Normal)
}

fn filter_event_with_palette(
    ev: Event,
    status: event::Status,
    win_id: window::Id,
) -> Option<Message> {
    dispatch_event(ev, status, win_id, ModalKeyMode::CommandPalette)
}

fn filter_event_with_quick_open(
    ev: Event,
    status: event::Status,
    win_id: window::Id,
) -> Option<Message> {
    dispatch_event(ev, status, win_id, ModalKeyMode::QuickOpen)
}

fn filter_tab_drag_release(
    ev: Event,
    _status: event::Status,
    _win_id: window::Id,
) -> Option<Message> {
    if matches!(
        ev,
        Event::Mouse(iced::mouse::Event::ButtonReleased(iced::mouse::Button::Left))
    ) {
        Some(Message::TabDragEnd)
    } else {
        None
    }
}

fn dispatch_event(
    ev: Event,
    status: event::Status,
    win_id: window::Id,
    mode: ModalKeyMode,
) -> Option<Message> {
    match ev {
        Event::Window(window::Event::CloseRequested) => Some(Message::AppCloseRequested(win_id)),
        Event::Window(window::Event::Focused) => Some(Message::WindowFocused),
        Event::Window(window::Event::Unfocused) => Some(Message::WindowUnfocused),
        Event::Window(window::Event::FileHovered(path)) => Some(Message::FileHovered(path)),
        Event::Window(window::Event::FilesHoveredLeft) => Some(Message::FilesHoveredLeft),
        Event::Window(window::Event::FileDropped(path)) => Some(Message::OpenPath(path)),
        Event::Keyboard(keyboard::Event::KeyPressed {
            key, modifiers, ..
        }) => map_shortcut(&key, modifiers, mode, status, win_id),
        _ => None,
    }
}

fn map_shortcut(
    key: &Key,
    modifiers: Modifiers,
    mode: ModalKeyMode,
    status: event::Status,
    win_id: window::Id,
) -> Option<Message> {
    let cmd = modifiers.command();
    let captured = status == event::Status::Captured;

    match key {
        Key::Named(keyboard::key::Named::Escape) => Some(Message::DismissOverlays),
        Key::Named(keyboard::key::Named::F3) if !cmd => {
            if modifiers.shift() {
                Some(Message::FindPrevMatch)
            } else {
                Some(Message::FindNextMatch)
            }
        }
        Key::Named(keyboard::key::Named::Tab) if modifiers.control() && !cmd => {
            if modifiers.shift() {
                Some(Message::CycleTab(-1))
            } else {
                Some(Message::CycleTab(1))
            }
        }
        Key::Named(keyboard::key::Named::ArrowDown) if mode == ModalKeyMode::CommandPalette && !cmd => {
            Some(Message::CommandPaletteMove(1))
        }
        Key::Named(keyboard::key::Named::ArrowUp) if mode == ModalKeyMode::CommandPalette && !cmd => {
            Some(Message::CommandPaletteMove(-1))
        }
        Key::Named(keyboard::key::Named::Enter)
            if mode == ModalKeyMode::CommandPalette && !cmd && !captured =>
        {
            Some(Message::CommandPaletteExecuteSelected)
        }
        Key::Named(keyboard::key::Named::ArrowDown) if mode == ModalKeyMode::QuickOpen && !cmd => {
            Some(Message::QuickOpenMove(1))
        }
        Key::Named(keyboard::key::Named::ArrowUp) if mode == ModalKeyMode::QuickOpen && !cmd => {
            Some(Message::QuickOpenMove(-1))
        }
        Key::Named(keyboard::key::Named::Enter)
            if mode == ModalKeyMode::QuickOpen && !cmd && !captured =>
        {
            Some(Message::QuickOpenExecuteSelected)
        }
        Key::Character(c) if cmd => {
            let lower = c.to_ascii_lowercase();
            if modifiers.shift() {
                match lower.as_str() {
                    "p" => Some(Message::ToggleCommandPalette),
                    "s" => Some(Message::SaveAsActive),
                    "f" => Some(Message::OpenFolderSearch),
                    "t" => Some(Message::ReopenClosedTab),
                    "[" | "{" => Some(Message::CycleTab(-1)),
                    "]" | "}" => Some(Message::CycleTab(1)),
                    "?" | "/" => Some(Message::ToggleShortcuts),
                    "d" if !captured => Some(Message::DuplicateCurrentLine),
                    "k" if !captured => Some(Message::DeleteCurrentLine),
                    "z" if !captured => Some(Message::RedoActive),
                    _ => None,
                }
            } else {
                match lower.as_str() {
                    "q" => Some(Message::AppCloseRequested(win_id)),
                    "p" => Some(Message::ToggleQuickOpen),
                    "n" => Some(Message::NewTab),
                    "o" => Some(Message::OpenFileDialog),
                    "s" => Some(Message::SaveActive),
                    "w" => Some(Message::RequestCloseActiveTab),
                    "f" => Some(Message::OpenFindBar(false)),
                    "h" => Some(Message::OpenFindBar(true)),
                    "g" => Some(Message::OpenGotoLine),
                    "b" => Some(Message::ToggleSidebar),
                    "d" => Some(Message::CompareActiveWithDisk),
                    "\\" => Some(Message::ToggleSplitView),
                    "," => Some(Message::ToggleSettings),
                    "/" if !captured => Some(Message::ToggleCommentActive),
                    "z" if !captured => Some(Message::UndoActive),
                    "y" if !captured => Some(Message::RedoActive),
                    "=" | "+" => Some(Message::AdjustFontSize(1.0)),
                    "-" => Some(Message::AdjustFontSize(-1.0)),
                    "1" => Some(Message::SelectTab(0)),
                    "2" => Some(Message::SelectTab(1)),
                    "3" => Some(Message::SelectTab(2)),
                    "4" => Some(Message::SelectTab(3)),
                    "5" => Some(Message::SelectTab(4)),
                    "6" => Some(Message::SelectTab(5)),
                    "7" => Some(Message::SelectTab(6)),
                    "8" => Some(Message::SelectTab(7)),
                    "9" => Some(Message::SelectTab(8)),
                    _ => None,
                }
            }
        }
        _ => None,
    }
}

impl AppState {
    pub fn theme(&self) -> Theme {
        if self.config.theme.is_dark() {
            Theme::Dark
        } else {
            Theme::Light
        }
    }

    pub fn window_title(&self) -> String {
        if let Some(tab) = self.active_tab() {
            let dirty = if tab.dirty { "● " } else { "" };
            format!("{dirty}{} — NyaNotepad", tab.title)
        } else {
            "NyaNotepad".to_string()
        }
    }

    pub fn boot() -> (Self, Task<Message>) {
        let mut state = Self::new_and_restore();
        let mut tasks = vec![iced::widget::operation::focus(state::primary_editor_id())];
        tasks.push(state.schedule_missing_line_indexes());
        if state.config.auto_check_updates {
            tasks.push(state.start_update_check(false));
        }
        (state, Task::batch(tasks))
    }
}
