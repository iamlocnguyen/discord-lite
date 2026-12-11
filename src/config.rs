use std::fs;
use std::io;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Persistent user preferences stored in `%LOCALAPPDATA%\DiscordLite\config.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    /// Enables lightweight CSS and runtime telemetry/animation blocking.
    #[serde(default = "default_lite_mode")]
    pub lite_mode: bool,

    /// Controls behavior when hiding the window to the System Tray.
    ///
    /// - `false` (default): **Park / Deep Sleep** — drops the WebView2 instance so
    ///   all `msedgewebview2.exe` child processes terminate (~4–6 MB total RAM).
    /// - `true`: **Keep Alive** — hides WebView2 with `MemoryUsageLevel::Low` so
    ///   Voice calls and live desktop notifications stay active in the background.
    #[serde(default)]
    pub keep_alive_in_tray: bool,
}

fn default_lite_mode() -> bool {
    true
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            lite_mode: default_lite_mode(),
            keep_alive_in_tray: false,
        }
    }
}

/// Resolves the root application data directory (`%LOCALAPPDATA%\DiscordLite`).
///
/// Never falls back to `%TEMP%` or the executable's directory so WebView2 sessions
/// cannot silently disappear or fail under Program Files permissions.
///
/// # Errors
/// Returns `io::Error` if `LOCALAPPDATA` is missing or the directory cannot be created.
pub fn app_data_root() -> io::Result<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "Biến môi trường LOCALAPPDATA không tồn tại",
            )
        })?;
    let root = base.join("DiscordLite");
    fs::create_dir_all(&root)?;
    Ok(root)
}

/// Resolves and ensures the persistent WebView2 User Data Folder
/// (`%LOCALAPPDATA%\DiscordLite\data\webview2`).
///
/// WebView2 manages Cookies, LocalStorage, and IndexedDB inside this folder so
/// the user stays logged into Discord across restarts.
///
/// # Errors
/// Returns `io::Error` if the folder cannot be created or accessed.
pub fn webview_data_dir() -> io::Result<PathBuf> {
    let dir = app_data_root()?.join("data").join("webview2");
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Returns the path to `%LOCALAPPDATA%\DiscordLite\config.json`.
fn config_file_path() -> io::Result<PathBuf> {
    Ok(app_data_root()?.join("config.json"))
}

/// Loads `AppConfig` from disk, falling back to `AppConfig::default()` if the file
/// does not exist or contains corrupt JSON (never panics on malformed config).
pub fn load_config() -> AppConfig {
    let Ok(path) = config_file_path() else {
        return AppConfig::default();
    };
    let Ok(raw) = fs::read_to_string(&path) else {
        return AppConfig::default();
    };
    // Strip optional UTF-8 BOM written by Windows Notepad / PowerShell 5.1.
    let clean = raw.trim_start_matches('\u{feff}');
    match serde_json::from_str::<AppConfig>(clean) {
        Ok(cfg) => cfg,
        Err(e) => {
            tracing::warn!(error = %e, "Corrupt config.json; using defaults");
            AppConfig::default()
        }
    }
}

/// Persists `AppConfig` to `%LOCALAPPDATA%\DiscordLite\config.json`.
///
/// Logs a warning on I/O failure without crashing the application.
pub fn save_config(cfg: &AppConfig) {
    let Ok(path) = config_file_path() else {
        return;
    };
    match serde_json::to_string_pretty(cfg) {
        Ok(json) => {
            if let Err(e) = fs::write(&path, json) {
                tracing::warn!(error = %e, "Failed to write config.json");
            }
        }
        Err(e) => tracing::warn!(error = %e, "Failed to serialize config.json"),
    }
}
