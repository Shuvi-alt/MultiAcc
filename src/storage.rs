use std::fmt;
use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use windows::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};

use crate::crypto;
use crate::limits::ResourceLimits;
use crate::servers::ServerFindMode;

static FALLBACK_RNG_SEQ: AtomicU64 = AtomicU64::new(1);

pub(crate) fn fill_random_bytes(buf: &mut [u8]) {
    // SAFETY: `BCryptGenRandom` with `None` algorithm handle and `BCRYPT_USE_SYSTEM_PREFERRED_RNG`
    // writes `buf.len()` CSPRNG bytes into `buf` using Windows' system RNG.
    if unsafe { BCryptGenRandom(None, buf, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }.is_ok() {
        return;
    }

    // Fallback only if BCryptGenRandom fails unexpectedly.
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let pid = std::process::id() as u64;
    let mut state = nanos ^ (pid << 32) ^ FALLBACK_RNG_SEQ.fetch_add(1, Ordering::Relaxed);
    for chunk in buf.chunks_mut(8) {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let bytes = state.to_le_bytes();
        chunk.copy_from_slice(&bytes[..chunk.len()]);
    }
}

pub fn generate_browser_tracker_id() -> String {
    let mut bytes = [0u8; 8];
    fill_random_bytes(&mut bytes);
    let value = u64::from_le_bytes(bytes);
    let id = 100_000_000_000u64 + (value % 900_000_000_000u64);
    id.to_string()
}

pub fn ensure_browser_tracker_ids(accounts: &mut [AccountRecord]) -> bool {
    let mut changed = false;
    for acc in accounts {
        if acc.browser_tracker_id.trim().is_empty() {
            acc.browser_tracker_id = generate_browser_tracker_id();
            changed = true;
        }
    }
    changed
}

#[derive(Clone, Serialize, Deserialize)]
pub struct AccountRecord {
    pub user_id: u64,
    pub username: String,
    pub display_name: String,
    pub cookie: String,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub browser_tracker_id: String,
}

impl fmt::Debug for AccountRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AccountRecord")
            .field("user_id", &self.user_id)
            .field("username", &self.username)
            .field("display_name", &self.display_name)
            .field("pinned", &self.pinned)
            .field("browser_tracker_id", &self.browser_tracker_id)
            .field("cookie", &"[REDACTED]")
            .finish()
    }
}

pub const DEFAULT_BULK_DELAY_SECS: u64 = 10;
pub const MIN_BULK_DELAY_SECS: u64 = 5;
pub const MAX_BULK_DELAY_SECS: u64 = 20;

pub const DEFAULT_REJOIN_INTERVAL_MINS: u64 = 18;
pub const MIN_REJOIN_INTERVAL_MINS: u64 = 5;
pub const MAX_REJOIN_INTERVAL_MINS: u64 = 60;

pub fn default_bulk_delay_secs() -> u64 {
    DEFAULT_BULK_DELAY_SECS
}

pub fn clamp_bulk_delay_secs(secs: u64) -> u64 {
    secs.clamp(MIN_BULK_DELAY_SECS, MAX_BULK_DELAY_SECS)
}

pub fn default_rejoin_interval_mins() -> u64 {
    DEFAULT_REJOIN_INTERVAL_MINS
}

pub fn clamp_rejoin_interval_mins(mins: u64) -> u64 {
    mins.clamp(MIN_REJOIN_INTERVAL_MINS, MAX_REJOIN_INTERVAL_MINS)
}

fn default_true() -> bool {
    true
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum AppTheme {
    #[default]
    Dark,
    Light,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum RejoinMode {
    #[default]
    OnDisconnect,
    Timer,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ClientSelection {
    #[default]
    Auto,
    Portable(String),
    Custom,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GamePreset {
    pub name: String,
    pub target: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    #[serde(default)]
    pub selected_client: ClientSelection,
    pub custom_roblox_exe: Option<String>,
    pub presets: Vec<GamePreset>,
    #[serde(default = "default_bulk_delay_secs")]
    pub bulk_delay_secs: u64,
    #[serde(default)]
    pub streamer_mode: bool,
    #[serde(default)]
    pub rejoin_mode: RejoinMode,
    #[serde(default = "default_rejoin_interval_mins")]
    pub rejoin_interval_mins: u64,
    #[serde(default)]
    pub pre_launch_isolation: bool,
    #[serde(default)]
    pub resource_limits: ResourceLimits,
    #[serde(default)]
    pub server_find_mode: ServerFindMode,
    #[serde(default)]
    pub webhook_enabled: bool,
    #[serde(default)]
    pub theme: AppTheme,
    #[serde(default = "default_true")]
    pub kill_tray_roblox: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            selected_client: ClientSelection::Auto,
            custom_roblox_exe: None,
            presets: Vec::new(),
            bulk_delay_secs: DEFAULT_BULK_DELAY_SECS,
            streamer_mode: false,
            rejoin_mode: RejoinMode::OnDisconnect,
            rejoin_interval_mins: DEFAULT_REJOIN_INTERVAL_MINS,
            pre_launch_isolation: false,
            resource_limits: ResourceLimits::default(),
            server_find_mode: ServerFindMode::BestFit,
            webhook_enabled: false,
            theme: AppTheme::Dark,
            kill_tray_roblox: true,
        }
    }
}

fn app_data_dir() -> Result<PathBuf, String> {
    let appdata = std::env::var_os("APPDATA")
        .ok_or_else(|| "APPDATA environment variable is not set.".to_string())?;
    Ok(PathBuf::from(appdata).join("MultiAcc"))
}

fn accounts_file_path() -> Result<PathBuf, String> {
    Ok(app_data_dir()?.join("accounts.dat"))
}

fn settings_file_path() -> Result<PathBuf, String> {
    Ok(app_data_dir()?.join("settings.json"))
}

pub fn load_accounts() -> Result<Vec<AccountRecord>, String> {
    let path = accounts_file_path()?;
    let ciphertext = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(format!("Failed to read accounts file: {err}")),
    };

    let plaintext = crypto::decrypt(&ciphertext)?;
    let mut accounts: Vec<AccountRecord> = serde_json::from_slice(&plaintext)
        .map_err(|_| "Failed to parse stored account data.".to_string())?;
    if ensure_browser_tracker_ids(&mut accounts) {
        let _ = save_accounts(&accounts);
    }
    Ok(accounts)
}

pub fn save_accounts(accounts: &[AccountRecord]) -> Result<(), String> {
    let path = accounts_file_path()?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("Failed to create storage directory: {err}"))?;
    }

    let plaintext = serde_json::to_vec(accounts)
        .map_err(|_| "Failed to serialize account data.".to_string())?;
    let ciphertext = crypto::encrypt(&plaintext)?;

    fs::write(&path, &ciphertext).map_err(|err| format!("Failed to write accounts file: {err}"))
}

fn parse_settings(bytes: &[u8]) -> Result<Settings, String> {
    let mut settings: Settings = serde_json::from_slice(bytes)
        .map_err(|_| "Failed to parse settings file.".to_string())?;
    settings.bulk_delay_secs = clamp_bulk_delay_secs(settings.bulk_delay_secs);
    settings.rejoin_interval_mins = clamp_rejoin_interval_mins(settings.rejoin_interval_mins);
    settings.resource_limits = settings.resource_limits.normalized();
    Ok(settings)
}

pub fn load_settings() -> Result<Settings, String> {
    let path = settings_file_path()?;
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Settings::default()),
        Err(err) => return Err(format!("Failed to read settings file: {err}")),
    };

    parse_settings(&bytes)
}

pub fn save_settings(settings: &Settings) -> Result<(), String> {
    let path = settings_file_path()?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("Failed to create storage directory: {err}"))?;
    }

    let mut normalized = settings.clone();
    normalized.bulk_delay_secs = clamp_bulk_delay_secs(normalized.bulk_delay_secs);
    normalized.rejoin_interval_mins = clamp_rejoin_interval_mins(normalized.rejoin_interval_mins);
    normalized.resource_limits = normalized.resource_limits.normalized();

    let bytes = serde_json::to_vec_pretty(&normalized)
        .map_err(|_| "Failed to serialize settings.".to_string())?;
    fs::write(&path, &bytes).map_err(|err| format!("Failed to write settings file: {err}"))
}

#[cfg(test)]
mod tests {
    use super::{
        AccountRecord, AppTheme, ClientSelection, DEFAULT_BULK_DELAY_SECS,
        DEFAULT_REJOIN_INTERVAL_MINS, MAX_BULK_DELAY_SECS, MAX_REJOIN_INTERVAL_MINS,
        MIN_BULK_DELAY_SECS, MIN_REJOIN_INTERVAL_MINS, RejoinMode, Settings,
        ensure_browser_tracker_ids, generate_browser_tracker_id, parse_settings,
    };

    #[test]
    fn legacy_account_record_deserializes_unpinned() -> Result<(), String> {
        let legacy_json = br#"{"user_id":42,"username":"alt_user","display_name":"Alt","cookie":"secret"}"#;
        let mut record: AccountRecord =
            serde_json::from_slice(legacy_json).map_err(|e| e.to_string())?;
        assert_eq!(record.user_id, 42);
        assert_eq!(record.username, "alt_user");
        assert!(!record.pinned);
        assert!(record.browser_tracker_id.is_empty());

        let mut list = vec![record.clone()];
        assert!(ensure_browser_tracker_ids(&mut list));
        let assigned = list[0].browser_tracker_id.clone();
        assert_eq!(assigned.len(), 12);
        assert!(assigned.bytes().all(|b| b.is_ascii_digit()));
        assert!(!assigned.starts_with('0'));

        // Calling again keeps the generated ID stable.
        assert!(!ensure_browser_tracker_ids(&mut list));
        assert_eq!(list[0].browser_tracker_id, assigned);

        record.browser_tracker_id = generate_browser_tracker_id();
        assert_eq!(record.browser_tracker_id.len(), 12);
        assert!(record.browser_tracker_id.bytes().all(|b| b.is_ascii_digit()));
        Ok(())
    }

    #[test]
    fn legacy_settings_deserialize_with_defaults() -> Result<(), String> {
        let legacy_json = br#"{"custom_roblox_exe": "C:\\Roblox\\RobloxPlayerBeta.exe"}"#;
        let settings = parse_settings(legacy_json)?;
        assert_eq!(settings.selected_client, ClientSelection::Auto);
        assert_eq!(
            settings.custom_roblox_exe.as_deref(),
            Some(r"C:\Roblox\RobloxPlayerBeta.exe")
        );
        assert!(settings.presets.is_empty());
        assert_eq!(settings.bulk_delay_secs, DEFAULT_BULK_DELAY_SECS);
        assert!(!settings.streamer_mode);
        assert_eq!(settings.rejoin_mode, RejoinMode::OnDisconnect);
        assert_eq!(settings.rejoin_interval_mins, DEFAULT_REJOIN_INTERVAL_MINS);
        assert!(!settings.pre_launch_isolation);
        assert_eq!(settings.resource_limits, crate::limits::ResourceLimits::default());
        assert_eq!(settings.server_find_mode, crate::servers::ServerFindMode::BestFit);
        assert!(!settings.webhook_enabled);
        assert_eq!(settings.theme, AppTheme::Dark);
        assert!(settings.kill_tray_roblox);
        Ok(())
    }

    #[test]
    fn settings_default_enables_kill_tray_roblox_and_dark_theme() {
        let settings = Settings::default();
        assert!(settings.kill_tray_roblox);
        assert_eq!(settings.theme, AppTheme::Dark);
    }

    #[test]
    fn app_theme_and_kill_tray_round_trip() -> Result<(), String> {
        let light = parse_settings(br#"{"theme": "Light", "kill_tray_roblox": false}"#)?;
        assert_eq!(light.theme, AppTheme::Light);
        assert!(!light.kill_tray_roblox);

        let serialized = serde_json::to_vec(&light).map_err(|e| e.to_string())?;
        let reparsed = parse_settings(&serialized)?;
        assert_eq!(reparsed.theme, AppTheme::Light);
        assert!(!reparsed.kill_tray_roblox);

        let dark = parse_settings(br#"{"theme": "Dark"}"#)?;
        assert_eq!(dark.theme, AppTheme::Dark);
        assert!(dark.kill_tray_roblox);
        Ok(())
    }

    #[test]
    fn resource_limits_clamp_on_settings_load() -> Result<(), String> {
        let json = br#"{"resource_limits":{"cpu_priority":"Idle","cpu_cap_enabled":true,"cpu_cap_percent":2,"memory_mode":"HardCap","memory_limit_mb":99999}}"#;
        let settings = parse_settings(json)?;
        assert_eq!(
            settings.resource_limits.cpu_priority,
            crate::limits::CpuPriority::Idle
        );
        assert!(settings.resource_limits.cpu_cap_enabled);
        assert_eq!(
            settings.resource_limits.cpu_cap_percent,
            crate::limits::MIN_CPU_CAP_PERCENT
        );
        assert_eq!(
            settings.resource_limits.memory_mode,
            crate::limits::MemoryLimitMode::HardCap
        );
        assert_eq!(
            settings.resource_limits.memory_limit_mb,
            crate::limits::MAX_MEMORY_LIMIT_MB
        );
        Ok(())
    }

    #[test]
    fn client_selection_deserializes_variants() -> Result<(), String> {
        let portable =
            parse_settings(br#"{"selected_client": {"Portable": "version-abc123"}}"#)?;
        assert_eq!(
            portable.selected_client,
            ClientSelection::Portable("version-abc123".to_string())
        );

        let custom = parse_settings(br#"{"selected_client": "Custom"}"#)?;
        assert_eq!(custom.selected_client, ClientSelection::Custom);
        Ok(())
    }

    #[test]
    fn bulk_delay_clamps_out_of_range_values() -> Result<(), String> {
        let low = parse_settings(br#"{"bulk_delay_secs": 1}"#)?;
        assert_eq!(low.bulk_delay_secs, MIN_BULK_DELAY_SECS);

        let mid = parse_settings(br#"{"bulk_delay_secs": 14}"#)?;
        assert_eq!(mid.bulk_delay_secs, 14);

        let high = parse_settings(br#"{"bulk_delay_secs": 99}"#)?;
        assert_eq!(high.bulk_delay_secs, MAX_BULK_DELAY_SECS);
        Ok(())
    }

    #[test]
    fn rejoin_interval_clamps_out_of_range_values() -> Result<(), String> {
        let low = parse_settings(br#"{"rejoin_mode": "Timer", "rejoin_interval_mins": 1}"#)?;
        assert_eq!(low.rejoin_mode, RejoinMode::Timer);
        assert_eq!(low.rejoin_interval_mins, MIN_REJOIN_INTERVAL_MINS);

        let mid = parse_settings(br#"{"rejoin_interval_mins": 25}"#)?;
        assert_eq!(mid.rejoin_interval_mins, 25);

        let high = parse_settings(br#"{"rejoin_interval_mins": 180}"#)?;
        assert_eq!(high.rejoin_interval_mins, MAX_REJOIN_INTERVAL_MINS);
        Ok(())
    }
}
