use nyanotepad_core::buffer::{DocumentBuffer, EditOp};
use nyanotepad_core::encoding::{LineEnding, TextEncoding};
use nyanotepad_core::error::CoreError;
use nyanotepad_core::paths::DataPaths;
use nyanotepad_core::recovery::{WalWriter, replay_wal};
use nyanotepad_core::source::PagedFileSource;
use nyanotepad_core::Document;
use std::fs::OpenOptions;
use std::io::Write;
use std::sync::Arc;
use tempfile::tempdir;

#[test]
fn piece_table_insert_delete_and_cross_piece_crlf_line_count() {
    let mut buf = DocumentBuffer::from_bytes(b"hello\r\nworld\r\n".to_vec());
    assert_eq!(buf.exact_line_count(), Some(3));

    // Split right between `\r` (index 5) and `\n` (index 6), then insert and undo
    buf.insert_bytes(6, b"X").unwrap();
    // Now "hello\rX\nworld\r\n" -> CR + LF are separated, so 4 lines!
    assert_eq!(buf.exact_line_count(), Some(4));
    assert_eq!(
        buf.read_range(0, buf.total_bytes() as usize).unwrap(),
        b"hello\rX\nworld\r\n"
    );

    // Delete the 'X' -> `\r` at end of left piece meets `\n` at start of right piece!
    buf.delete_range(6, 1).unwrap();
    assert_eq!(
        buf.read_range(0, buf.total_bytes() as usize).unwrap(),
        b"hello\r\nworld\r\n"
    );
    // Cross-piece CRLF deduplication must count this as 3 lines, NOT 4!
    assert_eq!(buf.exact_line_count(), Some(3));
}

#[test]
fn undo_after_atomic_save_preserves_deleted_original_bytes() {
    let dir = tempdir().unwrap();
    let file_path = dir.path().join("sample.txt");
    std::fs::write(&file_path, b"line1\nORIGINAL_SECRET\nline3\n").unwrap();

    let mut doc = Document::open(&file_path).unwrap();
    // Delete "ORIGINAL_SECRET" (offset 6, len 15) and insert "REPLACED"
    doc.buffer_mut().delete_range(6, 15).unwrap();
    doc.buffer_mut().insert_bytes(6, b"REPLACED").unwrap();
    doc.save().unwrap();

    assert_eq!(
        std::fs::read(&file_path).unwrap(),
        b"line1\nREPLACED\nline3\n"
    );

    // Now undo BOTH operations even though the original file on disk was replaced!
    assert!(doc.buffer_mut().undo().unwrap());
    assert!(doc.buffer_mut().undo().unwrap());
    let restored = doc
        .buffer()
        .read_range(0, doc.total_bytes() as usize)
        .unwrap();
    assert_eq!(restored, b"line1\nORIGINAL_SECRET\nline3\n");
}

#[test]
fn invalid_utf8_untouched_bytes_survive_edit_and_save_losslessly() {
    let dir = tempdir().unwrap();
    let file_path = dir.path().join("mixed_invalid.txt");
    let raw: Vec<u8> = b"prefix ".iter().copied().chain([0xFF, 0xFE, 0x80]).chain(b" suffix\n".iter().copied()).collect();
    std::fs::write(&file_path, &raw).unwrap();

    let mut doc = Document::open(&file_path).unwrap();
    // Display decodes invalid bytes as `<0xXX>` without mutating underlying bytes
    let lines = doc.read_viewport_lines(0, 5, 1024).unwrap();
    assert_eq!(lines.len(), 1);
    assert!(lines[0].contains("<0xFF>"));

    // Edit at the very end, leaving the invalid bytes untouched
    let end = doc.total_bytes();
    doc.buffer_mut().insert_bytes(end, b"appended\n").unwrap();
    doc.save().unwrap();

    let saved = std::fs::read(&file_path).unwrap();
    let mut expected = raw;
    expected.extend_from_slice(b"appended\n");
    assert_eq!(saved, expected);
}

#[test]
fn gbk_encoding_and_unmappable_character_guard() {
    let dir = tempdir().unwrap();
    let file_path = dir.path().join("gbk.txt");
    let (gbk_bytes, _, _) = encoding_rs::GBK.encode("你好世界，大文件测试\r\n第二行\r\n");
    std::fs::write(&file_path, gbk_bytes.as_ref()).unwrap();

    let mut doc = Document::open(&file_path).unwrap();
    assert!(matches!(
        doc.encoding(),
        TextEncoding::Gbk | TextEncoding::Gb18030
    ));
    assert_eq!(doc.line_ending(), LineEnding::CrLf);

    let lines = doc.read_viewport_lines(0, 5, 1024).unwrap();
    assert_eq!(lines[0], "你好世界，大文件测试");
    assert_eq!(lines[1], "第二行");

    // Inserting GBK-representable Chinese succeeds
    doc.insert_str(0, "前缀：").unwrap();

    // Inserting an Emoji into GBK must NOT silently turn into `?`
    let gbk_only = TextEncoding::Gbk;
    let err = gbk_only.encode_checked("火箭🚀").unwrap_err();
    assert!(matches!(err, CoreError::UnmappableCharacters { .. }));
}

#[test]
fn wal_replay_and_power_loss_truncated_tail_tolerance() {
    let dir = tempdir().unwrap();
    let file_path = dir.path().join("doc.txt");
    let wal_path = dir.path().join("doc.wal");
    std::fs::write(&file_path, b"abcdef\n").unwrap();

    let src = Arc::new(PagedFileSource::open(&file_path).unwrap());
    let mut wal = WalWriter::create(&wal_path, [1u8; 16], Some(src.fingerprint())).unwrap();

    wal.append_edit(&EditOp::Insert {
        offset: 3,
        bytes: b"123".to_vec(),
    })
    .unwrap();
    wal.append_edit(&EditOp::Delete {
        offset: 0,
        deleted_bytes: b"a".to_vec(),
    })
    .unwrap();
    wal.sync().unwrap();
    drop(wal);

    // Simulate power loss: append half of a corrupt garbage frame at the tail
    let mut f = OpenOptions::new().append(true).open(&wal_path).unwrap();
    f.write_all(&[99, 0, 0, 0, 1, 2, 3, 4]).unwrap();
    drop(f);

    // Reopen and replay WAL
    let src2 = Arc::new(PagedFileSource::open(&file_path).unwrap());
    let mut buf = DocumentBuffer::from_paged_source(src2.clone()).unwrap();
    let report = replay_wal(&wal_path, &mut buf, Some(src2.fingerprint())).unwrap();

    assert_eq!(report.frames_applied, 2);
    assert!(report.truncated_tail_ignored);
    assert_eq!(report.fingerprint_matched, Some(true));
    assert_eq!(
        buf.read_range(0, buf.total_bytes() as usize).unwrap(),
        b"bc123def\n"
    );
}

#[test]
fn external_modification_detected_via_sample_fingerprint() {
    let dir = tempdir().unwrap();
    let file_path = dir.path().join("watched.log");
    std::fs::write(&file_path, b"initial content\n").unwrap();

    let src = PagedFileSource::open(&file_path).unwrap();
    assert!(!src.has_changed_on_disk().unwrap());

    std::fs::write(&file_path, b"externally modified content!\n").unwrap();
    assert!(src.has_changed_on_disk().unwrap());
}

#[test]
fn portable_mode_and_cli_data_paths_resolution() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("portable.flag"), b"").unwrap();

    let portable = DataPaths::resolve(None, Some(dir.path()));
    assert!(portable.is_portable);
    assert_eq!(portable.root, dir.path().join("data"));

    let custom = dir.path().join("d_drive_data");
    let overridden = DataPaths::resolve(Some(&custom), Some(dir.path()));
    assert!(!overridden.is_portable);
    assert_eq!(overridden.root, custom);
}

#[test]
fn session_snapshot_and_draft_roundtrip() {
    use nyanotepad_core::session::{
        AppConfig, SESSION_FORMAT_VERSION, SessionSnapshot, SessionTabRecord, ThemePreference,
        read_draft_file, write_draft_file,
    };

    let dir = tempdir().unwrap();
    let paths = DataPaths::resolve(Some(dir.path()), None);

    let mut cfg = AppConfig::default();
    cfg.theme = ThemePreference::Light;
    cfg.show_compact_toolbar = true;
    cfg.save(&paths).unwrap();
    let loaded_cfg = AppConfig::load(&paths);
    assert_eq!(loaded_cfg.theme, ThemePreference::Light);
    assert!(loaded_cfg.show_compact_toolbar);

    // All 4 curated studio themes cycle cleanly and round-trip through TOML
    assert_eq!(ThemePreference::Dark.next(), ThemePreference::OneDark);
    assert_eq!(ThemePreference::OneDark.next(), ThemePreference::Light);
    assert_eq!(ThemePreference::Light.next(), ThemePreference::WarmPaper);
    assert_eq!(ThemePreference::WarmPaper.next(), ThemePreference::Dark);
    assert!(ThemePreference::Dark.is_dark() && ThemePreference::OneDark.is_dark());
    assert!(!ThemePreference::Light.is_dark() && !ThemePreference::WarmPaper.is_dark());
    cfg.theme = ThemePreference::WarmPaper;
    cfg.save(&paths).unwrap();
    assert_eq!(AppConfig::load(&paths).theme, ThemePreference::WarmPaper);

    write_draft_file(&paths, "tab_1.draft", "未命名草稿内容".as_bytes()).unwrap();
    let snap = SessionSnapshot {
        format_version: SESSION_FORMAT_VERSION,
        active_tab: 0,
        tabs: vec![SessionTabRecord {
            id: "tab_1".into(),
            title: "未命名 1".into(),
            file_path: None,
            encoding: TextEncoding::Utf8,
            line_ending: LineEnding::Lf,
            dirty: true,
            scroll_ratio: 0.0,
            draft_file: Some("tab_1.draft".into()),
            wal_file: None,
            cursor_byte: 0,
            top_line: 0,
            scroll_x: 0.0,
        }],
    };
    snap.save(&paths).unwrap();

    let restored = SessionSnapshot::load(&paths).unwrap();
    assert_eq!(restored.tabs.len(), 1);
    assert_eq!(restored.tabs[0].title, "未命名 1");
    let draft = read_draft_file(&paths, "tab_1.draft").unwrap();
    assert_eq!(String::from_utf8(draft).unwrap(), "未命名草稿内容");
}

#[test]
fn editor_sync_preserves_utf8_bom_and_crlf() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("bom_crlf.txt");
    let mut doc = Document::new_untitled();
    doc.set_encoding(TextEncoding::Utf8Bom);
    doc.set_line_ending(LineEnding::CrLf);
    doc.replace_all_from_editor_text("第一行\n第二行").unwrap();
    doc.save_as(&path).unwrap();

    let saved = std::fs::read(&path).unwrap();
    assert!(saved.starts_with(&[0xEF, 0xBB, 0xBF]));
    assert_eq!(&saved[3..], "第一行\r\n第二行".as_bytes());
}

#[test]
fn streaming_search_regex_whole_word_and_replace() {
    use nyanotepad_core::search::{SearchOptions, replace_all_in_str, search_document};

    let dir = tempdir().unwrap();
    let path = dir.path().join("search.log");
    std::fs::write(
        &path,
        "INFO hello world\nWARN hello_world\nERROR 你好世界 HELLO 123\n",
    )
    .unwrap();
    let doc = Document::open(&path).unwrap();

    // Case-insensitive whole-word "hello" matches "hello" and "HELLO", NOT "hello_world"
    let report = search_document(
        &doc,
        &SearchOptions {
            query: "hello".into(),
            case_sensitive: false,
            use_regex: false,
            whole_word: true,
            max_results: 100,
        },
    )
    .unwrap();
    assert_eq!(report.matches.len(), 2);
    assert!(!report.truncated);

    // Regex + CJK match
    let cjk_report = search_document(
        &doc,
        &SearchOptions {
            query: r"你好.*?\d+".into(),
            case_sensitive: true,
            use_regex: true,
            whole_word: false,
            max_results: 100,
        },
    )
    .unwrap();
    assert_eq!(cjk_report.matches.len(), 1);

    // Replace all
    let (out, count) = replace_all_in_str(
        "foo bar FOO",
        &SearchOptions {
            query: "foo".into(),
            case_sensitive: false,
            use_regex: false,
            whole_word: true,
            max_results: 100,
        },
        "baz",
    )
    .unwrap();
    assert_eq!(count, 2);
    assert_eq!(out, "baz bar baz");
}

#[test]
fn directory_search_skips_binary_and_git() {
    use nyanotepad_core::search::{SearchOptions, search_directory};

    let dir = tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".git")).unwrap();
    std::fs::write(dir.path().join(".git/config"), "needle in git\n").unwrap();
    std::fs::write(dir.path().join("bin.dat"), b"\x00\x01needle\x00").unwrap();
    std::fs::write(dir.path().join("a.txt"), "line1\nfind needle here\n").unwrap();

    let report = search_directory(
        dir.path(),
        &SearchOptions {
            query: "needle".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(report.files_scanned, 1);
    assert_eq!(report.hits.len(), 1);
    assert_eq!(report.hits[0].line_number, 2);
}

#[test]
fn text_tools_sort_dedup_and_json_format() {
    use nyanotepad_core::text_tools::{TextTransform, apply_transform};

    let sorted = apply_transform("b\na\nc", TextTransform::SortLinesAsc).unwrap();
    assert_eq!(sorted, "a\nb\nc");

    let dedup = apply_transform("x\ny\nx\nz\ny", TextTransform::DeduplicateLines).unwrap();
    assert_eq!(dedup, "x\ny\nz");

    let pretty = apply_transform(r#"{"a":1,"b":[2,3]}"#, TextTransform::FormatJsonPretty).unwrap();
    assert!(pretty.contains("\n  \"a\": 1"));
}

#[test]
fn line_diff_and_chunked_large_file_diff() {
    use nyanotepad_core::diff::{ChunkDiffKind, diff_large_files_chunked, diff_lines};

    let rep = diff_lines("a\nb\nc\nd\ne\n", "a\nb\nC_MOD\nd\ne\nf\n", true, 1);
    assert_eq!(rep.removed_count, 1);
    assert_eq!(rep.added_count, 2);
    assert!(!rep.truncated);

    // Chunked BLAKE3 diff over two 256 KiB files differing only in chunk 2
    let dir = tempdir().unwrap();
    let p1 = dir.path().join("left.bin");
    let p2 = dir.path().join("right.bin");
    let mut data1 = vec![b'A'; 256 * 1024];
    let mut data2 = data1.clone();
    data1[140_000] = b'X';
    data2[140_000] = b'Y';
    std::fs::write(&p1, &data1).unwrap();
    std::fs::write(&p2, &data2).unwrap();

    let s1 = PagedFileSource::open(&p1).unwrap();
    let s2 = PagedFileSource::open(&p2).unwrap();
    let large = diff_large_files_chunked(&s1, &s2).unwrap();
    assert_eq!(large.total_chunks, 4);
    assert_eq!(large.identical_chunks, 3);
    assert_eq!(large.changed_ranges.len(), 1);
    assert_eq!(large.changed_ranges[0].kind, ChunkDiffKind::Modified);
}

#[test]
fn checkpoints_create_restore_and_prune_protecting_manual() {
    use nyanotepad_core::checkpoint::{
        create_checkpoint, document_key, list_checkpoints, load_checkpoint_bytes,
        prune_checkpoints_with_limits,
    };

    let dir = tempdir().unwrap();
    let paths = DataPaths::resolve(Some(dir.path()), None);
    let key = document_key(None, "tab_demo");

    let manual = create_checkpoint(&paths, &key, "里程碑手动存档", true, b"v0 manual").unwrap();
    for i in 1..=5 {
        create_checkpoint(
            &paths,
            &key,
            format!("自动保存 #{i}"),
            false,
            format!("auto content {i}").as_bytes(),
        )
        .unwrap();
    }

    // Prune auto checkpoints down to 2 -> manual checkpoint MUST remain protected!
    let removed = prune_checkpoints_with_limits(&paths, &key, 2, 30).unwrap();
    assert_eq!(removed, 3);
    let remaining = list_checkpoints(&paths, &key);
    assert_eq!(remaining.len(), 3);
    assert!(remaining.iter().any(|e| e.is_manual && e.id == manual.id));

    let restored = load_checkpoint_bytes(&paths, &key, &manual).unwrap();
    assert_eq!(restored, b"v0 manual");
}

#[test]
fn markdown_outline_skips_fenced_code_blocks() {
    use nyanotepad_core::markdown::extract_markdown_outline;

    let md = "# Title\n\n```rust\n# Not a heading\n## Also code\n```\n\n## Section 1\n### Sub 1.1\n";
    let outline = extract_markdown_outline(md);
    assert_eq!(outline.len(), 3);
    assert_eq!(outline[0].level, 1);
    assert_eq!(outline[0].title, "Title");
    assert_eq!(outline[0].line_number, 1);
    assert_eq!(outline[1].level, 2);
    assert_eq!(outline[1].title, "Section 1");
    assert_eq!(outline[1].line_number, 8);
    assert_eq!(outline[2].level, 3);
    assert_eq!(outline[2].title, "Sub 1.1");
}

#[test]
fn goto_line_and_search_report_exact_line_numbers() {
    use nyanotepad_core::search::{SearchOptions, search_document};

    let dir = tempdir().unwrap();
    let path = dir.path().join("lines.txt");
    std::fs::write(&path, "alpha\nbeta\ngamma target\ndelta\ntarget end\n").unwrap();
    let mut doc = Document::open(&path).unwrap();

    assert_eq!(doc.byte_offset_of_line(1).unwrap(), 0);
    assert_eq!(doc.byte_offset_of_line(2).unwrap(), 6);
    assert_eq!(doc.byte_offset_of_line(3).unwrap(), 11);

    let report = search_document(
        &doc,
        &SearchOptions {
            query: "target".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(report.matches.len(), 2);
    assert_eq!(report.matches[0].line_number, 3);
    assert_eq!(report.matches[1].line_number, 5);
}

#[test]
fn editable_sliding_window_commits_without_touching_surrounding_bytes() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("window.log");
    let mut initial = String::new();
    for i in 1..=500 {
        initial.push_str(&format!("line-{i:04}: original payload\n"));
    }
    std::fs::write(&path, initial.as_bytes()).unwrap();

    let mut doc = Document::open(&path).unwrap();
    let win = doc.read_editable_window(5000, 1024).unwrap();
    assert!(win.start_byte > 0);
    assert!(win.byte_len > 0);

    let edited = win.text_lf.replace("original payload", "EDITED_WINDOW");
    let new_len = doc
        .commit_editable_window(win.start_byte, win.byte_len, &edited)
        .unwrap();
    assert!(new_len > 0);
    doc.save().unwrap();

    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(saved.starts_with("line-0001: original payload\n"));
    assert!(saved.contains("EDITED_WINDOW"));
    assert!(saved.ends_with("line-0500: original payload\n"));
}

#[test]
fn virtual_viewport_reads_exact_lines_across_edits_and_trailing_newline() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("vp.txt");
    // > 600 KiB to exercise background LineIndex installation + piece splitting
    let mut raw = String::new();
    for i in 1..=12_000 {
        raw.push_str(&format!("row-{i:05}: 0123456789abcdef0123456789abcdef0123456789\n"));
    }
    std::fs::write(&path, raw.as_bytes()).unwrap();

    let mut doc = Document::open(&path).unwrap();
    assert!(!doc.is_indexed());
    doc.build_full_line_index().unwrap();
    assert!(doc.is_indexed());
    assert_eq!(doc.total_lines_exact(), Some(12_001));

    // Edit line 5000 by inserting 2 extra lines -> total lines must become 12_003 immediately!
    let (off_5000, _, exact) = doc.byte_offset_of_line_fast(4999).unwrap();
    assert!(exact);
    let (new_cur, ops) = doc
        .apply_text_edit(off_5000, off_5000, "INSERT_A\nINSERT_B\n", off_5000, None)
        .unwrap();
    assert!(!ops.is_empty());
    assert_eq!(doc.total_lines_exact(), Some(12_003));

    let vp = doc.read_viewport_from_line(4999, 4, 4096).unwrap();
    assert_eq!(vp.len(), 4);
    assert_eq!(vp[0].line_index, 4999);
    assert_eq!(vp[0].text, "INSERT_A");
    assert_eq!(vp[1].text, "INSERT_B");
    assert!(vp[2].text.starts_with("row-05000:"));

    let (line_at_cur, col_at_cur, is_ex) = doc.line_and_col_at_byte(new_cur).unwrap();
    assert!(is_ex);
    assert_eq!(line_at_cur, 5001);
    assert_eq!(col_at_cur, 0);

    // Trailing empty line at EOF
    let tail = doc.read_viewport_from_line(12_002, 5, 4096).unwrap();
    assert_eq!(tail.len(), 1);
    assert_eq!(tail[0].line_index, 12_002);
    assert_eq!(tail[0].text, "");
}

#[test]
fn utf16le_bom_viewport_line_navigation_and_search() {
    use nyanotepad_core::search::{SearchOptions, search_document};

    let dir = tempdir().unwrap();
    let path = dir.path().join("utf16le.txt");
    let mut bytes = vec![0xFFu8, 0xFEu8];
    for u in "第一行 alpha\r\n第二行 target\r\n第三行".encode_utf16() {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    std::fs::write(&path, &bytes).unwrap();

    let mut doc = Document::open(&path).unwrap();
    assert_eq!(doc.encoding(), TextEncoding::Utf16Le);
    assert_eq!(doc.line_ending(), LineEnding::CrLf);
    assert_eq!(doc.content_start_byte(), 2);

    let vp = doc.read_viewport_from_line(0, 10, 4096).unwrap();
    assert_eq!(vp.len(), 3);
    assert_eq!(vp[0].text, "第一行 alpha");
    assert_eq!(vp[1].text, "第二行 target");
    assert_eq!(vp[2].text, "第三行");

    let rep = search_document(
        &doc,
        &SearchOptions {
            query: "target".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(rep.matches.len(), 1);
    assert_eq!(rep.matches[0].line_number, 2);

    // Edit at start of line 2 (UTF-16 aligned) and preserve BOM
    let m = &rep.matches[0];
    doc.apply_text_edit(m.byte_offset, m.byte_offset + m.byte_len as u64, "命中", m.byte_offset, None)
        .unwrap();
    let vp2 = doc.read_viewport_from_line(1, 1, 4096).unwrap();
    assert_eq!(vp2[0].text, "第二行 命中");
    assert_eq!(doc.content_start_byte(), 2);
}

#[test]
fn compound_undo_coalescing_restores_clean_state_and_cursor() {
    let mut doc = Document::new_untitled();
    assert!(!doc.is_dirty());

    // Simulate typing "abc" within the same coalesce bucket (key = 42)
    let (c1, _) = doc.apply_text_edit(0, 0, "a", 0, Some(42)).unwrap();
    let (c2, _) = doc.apply_text_edit(c1, c1, "b", c1, Some(42)).unwrap();
    let (c3, _) = doc.apply_text_edit(c2, c2, "c", c2, Some(42)).unwrap();
    assert_eq!(c3, 3);
    assert!(doc.is_dirty());
    assert_eq!(doc.buffer().undo_depth(), 1);

    // One undo removes all 3 coalesced chars and restores dirty = false!
    let (restored_cur, inv_ops) = doc.undo_with_cursor().unwrap().unwrap();
    assert_eq!(restored_cur, 0);
    assert_eq!(inv_ops.len(), 1);
    assert_eq!(doc.total_bytes(), 0);
    assert!(!doc.is_dirty());

    // Redo brings "abc" back
    let (redo_cur, _) = doc.redo_with_cursor().unwrap().unwrap();
    assert_eq!(redo_cur, 3);
    assert!(doc.is_dirty());
    assert_eq!(doc.read_all_for_display(1024).unwrap().unwrap(), "abc");
}

#[test]
fn streaming_replace_all_and_indent_range_are_single_undo_steps() {
    use nyanotepad_core::search::{SearchOptions, replace_all_in_document};

    let mut doc = Document::new_untitled();
    doc.apply_text_edit(0, 0, "foo one\nfoo two\nbar three", 0, None)
        .unwrap();
    doc.buffer_mut().set_dirty(false);

    let (count, ops) = replace_all_in_document(
        &mut doc,
        &SearchOptions {
            query: "foo".into(),
            ..Default::default()
        },
        "baz",
    )
    .unwrap();
    assert_eq!(count, 2);
    assert!(!ops.is_empty());
    assert_eq!(
        doc.read_all_for_display(1024).unwrap().unwrap(),
        "baz one\nbaz two\nbar three"
    );

    // Single undo restores both replacements
    doc.undo_with_cursor().unwrap().unwrap();
    assert_eq!(
        doc.read_all_for_display(1024).unwrap().unwrap(),
        "foo one\nfoo two\nbar three"
    );

    // Multi-line indent + unindent
    let (_, _, _) = doc.indent_range(0, 12, 12, "    ", false).unwrap();
    assert_eq!(
        doc.read_all_for_display(1024).unwrap().unwrap(),
        "    foo one\n    foo two\nbar three"
    );
    let (_, _, _) = doc.indent_range(0, 18, 18, "    ", true).unwrap();
    assert_eq!(
        doc.read_all_for_display(1024).unwrap().unwrap(),
        "foo one\nfoo two\nbar three"
    );
}

#[test]
fn two_phase_async_save_via_snapshot_commits_atomically() {
    use nyanotepad_core::io::write_snapshot_to_temp;

    let dir = tempdir().unwrap();
    let path = dir.path().join("async_save.txt");
    std::fs::write(&path, b"hello\nworld\n").unwrap();

    let mut doc = Document::open(&path).unwrap();
    doc.apply_text_edit(0, 5, "HELLO", 0, None).unwrap();

    let snap = doc.snapshot();
    let (tmp_path, written) = write_snapshot_to_temp(&snap, &path).unwrap();
    assert_eq!(written, 12);
    doc.commit_async_save(&tmp_path, path.clone()).unwrap();

    assert!(!doc.is_dirty());
    assert_eq!(std::fs::read(&path).unwrap(), b"HELLO\nworld\n");
    // Undo STILL works after two-phase atomic save!
    doc.undo_with_cursor().unwrap().unwrap();
    assert_eq!(doc.read_all_for_display(1024).unwrap().unwrap(), "hello\nworld\n");
}

#[test]
fn toggle_line_comment_and_move_lines_vertical_are_single_undo_steps() {
    let mut doc = Document::new_untitled();
    doc.apply_text_edit(0, 0, "    let a = 1;\n    let b = 2;\n    let c = 3;", 0, None)
        .unwrap();

    // Toggle comment on lines 1..2
    let (cur, _, _) = doc.toggle_line_comment(0, 20, 20, "//").unwrap();
    assert_eq!(
        doc.read_all_for_display(1024).unwrap().unwrap(),
        "    // let a = 1;\n    // let b = 2;\n    let c = 3;"
    );

    // Toggle comment again removes `// `
    let _ = doc.toggle_line_comment(0, cur, cur, "//").unwrap();
    assert_eq!(
        doc.read_all_for_display(1024).unwrap().unwrap(),
        "    let a = 1;\n    let b = 2;\n    let c = 3;"
    );

    // Move line 2 down past line 3
    let (off_l2, _, _) = doc.byte_offset_of_line_fast(1).unwrap();
    let (moved_cur, _, _) = doc.move_lines_vertical(off_l2, off_l2, off_l2, false).unwrap();
    assert_eq!(
        doc.read_all_for_display(1024).unwrap().unwrap(),
        "    let a = 1;\n    let c = 3;\n    let b = 2;"
    );

    // Move it back up
    let _ = doc.move_lines_vertical(moved_cur, moved_cur, moved_cur, true).unwrap();
    assert_eq!(
        doc.read_all_for_display(1024).unwrap().unwrap(),
        "    let a = 1;\n    let b = 2;\n    let c = 3;"
    );
}

#[test]
fn search_preview_is_single_line_utf8_safe_and_centers_far_matches() {
    use nyanotepad_core::search::{SearchOptions, search_document};
    let mut doc = Document::new_untitled();
    // Long CJK line (> 220 chars) where target keyword sits far past byte 160, plus tabs & CRLF
    let prefix = "中文日志前缀数据".repeat(30); // 240 chars, 720 bytes
    let content = format!("\t{prefix} 目标关键词 结尾片段\r\n第二行\t目标关键词\r\n");
    doc.apply_text_edit(0, 0, &content, 0, None).unwrap();

    let opts = SearchOptions {
        query: "目标关键词".into(),
        ..Default::default()
    };
    let rep = search_document(&doc, &opts).unwrap();
    assert_eq!(rep.matches.len(), 2);

    for m in &rep.matches {
        assert!(!m.preview.contains('\n'));
        assert!(!m.preview.contains('\r'));
        assert!(!m.preview.contains('\t'));
        assert!(!m.preview.contains('\u{FFFD}'));
        assert_eq!(
            &m.preview[m.preview_match_start..m.preview_match_end],
            "目标关键词"
        );
    }
    assert!(rep.matches[0].preview.starts_with('…'));
    assert_eq!(rep.matches[0].line_number, 1);
    assert_eq!(rep.matches[1].line_number, 2);
}

#[test]
fn large_file_disk_diff_detects_unsaved_inserts_deletes_and_edits_via_piece_table() {
    use nyanotepad_core::diff::{
        ChunkDiffKind, DiffLineKind, LargeDiffStrategy, diff_disk_with_snapshot,
    };

    let dir = tempdir().unwrap();
    let path = dir.path().join("big_log.txt");

    // Build ~1 MiB of numbered UTF-8/CJK lines
    let mut content = String::with_capacity(1_100_000);
    for i in 1..=25_000 {
        content.push_str(&format!("line-{i:06} 日志记录内容 payload_{i:06}\n"));
    }
    std::fs::write(&path, &content).unwrap();

    let mut doc = Document::open(&path).unwrap();
    let disk = PagedFileSource::open(&path).unwrap();

    // 1. Untouched file must report zero differences via PieceTableDirtyRegions fast path
    let clean = diff_disk_with_snapshot(&disk, &doc.snapshot(), false, None).unwrap();
    assert_eq!(clean.strategy, LargeDiffStrategy::PieceTableDirtyRegions);
    assert!(!clean.external_disk_changed);
    assert!(!clean.in_place_external_warning);
    assert!(clean.changed_ranges.is_empty());
    assert_eq!(clean.identical_chunks, clean.total_chunks);

    // 2. Apply three unsaved edits at beginning (insertion shifting all offsets),
    //    middle (deletion), and near end (replacement)
    let off_near_end = content.find("line-024000").unwrap() as u64;
    let end_line_len = "line-024000 日志记录内容 payload_024000".len() as u64;
    doc.apply_text_edit(
        off_near_end,
        off_near_end + end_line_len,
        "line-024000 MODIFIED_BY_USER",
        off_near_end,
        None,
    )
    .unwrap();

    let off_mid = content.find("line-012000").unwrap() as u64;
    let mid_line_len = "line-012000 日志记录内容 payload_012000\n".len() as u64;
    doc.apply_text_edit(off_mid, off_mid + mid_line_len, "", off_mid, None)
        .unwrap();

    let off_start = content.find("line-000010").unwrap() as u64;
    doc.apply_text_edit(off_start, off_start, "INSERTED_NEW_LINE\n", off_start, None)
        .unwrap();

    let report = diff_disk_with_snapshot(&disk, &doc.snapshot(), false, None).unwrap();
    assert_eq!(report.strategy, LargeDiffStrategy::PieceTableDirtyRegions);
    assert!(!report.external_disk_changed);
    assert_eq!(
        report.changed_ranges.len(),
        3,
        "Offset-shifting insertion must NOT smear into a single whole-file diff"
    );
    assert!(report.identical_chunks < report.total_chunks);
    assert!(report.identical_chunks + 6 >= report.total_chunks);

    // Hunk 0: pure insertion
    assert_eq!(report.changed_ranges[0].kind, ChunkDiffKind::OnlyInRight);
    let p0 = report.changed_ranges[0].preview.as_ref().unwrap();
    assert!(
        p0.lines
            .iter()
            .any(|l| l.kind == DiffLineKind::Added && l.text == "INSERTED_NEW_LINE")
    );

    // Hunk 1: pure deletion
    assert_eq!(report.changed_ranges[1].kind, ChunkDiffKind::OnlyInLeft);
    let p1 = report.changed_ranges[1].preview.as_ref().unwrap();
    assert!(
        p1.lines
            .iter()
            .any(|l| l.kind == DiffLineKind::Removed && l.text.contains("line-012000"))
    );

    // Hunk 2: modification
    assert_eq!(report.changed_ranges[2].kind, ChunkDiffKind::Modified);
    let p2 = report.changed_ranges[2].preview.as_ref().unwrap();
    assert!(
        p2.lines
            .iter()
            .any(|l| l.kind == DiffLineKind::Removed && l.text.contains("payload_024000"))
    );
    assert!(
        p2.lines
            .iter()
            .any(|l| l.kind == DiffLineKind::Added && l.text.contains("MODIFIED_BY_USER"))
    );

    // 3. Undo all edits back to disk bytes -> zero differences again
    while doc.undo_with_cursor().unwrap().is_some() {}
    let reverted = diff_disk_with_snapshot(&disk, &doc.snapshot(), false, None).unwrap();
    assert!(reverted.changed_ranges.is_empty());
}

#[test]
fn large_file_disk_diff_handles_external_atomic_replace_and_in_place_overwrite() {
    use nyanotepad_core::diff::{DiffLineKind, LargeDiffStrategy, diff_disk_with_snapshot};
    use std::io::{Seek, SeekFrom, Write};

    let dir = tempdir().unwrap();
    let path = dir.path().join("external_conflict.log");

    // Build ~800 KiB of unique lines so middle spans exceed LOCALIZED_MID_LIMIT (256 KiB)
    let mut content = String::with_capacity(900_000);
    for i in 1..=20_000 {
        content.push_str(&format!("entry-{i:06}: steady_payload_value_{i:06}\n"));
    }
    std::fs::write(&path, &content).unwrap();

    // Case A: External ATOMIC REPLACE (new inode via rename) + unsaved user edit at another offset
    {
        let mut doc = Document::open(&path).unwrap();
        let off_user = content.find("entry-000500").unwrap() as u64;
        doc.apply_text_edit(
            off_user,
            off_user,
            "LOCAL_USER_INSERTION\n",
            off_user,
            None,
        )
        .unwrap();

        let ext_content = content.replace(
            "entry-018000: steady_payload_value_018000",
            "entry-018000: EXTERNAL_ATOMIC_UPDATE_18000",
        );
        let tmp_path = dir.path().join("external_conflict.tmp");
        std::fs::write(&tmp_path, &ext_content).unwrap();
        std::fs::rename(&tmp_path, &path).unwrap();

        let disk = PagedFileSource::open(&path).unwrap();
        let rep = diff_disk_with_snapshot(&disk, &doc.snapshot(), true, None).unwrap();
        assert_eq!(rep.strategy, LargeDiffStrategy::StreamingChunked);
        assert!(rep.external_disk_changed);
        #[cfg(unix)]
        assert!(
            !rep.in_place_external_warning,
            "Atomic rename creates a new inode so original handle retains pre-change bytes"
        );
        assert_eq!(
            rep.changed_ranges.len(),
            2,
            "Anchored resync must separate local user edit and far external edit into 2 hunks"
        );
        let p0 = rep.changed_ranges[0].preview.as_ref().unwrap();
        assert!(
            p0.lines
                .iter()
                .any(|l| l.kind == DiffLineKind::Added && l.text == "LOCAL_USER_INSERTION")
        );
        let p1 = rep.changed_ranges[1].preview.as_ref().unwrap();
        assert!(
            p1.lines
                .iter()
                .any(|l| l.kind == DiffLineKind::Removed && l.text.contains("EXTERNAL_ATOMIC_UPDATE_18000"))
        );
    }

    // Case B: External IN-PLACE OVERWRITE (same inode) + unsaved user edit
    {
        std::fs::write(&path, &content).unwrap();
        let mut doc = Document::open(&path).unwrap();
        let off_user = content.find("entry-000100").unwrap() as u64;
        doc.apply_text_edit(off_user, off_user, "IN_EDITOR_UNSAVED\n", off_user, None)
            .unwrap();

        // Overwrite bytes in-place without replacing the inode
        let mut f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        f.seek(SeekFrom::End(0)).unwrap();
        f.write_all(b"EXTERNAL_APPENDED_TAIL\n").unwrap();
        f.sync_all().unwrap();

        let disk = PagedFileSource::open(&path).unwrap();
        let rep = diff_disk_with_snapshot(&disk, &doc.snapshot(), true, None).unwrap();
        assert!(rep.external_disk_changed);
        assert!(rep.in_place_external_warning);
        assert!(
            rep.changed_ranges.len() >= 2,
            "Must detect both in-editor unsaved edit and externally appended tail"
        );
        let has_user_edit = rep.changed_ranges.iter().any(|r| {
            r.preview.as_ref().is_some_and(|p| {
                p.lines
                    .iter()
                    .any(|l| l.kind == DiffLineKind::Added && l.text == "IN_EDITOR_UNSAVED")
            })
        });
        assert!(has_user_edit, "Unsaved in-editor edit must still appear in diff");
    }
}

#[test]
fn large_snapshot_diff_handles_unsaved_split_utf16_and_super_long_single_line() {
    use nyanotepad_core::diff::{DiffLineKind, diff_large_snapshots};
    use nyanotepad_core::encoding::TextEncoding;

    // 1. UTF-16LE BOM buffer with CJK edits (unsaved snapshots, no disk file required)
    let mut left_doc = Document::new_untitled();
    left_doc.set_encoding(TextEncoding::Utf16Le);
    let mut raw_u16 = vec![0xFFu8, 0xFEu8];
    let mut base_text = String::new();
    for i in 1..=2000 {
        base_text.push_str(&format!("中文记录行_{i:04}\r\n"));
    }
    raw_u16.extend_from_slice(&TextEncoding::Utf16Le.encode_checked(&base_text).unwrap());
    let dir = tempdir().unwrap();
    let u16_path = dir.path().join("utf16.txt");
    std::fs::write(&u16_path, &raw_u16).unwrap();

    let left_doc = Document::open(&u16_path).unwrap();
    let mut right_doc = Document::open(&u16_path).unwrap();
    let (off_line_1000, _, _) = right_doc.byte_offset_of_line_fast(999).unwrap();
    right_doc
        .apply_text_edit(off_line_1000, off_line_1000, "新增UTF16内容\r\n", off_line_1000, None)
        .unwrap();

    let rep = diff_large_snapshots(&left_doc.snapshot(), &right_doc.snapshot(), None).unwrap();
    assert_eq!(rep.changed_ranges.len(), 1);
    let preview = rep.changed_ranges[0].preview.as_ref().unwrap();
    assert!(
        preview
            .lines
            .iter()
            .any(|l| l.kind == DiffLineKind::Added && l.text == "新增UTF16内容")
    );

    // 2. Super-long single line (~200 KiB, zero newlines) with 1 localized edit in the middle
    let single_path = dir.path().join("minified.json");
    let mut single_line = "a".repeat(200_000);
    single_line.replace_range(100_000..100_006, "TARGET");
    std::fs::write(&single_path, &single_line).unwrap();

    let mut single_doc = Document::open(&single_path).unwrap();
    single_doc
        .apply_text_edit(100_000, 100_006, "EDITED", 100_000, None)
        .unwrap();
    let disk = PagedFileSource::open(&single_path).unwrap();
    let rep_single = nyanotepad_core::diff::diff_disk_with_snapshot(
        &disk,
        &single_doc.snapshot(),
        false,
        None,
    )
    .unwrap();
    assert_eq!(rep_single.changed_ranges.len(), 1);
    let p_single = rep_single.changed_ranges[0].preview.as_ref().unwrap();
    assert_eq!(p_single.removed_count, 1);
    assert_eq!(p_single.added_count, 1);
    // Bounded snippet around the edit (not 200 KiB!)
    for line in &p_single.lines {
        assert!(line.text.len() < 4096);
    }
}
