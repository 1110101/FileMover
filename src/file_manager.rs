//! Move rules, the delayed move queue with retry handling and folder observers.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use notify::event::{EventKind, ModifyKind, RenameMode};
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use winapi::um::winbase::MoveFileExW;
use winapi::um::winnt::DELETE;

pub type LogFn = Arc<dyn Fn(&str) + Send + Sync>;

pub fn noop_log() -> LogFn {
    Arc::new(|_| {})
}

pub const TEMP_DOWNLOAD_SUFFIXES: [&str; 5] =
    [".part", ".crdownload", ".download", ".partial", ".tmp"];

/// Suffix of the temporary copy that a move across volumes writes into the target folder.
pub const PARTIAL_COPY_SUFFIX: &str = ".filemover-part";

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

/// The plain target path followed by the indexed alternatives `name (1).ext`, `name (2).ext` and so on.
fn collision_candidates(target_folder: &Path, filename: &str) -> impl Iterator<Item = PathBuf> {
    let name = Path::new(filename);
    let stem = name
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| filename.to_string());
    let ext = name
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    let folder = target_folder.to_path_buf();
    let indexed = (1u32..).map(move |counter| folder.join(format!("{stem} ({counter}){ext}")));

    std::iter::once(target_folder.join(filename)).chain(indexed)
}

/// Returns a non-colliding path in the target folder by appending an index.
pub fn resolve_collision_path(target_folder: &Path, filename: &str) -> PathBuf {
    collision_candidates(target_folder, filename)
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
    // Moving needs delete access, which a program that still works on the file does not share
    path.exists() && OpenOptions::new().access_mode(DELETE).open(path).is_ok()
}

fn wide_path(path: &Path) -> Vec<u16> {
    let text = path.to_string_lossy();
    // The verbatim prefix lifts the MAX_PATH limit of the raw Windows API
    let (prefix, skip) = if text.starts_with(r"\\?\") || !path.is_absolute() {
        ("", 0)
    } else if text.starts_with(r"\\") {
        (r"\\?\UNC", 1)
    } else {
        (r"\\?\", 0)
    };
    prefix
        .encode_utf16()
        .chain(path.as_os_str().encode_wide().skip(skip))
        .chain(std::iter::once(0))
        .collect()
}

/// Renames within a volume and fails instead of replacing an existing file,
/// which `fs::rename` would do silently.
fn rename_no_replace(src: &Path, dst: &Path) -> io::Result<()> {
    let (src, dst) = (wide_path(src), wide_path(dst));
    // SAFETY: both buffers are null terminated and outlive the call
    if unsafe { MoveFileExW(src.as_ptr(), dst.as_ptr(), 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn rename_to_free_name(
    src: &Path,
    candidates: &mut impl Iterator<Item = PathBuf>,
) -> io::Result<PathBuf> {
    loop {
        let candidate = candidates.next().expect("an unused file name exists");
        if candidate.exists() {
            continue;
        }
        match rename_no_replace(src, &candidate) {
            Ok(()) => return Ok(candidate),
            // Another move took the name between the check and the rename
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
}

fn remove_file_even_if_read_only(path: &Path) -> io::Result<()> {
    fs::remove_file(path).or_else(|e| {
        if e.kind() != io::ErrorKind::PermissionDenied {
            return Err(e);
        }
        let mut permissions = fs::metadata(path)?.permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        fs::set_permissions(path, permissions)?;
        fs::remove_file(path)
    })
}

/// Moves a file into the target folder without ever replacing an existing file.
/// Returns the path the file ended up at.
pub fn move_into_folder(src: &Path, target_folder: &Path, filename: &str) -> io::Result<PathBuf> {
    let mut candidates = collision_candidates(target_folder, filename);
    match rename_to_free_name(src, &mut candidates) {
        Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
            copy_then_remove(src, target_folder, filename)
        }
        result => result,
    }
}

/// Fallback for a move across volumes. The copy only gets its final name once
/// it is complete, so an interrupted move never leaves a truncated file behind.
pub fn copy_then_remove(src: &Path, target_folder: &Path, filename: &str) -> io::Result<PathBuf> {
    static COPY_COUNTER: AtomicU64 = AtomicU64::new(0);
    let partial = target_folder.join(format!(
        "{filename}.{}-{}{PARTIAL_COPY_SUFFIX}",
        std::process::id(),
        COPY_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));

    let copied = (|| {
        fs::copy(src, &partial)?;
        // A read-only copy could neither be flushed nor cleaned up after a failure
        let mut permissions = fs::metadata(&partial)?.permissions();
        let read_only = permissions.readonly();
        if read_only {
            #[allow(clippy::permissions_set_readonly_false)]
            permissions.set_readonly(false);
            fs::set_permissions(&partial, permissions.clone())?;
        }
        OpenOptions::new().write(true).open(&partial)?.sync_all()?;
        if read_only {
            permissions.set_readonly(true);
            fs::set_permissions(&partial, permissions)?;
        }
        rename_to_free_name(&partial, &mut collision_candidates(target_folder, filename))
    })();
    let dst = match copied {
        Ok(dst) => dst,
        Err(e) => {
            let _ = remove_file_even_if_read_only(&partial);
            return Err(e);
        }
    };

    if let Err(e) = remove_file_even_if_read_only(src) {
        // Without this the file would exist twice and be copied again on every retry
        let _ = remove_file_even_if_read_only(&dst);
        return Err(e);
    }
    Ok(dst)
}

/// Deletes copies that an interrupted move across volumes left in a target folder.
pub fn remove_partial_copies(target_folder: &Path) {
    let Ok(entries) = fs::read_dir(target_folder) else {
        return;
    };
    for entry in entries.flatten() {
        if entry
            .file_name()
            .to_string_lossy()
            .ends_with(PARTIAL_COPY_SUFFIX)
        {
            let _ = remove_file_even_if_read_only(&entry.path());
        }
    }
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
            let dst_path = move_into_folder(src_path, &self.target_folder, filename)?;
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

const MIN_RECHECK_DELAY: Duration = Duration::from_secs(1);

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
            // A wait time of zero would otherwise check again without any pause
            let wait = state.delay().max(self.retry_delay).max(MIN_RECHECK_DELAY);
            let deadline = Instant::now() + wait;
            if let Some(entry) = state.entries.get_mut(path).filter(|entry| entry.id == id) {
                entry.deadline = deadline;
                entry.processing = false;
            }
            drop(state);
            (self.log)(&format!("Download still in progress, waiting: {filename}"));
            return;
        }

        if rule.move_file(path, &filename) {
            let mut state = lock(&self.state);
            let deadline = Instant::now() + state.delay();
            match state.entries.get_mut(path).filter(|entry| entry.id == id) {
                // A new file of the same name arrived while the old one was moved
                Some(entry) if path.exists() => {
                    entry.deadline = deadline;
                    entry.retries = 0;
                    entry.processing = false;
                }
                Some(_) => {
                    state.entries.remove(path);
                }
                None => {}
            }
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
    path: PathBuf,
    rules: SharedRules,
    // Dropping the watcher stops observing the folder
    watcher: Option<RecommendedWatcher>,
}

struct ObserverShared {
    queue: Arc<FileQueueManager>,
    enabled: Arc<AtomicBool>,
    folders: Mutex<HashMap<String, WatchedFolder>>,
}

/// One watcher per source folder that serves every rule of that folder.
/// A background thread starts watchers for folders that show up later, such as
/// a network drive that is connected after login.
pub struct FileObserverManager {
    shared: Arc<ObserverShared>,
    stop_refresh: Option<Sender<()>>,
    refresh_thread: Option<JoinHandle<()>>,
}

impl FileObserverManager {
    pub const REFRESH_INTERVAL: Duration = Duration::from_secs(30);

    pub fn new(queue: Arc<FileQueueManager>, enabled: Arc<AtomicBool>) -> Self {
        let shared = Arc::new(ObserverShared {
            queue,
            enabled,
            folders: Mutex::new(HashMap::new()),
        });
        let (stop_refresh, stopped) = mpsc::channel::<()>();
        let thread_shared = Arc::clone(&shared);
        let refresh_thread = thread::Builder::new()
            .name("filemover-observers".into())
            .spawn(move || {
                while stopped.recv_timeout(Self::REFRESH_INTERVAL) == Err(RecvTimeoutError::Timeout)
                {
                    thread_shared.refresh_watchers();
                }
            })
            .expect("failed to start observer refresh thread");
        Self {
            shared,
            stop_refresh: Some(stop_refresh),
            refresh_thread: Some(refresh_thread),
        }
    }

    /// Adds a rule and starts watching its source folder if nothing watches it yet.
    /// A folder that does not exist yet is watched as soon as it appears.
    pub fn add_rule(&self, rule: Arc<MoveRule>) {
        let mut folders = lock(&self.shared.folders);
        let folder = folders
            .entry(folder_key(&rule.source_folder))
            .or_insert_with(|| WatchedFolder {
                path: rule.source_folder.clone(),
                rules: Arc::default(),
                watcher: None,
            });

        {
            let mut rules = lock(&folder.rules);
            if !rules.iter().any(|existing| **existing == *rule) {
                rules.push(Arc::clone(&rule));
            }
        }

        if folder.watcher.is_some() || !folder.path.is_dir() {
            return;
        }

        match self
            .shared
            .start_watcher(&folder.path, Arc::clone(&folder.rules))
        {
            Ok(watcher) => folder.watcher = Some(watcher),
            Err(e) => self
                .shared
                .queue
                .log(&format!("Error watching {}: {e}", rule.source_display())),
        }
    }

    /// Removes a rule and stops watching its folder once no rule is left for it.
    pub fn remove_rule(&self, rule: &MoveRule) {
        let key = folder_key(&rule.source_folder);
        let mut folders = lock(&self.shared.folders);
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

    /// Starts watchers for source folders that became available and drops
    /// watchers whose folder disappeared.
    pub fn refresh_watchers(&self) {
        self.shared.refresh_watchers();
    }

    pub fn watched_folder_count(&self) -> usize {
        lock(&self.shared.folders)
            .values()
            .filter(|folder| folder.watcher.is_some())
            .count()
    }

    pub fn stop_all(&self) {
        lock(&self.shared.folders).clear();
    }
}

impl Drop for FileObserverManager {
    fn drop(&mut self) {
        drop(self.stop_refresh.take());
        if let Some(thread) = self.refresh_thread.take() {
            let _ = thread.join();
        }
    }
}

impl ObserverShared {
    fn start_watcher(
        &self,
        folder: &Path,
        rules: SharedRules,
    ) -> notify::Result<RecommendedWatcher> {
        let queue = Arc::clone(&self.queue);
        let enabled = Arc::clone(&self.enabled);
        let display = folder.to_string_lossy().into_owned();
        let mut watcher = notify::recommended_watcher(
            move |result: notify::Result<notify::Event>| match result {
                Ok(event) => {
                    if enabled.load(Ordering::Relaxed) {
                        handle_event(&event, &rules, &queue);
                    }
                }
                Err(e) => queue.log(&format!("Error watching {display}: {e}")),
            },
        )?;
        watcher.watch(folder, RecursiveMode::NonRecursive)?;
        Ok(watcher)
    }

    fn refresh_watchers(&self) {
        let mut messages = Vec::new();
        {
            let mut folders = lock(&self.folders);
            for folder in folders.values_mut() {
                let available = folder.path.is_dir();
                let display = folder.path.to_string_lossy();
                if folder.watcher.is_some() && !available {
                    // A watcher of a deleted folder stays silent even if the folder comes back
                    folder.watcher = None;
                    messages.push(format!(
                        "Skipped watching, folder is unavailable: {display}"
                    ));
                } else if folder.watcher.is_none() && available {
                    if let Ok(watcher) = self.start_watcher(&folder.path, Arc::clone(&folder.rules))
                    {
                        folder.watcher = Some(watcher);
                        messages.push(format!("Watching folder: {display}"));
                    }
                }
            }
        }
        for message in messages {
            self.queue.log(&message);
        }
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
