use iced::widget::{markdown, text_editor};
use iced::{Task, window};
use nyanotepad_core::Document;
use nyanotepad_core::checkpoint::{
    CheckpointEntry, create_checkpoint, document_key, list_checkpoints, load_checkpoint_bytes,
};
use nyanotepad_core::diff::{
    LargeFileDiffReport, TextDiffReport, diff_large_files_chunked, diff_lines,
};
use nyanotepad_core::encoding::{LineEnding, TextEncoding};
use nyanotepad_core::markdown::{
    MarkdownHeading, extract_markdown_outline, is_markdown_extension,
};
use nyanotepad_core::paths::DataPaths;
use nyanotepad_core::search::{
    FolderSearchHit, SearchMatch, SearchOptions, TreeEntry, list_workspace_tree,
    replace_all_in_str, search_directory, search_document,
};
use nyanotepad_core::session::{
    AppConfig, SessionSnapshot, SessionTabRecord, ThemePreference, read_draft_file,
    remove_draft_file, write_draft_file,
};
use nyanotepad_core::source::PagedFileSource;
use nyanotepad_core::text_tools::{TextTransform, apply_transform};
use std::path::PathBuf;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// Threshold above which a file opens in O(1) Sliding-Window Editable Mode (4 MiB).
pub const LARGE_FILE_THRESHOLD: u64 = 4 * 1024 * 1024;
/// Active editable window size for multi-MB/GB files (~64 KiB, ~400-600 lines).
pub const LARGE_WINDOW_BYTES: usize = 64 * 1024;

pub enum TabViewMode {
    Normal {
        content: text_editor::Content,
        scroll_top_line: f32,
    },
    LargeVirtual {
        content: text_editor::Content,
        window_start_byte: u64,
        window_orig_byte_len: u64,
        window_dirty: bool,
        approx_start_line: u64,
        scroll_ratio: f64,
        scroll_top_line: f32,
        last_read_us: u128,
    },
}

pub struct DocumentTab {
    pub id: String,
    pub title: String,
    pub doc: Document,
    pub mode: TabViewMode,
    pub dirty: bool,
    pub external_change_pending: bool,
    pub tail_mode: bool,
    pub draft_file: Option<String>,
}

impl DocumentTab {
    pub fn is_large_mode(&self) -> bool {
        matches!(self.mode, TabViewMode::LargeVirtual { .. })
    }

    pub fn syntax_extension(&self) -> &str {
        self.doc
            .path()
            .and_then(|p| p.extension())
            .and_then(|s| s.to_str())
            .unwrap_or("txt")
    }

    pub fn is_markdown(&self) -> bool {
        is_markdown_extension(self.syntax_extension())
    }

    pub fn commit_large_window_if_dirty(&mut self) -> Result<(), String> {
        if let TabViewMode::LargeVirtual {
            content,
            window_start_byte,
            window_orig_byte_len,
            window_dirty,
            ..
        } = &mut self.mode
            && *window_dirty
        {
            let edited = content.text();
            let new_len = self
                .doc
                .commit_editable_window(*window_start_byte, *window_orig_byte_len, &edited)
                .map_err(|e| e.to_string())?;
            *window_orig_byte_len = new_len;
            *window_dirty = false;
        }
        Ok(())
    }

    pub fn refresh_large_viewport(&mut self) {
        let _ = self.commit_large_window_if_dirty();
        let ratio = match &self.mode {
            TabViewMode::LargeVirtual { scroll_ratio, .. } => *scroll_ratio,
            _ => return,
        };
        let t0 = Instant::now();
        let total = self.doc.total_bytes();
        let approx_off = ((total as f64) * ratio.clamp(0.0, 1.0)) as u64;
        // If near the very end, back up by half a window so the last screen is full
        let target_off = if ratio >= 0.995 {
            total.saturating_sub((LARGE_WINDOW_BYTES / 2) as u64)
        } else {
            approx_off
        };

        if let Ok(win) = self.doc.read_editable_window(target_off, LARGE_WINDOW_BYTES)
            && let TabViewMode::LargeVirtual {
                content,
                window_start_byte,
                window_orig_byte_len,
                window_dirty,
                approx_start_line,
                scroll_top_line,
                last_read_us,
                ..
            } = &mut self.mode
        {
            *content = text_editor::Content::with_text(&win.text_lf);
            *window_start_byte = win.start_byte;
            *window_orig_byte_len = win.byte_len;
            *window_dirty = false;
            *approx_start_line = win.approx_start_line;
            *scroll_top_line = 0.0;
            *last_read_us = t0.elapsed().as_micros();
        }
    }

    /// Seamlessly slide the large-file editing window forward (`+1`) or backward (`-1`)
    /// by half a window (`32 KiB`) with 50% overlap when the user scrolls or arrows past an edge.
    pub fn slide_large_window(&mut self, forward: bool) -> bool {
        let total = self.doc.total_bytes();
        let (cur_start, cur_len) = match &self.mode {
            TabViewMode::LargeVirtual {
                window_start_byte,
                window_orig_byte_len,
                ..
            } => (*window_start_byte, *window_orig_byte_len),
            _ => return false,
        };

        let half = (LARGE_WINDOW_BYTES / 2) as u64;
        let next_off = if forward {
            if cur_start + cur_len >= total {
                return false;
            }
            (cur_start + half).min(total.saturating_sub(1))
        } else {
            if cur_start == 0 {
                return false;
            }
            cur_start.saturating_sub(half)
        };

        let _ = self.commit_large_window_if_dirty();
        let t0 = Instant::now();
        let Ok(win) = self.doc.read_editable_window(next_off, LARGE_WINDOW_BYTES) else {
            return false;
        };

        if let TabViewMode::LargeVirtual {
            content,
            window_start_byte,
            window_orig_byte_len,
            window_dirty,
            approx_start_line,
            scroll_ratio,
            scroll_top_line,
            last_read_us,
        } = &mut self.mode
        {
            let mut new_content = text_editor::Content::with_text(&win.text_lf);
            let new_lines = new_content.line_count().max(1);
            // Position inside the overlapping middle so continuous scrolling feels seamless
            let target_line = if forward {
                (new_lines / 4).min(new_lines.saturating_sub(1))
            } else {
                ((new_lines * 3) / 4).min(new_lines.saturating_sub(1))
            };
            if target_line > 0 {
                new_content.perform(text_editor::Action::Scroll {
                    lines: target_line as i32,
                });
            }
            *content = new_content;
            *window_start_byte = win.start_byte;
            *window_orig_byte_len = win.byte_len;
            *window_dirty = false;
            *approx_start_line = win.approx_start_line;
            *scroll_ratio = if total > 0 {
                (win.start_byte as f64 / total as f64).clamp(0.0, 1.0)
            } else {
                0.0
            };
            *scroll_top_line = target_line as f32;
            *last_read_us = t0.elapsed().as_micros();
            return true;
        }
        false
    }

    /// Jump cursor and viewport to a 1-based line number in BOTH Normal and LargeVirtual modes.
    pub fn jump_to_line(&mut self, line_1based: u64) -> Result<(), String> {
        let target_line = line_1based.max(1);
        if self.is_large_mode() {
            let off = self
                .doc
                .byte_offset_of_line(target_line)
                .map_err(|e| e.to_string())?;
            self.jump_to_byte_offset(off);
            if let TabViewMode::LargeVirtual {
                approx_start_line, ..
            } = &mut self.mode
            {
                *approx_start_line = target_line;
            }
            return Ok(());
        }

        if let TabViewMode::Normal {
            content,
            scroll_top_line,
        } = &mut self.mode
        {
            let max_idx = content.line_count().saturating_sub(1);
            let target_idx = (target_line as usize).saturating_sub(1).min(max_idx);
            content.perform(text_editor::Action::Move(
                text_editor::Motion::DocumentStart,
            ));
            for _ in 0..target_idx {
                content.perform(text_editor::Action::Move(text_editor::Motion::Down));
            }
            *scroll_top_line = target_idx.saturating_sub(4) as f32;
        }
        Ok(())
    }

    pub fn jump_to_byte_offset(&mut self, byte_offset: u64) {
        let _ = self.commit_large_window_if_dirty();
        let total = self.doc.total_bytes().max(1);
        if let TabViewMode::LargeVirtual { scroll_ratio, .. } = &mut self.mode {
            *scroll_ratio = (byte_offset as f64 / total as f64).clamp(0.0, 1.0);
        }
        self.refresh_large_viewport();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarMode {
    Files,
    FolderSearch,
    History,
    Outline,
}

#[derive(Debug, Clone)]
pub enum DiffPayload {
    Text(TextDiffReport),
    LargeChunk(LargeFileDiffReport),
}

#[derive(Debug, Clone)]
pub struct DiffViewState {
    pub title: String,
    pub left_label: String,
    pub right_label: String,
    pub payload: DiffPayload,
    pub context_only: bool,
    pub raw_left: Option<String>,
    pub raw_right: Option<String>,
}

#[derive(Debug, Clone)]
pub enum PendingModal {
    CloseDirtyTab(usize),
    ExitWithDirtyTabs(window::Id),
}

#[derive(Debug, Clone)]
pub enum Message {
    NewTab,
    SelectTab(usize),
    RequestCloseTab(usize),
    RequestCloseActiveTab,
    ConfirmCloseSave,
    ConfirmCloseDiscard,
    CancelModal,

    OpenFileDialog,
    OpenFolderDialog,
    OpenPath(PathBuf),
    FileHovered(PathBuf),
    FilesHoveredLeft,
    SaveActive,
    SaveAsActive,

    EditorAction(text_editor::Action),
    LargeScrollChanged(f64),
    LargePageStep(i64),

    // Go to Line
    OpenGotoLine,
    GotoLineInputChanged(String),
    SubmitGotoLine,
    JumpToLine(u64),

    // Phase 1: Find & Replace
    OpenFindBar(bool),
    CloseFindBar,
    FindQueryChanged(String),
    ReplaceTextChanged(String),
    ToggleFindCase,
    ToggleFindRegex,
    ToggleFindWholeWord,
    RunFindInActive,
    FindNextMatch,
    FindPrevMatch,
    RunReplaceAllInActive,
    JumpToSearchMatch(usize),
    DuplicateCurrentLine,
    DeleteCurrentLine,

    // Phase 1: Sidebar & Folder Search
    ToggleSidebar,
    SwitchSidebarMode(SidebarMode),
    OpenFolderSearch,
    FolderSearchQueryChanged(String),
    RunFolderSearch,
    OpenFolderHit(PathBuf, u64, usize),

    // Phase 1: Split View
    ToggleSplitView,
    SelectSplitTab(usize),

    // Phase 1: Text Tools
    ApplyTextTool(TextTransform),

    // Phase 2: Diff, Checkpoints, Tail
    CompareActiveWithDisk,
    CompareActiveWithSplit,
    ToggleDiffContextOnly,
    CloseDiffView,
    OpenHistorySidebar,
    CheckpointLabelChanged(String),
    CreateManualCheckpoint,
    CompareWithCheckpoint(usize),
    RestoreCheckpoint(usize),
    ToggleTailMode,
    TailTick,

    // Phase 3: Markdown, Settings, Font Zoom
    ToggleMarkdownPreview,
    OpenMarkdownOutline,
    MarkdownLinkClicked(markdown::Uri),
    ToggleSettings,
    AdjustFontSize(f32),
    PickCustomDataDir,
    ResetCustomDataDir,

    // External file changes
    WindowFocused,
    CheckExternalChanges,
    ReloadExternalActive,
    DismissExternalBanner,

    // Status bar & settings toggles
    CycleEncoding,
    CycleLineEnding,
    ToggleWordWrap,
    ToggleTheme,
    ToggleCompactToolbar,
    TogglePromptOnExit,
    ToggleAutoReloadClean,

    // Command Palette
    ToggleCommandPalette,
    CommandQueryChanged(String),
    CommandPaletteMove(i32),
    CommandPaletteExecuteSelected,
    ExecuteCommand(CommandId),
    DismissOverlays,

    // Lifecycle
    AppCloseRequested(window::Id),
    ConfirmExitSaveAll(window::Id),
    ConfirmExitDiscardAll(window::Id),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandId {
    NewTab,
    OpenFile,
    OpenFolder,
    Save,
    SaveAs,
    Find,
    Replace,
    GotoLine,
    FolderSearch,
    ToggleSidebar,
    ToggleSplitView,
    CompareWithDisk,
    CompareWithSplit,
    OpenHistory,
    CreateCheckpoint,
    ToggleTailMode,
    ToggleMarkdownPreview,
    OpenMarkdownOutline,
    OpenSettings,
    ZoomIn,
    ZoomOut,
    ToggleTheme,
    ToggleCompactToolbar,
    ToggleWordWrap,
    TogglePromptOnExit,
    ToggleAutoReloadClean,
    CycleEncoding,
    CycleLineEnding,
    CheckExternalChanges,
    SortAsc,
    SortDesc,
    DedupLines,
    RemoveEmptyLines,
    TrimTrailing,
    FormatJson,
    MinifyJson,
    ToUpper,
    ToLower,
}

pub struct CommandSpec {
    pub id: CommandId,
    pub label: &'static str,
    pub shortcut: &'static str,
}

pub const COMMANDS: &[CommandSpec] = &[
    CommandSpec { id: CommandId::NewTab, label: "新建标签页 (New Tab)", shortcut: "Cmd/Ctrl+N" },
    CommandSpec { id: CommandId::OpenFile, label: "打开文件 (Open File)", shortcut: "Cmd/Ctrl+O" },
    CommandSpec { id: CommandId::OpenFolder, label: "打开文件夹工作区 (Open Folder)", shortcut: "" },
    CommandSpec { id: CommandId::Save, label: "保存当前文件 (Save)", shortcut: "Cmd/Ctrl+S" },
    CommandSpec { id: CommandId::SaveAs, label: "另存为 (Save As)", shortcut: "Cmd/Ctrl+Shift+S" },
    CommandSpec { id: CommandId::Find, label: "查找 (Find in File)", shortcut: "Cmd/Ctrl+F" },
    CommandSpec { id: CommandId::Replace, label: "查找并替换 (Find & Replace)", shortcut: "Cmd/Ctrl+H" },
    CommandSpec { id: CommandId::GotoLine, label: "跳转到指定行号 (Go to Line)", shortcut: "Cmd/Ctrl+G" },
    CommandSpec { id: CommandId::FolderSearch, label: "在文件夹中搜索 (Search in Folder)", shortcut: "Cmd/Ctrl+Shift+F" },
    CommandSpec { id: CommandId::ToggleSidebar, label: "显示 / 隐藏左侧边栏 (Toggle Sidebar)", shortcut: "Cmd/Ctrl+B" },
    CommandSpec { id: CommandId::ToggleSplitView, label: "开启 / 关闭左右分屏 (Toggle Split View)", shortcut: "Cmd/Ctrl+\\" },
    CommandSpec { id: CommandId::CompareWithDisk, label: "差异对比：当前编辑 vs 磁盘原文件 (Diff vs Disk)", shortcut: "Cmd/Ctrl+D" },
    CommandSpec { id: CommandId::CompareWithSplit, label: "差异对比：当前标签 vs 分屏标签 (Diff vs Split)", shortcut: "" },
    CommandSpec { id: CommandId::OpenHistory, label: "查看历史存档点面板 (Checkpoint History)", shortcut: "" },
    CommandSpec { id: CommandId::CreateCheckpoint, label: "创建手动存档点 (Create Checkpoint)", shortcut: "" },
    CommandSpec { id: CommandId::ToggleTailMode, label: "开启 / 关闭日志实时追踪 (tail -f)", shortcut: "" },
    CommandSpec { id: CommandId::ToggleMarkdownPreview, label: "Markdown：开启 / 关闭侧边实时预览", shortcut: "" },
    CommandSpec { id: CommandId::OpenMarkdownOutline, label: "Markdown：打开文档大纲 (Outline)", shortcut: "" },
    CommandSpec { id: CommandId::OpenSettings, label: "打开设置与数据目录配置 (Settings)", shortcut: "Cmd/Ctrl+," },
    CommandSpec { id: CommandId::ZoomIn, label: "放大编辑器字号 (Zoom In)", shortcut: "Cmd/Ctrl++" },
    CommandSpec { id: CommandId::ZoomOut, label: "缩小编辑器字号 (Zoom Out)", shortcut: "Cmd/Ctrl+-" },
    CommandSpec { id: CommandId::ToggleTheme, label: "切换浅色 / 深色主题 (Toggle Theme)", shortcut: "" },
    CommandSpec { id: CommandId::ToggleCompactToolbar, label: "显示 / 隐藏紧凑工具栏 (Toggle Toolbar)", shortcut: "" },
    CommandSpec { id: CommandId::ToggleWordWrap, label: "切换自动换行 (Toggle Word Wrap)", shortcut: "" },
    CommandSpec { id: CommandId::CycleEncoding, label: "切换文档编码 (Cycle Encoding)", shortcut: "" },
    CommandSpec { id: CommandId::CycleLineEnding, label: "切换换行符 LF / CRLF / CR (Cycle EOL)", shortcut: "" },
    CommandSpec { id: CommandId::SortAsc, label: "文本工具：按行升序排序 (Sort Lines A→Z)", shortcut: "" },
    CommandSpec { id: CommandId::SortDesc, label: "文本工具：按行降序排序 (Sort Lines Z→A)", shortcut: "" },
    CommandSpec { id: CommandId::DedupLines, label: "文本工具：去除重复行 (Deduplicate Lines)", shortcut: "" },
    CommandSpec { id: CommandId::RemoveEmptyLines, label: "文本工具：移除空行 (Remove Empty Lines)", shortcut: "" },
    CommandSpec { id: CommandId::TrimTrailing, label: "文本工具：清除行尾空白 (Trim Trailing Spaces)", shortcut: "" },
    CommandSpec { id: CommandId::FormatJson, label: "文本工具：JSON 格式化美化 (Pretty JSON)", shortcut: "" },
    CommandSpec { id: CommandId::MinifyJson, label: "文本工具：JSON 压缩为单行 (Minify JSON)", shortcut: "" },
    CommandSpec { id: CommandId::ToUpper, label: "文本工具：全部转为大写 (UPPERCASE)", shortcut: "" },
    CommandSpec { id: CommandId::ToLower, label: "文本工具：全部转为小写 (lowercase)", shortcut: "" },
    CommandSpec { id: CommandId::TogglePromptOnExit, label: "切换退出策略：无感持久会话 / 退出时询问", shortcut: "" },
    CommandSpec { id: CommandId::ToggleAutoReloadClean, label: "切换干净标签页外部变更自动重载", shortcut: "" },
    CommandSpec { id: CommandId::CheckExternalChanges, label: "立即检查磁盘外部修改", shortcut: "" },
];

pub struct AppState {
    pub paths: DataPaths,
    pub config: AppConfig,
    pub tabs: Vec<DocumentTab>,
    pub active_tab: usize,
    pub split_tab: Option<usize>,
    pub untitled_counter: usize,
    pub status_toast: String,

    // Find & Replace state
    pub show_find_bar: bool,
    pub show_replace_row: bool,
    pub find_query: String,
    pub replace_text: String,
    pub find_case_sensitive: bool,
    pub find_use_regex: bool,
    pub find_whole_word: bool,
    pub find_matches: Vec<SearchMatch>,
    pub find_current_idx: Option<usize>,
    pub find_truncated: bool,

    // Sidebar / Workspace folder state
    pub show_sidebar: bool,
    pub sidebar_mode: SidebarMode,
    pub workspace_root: Option<PathBuf>,
    pub workspace_tree: Vec<TreeEntry>,
    pub folder_search_query: String,
    pub folder_search_hits: Vec<FolderSearchHit>,
    pub folder_search_summary: String,

    // Overlays & Phase 2/3 Diff / History / Markdown / Settings
    pub diff_view: Option<DiffViewState>,
    pub checkpoints: Vec<CheckpointEntry>,
    pub checkpoint_label_input: String,
    pub show_markdown_preview: bool,
    pub markdown_preview: markdown::Content,
    pub markdown_outline: Vec<MarkdownHeading>,
    pub show_settings: bool,
    pub show_goto_line: bool,
    pub goto_line_input: String,
    pub show_command_palette: bool,
    pub command_query: String,
    pub command_selected_idx: usize,
    pub pending_modal: Option<PendingModal>,
    pub hovered_file: Option<PathBuf>,
}

impl AppState {
    pub fn new_and_restore() -> Self {
        let paths = DataPaths::resolve(None, None);
        let _ = paths.ensure_dirs();
        let config = AppConfig::load(&paths);

        let mut app = Self {
            paths,
            config,
            tabs: Vec::new(),
            active_tab: 0,
            split_tab: None,
            untitled_counter: 1,
            status_toast: "已保护 ✓".into(),
            show_find_bar: false,
            show_replace_row: false,
            find_query: String::new(),
            replace_text: String::new(),
            find_case_sensitive: false,
            find_use_regex: false,
            find_whole_word: false,
            find_matches: Vec::new(),
            find_current_idx: None,
            find_truncated: false,
            show_sidebar: false,
            sidebar_mode: SidebarMode::Files,
            workspace_root: None,
            workspace_tree: Vec::new(),
            folder_search_query: String::new(),
            folder_search_hits: Vec::new(),
            folder_search_summary: String::new(),
            diff_view: None,
            checkpoints: Vec::new(),
            checkpoint_label_input: String::new(),
            show_markdown_preview: false,
            markdown_preview: markdown::Content::new(),
            markdown_outline: Vec::new(),
            show_settings: false,
            show_goto_line: false,
            goto_line_input: String::new(),
            show_command_palette: false,
            command_query: String::new(),
            command_selected_idx: 0,
            pending_modal: None,
            hovered_file: None,
        };

        app.restore_session();

        let cli_args: Vec<PathBuf> = std::env::args().skip(1).map(PathBuf::from).collect();
        for arg in cli_args {
            if arg.is_dir() {
                app.open_folder(arg);
            } else if arg.is_file() {
                app.open_path(arg);
            }
        }

        if app.tabs.is_empty() {
            app.create_untitled_tab();
        }
        app
    }

    pub fn active_tab(&self) -> Option<&DocumentTab> {
        self.tabs.get(self.active_tab)
    }

    pub fn active_tab_mut(&mut self) -> Option<&mut DocumentTab> {
        self.tabs.get_mut(self.active_tab)
    }

    pub fn filtered_commands(&self) -> Vec<&'static CommandSpec> {
        let q = self.command_query.trim().to_ascii_lowercase();
        COMMANDS
            .iter()
            .filter(|cmd| q.is_empty() || cmd.label.to_ascii_lowercase().contains(&q))
            .collect()
    }

    pub fn any_tail_active(&self) -> bool {
        self.tabs.iter().any(|t| t.tail_mode)
    }

    fn active_doc_key(&self) -> Option<String> {
        self.active_tab()
            .map(|t| document_key(t.doc.path(), &t.id))
    }

    fn refresh_checkpoints(&mut self) {
        if let Some(key) = self.active_doc_key() {
            self.checkpoints = list_checkpoints(&self.paths, &key);
        } else {
            self.checkpoints.clear();
        }
    }

    fn refresh_markdown_views(&mut self) {
        let text = self
            .active_tab()
            .and_then(|t| match &t.mode {
                TabViewMode::Normal { content, .. } => Some(content.text()),
                TabViewMode::LargeVirtual { .. } => None,
            })
            .unwrap_or_default();
        self.markdown_outline = extract_markdown_outline(&text);
        if self.show_markdown_preview {
            self.markdown_preview = markdown::Content::parse(&text);
        }
    }

    fn next_id() -> String {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        format!("tab_{nanos}")
    }

    fn create_untitled_tab(&mut self) {
        let title = format!("未命名 {}", self.untitled_counter);
        self.untitled_counter += 1;
        let tab = DocumentTab {
            id: Self::next_id(),
            title,
            doc: Document::new_untitled(),
            mode: TabViewMode::Normal {
                content: text_editor::Content::new(),
                scroll_top_line: 0.0,
            },
            dirty: false,
            external_change_pending: false,
            tail_mode: false,
            draft_file: None,
        };
        self.tabs.push(tab);
        self.active_tab = self.tabs.len() - 1;
    }

    fn open_folder(&mut self, dir: PathBuf) {
        if !dir.is_dir() {
            return;
        }
        match list_workspace_tree(&dir, 4, 800) {
            Ok(tree) => {
                self.workspace_tree = tree;
                self.workspace_root = Some(dir);
                self.show_sidebar = true;
                self.sidebar_mode = SidebarMode::Files;
                self.status_toast = format!("已打开工作区 ({} 项)", self.workspace_tree.len());
            }
            Err(e) => {
                self.status_toast = format!("打开文件夹失败: {e}");
            }
        }
    }

    fn open_path(&mut self, path: PathBuf) {
        self.hovered_file = None;
        if path.is_dir() {
            self.open_folder(path);
            return;
        }

        if let Some(idx) = self
            .tabs
            .iter()
            .position(|t| t.doc.path().is_some_and(|p| p == path))
        {
            self.active_tab = idx;
            return;
        }

        let t0 = Instant::now();
        match Document::open(&path) {
            Ok(doc) => {
                let open_ms = t0.elapsed().as_secs_f64() * 1000.0;
                let title = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("未命名")
                    .to_string();

                let mode = if doc.total_bytes() > LARGE_FILE_THRESHOLD {
                    TabViewMode::LargeVirtual {
                        content: text_editor::Content::new(),
                        window_start_byte: 0,
                        window_orig_byte_len: 0,
                        window_dirty: false,
                        approx_start_line: 1,
                        scroll_ratio: 0.0,
                        scroll_top_line: 0.0,
                        last_read_us: 0,
                    }
                } else {
                    let text = doc
                        .read_all_for_display(LARGE_FILE_THRESHOLD as usize)
                        .ok()
                        .flatten()
                        .unwrap_or_default();
                    TabViewMode::Normal {
                        content: text_editor::Content::with_text(&text),
                        scroll_top_line: 0.0,
                    }
                };

                let mut tab = DocumentTab {
                    id: Self::next_id(),
                    title,
                    doc,
                    mode,
                    dirty: false,
                    external_change_pending: false,
                    tail_mode: false,
                    draft_file: None,
                };
                if tab.is_large_mode() {
                    tab.refresh_large_viewport();
                }

                if self.tabs.len() == 1
                    && self.tabs[0].doc.path().is_none()
                    && !self.tabs[0].dirty
                    && self.tabs[0].doc.total_bytes() == 0
                {
                    self.tabs[0] = tab;
                    self.active_tab = 0;
                } else {
                    self.tabs.push(tab);
                    self.active_tab = self.tabs.len() - 1;
                }

                self.status_toast = format!("打开耗时 {open_ms:.2} ms | 已保护 ✓");
                self.persist_session();
            }
            Err(e) => {
                self.status_toast = format!("打开失败: {e}");
            }
        }
    }

    fn save_tab(&mut self, idx: usize, force_dialog: bool) -> bool {
        let Some(tab) = self.tabs.get_mut(idx) else {
            return false;
        };

        let target = if !force_dialog {
            tab.doc.path().map(PathBuf::from)
        } else {
            None
        }
        .or_else(|| {
            rfd::FileDialog::new()
                .set_file_name(&tab.title)
                .save_file()
        });

        let Some(target) = target else {
            return false;
        };

        if let TabViewMode::Normal { content, .. } = &tab.mode {
            let text = content.text();
            // Auto-create lightweight checkpoint before overwriting on Save
            let key = document_key(tab.doc.path().or(Some(target.as_path())), &tab.id);
            let _ = create_checkpoint(&self.paths, &key, "保存前自动存档", false, text.as_bytes());
            if let Err(e) = tab.doc.replace_all_from_editor_text(&text) {
                self.status_toast = format!("编码检查失败: {e}");
                return false;
            }
        } else if let Err(e) = tab.commit_large_window_if_dirty() {
            self.status_toast = format!("大文件窗口回写失败: {e}");
            return false;
        }

        match tab.doc.save_as(&target) {
            Ok(bytes) => {
                tab.title = target
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("已保存")
                    .to_string();
                tab.dirty = false;
                tab.external_change_pending = false;
                if let Some(df) = tab.draft_file.take() {
                    remove_draft_file(&self.paths, &df);
                }
                self.status_toast = format!("已安全保存 ({bytes} B) ✓");
                self.persist_session();
                true
            }
            Err(e) => {
                self.status_toast = format!("保存失败: {e}");
                false
            }
        }
    }

    fn close_tab_immediately(&mut self, idx: usize) {
        if idx >= self.tabs.len() {
            return;
        }
        let removed = self.tabs.remove(idx);
        if let Some(df) = removed.draft_file {
            remove_draft_file(&self.paths, &df);
        }
        if self.tabs.is_empty() {
            self.create_untitled_tab();
            self.split_tab = None;
        } else {
            if self.active_tab >= self.tabs.len() {
                self.active_tab = self.tabs.len() - 1;
            }
            if let Some(st) = self.split_tab {
                if st == idx {
                    self.split_tab = None;
                } else if st > idx {
                    self.split_tab = Some(st - 1);
                }
            }
        }
        self.persist_session();
    }

    fn persist_tab_draft(&mut self, idx: usize) {
        let Some(tab) = self.tabs.get_mut(idx) else {
            return;
        };
        if let TabViewMode::Normal { content, .. } = &tab.mode {
            let filename = tab
                .draft_file
                .get_or_insert_with(|| format!("{}.draft", tab.id))
                .clone();
            let text = content.text();
            if write_draft_file(&self.paths, &filename, text.as_bytes()).is_ok() {
                self.status_toast = "草稿已自动保护 ✓".into();
            }
        }
    }

    pub fn persist_session(&mut self) {
        let mut records = Vec::with_capacity(self.tabs.len());
        for tab in &mut self.tabs {
            if tab.dirty
                && let TabViewMode::Normal { content, .. } = &tab.mode
            {
                let filename = tab
                    .draft_file
                    .get_or_insert_with(|| format!("{}.draft", tab.id))
                    .clone();
                let _ = write_draft_file(&self.paths, &filename, content.text().as_bytes());
            }

            let scroll_ratio = match &tab.mode {
                TabViewMode::LargeVirtual { scroll_ratio, .. } => *scroll_ratio,
                TabViewMode::Normal { .. } => 0.0,
            };

            records.push(SessionTabRecord {
                id: tab.id.clone(),
                title: tab.title.clone(),
                file_path: tab.doc.path().map(PathBuf::from),
                encoding: tab.doc.encoding(),
                line_ending: tab.doc.line_ending(),
                dirty: tab.dirty,
                scroll_ratio,
                draft_file: tab.draft_file.clone(),
            });
        }

        let snap = SessionSnapshot {
            format_version: nyanotepad_core::session::SESSION_FORMAT_VERSION,
            active_tab: self.active_tab,
            tabs: records,
        };
        let _ = snap.save(&self.paths);
        let _ = self.config.save(&self.paths);
    }

    fn restore_session(&mut self) {
        let Some(snap) = SessionSnapshot::load(&self.paths) else {
            return;
        };

        for rec in snap.tabs {
            let doc = if let Some(path) = &rec.file_path {
                match Document::open(path) {
                    Ok(mut d) => {
                        d.set_encoding(rec.encoding);
                        d.set_line_ending(rec.line_ending);
                        d
                    }
                    Err(_) => continue,
                }
            } else {
                let mut d = Document::new_untitled();
                d.set_encoding(rec.encoding);
                d.set_line_ending(rec.line_ending);
                d
            };

            let mode = if doc.total_bytes() > LARGE_FILE_THRESHOLD {
                TabViewMode::LargeVirtual {
                    content: text_editor::Content::new(),
                    window_start_byte: 0,
                    window_orig_byte_len: 0,
                    window_dirty: false,
                    approx_start_line: 1,
                    scroll_ratio: rec.scroll_ratio,
                    scroll_top_line: 0.0,
                    last_read_us: 0,
                }
            } else {
                let restored_text = if let Some(df) = &rec.draft_file {
                    read_draft_file(&self.paths, df)
                        .ok()
                        .and_then(|b| String::from_utf8(b).ok())
                } else {
                    None
                }
                .unwrap_or_else(|| {
                    doc.read_all_for_display(LARGE_FILE_THRESHOLD as usize)
                        .ok()
                        .flatten()
                        .unwrap_or_default()
                });
                TabViewMode::Normal {
                    content: text_editor::Content::with_text(&restored_text),
                    scroll_top_line: 0.0,
                }
            };

            let mut tab = DocumentTab {
                id: rec.id,
                title: rec.title,
                doc,
                mode,
                dirty: rec.dirty,
                external_change_pending: false,
                tail_mode: false,
                draft_file: rec.draft_file,
            };
            if tab.is_large_mode() {
                tab.refresh_large_viewport();
            }
            self.tabs.push(tab);
        }

        if !self.tabs.is_empty() {
            self.active_tab = snap.active_tab.min(self.tabs.len() - 1);
            self.untitled_counter = self.tabs.len() + 1;
            self.status_toast = format!("已自动恢复 {} 个会话标签 ✓", self.tabs.len());
        }
    }

    fn current_search_options(&self) -> SearchOptions {
        SearchOptions {
            query: self.find_query.clone(),
            case_sensitive: self.find_case_sensitive,
            use_regex: self.find_use_regex,
            whole_word: self.find_whole_word,
            max_results: 2000,
        }
    }

    fn run_find_in_active(&mut self) {
        let opts = self.current_search_options();
        if opts.query.is_empty() {
            self.find_matches.clear();
            self.find_truncated = false;
            return;
        }
        let t0 = Instant::now();
        let Some(tab) = self.tabs.get_mut(self.active_tab) else {
            return;
        };

        // Sync normal mode text into doc buffer so streaming search sees latest edits
        if let TabViewMode::Normal { content, .. } = &tab.mode {
            let text = content.text();
            let _ = tab.doc.replace_all_from_editor_text(&text);
        }

        match search_document(&tab.doc, &opts) {
            Ok(report) => {
                let ms = t0.elapsed().as_secs_f64() * 1000.0;
                self.find_matches = report.matches;
                self.find_truncated = report.truncated;
                self.find_current_idx = if self.find_matches.is_empty() {
                    None
                } else {
                    Some(0)
                };
                let suffix = if self.find_truncated { "+" } else { "" };
                self.status_toast = format!(
                    "找到 {}{} 处匹配 ({:.1} ms)",
                    self.find_matches.len(),
                    suffix,
                    ms
                );
                if self.find_current_idx.is_some() {
                    let _ = self.update(Message::JumpToSearchMatch(0));
                }
            }
            Err(e) => {
                self.status_toast = format!("查找表达式错误: {e}");
            }
        }
    }

    fn run_replace_all_in_active(&mut self) {
        let opts = self.current_search_options();
        let replacement = self.replace_text.clone();
        let Some(tab) = self.tabs.get_mut(self.active_tab) else {
            return;
        };
        match &mut tab.mode {
            TabViewMode::Normal { content, .. } => {
                let text = content.text();
                match replace_all_in_str(&text, &opts, &replacement) {
                    Ok((new_text, count)) => {
                        if count > 0 {
                            *content = text_editor::Content::with_text(&new_text);
                            tab.dirty = true;
                            let idx = self.active_tab;
                            self.persist_tab_draft(idx);
                            self.find_matches.clear();
                            self.status_toast = format!("已替换 {count} 处 ✓");
                        } else {
                            self.status_toast = "未找到可替换的匹配项".into();
                        }
                    }
                    Err(e) => {
                        self.status_toast = format!("替换失败: {e}");
                    }
                }
            }
            TabViewMode::LargeVirtual { .. } => {
                self.status_toast = "超大文件暂仅支持流式查找跳转（流式替换将在 Phase 2 开放）".into();
            }
        }
    }

    fn apply_text_tool(&mut self, tool: TextTransform) {
        let Some(tab) = self.tabs.get_mut(self.active_tab) else {
            return;
        };
        match &mut tab.mode {
            TabViewMode::Normal { content, .. } => {
                let text = content.text();
                match apply_transform(&text, tool) {
                    Ok(transformed) => {
                        *content = text_editor::Content::with_text(&transformed);
                        tab.dirty = true;
                        let idx = self.active_tab;
                        self.persist_tab_draft(idx);
                        self.status_toast = "文本工具处理完成 ✓".into();
                    }
                    Err(e) => {
                        self.status_toast = e;
                    }
                }
            }
            TabViewMode::LargeVirtual { .. } => {
                self.status_toast = "文本工具仅适用于常规编辑模式文件".into();
            }
        }
    }

    fn open_diff_active_with_disk(&mut self) {
        let Some(tab) = self.active_tab() else {
            return;
        };
        let Some(path) = tab.doc.path() else {
            self.status_toast = "未命名草稿尚未保存到磁盘，无法与磁盘对比".into();
            return;
        };

        if tab.is_large_mode() {
            let Ok(disk_src) = PagedFileSource::open(path) else {
                self.status_toast = "无法读取磁盘文件进行分块对比".into();
                return;
            };
            let Some(orig) = tab.doc.buffer().original_source() else {
                return;
            };
            match diff_large_files_chunked(orig, &disk_src) {
                Ok(report) => {
                    self.diff_view = Some(DiffViewState {
                        title: format!("大文件分块哈希对比：{} (内存基准 vs 磁盘最新)", tab.title),
                        left_label: "打开时基准".into(),
                        right_label: "磁盘最新".into(),
                        payload: DiffPayload::LargeChunk(report),
                        context_only: true,
                        raw_left: None,
                        raw_right: None,
                    });
                }
                Err(e) => self.status_toast = format!("大文件对比失败: {e}"),
            }
            return;
        }

        let Ok(disk_doc) = Document::open(path) else {
            self.status_toast = "读取磁盘版本失败".into();
            return;
        };
        let disk_text = disk_doc
            .read_all_for_display(LARGE_FILE_THRESHOLD as usize)
            .ok()
            .flatten()
            .unwrap_or_default();
        let mem_text = match &tab.mode {
            TabViewMode::Normal { content, .. } => content.text(),
            TabViewMode::LargeVirtual { .. } => String::new(),
        };
        let report = diff_lines(&disk_text, &mem_text, true, 3);
        self.diff_view = Some(DiffViewState {
            title: format!("差异对比：{}（磁盘版 vs 当前编辑）", tab.title),
            left_label: "磁盘文件".into(),
            right_label: "当前编辑".into(),
            payload: DiffPayload::Text(report),
            context_only: true,
            raw_left: Some(disk_text),
            raw_right: Some(mem_text),
        });
    }

    fn open_diff_active_with_split(&mut self) {
        let Some(split_idx) = self.split_tab else {
            self.status_toast = "请先开启左右分屏（Cmd/Ctrl+\\）再对比两个标签".into();
            return;
        };
        let (Some(left_tab), Some(right_tab)) =
            (self.tabs.get(self.active_tab), self.tabs.get(split_idx))
        else {
            return;
        };

        if left_tab.is_large_mode() || right_tab.is_large_mode() {
            if let (Some(lp), Some(rp)) = (left_tab.doc.path(), right_tab.doc.path())
                && let (Ok(ls), Ok(rs)) = (PagedFileSource::open(lp), PagedFileSource::open(rp))
                && let Ok(report) = diff_large_files_chunked(&ls, &rs)
            {
                self.diff_view = Some(DiffViewState {
                    title: format!("大文件分块哈希对比：{} vs {}", left_tab.title, right_tab.title),
                    left_label: left_tab.title.clone(),
                    right_label: right_tab.title.clone(),
                    payload: DiffPayload::LargeChunk(report),
                    context_only: true,
                    raw_left: None,
                    raw_right: None,
                });
                return;
            }
            self.status_toast = "无法对未落盘的超大文件执行分块对比".into();
            return;
        }

        let left_text = match &left_tab.mode {
            TabViewMode::Normal { content, .. } => content.text(),
            TabViewMode::LargeVirtual { .. } => String::new(),
        };
        let right_text = match &right_tab.mode {
            TabViewMode::Normal { content, .. } => content.text(),
            TabViewMode::LargeVirtual { .. } => String::new(),
        };
        let report = diff_lines(&left_text, &right_text, true, 3);
        self.diff_view = Some(DiffViewState {
            title: format!("标签对比：{} vs {}", left_tab.title, right_tab.title),
            left_label: left_tab.title.clone(),
            right_label: right_tab.title.clone(),
            payload: DiffPayload::Text(report),
            context_only: true,
            raw_left: Some(left_text),
            raw_right: Some(right_text),
        });
    }

    fn check_external_changes(&mut self) {
        let auto_reload = self.config.auto_reload_clean_tabs;
        let mut reloaded_count = 0usize;
        let mut conflict_count = 0usize;

        for tab in &mut self.tabs {
            let Ok(changed) = tab.doc.has_changed_on_disk() else {
                continue;
            };
            if !changed {
                continue;
            }

            if !tab.dirty && auto_reload {
                if tab.doc.reload_from_disk().is_ok() {
                    if tab.is_large_mode() {
                        tab.refresh_large_viewport();
                    } else if let Ok(Some(text)) =
                        tab.doc.read_all_for_display(LARGE_FILE_THRESHOLD as usize)
                    {
                        tab.mode = TabViewMode::Normal {
                            content: text_editor::Content::with_text(&text),
                            scroll_top_line: 0.0,
                        };
                    }
                    tab.external_change_pending = false;
                    reloaded_count += 1;
                }
            } else {
                tab.external_change_pending = true;
                conflict_count += 1;
            }
        }

        if conflict_count > 0 {
            self.status_toast = format!("检测到 {conflict_count} 个文件在外部被修改，请确认处理");
        } else if reloaded_count > 0 {
            self.status_toast = format!("已自动重载 {reloaded_count} 个外部更新的文件");
        }
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::NewTab => {
                self.create_untitled_tab();
                self.persist_session();
            }
            Message::SelectTab(idx) => {
                if idx < self.tabs.len() {
                    self.active_tab = idx;
                    self.find_matches.clear();
                    self.refresh_checkpoints();
                    self.refresh_markdown_views();
                    self.persist_session();
                }
            }
            Message::RequestCloseActiveTab => {
                return self.update(Message::RequestCloseTab(self.active_tab));
            }
            Message::RequestCloseTab(idx) => {
                if let Some(tab) = self.tabs.get(idx) {
                    if tab.dirty {
                        self.pending_modal = Some(PendingModal::CloseDirtyTab(idx));
                    } else {
                        self.close_tab_immediately(idx);
                    }
                }
            }
            Message::ConfirmCloseSave => {
                if let Some(PendingModal::CloseDirtyTab(idx)) = self.pending_modal.take()
                    && self.save_tab(idx, false)
                {
                    self.close_tab_immediately(idx);
                }
            }
            Message::ConfirmCloseDiscard => {
                if let Some(PendingModal::CloseDirtyTab(idx)) = self.pending_modal.take() {
                    self.close_tab_immediately(idx);
                }
            }
            Message::CancelModal => {
                self.pending_modal = None;
            }
            Message::OpenFileDialog => {
                if let Some(path) = rfd::FileDialog::new().pick_file() {
                    self.open_path(path);
                }
            }
            Message::OpenFolderDialog => {
                if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                    self.open_folder(dir);
                }
            }
            Message::OpenPath(path) => {
                self.open_path(path);
            }
            Message::FileHovered(path) => {
                self.hovered_file = Some(path);
            }
            Message::FilesHoveredLeft => {
                self.hovered_file = None;
            }
            Message::SaveActive => {
                let idx = self.active_tab;
                self.save_tab(idx, false);
            }
            Message::SaveAsActive => {
                let idx = self.active_tab;
                self.save_tab(idx, true);
            }
            Message::EditorAction(action) => {
                let is_edit = matches!(action, text_editor::Action::Edit(_));
                let scroll_delta = match &action {
                    text_editor::Action::Scroll { lines } => Some(*lines),
                    _ => None,
                };
                let move_dir = match &action {
                    text_editor::Action::Move(
                        text_editor::Motion::Down | text_editor::Motion::PageDown,
                    ) => Some(1),
                    text_editor::Action::Move(
                        text_editor::Motion::Up | text_editor::Motion::PageUp,
                    ) => Some(-1),
                    _ => None,
                };

                let mut need_draft_persist = false;
                let mut auto_slide: Option<bool> = None;

                if let Some(tab) = self.active_tab_mut() {
                    match &mut tab.mode {
                        TabViewMode::Normal {
                            content,
                            scroll_top_line,
                        } => {
                            content.perform(action);
                            let max_scroll = content.line_count().saturating_sub(1) as f32;
                            if let Some(dl) = scroll_delta {
                                *scroll_top_line = (*scroll_top_line + dl as f32).clamp(0.0, max_scroll);
                            } else {
                                let cur = content.cursor().position.line as f32;
                                if cur < *scroll_top_line {
                                    *scroll_top_line = cur;
                                } else if cur > *scroll_top_line + 34.0 {
                                    *scroll_top_line = (cur - 34.0).max(0.0);
                                }
                            }
                            if is_edit {
                                tab.dirty = true;
                                need_draft_persist = true;
                            }
                        }
                        TabViewMode::LargeVirtual {
                            content,
                            window_dirty,
                            scroll_top_line,
                            ..
                        } => {
                            let line_count = content.line_count().max(1);
                            let cur_line_before = content.cursor().position.line;

                            // Detect hitting top or bottom edge via keyboard arrows or mouse wheel
                            if let Some(dl) = scroll_delta {
                                let next_scroll = *scroll_top_line + dl as f32;
                                if dl > 0 && next_scroll >= (line_count.saturating_sub(28) as f32) {
                                    auto_slide = Some(true);
                                } else if dl < 0 && next_scroll <= 0.0 {
                                    auto_slide = Some(false);
                                } else {
                                    *scroll_top_line =
                                        next_scroll.clamp(0.0, line_count.saturating_sub(1) as f32);
                                    content.perform(action);
                                }
                            } else if move_dir == Some(1) && cur_line_before + 2 >= line_count {
                                auto_slide = Some(true);
                            } else if move_dir == Some(-1) && cur_line_before == 0 {
                                auto_slide = Some(false);
                            } else {
                                content.perform(action);
                                let cur = content.cursor().position.line as f32;
                                if cur < *scroll_top_line {
                                    *scroll_top_line = cur;
                                } else if cur > *scroll_top_line + 34.0 {
                                    *scroll_top_line = (cur - 34.0).max(0.0);
                                }
                            }

                            if is_edit {
                                *window_dirty = true;
                                tab.dirty = true;
                            }
                        }
                    }

                    if let Some(forward) = auto_slide {
                        tab.slide_large_window(forward);
                    }
                }
                if need_draft_persist {
                    let idx = self.active_tab;
                    self.persist_tab_draft(idx);
                    if self.show_markdown_preview || self.sidebar_mode == SidebarMode::Outline {
                        self.refresh_markdown_views();
                    }
                }
            }
            Message::LargeScrollChanged(ratio) => {
                if let Some(tab) = self.active_tab_mut() {
                    let _ = tab.commit_large_window_if_dirty();
                    if let TabViewMode::LargeVirtual { scroll_ratio, .. } = &mut tab.mode {
                        *scroll_ratio = ratio.clamp(0.0, 1.0);
                    }
                    tab.refresh_large_viewport();
                }
            }
            Message::LargePageStep(delta_bytes) => {
                if let Some(tab) = self.active_tab_mut()
                    && tab.is_large_mode()
                {
                    let _ = tab.commit_large_window_if_dirty();
                    let total = tab.doc.total_bytes().max(1);
                    if let TabViewMode::LargeVirtual {
                        window_start_byte,
                        scroll_ratio,
                        ..
                    } = &mut tab.mode
                    {
                        let next = (*window_start_byte as i64 + delta_bytes)
                            .clamp(0, total.saturating_sub(1) as i64)
                            as u64;
                        *scroll_ratio = (next as f64 / total as f64).clamp(0.0, 1.0);
                    }
                    tab.refresh_large_viewport();
                }
            }
            Message::OpenGotoLine => {
                self.show_goto_line = true;
                self.show_command_palette = false;
                self.show_settings = false;
                self.goto_line_input.clear();
            }
            Message::GotoLineInputChanged(v) => {
                self.goto_line_input = v;
            }
            Message::SubmitGotoLine => {
                let target_res = self.goto_line_input.trim().parse::<u64>();
                self.show_goto_line = false;
                if let Ok(line_no) = target_res
                    && line_no >= 1
                {
                    return self.update(Message::JumpToLine(line_no));
                }
            }
            Message::JumpToLine(line_no) => {
                let mut toast = None;
                if let Some(tab) = self.active_tab_mut() {
                    match tab.jump_to_line(line_no) {
                        Ok(()) => toast = Some(format!("已定位到第 {line_no} 行")),
                        Err(e) => toast = Some(format!("跳转失败: {e}")),
                    }
                }
                if let Some(t) = toast {
                    self.status_toast = t;
                }
            }
            Message::OpenFindBar(with_replace) => {
                self.show_find_bar = true;
                self.show_replace_row = with_replace;
            }
            Message::CloseFindBar => {
                self.show_find_bar = false;
                self.find_matches.clear();
            }
            Message::FindQueryChanged(q) => {
                self.find_query = q;
            }
            Message::ReplaceTextChanged(r) => {
                self.replace_text = r;
            }
            Message::ToggleFindCase => {
                self.find_case_sensitive = !self.find_case_sensitive;
                if !self.find_query.is_empty() {
                    self.run_find_in_active();
                }
            }
            Message::ToggleFindRegex => {
                self.find_use_regex = !self.find_use_regex;
                if !self.find_query.is_empty() {
                    self.run_find_in_active();
                }
            }
            Message::ToggleFindWholeWord => {
                self.find_whole_word = !self.find_whole_word;
                if !self.find_query.is_empty() {
                    self.run_find_in_active();
                }
            }
            Message::RunFindInActive => {
                self.run_find_in_active();
            }
            Message::FindNextMatch => {
                if self.find_matches.is_empty() {
                    self.run_find_in_active();
                } else {
                    let next = self
                        .find_current_idx
                        .map(|i| (i + 1) % self.find_matches.len())
                        .unwrap_or(0);
                    return self.update(Message::JumpToSearchMatch(next));
                }
            }
            Message::FindPrevMatch => {
                if self.find_matches.is_empty() {
                    self.run_find_in_active();
                } else {
                    let len = self.find_matches.len();
                    let prev = self
                        .find_current_idx
                        .map(|i| if i == 0 { len - 1 } else { i - 1 })
                        .unwrap_or(0);
                    return self.update(Message::JumpToSearchMatch(prev));
                }
            }
            Message::DuplicateCurrentLine => {
                if let Some(tab) = self.active_tab_mut()
                    && let TabViewMode::Normal { content, .. } = &mut tab.mode
                {
                    let line_idx = content.cursor().position.line;
                    let raw = content.text();
                    let mut lines: Vec<&str> = raw.split('\n').collect();
                    if line_idx < lines.len() {
                        let dup = lines[line_idx];
                        lines.insert(line_idx + 1, dup);
                        let new_text = lines.join("\n");
                        *content = text_editor::Content::with_text(&new_text);
                        tab.dirty = true;
                        let _ = tab.jump_to_line((line_idx + 2) as u64);
                        let idx = self.active_tab;
                        self.persist_tab_draft(idx);
                    }
                }
            }
            Message::DeleteCurrentLine => {
                if let Some(tab) = self.active_tab_mut()
                    && let TabViewMode::Normal { content, .. } = &mut tab.mode
                {
                    let line_idx = content.cursor().position.line;
                    let raw = content.text();
                    let mut lines: Vec<&str> = raw.split('\n').collect();
                    if line_idx < lines.len() {
                        lines.remove(line_idx);
                        let new_text = lines.join("\n");
                        *content = text_editor::Content::with_text(&new_text);
                        tab.dirty = true;
                        let _ = tab.jump_to_line((line_idx + 1).min(lines.len().max(1)) as u64);
                        let idx = self.active_tab;
                        self.persist_tab_draft(idx);
                    }
                }
            }
            Message::RunReplaceAllInActive => {
                self.run_replace_all_in_active();
            }
            Message::JumpToSearchMatch(idx) => {
                if let Some(m) = self.find_matches.get(idx).cloned() {
                    self.find_current_idx = Some(idx);
                    if let Some(tab) = self.active_tab_mut() {
                        if tab.is_large_mode() {
                            tab.jump_to_byte_offset(m.byte_offset);
                            if let TabViewMode::LargeVirtual {
                                approx_start_line, ..
                            } = &mut tab.mode
                            {
                                *approx_start_line = m.line_number;
                            }
                        } else {
                            let _ = tab.jump_to_line(m.line_number);
                        }
                    }
                    self.status_toast = format!("定位到第 {} 行: {}", m.line_number, m.preview);
                }
            }
            Message::ToggleSidebar => {
                if self.workspace_root.is_none() && !self.show_sidebar {
                    if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                        self.open_folder(dir);
                    }
                } else {
                    self.show_sidebar = !self.show_sidebar;
                }
            }
            Message::SwitchSidebarMode(mode) => {
                self.sidebar_mode = mode;
                self.show_sidebar = true;
            }
            Message::OpenFolderSearch => {
                if self.workspace_root.is_none()
                    && let Some(dir) = rfd::FileDialog::new().pick_folder()
                {
                    self.open_folder(dir);
                }
                if self.workspace_root.is_some() {
                    self.show_sidebar = true;
                    self.sidebar_mode = SidebarMode::FolderSearch;
                }
            }
            Message::FolderSearchQueryChanged(q) => {
                self.folder_search_query = q;
            }
            Message::RunFolderSearch => {
                let Some(root) = self.workspace_root.clone() else {
                    return Task::none();
                };
                let t0 = Instant::now();
                let opts = SearchOptions {
                    query: self.folder_search_query.clone(),
                    case_sensitive: self.find_case_sensitive,
                    use_regex: self.find_use_regex,
                    whole_word: self.find_whole_word,
                    max_results: 500,
                };
                match search_directory(&root, &opts) {
                    Ok(report) => {
                        let ms = t0.elapsed().as_secs_f64() * 1000.0;
                        let suffix = if report.truncated { "+" } else { "" };
                        self.folder_search_summary = format!(
                            "扫描 {} 文件，命中 {}{} 处 ({:.0} ms)",
                            report.files_scanned,
                            report.hits.len(),
                            suffix,
                            ms
                        );
                        self.folder_search_hits = report.hits;
                    }
                    Err(e) => {
                        self.folder_search_summary = format!("搜索错误: {e}");
                    }
                }
            }
            Message::OpenFolderHit(path, byte_off, line_no) => {
                self.open_path(path);
                if let Some(tab) = self.active_tab_mut() {
                    if tab.is_large_mode() {
                        tab.jump_to_byte_offset(byte_off);
                    } else {
                        let _ = tab.jump_to_line(line_no as u64);
                    }
                }
            }
            Message::ToggleSplitView => {
                if self.split_tab.is_some() {
                    self.split_tab = None;
                } else if !self.tabs.is_empty() {
                    let secondary = if self.tabs.len() > 1 {
                        (self.active_tab + 1) % self.tabs.len()
                    } else {
                        self.active_tab
                    };
                    self.split_tab = Some(secondary);
                }
            }
            Message::SelectSplitTab(idx) => {
                if idx < self.tabs.len() {
                    self.split_tab = Some(idx);
                }
            }
            Message::ApplyTextTool(tool) => {
                self.apply_text_tool(tool);
            }
            Message::CompareActiveWithDisk => {
                self.open_diff_active_with_disk();
            }
            Message::CompareActiveWithSplit => {
                self.open_diff_active_with_split();
            }
            Message::ToggleDiffContextOnly => {
                if let Some(dv) = &mut self.diff_view
                    && let (Some(l), Some(r)) = (&dv.raw_left, &dv.raw_right)
                {
                    dv.context_only = !dv.context_only;
                    dv.payload = DiffPayload::Text(diff_lines(l, r, dv.context_only, 3));
                }
            }
            Message::CloseDiffView => {
                self.diff_view = None;
            }
            Message::OpenHistorySidebar => {
                self.show_sidebar = true;
                self.sidebar_mode = SidebarMode::History;
                self.refresh_checkpoints();
            }
            Message::CheckpointLabelChanged(val) => {
                self.checkpoint_label_input = val;
            }
            Message::CreateManualCheckpoint => {
                let label = if self.checkpoint_label_input.trim().is_empty() {
                    "手动存档点".to_string()
                } else {
                    self.checkpoint_label_input.trim().to_string()
                };
                if let Some(tab) = self.active_tab() {
                    let key = document_key(tab.doc.path(), &tab.id);
                    match &tab.mode {
                        TabViewMode::Normal { content, .. } => {
                            let bytes = content.text().into_bytes();
                            match create_checkpoint(&self.paths, &key, label, true, &bytes) {
                                Ok(_) => {
                                    self.checkpoint_label_input.clear();
                                    self.refresh_checkpoints();
                                    self.status_toast = "手动存档点已创建 ✓".into();
                                }
                                Err(e) => self.status_toast = format!("存档失败: {e}"),
                            }
                        }
                        TabViewMode::LargeVirtual { .. } => {
                            self.status_toast = "大文件只读浏览模式无需创建全量存档点".into();
                        }
                    }
                }
            }
            Message::CompareWithCheckpoint(idx) => {
                if let (Some(key), Some(entry), Some(tab)) = (
                    self.active_doc_key(),
                    self.checkpoints.get(idx).cloned(),
                    self.active_tab(),
                ) && let Ok(bytes) = load_checkpoint_bytes(&self.paths, &key, &entry)
                {
                    let cp_text = String::from_utf8_lossy(&bytes).into_owned();
                    let cur_text = match &tab.mode {
                        TabViewMode::Normal { content, .. } | TabViewMode::LargeVirtual { content, .. } => {
                            content.text()
                        }
                    };
                    let report = diff_lines(&cp_text, &cur_text, true, 3);
                    self.diff_view = Some(DiffViewState {
                        title: format!("存档点对比：{} vs 当前编辑", entry.label),
                        left_label: entry.label,
                        right_label: tab.title.clone(),
                        payload: DiffPayload::Text(report),
                        context_only: true,
                        raw_left: Some(cp_text),
                        raw_right: Some(cur_text),
                    });
                }
            }
            Message::RestoreCheckpoint(idx) => {
                if let (Some(key), Some(entry)) = (
                    self.active_doc_key(),
                    self.checkpoints.get(idx).cloned(),
                ) && let Ok(bytes) = load_checkpoint_bytes(&self.paths, &key, &entry)
                {
                    let text = String::from_utf8_lossy(&bytes).into_owned();
                    if let Some(tab) = self.active_tab_mut()
                        && let TabViewMode::Normal { content, .. } = &mut tab.mode
                    {
                        *content = text_editor::Content::with_text(&text);
                        tab.dirty = true;
                        let active = self.active_tab;
                        self.persist_tab_draft(active);
                        self.status_toast = format!("已恢复到存档点「{}」✓", entry.label);
                    }
                }
            }
            Message::ToggleTailMode => {
                if let Some(tab) = self.active_tab_mut() {
                    if tab.doc.path().is_none() {
                        self.status_toast = "未命名草稿不支持实时追踪（仅磁盘文件可用）".into();
                    } else {
                        tab.tail_mode = !tab.tail_mode;
                        let on = tab.tail_mode;
                        if on && tab.is_large_mode() {
                            tab.jump_to_byte_offset(tab.doc.total_bytes());
                        }
                        self.status_toast = if on {
                            "已开启日志实时追踪 (tail -f) ✓".into()
                        } else {
                            "已关闭日志实时追踪".into()
                        };
                    }
                }
            }
            Message::TailTick => {
                for tab in &mut self.tabs {
                    if !tab.tail_mode || tab.dirty {
                        continue;
                    }
                    if tab.doc.has_changed_on_disk().unwrap_or(false)
                        && tab.doc.reload_from_disk().is_ok()
                    {
                        if tab.is_large_mode() {
                            tab.jump_to_byte_offset(tab.doc.total_bytes());
                        } else if let Ok(Some(text)) =
                            tab.doc.read_all_for_display(LARGE_FILE_THRESHOLD as usize)
                        {
                            tab.mode = TabViewMode::Normal {
                                content: text_editor::Content::with_text(&text),
                                scroll_top_line: 0.0,
                            };
                        }
                        self.status_toast = format!("Tail 追踪已更新 ({})", tab.title);
                    }
                }
            }
            Message::ToggleMarkdownPreview => {
                self.show_markdown_preview = !self.show_markdown_preview;
                if self.show_markdown_preview {
                    self.split_tab = None;
                    self.refresh_markdown_views();
                }
            }
            Message::OpenMarkdownOutline => {
                self.show_sidebar = true;
                self.sidebar_mode = SidebarMode::Outline;
                self.refresh_markdown_views();
            }
            Message::MarkdownLinkClicked(uri) => {
                self.status_toast = format!("Markdown 链接: {uri}");
            }
            Message::ToggleSettings => {
                self.show_settings = !self.show_settings;
                if self.show_settings {
                    self.show_command_palette = false;
                }
            }
            Message::AdjustFontSize(delta) => {
                self.config.font_size = (self.config.font_size + delta).clamp(11.0, 28.0);
                let _ = self.config.save(&self.paths);
                self.status_toast = format!("字号: {:.0} px", self.config.font_size);
            }
            Message::PickCustomDataDir => {
                if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                    match DataPaths::save_custom_data_dir(Some(&dir)) {
                        Ok(_) => {
                            self.paths = DataPaths {
                                root: dir.clone(),
                                is_portable: false,
                            };
                            let _ = self.paths.ensure_dirs();
                            self.persist_session();
                            self.status_toast = format!(
                                "数据目录已切换至 {} ✓",
                                dir.display()
                            );
                        }
                        Err(e) => self.status_toast = format!("设置数据目录失败: {e}"),
                    }
                }
            }
            Message::ResetCustomDataDir => match DataPaths::save_custom_data_dir(None) {
                Ok(_) => {
                    self.paths = DataPaths::resolve(None, None);
                    let _ = self.paths.ensure_dirs();
                    self.persist_session();
                    self.status_toast = "已恢复为系统默认数据目录 ✓".into();
                }
                Err(e) => self.status_toast = format!("恢复默认目录失败: {e}"),
            },
            Message::WindowFocused | Message::CheckExternalChanges => {
                self.check_external_changes();
            }
            Message::ReloadExternalActive => {
                let mut removed_draft = None;
                let mut reloaded = false;
                if let Some(tab) = self.active_tab_mut()
                    && tab.doc.reload_from_disk().is_ok()
                {
                    tab.dirty = false;
                    tab.external_change_pending = false;
                    removed_draft = tab.draft_file.take();
                    if tab.is_large_mode() {
                        tab.refresh_large_viewport();
                    } else if let Ok(Some(text)) =
                        tab.doc.read_all_for_display(LARGE_FILE_THRESHOLD as usize)
                    {
                        tab.mode = TabViewMode::Normal {
                            content: text_editor::Content::with_text(&text),
                            scroll_top_line: 0.0,
                        };
                    }
                    reloaded = true;
                }
                if let Some(df) = removed_draft {
                    remove_draft_file(&self.paths, &df);
                }
                if reloaded {
                    self.status_toast = "已从磁盘重新加载 ✓".into();
                }
            }
            Message::DismissExternalBanner => {
                if let Some(tab) = self.active_tab_mut() {
                    tab.external_change_pending = false;
                }
            }
            Message::CycleEncoding => {
                if let Some(tab) = self.active_tab_mut() {
                    let next = match tab.doc.encoding() {
                        TextEncoding::Utf8 => TextEncoding::Utf8Bom,
                        TextEncoding::Utf8Bom => TextEncoding::Gbk,
                        TextEncoding::Gbk => TextEncoding::Gb18030,
                        TextEncoding::Gb18030 => TextEncoding::Utf16Le,
                        TextEncoding::Utf16Le => TextEncoding::Utf16Be,
                        _ => TextEncoding::Utf8,
                    };
                    tab.doc.set_encoding(next);
                    tab.dirty = true;
                    self.status_toast = format!("目标编码已切换为 {}", next.name());
                }
            }
            Message::CycleLineEnding => {
                if let Some(tab) = self.active_tab_mut() {
                    let next = match tab.doc.line_ending() {
                        LineEnding::Lf => LineEnding::CrLf,
                        LineEnding::CrLf => LineEnding::Cr,
                        _ => LineEnding::Lf,
                    };
                    tab.doc.set_line_ending(next);
                    tab.dirty = true;
                    self.status_toast = format!("目标换行符已切换为 {}", next.name());
                }
            }
            Message::ToggleWordWrap => {
                self.config.word_wrap = !self.config.word_wrap;
                let _ = self.config.save(&self.paths);
            }
            Message::ToggleTheme => {
                self.config.theme = match self.config.theme {
                    ThemePreference::Dark => ThemePreference::Light,
                    ThemePreference::Light => ThemePreference::Dark,
                };
                let _ = self.config.save(&self.paths);
            }
            Message::ToggleCompactToolbar => {
                self.config.show_compact_toolbar = !self.config.show_compact_toolbar;
                let _ = self.config.save(&self.paths);
            }
            Message::TogglePromptOnExit => {
                self.config.prompt_on_exit_dirty = !self.config.prompt_on_exit_dirty;
                let _ = self.config.save(&self.paths);
                self.status_toast = if self.config.prompt_on_exit_dirty {
                    "退出策略：有未保存改动时询问".into()
                } else {
                    "退出策略：无感持久会话（Notepad++ 风格）".into()
                };
            }
            Message::ToggleAutoReloadClean => {
                self.config.auto_reload_clean_tabs = !self.config.auto_reload_clean_tabs;
                let _ = self.config.save(&self.paths);
                self.status_toast = if self.config.auto_reload_clean_tabs {
                    "干净标签页外部变更：自动重载".into()
                } else {
                    "干净标签页外部变更：横幅询问".into()
                };
            }
            Message::ToggleCommandPalette => {
                self.show_command_palette = !self.show_command_palette;
                self.command_query.clear();
                self.command_selected_idx = 0;
            }
            Message::CommandQueryChanged(q) => {
                self.command_query = q;
                self.command_selected_idx = 0;
            }
            Message::CommandPaletteMove(delta) => {
                if self.show_command_palette {
                    let count = self.filtered_commands().len();
                    if count > 0 {
                        let cur = self.command_selected_idx as i32;
                        self.command_selected_idx = (cur + delta).rem_euclid(count as i32) as usize;
                    }
                }
            }
            Message::CommandPaletteExecuteSelected => {
                if self.show_command_palette {
                    let cmds = self.filtered_commands();
                    if let Some(cmd) = cmds.get(self.command_selected_idx) {
                        let id = cmd.id;
                        return self.update(Message::ExecuteCommand(id));
                    }
                }
            }
            Message::ExecuteCommand(cmd) => {
                self.show_command_palette = false;
                self.command_query.clear();
                let next = match cmd {
                    CommandId::NewTab => Message::NewTab,
                    CommandId::OpenFile => Message::OpenFileDialog,
                    CommandId::OpenFolder => Message::OpenFolderDialog,
                    CommandId::Save => Message::SaveActive,
                    CommandId::SaveAs => Message::SaveAsActive,
                    CommandId::Find => Message::OpenFindBar(false),
                    CommandId::Replace => Message::OpenFindBar(true),
                    CommandId::GotoLine => Message::OpenGotoLine,
                    CommandId::FolderSearch => Message::OpenFolderSearch,
                    CommandId::ToggleSidebar => Message::ToggleSidebar,
                    CommandId::ToggleSplitView => Message::ToggleSplitView,
                    CommandId::CompareWithDisk => Message::CompareActiveWithDisk,
                    CommandId::CompareWithSplit => Message::CompareActiveWithSplit,
                    CommandId::OpenHistory => Message::OpenHistorySidebar,
                    CommandId::CreateCheckpoint => Message::CreateManualCheckpoint,
                    CommandId::ToggleTailMode => Message::ToggleTailMode,
                    CommandId::ToggleMarkdownPreview => Message::ToggleMarkdownPreview,
                    CommandId::OpenMarkdownOutline => Message::OpenMarkdownOutline,
                    CommandId::OpenSettings => Message::ToggleSettings,
                    CommandId::ZoomIn => Message::AdjustFontSize(1.0),
                    CommandId::ZoomOut => Message::AdjustFontSize(-1.0),
                    CommandId::ToggleTheme => Message::ToggleTheme,
                    CommandId::ToggleCompactToolbar => Message::ToggleCompactToolbar,
                    CommandId::ToggleWordWrap => Message::ToggleWordWrap,
                    CommandId::TogglePromptOnExit => Message::TogglePromptOnExit,
                    CommandId::ToggleAutoReloadClean => Message::ToggleAutoReloadClean,
                    CommandId::CycleEncoding => Message::CycleEncoding,
                    CommandId::CycleLineEnding => Message::CycleLineEnding,
                    CommandId::CheckExternalChanges => Message::CheckExternalChanges,
                    CommandId::SortAsc => Message::ApplyTextTool(TextTransform::SortLinesAsc),
                    CommandId::SortDesc => Message::ApplyTextTool(TextTransform::SortLinesDesc),
                    CommandId::DedupLines => Message::ApplyTextTool(TextTransform::DeduplicateLines),
                    CommandId::RemoveEmptyLines => Message::ApplyTextTool(TextTransform::RemoveEmptyLines),
                    CommandId::TrimTrailing => Message::ApplyTextTool(TextTransform::TrimTrailingWhitespace),
                    CommandId::FormatJson => Message::ApplyTextTool(TextTransform::FormatJsonPretty),
                    CommandId::MinifyJson => Message::ApplyTextTool(TextTransform::MinifyJson),
                    CommandId::ToUpper => Message::ApplyTextTool(TextTransform::ToUppercase),
                    CommandId::ToLower => Message::ApplyTextTool(TextTransform::ToLowercase),
                };
                return self.update(next);
            }
            Message::DismissOverlays => {
                // Close topmost overlay first (VS Code / Zed Esc layering)
                if self.pending_modal.is_some() {
                    self.pending_modal = None;
                } else if self.show_command_palette {
                    self.show_command_palette = false;
                } else if self.show_settings {
                    self.show_settings = false;
                } else if self.show_goto_line {
                    self.show_goto_line = false;
                } else if self.diff_view.is_some() {
                    self.diff_view = None;
                } else if self.show_find_bar {
                    self.show_find_bar = false;
                    self.find_matches.clear();
                }
            }
            Message::AppCloseRequested(win_id) => {
                let any_dirty = self.tabs.iter().any(|t| t.dirty);
                if self.config.prompt_on_exit_dirty && any_dirty {
                    self.pending_modal = Some(PendingModal::ExitWithDirtyTabs(win_id));
                } else {
                    self.persist_session();
                    return window::close(win_id);
                }
            }
            Message::ConfirmExitSaveAll(win_id) => {
                self.pending_modal = None;
                let count = self.tabs.len();
                for idx in 0..count {
                    if self.tabs[idx].dirty {
                        self.save_tab(idx, false);
                    }
                }
                self.persist_session();
                return window::close(win_id);
            }
            Message::ConfirmExitDiscardAll(win_id) => {
                self.pending_modal = None;
                self.persist_session();
                return window::close(win_id);
            }
        }
        Task::none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_window_auto_slide_commits_edits_and_retreats_cleanly() {
        let dir = std::env::temp_dir().join("nyanotepad_app_state_test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("slide_test.log");

        // Create a ~160 KiB file (> 2 * LARGE_WINDOW_BYTES)
        let mut raw = String::new();
        for i in 1..=2500 {
            raw.push_str(&format!("line-{i:04}: payload_content_for_sliding_window_test\n"));
        }
        std::fs::write(&path, raw.as_bytes()).unwrap();

        let doc = Document::open(&path).unwrap();
        let mut tab = DocumentTab {
            id: "test_large".into(),
            title: "slide_test.log".into(),
            doc,
            mode: TabViewMode::LargeVirtual {
                content: text_editor::Content::new(),
                window_start_byte: 0,
                window_orig_byte_len: 0,
                window_dirty: false,
                approx_start_line: 1,
                scroll_ratio: 0.0,
                scroll_top_line: 0.0,
                last_read_us: 0,
            },
            dirty: false,
            external_change_pending: false,
            tail_mode: false,
            draft_file: None,
        };
        tab.refresh_large_viewport();

        // Simulate editing inside window 0
        if let TabViewMode::LargeVirtual {
            content,
            window_dirty,
            ..
        } = &mut tab.mode
        {
            let edited = content.text().replacen("line-0001:", "EDITED-0001:", 1);
            *content = text_editor::Content::with_text(&edited);
            *window_dirty = true;
            tab.dirty = true;
        }

        // Slide forward past the end of window 0 -> must auto-commit edit & advance window_start_byte
        assert!(tab.slide_large_window(true));
        if let TabViewMode::LargeVirtual {
            window_start_byte, ..
        } = &tab.mode
        {
            assert!(*window_start_byte > 0);
        }

        // Slide back to window 0 -> edit made before sliding MUST still be present!
        assert!(tab.slide_large_window(false));
        if let TabViewMode::LargeVirtual { content, .. } = &tab.mode {
            assert!(content.text().contains("EDITED-0001:"));
        }

        // Jump to exact line 1500
        tab.jump_to_line(1500).unwrap();
        if let TabViewMode::LargeVirtual { content, .. } = &tab.mode {
            assert!(content.text().contains("line-1500:"));
        }

        let _ = std::fs::remove_file(&path);
    }
}
