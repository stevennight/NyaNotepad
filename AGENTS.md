# Project Rules

## Core Architecture

- Keep `nyanotepad-core` completely independent from any GUI framework. Core logic (buffer, paging, piece table, line indexing, encoding, recovery journal, search, diff) must be testable headless.
- Treat large files (100MB–GB+) as first-class citizens. Do not introduce `O(N)` full-file memory copies or full-file string allocations on hot paths (open, scroll, edit, autosave, external-change check).
- Use bounded memory (paged cache + viewport rendering + streaming search/diff) so oversized files or multi-megabyte single lines cannot OOM or freeze the UI.

## Data Safety & File Fidelity

- Never silently lose user edits. Unsaved buffers and edits to large files must be protected by versioned incremental recovery logs (WAL / dirty chunks), not full-file copies.
- Never silently overwrite unsaved editor content when an external disk change is detected. Always surface a safe prompt and conflict/diff entry.
- Preserve original file encoding, BOM, line endings (LF / CRLF / CR), and untouched bytes (including invalid UTF-8 sequences) unless the user explicitly converts them.
- Recovery and snapshot formats must include explicit format version markers and integrity checks.

## Verification

- Add focused unit and regression tests for buffer edits, boundary offsets, multi-byte UTF-8 / CJK / GBK handling, line-ending preservation, crash-recovery replay, and external modification conflicts.
- Maintain benchmarks for large-file open time, memory footprint, scrolling, and search.
- Do not create tags or push commits unless the user explicitly requests it.
