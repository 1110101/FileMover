//! FileMover core: configuration storage, move rules, the delayed move queue
//! and folder observers. The GUI and tray integration live in the binary.

pub mod app;
pub mod config;
pub mod file_manager;

pub use app::{AppError, FileMoverApp, MoveSummary};
pub use config::{ConfigError, ConfigStore, MemoryStore, RegistryStore, RuleData};
pub use file_manager::{
    is_same_folder, normalize_extension, resolve_collision_path, FileObserverManager,
    FileQueueManager, LogFn, MoveRule, QueueStatus,
};
