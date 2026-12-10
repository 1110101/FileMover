//! Application core that ties configuration, rules, queue and observers together.

use std::fmt;
use std::fs;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use crate::config::{ConfigError, ConfigStore, RuleData};
use crate::file_manager::{
    is_same_folder, remove_partial_copies, FileObserverManager, FileQueueManager, LogFn, MoveRule,
    QueueStatus,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppError {
    RegistryAccess(String),
    IdenticalFolders,
    NoExtensions,
    DuplicateRule,
    IndexOutOfRange,
    Config(ConfigError),
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RegistryAccess(error) => write!(
                f,
                "Cannot access Windows Registry for configuration storage.\n\n\
                 Error: {error}\n\n\
                 FileMover requires registry access under:\n\
                 HKEY_CURRENT_USER\\Software\\FileMover\\Config\n\n\
                 Please check your Windows permissions."
            ),
            Self::IdenticalFolders => {
                f.write_str("Source folder and target folder cannot be identical")
            }
            Self::NoExtensions => f.write_str("At least one file extension is required"),
            Self::DuplicateRule => f.write_str("Rule already exists"),
            Self::IndexOutOfRange => f.write_str("Rule index out of range"),
            Self::Config(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for AppError {}

impl From<ConfigError> for AppError {
    fn from(error: ConfigError) -> Self {
        Self::Config(error)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MoveSummary {
    pub found: usize,
    pub moved: usize,
}

pub struct FileMoverApp {
    config: Arc<dyn ConfigStore>,
    log: LogFn,
    queue: Arc<FileQueueManager>,
    observers: FileObserverManager,
    rules: Mutex<Vec<Arc<MoveRule>>>,
    delay_minutes: AtomicU32,
    auto_move_enabled: Arc<AtomicBool>,
    is_moving: AtomicBool,
}

impl FileMoverApp {
    pub fn new(config: Arc<dyn ConfigStore>, log: LogFn) -> Result<Self, AppError> {
        config.check_access().map_err(AppError::RegistryAccess)?;

        let delay_minutes = config.load_delay();
        let auto_move_enabled = Arc::new(AtomicBool::new(config.load_auto_move()));
        let queue = Arc::new(FileQueueManager::new(delay_minutes, Arc::clone(&log)));
        let observers =
            FileObserverManager::new(Arc::clone(&queue), Arc::clone(&auto_move_enabled));

        let app = Self {
            config,
            log,
            queue,
            observers,
            rules: Mutex::new(Vec::new()),
            delay_minutes: AtomicU32::new(delay_minutes),
            auto_move_enabled,
            is_moving: AtomicBool::new(false),
        };
        app.load_rules();
        Ok(app)
    }

    fn rules(&self) -> MutexGuard<'_, Vec<Arc<MoveRule>>> {
        self.rules.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn log(&self, message: &str) {
        (self.log)(message);
    }

    fn load_rules(&self) {
        let mut rules = self.rules();
        for data in self.config.load_rules() {
            let rule = Arc::new(MoveRule::new(
                &data.source_folder,
                &data.target_folder,
                &data.extensions,
                Arc::clone(&self.log),
            ));
            remove_partial_copies(&rule.target_folder);
            self.attach_rule(&rule);
            rules.push(rule);
        }
    }

    fn save_rules(&self, rules: &[Arc<MoveRule>]) -> Result<(), ConfigError> {
        let data: Vec<RuleData> = rules.iter().map(|rule| rule_data(rule)).collect();
        self.config.save_rules(&data)
    }

    /// Creates a validated rule without registering it.
    fn build_rule<S: AsRef<str>>(
        &self,
        rules: &[Arc<MoveRule>],
        source_folder: &str,
        target_folder: &str,
        extensions: &[S],
        ignore_index: Option<usize>,
    ) -> Result<Arc<MoveRule>, AppError> {
        if is_same_folder(source_folder, target_folder) {
            return Err(AppError::IdenticalFolders);
        }
        let rule = MoveRule::new(
            source_folder,
            target_folder,
            extensions,
            Arc::clone(&self.log),
        );
        if rule.extensions.is_empty() {
            return Err(AppError::NoExtensions);
        }
        let is_duplicate = rules
            .iter()
            .enumerate()
            .any(|(i, existing)| Some(i) != ignore_index && **existing == rule);
        if is_duplicate {
            return Err(AppError::DuplicateRule);
        }
        Ok(Arc::new(rule))
    }

    fn detach_rule(&self, rule: &Arc<MoveRule>) {
        self.observers.remove_rule(rule);
        self.queue.remove_rule_entries(rule);
    }

    fn attach_rule(&self, rule: &Arc<MoveRule>) {
        self.observers.add_rule(Arc::clone(rule));
    }

    /// Picks up source folders that appeared or disappeared since the last check.
    pub fn refresh_watchers(&self) {
        self.observers.refresh_watchers();
    }

    pub fn add_rule<S: AsRef<str>>(
        &self,
        source_folder: &str,
        target_folder: &str,
        extensions: &[S],
    ) -> Result<(), AppError> {
        let mut rules = self.rules();
        let rule = self.build_rule(&rules, source_folder, target_folder, extensions, None)?;
        // The rule only becomes active once it is stored, so list and behavior never disagree
        let mut updated = rules.clone();
        updated.push(Arc::clone(&rule));
        self.save_rules(&updated)?;
        *rules = updated;
        self.attach_rule(&rule);
        drop(rules);
        self.log(&format!(
            "Added rule: {} -> {}",
            rule.source_display(),
            rule.target_display()
        ));
        Ok(())
    }

    /// Replaces a rule only after the new configuration passed validation.
    pub fn update_rule<S: AsRef<str>>(
        &self,
        index: usize,
        source_folder: &str,
        target_folder: &str,
        extensions: &[S],
    ) -> Result<(), AppError> {
        let mut rules = self.rules();
        if index >= rules.len() {
            return Err(AppError::IndexOutOfRange);
        }
        let new_rule = self.build_rule(
            &rules,
            source_folder,
            target_folder,
            extensions,
            Some(index),
        )?;
        let mut updated = rules.clone();
        let old_rule = std::mem::replace(&mut updated[index], Arc::clone(&new_rule));
        self.save_rules(&updated)?;
        *rules = updated;
        self.detach_rule(&old_rule);
        self.attach_rule(&new_rule);
        drop(rules);
        self.log(&format!(
            "Updated rule: {} -> {}",
            new_rule.source_display(),
            new_rule.target_display()
        ));
        Ok(())
    }

    /// Removes a rule by index. Returns false when the index does not exist.
    pub fn remove_rule(&self, index: usize) -> Result<bool, AppError> {
        let mut rules = self.rules();
        if index >= rules.len() {
            return Ok(false);
        }
        let mut updated = rules.clone();
        let rule = updated.remove(index);
        self.save_rules(&updated)?;
        *rules = updated;
        self.detach_rule(&rule);
        drop(rules);
        self.log(&format!(
            "Removed rule: {} -> {}",
            rule.source_display(),
            rule.target_display()
        ));
        Ok(true)
    }

    pub fn get_rule(&self, index: usize) -> Option<RuleData> {
        self.rules().get(index).map(|rule| rule_data(rule))
    }

    pub fn get_all_rules(&self) -> Vec<RuleData> {
        self.rules().iter().map(|rule| rule_data(rule)).collect()
    }

    pub fn rule_count(&self) -> usize {
        self.rules().len()
    }

    pub fn watched_folder_count(&self) -> usize {
        self.observers.watched_folder_count()
    }

    /// Moves every matching file right away, or only reports them in a dry run.
    /// Returns None when another run is still in progress.
    pub fn move_now(&self, dry_run: bool) -> Option<MoveSummary> {
        if self.is_moving.swap(true, Ordering::SeqCst) {
            self.log("Move operation is already running");
            return None;
        }
        let summary = self.execute_move_now(dry_run);
        self.is_moving.store(false, Ordering::SeqCst);
        Some(summary)
    }

    fn execute_move_now(&self, dry_run: bool) -> MoveSummary {
        let mode_label = if dry_run {
            "DRY RUN - Test"
        } else {
            "Immediate Move"
        };
        self.log(&format!("=== Starting {mode_label} ==="));

        let mut summary = MoveSummary { found: 0, moved: 0 };
        let rules: Vec<Arc<MoveRule>> = self.rules().clone();

        for rule in rules {
            if !rule.source_folder.exists() {
                continue;
            }
            let entries = match fs::read_dir(&rule.source_folder) {
                Ok(entries) => entries,
                Err(e) => {
                    self.log(&format!("Error scanning {}: {e}", rule.source_display()));
                    continue;
                }
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let filename = entry.file_name().to_string_lossy().into_owned();
                if !path.is_file() || !rule.matches_filename(&filename) {
                    continue;
                }
                summary.found += 1;
                if dry_run {
                    self.log(&format!(
                        "[Dry Run] Would move: {filename} -> {}",
                        rule.target_display()
                    ));
                } else if rule.move_file(&path, &filename) {
                    summary.moved += 1;
                }
            }
        }

        if dry_run {
            self.log(&format!(
                "=== Dry Run complete: {} matching file(s) found ===",
                summary.found
            ));
        } else {
            self.log(&format!(
                "=== Complete: {} file(s) moved immediately ===",
                summary.moved
            ));
        }
        summary
    }

    pub fn delay_minutes(&self) -> u32 {
        self.delay_minutes.load(Ordering::Relaxed)
    }

    pub fn update_delay(&self, delay_minutes: u32) -> Result<(), AppError> {
        self.config.save_delay(delay_minutes)?;
        self.delay_minutes.store(delay_minutes, Ordering::Relaxed);
        self.queue.update_delay(delay_minutes);
        self.log(&format!("Wait time updated to {delay_minutes} minute(s)"));
        Ok(())
    }

    pub fn get_queue_status(&self) -> Vec<QueueStatus> {
        self.queue.get_queue_status()
    }

    /// Toggles the Windows startup registration and returns the resulting state.
    pub fn toggle_autostart(&self) -> bool {
        let result = if self.config.is_autostart_enabled() {
            self.config.disable_autostart().map(|_| false)
        } else {
            self.config.enable_autostart().map(|_| true)
        };
        match result {
            Ok(enabled) => {
                let status = if enabled { "enabled" } else { "disabled" };
                self.log(&format!("Autostart {status}"));
                enabled
            }
            Err(e) => {
                self.log(&format!("Error toggling autostart: {e}"));
                self.config.is_autostart_enabled()
            }
        }
    }

    pub fn is_autostart_enabled(&self) -> bool {
        self.config.is_autostart_enabled()
    }

    pub fn toggle_auto_move(&self) -> Result<bool, AppError> {
        let enabled = !self.auto_move_enabled.load(Ordering::SeqCst);
        self.config.save_auto_move(enabled)?;
        self.auto_move_enabled.store(enabled, Ordering::SeqCst);
        let status = if enabled { "enabled" } else { "disabled" };
        self.log(&format!("Automatic file moving {status}"));
        Ok(enabled)
    }

    pub fn is_auto_move_enabled(&self) -> bool {
        self.auto_move_enabled.load(Ordering::SeqCst)
    }

    /// Stops all observers and cancels pending moves.
    pub fn shutdown(&self) {
        self.log("Shutting down FileMover...");
        self.observers.stop_all();
        self.queue.clear_queue();
    }
}

fn rule_data(rule: &MoveRule) -> RuleData {
    RuleData {
        source_folder: rule.source_display(),
        target_folder: rule.target_display(),
        extensions: rule.extensions.clone(),
    }
}
