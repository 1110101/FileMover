//! Integration tests for the FileMover core. Every test uses an isolated
//! in-memory store or a throwaway registry profile, never the real settings.

use std::fs::{self, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread::sleep;
use std::time::{Duration, Instant};

use filemover::config::{ConfigError, ConfigStore, MemoryStore, RegistryStore, RuleData};
use filemover::file_manager::{
    abs_path, copy_then_remove, is_file_unlocked, is_same_folder, move_into_folder,
    normalize_extension, remove_partial_copies, resolve_collision_path, FileQueueManager, LogFn,
    MoveRule, PARTIAL_COPY_SUFFIX,
};
use filemover::{AppError, FileMoverApp};
use tempfile::TempDir;

struct Fixture {
    _dir: TempDir,
    src1: PathBuf,
    dst1: PathBuf,
    src2: PathBuf,
    dst2: PathBuf,
    store: Arc<MemoryStore>,
    logs: Arc<Mutex<Vec<String>>>,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let folder = |name: &str| {
            let path = dir.path().join(name);
            fs::create_dir_all(&path).unwrap();
            path
        };
        Self {
            src1: folder("source1"),
            dst1: folder("target1"),
            src2: folder("source2"),
            dst2: folder("target2"),
            _dir: dir,
            store: Arc::new(MemoryStore::new()),
            logs: Arc::default(),
        }
    }

    fn log_fn(&self) -> LogFn {
        let logs = Arc::clone(&self.logs);
        Arc::new(move |message| logs.lock().unwrap().push(message.to_string()))
    }

    fn app(&self) -> FileMoverApp {
        FileMoverApp::new(self.store.clone(), self.log_fn()).unwrap()
    }

    fn logged(&self, needle: &str) -> bool {
        self.logs.lock().unwrap().iter().any(|m| m.contains(needle))
    }
}

/// Removes an isolated registry profile even when an assertion fails halfway.
struct ProfileGuard(RegistryStore);

impl ProfileGuard {
    fn new(name: &str) -> Self {
        let profile = format!("cargo-test-{name}-{}", std::process::id());
        let guard = Self(RegistryStore::for_profile(Some(&profile)));
        guard.0.remove_profile().unwrap();
        guard
    }
}

impl Drop for ProfileGuard {
    fn drop(&mut self) {
        let _ = self.0.remove_profile();
    }
}

/// Store whose rule list cannot be written, like a registry key without write access.
struct ReadOnlyRules(MemoryStore);

impl ConfigStore for ReadOnlyRules {
    fn check_access(&self) -> Result<(), String> {
        self.0.check_access()
    }
    fn load_rules(&self) -> Vec<RuleData> {
        self.0.load_rules()
    }
    fn save_rules(&self, _rules: &[RuleData]) -> Result<(), ConfigError> {
        Err(ConfigError("access denied".to_string()))
    }
    fn load_delay(&self) -> u32 {
        self.0.load_delay()
    }
    fn save_delay(&self, delay_minutes: u32) -> Result<(), ConfigError> {
        self.0.save_delay(delay_minutes)
    }
    fn load_auto_move(&self) -> bool {
        self.0.load_auto_move()
    }
    fn save_auto_move(&self, enabled: bool) -> Result<(), ConfigError> {
        self.0.save_auto_move(enabled)
    }
    fn is_autostart_enabled(&self) -> bool {
        self.0.is_autostart_enabled()
    }
    fn enable_autostart(&self) -> Result<(), ConfigError> {
        self.0.enable_autostart()
    }
    fn disable_autostart(&self) -> Result<bool, ConfigError> {
        self.0.disable_autostart()
    }
}

fn s(path: &Path) -> &str {
    path.to_str().unwrap()
}

fn write(path: &Path, content: &str) {
    fs::write(path, content).unwrap();
}

fn wait_for(timeout: Duration, condition: impl Fn() -> bool) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if condition() {
            return true;
        }
        sleep(Duration::from_millis(25));
    }
    condition()
}

#[test]
fn extension_normalization() {
    assert_eq!(normalize_extension("*.pdf"), ".pdf");
    assert_eq!(normalize_extension("*pdf"), ".pdf");
    assert_eq!(normalize_extension(".PDF"), ".pdf");
    assert_eq!(normalize_extension("  jpg  "), ".jpg");
    assert_eq!(normalize_extension(""), "");
    assert_eq!(normalize_extension("*"), "");
}

#[test]
fn folder_comparison_ignores_case_and_separators() {
    let f = Fixture::new();
    let upper = s(&f.src1).to_uppercase();
    let trailing = format!("{}\\", s(&f.src1));
    let forward = s(&f.src1).replace('\\', "/");
    assert!(is_same_folder(&f.src1, &upper));
    assert!(is_same_folder(&f.src1, &trailing));
    assert!(is_same_folder(&f.src1, &forward));
    assert!(is_same_folder(&f.src1, f.src1.join("..").join("source1")));
    assert!(!is_same_folder(&f.src1, &f.src2));
    assert_eq!(abs_path(&trailing), f.src1);
    assert_eq!(abs_path("C:\\"), PathBuf::from("C:\\"));
}

#[test]
fn collision_path_resolution() {
    let f = Fixture::new();
    write(&f.dst1.join("document.pdf"), "existing");

    let second = resolve_collision_path(&f.dst1, "document.pdf");
    assert_eq!(second.file_name().unwrap(), "document (1).pdf");
    write(&second, "second");

    let third = resolve_collision_path(&f.dst1, "document.pdf");
    assert_eq!(third.file_name().unwrap(), "document (2).pdf");

    write(&f.dst1.join("archive.tar.gz"), "existing");
    let archive = resolve_collision_path(&f.dst1, "archive.tar.gz");
    assert_eq!(archive.file_name().unwrap(), "archive.tar (1).gz");

    write(&f.dst1.join("README"), "existing");
    let plain = resolve_collision_path(&f.dst1, "README");
    assert_eq!(plain.file_name().unwrap(), "README (1)");
}

#[test]
fn end_to_end_file_moving_workflow() {
    let f = Fixture::new();
    let app = f.app();
    app.add_rule(s(&f.src1), s(&f.dst1), &["*.pdf", ".jpg"])
        .unwrap();

    let rules = app.get_all_rules();
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].extensions, [".pdf", ".jpg"]);

    let pdf = f.src1.join("invoice.pdf");
    let jpg = f.src1.join("photo.jpg");
    let txt = f.src1.join("notes.txt");
    for path in [&pdf, &jpg, &txt] {
        write(path, "content");
    }

    let dry = app.move_now(true).unwrap();
    assert_eq!((dry.found, dry.moved), (2, 0));
    assert!(pdf.exists() && jpg.exists() && txt.exists());
    assert!(f.logged("[Dry Run] Would move: invoice.pdf"));

    let real = app.move_now(false).unwrap();
    assert_eq!((real.found, real.moved), (2, 2));
    assert!(!pdf.exists() && !jpg.exists());
    assert!(f.dst1.join("invoice.pdf").exists());
    assert!(f.dst1.join("photo.jpg").exists());
    assert!(txt.exists());
    app.shutdown();
}

#[test]
fn multiple_rules_same_source_folder() {
    let f = Fixture::new();
    let app = f.app();
    app.add_rule(s(&f.src1), s(&f.dst1), &[".pdf"]).unwrap();
    app.add_rule(s(&f.src1), s(&f.dst2), &[".png"]).unwrap();
    assert_eq!(app.get_all_rules().len(), 2);
    assert_eq!(app.watched_folder_count(), 1);

    write(&f.src1.join("document.pdf"), "pdf data");
    write(&f.src1.join("screenshot.png"), "png data");
    app.move_now(false);

    assert!(f.dst1.join("document.pdf").exists());
    assert!(f.dst2.join("screenshot.png").exists());
    app.shutdown();
}

#[test]
fn watcher_serves_every_rule_of_a_folder() {
    let f = Fixture::new();
    let app = f.app();
    app.update_delay(0).unwrap();
    app.add_rule(s(&f.src1), s(&f.dst1), &[".pdf"]).unwrap();
    app.add_rule(s(&f.src1), s(&f.dst2), &[".png"]).unwrap();
    sleep(Duration::from_millis(200));

    write(&f.src1.join("document.pdf"), "pdf data");
    write(&f.src1.join("screenshot.png"), "png data");
    write(&f.src1.join("notes.txt"), "text");

    let moved = wait_for(Duration::from_secs(5), || {
        f.dst1.join("document.pdf").exists() && f.dst2.join("screenshot.png").exists()
    });
    assert!(moved, "logs: {:?}", f.logs.lock().unwrap());
    assert!(f.src1.join("notes.txt").exists());
    app.shutdown();
}

#[test]
fn browser_download_rename_handling() {
    let f = Fixture::new();
    let app = f.app();
    app.update_delay(0).unwrap();
    app.add_rule(s(&f.src1), s(&f.dst1), &[".zip"]).unwrap();
    sleep(Duration::from_millis(200));

    let partial = f.src1.join("archive.zip.crdownload");
    write(&partial, "zip download data");
    sleep(Duration::from_millis(200));
    assert!(partial.exists());
    fs::rename(&partial, f.src1.join("archive.zip")).unwrap();

    let moved_file = f.dst1.join("archive.zip");
    let moved = wait_for(Duration::from_secs(5), || moved_file.exists());
    assert!(moved, "logs: {:?}", f.logs.lock().unwrap());
    assert_eq!(fs::read_to_string(moved_file).unwrap(), "zip download data");
    app.shutdown();
}

#[test]
fn placeholder_waits_while_download_temp_file_exists() {
    let f = Fixture::new();
    let queue = FileQueueManager::new(0, f.log_fn());
    let rule = Arc::new(MoveRule::new(&f.src1, &f.dst1, &[".iso"], f.log_fn()));

    let placeholder = f.src1.join("image.iso");
    write(&placeholder, "");
    write(&f.src1.join("image.iso.part"), "payload");
    queue.add_file(&placeholder, rule);

    assert!(wait_for(Duration::from_secs(3), || f
        .logged("Download still in progress, waiting: image.iso")));
    assert!(placeholder.exists());
    assert_eq!(queue.get_queue_status().len(), 1);
}

#[test]
fn auto_move_off_ignores_new_files() {
    let f = Fixture::new();
    let app = f.app();
    app.update_delay(0).unwrap();
    app.add_rule(s(&f.src1), s(&f.dst1), &[".pdf"]).unwrap();
    assert!(!app.toggle_auto_move().unwrap());
    sleep(Duration::from_millis(200));

    write(&f.src1.join("ignored.pdf"), "content");
    sleep(Duration::from_millis(700));
    assert!(f.src1.join("ignored.pdf").exists());
    assert!(app.get_queue_status().is_empty());

    // The same watcher must react again, otherwise the checks above prove nothing
    assert!(app.toggle_auto_move().unwrap());
    write(&f.src1.join("seen.pdf"), "content");
    assert!(wait_for(Duration::from_secs(5), || f
        .dst1
        .join("seen.pdf")
        .exists()));
    app.shutdown();
}

#[test]
fn destination_collision_renaming() {
    let f = Fixture::new();
    let app = f.app();
    app.add_rule(s(&f.src1), s(&f.dst1), &[".pdf"]).unwrap();

    let existing = f.dst1.join("report.pdf");
    write(&existing, "original");
    write(&f.src1.join("report.pdf"), "updated");
    app.move_now(false);

    assert_eq!(fs::read_to_string(&existing).unwrap(), "original");
    let renamed = f.dst1.join("report (1).pdf");
    assert_eq!(fs::read_to_string(renamed).unwrap(), "updated");
    assert!(f.logged("Moved with rename: report.pdf"));
    app.shutdown();
}

#[test]
fn persistence_and_reload() {
    let f = Fixture::new();
    let app1 = f.app();
    app1.add_rule(s(&f.src1), s(&f.dst1), &[".docx"]).unwrap();
    app1.update_delay(15).unwrap();
    app1.toggle_auto_move().unwrap();
    app1.shutdown();
    drop(app1);

    let app2 = f.app();
    assert_eq!(app2.delay_minutes(), 15);
    assert!(!app2.is_auto_move_enabled());
    assert_eq!(
        app2.get_all_rules(),
        [RuleData {
            source_folder: s(&f.src1).to_string(),
            target_folder: s(&f.dst1).to_string(),
            extensions: vec![".docx".to_string()],
        }]
    );
    assert_eq!(app2.watched_folder_count(), 1);
    app2.shutdown();
}

#[test]
fn rule_removal_and_observer_cleanup() {
    let f = Fixture::new();
    let app = f.app();
    app.add_rule(s(&f.src1), s(&f.dst1), &[".pdf"]).unwrap();
    app.add_rule(s(&f.src2), s(&f.dst2), &[".jpg"]).unwrap();
    assert_eq!(app.rule_count(), 2);
    assert_eq!(app.watched_folder_count(), 2);

    assert!(app.remove_rule(0).unwrap());
    assert!(!app.remove_rule(7).unwrap());
    assert_eq!(app.rule_count(), 1);
    assert_eq!(app.watched_folder_count(), 1);
    assert_eq!(app.get_rule(0).unwrap().source_folder, s(&f.src2));

    let saved = f.store.load_rules();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].source_folder, s(&f.src2));
    app.shutdown();
}

#[test]
fn rule_validation_rejects_bad_rules() {
    let f = Fixture::new();
    let app = f.app();

    let identical = app.add_rule(s(&f.src1), s(&f.src1), &[".pdf"]).unwrap_err();
    assert_eq!(identical, AppError::IdenticalFolders);
    assert!(identical.to_string().contains("cannot be identical"));

    let upper = s(&f.src1).to_uppercase();
    assert_eq!(
        app.add_rule(s(&f.src1), &upper, &[".pdf"]).unwrap_err(),
        AppError::IdenticalFolders
    );
    assert_eq!(
        app.add_rule(s(&f.src1), s(&f.dst1), &["*", " "])
            .unwrap_err(),
        AppError::NoExtensions
    );

    app.add_rule(s(&f.src1), s(&f.dst1), &[".pdf", ".jpg"])
        .unwrap();
    assert_eq!(
        app.add_rule(s(&f.src1), s(&f.dst1), &["JPG", "*.pdf"])
            .unwrap_err(),
        AppError::DuplicateRule
    );
    assert_eq!(app.rule_count(), 1);
    app.shutdown();
}

#[test]
fn failed_edit_keeps_the_original_rule() {
    let f = Fixture::new();
    let app = f.app();
    app.add_rule(s(&f.src1), s(&f.dst1), &[".pdf"]).unwrap();
    app.add_rule(s(&f.src2), s(&f.dst2), &[".jpg"]).unwrap();
    let before = app.get_all_rules();

    assert_eq!(
        app.update_rule(0, s(&f.src1), s(&f.src1), &[".pdf"])
            .unwrap_err(),
        AppError::IdenticalFolders
    );
    assert_eq!(
        app.update_rule(0, s(&f.src2), s(&f.dst2), &[".jpg"])
            .unwrap_err(),
        AppError::DuplicateRule
    );
    assert_eq!(
        app.update_rule(5, s(&f.src1), s(&f.dst1), &[".pdf"])
            .unwrap_err(),
        AppError::IndexOutOfRange
    );
    assert_eq!(app.get_all_rules(), before);
    assert_eq!(f.store.load_rules(), before);

    // Saving a rule unchanged must not count as a duplicate of itself
    app.update_rule(0, s(&f.src1), s(&f.dst1), &[".pdf"])
        .unwrap();
    app.update_rule(0, s(&f.src1), s(&f.dst2), &["png"])
        .unwrap();
    assert_eq!(app.get_rule(0).unwrap().target_folder, s(&f.dst2));
    assert_eq!(app.get_rule(0).unwrap().extensions, [".png"]);
    assert_eq!(f.store.load_rules(), app.get_all_rules());

    write(&f.src1.join("old.pdf"), "pdf");
    write(&f.src1.join("new.png"), "png");
    app.move_now(false);
    assert!(f.src1.join("old.pdf").exists());
    assert!(f.dst2.join("new.png").exists());
    app.shutdown();
}

#[test]
fn auto_move_toggle() {
    let f = Fixture::new();
    let app = f.app();
    assert!(app.is_auto_move_enabled());
    assert!(!app.toggle_auto_move().unwrap());
    assert!(!app.is_auto_move_enabled());
    assert!(!f.store.load_auto_move());
    assert!(app.toggle_auto_move().unwrap());
    assert!(f.store.load_auto_move());
    app.shutdown();
}

#[test]
fn autostart_toggle() {
    let f = Fixture::new();
    let app = f.app();
    assert!(!app.is_autostart_enabled());
    assert!(app.toggle_autostart());
    assert!(app.is_autostart_enabled());
    assert!(!app.toggle_autostart());
    assert!(!app.is_autostart_enabled());
    app.shutdown();
}

#[test]
fn retry_on_locked_file_then_give_up() {
    let f = Fixture::new();
    let rule = Arc::new(MoveRule::new(&f.src1, &f.dst1, &[".pdf"], f.log_fn()));
    let file = f.src1.join("locked.pdf");
    write(&file, "content");

    let exclusive = OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&file)
        .unwrap();
    assert!(!is_file_unlocked(&file));

    let queue = FileQueueManager::with_retry(0, f.log_fn(), 2, Duration::from_millis(400));
    queue.add_file(&file, Arc::clone(&rule));

    assert!(wait_for(Duration::from_secs(3), || {
        queue.get_queue_status().first().map(|entry| entry.retries) == Some(1)
    }));
    assert!(f.logged("Skipped (file locked): locked.pdf"));
    assert!(f.logged("Retry 1/2 scheduled for locked.pdf"));

    assert!(wait_for(Duration::from_secs(5), || f
        .logged("Gave up moving locked.pdf after 2 attempts")));
    assert!(queue.get_queue_status().is_empty());
    assert!(file.exists());
    drop(exclusive);
}

#[test]
fn locked_file_is_moved_once_released() {
    let f = Fixture::new();
    let rule = Arc::new(MoveRule::new(&f.src1, &f.dst1, &[".pdf"], f.log_fn()));
    let file = f.src1.join("busy.pdf");
    write(&file, "content");

    let exclusive = OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&file)
        .unwrap();
    let queue = FileQueueManager::with_retry(0, f.log_fn(), 3, Duration::from_millis(300));
    queue.add_file(&file, rule);
    assert!(wait_for(Duration::from_secs(3), || f.logged("Retry 1/3")));
    drop(exclusive);

    assert!(wait_for(Duration::from_secs(5), || f
        .dst1
        .join("busy.pdf")
        .exists()));
    assert!(queue.get_queue_status().is_empty());
}

#[test]
fn removing_a_rule_cancels_its_pending_moves() {
    let f = Fixture::new();
    let app = f.app();
    app.update_delay(30).unwrap();
    app.add_rule(s(&f.src1), s(&f.dst1), &[".pdf"]).unwrap();
    app.add_rule(s(&f.src2), s(&f.dst2), &[".jpg"]).unwrap();
    sleep(Duration::from_millis(200));

    write(&f.src1.join("pending.pdf"), "content");
    write(&f.src2.join("pending.jpg"), "content");
    assert!(wait_for(Duration::from_secs(5), || app
        .get_queue_status()
        .len()
        == 2));

    let status = app.get_queue_status();
    assert!(status.iter().all(|entry| entry.remaining_seconds > 29 * 60));
    assert!(f.logged("Queued: pending.pdf (will move in 30 min)"));

    app.remove_rule(0).unwrap();
    let status = app.get_queue_status();
    assert_eq!(status.len(), 1);
    assert_eq!(status[0].filename, "pending.jpg");
    assert_eq!(status[0].target_folder, s(&f.dst2));

    app.update_rule(0, s(&f.src2), s(&f.dst1), &[".jpg"])
        .unwrap();
    assert!(app.get_queue_status().is_empty());
    assert!(f.src1.join("pending.pdf").exists());
    app.shutdown();
}

#[test]
fn subfolder_targets_like_user_setup() {
    let f = Fixture::new();
    let app = f.app();
    let zip_target = f.src1.join("ZIP");
    let media_target = f.src1.join("Media");
    app.add_rule(s(&f.src1), s(&zip_target), &["zip"]).unwrap();
    app.add_rule(s(&f.src1), s(&media_target), &["jpg", "png"])
        .unwrap();

    write(&f.src1.join("archive.zip"), "zip data");
    write(&f.src1.join("photo.jpg"), "jpg data");
    app.move_now(false);

    assert!(zip_target.join("archive.zip").exists());
    assert!(media_target.join("photo.jpg").exists());
    assert!(f.logged("Created folder:"));

    // Files already inside a target subfolder are not picked up again
    let again = app.move_now(false).unwrap();
    assert_eq!((again.found, again.moved), (0, 0));
    app.shutdown();
}

#[test]
fn case_insensitive_extension_matching() {
    let f = Fixture::new();
    let rule = MoveRule::new(&f.src1, &f.dst1, &[".PDF"], f.log_fn());
    assert!(rule.matches_filename("DOCUMENT.PDF"));
    assert!(rule.matches_filename("document.pdf"));
    assert!(rule.matches_filename("Invoice.Pdf"));
    assert!(!rule.matches_filename("document.pdf.txt"));
}

#[test]
fn read_only_file_handling() {
    let f = Fixture::new();
    let file = f.src1.join("readonly.pdf");
    write(&file, "readonly content");
    let mut permissions = fs::metadata(&file).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&file, permissions).unwrap();

    let rule = MoveRule::new(&f.src1, &f.dst1, &[".pdf"], f.log_fn());
    assert!(is_file_unlocked(&file));
    assert!(rule.move_file(&file, "readonly.pdf"));

    let moved = f.dst1.join("readonly.pdf");
    assert!(moved.exists());
    let mut permissions = fs::metadata(&moved).unwrap().permissions();
    assert!(permissions.readonly());
    #[allow(clippy::permissions_set_readonly_false)]
    permissions.set_readonly(false);
    fs::set_permissions(&moved, permissions).unwrap();
}

#[test]
fn cross_volume_fallback_copies_then_removes() {
    let f = Fixture::new();
    let src = f.src1.join("big.bin");
    let dst = f.dst1.join("big.bin");
    write(&src, "payload");
    write(
        &f.dst1.join(format!("stale.bin.1-0{PARTIAL_COPY_SUFFIX}")),
        "half",
    );
    remove_partial_copies(&f.dst1);
    assert_eq!(fs::read_dir(&f.dst1).unwrap().count(), 0);
    let mut permissions = fs::metadata(&src).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&src, permissions).unwrap();

    assert_eq!(copy_then_remove(&src, &f.dst1, "big.bin").unwrap(), dst);
    assert!(!src.exists());
    assert_eq!(fs::read_to_string(&dst).unwrap(), "payload");

    write(&src, "second");
    let renamed = copy_then_remove(&src, &f.dst1, "big.bin").unwrap();
    assert_eq!(renamed, f.dst1.join("big (1).bin"));
    assert_eq!(fs::read_to_string(&dst).unwrap(), "payload");
    assert_eq!(fs::read_to_string(&renamed).unwrap(), "second");
    assert_eq!(fs::read_dir(&f.dst1).unwrap().count(), 2);

    let mut permissions = fs::metadata(&dst).unwrap().permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    permissions.set_readonly(false);
    fs::set_permissions(&dst, permissions).unwrap();
}

#[test]
fn concurrent_moves_never_overwrite_each_other() {
    let f = Fixture::new();
    let workers: Vec<_> = (0..8)
        .map(|i| {
            let folder = f.src1.join(format!("batch{i}"));
            fs::create_dir_all(&folder).unwrap();
            let src = folder.join("same.txt");
            write(&src, &format!("content {i}"));
            let target = f.dst1.clone();
            std::thread::spawn(move || move_into_folder(&src, &target, "same.txt").unwrap())
        })
        .collect();

    let mut contents: Vec<String> = workers
        .into_iter()
        .map(|worker| fs::read_to_string(worker.join().unwrap()).unwrap())
        .collect();
    contents.sort();
    let expected: Vec<String> = (0..8).map(|i| format!("content {i}")).collect();
    assert_eq!(contents, expected);
    assert_eq!(fs::read_dir(&f.dst1).unwrap().count(), 8);
}

#[test]
fn failed_save_leaves_rules_unchanged() {
    let f = Fixture::new();
    let store = ReadOnlyRules(MemoryStore::new());
    store
        .0
        .save_rules(&[RuleData {
            source_folder: s(&f.src1).to_string(),
            target_folder: s(&f.dst1).to_string(),
            extensions: vec![".pdf".to_string()],
        }])
        .unwrap();
    let app = FileMoverApp::new(Arc::new(store), f.log_fn()).unwrap();

    assert!(app.add_rule(s(&f.src2), s(&f.dst2), &[".zip"]).is_err());
    assert!(app
        .update_rule(0, s(&f.src2), s(&f.dst2), &[".zip"])
        .is_err());
    assert!(app.remove_rule(0).is_err());

    assert_eq!(app.rule_count(), 1);
    assert_eq!(app.get_rule(0).unwrap().source_folder, s(&f.src1));
    assert_eq!(app.watched_folder_count(), 1);
    app.shutdown();
}

#[test]
fn source_folder_that_appears_later_is_watched() {
    let f = Fixture::new();
    let late = f.src1.join("network-share");
    let app = f.app();
    app.update_delay(0).unwrap();
    app.add_rule(s(&late), s(&f.dst1), &[".pdf"]).unwrap();
    assert_eq!(app.watched_folder_count(), 0);

    fs::create_dir_all(&late).unwrap();
    app.refresh_watchers();
    assert_eq!(app.watched_folder_count(), 1);
    assert!(f.logged("Watching folder"));

    write(&late.join("late.pdf"), "content");
    assert!(wait_for(Duration::from_secs(5), || f
        .dst1
        .join("late.pdf")
        .exists()));
    app.shutdown();
}

#[test]
fn missing_source_folder_is_skipped() {
    let f = Fixture::new();
    let missing = f.src1.join("does-not-exist");
    f.store
        .save_rules(&[RuleData {
            source_folder: s(&missing).to_string(),
            target_folder: s(&f.dst1).to_string(),
            extensions: vec![".pdf".to_string()],
        }])
        .unwrap();

    let app = f.app();
    assert_eq!(app.rule_count(), 1);
    assert_eq!(app.watched_folder_count(), 0);
    let summary = app.move_now(false).unwrap();
    assert_eq!((summary.found, summary.moved), (0, 0));
    app.shutdown();
}

#[test]
fn registry_store_roundtrip_in_isolated_profile() {
    let guard = ProfileGuard::new("roundtrip");
    let store = &guard.0;
    let profile = format!("cargo-test-roundtrip-{}", std::process::id());
    assert_eq!(
        store.config_key(),
        format!(r"Software\FileMover-{profile}\Config")
    );

    store.check_access().unwrap();
    assert!(store.load_rules().is_empty());
    assert_eq!(store.load_delay(), 5);
    assert!(store.load_auto_move());
    assert!(!store.is_autostart_enabled());

    let rules = vec![RuleData {
        source_folder: r"C:\Users\Jürgen\Downloads".to_string(),
        target_folder: r"D:\Ablage\PDF".to_string(),
        extensions: vec![".pdf".to_string(), ".docx".to_string()],
    }];
    store.save_rules(&rules).unwrap();
    store.save_delay(12).unwrap();
    store.save_auto_move(false).unwrap();

    let reloaded = RegistryStore::for_profile(Some(&profile));
    assert_eq!(reloaded.load_rules(), rules);
    assert_eq!(reloaded.load_delay(), 12);
    assert!(!reloaded.load_auto_move());

    store.enable_autostart().unwrap();
    assert!(store.is_autostart_enabled());
    assert!(store.disable_autostart().unwrap());
    assert!(!store.is_autostart_enabled());
    assert!(!store.disable_autostart().unwrap());

    store.remove_profile().unwrap();
    assert!(store.load_rules().is_empty());
}

#[test]
fn registry_store_reads_rules_written_by_the_python_version() {
    let guard = ProfileGuard::new("legacy");
    let store = &guard.0;

    // json.dumps escapes non-ASCII characters and separates items with ", "
    let legacy = r#"[{"source_folder": "C:\\Users\\J\u00fcrgen\\Downloads", "target_folder": "C:\\Users\\J\u00fcrgen\\Downloads\\ZIP", "extensions": [".zip", ".7z"]}]"#;
    let (key, _) = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .create_subkey(store.config_key())
        .unwrap();
    key.set_value("move_rules", &legacy).unwrap();
    key.set_value("delay_minutes", &7u32).unwrap();
    key.set_value("auto_move_enabled", &0u32).unwrap();

    let rules = store.load_rules();
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].source_folder, r"C:\Users\Jürgen\Downloads");
    assert_eq!(rules[0].extensions, [".zip", ".7z"]);
    assert_eq!(store.load_delay(), 7);
    assert!(!store.load_auto_move());

    assert!(key.get_value::<String, _>("move_rules_backup").is_err());

    // One unreadable entry must not cost the readable ones, and nothing is lost for good
    let damaged =
        r#"[{"source_folder": "C:\\In", "target_folder": "C:\\Out", "extensions": [".zip"]}, 42]"#;
    key.set_value("move_rules", &damaged).unwrap();
    assert_eq!(store.load_rules().len(), 1);
    assert_eq!(
        key.get_value::<String, _>("move_rules_backup").unwrap(),
        damaged
    );

    key.set_value("move_rules", &"not json").unwrap();
    assert!(store.load_rules().is_empty());
    assert_eq!(
        key.get_value::<String, _>("move_rules_backup").unwrap(),
        "not json"
    );
}

#[test]
fn production_profile_cannot_be_removed() {
    assert!(RegistryStore::new().remove_profile().is_err());
    assert!(RegistryStore::for_profile(Some("  "))
        .remove_profile()
        .is_err());
    assert_eq!(
        RegistryStore::new().config_key(),
        r"Software\FileMover\Config"
    );
}
