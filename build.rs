//! Embeds `assets/discord.ico` and Windows `VERSIONINFO` (`FileDescription = "Discord Lite"`,
//! `ProductName = "Discord Lite"`) into `discord-lite.exe` so Windows Task Manager,
//! File Explorer, and Notifications display "Discord Lite" with the Discord icon.
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/discord.ico");
    println!("cargo:rerun-if-env-changed=DISCORD_LITE_VERSION");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir =
        PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR missing"));
    let ico_path = manifest_dir.join("assets").join("discord.ico");
    if !ico_path.is_file() {
        return;
    }

    let raw_version = env::var("DISCORD_LITE_VERSION")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| env::var("CARGO_PKG_VERSION").ok())
        .unwrap_or_else(|| "0.1.0".to_string());
    let (maj, min, pat) = parse_win_semver(&raw_version);
    let ver_comma = format!("{maj},{min},{pat},0");
    let ver_dot = format!("{maj}.{min}.{pat}.0");

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR missing"));
    let rc_path = out_dir.join("discord.rc");
    let obj_path = out_dir.join("discord_res.o");
    let res_path = out_dir.join("discord_res.res");

    let ico_escaped = ico_path.to_string_lossy().replace('\\', "\\\\");
    let rc_content = format!(
        r#"1 ICON "{ico_escaped}"
1 VERSIONINFO
FILEVERSION {ver_comma}
PRODUCTVERSION {ver_comma}
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "CompanyName", "Discord Lite"
      VALUE "FileDescription", "Discord Lite"
      VALUE "FileVersion", "{ver_dot}"
      VALUE "InternalName", "Discord Lite"
      VALUE "ProductName", "Discord Lite"
      VALUE "ProductVersion", "{ver_dot}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x0409, 1200
  END
END
"#
    );
    fs::write(&rc_path, rc_content).expect("Failed to write discord.rc");

    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();

    // On MSVC targets, prefer Windows SDK rc.exe (supports x86/x64/arm64).
    if target_env == "msvc"
        && let Some(rc_exe) = find_windows_sdk_rc()
        && let Ok(s) = Command::new(rc_exe)
            .args(["/nologo", "/fo"])
            .arg(&res_path)
            .arg(&rc_path)
            .status()
        && s.success()
    {
        println!("cargo:rustc-link-arg={}", res_path.display());
        return;
    }

    let windres_format = match target_arch.as_str() {
        "x86" => Some("pe-i386"),
        "x86_64" => Some("pe-x86-64"),
        _ => None,
    };
    let Some(format) = windres_format else {
        return;
    };

    let windres = find_windres_executable(&manifest_dir);
    let status = Command::new(&windres)
        .args([
            rc_path.to_str().unwrap(),
            "-F",
            format,
            "-O",
            "coff",
            "-o",
            obj_path.to_str().unwrap(),
        ])
        .status();

    if let Ok(s) = status
        && s.success()
    {
        println!("cargo:rustc-link-arg={}", obj_path.display());
    }
}

/// Resolves `windres.exe` from `CC_x86_64_pc_windows_gnu`, local portable `env/mingw64`, or `PATH`.
fn find_windres_executable(manifest_dir: &Path) -> PathBuf {
    if let Ok(cc) = env::var("CC_x86_64_pc_windows_gnu")
        && let Some(bin_dir) = Path::new(&cc).parent()
    {
        let candidate = bin_dir.join("windres.exe");
        if candidate.is_file() {
            return candidate;
        }
    }

    let local_portable = manifest_dir
        .join("env")
        .join("mingw64")
        .join("bin")
        .join("windres.exe");
    if local_portable.is_file() {
        return local_portable;
    }

    PathBuf::from("windres")
}

/// Locates `rc.exe` in `PATH` or the newest Windows 10/11 SDK bin folder for MSVC CI builds.
fn find_windows_sdk_rc() -> Option<PathBuf> {
    if Command::new("rc.exe").arg("/?").output().is_ok() {
        return Some(PathBuf::from("rc.exe"));
    }
    let pf86 = env::var_os("ProgramFiles(x86)")
        .or_else(|| env::var_os("ProgramFiles"))
        .map(PathBuf::from)?;
    let bin_root = pf86.join("Windows Kits").join("10").join("bin");
    let mut versions: Vec<PathBuf> = fs::read_dir(bin_root)
        .ok()?
        .filter_map(|e| e.ok().map(|d| d.path()))
        .filter(|p| p.is_dir())
        .collect();
    versions.sort();
    let host_arch = match env::consts::ARCH {
        "aarch64" => "arm64",
        "x86" => "x86",
        _ => "x64",
    };
    for ver in versions.into_iter().rev() {
        let candidate = ver.join(host_arch).join("rc.exe");
        if candidate.is_file() {
            return Some(candidate);
        }
        let fallback = ver.join("x64").join("rc.exe");
        if fallback.is_file() {
            return Some(fallback);
        }
    }
    None
}

/// Parses a `MAJOR.MINOR.PATCH` version string into 16-bit Windows VERSIONINFO components.
fn parse_win_semver(raw: &str) -> (u16, u16, u16) {
    let mut parts = raw
        .trim()
        .trim_start_matches('v')
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse::<u16>().ok());
    (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(1),
        parts.next().unwrap_or(0),
    )
}
