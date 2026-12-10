//! Configuration storage in the Windows Registry with an in-memory store for tests.

use std::fmt;
use std::io;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use winreg::enums::{HKEY_CURRENT_USER, KEY_SET_VALUE};
use winreg::RegKey;

pub const DEFAULT_DELAY_MINUTES: u32 = 5;
pub const PROFILE_ENV_VAR: &str = "FILEMOVER_PROFILE";

const BASE_KEY: &str = r"Software\FileMover";
const AUTOSTART_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const AUTOSTART_NAME: &str = "FileMover";

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RuleData {
    pub source_folder: String,
    pub target_folder: String,
    pub extensions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError(pub String);

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ConfigError {}

pub trait ConfigStore: Send + Sync {
    /// Verifies that the store can be read and written.
    fn check_access(&self) -> Result<(), String>;
    fn load_rules(&self) -> Vec<RuleData>;
    fn save_rules(&self, rules: &[RuleData]) -> Result<(), ConfigError>;
    fn load_delay(&self) -> u32;
    fn save_delay(&self, delay_minutes: u32) -> Result<(), ConfigError>;
    fn load_auto_move(&self) -> bool;
    fn save_auto_move(&self, enabled: bool) -> Result<(), ConfigError>;
    fn is_autostart_enabled(&self) -> bool;
    fn enable_autostart(&self) -> Result<(), ConfigError>;
    /// Returns false when there was no autostart entry to remove.
    fn disable_autostart(&self) -> Result<bool, ConfigError>;
}

/// Registry backed store using the value layout of the original Python
/// implementation, so existing installations keep their rules and settings.
pub struct RegistryStore {
    base_key: String,
    config_key: String,
    autostart_name: String,
    isolated: bool,
}

impl RegistryStore {
    pub fn new() -> Self {
        Self::for_profile(None)
    }

    /// Uses the profile named by `FILEMOVER_PROFILE`, which keeps test and
    /// smoke runs of the real binary away from the user's production settings.
    pub fn from_env() -> Self {
        Self::for_profile(std::env::var(PROFILE_ENV_VAR).ok().as_deref())
    }

    pub fn for_profile(profile: Option<&str>) -> Self {
        let profile: String = profile
            .unwrap_or_default()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
            .collect();

        if profile.is_empty() {
            Self {
                base_key: BASE_KEY.to_string(),
                config_key: format!(r"{BASE_KEY}\Config"),
                autostart_name: AUTOSTART_NAME.to_string(),
                isolated: false,
            }
        } else {
            Self {
                base_key: format!("{BASE_KEY}-{profile}"),
                config_key: format!(r"{BASE_KEY}-{profile}\Config"),
                autostart_name: format!("{AUTOSTART_NAME}-{profile}"),
                isolated: true,
            }
        }
    }

    pub fn config_key(&self) -> &str {
        &self.config_key
    }

    pub fn autostart_name(&self) -> &str {
        &self.autostart_name
    }

    /// Deletes every trace of an isolated profile. The production profile is
    /// refused so that tests can never wipe real settings.
    pub fn remove_profile(&self) -> io::Result<()> {
        if !self.isolated {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "refusing to remove the production profile",
            ));
        }
        let _ = self.disable_autostart();
        match hkcu().delete_subkey_all(&self.base_key) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    fn read<T: winreg::types::FromRegValue>(&self, name: &str) -> io::Result<T> {
        hkcu().open_subkey(&self.config_key)?.get_value(name)
    }

    fn write<T: winreg::types::ToRegValue>(
        &self,
        name: &str,
        value: &T,
        what: &str,
    ) -> Result<(), ConfigError> {
        hkcu()
            .create_subkey(&self.config_key)
            .and_then(|(key, _)| key.set_value(name, value))
            .map_err(|e| ConfigError(format!("Error saving {what}: {e}")))
    }
}

impl Default for RegistryStore {
    fn default() -> Self {
        Self::new()
    }
}

fn hkcu() -> RegKey {
    RegKey::predef(HKEY_CURRENT_USER)
}

impl ConfigStore for RegistryStore {
    fn check_access(&self) -> Result<(), String> {
        let (key, _) = hkcu()
            .create_subkey(&self.config_key)
            .map_err(|e| e.to_string())?;
        key.set_value("_test", &"test").map_err(|e| e.to_string())?;
        key.delete_value("_test").map_err(|e| e.to_string())
    }

    fn load_rules(&self) -> Vec<RuleData> {
        let Ok(json) = self.read::<String>("move_rules") else {
            return Vec::new();
        };
        let entries: Vec<serde_json::Value> = serde_json::from_str(&json).unwrap_or_default();
        let rules: Vec<RuleData> = entries
            .iter()
            .filter_map(|entry| serde_json::from_value(entry.clone()).ok())
            .filter(|rule: &RuleData| {
                !rule.source_folder.is_empty() && !rule.target_folder.is_empty()
            })
            .collect();

        // The next save replaces the stored list, so unreadable entries are kept aside
        let complete = !entries.is_empty() && rules.len() == entries.len();
        if !complete && json.trim() != "[]" && !json.trim().is_empty() {
            let _ = self.write("move_rules_backup", &json, "rules backup");
        }
        rules
    }

    fn save_rules(&self, rules: &[RuleData]) -> Result<(), ConfigError> {
        let json = serde_json::to_string(rules)
            .map_err(|e| ConfigError(format!("Error saving rules configuration: {e}")))?;
        self.write("move_rules", &json, "rules configuration")
    }

    fn load_delay(&self) -> u32 {
        self.read::<u32>("delay_minutes")
            .ok()
            .or_else(|| {
                self.read::<String>("delay_minutes")
                    .ok()
                    .and_then(|text| text.trim().parse().ok())
            })
            .unwrap_or(DEFAULT_DELAY_MINUTES)
    }

    fn save_delay(&self, delay_minutes: u32) -> Result<(), ConfigError> {
        self.write("delay_minutes", &delay_minutes, "delay")
    }

    fn load_auto_move(&self) -> bool {
        self.read::<u32>("auto_move_enabled")
            .map(|value| value != 0)
            .unwrap_or(true)
    }

    fn save_auto_move(&self, enabled: bool) -> Result<(), ConfigError> {
        self.write("auto_move_enabled", &u32::from(enabled), "auto-move status")
    }

    fn is_autostart_enabled(&self) -> bool {
        hkcu()
            .open_subkey(AUTOSTART_KEY)
            .and_then(|key| key.get_raw_value(&self.autostart_name))
            .is_ok()
    }

    fn enable_autostart(&self) -> Result<(), ConfigError> {
        let command = std::env::current_exe()
            .map(|exe| format!("\"{}\"", exe.display()))
            .map_err(|e| ConfigError(format!("Error enabling autostart: {e}")))?;
        hkcu()
            .create_subkey(AUTOSTART_KEY)
            .and_then(|(key, _)| key.set_value(&self.autostart_name, &command))
            .map_err(|e| ConfigError(format!("Error enabling autostart: {e}")))
    }

    fn disable_autostart(&self) -> Result<bool, ConfigError> {
        let removed = hkcu()
            .open_subkey_with_flags(AUTOSTART_KEY, KEY_SET_VALUE)
            .and_then(|key| key.delete_value(&self.autostart_name));
        match removed {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(ConfigError(format!("Error disabling autostart: {e}"))),
        }
    }
}

#[derive(Default)]
struct MemoryData {
    rules: Vec<RuleData>,
    delay_minutes: Option<u32>,
    auto_move: Option<bool>,
    autostart: bool,
}

/// Isolated in-memory store so tests never touch real registry entries.
#[derive(Default)]
pub struct MemoryStore {
    data: Mutex<MemoryData>,
}

impl MemoryStore {
    pub fn new() -> Self {
        Self::default()
    }

    fn data(&self) -> std::sync::MutexGuard<'_, MemoryData> {
        self.data.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl ConfigStore for MemoryStore {
    fn check_access(&self) -> Result<(), String> {
        Ok(())
    }

    fn load_rules(&self) -> Vec<RuleData> {
        self.data().rules.clone()
    }

    fn save_rules(&self, rules: &[RuleData]) -> Result<(), ConfigError> {
        self.data().rules = rules.to_vec();
        Ok(())
    }

    fn load_delay(&self) -> u32 {
        self.data().delay_minutes.unwrap_or(DEFAULT_DELAY_MINUTES)
    }

    fn save_delay(&self, delay_minutes: u32) -> Result<(), ConfigError> {
        self.data().delay_minutes = Some(delay_minutes);
        Ok(())
    }

    fn load_auto_move(&self) -> bool {
        self.data().auto_move.unwrap_or(true)
    }

    fn save_auto_move(&self, enabled: bool) -> Result<(), ConfigError> {
        self.data().auto_move = Some(enabled);
        Ok(())
    }

    fn is_autostart_enabled(&self) -> bool {
        self.data().autostart
    }

    fn enable_autostart(&self) -> Result<(), ConfigError> {
        self.data().autostart = true;
        Ok(())
    }

    fn disable_autostart(&self) -> Result<bool, ConfigError> {
        self.data().autostart = false;
        Ok(true)
    }
}
