mod editor_widget;
mod icons;
mod jobs;
mod state;
mod theme;
mod ui;

use iced::keyboard::{self, Key, Modifiers};
use iced::{Event, Subscription, Task, Theme, event, time, window};
use state::{AppState, Message};
use std::time::Duration;

fn main() -> iced::Result {
    iced::application(AppState::boot, AppState::update, ui::view)
        .title(AppState::window_title)
        .theme(AppState::theme)
        .subscription(subscription)
        .exit_on_close_request(false)
        .run()
}

fn subscription(state: &AppState) -> Subscription<Message> {
    // IMPORTANT: Never use unfiltered `event::listen()` — always filter out `RedrawRequested`!
    let events = if state.show_command_palette {
        event::listen_with(filter_event_with_palette)
    } else {
        event::listen_with(filter_event)
    };

    let mut subs = vec![events];
    if state.any_tail_active() {
        subs.push(time::every(Duration::from_millis(700)).map(|_| Message::ExternalWatchTick));
    } else if state.has_disk_tabs() {
        subs.push(time::every(Duration::from_millis(1600)).map(|_| Message::ExternalWatchTick));
    }
    Subscription::batch(subs)
}

fn filter_event(ev: Event, status: event::Status, win_id: window::Id) -> Option<Message> {
    match ev {
        Event::Window(window::Event::CloseRequested) => Some(Message::AppCloseRequested(win_id)),
        Event::Window(window::Event::Focused) => Some(Message::WindowFocused),
        Event::Window(window::Event::FileHovered(path)) => Some(Message::FileHovered(path)),
        Event::Window(window::Event::FilesHoveredLeft) => Some(Message::FilesHoveredLeft),
        Event::Window(window::Event::FileDropped(path)) => Some(Message::OpenPath(path)),
        Event::Keyboard(keyboard::Event::KeyPressed {
            key, modifiers, ..
        }) => map_shortcut(&key, modifiers, false, status, win_id),
        _ => None,
    }
}

fn filter_event_with_palette(
    ev: Event,
    status: event::Status,
    win_id: window::Id,
) -> Option<Message> {
    match ev {
        Event::Window(window::Event::CloseRequested) => Some(Message::AppCloseRequested(win_id)),
        Event::Window(window::Event::Focused) => Some(Message::WindowFocused),
        Event::Window(window::Event::FileHovered(path)) => Some(Message::FileHovered(path)),
        Event::Window(window::Event::FilesHoveredLeft) => Some(Message::FilesHoveredLeft),
        Event::Window(window::Event::FileDropped(path)) => Some(Message::OpenPath(path)),
        Event::Keyboard(keyboard::Event::KeyPressed {
            key, modifiers, ..
        }) => map_shortcut(&key, modifiers, true, status, win_id),
        _ => None,
    }
}

fn map_shortcut(
    key: &Key,
    modifiers: Modifiers,
    palette_open: bool,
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
        Key::Named(keyboard::key::Named::ArrowDown) if palette_open && !cmd => {
            Some(Message::CommandPaletteMove(1))
        }
        Key::Named(keyboard::key::Named::ArrowUp) if palette_open && !cmd => {
            Some(Message::CommandPaletteMove(-1))
        }
        Key::Named(keyboard::key::Named::Enter) if palette_open && !cmd && !captured => {
            Some(Message::CommandPaletteExecuteSelected)
        }
        Key::Character(c) if cmd => {
            let lower = c.to_ascii_lowercase();
            if modifiers.shift() {
                match lower.as_str() {
                    "p" => Some(Message::ToggleCommandPalette),
                    "s" => Some(Message::SaveAsActive),
                    "f" => Some(Message::OpenFolderSearch),
                    "d" if !captured => Some(Message::DuplicateCurrentLine),
                    "k" if !captured => Some(Message::DeleteCurrentLine),
                    "z" if !captured => Some(Message::RedoActive),
                    _ => None,
                }
            } else {
                match lower.as_str() {
                    "q" => Some(Message::AppCloseRequested(win_id)),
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
        match self.config.theme {
            nyanotepad_core::session::ThemePreference::Dark => Theme::Dark,
            nyanotepad_core::session::ThemePreference::Light => Theme::Light,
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
        (state, Task::batch(tasks))
    }
}
