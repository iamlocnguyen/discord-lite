use std::ffi::OsString;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::models::is_safe_https_url;

/// Official GitHub Releases endpoint for `discord-lite`.
pub const GITHUB_LATEST_RELEASE_API: &str =
    "https://api.github.com/repos/iamlocnguyen/discord-lite/releases/latest";

/// Compiled package version from `Cargo.toml` (`MAJOR.MINOR.PATCH`).
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

const EXPECTED_ASSET_NAMES: &[&str] = if cfg!(target_arch = "x86_64") {
    &["DiscordLite-windows-x64.exe", "discord-lite.exe"]
} else if cfg!(target_arch = "aarch64") {
    &["DiscordLite-windows-arm64.exe", "discord-lite.exe"]
} else {
    &["DiscordLite-windows-x86.exe", "discord-lite.exe"]
};
const MAX_RELEASE_JSON_BYTES: usize = 2 * 1024 * 1024;
const MIN_UPDATE_EXE_BYTES: usize = 1024;
const MAX_UPDATE_EXE_BYTES: usize = 100 * 1024 * 1024;

/// Verified metadata for a newer GitHub Release binary ready for download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseUpdateInfo {
    pub version: String,
    pub download_url: String,
    pub sha256: Option<String>,
    pub sha256_url: Option<String>,
    pub html_url: String,
    pub release_notes: String,
}

/// Parses a strict `MAJOR.MINOR.PATCH` SemVer string (with optional leading `v`/`V`).
///
/// Rejects prerelease/build tags (`-alpha`, `+meta`), negative numbers, leading garbage,
/// or >3 components so unstable tags never auto-upgrade stable releases.
pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    if stripped.is_empty() {
        return None;
    }

    let mut parts = stripped.split('.');
    let major = parse_decimal_part(parts.next()?)?;
    let minor = parse_decimal_part(parts.next()?)?;
    let patch = parse_decimal_part(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// Parses one non-empty ASCII decimal SemVer component without signs or whitespace.
fn parse_decimal_part(part: &str) -> Option<u64> {
    if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    part.parse::<u64>().ok()
}

/// Returns `true` strictly when `candidate` parses to a higher SemVer tuple than `current`.
pub fn is_newer_version(candidate: &str, current: &str) -> bool {
    match (parse_semver(candidate), parse_semver(current)) {
        (Some(cand), Some(curr)) => cand > curr,
        _ => false,
    }
}

/// Validates that a download or API URL uses strict `https://` on GitHub-owned hosts.
///
/// Prevents open redirects or arbitrary third-party binary downloads if release JSON is tampered.
pub fn is_allowed_github_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if !trimmed.starts_with("https://") || !is_safe_https_url(trimmed) {
        return false;
    }
    let after_scheme = &trimmed["https://".len()..];
    let authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let host = match authority.split_once(':') {
        Some((h, "443")) => h,
        Some(_) => return false,
        None => authority,
    };
    let host_lower = host.to_ascii_lowercase();
    host_lower == "github.com"
        || host_lower.ends_with(".github.com")
        || host_lower == "githubusercontent.com"
        || host_lower.ends_with(".githubusercontent.com")
}

/// Extracts and normalizes a 64-character SHA-256 hex digest from raw text or `sha256:<hex>`.
pub fn parse_sha256_hex(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let without_prefix = trimmed
        .strip_prefix("sha256:")
        .or_else(|| trimmed.strip_prefix("SHA256:"))
        .unwrap_or(trimmed);
    let token = without_prefix.split_whitespace().next()?;
    if token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(token.to_ascii_lowercase())
}

/// Parses a GitHub Releases `/latest` JSON payload and checks whether a newer build exists.
///
/// Ignores drafts and prereleases. Requires a valid HTTPS GitHub asset named `discord-lite.exe`
/// when a newer version is advertised.
///
/// # Errors
/// Returns a Vietnamese error message on malformed JSON or missing/unsafe binary assets.
pub fn parse_github_release_json(
    json_str: &str,
    current_version: &str,
) -> Result<Option<ReleaseUpdateInfo>, String> {
    if json_str.len() > MAX_RELEASE_JSON_BYTES {
        return Err("Phản hồi thông tin phiên bản từ GitHub quá lớn.".to_string());
    }
    let val: Value = serde_json::from_str(json_str)
        .map_err(|_| "Dữ liệu phiên bản từ GitHub không đúng định dạng JSON.".to_string())?;

    if val.get("draft").and_then(Value::as_bool).unwrap_or(false)
        || val
            .get("prerelease")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    {
        return Ok(None);
    }

    let tag_name = val
        .get("tag_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Thiếu trường tag_name trong thông tin phát hành GitHub.".to_string())?;

    let Some(parsed) = parse_semver(tag_name) else {
        return Ok(None);
    };
    if !is_newer_version(tag_name, current_version) {
        return Ok(None);
    }

    let version_str = format!("{}.{}.{}", parsed.0, parsed.1, parsed.2);
    let html_url = val
        .get("html_url")
        .and_then(Value::as_str)
        .filter(|u| is_allowed_github_url(u))
        .unwrap_or("https://github.com/iamlocnguyen/discord-lite/releases")
        .to_string();
    let release_notes = val
        .get("body")
        .and_then(Value::as_str)
        .unwrap_or("")
        .chars()
        .take(800)
        .collect::<String>();

    let assets = val
        .get("assets")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            format!("Phiên bản v{version_str} chưa đính kèm danh sách tệp tải về.")
        })?;

    let mut exe_candidate: Option<(usize, String, Option<String>)> = None;
    let mut sha256_asset_url: Option<String> = None;

    for asset in assets {
        let name = asset
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let url = asset
            .get("browser_download_url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();

        if let Some(priority) = EXPECTED_ASSET_NAMES
            .iter()
            .position(|expected| name.eq_ignore_ascii_case(expected))
        {
            if !is_allowed_github_url(url) {
                return Err("Liên kết tải bản cập nhật không thuộc nguồn HTTPS GitHub hợp lệ.".to_string());
            }
            let digest = asset
                .get("digest")
                .and_then(Value::as_str)
                .and_then(parse_sha256_hex);
            let replace = exe_candidate
                .as_ref()
                .is_none_or(|(best_prio, _, _)| priority < *best_prio);
            if replace {
                exe_candidate = Some((priority, url.to_string(), digest));
            }
        } else if (name.eq_ignore_ascii_case("discord-lite.exe.sha256")
            || name.eq_ignore_ascii_case("DiscordLite-windows-x64.exe.sha256")
            || name.eq_ignore_ascii_case("SHA256SUMS.txt"))
            && is_allowed_github_url(url)
        {
            sha256_asset_url = Some(url.to_string());
        }
    }

    let Some((_, download_url, inline_sha256)) = exe_candidate else {
        return Err(format!(
            "Có bản v{version_str} nhưng chưa có tệp {} hoặc discord-lite.exe đính kèm.",
            EXPECTED_ASSET_NAMES[0]
        ));
    };

    Ok(Some(ReleaseUpdateInfo {
        version: version_str,
        download_url,
        sha256: inline_sha256,
        sha256_url: sha256_asset_url,
        html_url,
        release_notes,
    }))
}

/// Queries GitHub Releases `/latest` for a newer `discord-lite.exe` version.
///
/// # Errors
/// Returns a concise Vietnamese error string on network failure, rate limit (403/429),
/// missing releases (404), or invalid release metadata.
pub async fn check_latest_release(
    client: &reqwest::Client,
    api_url: &str,
    current_version: &str,
) -> Result<Option<ReleaseUpdateInfo>, String> {
    if !is_allowed_github_url(api_url) {
        return Err("URL kiểm tra cập nhật không hợp lệ.".to_string());
    }

    let resp = client
        .get(api_url)
        .timeout(Duration::from_secs(15))
        .header("User-Agent", format!("discord-lite/{current_version}"))
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| format!("Không thể kết nối GitHub để kiểm tra cập nhật: {e}"))?;

    let status = resp.status();
    if status.as_u16() == 404 {
        return Err("Kho GitHub chưa có bản phát hành (Release) nào.".to_string());
    }
    if status.as_u16() == 403 || status.as_u16() == 429 {
        return Err("GitHub tạm giới hạn lượt kiểm tra cập nhật, vui lòng thử lại sau.".to_string());
    }
    if !status.is_success() {
        return Err(format!("GitHub trả về mã lỗi HTTP {}.", status.as_u16()));
    }

    if let Some(len) = resp.content_length()
        && len as usize > MAX_RELEASE_JSON_BYTES
    {
        return Err("Dữ liệu phản hồi cập nhật vượt quá giới hạn cho phép.".to_string());
    }

    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("Lỗi đọc dữ liệu cập nhật: {e}"))?;
    if bytes.len() > MAX_RELEASE_JSON_BYTES {
        return Err("Dữ liệu phản hồi cập nhật vượt quá giới hạn cho phép.".to_string());
    }

    let text = std::str::from_utf8(&bytes)
        .map_err(|_| "Phản hồi từ GitHub không phải UTF-8 hợp lệ.".to_string())?;
    let parsed = parse_github_release_json(text, current_version)?;
    if !cfg!(windows) {
        return Ok(None);
    }
    Ok(parsed)
}

/// Verifies downloaded binary bounds, Windows PE (`MZ` + `PE\0\0`) header, and optional SHA-256.
///
/// Prevents HTML error pages, truncated downloads, or tampered binaries from replacing the `.exe`.
pub fn verify_pe_binary(bytes: &[u8], expected_sha256: Option<&str>) -> Result<(), String> {
    if bytes.len() < MIN_UPDATE_EXE_BYTES {
        return Err("Tệp cập nhật tải về quá nhỏ hoặc bị rỗng.".to_string());
    }
    if bytes.len() > MAX_UPDATE_EXE_BYTES {
        return Err("Tệp cập nhật vượt quá kích thước tối đa 100 MB.".to_string());
    }
    if !bytes.starts_with(b"MZ") || bytes.len() < 0x40 {
        return Err("Tệp tải về không phải tệp thực thi Windows (.exe) hợp lệ.".to_string());
    }
    let pe_offset = u32::from_le_bytes([bytes[0x3C], bytes[0x3D], bytes[0x3E], bytes[0x3F]]) as usize;
    if pe_offset.checked_add(4).is_none_or(|end| end > bytes.len())
        || &bytes[pe_offset..pe_offset + 4] != b"PE\0\0"
    {
        return Err("Phần đầu PE của tệp cập nhật bị hỏng hoặc không hợp lệ.".to_string());
    }

    if let Some(expected_raw) = expected_sha256 {
        let expected = parse_sha256_hex(expected_raw)
            .ok_or_else(|| "Mã kiểm tra SHA-256 của bản cập nhật không hợp lệ.".to_string())?;
        let digest = Sha256::digest(bytes);
        let mut actual = String::with_capacity(64);
        for b in digest {
            let _ = write!(&mut actual, "{b:02x}");
        }
        if actual != expected {
            return Err("Kiểm tra toàn vẹn SHA-256 thất bại — tệp tải về đã bị thay đổi.".to_string());
        }
    }

    Ok(())
}

/// Verifies the directory holding `target_exe` is writable before downloading a multi-MB update.
fn ensure_target_dir_writable(target_exe: &Path) -> Result<(), String> {
    let parent = target_exe
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| "Không xác định được thư mục chứa ứng dụng.".to_string())?;
    let probe = parent.join(format!(".discord-lite-write-test-{}.tmp", std::process::id()));
    std::fs::write(&probe, b"ok").map_err(|_| {
        "Không có quyền ghi vào thư mục ứng dụng (hãy đặt discord-lite.exe ngoài thư mục hệ thống)."
            .to_string()
    })?;
    let _ = std::fs::remove_file(&probe);
    Ok(())
}

/// Builds the sibling `.exe.new` staging path next to `target_exe`.
fn staged_new_path(target_exe: &Path) -> PathBuf {
    let mut name = target_exe
        .file_name()
        .map(OsString::from)
        .unwrap_or_else(|| OsString::from(EXPECTED_ASSET_NAMES[0]));
    name.push(".new");
    target_exe.with_file_name(name)
}

/// Builds the sibling `.exe.old` backup path next to `target_exe`.
fn backup_old_path(target_exe: &Path) -> PathBuf {
    let mut name = target_exe
        .file_name()
        .map(OsString::from)
        .unwrap_or_else(|| OsString::from(EXPECTED_ASSET_NAMES[0]));
    name.push(".old");
    target_exe.with_file_name(name)
}

/// Downloads the verified update binary to `<target_exe>.new`, reporting progress `0..=100`.
///
/// Cleans up partial `.new` files on any download, validation, or write failure.
pub async fn download_and_stage_update<F>(
    client: &reqwest::Client,
    info: &ReleaseUpdateInfo,
    target_exe: &Path,
    mut on_progress: F,
) -> Result<PathBuf, String>
where
    F: FnMut(u8),
{
    if !cfg!(windows) {
        return Err("Tự cập nhật tự động hiện chỉ hỗ trợ trên Windows (.exe).".to_string());
    }
    if !is_allowed_github_url(&info.download_url) {
        return Err("Liên kết tải bản cập nhật bị chặn vì không an toàn.".to_string());
    }
    ensure_target_dir_writable(target_exe)?;

    // Fetch optional companion .sha256 file when GitHub API didn't inline `digest`.
    let mut expected_sha = info.sha256.clone();
    if expected_sha.is_none()
        && let Some(ref sha_url) = info.sha256_url
        && is_allowed_github_url(sha_url)
        && let Ok(resp) = client
            .get(sha_url)
            .timeout(Duration::from_secs(10))
            .header("User-Agent", format!("discord-lite/{CURRENT_VERSION}"))
            .send()
            .await
        && resp.status().is_success()
        && let Ok(text) = resp.text().await
    {
        // Prefer the line matching the current Windows asset if SHA256SUMS contains multiple entries.
        for line in text.lines() {
            let matches_asset = EXPECTED_ASSET_NAMES.iter().any(|n| line.contains(n));
            if (matches_asset || text.lines().count() == 1)
                && let Some(hex) = parse_sha256_hex(line)
            {
                expected_sha = Some(hex);
                break;
            }
        }
    }

    let mut resp = client
        .get(&info.download_url)
        .timeout(Duration::from_secs(120))
        .header("User-Agent", format!("discord-lite/{CURRENT_VERSION}"))
        .send()
        .await
        .map_err(|e| format!("Không thể tải bản cập nhật: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!(
            "Tải bản cập nhật thất bại (HTTP {}).",
            resp.status().as_u16()
        ));
    }

    // Re-verify final post-redirect URL stays on an allowed HTTPS GitHub domain.
    if !is_allowed_github_url(resp.url().as_str()) {
        return Err("Chuyển hướng tải về đi qua tên miền không hợp lệ.".to_string());
    }

    let total_len = resp.content_length();
    if let Some(len) = total_len
        && len as usize > MAX_UPDATE_EXE_BYTES
    {
        return Err("Bản cập nhật vượt quá giới hạn 100 MB.".to_string());
    }

    let mut buf = Vec::with_capacity(total_len.map(|l| l as usize).unwrap_or(10 * 1024 * 1024));
    let mut last_pct = 0u8;
    on_progress(0);

    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("Kết nối bị gián đoạn khi đang tải bản cập nhật: {e}"))?
    {
        if buf.len().saturating_add(chunk.len()) > MAX_UPDATE_EXE_BYTES {
            return Err("Bản cập nhật vượt quá giới hạn 100 MB.".to_string());
        }
        buf.extend_from_slice(&chunk);
        if let Some(total) = total_len.filter(|&t| t > 0) {
            let pct = ((buf.len() as u64 * 100) / total).min(99) as u8;
            if pct != last_pct {
                last_pct = pct;
                on_progress(pct);
            }
        }
    }

    verify_pe_binary(&buf, expected_sha.as_deref())?;
    on_progress(100);

    let staged = staged_new_path(target_exe);
    let _ = std::fs::remove_file(&staged);
    if let Err(e) = std::fs::write(&staged, &buf) {
        let _ = std::fs::remove_file(&staged);
        return Err(format!("Không thể ghi tệp cập nhật tạm: {e}"));
    }

    Ok(staged)
}

/// Atomically swaps `staged_new_exe` into `target_exe` using Windows rename-while-running semantics.
///
/// Renames the running `target_exe` to `<target_exe>.old`, moves `staged_new_exe` into `target_exe`
/// (rolling back `.old` on failure), and spawns the updated binary with original arguments.
/// Note: `.old` cannot be deleted while the current process holds its image mapping; it is
/// cleaned up on startup by [`cleanup_old_executable_on_startup`].
pub fn apply_staged_update_and_spawn(
    staged_new_exe: &Path,
    target_exe: &Path,
    extra_args: &[OsString],
) -> Result<(), String> {
    if !staged_new_exe.is_file() {
        return Err("Không tìm thấy tệp cập nhật đã tải.".to_string());
    }

    let backup = backup_old_path(target_exe);
    let _ = std::fs::remove_file(&backup);

    if let Err(e) = std::fs::rename(target_exe, &backup) {
        let _ = std::fs::remove_file(staged_new_exe);
        return Err(format!("Không thể tạm dời phiên bản hiện tại: {e}"));
    }

    if let Err(e) = std::fs::rename(staged_new_exe, target_exe) {
        // Restore the original executable immediately so the installation is never left broken.
        let _ = std::fs::rename(&backup, target_exe);
        let _ = std::fs::remove_file(staged_new_exe);
        return Err(format!("Không thể kích hoạt phiên bản mới: {e}"));
    }

    let mut cmd = Command::new(target_exe);
    if let Some(parent) = target_exe.parent() {
        cmd.current_dir(parent);
    }
    cmd.args(extra_args);
    cmd.spawn().map_err(|e| {
        format!("Đã cập nhật tệp thành công nhưng không thể tự mở lại ({e}). Hãy mở lại ứng dụng thủ công.")
    })?;

    Ok(())
}

/// Removes leftover `<exe>.old` / `<exe>.new` staging files from a prior self-update.
///
/// Runs a brief non-blocking retry loop on a background thread in case the previous process
/// takes a few milliseconds to release its executable image lock during restart.
pub fn cleanup_old_executable_on_startup() {
    let Ok(current_exe) = std::env::current_exe() else {
        return;
    };
    let old_path = backup_old_path(&current_exe);
    let new_path = staged_new_path(&current_exe);

    if !old_path.exists() && !new_path.exists() {
        return;
    }

    std::thread::spawn(move || {
        for attempt in 0..5 {
            let old_done = !old_path.exists() || std::fs::remove_file(&old_path).is_ok();
            let new_done = !new_path.exists() || std::fs::remove_file(&new_path).is_ok();
            if old_done && new_done {
                break;
            }
            if attempt < 4 {
                std::thread::sleep(Duration::from_millis(150));
            }
        }
    });
}
