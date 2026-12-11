use std::fs;
use std::io::Write;
use std::path::PathBuf;

/// 4-byte magic prefix identifying a DPAPI-protected Discord Lite session file.
const SESSION_MAGIC: &[u8; 4] = b"DLTS";

/// Upper bound on `session.bin` size (16 KB) to guard against malformed/corrupt files.
const MAX_SESSION_FILE_BYTES: usize = 16 * 1024;

/// Resolves `%LOCALAPPDATA%\DiscordLite\session.bin`, creating the directory if needed.
fn session_file_path() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")?;
    let dir = PathBuf::from(base).join("DiscordLite");
    fs::create_dir_all(&dir).ok()?;
    Some(dir.join("session.bin"))
}

/// Resolves the legacy `%LOCALAPPDATA%\DiscordNative\session.bin` path (without creating it)
/// for one-time seamless session migration.
fn legacy_session_file_path() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(base).join("DiscordNative").join("session.bin"))
}

/// Encrypts `token` with Windows DPAPI (current-user scope, no UI prompt) and writes it
/// atomically to `%LOCALAPPDATA%\DiscordLite\session.bin`.
///
/// Never writes plaintext tokens to disk. Logs a warning on failure without crashing.
pub fn save_session_token(token: &str) {
    let Some(path) = session_file_path() else {
        tracing::warn!("LOCALAPPDATA unavailable; skipping session persistence");
        return;
    };

    let encrypted = match protect_bytes(token.as_bytes()) {
        Ok(bytes) => bytes,
        Err(e) => {
            tracing::warn!(error = %e, "DPAPI encryption failed; session not saved");
            return;
        }
    };

    let mut payload = Vec::with_capacity(SESSION_MAGIC.len() + encrypted.len());
    payload.extend_from_slice(SESSION_MAGIC);
    payload.extend_from_slice(&encrypted);

    // Atomic write via temporary sibling file so abrupt termination never corrupts session.bin.
    let tmp_path = path.with_extension("bin.tmp");
    let write_res = (|| -> std::io::Result<()> {
        let mut f = fs::File::create(&tmp_path)?;
        f.write_all(&payload)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp_path, &path)?;
        Ok(())
    })();

    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp_path);
        tracing::warn!(error = %e, "Failed to persist DPAPI session file");
    }
}

/// Reads and decrypts a single DPAPI-protected session file.
fn read_session_from_path(path: &PathBuf) -> Option<String> {
    let raw = fs::read(path).ok()?;
    if raw.len() <= SESSION_MAGIC.len() || raw.len() > MAX_SESSION_FILE_BYTES {
        return None;
    }
    if &raw[..SESSION_MAGIC.len()] != SESSION_MAGIC {
        return None;
    }
    let plain = unprotect_bytes(&raw[SESSION_MAGIC.len()..]).ok()?;
    let token = String::from_utf8(plain).ok()?;
    if token.trim().is_empty() {
        None
    } else {
        Some(token)
    }
}

/// Loads and decrypts the saved session token from `%LOCALAPPDATA%\DiscordLite\session.bin`.
///
/// Falls back once to the legacy `%LOCALAPPDATA%\DiscordNative\session.bin` path if present
/// and migrates it to `DiscordLite\session.bin` so existing logins stay intact.
/// Returns `None` if no valid file exists or DPAPI decryption fails (never panics).
pub fn load_session_token() -> Option<String> {
    if let Some(path) = session_file_path()
        && let Some(token) = read_session_from_path(&path)
    {
        return Some(token);
    }
    if let Some(legacy_path) = legacy_session_file_path()
        && let Some(token) = read_session_from_path(&legacy_path)
    {
        save_session_token(&token);
        let _ = fs::remove_file(legacy_path);
        return Some(token);
    }
    None
}

/// Removes `%LOCALAPPDATA%\DiscordLite\session.bin` (and any legacy `DiscordNative\session.bin`)
/// on explicit logout or when Discord rejects a saved token with 401/4004.
pub fn clear_session_token() {
    if let Some(path) = session_file_path() {
        let _ = fs::remove_file(path);
    }
    if let Some(legacy_path) = legacy_session_file_path() {
        let _ = fs::remove_file(legacy_path);
    }
}

/// RAII guard for buffers allocated by Windows `CryptProtectData` / `CryptUnprotectData`.
#[cfg(windows)]
struct LocalMemGuard(*mut u8);

#[cfg(windows)]
impl Drop for LocalMemGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Pointer was allocated by Windows DPAPI and must be freed via LocalFree.
            unsafe {
                windows_sys::Win32::Foundation::LocalFree(self.0.cast());
            }
        }
    }
}

/// Encrypts `plain` using Windows DPAPI (`CryptProtectData`, current-user scope).
#[cfg(windows)]
fn protect_bytes(plain: &[u8]) -> Result<Vec<u8>, String> {
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData,
    };

    if plain.is_empty() {
        return Err("Empty plaintext".to_string());
    }

    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(plain.len()).map_err(|_| "Plaintext too large".to_string())?,
        pbData: plain.as_ptr() as *mut u8,
    };
    let mut out_blob = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };

    // SAFETY: `in_blob` points to valid `plain` bytes for the duration of the call;
    // `out_blob` is owned by Windows and freed via `LocalMemGuard`.
    let ok = unsafe {
        CryptProtectData(
            &in_blob,
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };

    if ok == 0 || out_blob.pbData.is_null() {
        return Err("CryptProtectData failed".to_string());
    }

    let _guard = LocalMemGuard(out_blob.pbData);
    // SAFETY: `out_blob.pbData` is valid for `out_blob.cbData` bytes until `_guard` drops.
    let slice = unsafe { std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize) };
    Ok(slice.to_vec())
}

/// Decrypts `cipher` using Windows DPAPI (`CryptUnprotectData`, current-user scope).
#[cfg(windows)]
fn unprotect_bytes(cipher: &[u8]) -> Result<Vec<u8>, String> {
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptUnprotectData,
    };

    if cipher.is_empty() {
        return Err("Empty ciphertext".to_string());
    }

    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(cipher.len()).map_err(|_| "Ciphertext too large".to_string())?,
        pbData: cipher.as_ptr() as *mut u8,
    };
    let mut out_blob = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };

    // SAFETY: `in_blob` points to valid `cipher` bytes; `out_blob` is freed by `LocalMemGuard`.
    let ok = unsafe {
        CryptUnprotectData(
            &in_blob,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };

    if ok == 0 || out_blob.pbData.is_null() {
        return Err("CryptUnprotectData failed".to_string());
    }

    let _guard = LocalMemGuard(out_blob.pbData);
    // SAFETY: `out_blob.pbData` is valid for `out_blob.cbData` bytes until `_guard` drops.
    let slice = unsafe { std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize) };
    Ok(slice.to_vec())
}

#[cfg(not(windows))]
fn protect_bytes(_plain: &[u8]) -> Result<Vec<u8>, String> {
    Err("DPAPI is only supported on Windows".to_string())
}

#[cfg(not(windows))]
fn unprotect_bytes(_cipher: &[u8]) -> Result<Vec<u8>, String> {
    Err("DPAPI is only supported on Windows".to_string())
}
