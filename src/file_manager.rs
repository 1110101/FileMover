//! Move rules, the delayed move queue with retry handling and folder observers.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use notify::event::{EventKind, ModifyKind, RenameMode};
use notify::{RecommendedWatcher, RecursiveMode, Watcher};

pub type LogFn = Arc<dyn Fn(&str) + Send + Sync>;

pub fn noop_log() -> LogFn {
    Arc::new(|_| {})
}

pub const TEMP_DOWNLOAD_SUFFIXES: [&str; 5] =
    [".part", ".crdownload", ".download", ".partial", ".tmp"];

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Normalizes a file extension to lowercase with a leading dot, stripping wildcards.
pub fn normalize_extension(ext: &str) -> String {
    let clean = ext.trim().to_lowercase();
    let clean = clean.trim_start_matches('*').trim();
    if clean.is_empty() || clean.starts_with('.') {
        clean.to_string()
    } else {
        format!(".{clean}")
    }
}

/// Absolute path without a trailing separator, so equal folders compare equal.
pub fn abs_path(path: impl AsRef<Path>) -> PathBuf {
    let path = path.as_ref();
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let text = absolute.to_string_lossy();
    let trimmed = text.trim_end_matches(['\\', '/']);
    // A bare drive such as "C:" means the current directory of that drive, so roots keep their separator
    if trimmed.len() < text.len() && !trimmed.ends_with(':') && !trimmed.is_empty() {
        PathBuf::from(trimmed)
    } else {
        absolute
    }
}

fn folder_key(path: impl AsRef<Path>) -> String {
    abs_path(path).to_string_lossy().to_lowercase()
}

/// Compares folder paths the way Windows does, ignoring case and separators.
pub fn is_same_folder(first: impl AsRef<Path>, second: impl AsRef<Path>) -> bool {
    folder_key(first) == folder_key(second)
}

/// Detects a browser placeholder whose payload is still written to a sibling temp file.
pub fn is_download_in_progress(file_path: &Path) -> bool {
    TEMP_DOWNLOAD_SUFFIXES.iter().any(|suffix| {
        let mut sibling = OsString::from(file_path.as_os_str());
        sibling.push(suffix);
        Path::new(&sibling).exists()
    })
}

/// Returns a non-colliding path in the target folder by appending an index.
pub fn resolve_collision_path(target_folder: &Path, filename: &str) -> PathBuf {
    let direct = target_folder.join(filename);
    if !direct.exists() {
        return direct;
    }

    let name = Path::new(filename);
    let stem = name
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| filename.to_string());
    let ext = name
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();

    (1u32..)
        .map(|counter| target_folder.join(format!("{stem} ({counter}){ext}")))
        .find(|candidate| !candidate.exists())
        .expect("an unused file name exists")
}

fn file_name_of(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Checks that no other process holds the file in a way that blocks moving it.
pub fn is_file_unlocked(path: &Path) -> bool {
    if !path.exists() {
        return false;
    }
    match OpenOptions::new().read(true).write(true).open(path) {
        Ok(_) => true,
        // Read-only files refuse write access but can still be moved
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => fs::File::open(path).is_ok(),
        Err(_) => false,
    }
}

/// Moves a file, falling back to copy and delete when source and target are on different volumes.
pub fn move_path(src: &Path, dst: &Path) -> io::Result<()> {
    match fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::CrossesDevices => copy_then_remove(src, dst),
        Err(e) => Err(e),
    }
}

pub fn copy_then_remove(src: &Path, dst: &Path) -> io::Result<()> {
    fs::copy(src, dst)?;
    let removed = fs::remove_file(src).or_else(|e| {
        if e.kind() != io::ErrorKind::PermissionDenied {
            return Err(e);
        }
        let mut permissions = fs::metadata(src)?.permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        fs::set_permissions(src, permissions)?;
        fs::remove_file(src)
    });
    if removed.is_err() {
        // Without this the file would exist twice and be copied again on every retry
        let _ = fs::remove_file(dst);
    }
    removed
}

pub struct MoveRule {
    pub source_folder: PathBuf,
    pub target_folder: PathBuf,
    pub extensions: Vec<String>,
    log: LogFn,
}

impl MoveRule {
    pub fn new<S: AsRef<str>>(
        source_folder: impl AsRef<Path>,
        target_folder: impl AsRef<Path>,
        extensions: &[S],
        log: LogFn,
    ) -> Self {
        Self {
            source_folder: abs_path(source_folder),
            target_folder: abs_path(target_folder),
            extensions: extensions
                .iter()
                .map(|ext| normalize_extension(ext.as_ref()))
                .filter(|ext| !ext.is_empty())
                .collect(),
            log,
        }
    }

    pub fn source_display(&self) -> String {
        self.source_folder.to_string_lossy().into_owned()
    }

    pub fn target_display(&self) -> String {
        self.target_folder.to_string_lossy().into_owned()
    }

    pub fn matches_filename(&self, filename: &str) -> bool {
        let lower = filename.to_lowercase();
        self.extensions.iter().any(|ext| lower.ends_with(ext))
    }

    /// Moves a single file according to this rule with lock check and collision handling.
    pub fn move_file(&self, src_path: &Path, filename: &str) -> bool {
        let log = &self.log;

        if !src_path.exists() {
            log(&format!("File no longer exists: {filename}"));
            return false;
        }
        if is_same_folder(&self.source_folder, &self.target_folder) {
            log(&format!(
                "Skipped (source and target are identical): {filename}"
            ));
            return false;
        }
        if !self.matches_filename(filename) {
            return false;
        }

        let target = self.target_display();
        let result = (|| -> io::Result<Option<String>> {
            if !self.target_folder.exists() {
                fs::create_dir_all(&self.target_folder)?;
                log(&format!("Created folder: {target}"));
            }
            if !is_file_unlocked(src_path) {
                log(&format!("Skipped (file locked): {filename}"));
                return Ok(None);
            }
            let dst_path = resolve_collision_path(&self.target_folder, filename);
            move_path(src_path, &dst_path)?;
            Ok(Some(file_name_of(&dst_path)))
        })();

        match result {
            Ok(Some(final_name)) if final_name != filename => {
                log(&format!(
                    "Moved with rename: {filename} -> {target} as {final_name}"
                ));
                true
            }
            Ok(Some(_)) => {
                log(&format!("Moved: {filename} -> {target}"));
                true
            }
            Ok(None) => false,
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                log(&format!("Permission error: {filename} - {e}"));
                false
            }
            Err(e) => {
                log(&format!("Error moving {filename}: {e}"));
                false
            }
        }
    }
}

impl PartialEq for MoveRule {
    fn eq(&self, other: &Self) -> bool {
        let sorted = |extensions: &[String]| {
            let mut sorted = extensions.to_vec();
            sorted.sort();
            sorted
        };
        folder_key(&self.source_folder) == folder_key(&other.source_folder)
            && folder_key(&self.target_folder) == folder_key(&other.target_folder)
            && sorted(&self.extensions) == sorted(&other.extensions)
    }
}

impl Eq for MoveRule {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueStatus {
    pub filename: String,
    pub remaining_seconds: u64,
    pub target_folder: String,
    pub retries: u32,
}

struct QueueEntry {
    id: u64,
    deadline: Instant,
    rule: Arc<MoveRule>,
    retries: u32,
    processing: bool,
}

struct QueueState {
    entries: HashMap<PathBuf, QueueEntry>,
    delay_minutes: u32,
    shutdown: bool,
}

impl QueueState {
    fn delay(&self) -> Duration {
        Duration::from_secs(u64::from(self.delay_minutes) * 60)
    }
}

struct QueueShared {
    state: Mutex<QueueState>,
    wakeup: Condvar,
    log: LogFn,
    max_retries: u32,
    retry_delay: Duration,
    next_id: AtomicU64,
}

/// Holds files until their wait time expired and retries moves of locked files.
/// A single worker thread processes due entries one after another.
pub struct FileQueueManager {
    shared: Arc<QueueShared>,
    worker: Option<JoinHandle<()>>,
}

impl FileQueueManager {
    pub const DEFAULT_MAX_RETRIES: u32 = 3;
    pub const DEFAULT_RETRY_DELAY: Duration = Duration::from_secs(15);

    pub fn new(delay_minutes: u32, log: LogFn) -> Self {
        Self::with_retry(
            delay_minutes,
            log,
            Self::DEFAULT_MAX_RETRIES,
            Self::DEFAULT_RETRY_DELAY,
        )
    }

    pub fn with_retry(
        delay_minutes: u32,
        log: LogFn,
        max_retries: u32,
        retry_delay: Duration,
    ) -> Self {
        let shared = Arc::new(QueueShared {
            state: Mutex::new(QueueState {
                entries: HashMap::new(),
                delay_minutes,
                shutdown: false,
            }),
            wakeup: Condvar::new(),
            log,
            max_retries,
            retry_delay,
            next_id: AtomicU64::new(0),
        });
        let worker_shared = Arc::clone(&shared);
        let worker = thread::Builder::new()
            .name("filemover-queue".into())
            .spawn(move || worker_shared.run())
            .expect("failed to start queue worker thread");
        Self {
            shared,
            worker: Some(worker),
        }
    }

    pub fn log(&self, message: &str) {
        (self.shared.log)(message);
    }

    pub fn add_file(&self, file_path: &Path, rule: Arc<MoveRule>) {
        let path = abs_path(file_path);
        let delay_minutes;
        {
            let mut state = lock(&self.shared.state);
            let deadline = Instant::now() + state.delay();
            delay_minutes = state.delay_minutes;

            if let Some(existing) = state.entries.get_mut(&path) {
                // Further writes restart the wait so a file is only moved once it stays quiet
                if existing.retries == 0 {
                    existing.deadline = deadline;
                    existing.rule = rule;
                    self.shared.wakeup.notify_all();
                }
                return;
            }

            let id = self.shared.next_id.fetch_add(1, Ordering::Relaxed);
            state.entries.insert(
                path.clone(),
                QueueEntry {
                    id,
                    deadline,
                    rule,
                    retries: 0,
                    processing: false,
                },
            );
            self.shared.wakeup.notify_all();
        }
        self.log(&format!(
            "Queued: {} (will move in {delay_minutes} min)",
            file_name_of(&path)
        ));
    }

    /// Cancels pending moves that belong to a rule which is being removed.
    pub fn remove_rule_entries(&self, rule: &Arc<MoveRule>) {
        lock(&self.shared.state)
            .entries
            .retain(|_, entry| !Arc::ptr_eq(&entry.rule, rule));
    }

    pub fn get_queue_status(&self) -> Vec<QueueStatus> {
        let state = lock(&self.shared.state);
        let now = Instant::now();
        let mut status: Vec<QueueStatus> = state
            .entries
            .iter()
            .map(|(path, entry)| QueueStatus {
                filename: file_name_of(path),
                remaining_seconds: entry.deadline.saturating_duration_since(now).as_secs(),
                target_folder: entry.rule.target_display(),
                retries: entry.retries,
            })
            .collect();
        status.sort_by(|a, b| {
            (a.remaining_seconds, &a.filename).cmp(&(b.remaining_seconds, &b.filename))
        });
        status
    }

    /// Changes the wait time for files queued from now on.
    pub fn update_delay(&self, delay_minutes: u32) {
        lock(&self.shared.state).delay_minutes = delay_minutes;
    }

    pub fn clear_queue(&self) {
        lock(&self.shared.state).entries.clear();
    }
}

impl Drop for FileQueueManager {
    fn drop(&mut self) {
        {
            let mut state = lock(&self.shared.state);
            state.shutdown = true;
            state.entries.clear();
        }
        self.shared.wakeup.notify_all();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl QueueShared {
    fn run(&self) {
        let mut state = lock(&self.state);
        loop {
            if state.shutdown {
                return;
            }
            let now = Instant::now();
            let pending = || state.entries.iter().filter(|(_, entry)| !entry.processing);
            let next = pending()
                .min_by_key(|(_, entry)| entry.deadline)
                .map(|(path, entry)| (path.clone(), entry.id, entry.deadline));

            match next {
                Some((path, id, deadline)) if deadline <= now => {
                    let entry = state.entries.get_mut(&path).expect("entry was just found");
                    entry.processing = true;
                    let rule = Arc::clone(&entry.rule);
                    drop(state);
                    self.process(&path, id, &rule);
                    state = lock(&self.state);
                }
                Some((_, _, deadline)) => {
                    state = self
                        .wakeup
                        .wait_timeout(state, deadline - now)
                        .unwrap_or_else(|e| e.into_inner())
                        .0;
                }
                None => {
                    state = self.wakeup.wait(state).unwrap_or_else(|e| e.into_inner());
                }
            }
        }
    }

    fn process(&self, path: &Path, id: u64, rule: &MoveRule) {
        let filename = file_name_of(path);

        if !path.exists() {
            lock(&self.state).entries.remove(path);
            (self.log)(&format!("File no longer exists: {filename}"));
            return;
        }

        if is_download_in_progress(path) {
            let mut state = lock(&self.state);
            let deadline = Instant::now() + state.delay();
            if let Some(entry) = state.entries.get_mut(path).filter(|entry| entry.id == id) {
                entry.deadline = deadline;
                entry.processing = false;
            }
            drop(state);
            (self.log)(&format!("Download still in progress, waiting: {filename}"));
            return;
        }

        if rule.move_file(path, &filename) {
            lock(&self.state).entries.remove(path);
            return;
        }

        let mut state = lock(&self.state);
        // The entry is gone or replaced when its rule was removed or edited meanwhile
        let Some(entry) = state.entries.get_mut(path).filter(|entry| entry.id == id) else {
            return;
        };

        let message = if entry.retries < self.max_retries {
            entry.retries += 1;
            entry.deadline = Instant::now() + self.retry_delay;
            entry.processing = false;
            format!(
                "Retry {}/{} scheduled for {filename} in {}s",
                entry.retries,
                self.max_retries,
                self.retry_delay.as_secs()
            )
        } else {
            state.entries.remove(path);
            format!(
                "Gave up moving {filename} after {} attempts (file locked or inaccessible)",
                self.max_retries
            )
        };
        drop(state);
        (self.log)(&message);
    }
}

type SharedRules = Arc<Mutex<Vec<Arc<MoveRule>>>>;

struct WatchedFolder {
    rules: SharedRules,
    // Dropping the watcher stops observing the folder
    _watcher: Option<RecommendedWatcher>,
}

/// One watcher per source folder that serves every rule of that folder.
pub struct FileObserverManager {
    queue: Arc<FileQueueManager>,
    enabled: Arc<AtomicBool>,
    folders: Mutex<HashMap<String, WatchedFolder>>,
}

impl FileObserverManager {
    pub fn new(queue: Arc<FileQueueManager>, enabled: Arc<AtomicBool>) -> Self {
        Self {
            queue,
            enabled,
            folders: Mutex::new(HashMap::new()),
        }
    }

    /// Adds a rule and starts watching its source folder if nothing watches it yet.
    pub fn add_rule(&self, rule: Arc<MoveRule>) {
        let mut folders = lock(&self.folders);
        let folder = folders
            .entry(folder_key(&rule.source_folder))
            .or_insert_with(|| WatchedFolder {
                rules: Arc::default(),
                _watcher: None,
            });

        {
            let mut rules = lock(&folder.rules);
            if !rules.iter().any(|existing| **existing == *rule) {
                rules.push(Arc::clone(&rule));
            }
        }

        if folder._watcher.is_some() || !rule.source_folder.exists() {
            return;
        }

        match self.start_watcher(&rule.source_folder, Arc::clone(&folder.rules)) {
            Ok(watcher) => folder._watcher = Some(watcher),
            Err(e) => self
                .queue
                .log(&format!("Error watching {}: {e}", rule.source_display())),
        }
    }

    fn start_watcher(
        &self,
        folder: &Path,
        rules: SharedRules,
    ) -> notify::Result<RecommendedWatcher> {
        let queue = Arc::clone(&self.queue);
        let enabled = Arc::clone(&self.enabled);
        let mut watcher =
            notify::recommended_watcher(move |result: notify::Result<notify::Event>| {
                if let Ok(event) = result {
                    if enabled.load(Ordering::Relaxed) {
                        handle_event(&event, &rules, &queue);
                    }
                }
            })?;
        watcher.watch(folder, RecursiveMode::NonRecursive)?;
        Ok(watcher)
    }

    /// Removes a rule and stops watching its folder once no rule is left for it.
    pub fn remove_rule(&self, rule: &MoveRule) {
        let key = folder_key(&rule.source_folder);
        let mut folders = lock(&self.folders);
        let Some(folder) = folders.get(&key) else {
            return;
        };
        let is_empty = {
            let mut rules = lock(&folder.rules);
            rules.retain(|existing| **existing != *rule);
            rules.is_empty()
        };
        if is_empty {
            folders.remove(&key);
        }
    }

    pub fn watched_folder_count(&self) -> usize {
        lock(&self.folders)
            .values()
            .filter(|folder| folder._watcher.is_some())
            .count()
    }

    pub fn stop_all(&self) {
        lock(&self.folders).clear();
    }
}

fn handle_event(event: &notify::Event, rules: &SharedRules, queue: &FileQueueManager) {
    let paths: &[PathBuf] = match event.kind {
        EventKind::Create(_) => &event.paths,
        // The old name of a rename no longer exists
        EventKind::Modify(ModifyKind::Name(RenameMode::From)) => &[],
        // A finished browser download shows up as a rename to the final name
        EventKind::Modify(ModifyKind::Name(RenameMode::Both)) => {
            &event.paths[event.paths.len().saturating_sub(1)..]
        }
        EventKind::Modify(_) | EventKind::Any => &event.paths,
        _ => &[],
    };

    for path in paths {
        if path.is_dir() {
            continue;
        }
        let filename = file_name_of(path);
        let rule = lock(rules)
            .iter()
            .find(|rule| rule.matches_filename(&filename))
            .cloned();
        if let Some(rule) = rule {
            queue.add_file(path, rule);
        }
    }
}
