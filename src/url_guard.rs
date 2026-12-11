use url::Url;

/// Checks whether a top-level URL should stay inside the Discord Lite WebView.
///
/// Only HTTPS Discord domains and official authentication/challenge domains used
/// during Discord login/2FA are allowed in-app; all other links open externally.
pub fn is_in_app_url(raw_url: &str) -> bool {
    let Ok(parsed) = Url::parse(raw_url) else {
        return false;
    };

    if parsed.scheme() != "https" {
        return false;
    }

    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host_lower = host.to_ascii_lowercase();

    host_lower == "discord.com"
        || host_lower.ends_with(".discord.com")
        || host_lower == "discordapp.com"
        || host_lower.ends_with(".discordapp.com")
        || host_lower == "discord.gg"
        || host_lower == "hcaptcha.com"
        || host_lower.ends_with(".hcaptcha.com")
        || host_lower == "challenges.cloudflare.com"
        || host_lower == "accounts.google.com"
}

/// Decides whether the WebView should navigate to `raw_url`.
///
/// Returns `true` for Discord-owned URLs; for safe external URLs, launches the
/// user's default browser and returns `false` so Discord stays open.
pub fn handle_navigation(raw_url: &str) -> bool {
    if is_in_app_url(raw_url) {
        return true;
    }
    open_external_if_safe(raw_url);
    false
}

/// Opens an external URL in the system default browser only if its scheme is safe
/// (`http`, `https`, or `mailto`).
///
/// Security: rejects `javascript:`, `file:`, `data:`, `vbscript:`, etc., and delegates
/// to `webbrowser::open` (ShellExecuteW on Windows, never `cmd /C start`).
pub fn open_external_if_safe(raw_url: &str) {
    let Ok(parsed) = Url::parse(raw_url) else {
        tracing::warn!("Blocked malformed external URL");
        return;
    };

    let scheme = parsed.scheme();
    if !matches!(scheme, "http" | "https" | "mailto") {
        tracing::warn!(scheme, "Blocked unsafe external URL scheme");
        return;
    }

    if let Err(e) = webbrowser::open(parsed.as_str()) {
        tracing::warn!(error = %e, "Failed to open external URL in default browser");
    }
}
