use crate::Document;
use crate::error::Result;
use regex::bytes::RegexBuilder;
use std::path::{Path, PathBuf};

pub const DEFAULT_MAX_RESULTS: usize = 2000;
const STREAM_CHUNK_SIZE: usize = 1024 * 1024; // 1 MiB
const OVERLAP_BYTES: usize = 4096;

#[derive(Debug, Clone)]
pub struct SearchOptions {
    pub query: String,
    pub case_sensitive: bool,
    pub use_regex: bool,
    pub whole_word: bool,
    pub max_results: usize,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            query: String::new(),
            case_sensitive: false,
            use_regex: false,
            whole_word: false,
            max_results: DEFAULT_MAX_RESULTS,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchMatch {
    pub byte_offset: u64,
    pub byte_len: usize,
    pub line_number: u64,
    pub preview: String,
}

#[derive(Debug, Clone)]
pub struct SearchReport {
    pub matches: Vec<SearchMatch>,
    pub truncated: bool,
}

#[derive(Debug, Clone)]
pub struct FolderSearchHit {
    pub path: PathBuf,
    pub byte_offset: u64,
    pub line_number: usize,
    pub preview: String,
}

#[derive(Debug, Clone)]
pub struct FolderSearchReport {
    pub hits: Vec<FolderSearchHit>,
    pub files_scanned: usize,
    pub truncated: bool,
}

fn build_regex(opts: &SearchOptions) -> std::result::Result<regex::bytes::Regex, String> {
    let mut pattern = if opts.use_regex {
        opts.query.clone()
    } else {
        regex::escape(&opts.query)
    };
    if opts.whole_word {
        pattern = format!(r"\b(?:{pattern})\b");
    }
    RegexBuilder::new(&pattern)
        .case_insensitive(!opts.case_sensitive)
        .unicode(true)
        .build()
        .map_err(|e| e.to_string())
}

/// Bounded streaming search over a `Document` (works identically for 10 KB and 2 GB files
/// without loading the entire file into memory).
pub fn search_document(
    doc: &Document,
    opts: &SearchOptions,
) -> std::result::Result<SearchReport, String> {
    if opts.query.is_empty() {
        return Ok(SearchReport {
            matches: Vec::new(),
            truncated: false,
        });
    }

    let re = build_regex(opts)?;
    let total = doc.total_bytes();
    let max_results = opts.max_results.max(1);
    let mut matches = Vec::new();
    let mut truncated = false;

    let mut offset = 0u64;
    let mut prev_tail: Vec<u8> = Vec::new();
    let mut prev_tail_start: u64 = 0;
    let mut base_line_at_window_start: u64 = 1;

    while offset < total {
        let to_read = ((total - offset) as usize).min(STREAM_CHUNK_SIZE);
        let chunk = doc
            .buffer()
            .read_range(offset, to_read)
            .map_err(|e| e.to_string())?;
        if chunk.is_empty() {
            break;
        }

        let mut window = Vec::with_capacity(prev_tail.len() + chunk.len());
        let window_start = if prev_tail.is_empty() {
            offset
        } else {
            prev_tail_start
        };
        window.extend_from_slice(&prev_tail);
        window.extend_from_slice(&chunk);

        let min_match_abs = offset;
        let mut line_cursor_pos = 0usize;
        let mut line_cursor_no = base_line_at_window_start;

        for m in re.find_iter(&window) {
            let abs_start = window_start + m.start() as u64;
            // Deduplicate matches already reported in the previous chunk's overlap
            if !prev_tail.is_empty() && abs_start < min_match_abs {
                continue;
            }
            if matches.len() >= max_results {
                truncated = true;
                return Ok(SearchReport { matches, truncated });
            }

            line_cursor_no +=
                memchr::memchr_iter(b'\n', &window[line_cursor_pos..m.start()]).count() as u64;
            line_cursor_pos = m.start();

            let preview = extract_preview(&window, m.start(), m.end(), doc);
            matches.push(SearchMatch {
                byte_offset: abs_start,
                byte_len: m.end() - m.start(),
                line_number: line_cursor_no,
                preview,
            });
        }

        let keep = window.len().min(OVERLAP_BYTES);
        let drop_len = window.len() - keep;
        base_line_at_window_start += memchr::memchr_iter(b'\n', &window[..drop_len]).count() as u64;
        prev_tail_start = window_start + drop_len as u64;
        prev_tail = window[drop_len..].to_vec();
        offset += chunk.len() as u64;
    }

    Ok(SearchReport { matches, truncated })
}

fn extract_preview(window: &[u8], start: usize, end: usize, doc: &Document) -> String {
    let line_start = memchr::memrchr(b'\n', &window[..start])
        .map(|i| i + 1)
        .unwrap_or_else(|| start.saturating_sub(60));
    let line_end = memchr::memchr2(b'\n', b'\r', &window[end..])
        .map(|i| end + i)
        .unwrap_or_else(|| (end + 80).min(window.len()));
    let slice_end = line_end.min(line_start + 160);
    doc.encoding()
        .decode_for_display(&window[line_start..slice_end])
        .trim()
        .to_string()
}

/// Replace all matches in an in-memory UTF-8 string (for normal-mode editable documents).
pub fn replace_all_in_str(
    text: &str,
    opts: &SearchOptions,
    replacement: &str,
) -> std::result::Result<(String, usize), String> {
    if opts.query.is_empty() {
        return Ok((text.to_string(), 0));
    }
    let re = build_regex(opts)?;
    let bytes = text.as_bytes();
    let count = re.find_iter(bytes).count();
    if count == 0 {
        return Ok((text.to_string(), 0));
    }
    let replaced = if opts.use_regex {
        re.replace_all(bytes, replacement.as_bytes()).into_owned()
    } else {
        re.replace_all(bytes, regex::bytes::NoExpand(replacement.as_bytes()))
            .into_owned()
    };
    let out = String::from_utf8(replaced).map_err(|e| e.to_string())?;
    Ok((out, count))
}

/// Bounded multi-file search across a directory tree, skipping `.git`, `target`, `node_modules`,
/// and binary files.
pub fn search_directory(
    root: &Path,
    opts: &SearchOptions,
) -> std::result::Result<FolderSearchReport, String> {
    if opts.query.is_empty() {
        return Ok(FolderSearchReport {
            hits: Vec::new(),
            files_scanned: 0,
            truncated: false,
        });
    }
    let re = build_regex(opts)?;
    let max_results = opts.max_results.max(1);
    let mut hits = Vec::new();
    let mut files_scanned = 0usize;
    let mut truncated = false;

    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .collect();
        children.sort();

        for path in children {
            let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if path.is_dir() {
                if matches!(name, ".git" | "target" | "node_modules" | "dist" | ".idea" | ".vscode") {
                    continue;
                }
                stack.push(path);
                continue;
            }
            if !path.is_file() {
                continue;
            }
            // Skip oversized files in folder-wide quick scan (> 64 MiB) to keep UI responsive
            let Ok(meta) = std::fs::metadata(&path) else {
                continue;
            };
            if meta.len() == 0 || meta.len() > 64 * 1024 * 1024 {
                continue;
            }
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            // Quick binary heuristic: NUL byte in first 4 KiB
            let probe = &bytes[..bytes.len().min(4096)];
            if memchr::memchr(0, probe).is_some() {
                continue;
            }

            files_scanned += 1;
            let mut line_no = 1usize;
            let mut last_scan_pos = 0usize;

            for m in re.find_iter(&bytes) {
                if hits.len() >= max_results {
                    truncated = true;
                    return Ok(FolderSearchReport {
                        hits,
                        files_scanned,
                        truncated,
                    });
                }
                line_no += memchr::memchr_iter(b'\n', &bytes[last_scan_pos..m.start()]).count();
                last_scan_pos = m.start();

                let line_start = memchr::memrchr(b'\n', &bytes[..m.start()])
                    .map(|i| i + 1)
                    .unwrap_or(0);
                let line_end = memchr::memchr2(b'\n', b'\r', &bytes[m.end()..])
                    .map(|i| m.end() + i)
                    .unwrap_or(bytes.len());
                let slice_end = line_end.min(line_start + 140);
                let preview = String::from_utf8_lossy(&bytes[line_start..slice_end])
                    .trim()
                    .to_string();

                hits.push(FolderSearchHit {
                    path: path.clone(),
                    byte_offset: m.start() as u64,
                    line_number: line_no,
                    preview,
                });
            }
        }
    }

    Ok(FolderSearchReport {
        hits,
        files_scanned,
        truncated,
    })
}

/// Directory listing entry for lightweight Folder-as-Workspace sidebar.
#[derive(Debug, Clone)]
pub struct TreeEntry {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
    pub depth: usize,
}

/// Collect a bounded flat directory tree (up to `max_entries`) skipping build/VCS noise folders.
pub fn list_workspace_tree(root: &Path, max_depth: usize, max_entries: usize) -> Result<Vec<TreeEntry>> {
    let mut out = Vec::new();
    collect_tree(root, 0, max_depth, max_entries, &mut out);
    Ok(out)
}

fn collect_tree(
    dir: &Path,
    depth: usize,
    max_depth: usize,
    max_entries: usize,
    out: &mut Vec<TreeEntry>,
) {
    if depth > max_depth || out.len() >= max_entries {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut items: Vec<(bool, String, PathBuf)> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let path = e.path();
            let name = path.file_name()?.to_str()?.to_string();
            let is_dir = path.is_dir();
            if is_dir && matches!(name.as_str(), ".git" | "target" | "node_modules" | "dist") {
                return None;
            }
            Some((is_dir, name, path))
        })
        .collect();

    // Directories first, then alphabetical
    items.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase())));

    for (is_dir, name, path) in items {
        if out.len() >= max_entries {
            break;
        }
        out.push(TreeEntry {
            path: path.clone(),
            name,
            is_dir,
            depth,
        });
        if is_dir && depth < max_depth {
            collect_tree(&path, depth + 1, max_depth, max_entries, out);
        }
    }
}
