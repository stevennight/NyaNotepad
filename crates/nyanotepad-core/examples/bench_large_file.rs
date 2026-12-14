use nyanotepad_core::Document;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::time::Instant;

fn main() {
    let size_mb: u64 = std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(512);
    let target_bytes = size_mb * 1024 * 1024;

    let tmp_dir = std::env::temp_dir().join("nyanotepad_bench");
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let file_path = tmp_dir.join(format!("sample_{size_mb}mb.log"));

    if !file_path.exists() || std::fs::metadata(&file_path).unwrap().len() < target_bytes {
        println!("Generating {size_mb} MiB synthetic UTF-8 + CJK log file at {} ...", file_path.display());
        let gen_start = Instant::now();
        let file = File::create(&file_path).unwrap();
        let mut writer = BufWriter::with_capacity(4 * 1024 * 1024, file);
        let template = b"2026-12-15 00:55:01.123 [INFO] [worker-04] Processing request id=99887766 payload=\xE4\xB8\xAD\xE6\x96\x87\xE6\x97\xA5\xE5\xBF\x97\xE6\xB5\x8B\xE8\xAF\x95 status=200 latency_ms=1.42\n";
        let mut written = 0u64;
        while written < target_bytes {
            writer.write_all(template).unwrap();
            written += template.len() as u64;
        }
        writer.flush().unwrap();
        println!(
            "Generated {:.1} MiB in {:.2?}",
            written as f64 / (1024.0 * 1024.0),
            gen_start.elapsed()
        );
    }

    // 1. O(1) Open + initial first-frame viewport read
    let t_open = Instant::now();
    let mut doc = Document::open(&file_path).unwrap();
    let first_frame = doc.read_viewport_lines(0, 60, 4096).unwrap();
    let open_elapsed = t_open.elapsed();

    // 2. Instant jump to middle and tail (before full indexing!)
    let total = doc.total_bytes();
    let t_tail = Instant::now();
    let tail_off = doc.line_index().approx_byte_offset_for_ratio(0.9999);
    let tail_frame = doc.read_viewport_lines(tail_off, 60, 4096).unwrap();
    let tail_elapsed = t_tail.elapsed();

    // 3. Full SIMD background LineIndex build
    let t_idx = Instant::now();
    doc.build_full_line_index().unwrap();
    let idx_elapsed = t_idx.elapsed();
    let throughput_gbs = (total as f64 / (1024.0 * 1024.0 * 1024.0)) / idx_elapsed.as_secs_f64();

    // 4. Edit at head & tail
    let t_edit = Instant::now();
    doc.insert_str(0, "# Edited header line\n").unwrap();
    let edit_elapsed = t_edit.elapsed();

    let cached_mib = doc
        .buffer()
        .original_source()
        .map(|s| s.cached_bytes() as f64 / (1024.0 * 1024.0))
        .unwrap_or(0.0);

    println!("\n=== NyaNotepad Core Benchmark ({size_mb} MiB) ===");
    println!("File size        : {:.2} MiB", total as f64 / (1024.0 * 1024.0));
    println!("Encoding / EOL   : {} / {}", doc.encoding().name(), doc.line_ending().name());
    println!("Open + 1st frame : {:?} ({} lines rendered)", open_elapsed, first_frame.len());
    println!("Jump to tail     : {:?} ({} lines rendered)", tail_elapsed, tail_frame.len());
    println!(
        "Full SIMD index  : {:?} ({} lines, {:.2} GiB/s)",
        idx_elapsed,
        doc.line_index().total_lines(),
        throughput_gbs
    );
    println!("Head insert edit : {:?}", edit_elapsed);
    println!("LRU cache usage  : {:.2} MiB (bounded cap = 32 MiB)", cached_mib);
    println!("Sample line 0    : {}", first_frame.first().map(String::as_str).unwrap_or(""));

    // Clean up temporary huge file so we don't waste disk space
    let _ = std::fs::remove_file(&file_path);
}
