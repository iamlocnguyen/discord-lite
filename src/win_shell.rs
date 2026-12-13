use std::path::PathBuf;

use crate::models::is_safe_https_url;

/// Opens the native OS file picker dialog on a dedicated OS thread.
///
/// Returns `None` if cancelled or errored.
#[cfg(windows)]
pub fn pick_attachment_file() -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST,
        OPENFILENAMEW,
    };

    let mut buf = vec![0u16; 32_768];
    let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    ofn.lpstrFile = buf.as_mut_ptr();
    ofn.nMaxFile = buf.len() as u32;
    ofn.Flags = OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;

    // SAFETY: `ofn` and `buf` remain valid and exclusively borrowed for the entire Win32 call.
    let ok = unsafe { GetOpenFileNameW(&mut ofn) };
    if ok == 0 {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0)?;
    if end == 0 {
        return None;
    }
    Some(OsString::from_wide(&buf[..end]).into())
}

#[cfg(target_os = "macos")]
pub fn pick_attachment_file() -> Option<PathBuf> {
    let out = std::process::Command::new("osascript")
        .args(["-e", "POSIX path of (choose file)"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if path.is_empty() {
        None
    } else {
        Some(PathBuf::from(path))
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn pick_attachment_file() -> Option<PathBuf> {
    None
}

/// Opens a validated `http://` or `https://` URL in the user's default browser.
///
/// Rejects unsafe schemes (`javascript:`, `file://`, UNC paths, control chars) before spawning
/// the OS launcher on a background thread so the `egui` UI thread never stalls.
///
/// # Errors
/// Returns a Vietnamese error message if the URL fails security validation.
pub fn open_safe_url(url: &str) -> Result<(), String> {
    let trimmed = url.trim();
    if !is_safe_https_url(trimmed) {
        return Err("Liên kết không hợp lệ hoặc bị chặn vì lý do bảo mật.".to_string());
    }
    open_validated_url(trimmed.to_string());
    Ok(())
}

#[cfg(windows)]
fn open_validated_url(trimmed: String) {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let wide_url: Vec<u16> = OsString::from(trimmed)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let wide_verb: Vec<u16> = OsString::from("open")
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    std::thread::spawn(move || {
        // SAFETY: Null-terminated UTF-16 buffers stay alive for the synchronous ShellExecuteW call.
        let rc = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                wide_verb.as_ptr(),
                wide_url.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        if (rc as isize) <= 32 {
            tracing::warn!("ShellExecuteW failed with code {}", rc as isize);
        }
    });
}

#[cfg(not(windows))]
fn open_validated_url(trimmed: String) {
    let cmd = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    std::thread::spawn(move || {
        if let Err(err) = std::process::Command::new(cmd).arg(&trimmed).spawn() {
            tracing::warn!("{} failed: {}", cmd, err);
        }
    });
}
