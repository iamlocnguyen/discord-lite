/// CSS rules applied when "Chế độ Siêu Nhẹ" (Lite Mode) is enabled.
///
/// Reduces GPU/CPU/RAM work by disabling continuous animations/transitions,
/// backdrop blur/shadows, promotional Nitro/Shop/Quest upsells, and decorative
/// profile/avatar effect overlays without altering core chat DOM structure.
const LITE_CSS: &str = r#"
*, *::before, *::after {
    animation-duration: 0.01ms !important;
    animation-iteration-count: 1 !important;
    transition-duration: 0.01ms !important;
    scroll-behavior: auto !important;
    backdrop-filter: none !important;
    box-shadow: none !important;
}
a[href="/store"],
a[href="/shop"],
a[href="/quest-home"],
[class*="profileEffects"],
[class*="avatarDecoration"] {
    display: none !important;
}
"#;

/// Builds the initialization JavaScript injected before `window.onload`.
///
/// Responsibilities when Lite Mode is enabled:
/// 1. Injects `<style id="discord-lite-css">` to stop CSS animations/blur and hide upsell clutter.
/// 2. Drops Discord's high-frequency telemetry calls (`/api/v9/science`, `/api/v9/metrics`)
///    in `window.fetch` and `navigator.sendBeacon` without touching auth, hCaptcha, DM, or Voice.
/// 3. Exposes `window.__discordLiteSetMode(bool)` so the System Tray can toggle Lite Mode
///    live without reloading Discord.
pub fn init_script(enabled: bool) -> String {
    let css_json = serde_json::to_string(LITE_CSS).unwrap_or_else(|_| "\"\"".to_string());
    format!(
        r#"(function() {{
    // Never run inside subframes (e.g. hCaptcha / Cloudflare challenge iframes)
    // or on login/register pages so anti-bot integrity checks stay 100% untouched.
    if (window.top !== window.self) return;
    const host = (location.hostname || "").toLowerCase();
    if (host !== "discord.com" && !host.endsWith(".discord.com")) return;
    const path = location.pathname || "";
    if (path.startsWith("/login") || path.startsWith("/register")) return;

    const STYLE_ID = "discord-lite-css";
    const CSS_TEXT = {css_json};
    let liteEnabled = {enabled};

    function isTelemetryUrl(url) {{
        if (typeof url !== "string") return false;
        return url.includes("/api/v9/science")
            || url.includes("/api/v9/metrics")
            || url.includes("/api/v10/science");
    }}

    // Wrap fetch once so toggling Lite Mode dynamically turns telemetry blocking on/off.
    if (typeof window.fetch === "function" && !window.__discordLiteFetchPatched) {{
        window.__discordLiteFetchPatched = true;
        const origFetch = window.fetch.bind(window);
        window.fetch = function(input, init) {{
            if (liteEnabled) {{
                const url = typeof input === "string"
                    ? input
                    : (input && typeof input.url === "string" ? input.url : "");
                if (isTelemetryUrl(url)) {{
                    return Promise.resolve(new Response(null, {{ status: 204 }}));
                }}
            }}
            return origFetch(input, init);
        }};
    }}

    // Also drop beacon-based telemetry when Lite Mode is active.
    if (navigator && typeof navigator.sendBeacon === "function" && !window.__discordLiteBeaconPatched) {{
        window.__discordLiteBeaconPatched = true;
        const origBeacon = navigator.sendBeacon.bind(navigator);
        navigator.sendBeacon = function(url, data) {{
            if (liteEnabled && isTelemetryUrl(url)) {{
                return true;
            }}
            return origBeacon(url, data);
        }};
    }}

    function staticizeAnimatedAvatars() {{
        if (!liteEnabled || !document.images) return;
        const imgs = document.querySelectorAll('img[src*="cdn.discordapp.com/avatars/"], img[src*="cdn.discordapp.com/banners/"]');
        for (let i = 0; i < imgs.length; i++) {{
            const src = imgs[i].getAttribute("src") || "";
            if (src.includes(".gif")) {{
                imgs[i].setAttribute("src", src.replace(/\.gif(\?|$)/, ".webp$1"));
            }}
        }}
    }}

    let observer = null;
    function ensureObserver(on) {{
        if (!on) {{
            if (observer) {{
                observer.disconnect();
                observer = null;
            }}
            return;
        }}
        staticizeAnimatedAvatars();
        if (!observer && document.body && typeof MutationObserver === "function") {{
            let scheduled = false;
            observer = new MutationObserver(function() {{
                if (scheduled) return;
                scheduled = true;
                setTimeout(function() {{
                    scheduled = false;
                    staticizeAnimatedAvatars();
                }}, 800);
            }});
            observer.observe(document.body, {{ childList: true, subtree: true }});
        }}
    }}

    function applyLiteMode(on) {{
        liteEnabled = !!on;
        const existing = document.getElementById(STYLE_ID);
        if (liteEnabled) {{
            if (!existing) {{
                const style = document.createElement("style");
                style.id = STYLE_ID;
                style.textContent = CSS_TEXT;
                (document.head || document.documentElement).appendChild(style);
            }}
        }} else if (existing) {{
            existing.remove();
        }}
        ensureObserver(liteEnabled);
    }}

    window.__discordLiteSetMode = applyLiteMode;

    if (document.readyState === "loading") {{
        document.addEventListener("DOMContentLoaded", function() {{
            applyLiteMode(liteEnabled);
        }}, {{ once: true }});
    }} else {{
        applyLiteMode(liteEnabled);
    }}
}})();"#
    )
}

/// Returns a tiny JS snippet to toggle Lite Mode live inside an already-loaded WebView.
pub fn toggle_script(enabled: bool) -> String {
    format!("if (window.__discordLiteSetMode) {{ window.__discordLiteSetMode({enabled}); }}")
}
