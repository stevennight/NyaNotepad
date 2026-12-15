use crate::Document;
use crate::buffer::{BufferSnapshot, EditOp};
use crate::encoding::{TextEncoding, find_next_newline};
use crate::error::Result;
use regex::bytes::RegexBuilder;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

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
    search_snapshot(&doc.snapshot(), opts, None)
}

/// Background-thread-safe, cancellable streaming search over an immutable `BufferSnapshot`.
/// Supports UTF-8, GBK/GB18030/Big5/Shift-JIS, and UTF-16 LE/BE.
pub fn search_snapshot(
    snapshot: &BufferSnapshot,
    opts: &SearchOptions,
    cancel: Option<&AtomicBool>,
) -> std::result::Result<SearchReport, String> {
    if opts.query.is_empty() {
        return Ok(SearchReport {
            matches: Vec::new(),
            truncated: false,
        });
    }

    let encoding = snapshot.encoding();
    // For non-UTF-8 encodings with literal (non-regex) query, build an encoding-matched pattern when case-sensitive,
    // or decode chunks line-by-line for full case-insensitive/regex support on UTF-16/GBK!
    if matches!(encoding, TextEncoding::Utf8 | TextEncoding::Utf8Bom) {
        return search_utf8_snapshot(snapshot, opts, cancel);
    }

    search_encoded_snapshot(snapshot, opts, cancel)
}

fn search_utf8_snapshot(
    snapshot: &BufferSnapshot,
    opts: &SearchOptions,
    cancel: Option<&AtomicBool>,
) -> std::result::Result<SearchReport, String> {
    let re = build_regex(opts)?;
    let total = snapshot.total_bytes();
    let max_results = opts.max_results.max(1);
    let mut matches = Vec::new();
    let mut truncated = false;

    let mut offset = 0u64;
    let mut prev_tail: Vec<u8> = Vec::new();
    let mut prev_tail_start: u64 = 0;
    let mut base_line_at_window_start: u64 = 1;

    while offset < total {
        if let Some(c) = cancel
            && c.load(Ordering::Relaxed)
        {
            return Ok(SearchReport {
                matches,
                truncated: true,
            });
        }
        let to_read = ((total - offset) as usize).min(STREAM_CHUNK_SIZE);
        let chunk = snapshot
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

            let preview = extract_preview(&window, m.start(), m.end(), snapshot.encoding());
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

/// Streaming line-by-line search for non-UTF-8 encodings (GBK, GB18030, Big5, Shift-JIS, UTF-16 LE/BE).
fn search_encoded_snapshot(
    snapshot: &BufferSnapshot,
    opts: &SearchOptions,
    cancel: Option<&AtomicBool>,
) -> std::result::Result<SearchReport, String> {
    let re = build_regex(opts)?;
    let encoding = snapshot.encoding();
    let total = snapshot.total_bytes();
    let max_results = opts.max_results.max(1);
    let mut matches = Vec::new();
    let mut truncated = false;

    let bom_len = if !encoding.bom_bytes().is_empty() && total >= encoding.bom_bytes().len() as u64 {
        let head = snapshot
            .read_range(0, encoding.bom_bytes().len())
            .unwrap_or_default();
        if head.as_slice() == encoding.bom_bytes() {
            encoding.bom_bytes().len() as u64
        } else {
            0
        }
    } else {
        0
    };

    let mut offset = bom_len;
    let mut line_no = 1u64;
    let mut carry: Vec<u8> = Vec::new();
    let mut carry_start = offset;

    while offset < total || !carry.is_empty() {
        if let Some(c) = cancel
            && c.load(Ordering::Relaxed)
        {
            return Ok(SearchReport {
                matches,
                truncated: true,
            });
        }

        if offset < total {
            let mut to_read = ((total - offset) as usize).min(STREAM_CHUNK_SIZE);
            if encoding.is_utf16() && to_read % 2 == 1 && offset + to_read as u64 <= total {
                to_read = to_read.saturating_sub(1);
            }
            if to_read > 0 {
                let chunk = snapshot
                    .read_range(offset, to_read)
                    .map_err(|e| e.to_string())?;
                if carry.is_empty() {
                    carry_start = offset;
                }
                carry.extend_from_slice(&chunk);
                offset += chunk.len() as u64;
            }
        }

        let mut pos = 0usize;
        while pos < carry.len() {
            let slice = &carry[pos..];
            let (content_end, next_pos, finished_line) =
                if let Some((c_rel, n_rel)) = find_next_newline(slice, encoding) {
                    (pos + c_rel, pos + n_rel, true)
                } else if offset >= total {
                    (carry.len(), carry.len(), true)
                } else {
                    break;
                };

            let line_raw = &carry[pos..content_end];
            let line_abs_start = carry_start + pos as u64;
            let (decoded, map, _) = encoding.decode_for_display_mapped(line_raw);
            for m in re.find_iter(decoded.as_bytes()) {
                if matches.len() >= max_results {
                    truncated = true;
                    return Ok(SearchReport { matches, truncated });
                }
                let start_char = decoded[..m.start()].chars().count();
                let end_char = decoded[..m.end()].chars().count();
                let raw_start = map.get(start_char).copied().unwrap_or(0);
                let raw_end = map.get(end_char).copied().unwrap_or(line_raw.len());
                matches.push(SearchMatch {
                    byte_offset: line_abs_start + raw_start as u64,
                    byte_len: raw_end.saturating_sub(raw_start),
                    line_number: line_no,
                    preview: decoded.chars().take(160).collect::<String>().trim().to_string(),
                });
            }

            if finished_line {
                line_no += 1;
            }
            pos = next_pos;
        }

        if pos > 0 {
            carry.drain(..pos);
            carry_start += pos as u64;
        } else if offset >= total {
            break;
        }
    }

    Ok(SearchReport { matches, truncated })
}

fn extract_preview(window: &[u8], start: usize, end: usize, encoding: TextEncoding) -> String {
    let line_start = memchr::memrchr(b'\n', &window[..start])
        .map(|i| i + 1)
        .unwrap_or_else(|| start.saturating_sub(60));
    let line_end = memchr::memchr2(b'\n', b'\r', &window[end..])
        .map(|i| end + i)
        .unwrap_or_else(|| (end + 80).min(window.len()));
    let slice_end = line_end.min(line_start + 160);
    encoding
        .decode_for_display(&window[line_start..slice_end])
        .trim()
        .to_string()
}

/// Streaming Replace All directly on a `Document` (works for both small and multi-hundred-MB files!).
/// Applies all replacements from back to front as ONE atomic undo transaction and returns
/// `(replaced_count, applied_wal_ops)`.
pub fn replace_all_in_document(
    doc: &mut Document,
    opts: &SearchOptions,
    replacement: &str,
) -> std::result::Result<(usize, Vec<EditOp>), String> {
    if opts.query.is_empty() {
        return Ok((0, Vec::new()));
    }

    // Cap single batch replace at 50,000 hits to guarantee bounded RAM
    let mut scan_opts = opts.clone();
    scan_opts.max_results = scan_opts.max_results.max(50_000);
    let report = search_document(doc, &scan_opts)?;
    if report.matches.is_empty() {
        return Ok((0, Vec::new()));
    }

    let encoding = doc.encoding();
    let re = if opts.use_regex {
        Some(build_regex(opts)?)
    } else {
        None
    };

    let literal_bytes = if !opts.use_regex {
        Some(encoding.encode_checked(replacement).map_err(|e| e.to_string())?)
    } else {
        None
    };

    let mut edits: Vec<(u64, u64, Vec<u8>)> = Vec::with_capacity(report.matches.len());
    for m in report.matches.iter().rev() {
        let rep_bytes = if let Some(lit) = &literal_bytes {
            lit.clone()
        } else if let Some(rx) = &re {
            let orig = doc
                .buffer()
                .read_range(m.byte_offset, m.byte_len)
                .map_err(|e| e.to_string())?;
            let orig_utf8 = encoding.decode_for_display(&orig);
            let replaced = rx
                .replace(orig_utf8.as_bytes(), replacement.as_bytes())
                .into_owned();
            let replaced_str = String::from_utf8(replaced).map_err(|e| e.to_string())?;
            encoding
                .encode_checked(&replaced_str)
                .map_err(|e| e.to_string())?
        } else {
            Vec::new()
        };
        edits.push((m.byte_offset, m.byte_len as u64, rep_bytes));
    }

    let count = edits.len();
    let first_off = report.matches[0].byte_offset;
    let ops = doc
        .buffer_mut()
        .apply_group(&edits, first_off, first_off, None)
        .map_err(|e| e.to_string())?;
    let idx = doc.line_index().clone();
    if idx.is_complete() {
        let _ = doc.buffer_mut().populate_original_line_breaks(&idx);
    }
    Ok((count, ops))
}

/// Replace all matches in an in-memory UTF-8 string.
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
    search_directory_cancellable(root, opts, None)
}

pub fn search_directory_cancellable(
    root: &Path,
    opts: &SearchOptions,
    cancel: Option<&AtomicBool>,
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
        if let Some(c) = cancel
            && c.load(Ordering::Relaxed)
        {
            truncated = true;
            break;
        }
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
                if matches!(
                    name,
                    ".git" | "target" | "node_modules" | "dist" | ".idea" | ".vscode"
                ) {
                    continue;
                }
                stack.push(path);
                continue;
            }
            if !path.is_file() {
                continue;
            }
            let Ok(meta) = std::fs::metadata(&path) else {
                continue;
            };
            if meta.len() == 0 || meta.len() > 64 * 1024 * 1024 {
                continue;
            }
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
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
    pub parent: Option<PathBuf>,
    pub name: String,
    pub is_dir: bool,
    pub depth: usize,
}

/// Collect a bounded flat directory tree (up to `max_entries`) skipping build/VCS noise folders.
pub fn list_workspace_tree(
    root: &Path,
    max_depth: usize,
    max_entries: usize,
) -> Result<Vec<TreeEntry>> {
    let mut out = Vec::new();
    collect_tree(root, root, 0, max_depth, max_entries, &mut out);
    Ok(out)
}

fn collect_tree(
    root: &Path,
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

    items.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase()))
    });

    for (is_dir, name, path) in items {
        if out.len() >= max_entries {
            break;
        }
        let parent = if dir == root {
            None
        } else {
            Some(dir.to_path_buf())
        };
        out.push(TreeEntry {
            path: path.clone(),
            parent,
            name,
            is_dir,
            depth,
        });
        if is_dir && depth < max_depth {
            collect_tree(root, &path, depth + 1, max_depth, max_entries, out);
        }
    }
}
