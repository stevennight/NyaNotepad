use crate::editor_widget::{
    ClickKind, EditorCommand, EditorPaneState, MoveKind, comment_prefix_for_ext, max_scroll_lines,
};
use crate::jobs;
use crate::updater::{self, UpdateCheckResult};
use iced::widget::{Id, markdown, operation, scrollable};
use iced::{Task, window};
use nyanotepad_core::Document;
use nyanotepad_core::buffer::EditOp;
use nyanotepad_core::checkpoint::{
    CheckpointEntry, create_checkpoint, document_key, list_checkpoints, load_checkpoint_bytes,
};
use nyanotepad_core::diff::{LargeFileDiffReport, TextDiffReport, diff_lines};
use nyanotepad_core::encoding::{LineEnding, TextEncoding};
use nyanotepad_core::index::LineIndex;
use nyanotepad_core::markdown::{
    MarkdownHeading, extract_markdown_outline, is_markdown_extension,
};
use nyanotepad_core::paths::DataPaths;
use nyanotepad_core::recovery::{WalWriter, replay_wal};
use nyanotepad_core::search::{
    FolderSearchHit, FolderSearchReport, SearchMatch, SearchOptions, SearchReport, TreeEntry,
    replace_all_in_document, search_document,
};
use nyanotepad_core::session::{
    AppConfig, EditorFontPreference, SessionSnapshot, SessionTabRecord, ThemePreference,
    UpdateChannel, read_draft_file, remove_draft_file,
};
use nyanotepad_core::text_tools::{TextTransform, apply_transform};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// Soft limit for full-text in-memory helpers (Markdown preview, text tools, line-by-line text diff).
pub const FULL_TEXT_TOOL_LIMIT: usize = 8 * 1024 * 1024;
/// Above 2 MiB, in-file search runs asynchronously on a background worker thread.
const ASYNC_SEARCH_THRESHOLD: u64 = 2 * 1024 * 1024;

pub fn primary_editor_id() -> Id {
    Id::new("primary_virtual_editor")
}

pub fn split_editor_id() -> Id {
    Id::new("split_virtual_editor")
}

pub fn find_input_id() -> Id {
    Id::new("find_bar_input")
}

pub fn palette_input_id() -> Id {
    Id::new("command_palette_input")
}

pub fn palette_scroll_id() -> Id {
    Id::new("command_palette_scroll")
}

pub fn goto_line_input_id() -> Id {
    Id::new("goto_line_modal_input")
}

pub fn folder_search_input_id() -> Id {
    Id::new("sidebar_folder_search_input")
}

pub fn quick_open_input_id() -> Id {
    Id::new("quick_open_modal_input")
}

pub fn quick_open_scroll_id() -> Id {
    Id::new("quick_open_modal_scroll")
}

pub fn tab_bar_scroll_id() -> Id {
    Id::new("tab_bar_strip_scroll")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneTarget {
    Primary,
    Split,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderPickPurpose {
    OpenWorkspace,
    OpenFolderSearch,
    CustomDataDir,
}

pub struct DocumentTab {
    pub id: String,
    pub title: String,
    pub doc: Document,
    pub pane: EditorPaneState,
    pub dirty: bool,
    pub external_change_pending: bool,
    pub tail_mode: bool,
    pub draft_file: Option<String>,
    pub wal_file: Option<String>,
    pub wal_writer: Option<WalWriter>,
    pub indexing: bool,
}

fn doc_id_bytes(tab_id: &str) -> [u8; 16] {
    let mut out = [0u8; 16];
    let raw = tab_id.as_bytes();
    for (i, &b) in raw.iter().enumerate() {
        out[i % 16] ^= b.wrapping_add((i as u8).wrapping_mul(31));
    }
    out
}

impl DocumentTab {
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

    pub fn is_large_file(&self) -> bool {
        self.doc.total_bytes() > FULL_TEXT_TOOL_LIMIT as u64
    }

    /// Incrementally append `EditOp`s to this tab's CRC32 WAL journal (microseconds, O(edit_size),
    /// works identically for 10 KB drafts AND 2 GiB files without copying the file!).
    pub fn record_wal_ops(&mut self, paths: &DataPaths, ops: &[EditOp]) {
        if ops.is_empty() {
            return;
        }
        if self.wal_writer.is_none() {
            let filename = self
                .wal_file
                .get_or_insert_with(|| format!("{}.wal", self.id))
                .clone();
            let wal_path = paths.wal_dir().join(&filename);
            let fp = self
                .doc
                .buffer()
                .original_source()
                .map(|s| s.fingerprint());
            if let Ok(writer) = WalWriter::create(&wal_path, doc_id_bytes(&self.id), fp) {
                self.wal_writer = Some(writer);
            }
        }
        if let Some(writer) = &mut self.wal_writer {
            let _ = writer.append_ops(ops);
        }
    }

    /// Clear WAL journal once saved cleanly or undone back to clean state.
    pub fn clear_wal(&mut self, paths: &DataPaths) {
        if let Some(mut writer) = self.wal_writer.take() {
            let _ = writer.append_clean_save_marker();
        }
        if let Some(wf) = self.wal_file.take() {
            remove_draft_file(paths, &wf);
        }
        if let Some(df) = self.draft_file.take() {
            remove_draft_file(paths, &df);
        }
    }

    /// Jump cursor and viewport to a 1-based line number in O(log C + local scan) for ANY file size.
    pub fn jump_to_line(&mut self, line_1based: u64) -> Result<(), String> {
        let target_0 = line_1based.saturating_sub(1);
        let (off, resolved_line, _) = self
            .doc
            .byte_offset_of_line_fast(target_0)
            .map_err(|e| e.to_string())?;
        self.pane.cursor_byte = off;
        self.pane.anchor_byte = None;
        self.pane.preferred_col = None;
        self.pane.center_on_line(&self.doc, resolved_line);
        Ok(())
    }

    /// Jump cursor and viewport to an exact byte range (e.g. search match) and select it.
    pub fn jump_to_byte_range(&mut self, start_byte: u64, byte_len: usize) {
        let start = start_byte.clamp(self.doc.content_start_byte(), self.doc.total_bytes());
        let end = (start + byte_len as u64).min(self.doc.total_bytes());
        self.pane.anchor_byte = if end > start { Some(start) } else { None };
        self.pane.cursor_byte = end;
        self.pane.preferred_col = None;
        let (line_0, _, _) = self.pane.cursor_line_col(&self.doc);
        self.pane.center_on_line(&self.doc, line_0);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarMode {
    Files,
    FolderSearch,
    History,
    Outline,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffJumpSide {
    None,
    /// Jump target tab to `range.right_start..range.right_end` (Disk vs Current Edit).
    RightInTarget,
    /// Jump target tab to `range.left_start..range.left_end` (Active vs Split).
    LeftInTarget,
}

#[derive(Debug, Clone)]
pub enum DiffPayload {
    Loading { detail: String },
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
    pub jump_side: DiffJumpSide,
    pub target_tab_id: Option<String>,
    pub elapsed_ms: Option<f64>,
}

#[derive(Debug, Clone)]
pub enum QuickOpenTarget {
    OpenTab(usize),
    File(PathBuf),
}

#[derive(Debug, Clone)]
pub struct QuickOpenItem {
    pub title: String,
    pub subtitle: String,
    pub badge: &'static str,
    pub target: QuickOpenTarget,
}

#[derive(Debug, Clone)]
pub enum ContextMenuKind {
    Editor,
    Tab { idx: usize },
}

#[derive(Debug, Clone)]
pub struct ContextMenuState {
    pub x: f32,
    pub y: f32,
    pub kind: ContextMenuKind,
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
    CycleTab(i32),
    ReopenClosedTab,
    RequestCloseTab(usize),
    RequestCloseActiveTab,
    CloseOtherTabs(usize),
    CloseSavedTabs,
    CopyTabPath(usize),
    OpenTabInSplit(usize),
    OpenTabContextMenu(usize),
    ToggleTabSwitcher,
    SelectTabFromSwitcher(usize),
    TabDragStart(usize),
    TabDragHover(usize),
    TabDragEnd,
    TabHoverChanged(Option<usize>),
    MoveTab(usize, usize),
    TabBarWheelScroll(f32),
    ConfirmCloseSave,
    ConfirmCloseDiscard,
    CancelModal,

    OpenFileDialog,
    FilePicked(Option<PathBuf>),
    OpenFolderDialog,
    FolderPicked(FolderPickPurpose, Option<PathBuf>),
    WorkspaceTreeLoaded(PathBuf, Result<Vec<TreeEntry>, String>),
    OpenPath(PathBuf),
    FileHovered(PathBuf),
    FilesHoveredLeft,
    SaveActive,
    SaveAsActive,
    SaveTargetPicked {
        tab_id: String,
        path: Option<PathBuf>,
        close_after_save: bool,
    },
    AsyncSaveTempReady {
        tab_id: String,
        target: PathBuf,
        expected_rev: u64,
        close_after_save: bool,
        result: Result<(PathBuf, u64), String>,
    },

    // Background SIMD LineIndex completion
    LineIndexReady(String, Result<LineIndex, String>),

    // Unified VirtualCodeEditor commands
    EditorCmd(PaneTarget, EditorCommand),
    UndoActive,
    RedoActive,
    ToggleCommentActive,
    MoveLinesActive(bool),
    ContextCopy,
    ContextCut,
    ContextPasteRequest,
    ContextPasteApply(Option<String>),
    ContextFindSelection,
    CloseContextMenu,

    // Go to Line
    OpenGotoLine,
    GotoLineInputChanged(String),
    SubmitGotoLine,
    JumpToLine(u64),

    // Find & Replace (sync small + async large)
    OpenFindBar(bool),
    CloseFindBar,
    FindQueryChanged(String),
    ReplaceTextChanged(String),
    ToggleFindCase,
    ToggleFindRegex,
    ToggleFindWholeWord,
    FindSubmit,
    FindCompleted {
        job_id: u64,
        jump_to_first: bool,
        elapsed_ms: f64,
        result: Result<SearchReport, String>,
    },
    FindNextMatch,
    FindPrevMatch,
    ReplaceCurrentMatch,
    RunReplaceAllInActive,
    JumpToSearchMatch(usize),
    DuplicateCurrentLine,
    DeleteCurrentLine,

    // Sidebar & Async Folder Search
    ToggleSidebar,
    SwitchSidebarMode(SidebarMode),
    ToggleDirCollapsed(PathBuf),
    SidebarFilterChanged(String),
    RefreshWorkspace,
    ResizeSidebar(f32),
    SaveSidebarWidth,
    OpenFolderSearch,
    FolderSearchQueryChanged(String),
    RunFolderSearch,
    FolderSearchCompleted {
        job_id: u64,
        elapsed_ms: f64,
        result: Result<FolderSearchReport, String>,
    },
    OpenFolderHit(PathBuf, u64, usize),

    // Split View (True Editable Dual Pane)
    ToggleSplitView,
    SelectSplitTab(usize),

    // Text Tools
    ApplyTextTool(TextTransform),

    // Diff, Checkpoints, Tail
    CompareActiveWithDisk,
    CompareActiveWithSplit,
    LargeDiffCompleted {
        job_id: u64,
        target_tab_id: Option<String>,
        secondary_tab_id: Option<String>,
        title: String,
        left_label: String,
        right_label: String,
        jump_side: DiffJumpSide,
        elapsed_ms: f64,
        result: Result<LargeFileDiffReport, String>,
    },
    JumpToDiffByte {
        byte_offset: u64,
        byte_len: usize,
    },
    ToggleDiffContextOnly,
    CloseDiffView,
    OpenHistorySidebar,
    CheckpointLabelChanged(String),
    CreateManualCheckpoint,
    CompareWithCheckpoint(usize),
    RestoreCheckpoint(usize),
    ToggleTailMode,

    // Markdown, Settings, Font & Tab preferences
    ToggleMarkdownPreview,
    OpenMarkdownOutline,
    MarkdownLinkClicked(markdown::Uri),
    ToggleSettings,
    ToggleShortcuts,
    AdjustFontSize(f32),
    ToggleEditorFont,
    CycleTabStyle,
    PickCustomDataDir,
    ResetCustomDataDir,

    // Live External File Watcher
    WindowFocused,
    WindowUnfocused,
    CheckExternalChanges,
    ExternalWatchTick,
    ExternalChangesDetected(Vec<String>),
    ReloadExternalActive,
    DismissExternalBanner,

    // Status bar & settings toggles
    CycleEncoding,
    CycleLineEnding,
    ToggleWordWrap,
    ToggleTheme,
    SetTheme(ThemePreference),
    ToggleCompactToolbar,
    TogglePromptOnExit,
    ToggleAutoReloadClean,

    // App Updates (check & silent auto-update)
    CheckForUpdates { manual: bool },
    UpdateCheckCompleted {
        seq: u64,
        manual: bool,
        result: Result<UpdateCheckResult, String>,
    },
    SetUpdateChannel(UpdateChannel),
    ToggleAutoCheckUpdates,
    DownloadAndInstallUpdate,
    UpdateInstallCompleted(Result<(), String>),
    OpenUpdateReleaseUrl(String),
    DismissUpdateBanner,

    // Command Palette & Quick Open
    ToggleCommandPalette,
    CommandQueryChanged(String),
    CommandPaletteMove(i32),
    CommandPaletteExecuteSelected,
    ExecuteCommand(CommandId),
    ToggleQuickOpen,
    QuickOpenQueryChanged(String),
    QuickOpenMove(i32),
    QuickOpenExecuteSelected,
    QuickOpenActivate(QuickOpenTarget),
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
    QuickOpen,
    ReopenClosedTab,
    Save,
    SaveAs,
    Undo,
    Redo,
    ToggleComment,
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
    ShowShortcuts,
    ZoomIn,
    ZoomOut,
    ToggleEditorFont,
    CycleTabStyle,
    ToggleTheme,
    ToggleCompactToolbar,
    ToggleWordWrap,
    TogglePromptOnExit,
    ToggleAutoReloadClean,
    CycleEncoding,
    CycleLineEnding,
    CheckExternalChanges,
    CheckForUpdates,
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
    CommandSpec { id: CommandId::QuickOpen, label: "快速打开文件 / 最近文件 (Quick Open)", shortcut: "Cmd/Ctrl+P" },
    CommandSpec { id: CommandId::ReopenClosedTab, label: "恢复刚关闭的标签页 (Reopen Closed Tab)", shortcut: "Cmd/Ctrl+Shift+T" },
    CommandSpec { id: CommandId::Save, label: "保存当前文件 (Save)", shortcut: "Cmd/Ctrl+S" },
    CommandSpec { id: CommandId::SaveAs, label: "另存为 (Save As)", shortcut: "Cmd/Ctrl+Shift+S" },
    CommandSpec { id: CommandId::Undo, label: "撤销 (Undo)", shortcut: "Cmd/Ctrl+Z" },
    CommandSpec { id: CommandId::Redo, label: "重做 (Redo)", shortcut: "Cmd/Ctrl+Shift+Z" },
    CommandSpec { id: CommandId::ToggleComment, label: "切换当前行/选区注释 (Toggle Comment)", shortcut: "Cmd/Ctrl+/" },
    CommandSpec { id: CommandId::Find, label: "查找 (Find in File)", shortcut: "Cmd/Ctrl+F" },
    CommandSpec { id: CommandId::Replace, label: "查找并替换 (Find & Replace)", shortcut: "Cmd/Ctrl+H" },
    CommandSpec { id: CommandId::GotoLine, label: "跳转到指定行号 (Go to Line)", shortcut: "Cmd/Ctrl+G" },
    CommandSpec { id: CommandId::FolderSearch, label: "在文件夹中搜索 (Search in Folder)", shortcut: "Cmd/Ctrl+Shift+F" },
    CommandSpec { id: CommandId::ToggleSidebar, label: "显示 / 隐藏左侧边栏 (Toggle Sidebar)", shortcut: "Cmd/Ctrl+B" },
    CommandSpec { id: CommandId::ToggleSplitView, label: "开启 / 关闭双栏可编辑分屏 (Toggle Split View)", shortcut: "Cmd/Ctrl+\\" },
    CommandSpec { id: CommandId::CompareWithDisk, label: "差异对比：当前编辑 vs 磁盘原文件 (Diff vs Disk)", shortcut: "Cmd/Ctrl+D" },
    CommandSpec { id: CommandId::CompareWithSplit, label: "差异对比：当前标签 vs 分屏标签 (Diff vs Split)", shortcut: "" },
    CommandSpec { id: CommandId::OpenHistory, label: "查看历史存档点面板 (Checkpoint History)", shortcut: "" },
    CommandSpec { id: CommandId::CreateCheckpoint, label: "创建手动存档点 (Create Checkpoint)", shortcut: "" },
    CommandSpec { id: CommandId::ToggleTailMode, label: "开启 / 关闭日志实时追踪 (tail -f)", shortcut: "" },
    CommandSpec { id: CommandId::ToggleMarkdownPreview, label: "Markdown：开启 / 关闭侧边实时预览", shortcut: "" },
    CommandSpec { id: CommandId::OpenMarkdownOutline, label: "Markdown：打开文档大纲 (Outline)", shortcut: "" },
    CommandSpec { id: CommandId::OpenSettings, label: "打开设置与数据目录配置 (Settings)", shortcut: "Cmd/Ctrl+," },
    CommandSpec { id: CommandId::ShowShortcuts, label: "快捷键速查表 (Keyboard Shortcuts)", shortcut: "Cmd/Ctrl+?" },
    CommandSpec { id: CommandId::ZoomIn, label: "放大编辑器字号 (Zoom In)", shortcut: "Cmd/Ctrl++" },
    CommandSpec { id: CommandId::ZoomOut, label: "缩小编辑器字号 (Zoom Out)", shortcut: "Cmd/Ctrl+-" },
    CommandSpec { id: CommandId::ToggleEditorFont, label: "切换编辑器字体：等宽代码字体 / 系统字体", shortcut: "" },
    CommandSpec { id: CommandId::CycleTabStyle, label: "切换 Tab 缩进风格（4空格 / 2空格 / 制表符）", shortcut: "" },
    CommandSpec { id: CommandId::ToggleTheme, label: "切换界面主题：Tokyo Dark / One Dark / GitHub Light / Warm Paper", shortcut: "" },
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
    CommandSpec { id: CommandId::CheckForUpdates, label: "检查软件更新 (Check for Updates)", shortcut: "" },
];

pub struct AppState {
    pub paths: DataPaths,
    pub config: AppConfig,
    pub tabs: Vec<DocumentTab>,
    pub active_tab: usize,
    pub active_pane: PaneTarget,
    pub split_tab: Option<usize>,
    pub split_pane: EditorPaneState,
    pub untitled_counter: usize,
    pub status_toast: String,

    // Typing coalescing
    last_edit_at: Option<Instant>,
    edit_burst_id: u64,

    // Async job coordination
    pub window_focused: bool,
    pub is_searching: bool,
    pub is_folder_searching: bool,
    pub is_saving: bool,
    watch_in_flight: bool,
    search_job_id: u64,
    search_cancel: Arc<AtomicBool>,
    folder_search_job_id: u64,
    folder_search_cancel: Arc<AtomicBool>,
    diff_job_id: u64,
    diff_cancel: Arc<AtomicBool>,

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
    last_find_query: String,
    last_find_tab_rev: (String, u64),

    // Sidebar / Workspace folder state
    pub show_sidebar: bool,
    pub sidebar_mode: SidebarMode,
    pub workspace_root: Option<PathBuf>,
    pub workspace_tree: Vec<TreeEntry>,
    pub collapsed_dirs: HashSet<PathBuf>,
    pub sidebar_filter: String,
    pub folder_search_query: String,
    pub folder_search_hits: Vec<FolderSearchHit>,
    pub folder_search_summary: String,

    // Overlays & Diff / History / Markdown / Settings
    pub diff_view: Option<DiffViewState>,
    pub checkpoints: Vec<CheckpointEntry>,
    pub checkpoint_label_input: String,
    pub show_markdown_preview: bool,
    pub markdown_preview: markdown::Content,
    pub markdown_outline: Vec<MarkdownHeading>,
    pub show_settings: bool,
    pub show_shortcuts: bool,
    pub show_goto_line: bool,
    pub goto_line_input: String,
    pub show_command_palette: bool,
    pub command_query: String,
    pub command_selected_idx: usize,
    pub show_quick_open: bool,
    pub quick_open_query: String,
    pub quick_open_selected_idx: usize,
    pub closed_tabs_history: Vec<PathBuf>,
    pub pending_modal: Option<PendingModal>,
    pub context_menu: Option<ContextMenuState>,
    pub show_tab_switcher: bool,
    pub dragging_tab: Option<usize>,
    pub drag_over_tab: Option<usize>,
    pub hovered_tab: Option<usize>,
    pub hovered_file: Option<PathBuf>,

    // Software Update state
    pub update_check_busy: bool,
    pub update_install_busy: bool,
    pub update_check_result: Option<UpdateCheckResult>,
    pub update_error: Option<String>,
    pub update_banner_dismissed: bool,
    update_check_seq: u64,
}

impl AppState {
    pub fn new_and_restore() -> Self {
        Self::new_with_paths(DataPaths::resolve(None, None), true)
    }

    pub fn new_with_paths(paths: DataPaths, read_cli: bool) -> Self {
        let _ = paths.ensure_dirs();
        let config = AppConfig::load(&paths);

        let mut app = Self {
            paths,
            config,
            tabs: Vec::new(),
            active_tab: 0,
            active_pane: PaneTarget::Primary,
            split_tab: None,
            split_pane: EditorPaneState::default(),
            untitled_counter: 1,
            status_toast: "已保护 ✓".into(),
            last_edit_at: None,
            edit_burst_id: 1,
            window_focused: true,
            is_searching: false,
            is_folder_searching: false,
            is_saving: false,
            watch_in_flight: false,
            search_job_id: 0,
            search_cancel: Arc::new(AtomicBool::new(false)),
            folder_search_job_id: 0,
            folder_search_cancel: Arc::new(AtomicBool::new(false)),
            diff_job_id: 0,
            diff_cancel: Arc::new(AtomicBool::new(false)),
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
            last_find_query: String::new(),
            last_find_tab_rev: (String::new(), 0),
            show_sidebar: false,
            sidebar_mode: SidebarMode::Files,
            workspace_root: None,
            workspace_tree: Vec::new(),
            collapsed_dirs: HashSet::new(),
            sidebar_filter: String::new(),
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
            show_shortcuts: false,
            show_goto_line: false,
            goto_line_input: String::new(),
            show_command_palette: false,
            command_query: String::new(),
            command_selected_idx: 0,
            show_quick_open: false,
            quick_open_query: String::new(),
            quick_open_selected_idx: 0,
            closed_tabs_history: Vec::new(),
            pending_modal: None,
            context_menu: None,
            show_tab_switcher: false,
            dragging_tab: None,
            drag_over_tab: None,
            hovered_tab: None,
            hovered_file: None,
            update_check_busy: false,
            update_install_busy: false,
            update_check_result: None,
            update_error: None,
            update_banner_dismissed: false,
            update_check_seq: 0,
        };

        app.restore_session();

        if read_cli {
            let cli_args: Vec<PathBuf> = std::env::args().skip(1).map(PathBuf::from).collect();
            for arg in cli_args {
                if arg.is_dir() {
                    app.workspace_root = Some(arg.clone());
                    if let Ok(tree) = nyanotepad_core::search::list_workspace_tree(&arg, 4, 800) {
                        app.workspace_tree = tree;
                        app.show_sidebar = true;
                        app.sidebar_mode = SidebarMode::Files;
                    }
                } else if arg.is_file() {
                    let _ = app.open_path(arg);
                }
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

    pub fn focused_tab_index(&self) -> usize {
        match self.active_pane {
            PaneTarget::Primary => self.active_tab,
            PaneTarget::Split => self.split_tab.unwrap_or(self.active_tab),
        }
    }

    pub fn indent_unit(&self) -> String {
        if self.config.use_spaces_for_tab {
            " ".repeat(self.config.tab_width.clamp(2, 8))
        } else {
            "\t".to_string()
        }
    }

    pub fn filtered_commands(&self) -> Vec<&'static CommandSpec> {
        let q = self.command_query.trim().to_ascii_lowercase();
        COMMANDS
            .iter()
            .filter(|cmd| q.is_empty() || cmd.label.to_ascii_lowercase().contains(&q))
            .collect()
    }

    pub fn filtered_quick_open_items(&self) -> Vec<QuickOpenItem> {
        let q = self.quick_open_query.trim().to_ascii_lowercase();
        let mut seen_paths: HashSet<PathBuf> = HashSet::new();
        let mut scored: Vec<(i32, QuickOpenItem)> = Vec::new();

        // 1. Open tabs first
        for (idx, tab) in self.tabs.iter().enumerate() {
            let subtitle = tab
                .doc
                .path()
                .map(|p| {
                    seen_paths.insert(p.to_path_buf());
                    p.display().to_string()
                })
                .unwrap_or_else(|| "未保存草稿".into());
            let hay = format!("{} {}", tab.title, subtitle).to_ascii_lowercase();
            if let Some(s) = fuzzy_score(&q, &hay) {
                scored.push((
                    s + 50,
                    QuickOpenItem {
                        title: tab.title.clone(),
                        subtitle,
                        badge: "已打开",
                        target: QuickOpenTarget::OpenTab(idx),
                    },
                ));
            }
        }

        // 2. Workspace files
        for entry in &self.workspace_tree {
            if entry.is_dir || seen_paths.contains(&entry.path) {
                continue;
            }
            seen_paths.insert(entry.path.clone());
            let rel = self
                .workspace_root
                .as_ref()
                .and_then(|r| entry.path.strip_prefix(r).ok())
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| entry.path.display().to_string());
            let hay = format!("{} {}", entry.name, rel).to_ascii_lowercase();
            if let Some(s) = fuzzy_score(&q, &hay) {
                scored.push((
                    s + 20,
                    QuickOpenItem {
                        title: entry.name.clone(),
                        subtitle: rel,
                        badge: "工作区",
                        target: QuickOpenTarget::File(entry.path.clone()),
                    },
                ));
            }
        }

        // 3. Recent files persisted in AppConfig
        for path in &self.config.recent_files {
            if seen_paths.contains(path) || !path.exists() {
                continue;
            }
            seen_paths.insert(path.clone());
            let name = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("file")
                .to_string();
            let sub = path.display().to_string();
            let hay = format!("{name} {sub}").to_ascii_lowercase();
            if let Some(s) = fuzzy_score(&q, &hay) {
                scored.push((
                    s,
                    QuickOpenItem {
                        title: name,
                        subtitle: sub,
                        badge: "最近",
                        target: QuickOpenTarget::File(path.clone()),
                    },
                ));
            }
        }

        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.title.cmp(&b.1.title)));
        scored.into_iter().take(60).map(|(_, it)| it).collect()
    }

    fn record_recent_file(&mut self, path: PathBuf) {
        self.config.recent_files.retain(|p| p != &path);
        self.config.recent_files.insert(0, path);
        self.config.recent_files.truncate(15);
    }

    pub fn any_tail_active(&self) -> bool {
        self.tabs.iter().any(|t| t.tail_mode)
    }

    pub fn has_disk_tabs(&self) -> bool {
        self.tabs.iter().any(|t| t.doc.path().is_some())
    }

    pub fn any_tab_indexing(&self) -> bool {
        self.tabs.iter().any(|t| t.indexing)
    }

    pub fn is_entry_hidden_by_collapse(&self, entry: &TreeEntry) -> bool {
        if self.collapsed_dirs.is_empty() {
            return false;
        }
        let mut cur = entry.parent.as_deref();
        while let Some(parent) = cur {
            if self.collapsed_dirs.contains(parent) {
                return true;
            }
            cur = parent.parent();
            if self.workspace_root.as_deref() == cur {
                break;
            }
        }
        false
    }

    /// Launch background SIMD full-file `LineIndex` tasks for any unindexed tabs (> 512 KiB).
    pub fn schedule_missing_line_indexes(&mut self) -> Task<Message> {
        let mut tasks = Vec::new();
        for tab in &mut self.tabs {
            if !tab.doc.is_indexed()
                && !tab.indexing
                && let Some(src) = tab.doc.buffer().original_source().cloned()
            {
                tab.indexing = true;
                let tab_id = tab.id.clone();
                let enc = tab.doc.encoding();
                tasks.push(jobs::build_line_index_async(src, enc, move |res| {
                    Message::LineIndexReady(tab_id, res)
                }));
            }
        }
        Task::batch(tasks)
    }

    fn schedule_line_index_for_tab(&mut self, idx: usize) -> Task<Message> {
        let Some(tab) = self.tabs.get_mut(idx) else {
            return Task::none();
        };
        if tab.doc.is_indexed() || tab.indexing {
            return Task::none();
        }
        let Some(src) = tab.doc.buffer().original_source().cloned() else {
            return Task::none();
        };
        tab.indexing = true;
        let tab_id = tab.id.clone();
        let enc = tab.doc.encoding();
        jobs::build_line_index_async(src, enc, move |res| Message::LineIndexReady(tab_id, res))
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
            .and_then(|t| t.doc.read_all_for_display(FULL_TEXT_TOOL_LIMIT).ok().flatten())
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
            pane: EditorPaneState::default(),
            dirty: false,
            external_change_pending: false,
            tail_mode: false,
            draft_file: None,
            wal_file: None,
            wal_writer: None,
            indexing: false,
        };
        self.tabs.push(tab);
        self.active_tab = self.tabs.len() - 1;
        self.active_pane = PaneTarget::Primary;
    }

    fn open_folder_async(&mut self, dir: PathBuf) -> Task<Message> {
        if !dir.is_dir() {
            return Task::none();
        }
        self.status_toast = "正在扫描工作区目录…".into();
        jobs::scan_workspace_tree_async(dir, Message::WorkspaceTreeLoaded)
    }

    fn open_path(&mut self, path: PathBuf) -> Task<Message> {
        self.hovered_file = None;
        if path.is_dir() {
            return self.open_folder_async(path);
        }

        if let Some(idx) = self
            .tabs
            .iter()
            .position(|t| t.doc.path().is_some_and(|p| p == path))
        {
            self.active_tab = idx;
            self.active_pane = PaneTarget::Primary;
            return operation::focus(primary_editor_id());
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

                let start_byte = doc.content_start_byte();
                let mut pane = EditorPaneState::default();
                pane.cursor_byte = start_byte;

                let tab = DocumentTab {
                    id: Self::next_id(),
                    title,
                    doc,
                    pane,
                    dirty: false,
                    external_change_pending: false,
                    tail_mode: false,
                    draft_file: None,
                    wal_file: None,
                    wal_writer: None,
                    indexing: false,
                };

                let new_idx = if self.tabs.len() == 1
                    && self.tabs[0].doc.path().is_none()
                    && !self.tabs[0].dirty
                    && self.tabs[0].doc.total_bytes() == 0
                {
                    self.tabs[0] = tab;
                    0
                } else {
                    self.tabs.push(tab);
                    self.tabs.len() - 1
                };
                self.active_tab = new_idx;
                self.active_pane = PaneTarget::Primary;
                self.find_matches.clear();
                self.find_current_idx = None;
                self.record_recent_file(path);
                self.refresh_checkpoints();
                self.refresh_markdown_views();
                self.status_toast = format!("打开耗时 {open_ms:.2} ms | 已保护 ✓");
                self.persist_session();

                let idx_task = self.schedule_line_index_for_tab(new_idx);
                Task::batch([operation::focus(primary_editor_id()), idx_task])
            }
            Err(e) => {
                self.status_toast = format!("打开失败: {e}");
                Task::none()
            }
        }
    }

    fn begin_save_tab(&mut self, idx: usize, force_dialog: bool, close_after_save: bool) -> Task<Message> {
        let Some(tab) = self.tabs.get(idx) else {
            return Task::none();
        };
        let tab_id = tab.id.clone();
        if !force_dialog
            && let Some(path) = tab.doc.path().map(PathBuf::from)
        {
            return self.launch_async_save(idx, path, close_after_save);
        }
        let suggested = tab.title.clone();
        jobs::save_file_dialog_async(suggested, move |path| Message::SaveTargetPicked {
            tab_id,
            path,
            close_after_save,
        })
    }

    fn launch_async_save(&mut self, idx: usize, target: PathBuf, close_after_save: bool) -> Task<Message> {
        let Some(tab) = self.tabs.get(idx) else {
            return Task::none();
        };

        // Lightweight auto-checkpoint for normal-sized files
        if !tab.is_large_file()
            && let Ok(Some(text)) = tab.doc.read_all_for_display(FULL_TEXT_TOOL_LIMIT)
        {
            let key = document_key(tab.doc.path().or(Some(target.as_path())), &tab.id);
            let _ = create_checkpoint(&self.paths, &key, "保存前自动存档", false, text.as_bytes());
        }

        let snap = tab.doc.snapshot();
        let expected_rev = tab.doc.revision();
        let tab_id = tab.id.clone();
        self.is_saving = true;
        self.status_toast = "正在安全保存…".into();

        let target_clone = target.clone();
        jobs::write_save_temp_async(snap, target, move |result| Message::AsyncSaveTempReady {
            tab_id,
            target: target_clone,
            expected_rev,
            close_after_save,
            result,
        })
    }

    /// Synchronous save used only for explicit `ConfirmExitSaveAll` right before closing the window.
    fn save_tab_sync_for_exit(&mut self, idx: usize) {
        let Some(tab) = self.tabs.get_mut(idx) else {
            return;
        };
        let Some(target) = tab.doc.path().map(PathBuf::from) else {
            return;
        };
        if tab.doc.save_as(&target).is_ok() {
            tab.dirty = false;
            tab.external_change_pending = false;
            tab.clear_wal(&self.paths);
        }
    }

    pub fn effective_update_channel(&self) -> UpdateChannel {
        UpdateChannel::resolve_for_version(self.config.update_channel, updater::app_version())
    }

    pub fn start_update_check(&mut self, manual: bool) -> Task<Message> {
        self.update_check_seq = self.update_check_seq.wrapping_add(1);
        let seq = self.update_check_seq;
        self.update_check_busy = true;
        if manual {
            self.update_error = None;
            self.status_toast = "正在检查更新…".into();
        }
        let channel = self.effective_update_channel();
        let is_portable = self.paths.is_portable;
        jobs::check_for_updates_async(channel, is_portable, move |result| {
            Message::UpdateCheckCompleted {
                seq,
                manual,
                result,
            }
        })
    }

    pub fn move_tab(&mut self, from: usize, to: usize) {
        if from >= self.tabs.len() || to >= self.tabs.len() || from == to {
            return;
        }
        let active_id = self.tabs.get(self.active_tab).map(|t| t.id.clone());
        let split_id = self
            .split_tab
            .and_then(|i| self.tabs.get(i))
            .map(|t| t.id.clone());

        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);

        if let Some(aid) = active_id
            && let Some(pos) = self.tabs.iter().position(|t| t.id == aid)
        {
            self.active_tab = pos;
        }
        if let Some(sid) = split_id {
            self.split_tab = self.tabs.iter().position(|t| t.id == sid);
        }
        self.persist_session();
    }

    fn close_tab_immediately(&mut self, idx: usize) {
        if idx >= self.tabs.len() {
            return;
        }
        let mut removed = self.tabs.remove(idx);
        if let Some(p) = removed.doc.path().map(PathBuf::from) {
            self.closed_tabs_history.retain(|x| x != &p);
            self.closed_tabs_history.push(p);
            if self.closed_tabs_history.len() > 20 {
                self.closed_tabs_history.remove(0);
            }
        }
        removed.clear_wal(&self.paths);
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
                    self.active_pane = PaneTarget::Primary;
                } else if st > idx {
                    self.split_tab = Some(st - 1);
                }
            }
        }
        self.persist_session();
    }

    pub fn persist_session(&mut self) {
        let mut records = Vec::with_capacity(self.tabs.len());
        for tab in &mut self.tabs {
            // Ensure WAL is synced to disk if open (O(1) flush of tiny incremental frames!)
            if let Some(writer) = &tab.wal_writer {
                let _ = writer.sync();
            }

            let total_lines = tab.doc.estimated_total_lines().max(1);
            let scroll_ratio = (tab.pane.scroll_y_lines / total_lines as f64).clamp(0.0, 1.0);

            records.push(SessionTabRecord {
                id: tab.id.clone(),
                title: tab.title.clone(),
                file_path: tab.doc.path().map(PathBuf::from),
                encoding: tab.doc.encoding(),
                line_ending: tab.doc.line_ending(),
                dirty: tab.dirty,
                scroll_ratio,
                draft_file: tab.draft_file.clone(),
                wal_file: tab.wal_file.clone(),
                cursor_byte: tab.pane.cursor_byte,
                top_line: tab.pane.scroll_y_lines.floor().max(0.0) as u64,
                scroll_x: tab.pane.scroll_x_px,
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
            let mut doc = if let Some(path) = &rec.file_path {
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

            let mut dirty = rec.dirty;
            let mut external_change_pending = false;
            let mut wal_writer = None;

            // 1. Preferred: Replay incremental CRC32 WAL (works identically for small AND 2GB+ files!)
            if let Some(wf) = &rec.wal_file {
                let wal_path = self.paths.wal_dir().join(wf);
                if wal_path.exists() {
                    let cur_fp = doc
                        .buffer()
                        .original_source()
                        .map(|s| s.fingerprint().clone());
                    if let Ok(report) = replay_wal(&wal_path, doc.buffer_mut(), cur_fp.as_ref()) {
                        dirty = !report.clean_after_replay;
                        if report.fingerprint_matched == Some(false) {
                            external_change_pending = true;
                        }
                        if dirty {
                            wal_writer =
                                WalWriter::open_append(&wal_path, report.frames_applied as u64 + 1)
                                    .ok();
                        }
                    }
                }
            } else if rec.dirty
                && let Some(df) = &rec.draft_file
                && let Ok(bytes) = read_draft_file(&self.paths, df)
            {
                // 2. Backwards-compatible legacy `.draft` restore
                let cur_len = doc.total_bytes();
                let _ = doc.buffer_mut().apply_group(&[(0, cur_len, bytes)], 0, 0, None);
                doc.buffer_mut().set_dirty(true);
                dirty = true;
            }

            let mut pane = EditorPaneState {
                scroll_y_lines: rec.top_line as f64,
                scroll_x_px: rec.scroll_x,
                cursor_byte: rec.cursor_byte.max(doc.content_start_byte()),
                ..Default::default()
            };
            if rec.top_line == 0 && rec.scroll_ratio > 0.0 {
                let est = doc.estimated_total_lines().max(1) as f64;
                pane.scroll_y_lines = (rec.scroll_ratio * est).clamp(0.0, est - 1.0);
            }
            pane.clamp_to_doc(&doc);

            self.tabs.push(DocumentTab {
                id: rec.id,
                title: rec.title,
                doc,
                pane,
                dirty,
                external_change_pending,
                tail_mode: false,
                draft_file: rec.draft_file,
                wal_file: rec.wal_file,
                wal_writer,
                indexing: false,
            });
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

    fn start_find_in_active(&mut self, jump_to_first: bool) -> Task<Message> {
        let opts = self.current_search_options();
        if opts.query.is_empty() {
            self.search_cancel.store(true, Ordering::Relaxed);
            self.is_searching = false;
            self.find_matches.clear();
            self.find_current_idx = None;
            self.find_truncated = false;
            return Task::none();
        }
        let tab_idx = self.focused_tab_index();
        let Some(tab) = self.tabs.get(tab_idx) else {
            return Task::none();
        };

        // Small files (<= 2 MiB): instant synchronous search (< 1 ms)
        self.last_find_query = opts.query.clone();
        self.last_find_tab_rev = (tab.id.clone(), tab.doc.revision());
        if tab.doc.total_bytes() <= ASYNC_SEARCH_THRESHOLD {
            let t0 = Instant::now();
            let res = search_document(&tab.doc, &opts);
            let ms = t0.elapsed().as_secs_f64() * 1000.0;
            self.apply_find_report(jump_to_first, ms, res);
            return Task::none();
        }

        // Large files (> 2 MiB): cancellable background streaming search over O(1) BufferSnapshot!
        self.search_cancel.store(true, Ordering::Relaxed);
        self.search_job_id = self.search_job_id.wrapping_add(1);
        let job_id = self.search_job_id;
        let cancel = Arc::new(AtomicBool::new(false));
        self.search_cancel = cancel.clone();
        self.is_searching = true;
        self.status_toast = "后台流式搜索中…".into();

        let snap = tab.doc.snapshot();
        jobs::search_snapshot_async(snap, opts, cancel, move |elapsed_ms, result| {
            Message::FindCompleted {
                job_id,
                jump_to_first,
                elapsed_ms,
                result,
            }
        })
    }

    fn apply_find_report(
        &mut self,
        jump_to_first: bool,
        elapsed_ms: f64,
        res: Result<SearchReport, String>,
    ) {
        self.is_searching = false;
        match res {
            Ok(report) => {
                self.find_matches = report.matches;
                self.find_truncated = report.truncated;
                self.find_current_idx = if self.find_matches.is_empty() {
                    None
                } else {
                    // Pick the first match at or after the active pane's selection/cursor (wrapping to 0)
                    let cursor_start = self
                        .tabs
                        .get(self.focused_tab_index())
                        .map(|tab| {
                            let pane = match self.active_pane {
                                PaneTarget::Primary => &tab.pane,
                                PaneTarget::Split => &self.split_pane,
                            };
                            pane.selection_range()
                                .map(|(lo, _)| lo)
                                .unwrap_or(pane.cursor_byte)
                        })
                        .unwrap_or(0);
                    let nearest = self
                        .find_matches
                        .iter()
                        .position(|m| m.byte_offset >= cursor_start)
                        .unwrap_or(0);
                    Some(nearest)
                };
                let suffix = if self.find_truncated { "+" } else { "" };
                self.status_toast = format!(
                    "找到 {}{} 处匹配 ({:.1} ms)",
                    self.find_matches.len(),
                    suffix,
                    elapsed_ms
                );
                if jump_to_first && let Some(idx) = self.find_current_idx {
                    let _ = self.update(Message::JumpToSearchMatch(idx));
                }
            }
            Err(e) => {
                self.find_matches.clear();
                self.find_current_idx = None;
                self.status_toast = format!("查找表达式错误: {e}");
            }
        }
    }

    fn replace_current_match(&mut self) -> Task<Message> {
        if self.find_query.is_empty() {
            return Task::none();
        }
        if self.find_matches.is_empty() {
            return self.start_find_in_active(true);
        }
        let idx = self.find_current_idx.unwrap_or(0);
        let Some(m) = self.find_matches.get(idx).cloned() else {
            return Task::none();
        };
        let replacement = self.replace_text.clone();
        let tab_idx = self.focused_tab_index();
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return Task::none();
        };
        let end = (m.byte_offset + m.byte_len as u64).min(tab.doc.total_bytes());
        match tab
            .doc
            .apply_text_edit(m.byte_offset, end, &replacement, tab.pane.cursor_byte, None)
        {
            Ok((new_cur, ops)) => {
                tab.dirty = tab.doc.is_dirty();
                tab.record_wal_ops(&self.paths, &ops);
                tab.pane.cursor_byte = new_cur;
                tab.pane.anchor_byte = None;
                tab.pane
                    .ensure_cursor_visible(&tab.doc, self.config.font_size, self.config.word_wrap);
                self.status_toast = "已替换当前匹配 ✓".into();
                return self.start_find_in_active(false);
            }
            Err(e) => {
                self.status_toast = format!("替换失败: {e}");
            }
        }
        Task::none()
    }

    fn run_replace_all_in_active(&mut self) {
        let opts = self.current_search_options();
        let replacement = self.replace_text.clone();
        let tab_idx = self.focused_tab_index();
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return;
        };
        match replace_all_in_document(&mut tab.doc, &opts, &replacement) {
            Ok((count, ops)) => {
                if count > 0 {
                    tab.dirty = tab.doc.is_dirty();
                    tab.record_wal_ops(&self.paths, &ops);
                    tab.pane.clamp_to_doc(&tab.doc);
                    self.find_matches.clear();
                    self.find_current_idx = None;
                    self.status_toast = format!("已替换 {count} 处 ✓（可 Cmd/Ctrl+Z 一键撤销）");
                } else {
                    self.status_toast = "未找到可替换的匹配项".into();
                }
            }
            Err(e) => {
                self.status_toast = format!("替换失败: {e}");
            }
        }
    }

    fn apply_text_tool(&mut self, tool: TextTransform) {
        let tab_idx = self.focused_tab_index();
        let Some(tab) = self.tabs.get_mut(tab_idx) else {
            return;
        };
        if tab.is_large_file() {
            self.status_toast = "整篇文本转换工具仅适用于 8 MiB 以内的文件".into();
            return;
        }
        let Ok(Some(text)) = tab.doc.read_all_for_display(FULL_TEXT_TOOL_LIMIT) else {
            return;
        };
        match apply_transform(&text, tool) {
            Ok(transformed) => {
                let total = tab.doc.total_bytes();
                let start = tab.doc.content_start_byte();
                match tab
                    .doc
                    .apply_text_edit(start, total, &transformed, tab.pane.cursor_byte, None)
                {
                    Ok((new_cur, ops)) => {
                        tab.dirty = tab.doc.is_dirty();
                        tab.record_wal_ops(&self.paths, &ops);
                        tab.pane.cursor_byte = new_cur;
                        tab.pane.clamp_to_doc(&tab.doc);
                        self.status_toast = "文本工具处理完成 ✓（可 Cmd/Ctrl+Z 撤销）".into();
                    }
                    Err(e) => self.status_toast = format!("编码检查失败: {e}"),
                }
            }
            Err(e) => {
                self.status_toast = e;
            }
        }
    }

    fn next_coalesce_key(&mut self, break_burst: bool) -> Option<u64> {
        let now = Instant::now();
        let expired = self
            .last_edit_at
            .map(|t| now.duration_since(t).as_millis() > 650)
            .unwrap_or(true);
        if break_burst || expired {
            self.edit_burst_id = self.edit_burst_id.wrapping_add(1);
        }
        self.last_edit_at = Some(now);
        if break_burst {
            None
        } else {
            Some(self.edit_burst_id)
        }
    }

    fn handle_editor_command(&mut self, target: PaneTarget, cmd: EditorCommand) {
        let tab_idx = match target {
            PaneTarget::Primary => self.active_tab,
            PaneTarget::Split => match self.split_tab {
                Some(i) if i < self.tabs.len() => i,
                _ => return,
            },
        };
        if tab_idx >= self.tabs.len() {
            return;
        }

        if matches!(cmd, EditorCommand::Focus) {
            self.active_pane = target;
            self.context_menu = None;
            return;
        }
        if let EditorCommand::ZoomFont(delta) = cmd {
            let _ = self.update(Message::AdjustFontSize(delta));
            return;
        }
        if let EditorCommand::ContextMenu { x, y, byte_offset } = cmd {
            self.active_pane = target;
            // If right-click is outside existing selection, move cursor to clicked spot
            let tab = &mut self.tabs[tab_idx];
            let pane: &mut EditorPaneState = match target {
                PaneTarget::Primary => &mut tab.pane,
                PaneTarget::Split => &mut self.split_pane,
            };
            let inside_sel = pane
                .selection_range()
                .is_some_and(|(lo, hi)| byte_offset >= lo && byte_offset <= hi);
            if !inside_sel {
                pane.cursor_byte = byte_offset.clamp(tab.doc.content_start_byte(), tab.doc.total_bytes());
                pane.anchor_byte = None;
            }
            self.context_menu = Some(ContextMenuState {
                x,
                y,
                kind: ContextMenuKind::Editor,
            });
            return;
        }

        let font_size = self.config.font_size;
        let word_wrap = self.config.word_wrap;
        let indent_unit = self.indent_unit();
        let coalesce_for_typing = match &cmd {
            EditorCommand::InsertText(s) => {
                let is_single_non_ws =
                    s.chars().count() == 1 && !s.chars().next().unwrap_or(' ').is_whitespace();
                self.next_coalesce_key(!is_single_non_ws)
            }
            EditorCommand::Backspace {
                word: false,
                to_line_start: false,
            } => self.next_coalesce_key(false),
            EditorCommand::InsertNewline
            | EditorCommand::Paste(_)
            | EditorCommand::Cut
            | EditorCommand::Tab { .. }
            | EditorCommand::Backspace { .. }
            | EditorCommand::Delete { .. }
            | EditorCommand::DuplicateLine
            | EditorCommand::DeleteLine
            | EditorCommand::Undo
            | EditorCommand::Redo => self.next_coalesce_key(true),
            _ => None,
        };

        let mut toast: Option<String> = None;
        let mut wal_ops: Vec<EditOp> = Vec::new();
        let mut did_edit = false;
        let comment_prefix = comment_prefix_for_ext(self.tabs[tab_idx].syntax_extension());

        let tab = &mut self.tabs[tab_idx];
        let pane: &mut EditorPaneState = match target {
            PaneTarget::Primary => &mut tab.pane,
            PaneTarget::Split => &mut self.split_pane,
        };

        match cmd {
            EditorCommand::Focus => {}
            EditorCommand::ViewportMetrics {
                width,
                height,
                rows,
                max_line_width,
            } => {
                pane.viewport_width = width;
                pane.viewport_height = height;
                pane.viewport_rows = rows;
                pane.max_line_width = max_line_width;
            }
            EditorCommand::Scroll {
                delta_lines,
                delta_x_px,
            } => {
                let max_scroll =
                    max_scroll_lines(tab.doc.estimated_total_lines(), pane.viewport_rows);
                pane.scroll_y_lines = (pane.scroll_y_lines + delta_lines).clamp(0.0, max_scroll);
                if !word_wrap {
                    let max_sx = (pane.max_line_width + 80.0 - pane.viewport_width).max(0.0);
                    pane.scroll_x_px = (pane.scroll_x_px + delta_x_px).clamp(0.0, max_sx);
                } else {
                    pane.scroll_x_px = 0.0;
                }
            }
            EditorCommand::ScrollToLine(line) => {
                let max_scroll =
                    max_scroll_lines(tab.doc.estimated_total_lines(), pane.viewport_rows);
                pane.scroll_y_lines = line.clamp(0.0, max_scroll);
            }
            EditorCommand::ScrollToX(x) => {
                if !word_wrap {
                    let max_sx = (pane.max_line_width + 80.0 - pane.viewport_width).max(0.0);
                    pane.scroll_x_px = x.clamp(0.0, max_sx);
                }
            }
            EditorCommand::Click {
                byte_offset,
                extend_selection,
                kind,
            } => {
                let pos = byte_offset.clamp(tab.doc.content_start_byte(), tab.doc.total_bytes());
                pane.preferred_col = None;
                match kind {
                    ClickKind::Single => {
                        if extend_selection {
                            pane.anchor_byte.get_or_insert(pane.cursor_byte);
                        } else {
                            pane.anchor_byte = Some(pos);
                        }
                        pane.cursor_byte = pos;
                    }
                    ClickKind::Double => {
                        let (w0, w1) = tab.doc.word_boundaries_at(pos);
                        pane.anchor_byte = Some(w0);
                        pane.cursor_byte = w1;
                    }
                    ClickKind::Triple => {
                        let (ls, _, lf) = tab.doc.line_bounds_at(pos);
                        pane.anchor_byte = Some(ls);
                        pane.cursor_byte = lf;
                    }
                }
            }
            EditorCommand::Drag { byte_offset } => {
                let pos = byte_offset.clamp(tab.doc.content_start_byte(), tab.doc.total_bytes());
                pane.anchor_byte.get_or_insert(pane.cursor_byte);
                pane.cursor_byte = pos;
                pane.preferred_col = None;
            }
            EditorCommand::GutterSelectLine {
                line_start,
                line_end_full,
            } => {
                pane.anchor_byte = Some(line_start);
                pane.cursor_byte = line_end_full;
                pane.preferred_col = None;
            }
            EditorCommand::SelectAll => {
                pane.anchor_byte = Some(tab.doc.content_start_byte());
                pane.cursor_byte = tab.doc.total_bytes();
                pane.preferred_col = None;
            }
            EditorCommand::Copied { truncated } => {
                toast = Some(if truncated {
                    "选区过大，已复制前 32 MiB 到剪贴板".into()
                } else {
                    "已复制到剪贴板".into()
                });
            }
            EditorCommand::Move { kind, select } => {
                let content_start = tab.doc.content_start_byte();
                let total = tab.doc.total_bytes();
                let old_cur = pane.cursor_byte;

                if !select
                    && let Some((lo, hi)) = pane.selection_range()
                    && matches!(kind, MoveKind::Left | MoveKind::Right)
                {
                    pane.cursor_byte = if kind == MoveKind::Left { lo } else { hi };
                    pane.anchor_byte = None;
                    pane.preferred_col = None;
                    pane.ensure_cursor_visible(&tab.doc, font_size, word_wrap);
                    return;
                }

                let new_cur = match kind {
                    MoveKind::Left => {
                        pane.preferred_col = None;
                        tab.doc.prev_char_boundary(old_cur)
                    }
                    MoveKind::Right => {
                        pane.preferred_col = None;
                        tab.doc.next_char_boundary(old_cur)
                    }
                    MoveKind::WordLeft => {
                        pane.preferred_col = None;
                        tab.doc.move_word_left(old_cur)
                    }
                    MoveKind::WordRight => {
                        pane.preferred_col = None;
                        tab.doc.move_word_right(old_cur)
                    }
                    MoveKind::Home => {
                        pane.preferred_col = None;
                        let (ls, _, _) = tab.doc.line_bounds_at(old_cur);
                        if let Ok(line) = tab.doc.read_line_at_byte(old_cur, 4096) {
                            let first_non_ws_char = line
                                .text
                                .chars()
                                .position(|c| !c.is_whitespace())
                                .unwrap_or(0);
                            let indent_byte = line.byte_offset_for_char(first_non_ws_char);
                            if old_cur == indent_byte { ls } else { indent_byte }
                        } else {
                            ls
                        }
                    }
                    MoveKind::End => {
                        pane.preferred_col = None;
                        let (_, end_content, _) = tab.doc.line_bounds_at(old_cur);
                        end_content
                    }
                    MoveKind::DocStart => {
                        pane.preferred_col = None;
                        content_start
                    }
                    MoveKind::DocEnd => {
                        pane.preferred_col = None;
                        total
                    }
                    MoveKind::Up | MoveKind::Down | MoveKind::PageUp | MoveKind::PageDown => {
                        let (cur_line, cur_col, _) = pane.cursor_line_col(&tab.doc);
                        let target_col = *pane.preferred_col.get_or_insert(cur_col);
                        let max_line = tab.doc.estimated_total_lines().saturating_sub(1);
                        let page = pane.viewport_rows.max(1) as u64;
                        let target_line = match kind {
                            MoveKind::Up => cur_line.saturating_sub(1),
                            MoveKind::Down => (cur_line + 1).min(max_line),
                            MoveKind::PageUp => {
                                pane.scroll_y_lines =
                                    (pane.scroll_y_lines - page as f64).max(0.0);
                                cur_line.saturating_sub(page)
                            }
                            MoveKind::PageDown => {
                                pane.scroll_y_lines =
                                    (pane.scroll_y_lines + page as f64).min(max_line as f64);
                                (cur_line + page).min(max_line)
                            }
                            _ => cur_line,
                        };
                        if let Ok(lines) = tab.doc.read_viewport_from_line(target_line, 1, 8192)
                            && let Some(line) = lines.first()
                        {
                            line.byte_offset_for_char(target_col)
                        } else {
                            old_cur
                        }
                    }
                };

                if select {
                    pane.anchor_byte.get_or_insert(old_cur);
                } else {
                    pane.anchor_byte = None;
                }
                pane.cursor_byte = new_cur.clamp(content_start, total);
                pane.ensure_cursor_visible(&tab.doc, font_size, word_wrap);
            }
            EditorCommand::InsertText(text) => {
                let (lo, hi) = pane
                    .selection_range()
                    .unwrap_or((pane.cursor_byte, pane.cursor_byte));
                match tab
                    .doc
                    .apply_text_edit(lo, hi, &text, pane.cursor_byte, coalesce_for_typing)
                {
                    Ok((new_cur, ops)) => {
                        pane.cursor_byte = new_cur;
                        pane.anchor_byte = None;
                        pane.preferred_col = None;
                        tab.dirty = tab.doc.is_dirty();
                        pane.ensure_cursor_visible(&tab.doc, font_size, word_wrap);
                        wal_ops = ops;
                        did_edit = true;
                    }
                    Err(e) => toast = Some(format!("编码限制: {e}")),
                }
            }
            EditorCommand::Paste(text) => {
                let (lo, hi) = pane
                    .selection_range()
                    .unwrap_or((pane.cursor_byte, pane.cursor_byte));
                match tab.doc.apply_text_edit(lo, hi, &text, pane.cursor_byte, None) {
                    Ok((new_cur, ops)) => {
                        pane.cursor_byte = new_cur;
                        pane.anchor_byte = None;
                        pane.preferred_col = None;
                        tab.dirty = tab.doc.is_dirty();
                        pane.ensure_cursor_visible(&tab.doc, font_size, word_wrap);
                        wal_ops = ops;
                        did_edit = true;
                    }
                    Err(e) => toast = Some(format!("粘贴编码限制: {e}")),
                }
            }
            EditorCommand::Cut => {
                if let Some((lo, hi)) = pane.selection_range() {
                    match tab.doc.apply_text_edit(lo, hi, "", pane.cursor_byte, None) {
                        Ok((new_cur, ops)) => {
                            pane.cursor_byte = new_cur;
                            pane.anchor_byte = None;
                            pane.preferred_col = None;
                            tab.dirty = tab.doc.is_dirty();
                            pane.ensure_cursor_visible(&tab.doc, font_size, word_wrap);
                            wal_ops = ops;
                            did_edit = true;
                        }
                        Err(e) => toast = Some(format!("剪切失败: {e}")),
                    }
                }
            }
            EditorCommand::InsertNewline => {
                let (lo, hi) = pane
                    .selection_range()
                    .unwrap_or((pane.cursor_byte, pane.cursor_byte));
                let leading_ws = if let Ok(line) = tab.doc.read_line_at_byte(lo, 4096) {
                    let col = line.char_index_for_byte(lo);
                    line.text
                        .chars()
                        .take(col)
                        .take_while(|c| *c == ' ' || *c == '\t')
                        .collect::<String>()
                } else {
                    String::new()
                };
                let insert_str = format!("\n{leading_ws}");
                match tab
                    .doc
                    .apply_text_edit(lo, hi, &insert_str, pane.cursor_byte, None)
                {
                    Ok((new_cur, ops)) => {
                        pane.cursor_byte = new_cur;
                        pane.anchor_byte = None;
                        pane.preferred_col = None;
                        tab.dirty = tab.doc.is_dirty();
                        pane.ensure_cursor_visible(&tab.doc, font_size, word_wrap);
                        wal_ops = ops;
                        did_edit = true;
                    }
                    Err(e) => toast = Some(format!("换行失败: {e}")),
                }
            }
            EditorCommand::Tab { shift } => {
                let sel = pane.selection_range();
                if let Some((lo, hi)) = sel {
                    let (_, end_c, _) = tab.doc.line_bounds_at(lo);
                    if shift || hi > end_c {
                        match tab
                            .doc
                            .indent_range(lo, hi, pane.cursor_byte, &indent_unit, shift)
                        {
                            Ok((new_cur, new_anchor, ops)) => {
                                pane.cursor_byte = new_cur;
                                pane.anchor_byte = new_anchor;
                                pane.preferred_col = None;
                                tab.dirty = tab.doc.is_dirty();
                                pane.ensure_cursor_visible(&tab.doc, font_size, word_wrap);
                                wal_ops = ops;
                                did_edit = true;
                            }
                            Err(e) => toast = Some(format!("缩进失败: {e}")),
                        }
                    } else if let Ok((new_cur, ops)) = tab.doc.apply_text_edit(
                        lo,
                        hi,
                        &indent_unit,
                        pane.cursor_byte,
                        None,
                    ) {
                        pane.cursor_byte = new_cur;
                        pane.anchor_byte = None;
                        pane.preferred_col = None;
                        tab.dirty = tab.doc.is_dirty();
                        pane.ensure_cursor_visible(&tab.doc, font_size, word_wrap);
                        wal_ops = ops;
                        did_edit = true;
                    }
                } else if shift {
                    match tab.doc.indent_range(
                        pane.cursor_byte,
                        pane.cursor_byte,
                        pane.cursor_byte,
                        &indent_unit,
                        true,
                    ) {
                        Ok((new_cur, _, ops)) => {
                            pane.cursor_byte = new_cur;
                            pane.preferred_col = None;
                            tab.dirty = tab.doc.is_dirty();
                            pane.ensure_cursor_visible(&tab.doc, font_size, word_wrap);
                            wal_ops = ops;
                            did_edit = true;
                        }
                        Err(e) => toast = Some(format!("反缩进失败: {e}")),
                    }
                } else if let Ok((new_cur, ops)) = tab.doc.apply_text_edit(
                    pane.cursor_byte,
                    pane.cursor_byte,
                    &indent_unit,
                    pane.cursor_byte,
                    None,
                ) {
                    pane.cursor_byte = new_cur;
                    pane.preferred_col = None;
                    tab.dirty = tab.doc.is_dirty();
                    pane.ensure_cursor_visible(&tab.doc, font_size, word_wrap);
                    wal_ops = ops;
                    did_edit = true;
                }
            }
            EditorCommand::Backspace {
                word,
                to_line_start,
            } => {
                let (lo, hi) = if let Some((s, e)) = pane.selection_range() {
                    (s, e)
                } else if to_line_start {
                    let (ls, _, _) = tab.doc.line_bounds_at(pane.cursor_byte);
                    let start = if ls == pane.cursor_byte {
                        tab.doc.prev_char_boundary(pane.cursor_byte)
                    } else {
                        ls
                    };
                    (start, pane.cursor_byte)
                } else if word {
                    (tab.doc.move_word_left(pane.cursor_byte), pane.cursor_byte)
                } else {
                    (
                        tab.doc.prev_char_boundary(pane.cursor_byte),
                        pane.cursor_byte,
                    )
                };
                if hi > lo
                    && let Ok((new_cur, ops)) =
                        tab.doc
                            .apply_text_edit(lo, hi, "", pane.cursor_byte, coalesce_for_typing)
                {
                    pane.cursor_byte = new_cur;
                    pane.anchor_byte = None;
                    pane.preferred_col = None;
                    tab.dirty = tab.doc.is_dirty();
                    pane.ensure_cursor_visible(&tab.doc, font_size, word_wrap);
                    wal_ops = ops;
                    did_edit = true;
                }
            }
            EditorCommand::Delete { word } => {
                let (lo, hi) = if let Some((s, e)) = pane.selection_range() {
                    (s, e)
                } else if word {
                    (pane.cursor_byte, tab.doc.move_word_right(pane.cursor_byte))
                } else {
                    (
                        pane.cursor_byte,
                        tab.doc.next_char_boundary(pane.cursor_byte),
                    )
                };
                if hi > lo
                    && let Ok((new_cur, ops)) =
                        tab.doc.apply_text_edit(lo, hi, "", pane.cursor_byte, None)
                {
                    pane.cursor_byte = new_cur;
                    pane.anchor_byte = None;
                    pane.preferred_col = None;
                    tab.dirty = tab.doc.is_dirty();
                    pane.ensure_cursor_visible(&tab.doc, font_size, word_wrap);
                    wal_ops = ops;
                    did_edit = true;
                }
            }
            EditorCommand::Undo => {
                if let Ok(Some((restored_cur, inv_ops))) = tab.doc.undo_with_cursor() {
                    pane.cursor_byte = restored_cur;
                    pane.anchor_byte = None;
                    pane.preferred_col = None;
                    tab.dirty = tab.doc.is_dirty();
                    pane.ensure_cursor_visible(&tab.doc, font_size, word_wrap);
                    wal_ops = inv_ops;
                    toast = Some(format!(
                        "已撤销（剩余 {} 步）",
                        tab.doc.buffer().undo_depth()
                    ));
                    did_edit = true;
                }
            }
            EditorCommand::Redo => {
                if let Ok(Some((restored_cur, fwd_ops))) = tab.doc.redo_with_cursor() {
                    pane.cursor_byte = restored_cur;
                    pane.anchor_byte = None;
                    pane.preferred_col = None;
                    tab.dirty = tab.doc.is_dirty();
                    pane.ensure_cursor_visible(&tab.doc, font_size, word_wrap);
                    wal_ops = fwd_ops;
                    toast = Some(format!(
                        "已重做（剩余 {} 步）",
                        tab.doc.buffer().redo_depth()
                    ));
                    did_edit = true;
                }
            }
            EditorCommand::DuplicateLine => {
                if let Some((lo, hi)) = pane.selection_range() {
                    if let Ok((sel_text, false)) =
                        tab.doc.read_selection_capped(lo, hi, 4 * 1024 * 1024)
                        && let Ok((new_cur, ops)) =
                            tab.doc.apply_text_edit(hi, hi, &sel_text, pane.cursor_byte, None)
                    {
                        pane.anchor_byte = Some(hi);
                        pane.cursor_byte = new_cur;
                        tab.dirty = tab.doc.is_dirty();
                        pane.ensure_cursor_visible(&tab.doc, font_size, word_wrap);
                        wal_ops = ops;
                        did_edit = true;
                    }
                } else if let Ok(line) = tab.doc.read_line_at_byte(pane.cursor_byte, 65536) {
                    let insert = format!("\n{}", line.text);
                    if let Ok((new_cur, ops)) = tab.doc.apply_text_edit(
                        line.byte_end_content,
                        line.byte_end_content,
                        &insert,
                        pane.cursor_byte,
                        None,
                    ) {
                        pane.cursor_byte = new_cur;
                        pane.anchor_byte = None;
                        tab.dirty = tab.doc.is_dirty();
                        pane.ensure_cursor_visible(&tab.doc, font_size, word_wrap);
                        wal_ops = ops;
                        did_edit = true;
                    }
                }
            }
            EditorCommand::DeleteLine => {
                let (ls, _, lf) = tab.doc.line_bounds_at(pane.cursor_byte);
                let (del_lo, del_hi) = if lf > ls {
                    (ls, lf)
                } else if ls > tab.doc.content_start_byte() {
                    (tab.doc.prev_char_boundary(ls), lf)
                } else {
                    (ls, lf)
                };
                if del_hi > del_lo
                    && let Ok((new_cur, ops)) =
                        tab.doc.apply_text_edit(del_lo, del_hi, "", pane.cursor_byte, None)
                {
                    pane.cursor_byte = new_cur;
                    pane.anchor_byte = None;
                    pane.preferred_col = None;
                    tab.dirty = tab.doc.is_dirty();
                    pane.ensure_cursor_visible(&tab.doc, font_size, word_wrap);
                    wal_ops = ops;
                    did_edit = true;
                }
            }
            EditorCommand::ToggleComment => {
                let (lo, hi) = pane
                    .selection_range()
                    .unwrap_or((pane.cursor_byte, pane.cursor_byte));
                if let Ok((new_cur, new_anchor, ops)) =
                    tab.doc
                        .toggle_line_comment(lo, hi, pane.cursor_byte, comment_prefix)
                    && !ops.is_empty()
                {
                    pane.cursor_byte = new_cur;
                    pane.anchor_byte = new_anchor;
                    pane.preferred_col = None;
                    tab.dirty = tab.doc.is_dirty();
                    pane.ensure_cursor_visible(&tab.doc, font_size, word_wrap);
                    wal_ops = ops;
                    did_edit = true;
                }
            }
            EditorCommand::MoveLines { up } => {
                let (lo, hi) = pane
                    .selection_range()
                    .unwrap_or((pane.cursor_byte, pane.cursor_byte));
                if let Ok((new_cur, new_anchor, ops)) =
                    tab.doc.move_lines_vertical(lo, hi, pane.cursor_byte, up)
                    && !ops.is_empty()
                {
                    pane.cursor_byte = new_cur;
                    pane.anchor_byte = new_anchor;
                    pane.preferred_col = None;
                    tab.dirty = tab.doc.is_dirty();
                    pane.ensure_cursor_visible(&tab.doc, font_size, word_wrap);
                    wal_ops = ops;
                    did_edit = true;
                }
            }
            EditorCommand::ZoomFont(_) | EditorCommand::ContextMenu { .. } => {}
        }

        // Persist incremental WAL frames immediately (O(edit_size), microseconds, never full-file copy!)
        if did_edit {
            let paths = self.paths.clone();
            let tab = &mut self.tabs[tab_idx];
            if !tab.dirty {
                tab.clear_wal(&paths);
            } else {
                tab.record_wal_ops(&paths, &wal_ops);
            }
        }

        if did_edit && self.split_tab == Some(self.active_tab) {
            match target {
                PaneTarget::Primary => self.split_pane.clamp_to_doc(&self.tabs[tab_idx].doc),
                PaneTarget::Split => {
                    let tab = &mut self.tabs[tab_idx];
                    tab.pane.clamp_to_doc(&tab.doc);
                }
            }
        }

        if let Some(msg) = toast {
            self.status_toast = msg;
        }
        if did_edit {
            if self.show_markdown_preview || self.sidebar_mode == SidebarMode::Outline {
                self.refresh_markdown_views();
            }
            if self.show_find_bar
                && !self.find_query.is_empty()
                && self.tabs[tab_idx].doc.total_bytes() <= ASYNC_SEARCH_THRESHOLD
            {
                let _ = self.start_find_in_active(false);
            }
        }
    }

    fn cancel_in_flight_diff(&mut self) {
        self.diff_cancel.store(true, Ordering::Relaxed);
        self.diff_cancel = Arc::new(AtomicBool::new(false));
    }

    fn close_diff_view(&mut self) {
        self.cancel_in_flight_diff();
        self.diff_view = None;
    }

    fn open_diff_active_with_disk(&mut self) -> Task<Message> {
        let Some(tab) = self.active_tab() else {
            return Task::none();
        };
        let Some(path) = tab.doc.path().map(|p| p.to_path_buf()) else {
            self.status_toast = "未命名草稿尚未保存到磁盘，无法与磁盘对比".into();
            return Task::none();
        };

        let disk_len = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let needs_large_diff = tab.is_large_file() || disk_len > FULL_TEXT_TOOL_LIMIT as u64;

        if needs_large_diff {
            let snapshot = tab.doc.snapshot();
            let external_hint = tab.external_change_pending;
            let tab_id = tab.id.clone();
            let title = format!("大文件差异对比：{}（磁盘文件 vs 当前编辑）", tab.title);
            let left_label = "磁盘文件".to_string();
            let right_label = "当前编辑".to_string();

            self.cancel_in_flight_diff();
            self.diff_job_id = self.diff_job_id.wrapping_add(1);
            let job_id = self.diff_job_id;
            let cancel = self.diff_cancel.clone();

            self.diff_view = Some(DiffViewState {
                title: title.clone(),
                left_label: left_label.clone(),
                right_label: right_label.clone(),
                payload: DiffPayload::Loading {
                    detail: "正在后台比对磁盘文件与当前编辑内容…".into(),
                },
                context_only: true,
                raw_left: None,
                raw_right: None,
                jump_side: DiffJumpSide::RightInTarget,
                target_tab_id: Some(tab_id.clone()),
                elapsed_ms: None,
            });

            return jobs::diff_disk_with_snapshot_async(
                path,
                snapshot,
                external_hint,
                cancel,
                move |elapsed_ms, result| Message::LargeDiffCompleted {
                    job_id,
                    target_tab_id: Some(tab_id),
                    secondary_tab_id: None,
                    title,
                    left_label,
                    right_label,
                    jump_side: DiffJumpSide::RightInTarget,
                    elapsed_ms,
                    result,
                },
            );
        }

        let mem_text = tab
            .doc
            .read_all_for_display(FULL_TEXT_TOOL_LIMIT)
            .ok()
            .flatten()
            .unwrap_or_default();
        let tab_id = tab.id.clone();
        let tab_title = tab.title.clone();

        self.cancel_in_flight_diff();
        let Ok(disk_doc) = Document::open(&path) else {
            self.status_toast = "读取磁盘版本失败".into();
            return Task::none();
        };
        let disk_text = disk_doc
            .read_all_for_display(FULL_TEXT_TOOL_LIMIT)
            .ok()
            .flatten()
            .unwrap_or_default();
        let report = diff_lines(&disk_text, &mem_text, true, 3);
        self.diff_view = Some(DiffViewState {
            title: format!("差异对比：{}（磁盘版 vs 当前编辑）", tab_title),
            left_label: "磁盘文件".into(),
            right_label: "当前编辑".into(),
            payload: DiffPayload::Text(report),
            context_only: true,
            raw_left: Some(disk_text),
            raw_right: Some(mem_text),
            jump_side: DiffJumpSide::None,
            target_tab_id: Some(tab_id),
            elapsed_ms: None,
        });
        Task::none()
    }

    fn open_diff_active_with_split(&mut self) -> Task<Message> {
        let Some(split_idx) = self.split_tab else {
            self.status_toast = "请先开启左右分屏（Cmd/Ctrl+\\）再对比两个标签".into();
            return Task::none();
        };
        let (Some(left_tab), Some(right_tab)) =
            (self.tabs.get(self.active_tab), self.tabs.get(split_idx))
        else {
            return Task::none();
        };

        if left_tab.is_large_file() || right_tab.is_large_file() {
            let left_snap = left_tab.doc.snapshot();
            let right_snap = right_tab.doc.snapshot();
            let left_id = left_tab.id.clone();
            let right_id = right_tab.id.clone();
            let title = format!("大文件标签对比：{} vs {}", left_tab.title, right_tab.title);
            let left_label = left_tab.title.clone();
            let right_label = right_tab.title.clone();

            self.cancel_in_flight_diff();
            self.diff_job_id = self.diff_job_id.wrapping_add(1);
            let job_id = self.diff_job_id;
            let cancel = self.diff_cancel.clone();

            self.diff_view = Some(DiffViewState {
                title: title.clone(),
                left_label: left_label.clone(),
                right_label: right_label.clone(),
                payload: DiffPayload::Loading {
                    detail: "正在后台流式比对两个标签页的当前编辑内容…".into(),
                },
                context_only: true,
                raw_left: None,
                raw_right: None,
                jump_side: DiffJumpSide::LeftInTarget,
                target_tab_id: Some(left_id.clone()),
                elapsed_ms: None,
            });

            return jobs::diff_large_snapshots_async(
                left_snap,
                right_snap,
                cancel,
                move |elapsed_ms, result| Message::LargeDiffCompleted {
                    job_id,
                    target_tab_id: Some(left_id),
                    secondary_tab_id: Some(right_id),
                    title,
                    left_label,
                    right_label,
                    jump_side: DiffJumpSide::LeftInTarget,
                    elapsed_ms,
                    result,
                },
            );
        }

        let left_text = left_tab
            .doc
            .read_all_for_display(FULL_TEXT_TOOL_LIMIT)
            .ok()
            .flatten()
            .unwrap_or_default();
        let right_text = right_tab
            .doc
            .read_all_for_display(FULL_TEXT_TOOL_LIMIT)
            .ok()
            .flatten()
            .unwrap_or_default();
        let left_id = left_tab.id.clone();
        let left_title = left_tab.title.clone();
        let right_title = right_tab.title.clone();

        self.cancel_in_flight_diff();
        let report = diff_lines(&left_text, &right_text, true, 3);
        self.diff_view = Some(DiffViewState {
            title: format!("标签对比：{} vs {}", left_title, right_title),
            left_label: left_title,
            right_label: right_title,
            payload: DiffPayload::Text(report),
            context_only: true,
            raw_left: Some(left_text),
            raw_right: Some(right_text),
            jump_side: DiffJumpSide::None,
            target_tab_id: Some(left_id),
            elapsed_ms: None,
        });
        Task::none()
    }

    fn probe_external_changes_bg(&mut self) -> Task<Message> {
        if self.watch_in_flight {
            return Task::none();
        }
        let targets: Vec<_> = self
            .tabs
            .iter()
            .filter_map(|t| {
                let path = t.doc.path()?.to_path_buf();
                let fp = t.doc.buffer().original_source()?.fingerprint().clone();
                Some((t.id.clone(), path, fp))
            })
            .collect();
        if targets.is_empty() {
            return Task::none();
        }
        self.watch_in_flight = true;
        jobs::probe_external_changes_async(targets, Message::ExternalChangesDetected)
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::NewTab => {
                self.show_tab_switcher = false;
                self.create_untitled_tab();
                self.persist_session();
                return operation::focus(primary_editor_id());
            }
            Message::SelectTab(idx) => {
                self.context_menu = None;
                if idx < self.tabs.len() {
                    self.active_tab = idx;
                    self.active_pane = PaneTarget::Primary;
                    self.find_matches.clear();
                    self.find_current_idx = None;
                    self.refresh_checkpoints();
                    self.refresh_markdown_views();
                    self.persist_session();
                    return operation::focus(primary_editor_id());
                }
            }
            Message::CycleTab(delta) => {
                let n = self.tabs.len();
                if n > 1 {
                    let next = (self.active_tab as i32 + delta).rem_euclid(n as i32) as usize;
                    return self.update(Message::SelectTab(next));
                }
            }
            Message::ReopenClosedTab => {
                if let Some(path) = self.closed_tabs_history.pop() {
                    if path.exists() {
                        return self.open_path(path);
                    } else {
                        self.status_toast = "原文件已不存在，无法恢复".into();
                    }
                } else {
                    self.status_toast = "没有可恢复的最近关闭标签".into();
                }
            }
            Message::RequestCloseActiveTab => {
                return self.update(Message::RequestCloseTab(self.active_tab));
            }
            Message::RequestCloseTab(idx) => {
                self.context_menu = None;
                if let Some(tab) = self.tabs.get(idx) {
                    if tab.dirty {
                        self.pending_modal = Some(PendingModal::CloseDirtyTab(idx));
                    } else {
                        self.close_tab_immediately(idx);
                    }
                }
            }
            Message::CloseOtherTabs(keep_idx) => {
                self.context_menu = None;
                if keep_idx < self.tabs.len() {
                    let keep_id = self.tabs[keep_idx].id.clone();
                    let to_close: Vec<usize> = self
                        .tabs
                        .iter()
                        .enumerate()
                        .filter(|(_, t)| t.id != keep_id && !t.dirty)
                        .map(|(i, _)| i)
                        .collect();
                    for idx in to_close.into_iter().rev() {
                        self.close_tab_immediately(idx);
                    }
                    if let Some(pos) = self.tabs.iter().position(|t| t.id == keep_id) {
                        self.active_tab = pos;
                    }
                    self.status_toast = "已关闭其他已保存标签（未保存标签已保留）".into();
                }
            }
            Message::CloseSavedTabs => {
                self.context_menu = None;
                let to_close: Vec<usize> = self
                    .tabs
                    .iter()
                    .enumerate()
                    .filter(|(_, t)| !t.dirty)
                    .map(|(i, _)| i)
                    .collect();
                for idx in to_close.into_iter().rev() {
                    self.close_tab_immediately(idx);
                }
                self.status_toast = "已关闭所有已保存标签".into();
            }
            Message::CopyTabPath(idx) => {
                self.context_menu = None;
                if let Some(path) = self.tabs.get(idx).and_then(|t| t.doc.path()) {
                    let s = path.display().to_string();
                    self.status_toast = "已复制文件完整路径 ✓".into();
                    return iced::clipboard::write(s);
                } else {
                    self.status_toast = "草稿尚未保存到磁盘".into();
                }
            }
            Message::OpenTabInSplit(idx) => {
                self.context_menu = None;
                self.show_tab_switcher = false;
                if idx < self.tabs.len() {
                    self.show_markdown_preview = false;
                    self.split_tab = Some(idx);
                    self.split_pane = self.tabs[idx].pane.clone();
                }
            }
            Message::OpenTabContextMenu(idx) => {
                if idx < self.tabs.len() {
                    self.show_tab_switcher = false;
                    // Position neatly right beneath the tab bar near the clicked tab
                    let approx_x = 88.0 + (idx as f32 * 150.0).min(780.0);
                    self.context_menu = Some(ContextMenuState {
                        x: approx_x,
                        y: 44.0,
                        kind: ContextMenuKind::Tab { idx },
                    });
                }
            }
            Message::ToggleTabSwitcher => {
                self.context_menu = None;
                self.show_tab_switcher = !self.show_tab_switcher;
            }
            Message::SelectTabFromSwitcher(idx) => {
                self.show_tab_switcher = false;
                return self.update(Message::SelectTab(idx));
            }
            Message::TabDragStart(idx) => {
                if idx < self.tabs.len() {
                    self.dragging_tab = Some(idx);
                    self.drag_over_tab = Some(idx);
                    return self.update(Message::SelectTab(idx));
                }
            }
            Message::TabDragHover(idx) => {
                if self.dragging_tab.is_some() && idx < self.tabs.len() {
                    self.drag_over_tab = Some(idx);
                }
            }
            Message::TabDragEnd => {
                if let (Some(from), Some(to)) = (self.dragging_tab.take(), self.drag_over_tab.take())
                    && from != to
                {
                    self.move_tab(from, to);
                }
            }
            Message::TabHoverChanged(idx) => {
                self.hovered_tab = idx;
            }
            Message::MoveTab(from, to) => {
                self.context_menu = None;
                self.move_tab(from, to);
            }
            Message::TabBarWheelScroll(delta_x) => {
                return operation::scroll_by(
                    tab_bar_scroll_id(),
                    scrollable::AbsoluteOffset {
                        x: delta_x,
                        y: 0.0,
                    },
                );
            }
            Message::ConfirmCloseSave => {
                if let Some(PendingModal::CloseDirtyTab(idx)) = self.pending_modal.take() {
                    return self.begin_save_tab(idx, false, true);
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
                return jobs::pick_file_async(Message::FilePicked);
            }
            Message::FilePicked(Some(path)) => {
                return self.open_path(path);
            }
            Message::FilePicked(None) => {}
            Message::OpenFolderDialog => {
                return jobs::pick_folder_async(|dir| {
                    Message::FolderPicked(FolderPickPurpose::OpenWorkspace, dir)
                });
            }
            Message::FolderPicked(purpose, Some(dir)) => match purpose {
                FolderPickPurpose::OpenWorkspace => {
                    return self.open_folder_async(dir);
                }
                FolderPickPurpose::OpenFolderSearch => {
                    self.show_sidebar = true;
                    self.sidebar_mode = SidebarMode::FolderSearch;
                    return self.open_folder_async(dir);
                }
                FolderPickPurpose::CustomDataDir => {
                    match DataPaths::save_custom_data_dir(Some(&dir)) {
                        Ok(_) => {
                            self.paths = DataPaths {
                                root: dir.clone(),
                                is_portable: false,
                            };
                            let _ = self.paths.ensure_dirs();
                            self.persist_session();
                            self.status_toast =
                                format!("数据目录已切换至 {} ✓", dir.display());
                        }
                        Err(e) => self.status_toast = format!("设置数据目录失败: {e}"),
                    }
                }
            },
            Message::FolderPicked(_, None) => {}
            Message::WorkspaceTreeLoaded(root, res) => match res {
                Ok(tree) => {
                    let count = tree.len();
                    if self.workspace_root.as_ref() != Some(&root) {
                        self.collapsed_dirs.clear();
                    }
                    self.workspace_tree = tree;
                    self.workspace_root = Some(root);
                    self.show_sidebar = true;
                    if self.sidebar_mode != SidebarMode::FolderSearch {
                        self.sidebar_mode = SidebarMode::Files;
                    }
                    self.status_toast = format!("已打开工作区 ({count} 项)");
                }
                Err(e) => self.status_toast = format!("打开文件夹失败: {e}"),
            },
            Message::OpenPath(path) => {
                return self.open_path(path);
            }
            Message::FileHovered(path) => {
                self.hovered_file = Some(path);
            }
            Message::FilesHoveredLeft => {
                self.hovered_file = None;
            }
            Message::SaveActive => {
                let idx = self.focused_tab_index();
                return self.begin_save_tab(idx, false, false);
            }
            Message::SaveAsActive => {
                let idx = self.focused_tab_index();
                return self.begin_save_tab(idx, true, false);
            }
            Message::SaveTargetPicked {
                tab_id,
                path: Some(target),
                close_after_save,
            } => {
                if let Some(idx) = self.tabs.iter().position(|t| t.id == tab_id) {
                    return self.launch_async_save(idx, target, close_after_save);
                }
            }
            Message::SaveTargetPicked { path: None, .. } => {}
            Message::AsyncSaveTempReady {
                tab_id,
                target,
                expected_rev,
                close_after_save,
                result,
            } => {
                self.is_saving = false;
                let Some(idx) = self.tabs.iter().position(|t| t.id == tab_id) else {
                    if let Ok((tmp, _)) = result {
                        let _ = std::fs::remove_file(tmp);
                    }
                    return Task::none();
                };
                match result {
                    Ok((tmp_path, bytes)) => {
                        if self.tabs[idx].doc.revision() != expected_rev {
                            let _ = std::fs::remove_file(&tmp_path);
                            self.status_toast = "保存期间内容有新改动，正在重新保存最新内容…".into();
                            return self.launch_async_save(idx, target, close_after_save);
                        }
                        match self.tabs[idx].doc.commit_async_save(&tmp_path, target.clone()) {
                            Ok(()) => {
                                let title = target
                                    .file_name()
                                    .and_then(|s| s.to_str())
                                    .unwrap_or("已保存")
                                    .to_string();
                                let paths = self.paths.clone();
                                {
                                    let tab = &mut self.tabs[idx];
                                    tab.title = title;
                                    tab.dirty = false;
                                    tab.external_change_pending = false;
                                    tab.pane.clamp_to_doc(&tab.doc);
                                    tab.clear_wal(&paths);
                                }
                                self.status_toast = format!("已安全保存 ({bytes} B) ✓");
                                self.record_recent_file(target);
                                if close_after_save {
                                    self.close_tab_immediately(idx);
                                    return Task::none();
                                }
                                self.refresh_checkpoints();
                                self.persist_session();
                                return self.schedule_line_index_for_tab(idx);
                            }
                            Err(e) => {
                                self.status_toast = format!("原子替换保存失败: {e}");
                            }
                        }
                    }
                    Err(e) => {
                        self.status_toast = format!("保存失败: {e}");
                    }
                }
            }
            Message::LineIndexReady(tab_id, res) => {
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                    tab.indexing = false;
                    if let Ok(index) = res {
                        let total_lines = index.total_lines();
                        if tab.doc.install_full_line_index(index).is_ok() {
                            tab.pane.clamp_to_doc(&tab.doc);
                            self.status_toast = format!("精确行索引就绪（共 {total_lines} 行）✓");
                        }
                    }
                }
            }
            Message::EditorCmd(target, cmd) => {
                self.handle_editor_command(target, cmd);
            }
            Message::UndoActive => {
                self.context_menu = None;
                let target = self.active_pane;
                self.handle_editor_command(target, EditorCommand::Undo);
            }
            Message::RedoActive => {
                self.context_menu = None;
                let target = self.active_pane;
                self.handle_editor_command(target, EditorCommand::Redo);
            }
            Message::ToggleCommentActive => {
                self.context_menu = None;
                let target = self.active_pane;
                self.handle_editor_command(target, EditorCommand::ToggleComment);
            }
            Message::MoveLinesActive(up) => {
                self.context_menu = None;
                let target = self.active_pane;
                self.handle_editor_command(target, EditorCommand::MoveLines { up });
            }
            Message::ContextCopy => {
                self.context_menu = None;
                let idx = self.focused_tab_index();
                if let Some(tab) = self.tabs.get(idx) {
                    let pane = match self.active_pane {
                        PaneTarget::Primary => &tab.pane,
                        PaneTarget::Split => &self.split_pane,
                    };
                    if let Some((lo, hi)) = pane.selection_range()
                        && let Ok((copied, truncated)) =
                            tab.doc.read_selection_capped(lo, hi, 32 * 1024 * 1024)
                    {
                        self.status_toast = if truncated {
                            "选区过大，已复制前 32 MiB".into()
                        } else {
                            "已复制到剪贴板".into()
                        };
                        return iced::clipboard::write(copied);
                    }
                }
            }
            Message::ContextCut => {
                self.context_menu = None;
                let idx = self.focused_tab_index();
                let target = self.active_pane;
                let copied_opt = self.tabs.get(idx).and_then(|tab| {
                    let pane = match target {
                        PaneTarget::Primary => &tab.pane,
                        PaneTarget::Split => &self.split_pane,
                    };
                    let (lo, hi) = pane.selection_range()?;
                    tab.doc
                        .read_selection_capped(lo, hi, 32 * 1024 * 1024)
                        .ok()
                        .map(|(s, _)| s)
                });
                if let Some(copied) = copied_opt {
                    self.handle_editor_command(target, EditorCommand::Cut);
                    return iced::clipboard::write(copied);
                }
            }
            Message::ContextPasteRequest => {
                self.context_menu = None;
                return iced::clipboard::read().map(Message::ContextPasteApply);
            }
            Message::ContextPasteApply(Some(text)) => {
                let target = self.active_pane;
                self.handle_editor_command(target, EditorCommand::Paste(text));
            }
            Message::ContextPasteApply(None) => {}
            Message::ContextFindSelection => {
                self.context_menu = None;
                return self.update(Message::OpenFindBar(false));
            }
            Message::CloseContextMenu => {
                self.context_menu = None;
            }
            Message::OpenGotoLine => {
                self.show_goto_line = true;
                self.show_command_palette = false;
                self.show_quick_open = false;
                self.show_settings = false;
                self.show_shortcuts = false;
                self.goto_line_input.clear();
                return operation::focus(goto_line_input_id());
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
                let tab_idx = self.focused_tab_index();
                if let Some(tab) = self.tabs.get_mut(tab_idx) {
                    match tab.jump_to_line(line_no) {
                        Ok(()) => {
                            if self.active_pane == PaneTarget::Split {
                                self.split_pane.cursor_byte = tab.pane.cursor_byte;
                                self.split_pane.anchor_byte = None;
                                self.split_pane
                                    .center_on_line(&tab.doc, line_no.saturating_sub(1));
                            }
                            self.status_toast = format!("已定位到第 {line_no} 行");
                        }
                        Err(e) => self.status_toast = format!("跳转失败: {e}"),
                    }
                }
                return operation::focus(primary_editor_id());
            }
            Message::OpenFindBar(with_replace) => {
                self.show_find_bar = true;
                self.show_replace_row = with_replace;
                // Selection-aware Find: pre-fill single-line selection (1..=160 chars) automatically!
                let tab_idx = self.focused_tab_index();
                let prefill = self.tabs.get(tab_idx).and_then(|tab| {
                    let pane = match self.active_pane {
                        PaneTarget::Primary => &tab.pane,
                        PaneTarget::Split => &self.split_pane,
                    };
                    let (lo, hi) = pane.selection_range()?;
                    if hi <= lo || hi - lo > 512 {
                        return None;
                    }
                    let (s, _) = tab.doc.read_selection_capped(lo, hi, 512).ok()?;
                    if !s.contains('\n') && !s.is_empty() && s.chars().count() <= 160 {
                        Some(s)
                    } else {
                        None
                    }
                });
                let mut tasks = vec![operation::focus(find_input_id())];
                if let Some(sel_query) = prefill {
                    self.find_query = sel_query;
                    tasks.push(self.start_find_in_active(false));
                }
                return Task::batch(tasks);
            }
            Message::CloseFindBar => {
                self.search_cancel.store(true, Ordering::Relaxed);
                self.is_searching = false;
                self.show_find_bar = false;
                self.find_matches.clear();
                self.find_current_idx = None;
                return operation::focus(primary_editor_id());
            }
            Message::FindQueryChanged(q) => {
                self.find_query = q;
                let can_live = self
                    .tabs
                    .get(self.focused_tab_index())
                    .is_some_and(|t| t.doc.total_bytes() <= ASYNC_SEARCH_THRESHOLD);
                if can_live {
                    return self.start_find_in_active(false);
                } else if self.find_query.is_empty() {
                    self.search_cancel.store(true, Ordering::Relaxed);
                    self.is_searching = false;
                    self.find_matches.clear();
                    self.find_current_idx = None;
                }
            }
            Message::ReplaceTextChanged(r) => {
                self.replace_text = r;
            }
            Message::ToggleFindCase => {
                self.find_case_sensitive = !self.find_case_sensitive;
                if !self.find_query.is_empty() {
                    return self.start_find_in_active(false);
                }
            }
            Message::ToggleFindRegex => {
                self.find_use_regex = !self.find_use_regex;
                if !self.find_query.is_empty() {
                    return self.start_find_in_active(false);
                }
            }
            Message::ToggleFindWholeWord => {
                self.find_whole_word = !self.find_whole_word;
                if !self.find_query.is_empty() {
                    return self.start_find_in_active(false);
                }
            }
            Message::FindSubmit => {
                let cur_sig = self
                    .tabs
                    .get(self.focused_tab_index())
                    .map(|t| (t.id.clone(), t.doc.revision()))
                    .unwrap_or_default();
                if !self.find_matches.is_empty()
                    && self.last_find_query == self.find_query
                    && self.last_find_tab_rev == cur_sig
                {
                    return self.update(Message::FindNextMatch);
                }
                return self.start_find_in_active(true);
            }
            Message::FindCompleted {
                job_id,
                jump_to_first,
                elapsed_ms,
                result,
            } => {
                if job_id == self.search_job_id {
                    self.apply_find_report(jump_to_first, elapsed_ms, result);
                }
            }
            Message::FindNextMatch => {
                if self.find_matches.is_empty() {
                    return self.start_find_in_active(true);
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
                    return self.start_find_in_active(true);
                } else {
                    let len = self.find_matches.len();
                    let prev = self
                        .find_current_idx
                        .map(|i| if i == 0 { len - 1 } else { i - 1 })
                        .unwrap_or(0);
                    return self.update(Message::JumpToSearchMatch(prev));
                }
            }
            Message::ReplaceCurrentMatch => {
                return self.replace_current_match();
            }
            Message::RunReplaceAllInActive => {
                self.run_replace_all_in_active();
            }
            Message::DuplicateCurrentLine => {
                let target = self.active_pane;
                self.handle_editor_command(target, EditorCommand::DuplicateLine);
            }
            Message::DeleteCurrentLine => {
                let target = self.active_pane;
                self.handle_editor_command(target, EditorCommand::DeleteLine);
            }
            Message::JumpToSearchMatch(idx) => {
                if let Some(m) = self.find_matches.get(idx).cloned() {
                    self.find_current_idx = Some(idx);
                    let tab_idx = self.focused_tab_index();
                    let font_size = self.config.font_size;
                    let word_wrap = self.config.word_wrap;
                    if let Some(tab) = self.tabs.get_mut(tab_idx) {
                        tab.jump_to_byte_range(m.byte_offset, m.byte_len);
                        tab.pane.ensure_cursor_visible(&tab.doc, font_size, word_wrap);
                        if self.active_pane == PaneTarget::Split {
                            self.split_pane.anchor_byte = tab.pane.anchor_byte;
                            self.split_pane.cursor_byte = tab.pane.cursor_byte;
                            self.split_pane.scroll_y_lines = tab.pane.scroll_y_lines;
                            self.split_pane.scroll_x_px = tab.pane.scroll_x_px;
                        }
                    }
                    let snippet: String = if m.preview.chars().count() > 44 {
                        let s: String = m.preview.chars().take(44).collect();
                        format!("{s}…")
                    } else {
                        m.preview.clone()
                    };
                    self.status_toast = format!("定位到第 {} 行: {snippet}", m.line_number);
                }
            }
            Message::ToggleSidebar => {
                if self.workspace_root.is_none() && !self.show_sidebar {
                    return jobs::pick_folder_async(|dir| {
                        Message::FolderPicked(FolderPickPurpose::OpenWorkspace, dir)
                    });
                } else {
                    self.show_sidebar = !self.show_sidebar;
                }
            }
            Message::SwitchSidebarMode(mode) => {
                self.sidebar_mode = mode;
                self.show_sidebar = true;
                if mode == SidebarMode::FolderSearch {
                    return operation::focus(folder_search_input_id());
                }
            }
            Message::ToggleDirCollapsed(path) => {
                if !self.collapsed_dirs.remove(&path) {
                    self.collapsed_dirs.insert(path);
                }
            }
            Message::SidebarFilterChanged(q) => {
                self.sidebar_filter = q;
            }
            Message::RefreshWorkspace => {
                if let Some(root) = self.workspace_root.clone() {
                    return self.open_folder_async(root);
                }
            }
            Message::ResizeSidebar(width) => {
                self.config.sidebar_width = width.clamp(170.0, 520.0);
            }
            Message::SaveSidebarWidth => {
                let _ = self.config.save(&self.paths);
            }
            Message::OpenFolderSearch => {
                if self.workspace_root.is_none() {
                    return jobs::pick_folder_async(|dir| {
                        Message::FolderPicked(FolderPickPurpose::OpenFolderSearch, dir)
                    });
                }
                self.show_sidebar = true;
                self.sidebar_mode = SidebarMode::FolderSearch;
                return operation::focus(folder_search_input_id());
            }
            Message::FolderSearchQueryChanged(q) => {
                self.folder_search_query = q;
            }
            Message::RunFolderSearch => {
                let Some(root) = self.workspace_root.clone() else {
                    return Task::none();
                };
                if self.folder_search_query.is_empty() {
                    self.folder_search_hits.clear();
                    self.folder_search_summary.clear();
                    return Task::none();
                }
                self.folder_search_cancel.store(true, Ordering::Relaxed);
                self.folder_search_job_id = self.folder_search_job_id.wrapping_add(1);
                let job_id = self.folder_search_job_id;
                let cancel = Arc::new(AtomicBool::new(false));
                self.folder_search_cancel = cancel.clone();
                self.is_folder_searching = true;
                self.folder_search_summary = "后台搜索中…".into();

                let opts = SearchOptions {
                    query: self.folder_search_query.clone(),
                    case_sensitive: self.find_case_sensitive,
                    use_regex: self.find_use_regex,
                    whole_word: self.find_whole_word,
                    max_results: 500,
                };
                return jobs::search_directory_async(
                    root,
                    opts,
                    cancel,
                    move |elapsed_ms, result| Message::FolderSearchCompleted {
                        job_id,
                        elapsed_ms,
                        result,
                    },
                );
            }
            Message::FolderSearchCompleted {
                job_id,
                elapsed_ms,
                result,
            } => {
                if job_id != self.folder_search_job_id {
                    return Task::none();
                }
                self.is_folder_searching = false;
                match result {
                    Ok(report) => {
                        let suffix = if report.truncated { "+" } else { "" };
                        self.folder_search_summary = format!(
                            "扫描 {} 文件，命中 {}{} 处 ({:.0} ms)",
                            report.files_scanned,
                            report.hits.len(),
                            suffix,
                            elapsed_ms
                        );
                        self.folder_search_hits = report.hits;
                    }
                    Err(e) => {
                        self.folder_search_summary = format!("搜索错误: {e}");
                    }
                }
            }
            Message::OpenFolderHit(path, byte_off, line_no) => {
                let open_task = self.open_path(path);
                let q_len = self.folder_search_query.len();
                if let Some(tab) = self.active_tab_mut() {
                    tab.jump_to_byte_range(byte_off, q_len);
                    self.status_toast = format!("已跳转至第 {line_no} 行");
                }
                return open_task;
            }
            Message::ToggleSplitView => {
                if self.split_tab.is_some() {
                    self.split_tab = None;
                    self.active_pane = PaneTarget::Primary;
                } else if !self.tabs.is_empty() {
                    let secondary = if self.tabs.len() > 1 {
                        (self.active_tab + 1) % self.tabs.len()
                    } else {
                        self.active_tab
                    };
                    self.split_pane = self.tabs[secondary].pane.clone();
                    self.split_tab = Some(secondary);
                }
            }
            Message::SelectSplitTab(idx) => {
                if idx < self.tabs.len() {
                    self.split_tab = Some(idx);
                    self.split_pane = self.tabs[idx].pane.clone();
                }
            }
            Message::ApplyTextTool(tool) => {
                self.apply_text_tool(tool);
            }
            Message::CompareActiveWithDisk => {
                return self.open_diff_active_with_disk();
            }
            Message::CompareActiveWithSplit => {
                return self.open_diff_active_with_split();
            }
            Message::LargeDiffCompleted {
                job_id,
                target_tab_id,
                secondary_tab_id,
                title,
                left_label,
                right_label,
                jump_side,
                elapsed_ms,
                result,
            } => {
                if job_id != self.diff_job_id || self.diff_view.is_none() {
                    return Task::none();
                }
                match result {
                    Ok(mut report) => {
                        // Enrich hunk previews with exact 1-based line numbers when LineIndex is ready.
                        match jump_side {
                            DiffJumpSide::RightInTarget => {
                                if let Some(tid) = target_tab_id.as_deref()
                                    && let Some(tab) = self.tabs.iter().find(|t| t.id == tid)
                                {
                                    let orig_opt = tab.doc.buffer().original_source();
                                    let idx_ready = tab.doc.line_index().is_complete();
                                    for r in &mut report.changed_ranges {
                                        if r.preview.is_none() {
                                            continue;
                                        }
                                        if let Ok((line_0, _, true)) =
                                            tab.doc.line_and_col_at_byte(r.right_preview_start)
                                        {
                                            r.right_start_line = Some(line_0 + 1);
                                        }
                                        if !report.external_disk_changed
                                            && idx_ready
                                            && let Some(orig) = orig_opt
                                            && let Ok((line_0, _)) = tab
                                                .doc
                                                .line_index()
                                                .line_at_byte_in_source(orig, r.left_preview_start)
                                        {
                                            r.left_start_line = Some(line_0 + 1);
                                        }
                                    }
                                }
                            }
                            DiffJumpSide::LeftInTarget => {
                                if let Some(lid) = target_tab_id.as_deref()
                                    && let Some(ltab) = self.tabs.iter().find(|t| t.id == lid)
                                {
                                    for r in &mut report.changed_ranges {
                                        if r.preview.is_some()
                                            && let Ok((line_0, _, true)) =
                                                ltab.doc.line_and_col_at_byte(r.left_preview_start)
                                        {
                                            r.left_start_line = Some(line_0 + 1);
                                        }
                                    }
                                }
                                if let Some(rid) = secondary_tab_id.as_deref()
                                    && let Some(rtab) = self.tabs.iter().find(|t| t.id == rid)
                                {
                                    for r in &mut report.changed_ranges {
                                        if r.preview.is_some()
                                            && let Ok((line_0, _, true)) =
                                                rtab.doc.line_and_col_at_byte(r.right_preview_start)
                                        {
                                            r.right_start_line = Some(line_0 + 1);
                                        }
                                    }
                                }
                            }
                            DiffJumpSide::None => {}
                        }

                        self.status_toast = if report.changed_ranges.is_empty() {
                            if report.external_disk_changed && report.in_place_external_warning {
                                format!("大文件对比完成：磁盘已被外部原地覆写 ({elapsed_ms:.1} ms)")
                            } else {
                                format!("大文件对比完成：两侧内容一致 ({elapsed_ms:.1} ms)")
                            }
                        } else {
                            format!(
                                "大文件对比完成：发现 {} 处差异 ({elapsed_ms:.1} ms)",
                                report.changed_ranges.len()
                            )
                        };

                        self.diff_view = Some(DiffViewState {
                            title,
                            left_label,
                            right_label,
                            payload: DiffPayload::LargeChunk(report),
                            context_only: true,
                            raw_left: None,
                            raw_right: None,
                            jump_side,
                            target_tab_id,
                            elapsed_ms: Some(elapsed_ms),
                        });
                    }
                    Err(e) => {
                        self.diff_view = None;
                        self.status_toast = format!("大文件对比失败: {e}");
                    }
                }
            }
            Message::JumpToDiffByte {
                byte_offset,
                byte_len,
            } => {
                let target_id = self
                    .diff_view
                    .as_ref()
                    .and_then(|dv| dv.target_tab_id.clone());
                if let Some(tid) = target_id
                    && let Some(idx) = self.tabs.iter().position(|t| t.id == tid)
                {
                    self.active_tab = idx;
                    self.active_pane = PaneTarget::Primary;
                }
                if let Some(tab) = self.active_tab_mut() {
                    let select_len = if byte_len <= 4096 { byte_len } else { 0 };
                    tab.jump_to_byte_range(byte_offset, select_len);
                }
                self.close_diff_view();
                return operation::focus(primary_editor_id());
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
                self.close_diff_view();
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
                    if tab.is_large_file() {
                        self.status_toast = "超大文件（>8 MiB）由增量 CRC32 WAL 实时保护".into();
                    } else if let Ok(Some(text)) = tab.doc.read_all_for_display(FULL_TEXT_TOOL_LIMIT)
                    {
                        let key = document_key(tab.doc.path(), &tab.id);
                        match create_checkpoint(&self.paths, &key, label, true, text.as_bytes()) {
                            Ok(_) => {
                                self.checkpoint_label_input.clear();
                                self.refresh_checkpoints();
                                self.status_toast = "手动存档点已创建 ✓".into();
                            }
                            Err(e) => self.status_toast = format!("存档失败: {e}"),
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
                    let cur_text = tab
                        .doc
                        .read_all_for_display(FULL_TEXT_TOOL_LIMIT)
                        .ok()
                        .flatten()
                        .unwrap_or_default();
                    let report = diff_lines(&cp_text, &cur_text, true, 3);
                    let tab_id = tab.id.clone();
                    let tab_title = tab.title.clone();
                    self.cancel_in_flight_diff();
                    self.diff_view = Some(DiffViewState {
                        title: format!("存档点对比：{} vs 当前编辑", entry.label),
                        left_label: entry.label,
                        right_label: tab_title,
                        payload: DiffPayload::Text(report),
                        context_only: true,
                        raw_left: Some(cp_text),
                        raw_right: Some(cur_text),
                        jump_side: DiffJumpSide::None,
                        target_tab_id: Some(tab_id),
                        elapsed_ms: None,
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
                    let paths = self.paths.clone();
                    if let Some(tab) = self.active_tab_mut() {
                        let start = tab.doc.content_start_byte();
                        let total = tab.doc.total_bytes();
                        if let Ok((new_cur, ops)) =
                            tab.doc.apply_text_edit(start, total, &text, tab.pane.cursor_byte, None)
                        {
                            tab.dirty = true;
                            tab.record_wal_ops(&paths, &ops);
                            tab.pane.cursor_byte = new_cur;
                            tab.pane.clamp_to_doc(&tab.doc);
                            self.status_toast =
                                format!("已恢复到存档点「{}」✓（可撤销）", entry.label);
                        }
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
                        if on {
                            let end = tab.doc.total_bytes();
                            tab.pane.cursor_byte = end;
                            tab.pane.anchor_byte = None;
                            let max_line = tab.doc.estimated_total_lines().saturating_sub(1);
                            tab.pane.scroll_y_lines =
                                max_line.saturating_sub(tab.pane.viewport_rows.max(1) as u64 / 2)
                                    as f64;
                        }
                        self.status_toast = if on {
                            "已开启日志实时追踪 (tail -f) ✓".into()
                        } else {
                            "已关闭日志实时追踪".into()
                        };
                    }
                }
            }
            Message::ToggleMarkdownPreview => {
                self.show_markdown_preview = !self.show_markdown_preview;
                if self.show_markdown_preview {
                    self.split_tab = None;
                    self.active_pane = PaneTarget::Primary;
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
                    self.show_quick_open = false;
                    self.show_shortcuts = false;
                    self.show_goto_line = false;
                    self.context_menu = None;
                }
            }
            Message::ToggleShortcuts => {
                self.show_shortcuts = !self.show_shortcuts;
                if self.show_shortcuts {
                    self.show_command_palette = false;
                    self.show_quick_open = false;
                    self.show_settings = false;
                    self.show_goto_line = false;
                    self.context_menu = None;
                }
            }
            Message::AdjustFontSize(delta) => {
                self.config.font_size = (self.config.font_size + delta).clamp(11.0, 28.0);
                let _ = self.config.save(&self.paths);
                self.status_toast = format!("字号: {:.0} px", self.config.font_size);
            }
            Message::ToggleEditorFont => {
                self.config.editor_font = match self.config.editor_font {
                    EditorFontPreference::AutoMonospace => EditorFontPreference::SystemSans,
                    EditorFontPreference::SystemSans => EditorFontPreference::AutoMonospace,
                };
                let _ = self.config.save(&self.paths);
                self.status_toast = match self.config.editor_font {
                    EditorFontPreference::AutoMonospace => "编辑器字体：等宽代码字体 ✓".into(),
                    EditorFontPreference::SystemSans => "编辑器字体：系统默认字体 ✓".into(),
                };
            }
            Message::CycleTabStyle => {
                match (self.config.use_spaces_for_tab, self.config.tab_width) {
                    (true, 4) => {
                        self.config.use_spaces_for_tab = true;
                        self.config.tab_width = 2;
                    }
                    (true, _) => {
                        self.config.use_spaces_for_tab = false;
                        self.config.tab_width = 4;
                    }
                    (false, _) => {
                        self.config.use_spaces_for_tab = true;
                        self.config.tab_width = 4;
                    }
                }
                let _ = self.config.save(&self.paths);
                self.status_toast = if self.config.use_spaces_for_tab {
                    format!("Tab 缩进：{} 空格 ✓", self.config.tab_width)
                } else {
                    "Tab 缩进：硬制表符 (\\t) ✓".into()
                };
            }
            Message::PickCustomDataDir => {
                return jobs::pick_folder_async(|dir| {
                    Message::FolderPicked(FolderPickPurpose::CustomDataDir, dir)
                });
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
            Message::WindowFocused => {
                self.window_focused = true;
                return self.probe_external_changes_bg();
            }
            Message::WindowUnfocused => {
                self.window_focused = false;
            }
            Message::CheckExternalChanges => {
                return self.probe_external_changes_bg();
            }
            Message::ExternalWatchTick => {
                if self.window_focused {
                    return self.probe_external_changes_bg();
                }
            }
            Message::ExternalChangesDetected(changed_ids) => {
                self.watch_in_flight = false;
                if changed_ids.is_empty() {
                    return Task::none();
                }
                let auto_reload = self.config.auto_reload_clean_tabs;
                let mut reloaded = 0usize;
                let mut conflicts = 0usize;
                let mut tailed_name: Option<String> = None;

                for tab in &mut self.tabs {
                    if !changed_ids.contains(&tab.id) {
                        continue;
                    }
                    if !tab.dirty && tab.tail_mode {
                        if tab.doc.reload_from_disk().is_ok() {
                            let end = tab.doc.total_bytes();
                            tab.pane.cursor_byte = end;
                            tab.pane.anchor_byte = None;
                            let max_line = tab.doc.estimated_total_lines().saturating_sub(1);
                            tab.pane.scroll_y_lines =
                                max_line.saturating_sub(tab.pane.viewport_rows.max(1) as u64 / 2)
                                    as f64;
                            tab.external_change_pending = false;
                            tailed_name = Some(tab.title.clone());
                        }
                    } else if !tab.dirty && auto_reload {
                        if tab.doc.reload_from_disk().is_ok() {
                            tab.pane.clamp_to_doc(&tab.doc);
                            tab.external_change_pending = false;
                            reloaded += 1;
                        }
                    } else {
                        tab.external_change_pending = true;
                        conflicts += 1;
                    }
                }

                if conflicts > 0 {
                    self.status_toast =
                        format!("检测到 {conflicts} 个文件在外部被修改，请确认处理");
                } else if let Some(name) = tailed_name {
                    self.status_toast = format!("Tail 追踪已更新 ({name})");
                } else if reloaded > 0 {
                    self.status_toast = format!("已自动重载 {reloaded} 个外部更新的文件");
                }
                return self.schedule_missing_line_indexes();
            }
            Message::ReloadExternalActive => {
                let paths = self.paths.clone();
                let mut reloaded_idx = None;
                if let Some(tab) = self.tabs.get_mut(self.active_tab)
                    && tab.doc.reload_from_disk().is_ok()
                {
                    tab.dirty = false;
                    tab.external_change_pending = false;
                    tab.clear_wal(&paths);
                    tab.pane.clamp_to_doc(&tab.doc);
                    reloaded_idx = Some(self.active_tab);
                }
                if let Some(idx) = reloaded_idx {
                    self.status_toast = "已从磁盘重新加载 ✓".into();
                    return self.schedule_line_index_for_tab(idx);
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
                    let eol = tab.doc.line_ending();
                    match tab.doc.reencode_buffer(next, eol, FULL_TEXT_TOOL_LIMIT) {
                        Ok(_) => {
                            tab.dirty = true;
                            tab.pane.clamp_to_doc(&tab.doc);
                            self.status_toast = format!("文档编码已切换为 {}", next.name());
                        }
                        Err(e) => self.status_toast = format!("编码转换受阻: {e}"),
                    }
                }
            }
            Message::CycleLineEnding => {
                if let Some(tab) = self.active_tab_mut() {
                    let next = match tab.doc.line_ending() {
                        LineEnding::Lf => LineEnding::CrLf,
                        LineEnding::CrLf => LineEnding::Cr,
                        _ => LineEnding::Lf,
                    };
                    let enc = tab.doc.encoding();
                    match tab.doc.reencode_buffer(enc, next, FULL_TEXT_TOOL_LIMIT) {
                        Ok(_) => {
                            tab.dirty = true;
                            tab.pane.clamp_to_doc(&tab.doc);
                            self.status_toast = format!("换行符已切换为 {}", next.name());
                        }
                        Err(e) => self.status_toast = format!("换行符转换失败: {e}"),
                    }
                }
            }
            Message::ToggleWordWrap => {
                self.config.word_wrap = !self.config.word_wrap;
                if self.config.word_wrap {
                    for t in &mut self.tabs {
                        t.pane.scroll_x_px = 0.0;
                    }
                    self.split_pane.scroll_x_px = 0.0;
                }
                let _ = self.config.save(&self.paths);
            }
            Message::ToggleTheme => {
                self.config.theme = self.config.theme.next();
                let _ = self.config.save(&self.paths);
                self.status_toast = format!("主题已切换：{}", self.config.theme.display_name());
            }
            Message::SetTheme(pref) => {
                self.config.theme = pref;
                let _ = self.config.save(&self.paths);
                self.status_toast = format!("主题已切换：{}", pref.display_name());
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
            Message::CheckForUpdates { manual } => {
                return self.start_update_check(manual);
            }
            Message::UpdateCheckCompleted {
                seq,
                manual,
                result,
            } => {
                if seq != self.update_check_seq {
                    return Task::none();
                }
                self.update_check_busy = false;
                match result {
                    Ok(res) => {
                        self.update_error = None;
                        match &res {
                            UpdateCheckResult::Available { latest_version, .. } => {
                                self.update_banner_dismissed = false;
                                if manual {
                                    self.status_toast =
                                        format!("发现新版本 v{latest_version}");
                                }
                            }
                            UpdateCheckResult::UpToDate {
                                current_version, ..
                            } => {
                                if manual {
                                    self.status_toast =
                                        format!("已是最新版本 v{current_version} ✓");
                                }
                            }
                        }
                        self.update_check_result = Some(res);
                    }
                    Err(err) => {
                        if manual {
                            self.update_error = Some(err.clone());
                            self.status_toast = format!("检查更新失败: {err}");
                        }
                    }
                }
            }
            Message::SetUpdateChannel(channel) => {
                self.config.update_channel = Some(channel);
                let _ = self.config.save(&self.paths);
                self.update_check_result = None;
                self.update_error = None;
                self.update_banner_dismissed = false;
                return self.start_update_check(true);
            }
            Message::ToggleAutoCheckUpdates => {
                self.config.auto_check_updates = !self.config.auto_check_updates;
                let _ = self.config.save(&self.paths);
                self.status_toast = if self.config.auto_check_updates {
                    "启动时自动检查更新：已开启".into()
                } else {
                    "启动时自动检查更新：已关闭".into()
                };
            }
            Message::DownloadAndInstallUpdate => {
                if self.update_install_busy {
                    return Task::none();
                }
                if let Some(UpdateCheckResult::Available {
                    latest_version,
                    channel,
                    can_auto_update,
                    release_url,
                    ..
                }) = self.update_check_result.clone()
                {
                    if !can_auto_update {
                        if let Err(err) = updater::open_external_url(&release_url) {
                            self.status_toast = err;
                        }
                        return Task::none();
                    }
                    self.update_install_busy = true;
                    self.update_error = None;
                    self.status_toast =
                        format!("正在下载并校验 v{latest_version} 安装包…");
                    let updates_root = self.paths.updates_dir();
                    let is_portable = self.paths.is_portable;
                    return jobs::download_and_install_update_async(
                        latest_version,
                        channel,
                        is_portable,
                        updates_root,
                        Message::UpdateInstallCompleted,
                    );
                }
            }
            Message::UpdateInstallCompleted(result) => {
                self.update_install_busy = false;
                match result {
                    Ok(()) => {
                        // Persist full WAL & session state before quitting so zero edits are lost!
                        self.persist_session();
                        return iced::exit();
                    }
                    Err(err) => {
                        self.update_error = Some(err.clone());
                        self.status_toast = format!("自动更新失败: {err}");
                    }
                }
            }
            Message::OpenUpdateReleaseUrl(url) => {
                if let Err(err) = updater::open_external_url(&url) {
                    self.status_toast = err;
                }
            }
            Message::DismissUpdateBanner => {
                self.update_banner_dismissed = true;
            }
            Message::ToggleCommandPalette => {
                self.show_command_palette = !self.show_command_palette;
                self.show_quick_open = false;
                self.show_settings = false;
                self.show_shortcuts = false;
                self.show_goto_line = false;
                self.context_menu = None;
                self.command_query.clear();
                self.command_selected_idx = 0;
                if self.show_command_palette {
                    return Task::batch([
                        operation::focus(palette_input_id()),
                        operation::scroll_to(
                            palette_scroll_id(),
                            scrollable::AbsoluteOffset {
                                x: None,
                                y: Some(0.0),
                            },
                        ),
                    ]);
                } else {
                    return operation::focus(primary_editor_id());
                }
            }
            Message::ToggleQuickOpen => {
                self.show_quick_open = !self.show_quick_open;
                self.show_command_palette = false;
                self.show_settings = false;
                self.show_shortcuts = false;
                self.show_goto_line = false;
                self.context_menu = None;
                self.quick_open_query.clear();
                self.quick_open_selected_idx = 0;
                if self.show_quick_open {
                    return Task::batch([
                        operation::focus(quick_open_input_id()),
                        operation::scroll_to(
                            quick_open_scroll_id(),
                            scrollable::AbsoluteOffset {
                                x: None,
                                y: Some(0.0),
                            },
                        ),
                    ]);
                } else {
                    return operation::focus(primary_editor_id());
                }
            }
            Message::QuickOpenQueryChanged(q) => {
                self.quick_open_query = q;
                self.quick_open_selected_idx = 0;
                return operation::scroll_to(
                    quick_open_scroll_id(),
                    scrollable::AbsoluteOffset {
                        x: None,
                        y: Some(0.0),
                    },
                );
            }
            Message::QuickOpenMove(delta) => {
                if self.show_quick_open {
                    let count = self.filtered_quick_open_items().len();
                    if count > 0 {
                        let cur = self.quick_open_selected_idx as i32;
                        self.quick_open_selected_idx =
                            (cur + delta).rem_euclid(count as i32) as usize;
                        let target_y =
                            ((self.quick_open_selected_idx as f32 * 40.0) - 120.0).max(0.0);
                        return operation::scroll_to(
                            quick_open_scroll_id(),
                            scrollable::AbsoluteOffset {
                                x: None,
                                y: Some(target_y),
                            },
                        );
                    }
                }
            }
            Message::QuickOpenExecuteSelected => {
                if self.show_quick_open {
                    let items = self.filtered_quick_open_items();
                    if let Some(it) = items.get(self.quick_open_selected_idx) {
                        let target = it.target.clone();
                        return self.update(Message::QuickOpenActivate(target));
                    }
                }
            }
            Message::QuickOpenActivate(target) => {
                self.show_quick_open = false;
                self.quick_open_query.clear();
                match target {
                    QuickOpenTarget::OpenTab(idx) => return self.update(Message::SelectTab(idx)),
                    QuickOpenTarget::File(path) => return self.open_path(path),
                }
            }
            Message::CommandQueryChanged(q) => {
                self.command_query = q;
                self.command_selected_idx = 0;
                return operation::scroll_to(
                    palette_scroll_id(),
                    scrollable::AbsoluteOffset {
                        x: None,
                        y: Some(0.0),
                    },
                );
            }
            Message::CommandPaletteMove(delta) => {
                if self.show_command_palette {
                    let count = self.filtered_commands().len();
                    if count > 0 {
                        let cur = self.command_selected_idx as i32;
                        self.command_selected_idx = (cur + delta).rem_euclid(count as i32) as usize;
                        // Each palette item is ~33px tall; keep selected item smoothly inside the 300px viewport
                        let item_h = 33.0f32;
                        let target_y = ((self.command_selected_idx as f32 * item_h) - 120.0).max(0.0);
                        return operation::scroll_to(
                            palette_scroll_id(),
                            scrollable::AbsoluteOffset {
                                x: None,
                                y: Some(target_y),
                            },
                        );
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
                    CommandId::QuickOpen => Message::ToggleQuickOpen,
                    CommandId::ReopenClosedTab => Message::ReopenClosedTab,
                    CommandId::Save => Message::SaveActive,
                    CommandId::SaveAs => Message::SaveAsActive,
                    CommandId::Undo => Message::UndoActive,
                    CommandId::Redo => Message::RedoActive,
                    CommandId::ToggleComment => Message::ToggleCommentActive,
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
                    CommandId::ShowShortcuts => Message::ToggleShortcuts,
                    CommandId::ZoomIn => Message::AdjustFontSize(1.0),
                    CommandId::ZoomOut => Message::AdjustFontSize(-1.0),
                    CommandId::ToggleEditorFont => Message::ToggleEditorFont,
                    CommandId::CycleTabStyle => Message::CycleTabStyle,
                    CommandId::ToggleTheme => Message::ToggleTheme,
                    CommandId::ToggleCompactToolbar => Message::ToggleCompactToolbar,
                    CommandId::ToggleWordWrap => Message::ToggleWordWrap,
                    CommandId::TogglePromptOnExit => Message::TogglePromptOnExit,
                    CommandId::ToggleAutoReloadClean => Message::ToggleAutoReloadClean,
                    CommandId::CycleEncoding => Message::CycleEncoding,
                    CommandId::CycleLineEnding => Message::CycleLineEnding,
                    CommandId::CheckExternalChanges => Message::CheckExternalChanges,
                    CommandId::CheckForUpdates => Message::CheckForUpdates { manual: true },
                    CommandId::SortAsc => Message::ApplyTextTool(TextTransform::SortLinesAsc),
                    CommandId::SortDesc => Message::ApplyTextTool(TextTransform::SortLinesDesc),
                    CommandId::DedupLines => Message::ApplyTextTool(TextTransform::DeduplicateLines),
                    CommandId::RemoveEmptyLines => {
                        Message::ApplyTextTool(TextTransform::RemoveEmptyLines)
                    }
                    CommandId::TrimTrailing => {
                        Message::ApplyTextTool(TextTransform::TrimTrailingWhitespace)
                    }
                    CommandId::FormatJson => Message::ApplyTextTool(TextTransform::FormatJsonPretty),
                    CommandId::MinifyJson => Message::ApplyTextTool(TextTransform::MinifyJson),
                    CommandId::ToUpper => Message::ApplyTextTool(TextTransform::ToUppercase),
                    CommandId::ToLower => Message::ApplyTextTool(TextTransform::ToLowercase),
                };
                return self.update(next);
            }
            Message::DismissOverlays => {
                self.dragging_tab = None;
                self.drag_over_tab = None;
                if self.context_menu.is_some() {
                    self.context_menu = None;
                } else if self.show_tab_switcher {
                    self.show_tab_switcher = false;
                } else if self.pending_modal.is_some() {
                    self.pending_modal = None;
                } else if self.show_command_palette {
                    self.show_command_palette = false;
                } else if self.show_quick_open {
                    self.show_quick_open = false;
                } else if self.show_settings {
                    self.show_settings = false;
                } else if self.show_shortcuts {
                    self.show_shortcuts = false;
                } else if self.show_goto_line {
                    self.show_goto_line = false;
                } else if self.diff_view.is_some() {
                    self.close_diff_view();
                } else if self.show_find_bar {
                    self.search_cancel.store(true, Ordering::Relaxed);
                    self.is_searching = false;
                    self.show_find_bar = false;
                    self.find_matches.clear();
                    self.find_current_idx = None;
                }
                return operation::focus(primary_editor_id());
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
                        self.save_tab_sync_for_exit(idx);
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

/// Fast fuzzy scoring for Quick Open (`Cmd/Ctrl+P`): exact substring > boundary subsequence > scattered subsequence.
pub(crate) fn fuzzy_score(query: &str, haystack: &str) -> Option<i32> {
    if query.is_empty() {
        return Some(10);
    }
    if let Some(pos) = haystack.find(query) {
        return Some(200 - (pos as i32).min(120));
    }
    let mut score = 0i32;
    let mut h_iter = haystack.chars().enumerate();
    let mut prev_match: Option<usize> = None;
    for qc in query.chars() {
        let mut found = None;
        for (idx, hc) in h_iter.by_ref() {
            if hc == qc {
                found = Some(idx);
                break;
            }
        }
        let idx = found?;
        score += 10;
        if let Some(pm) = prev_match
            && idx == pm + 1
        {
            score += 8;
        }
        prev_match = Some(idx);
    }
    Some(score)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unified_editor_typing_undo_redo_indent_and_find_replace_work_seamlessly() {
        let dir = std::env::temp_dir().join("nyanotepad_test_stage1b");
        let _ = std::fs::remove_dir_all(&dir);
        let paths = DataPaths::resolve(Some(&dir), None);
        let mut app = AppState::new_with_paths(paths, false);

        let _ = app.update(Message::EditorCmd(
            PaneTarget::Primary,
            EditorCommand::InsertText("    fn demo() {".into()),
        ));
        let _ = app.update(Message::EditorCmd(
            PaneTarget::Primary,
            EditorCommand::InsertNewline,
        ));
        let _ = app.update(Message::EditorCmd(
            PaneTarget::Primary,
            EditorCommand::InsertText("let x = 1;".into()),
        ));
        let text = app
            .active_tab()
            .unwrap()
            .doc
            .read_all_for_display(4096)
            .unwrap()
            .unwrap();
        assert_eq!(text, "    fn demo() {\n    let x = 1;");

        let _ = app.update(Message::UndoActive);
        let text2 = app
            .active_tab()
            .unwrap()
            .doc
            .read_all_for_display(4096)
            .unwrap()
            .unwrap();
        assert_eq!(text2, "    fn demo() {\n    ");

        let _ = app.update(Message::RedoActive);
        let text3 = app
            .active_tab()
            .unwrap()
            .doc
            .read_all_for_display(4096)
            .unwrap()
            .unwrap();
        assert_eq!(text3, "    fn demo() {\n    let x = 1;");

        let _ = app.update(Message::EditorCmd(PaneTarget::Primary, EditorCommand::SelectAll));
        let _ = app.update(Message::EditorCmd(
            PaneTarget::Primary,
            EditorCommand::Tab { shift: false },
        ));
        let text4 = app
            .active_tab()
            .unwrap()
            .doc
            .read_all_for_display(4096)
            .unwrap()
            .unwrap();
        assert_eq!(text4, "        fn demo() {\n        let x = 1;");

        let _ = app.update(Message::FindQueryChanged("let".into()));
        let _ = app.update(Message::ReplaceTextChanged("const".into()));
        let _ = app.update(Message::ReplaceCurrentMatch);
        let text5 = app
            .active_tab()
            .unwrap()
            .doc
            .read_all_for_display(4096)
            .unwrap()
            .unwrap();
        assert!(text5.contains("const x = 1;"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn incremental_wal_recovers_unsaved_edits_across_restarts_for_backed_files() {
        let dir = std::env::temp_dir().join("nyanotepad_test_wal_restart");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let data_dir = dir.join("data");
        let file_path = dir.join("large_like.log");
        std::fs::write(&file_path, "line1\nline2\nline3\n").unwrap();

        // Session 1: open file, edit without saving, persist session & exit
        {
            let paths = DataPaths::resolve(Some(&data_dir), None);
            let mut app = AppState::new_with_paths(paths, false);
            let _ = app.open_path(file_path.clone());
            let _ = app.update(Message::EditorCmd(
                PaneTarget::Primary,
                EditorCommand::InsertText("UNSAVED_HEADER: ".into()),
            ));
            assert!(app.active_tab().unwrap().dirty);
            assert!(app.active_tab().unwrap().wal_file.is_some());
            app.persist_session();
        }

        // Session 2: reopen from WAL, verify edit survived, make a SECOND edit without saving!
        {
            let paths = DataPaths::resolve(Some(&data_dir), None);
            let mut app = AppState::new_with_paths(paths, false);
            let tab = app.active_tab().unwrap();
            assert!(tab.dirty);
            let restored = tab.doc.read_all_for_display(4096).unwrap().unwrap();
            assert_eq!(restored, "UNSAVED_HEADER: line1\nline2\nline3\n");

            let _ = app.update(Message::EditorCmd(
                PaneTarget::Primary,
                EditorCommand::InsertText("SECOND_".into()),
            ));
            app.persist_session();
        }

        // Session 3: reopen again — BOTH session 1 & session 2 WAL edits MUST survive!
        {
            let paths = DataPaths::resolve(Some(&data_dir), None);
            let app = AppState::new_with_paths(paths, false);
            let tab = app.active_tab().unwrap();
            assert!(tab.dirty);
            let restored2 = tab.doc.read_all_for_display(4096).unwrap().unwrap();
            assert!(restored2.starts_with("UNSAVED_HEADER: SECOND_line1\n"));
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sidebar_collapse_resize_and_dual_editable_split_stay_consistent() {
        let dir = std::env::temp_dir().join("nyanotepad_test_stage3_ux");
        let _ = std::fs::remove_dir_all(&dir);
        let paths = DataPaths::resolve(Some(&dir), None);
        let mut app = AppState::new_with_paths(paths, false);

        // Dual editable split viewing the SAME tab
        let _ = app.update(Message::ToggleSplitView);
        assert_eq!(app.split_tab, Some(0));

        // Type in Primary pane, then edit in Split pane — both edit the same live Document!
        let _ = app.update(Message::EditorCmd(
            PaneTarget::Primary,
            EditorCommand::InsertText("hello ".into()),
        ));
        let _ = app.update(Message::EditorCmd(PaneTarget::Split, EditorCommand::Focus));
        assert_eq!(app.active_pane, PaneTarget::Split);
        let _ = app.update(Message::EditorCmd(
            PaneTarget::Split,
            EditorCommand::Move {
                kind: MoveKind::End,
                select: false,
            },
        ));
        let _ = app.update(Message::EditorCmd(
            PaneTarget::Split,
            EditorCommand::InsertText("world".into()),
        ));
        let text = app
            .active_tab()
            .unwrap()
            .doc
            .read_all_for_display(4096)
            .unwrap()
            .unwrap();
        assert_eq!(text, "hello world");

        // Sidebar collapse hides children cleanly & resize clamps within [170, 520]
        let root = PathBuf::from("/tmp/demo_root");
        let sub = root.join("src");
        let child = sub.join("main.rs");
        app.workspace_root = Some(root.clone());
        let sub_entry = TreeEntry {
            path: sub.clone(),
            parent: None,
            name: "src".into(),
            is_dir: true,
            depth: 0,
        };
        let child_entry = TreeEntry {
            path: child,
            parent: Some(sub.clone()),
            name: "main.rs".into(),
            is_dir: false,
            depth: 1,
        };
        assert!(!app.is_entry_hidden_by_collapse(&child_entry));
        let _ = app.update(Message::ToggleDirCollapsed(sub.clone()));
        assert!(!app.is_entry_hidden_by_collapse(&sub_entry));
        assert!(app.is_entry_hidden_by_collapse(&child_entry));

        let _ = app.update(Message::ResizeSidebar(999.0));
        assert_eq!(app.config.sidebar_width, 520.0);
        let _ = app.update(Message::ResizeSidebar(50.0));
        assert_eq!(app.config.sidebar_width, 170.0);

        // Fuzzy Quick Open + Selection-Aware Find + Enter advances to match #2
        assert!(fuzzy_score("edw", "editor_widget.rs").is_some());
        assert!(fuzzy_score("xyz", "editor_widget.rs").is_none());
        let _ = app.update(Message::EditorCmd(PaneTarget::Primary, EditorCommand::Focus));
        let _ = app.update(Message::EditorCmd(PaneTarget::Primary, EditorCommand::SelectAll));
        let _ = app.update(Message::EditorCmd(
            PaneTarget::Primary,
            EditorCommand::InsertText("alpha beta alpha gamma alpha".into()),
        ));
        // Select "alpha" (0..5) and open Find bar -> must auto-fill "alpha" and find 3 matches!
        app.tabs[0].pane.anchor_byte = Some(0);
        app.tabs[0].pane.cursor_byte = 5;
        let _ = app.update(Message::OpenFindBar(false));
        assert_eq!(app.find_query, "alpha");
        assert_eq!(app.find_matches.len(), 3);
        assert_eq!(app.find_current_idx, Some(0));
        // Pressing Enter (`FindSubmit`) advances to match #2 instead of resetting to #1!
        let _ = app.update(Message::FindSubmit);
        assert_eq!(app.find_current_idx, Some(1));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn studio_themes_sidebar_filter_shortcuts_and_tab_cycle_work() {
        let dir = std::env::temp_dir().join("nyanotepad_test_stage4_polish");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file_a = dir.join("alpha.rs");
        let file_b = dir.join("beta.md");
        std::fs::write(&file_a, "fn main() {}\n").unwrap();
        std::fs::write(&file_b, "# Hello\n").unwrap();

        let paths = DataPaths::resolve(Some(&dir.join("data")), None);
        let mut app = AppState::new_with_paths(paths, false);

        // 4 curated studio themes cycle cleanly & direct SetTheme persists
        assert_eq!(app.config.theme, ThemePreference::Dark);
        let _ = app.update(Message::ToggleTheme);
        assert_eq!(app.config.theme, ThemePreference::OneDark);
        let _ = app.update(Message::ToggleTheme);
        assert_eq!(app.config.theme, ThemePreference::Light);
        let _ = app.update(Message::ToggleTheme);
        assert_eq!(app.config.theme, ThemePreference::WarmPaper);
        let _ = app.update(Message::ToggleTheme);
        assert_eq!(app.config.theme, ThemePreference::Dark);
        let _ = app.update(Message::SetTheme(ThemePreference::OneDark));
        assert_eq!(app.config.theme, ThemePreference::OneDark);

        // Sidebar filter updates cleanly
        let _ = app.update(Message::SidebarFilterChanged("alpha".into()));
        assert_eq!(app.sidebar_filter, "alpha");

        // Shortcuts cheat-sheet opens & DismissOverlays closes it cleanly
        let _ = app.update(Message::ToggleShortcuts);
        assert!(app.show_shortcuts);
        let _ = app.update(Message::DismissOverlays);
        assert!(!app.show_shortcuts);

        // Open two files (first replaces empty untitled tab), cycle tabs, close clean tab, reopen with Cmd/Ctrl+Shift+T
        let _ = app.update(Message::OpenPath(file_a.clone()));
        assert_eq!(app.tabs.len(), 1);
        let _ = app.update(Message::OpenPath(file_b.clone()));
        assert_eq!(app.tabs.len(), 2);
        assert_eq!(app.active_tab, 1);
        let _ = app.update(Message::CycleTab(1));
        assert_eq!(app.active_tab, 0);
        let _ = app.update(Message::CycleTab(-1));
        assert_eq!(app.active_tab, 1);
        let _ = app.update(Message::RequestCloseTab(1));
        assert_eq!(app.tabs.len(), 1);
        assert_eq!(app.closed_tabs_history.last(), Some(&file_b));
        let _ = app.update(Message::ReopenClosedTab);
        assert_eq!(app.tabs.len(), 2);
        assert_eq!(app.active_tab().unwrap().doc.path(), Some(file_b.as_path()));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn large_file_diff_compares_disk_with_current_edit_and_jumps_to_hunk() {
        use nyanotepad_core::diff::{DiffLineKind, LargeDiffStrategy, diff_disk_with_snapshot};
        use nyanotepad_core::source::PagedFileSource;

        let dir = std::env::temp_dir().join("nyanotepad_test_large_diff_state");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let data_dir = dir.join("data");
        let large_path = dir.join("huge.log");

        // Build > 8 MiB file (exceeds FULL_TEXT_TOOL_LIMIT)
        let line_unit = "2026-12-16 INFO payload_line_for_large_diff_test_0123456789\n";
        let repeat_count = (FULL_TEXT_TOOL_LIMIT / line_unit.len()) + 500;
        let mut raw = String::with_capacity(repeat_count * line_unit.len());
        for _ in 0..repeat_count {
            raw.push_str(line_unit);
        }
        std::fs::write(&large_path, &raw).unwrap();

        let paths = DataPaths::resolve(Some(&data_dir), None);
        let mut app = AppState::new_with_paths(paths, false);
        let _ = app.open_path(large_path.clone());
        assert!(app.active_tab().unwrap().is_large_file());

        // Complete the full line index so exact 1-based line numbers are resolved
        app.active_tab_mut().unwrap().doc.build_full_line_index().unwrap();

        // Jump to line 5000 and insert an unsaved line in the editor
        app.active_tab_mut().unwrap().jump_to_line(5000).unwrap();
        let edit_offset = app.active_tab().unwrap().pane.cursor_byte;
        let _ = app.update(Message::EditorCmd(
            PaneTarget::Primary,
            EditorCommand::InsertText("USER_UNSAVED_LARGE_EDIT\n".into()),
        ));
        assert!(app.active_tab().unwrap().dirty);

        // Trigger Cmd/Ctrl+D (CompareActiveWithDisk)
        let _ = app.update(Message::CompareActiveWithDisk);
        let loading = app.diff_view.as_ref().expect("diff view should open");
        assert!(loading.title.contains("磁盘文件 vs 当前编辑"));
        assert_eq!(loading.left_label, "磁盘文件");
        assert_eq!(loading.right_label, "当前编辑");
        assert!(matches!(loading.payload, DiffPayload::Loading { .. }));

        // Execute the core diff job and feed LargeDiffCompleted back into AppState
        let tab_id = app.active_tab().unwrap().id.clone();
        let snap = app.active_tab().unwrap().doc.snapshot();
        let disk = PagedFileSource::open(&large_path).unwrap();
        let report = diff_disk_with_snapshot(&disk, &snap, false, None).unwrap();
        let job_id = app.diff_job_id;
        let title = loading.title.clone();
        let _ = app.update(Message::LargeDiffCompleted {
            job_id,
            target_tab_id: Some(tab_id),
            secondary_tab_id: None,
            title,
            left_label: "磁盘文件".into(),
            right_label: "当前编辑".into(),
            jump_side: DiffJumpSide::RightInTarget,
            elapsed_ms: 1.5,
            result: Ok(report),
        });

        let dv = app.diff_view.as_ref().expect("diff view should contain report");
        let DiffPayload::LargeChunk(rep) = &dv.payload else {
            panic!("expected LargeChunk payload");
        };
        assert_eq!(rep.strategy, LargeDiffStrategy::PieceTableDirtyRegions);
        assert_eq!(rep.changed_ranges.len(), 1);
        let hunk = &rep.changed_ranges[0];
        let hunk_right_start = hunk.right_start;
        let hunk_right_len = (hunk.right_end - hunk.right_start) as usize;
        assert_eq!(hunk_right_start, edit_offset);
        assert!(hunk.right_start_line.is_some());
        let preview = hunk.preview.as_ref().unwrap();
        assert!(
            preview
                .lines
                .iter()
                .any(|l| l.kind == DiffLineKind::Added && l.text == "USER_UNSAVED_LARGE_EDIT")
        );

        // Move cursor elsewhere, then click "定位到编辑器" -> jumps back to edit_offset & closes diff
        app.active_tab_mut().unwrap().jump_to_line(1).unwrap();
        let _ = app.update(Message::JumpToDiffByte {
            byte_offset: hunk_right_start,
            byte_len: hunk_right_len,
        });
        assert!(app.diff_view.is_none());
        assert_eq!(app.active_tab().unwrap().pane.anchor_byte, Some(edit_offset));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn external_watch_tick_pauses_when_window_unfocused() {
        let dir = std::env::temp_dir().join(format!(
            "nyanotepad_focus_watch_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("sample.txt");
        std::fs::write(&file, "hello\n").unwrap();

        let mut app = AppState::new_with_paths(DataPaths::resolve(Some(&dir), None), false);
        let _ = app.open_path(file);
        assert!(app.window_focused);
        assert!(!app.watch_in_flight);

        let _ = app.update(Message::WindowUnfocused);
        assert!(!app.window_focused);
        let _ = app.update(Message::ExternalWatchTick);
        assert!(
            !app.watch_in_flight,
            "unfocused window must not schedule background external watch ticks"
        );

        let _ = app.update(Message::WindowFocused);
        assert!(app.window_focused);
        assert!(
            app.watch_in_flight,
            "regaining focus should immediately probe external file changes"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tab_drag_reorder_switcher_and_update_banner_state_work() {
        let dir = std::env::temp_dir().join(format!(
            "nyanotepad_tab_updater_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut app = AppState::new_with_paths(DataPaths::resolve(Some(&dir), None), false);
        let _ = app.update(Message::NewTab);
        let _ = app.update(Message::NewTab);
        assert_eq!(app.tabs.len(), 3);
        let id0 = app.tabs[0].id.clone();
        let id1 = app.tabs[1].id.clone();
        let id2 = app.tabs[2].id.clone();

        // Open tab 1 in split view, select tab 0, then drag tab 0 onto slot 2
        let _ = app.update(Message::OpenTabInSplit(1));
        let _ = app.update(Message::TabDragStart(0));
        let _ = app.update(Message::TabDragHover(2));
        let _ = app.update(Message::TabDragEnd);

        assert_eq!(app.tabs[0].id, id1);
        assert_eq!(app.tabs[1].id, id2);
        assert_eq!(app.tabs[2].id, id0);
        assert_eq!(app.active_tab, 2, "active tab must follow moved tab");
        assert_eq!(app.split_tab, Some(0), "split tab index must follow moved tab");

        // Tab switcher toggle + select
        let _ = app.update(Message::ToggleTabSwitcher);
        assert!(app.show_tab_switcher);
        let _ = app.update(Message::SelectTabFromSwitcher(1));
        assert!(!app.show_tab_switcher);
        assert_eq!(app.active_tab, 1);

        // Update check completion -> banner shows -> dismiss hides it
        let seq = app.update_check_seq;
        let _ = app.update(Message::UpdateCheckCompleted {
            seq,
            manual: true,
            result: Ok(UpdateCheckResult::Available {
                current_version: "0.1.2".into(),
                latest_version: "0.2.0".into(),
                channel: UpdateChannel::Stable,
                release_name: "NyaNotepad v0.2.0".into(),
                release_notes: "New tabs & silent auto-update".into(),
                published_at: "2026-12-20T00:00:00Z".into(),
                release_url: "https://github.com/NyaToriStudio/NyaNotepad/releases/tag/v0.2.0".into(),
                can_auto_update: true,
                support_reason: None,
            }),
        });
        assert!(!app.update_banner_dismissed);
        assert!(matches!(
            app.update_check_result,
            Some(UpdateCheckResult::Available { .. })
        ));
        let _ = app.update(Message::DismissUpdateBanner);
        assert!(app.update_banner_dismissed);

        // Auto-check toggle persists
        assert!(app.config.auto_check_updates);
        let _ = app.update(Message::ToggleAutoCheckUpdates);
        assert!(!app.config.auto_check_updates);
        let reloaded = AppConfig::load(&app.paths);
        assert!(!reloaded.auto_check_updates);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
