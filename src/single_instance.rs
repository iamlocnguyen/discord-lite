/// Title used both for the main window and for locating an existing instance.
pub const WINDOW_TITLE: &str = "Discord Lite";

/// RAII guard holding a Windows Named Mutex for single-instance enforcement.
///
/// Why single-instance is mandatory: WebView2 locks its User Data Folder (UDF)
/// per-profile. Running two instances concurrently against the same UDF can fail
/// initialization or corrupt session state.
#[cfg(windows)]
pub struct SingleInstanceGuard {
    handle: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
impl SingleInstanceGuard {
    /// Attempts to acquire the per-user named mutex.
    ///
    /// Returns `Some(guard)` if this is the primary instance. If another instance is
    /// already running, attempts to restore and focus its window and returns `None`.
    pub fn acquire() -> Option<Self> {
        use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError};
        use windows_sys::Win32::System::Threading::CreateMutexW;

        let mutex_name: Vec<u16> = "Local\\DiscordLiteRustWebView2Mutex\0"
            .encode_utf16()
            .collect();

        // SAFETY: `mutex_name` is a valid NUL-terminated UTF-16 string; null security attrs.
        let handle = unsafe { CreateMutexW(std::ptr::null(), 0, mutex_name.as_ptr()) };
        if handle.is_null() {
            // If OS mutex creation itself failed, allow startup rather than locking the user out.
            return Some(Self { handle });
        }

        // SAFETY: `GetLastError` immediately inspects the result of `CreateMutexW`.
        let already_exists = unsafe { GetLastError() == ERROR_ALREADY_EXISTS };
        if already_exists {
            focus_existing_window();
            // SAFETY: Handle is valid and owned by this process.
            unsafe { CloseHandle(handle) };
            return None;
        }

        Some(Self { handle })
    }
}

#[cfg(windows)]
impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: Handle was created by `CreateMutexW` and has not been closed yet.
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(self.handle);
            }
        }
    }
}

/// Finds an existing `Discord Lite` window (even if hidden in the system tray)
/// and restores it to the foreground.
#[cfg(windows)]
fn focus_existing_window() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        FindWindowW, SW_RESTORE, SW_SHOW, SetForegroundWindow, ShowWindow,
    };

    let title_wide: Vec<u16> = format!("{WINDOW_TITLE}\0").encode_utf16().collect();
    // SAFETY: `title_wide` is a valid NUL-terminated UTF-16 string.
    let hwnd = unsafe { FindWindowW(std::ptr::null(), title_wide.as_ptr()) };
    if !hwnd.is_null() {
        // SAFETY: `hwnd` is a valid window handle returned by `FindWindowW`.
        unsafe {
            ShowWindow(hwnd, SW_SHOW);
            ShowWindow(hwnd, SW_RESTORE);
            SetForegroundWindow(hwnd);
        }
    }
}

#[cfg(not(windows))]
pub struct SingleInstanceGuard;

#[cfg(not(windows))]
impl SingleInstanceGuard {
    /// Non-Windows fallback guard (always succeeds).
    pub fn acquire() -> Option<Self> {
        Some(Self)
    }
}
