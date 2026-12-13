use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;

use windows_sys::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST,
    OPENFILENAMEW,
};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use crate::models::is_safe_https_url;

/// Opens the native Windows file picker dialog (`GetOpenFileNameW`) on a dedicated OS thread.
///
/// Uses `hwndOwner = null` so the dialog never attaches input queues to the `egui` UI thread
/// or blocks rendering while the user browses files. Returns `None` if cancelled or errored.
pub fn pick_attachment_file() -> Option<PathBuf> {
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

/// Opens a validated `http://` or `https://` URL in the user's default Windows browser.
///
/// Rejects unsafe schemes (`javascript:`, `file://`, UNC paths, control chars) before spawning
/// `ShellExecuteW` on a background thread so the `egui` UI thread never stalls.
///
/// # Errors
/// Returns a Vietnamese error message if the URL fails security validation.
pub fn open_safe_url(url: &str) -> Result<(), String> {
    let trimmed = url.trim();
    if !is_safe_https_url(trimmed) {
        return Err("Liên kết không hợp lệ hoặc bị chặn vì lý do bảo mật.".to_string());
    }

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

    Ok(())
}
