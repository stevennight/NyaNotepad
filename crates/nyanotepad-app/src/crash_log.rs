use nyanotepad_core::paths::DataPaths;
use std::backtrace::Backtrace;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::panic::PanicHookInfo;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_CRASH_LOG_BYTES: u64 = 2 * 1024 * 1024;

static CRASH_LOG_PATH: OnceLock<PathBuf> = OnceLock::new();

pub fn init_crash_logging() -> PathBuf {
    let path = CRASH_LOG_PATH
        .get_or_init(|| {
            let paths = DataPaths::resolve(None, None);
            let _ = paths.ensure_dirs();
            paths.logs_dir().join("crash.log")
        })
        .clone();

    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        write_panic_report(&path, info);
        prev_hook(info);
    }));

    CRASH_LOG_PATH.get().cloned().unwrap_or_default()
}

pub fn log_event(kind: &str, detail: &str) {
    let path = CRASH_LOG_PATH
        .get_or_init(|| {
            let paths = DataPaths::resolve(None, None);
            let _ = paths.ensure_dirs();
            paths.logs_dir().join("crash.log")
        })
        .clone();

    let entry = format_event_entry(kind, detail);
    append_log_entry(&path, &entry);
}

fn write_panic_report(path: &Path, info: &PanicHookInfo<'_>) {
    let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = info.payload().downcast_ref::<String>() {
        s.clone()
    } else {
        "<non-string panic payload>".to_string()
    };

    let location = info
        .location()
        .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
        .unwrap_or_else(|| "<unknown location>".to_string());

    let thread = std::thread::current();
    let thread_name = thread.name().unwrap_or("<unnamed>");
    let thread_id = format!("{:?}", thread.id());
    let backtrace = Backtrace::force_capture();

    let detail = format!(
        "thread={thread_name} ({thread_id})\nlocation={location}\nmessage={payload}\nbacktrace:\n{backtrace}"
    );
    let entry = format_event_entry("panic", &detail);
    append_log_entry(path, &entry);
}

fn format_event_entry(kind: &str, detail: &str) -> String {
    let ts = format_utc_now();
    let ver = env!("CARGO_PKG_VERSION");
    let os = std::env::consts::OS;
    let arch = std::env::consts::ARCH;
    let iced_backend = std::env::var("ICED_BACKEND").unwrap_or_else(|_| "<default>".into());
    let wgpu_backend = std::env::var("WGPU_BACKEND").unwrap_or_else(|_| "<default>".into());
    let wgpu_power = std::env::var("WGPU_POWER_PREFERENCE").unwrap_or_else(|_| "<default>".into());

    format!(
        "============================================================\n\
         [{ts}] kind={kind} version={ver} target={os}/{arch}\n\
         env: ICED_BACKEND={iced_backend} WGPU_BACKEND={wgpu_backend} WGPU_POWER_PREFERENCE={wgpu_power}\n\
         {detail}\n"
    )
}

fn append_log_entry(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(meta) = fs::metadata(path)
        && meta.len() >= MAX_CRASH_LOG_BYTES
    {
        let backup = path.with_file_name("crash.log.prev");
        let _ = fs::remove_file(&backup);
        let _ = fs::rename(path, &backup);
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = file.write_all(content.as_bytes());
        let _ = file.flush();
    }
}

fn format_utc_now() -> String {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    format_utc_from_epoch(dur.as_secs(), dur.subsec_millis())
}

fn format_utc_from_epoch(secs: u64, millis: u32) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;

    // Howard Hinnant's civil-from-days algorithm (days since 1970-01-01)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };

    format!("{year:04}-{m:02}-{d:02} {hour:02}:{minute:02}:{second:02}.{millis:03} UTC")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_epoch_formatting_matches_known_dates() {
        assert_eq!(format_utc_from_epoch(0, 0), "1970-01-01 00:00:00.000 UTC");
        assert_eq!(
            format_utc_from_epoch(1_700_000_000, 42),
            "2023-11-14 22:13:20.042 UTC"
        );
    }

    #[test]
    fn append_log_entry_creates_file_and_appends() {
        let dir = std::env::temp_dir().join(format!(
            "nyanotepad_crash_log_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("logs").join("crash.log");

        append_log_entry(&path, &format_event_entry("test", "first error"));
        append_log_entry(&path, &format_event_entry("test", "second error"));

        let text = fs::read_to_string(&path).expect("crash.log should be readable");
        assert!(text.contains("kind=test"));
        assert!(text.contains("first error"));
        assert!(text.contains("second error"));

        let _ = fs::remove_dir_all(&dir);
    }
}
