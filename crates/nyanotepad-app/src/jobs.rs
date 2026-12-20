use crate::updater::{self, UpdateCheckResult};
use iced::Task;
use nyanotepad_core::session::UpdateChannel;
use nyanotepad_core::buffer::BufferSnapshot;
use nyanotepad_core::diff::{LargeFileDiffReport, diff_disk_with_snapshot, diff_large_snapshots};
use nyanotepad_core::encoding::TextEncoding;
use nyanotepad_core::index::LineIndex;
use nyanotepad_core::io::write_snapshot_to_temp;
use nyanotepad_core::search::{
    FolderSearchReport, SearchOptions, SearchReport, TreeEntry, list_workspace_tree,
    search_directory_cancellable, search_snapshot,
};
use nyanotepad_core::source::{FileFingerprint, PagedFileSource};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

/// Run CPU/IO-bound work on Tokio's blocking thread pool without blocking Iced's UI event loop.
/// If a background task panics or is cancelled, log the failure instead of crashing the UI thread.
pub fn spawn_blocking_task<T, M>(
    work: impl FnOnce() -> T + Send + 'static,
    map: impl FnOnce(T) -> M + Send + 'static,
) -> Task<M>
where
    T: Send + 'static,
    M: Send + 'static,
{
    Task::future(async move {
        match tokio::task::spawn_blocking(work).await {
            Ok(v) => Some(map(v)),
            Err(err) => {
                crate::crash_log::log_event(
                    "background_task_error",
                    &format!("spawn_blocking task failed: {err}"),
                );
                None
            }
        }
    })
    .then(|opt| match opt {
        Some(msg) => Task::done(msg),
        None => Task::none(),
    })
}

pub fn pick_file_async<M: Send + 'static>(map: impl FnOnce(Option<PathBuf>) -> M + Send + 'static) -> Task<M> {
    Task::perform(
        async move {
            rfd::AsyncFileDialog::new()
                .pick_file()
                .await
                .map(|h| h.path().to_path_buf())
        },
        map,
    )
}

pub fn pick_folder_async<M: Send + 'static>(map: impl FnOnce(Option<PathBuf>) -> M + Send + 'static) -> Task<M> {
    Task::perform(
        async move {
            rfd::AsyncFileDialog::new()
                .pick_folder()
                .await
                .map(|h| h.path().to_path_buf())
        },
        map,
    )
}

pub fn save_file_dialog_async<M: Send + 'static>(
    suggested_name: String,
    map: impl FnOnce(Option<PathBuf>) -> M + Send + 'static,
) -> Task<M> {
    Task::perform(
        async move {
            rfd::AsyncFileDialog::new()
                .set_file_name(&suggested_name)
                .save_file()
                .await
                .map(|h| h.path().to_path_buf())
        },
        map,
    )
}

pub fn build_line_index_async<M: Send + 'static>(
    source: Arc<PagedFileSource>,
    encoding: TextEncoding,
    map: impl FnOnce(Result<LineIndex, String>) -> M + Send + 'static,
) -> Task<M> {
    spawn_blocking_task(
        move || {
            LineIndex::build_full_with_encoding(&source, encoding, None, None)
                .map_err(|e| e.to_string())
        },
        map,
    )
}

pub fn search_snapshot_async<M: Send + 'static>(
    snapshot: BufferSnapshot,
    opts: SearchOptions,
    cancel: Arc<AtomicBool>,
    map: impl FnOnce(f64, Result<SearchReport, String>) -> M + Send + 'static,
) -> Task<M> {
    spawn_blocking_task(
        move || {
            let t0 = Instant::now();
            let res = search_snapshot(&snapshot, &opts, Some(&cancel));
            (t0.elapsed().as_secs_f64() * 1000.0, res)
        },
        move |(ms, res)| map(ms, res),
    )
}

pub fn search_directory_async<M: Send + 'static>(
    root: PathBuf,
    opts: SearchOptions,
    cancel: Arc<AtomicBool>,
    map: impl FnOnce(f64, Result<FolderSearchReport, String>) -> M + Send + 'static,
) -> Task<M> {
    spawn_blocking_task(
        move || {
            let t0 = Instant::now();
            let res = search_directory_cancellable(&root, &opts, Some(&cancel));
            (t0.elapsed().as_secs_f64() * 1000.0, res)
        },
        move |(ms, res)| map(ms, res),
    )
}

pub fn scan_workspace_tree_async<M: Send + 'static>(
    root: PathBuf,
    map: impl FnOnce(PathBuf, Result<Vec<TreeEntry>, String>) -> M + Send + 'static,
) -> Task<M> {
    spawn_blocking_task(
        move || {
            let res = list_workspace_tree(&root, 4, 800).map_err(|e| e.to_string());
            (root, res)
        },
        move |(root, res)| map(root, res),
    )
}

pub fn write_save_temp_async<M: Send + 'static>(
    snapshot: BufferSnapshot,
    target: PathBuf,
    map: impl FnOnce(Result<(PathBuf, u64), String>) -> M + Send + 'static,
) -> Task<M> {
    spawn_blocking_task(
        move || write_snapshot_to_temp(&snapshot, &target).map_err(|e| e.to_string()),
        map,
    )
}

pub fn diff_disk_with_snapshot_async<M: Send + 'static>(
    disk_path: PathBuf,
    snapshot: BufferSnapshot,
    external_hint: bool,
    cancel: Arc<AtomicBool>,
    map: impl FnOnce(f64, Result<LargeFileDiffReport, String>) -> M + Send + 'static,
) -> Task<M> {
    spawn_blocking_task(
        move || {
            let t0 = Instant::now();
            let res = PagedFileSource::open(&disk_path)
                .map_err(|e| format!("无法读取磁盘文件: {e}"))
                .and_then(|disk| {
                    diff_disk_with_snapshot(&disk, &snapshot, external_hint, Some(&cancel))
                        .map_err(|e| e.to_string())
                });
            (t0.elapsed().as_secs_f64() * 1000.0, res)
        },
        move |(ms, res)| map(ms, res),
    )
}

pub fn diff_large_snapshots_async<M: Send + 'static>(
    left: BufferSnapshot,
    right: BufferSnapshot,
    cancel: Arc<AtomicBool>,
    map: impl FnOnce(f64, Result<LargeFileDiffReport, String>) -> M + Send + 'static,
) -> Task<M> {
    spawn_blocking_task(
        move || {
            let t0 = Instant::now();
            let res = diff_large_snapshots(&left, &right, Some(&cancel)).map_err(|e| e.to_string());
            (t0.elapsed().as_secs_f64() * 1000.0, res)
        },
        move |(ms, res)| map(ms, res),
    )
}

/// Non-blocking check over open file tabs: inspects fast OS metadata first, then verifies
/// BLAKE3 sample fingerprint only when size/mtime changed. Returns IDs of tabs changed on disk.
pub fn probe_external_changes_async<M: Send + 'static>(
    targets: Vec<(String, PathBuf, FileFingerprint)>,
    map: impl FnOnce(Vec<String>) -> M + Send + 'static,
) -> Task<M> {
    spawn_blocking_task(
        move || {
            let mut changed = Vec::new();
            for (tab_id, path, orig_fp) in targets {
                let Ok(meta) = std::fs::metadata(&path) else {
                    continue;
                };
                let len = meta.len();
                let mtime_ns = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_nanos() as i128)
                    .unwrap_or(0);
                if len == orig_fp.size && mtime_ns == orig_fp.mtime_ns {
                    continue;
                }
                if let Ok(fresh) = nyanotepad_core::source::compute_fingerprint_for_path(&path)
                    && fresh != orig_fp
                {
                    changed.push(tab_id);
                }
            }
            changed
        },
        map,
    )
}

pub fn check_for_updates_async<M: Send + 'static>(
    channel: UpdateChannel,
    is_portable: bool,
    map: impl FnOnce(Result<UpdateCheckResult, String>) -> M + Send + 'static,
) -> Task<M> {
    let version = updater::app_version().to_string();
    let repo = updater::update_repository().to_string();
    Task::perform(
        async move { updater::check_for_updates(&version, &repo, channel, is_portable).await },
        map,
    )
}

pub fn download_and_install_update_async<M: Send + 'static>(
    requested_version: String,
    channel: UpdateChannel,
    is_portable: bool,
    updates_root: PathBuf,
    map: impl FnOnce(Result<(), String>) -> M + Send + 'static,
) -> Task<M> {
    let version = updater::app_version().to_string();
    let repo = updater::update_repository().to_string();
    Task::perform(
        async move {
            updater::download_and_launch_update(
                &version,
                &repo,
                &requested_version,
                channel,
                is_portable,
                &updates_root,
            )
            .await
        },
        map,
    )
}
