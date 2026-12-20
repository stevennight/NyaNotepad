use crate::encoding::{LineEnding, TextEncoding};
use crate::error::Result;
use crate::paths::DataPaths;
use serde::{Deserialize, Serialize};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

pub const CONFIG_FORMAT_VERSION: u32 = 1;
pub const SESSION_FORMAT_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThemePreference {
    Dark,
    OneDark,
    Light,
    WarmPaper,
}

impl ThemePreference {
    pub const ALL: &'static [Self] = &[
        Self::Dark,
        Self::OneDark,
        Self::Light,
        Self::WarmPaper,
    ];

    pub fn is_dark(self) -> bool {
        matches!(self, Self::Dark | Self::OneDark)
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Dark => "Tokyo Dark",
            Self::OneDark => "One Dark",
            Self::Light => "GitHub Light",
            Self::WarmPaper => "Warm Paper",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Dark => Self::OneDark,
            Self::OneDark => Self::Light,
            Self::Light => Self::WarmPaper,
            Self::WarmPaper => Self::Dark,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum EditorFontPreference {
    #[default]
    AutoMonospace,
    SystemSans,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateChannel {
    #[default]
    Stable,
    Beta,
}

impl UpdateChannel {
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Stable => "正式版",
            Self::Beta => "测试版",
        }
    }

    pub fn resolve_for_version(preferred: Option<Self>, current_version: &str) -> Self {
        if let Some(channel) = preferred {
            return channel;
        }
        if current_version.contains('-') {
            Self::Beta
        } else {
            Self::Stable
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_tab_width() -> usize {
    4
}

fn default_sidebar_width() -> f32 {
    250.0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub format_version: u32,
    pub theme: ThemePreference,
    pub show_compact_toolbar: bool,
    pub word_wrap: bool,
    pub auto_reload_clean_tabs: bool,
    pub prompt_on_exit_dirty: bool,
    pub font_size: f32,
    #[serde(default = "default_true")]
    pub use_spaces_for_tab: bool,
    #[serde(default = "default_tab_width")]
    pub tab_width: usize,
    #[serde(default)]
    pub editor_font: EditorFontPreference,
    #[serde(default = "default_sidebar_width")]
    pub sidebar_width: f32,
    #[serde(default)]
    pub recent_files: Vec<PathBuf>,
    #[serde(default)]
    pub update_channel: Option<UpdateChannel>,
    #[serde(default = "default_true")]
    pub auto_check_updates: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            format_version: CONFIG_FORMAT_VERSION,
            theme: ThemePreference::Dark,
            show_compact_toolbar: false,
            word_wrap: false,
            auto_reload_clean_tabs: true,
            prompt_on_exit_dirty: false, // Notepad++ seamless session by default
            font_size: 14.0,
            use_spaces_for_tab: true,
            tab_width: 4,
            editor_font: EditorFontPreference::AutoMonospace,
            sidebar_width: 250.0,
            recent_files: Vec::new(),
            update_channel: None,
            auto_check_updates: true,
        }
    }
}

impl AppConfig {
    pub fn load(paths: &DataPaths) -> Self {
        let path = paths.config_file();
        let Ok(raw) = std::fs::read_to_string(&path) else {
            return Self::default();
        };
        toml::from_str(&raw).unwrap_or_default()
    }

    pub fn save(&self, paths: &DataPaths) -> Result<()> {
        paths.ensure_dirs()?;
        let content =
            toml::to_string_pretty(self).map_err(|e| std::io::Error::other(e.to_string()))?;
        atomic_write_bytes(&paths.config_file(), content.as_bytes())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionTabRecord {
    pub id: String,
    pub title: String,
    pub file_path: Option<PathBuf>,
    pub encoding: TextEncoding,
    pub line_ending: LineEnding,
    pub dirty: bool,
    #[serde(default)]
    pub scroll_ratio: f64,
    /// Legacy full draft overlay filename inside `<DataDir>/wal/`.
    #[serde(default)]
    pub draft_file: Option<String>,
    /// Incremental CRC32 WAL filename inside `<DataDir>/wal/` (works for both small & multi-GB files!).
    #[serde(default)]
    pub wal_file: Option<String>,
    #[serde(default)]
    pub cursor_byte: u64,
    #[serde(default)]
    pub top_line: u64,
    #[serde(default)]
    pub scroll_x: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSnapshot {
    pub format_version: u32,
    pub active_tab: usize,
    pub tabs: Vec<SessionTabRecord>,
}

impl Default for SessionSnapshot {
    fn default() -> Self {
        Self {
            format_version: SESSION_FORMAT_VERSION,
            active_tab: 0,
            tabs: Vec::new(),
        }
    }
}

impl SessionSnapshot {
    pub fn load(paths: &DataPaths) -> Option<Self> {
        let path = paths.sessions_dir().join("session.toml");
        let raw = std::fs::read_to_string(path).ok()?;
        let snap: Self = toml::from_str(&raw).ok()?;
        if snap.format_version != SESSION_FORMAT_VERSION {
            return None;
        }
        Some(snap)
    }

    pub fn save(&self, paths: &DataPaths) -> Result<()> {
        paths.ensure_dirs()?;
        let content =
            toml::to_string_pretty(self).map_err(|e| std::io::Error::other(e.to_string()))?;
        let path = paths.sessions_dir().join("session.toml");
        atomic_write_bytes(&path, content.as_bytes())
    }
}

/// Write a draft/recovery overlay file atomically into `<DataDir>/wal/<filename>`.
pub fn write_draft_file(paths: &DataPaths, filename: &str, bytes: &[u8]) -> Result<()> {
    paths.ensure_dirs()?;
    let target = paths.wal_dir().join(filename);
    atomic_write_bytes(&target, bytes)
}

pub fn read_draft_file(paths: &DataPaths, filename: &str) -> Result<Vec<u8>> {
    let target = paths.wal_dir().join(filename);
    Ok(std::fs::read(target)?)
}

pub fn remove_draft_file(paths: &DataPaths, filename: &str) {
    let target = paths.wal_dir().join(filename);
    let _ = std::fs::remove_file(target);
}

fn atomic_write_bytes(target: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = target.with_extension("nyatmp");
    {
        let mut f = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    #[cfg(windows)]
    {
        if target.exists() {
            let _ = std::fs::remove_file(target);
        }
    }
    std::fs::rename(&tmp, target)?;
    Ok(())
}
