use std::path::{Path, PathBuf};

use crate::models::is_safe_https_url;

#[cfg(windows)]
const SHORTCUT_FILE_NAME: &str = "Discord Lite.lnk";
#[cfg(windows)]
const SHORTCUT_DESCRIPTION: &str = "Discord Lite";

/// Resolves the active user's Desktop directory via `SHGetKnownFolderPath(FOLDERID_Desktop)`.
///
/// Works reliably for both local Desktop (`%USERPROFILE%\Desktop`) and OneDrive-redirected Desktop.
#[cfg(windows)]
pub fn resolve_desktop_dir() -> Result<PathBuf, String> {
    use std::ffi::{OsString, c_void};
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{FOLDERID_Desktop, SHGetKnownFolderPath};

    let mut wide_ptr: *mut u16 = std::ptr::null_mut();
    // SAFETY: `FOLDERID_Desktop` is a static GUID and `wide_ptr` receives a CoTaskMem-allocated PWSTR.
    let hr = unsafe {
        SHGetKnownFolderPath(
            &FOLDERID_Desktop,
            0,
            std::ptr::null_mut(),
            &mut wide_ptr,
        )
    };
    if hr < 0 || wide_ptr.is_null() {
        return Err(format!(
            "Không thể xác định thư mục Desktop (0x{:08X}).",
            hr as u32
        ));
    }

    // SAFETY: `wide_ptr` is null-terminated by Windows and freed immediately below via `CoTaskMemFree`.
    let desktop_path = unsafe {
        let mut len = 0usize;
        while *wide_ptr.add(len) != 0 {
            len += 1;
        }
        let path = OsString::from_wide(std::slice::from_raw_parts(wide_ptr, len));
        CoTaskMemFree(wide_ptr as *const c_void);
        PathBuf::from(path)
    };

    if !desktop_path.is_dir() {
        return Err("Thư mục Desktop không tồn tại hoặc không truy cập được.".to_string());
    }
    Ok(desktop_path)
}

/// Creates or refreshes `Discord Lite.lnk` on the user's Desktop pointing at `exe_path`.
///
/// Uses Win32 COM (`IShellLinkW` + `IPersistFile`) directly with zero subprocess overhead.
/// Sets working directory to `exe_path`'s parent and uses the embedded PE icon (`index 0`).
///
/// # Errors
/// Returns a Vietnamese error message if `exe_path` is missing or any COM/KnownFolder call fails.
#[cfg(windows)]
pub fn create_desktop_shortcut_for_exe(exe_path: &Path) -> Result<PathBuf, String> {
    use std::ffi::{OsStr, c_void};
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{RPC_E_CHANGED_MODE, S_FALSE, S_OK};
    use windows_sys::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize,
    };
    use windows_sys::Win32::UI::Shell::ShellLink;
    use windows_sys::core::{GUID, HRESULT};

    const IID_ISHELL_LINK_W: GUID = GUID::from_u128(0x000214f9_0000_0000_c000_000000000046);
    const IID_IPERSIST_FILE: GUID = GUID::from_u128(0x0000010b_0000_0000_c000_000000000046);

    #[repr(C)]
    struct ComIShellLinkW {
        lp_vtbl: *const IShellLinkWVtbl,
    }

    #[repr(C)]
    struct IShellLinkWVtbl {
        query_interface:
            unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
        add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
        release: unsafe extern "system" fn(*mut c_void) -> u32,
        get_path: *const c_void,
        get_id_list: *const c_void,
        set_id_list: *const c_void,
        get_description: *const c_void,
        set_description: unsafe extern "system" fn(*mut c_void, *const u16) -> HRESULT,
        get_working_directory: *const c_void,
        set_working_directory: unsafe extern "system" fn(*mut c_void, *const u16) -> HRESULT,
        get_arguments: *const c_void,
        set_arguments: *const c_void,
        get_hotkey: *const c_void,
        set_hotkey: *const c_void,
        get_show_cmd: *const c_void,
        set_show_cmd: *const c_void,
        get_icon_location: *const c_void,
        set_icon_location: unsafe extern "system" fn(*mut c_void, *const u16, i32) -> HRESULT,
        set_relative_path: *const c_void,
        resolve: *const c_void,
        set_path: unsafe extern "system" fn(*mut c_void, *const u16) -> HRESULT,
    }

    #[repr(C)]
    struct ComIPersistFile {
        lp_vtbl: *const IPersistFileVtbl,
    }

    #[repr(C)]
    struct IPersistFileVtbl {
        query_interface:
            unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
        add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
        release: unsafe extern "system" fn(*mut c_void) -> u32,
        get_class_id: *const c_void,
        is_dirty: *const c_void,
        load: *const c_void,
        save: unsafe extern "system" fn(*mut c_void, *const u16, i32) -> HRESULT,
        save_completed: *const c_void,
        get_cur_file: *const c_void,
    }

    struct ComInitGuard {
        should_uninit: bool,
    }

    impl ComInitGuard {
        fn init() -> Result<Self, String> {
            // SAFETY: Passing null reserved pointer and valid COINIT flag.
            let hr = unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) };
            if hr == S_OK || hr == S_FALSE {
                Ok(Self {
                    should_uninit: true,
                })
            } else if hr == RPC_E_CHANGED_MODE {
                // Thread already initialized as MTA; COM calls still work without CoUninitialize.
                Ok(Self {
                    should_uninit: false,
                })
            } else {
                Err(format!(
                    "Không thể khởi tạo Windows COM (0x{:08X}).",
                    hr as u32
                ))
            }
        }
    }

    impl Drop for ComInitGuard {
        fn drop(&mut self) {
            if self.should_uninit {
                // SAFETY: Paired strictly with S_OK / S_FALSE from CoInitializeEx on the same thread.
                unsafe { CoUninitialize() };
            }
        }
    }

    struct ComObjectGuard {
        ptr: *mut c_void,
        release_fn: unsafe extern "system" fn(*mut c_void) -> u32,
    }

    impl Drop for ComObjectGuard {
        fn drop(&mut self) {
            if !self.ptr.is_null() {
                // SAFETY: `ptr` was returned by CoCreateInstance/QueryInterface and matches `release_fn`.
                unsafe { (self.release_fn)(self.ptr) };
            }
        }
    }

    fn to_wide_z(s: &OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    if !exe_path.is_file() {
        return Err("Không tìm thấy tệp thực thi để tạo biểu tượng Desktop.".to_string());
    }

    let _com = ComInitGuard::init()?;
    let desktop_dir = resolve_desktop_dir()?;
    let lnk_path = desktop_dir.join(SHORTCUT_FILE_NAME);

    let mut raw_link: *mut c_void = std::ptr::null_mut();
    // SAFETY: `ShellLink` and `IID_ISHELL_LINK_W` are standard COM GUIDs; `raw_link` receives an owning ref.
    let hr = unsafe {
        CoCreateInstance(
            &ShellLink,
            std::ptr::null_mut(),
            CLSCTX_INPROC_SERVER,
            &IID_ISHELL_LINK_W,
            &mut raw_link,
        )
    };
    if hr < 0 || raw_link.is_null() {
        return Err(format!(
            "Không thể khởi tạo IShellLinkW (0x{:08X}).",
            hr as u32
        ));
    }

    let link_ptr = raw_link as *mut ComIShellLinkW;
    // SAFETY: `link_ptr` points to a valid `IShellLinkW` COM object with `lp_vtbl` as its first field.
    let link_vtbl = unsafe { &*(*link_ptr).lp_vtbl };
    let _link_guard = ComObjectGuard {
        ptr: raw_link,
        release_fn: link_vtbl.release,
    };

    let wide_exe = to_wide_z(exe_path.as_os_str());
    let wide_desc = to_wide_z(OsStr::new(SHORTCUT_DESCRIPTION));
    let work_dir = exe_path.parent().unwrap_or_else(|| Path::new("."));
    let wide_dir = to_wide_z(work_dir.as_os_str());

    // SAFETY: All wide buffers remain null-terminated and alive for the synchronous COM calls.
    unsafe {
        let hr = (link_vtbl.set_path)(raw_link, wide_exe.as_ptr());
        if hr < 0 {
            return Err(format!(
                "Không thể gán đường dẫn shortcut (0x{:08X}).",
                hr as u32
            ));
        }
        let hr = (link_vtbl.set_working_directory)(raw_link, wide_dir.as_ptr());
        if hr < 0 {
            return Err(format!(
                "Không thể gán thư mục làm việc shortcut (0x{:08X}).",
                hr as u32
            ));
        }
        let hr = (link_vtbl.set_description)(raw_link, wide_desc.as_ptr());
        if hr < 0 {
            return Err(format!("Không thể gán mô tả shortcut (0x{:08X}).", hr as u32));
        }
        let hr = (link_vtbl.set_icon_location)(raw_link, wide_exe.as_ptr(), 0);
        if hr < 0 {
            return Err(format!(
                "Không thể gán icon shortcut (0x{:08X}).",
                hr as u32
            ));
        }
    }

    let mut raw_persist: *mut c_void = std::ptr::null_mut();
    // SAFETY: Queries `IPersistFile` from the live `IShellLinkW` instance.
    let hr = unsafe { (link_vtbl.query_interface)(raw_link, &IID_IPERSIST_FILE, &mut raw_persist) };
    if hr < 0 || raw_persist.is_null() {
        return Err(format!(
            "Không thể truy vấn IPersistFile (0x{:08X}).",
            hr as u32
        ));
    }

    let persist_ptr = raw_persist as *mut ComIPersistFile;
    // SAFETY: `persist_ptr` points to a valid `IPersistFile` COM object.
    let persist_vtbl = unsafe { &*(*persist_ptr).lp_vtbl };
    let _persist_guard = ComObjectGuard {
        ptr: raw_persist,
        release_fn: persist_vtbl.release,
    };

    let wide_lnk = to_wide_z(lnk_path.as_os_str());
    // SAFETY: `wide_lnk` is null-terminated; `fRemember = 1` saves `.lnk` to disk immediately.
    let hr = unsafe { (persist_vtbl.save)(raw_persist, wide_lnk.as_ptr(), 1) };
    if hr < 0 {
        return Err(format!(
            "Không thể lưu shortcut lên Desktop (0x{:08X}).",
            hr as u32
        ));
    }

    Ok(lnk_path)
}

/// Non-Windows stub for Desktop `.lnk` creation (Desktop shortcuts are Windows-specific).
#[cfg(not(windows))]
pub fn create_desktop_shortcut_for_exe(_exe_path: &Path) -> Result<PathBuf, String> {
    Err("Tạo shortcut Desktop .lnk chỉ hỗ trợ trên Windows.".to_string())
}

/// Ensures the Desktop shortcut is created once on the application's first normal launch.
///
/// Respects user deletion afterwards by checking and updating `desktop_shortcut_created`.
/// Returns `true` when `desktop_shortcut_created` changed so the caller persists `settings.json`.
#[cfg(windows)]
pub fn ensure_desktop_shortcut_on_first_run(desktop_shortcut_created: &mut bool) -> bool {
    if *desktop_shortcut_created {
        return false;
    }

    // If an installer/previous run already placed `Discord Lite.lnk`, just mark it recorded.
    if let Ok(desktop_dir) = resolve_desktop_dir()
        && desktop_dir.join(SHORTCUT_FILE_NAME).is_file()
    {
        *desktop_shortcut_created = true;
        return true;
    }

    let Ok(exe_path) = std::env::current_exe() else {
        tracing::warn!("Could not resolve current_exe() for first-run Desktop shortcut");
        return false;
    };

    match create_desktop_shortcut_for_exe(&exe_path) {
        Ok(lnk) => {
            tracing::info!("Created first-run Desktop shortcut at {}", lnk.display());
            *desktop_shortcut_created = true;
            true
        }
        Err(err) => {
            tracing::warn!("First-run Desktop shortcut skipped: {err}");
            false
        }
    }
}

/// Non-Windows stub returning `false` without altering `settings.json`.
#[cfg(not(windows))]
pub fn ensure_desktop_shortcut_on_first_run(_desktop_shortcut_created: &mut bool) -> bool {
    false
}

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
