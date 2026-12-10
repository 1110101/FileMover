//! FileMover - automatic file organizer with system tray integration.

#![windows_subsystem = "windows"]

mod gui;

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use native_windows_gui as nwg;

fn crash_log_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(PathBuf::from))
    {
        candidates.push(dir);
    }
    // An installation under Program Files is not writable without elevation
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        candidates.push(PathBuf::from(local).join("FileMover"));
    }
    candidates.push(std::env::temp_dir());
    candidates
}

fn write_crash_log(details: &str) -> Option<PathBuf> {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default();
    let separator = "=".repeat(80);
    let report = format!(
        "{separator}\nFileMover Crash Report (unix time {seconds})\n{separator}\n\n\
         Version: {}\nExecutable: {}\n\n{details}\n\n",
        env!("CARGO_PKG_VERSION"),
        std::env::current_exe().unwrap_or_default().display(),
    );

    crash_log_candidates().into_iter().find_map(|dir| {
        fs::create_dir_all(&dir).ok()?;
        let path = dir.join("filemover_crash.log");
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .ok()?;
        file.write_all(report.as_bytes()).ok()?;
        Some(path)
    })
}

fn report_fatal(summary: &str, details: &str) {
    let mut message = format!("FileMover encountered an unexpected error:\n\n{summary}");
    if let Some(path) = write_crash_log(details) {
        message.push_str(&format!("\n\nDetails were written to:\n{}", path.display()));
    }
    nwg::error_message("FileMover Error", &message);
}

fn main() {
    std::panic::set_hook(Box::new(|info| {
        let backtrace = std::backtrace::Backtrace::force_capture();
        report_fatal(
            &info.to_string(),
            &format!("{info}\n\nBacktrace:\n{backtrace}"),
        );
        std::process::exit(1);
    }));

    if gui::activate_running_instance() {
        return;
    }

    if let Err(error) = gui::run() {
        report_fatal(&error, &error);
        std::process::exit(1);
    }
}
