use std::io::{self, Write};

use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::window::WindowBuilder;
use wry::WebViewBuilder;

/// Stdout protocol prefix used by `--auth-popup` to hand off the session token to the parent.
pub const AUTH_TOKEN_PREFIX: &str = "DISCORD_NATIVE_AUTH_TOKEN:";

/// Runs a temporary visible Edge WebView2 window pointing at `https://discord.com/login`
/// so the user can complete official Discord login (Email/Password + hCaptcha or QR)
/// directly in a real browser UI.
///
/// Key properties:
/// - Does NOT patch `fetch`, `XMLHttpRequest`, CSS, or touch `hcaptcha.com` iframes on `/login`.
/// - Only after Discord redirects the top-level frame to `/channels/*` (login succeeded),
///   reads the session token from same-origin `localStorage`, writes `AUTH_TOKEN_PREFIX + token`
///   to piped stdout, and exits immediately so Windows reclaims 100% of WebView2 RAM.
pub fn run_auth_popup() -> Result<(), Box<dyn std::error::Error>> {
    let event_loop = EventLoopBuilder::<String>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let window = WindowBuilder::new()
        .with_title("Đăng nhập Discord (Xác thực hCaptcha)")
        .with_inner_size(LogicalSize::new(980.0, 720.0))
        .with_min_inner_size(LogicalSize::new(640.0, 520.0))
        .build(&event_loop)?;

    // Non-invasive watcher: stays 100% dormant on /login and in all iframes (hCaptcha/Cloudflare).
    // Only triggers once Discord navigates the top-level window into /channels/* after login.
    let watcher_js = r#"(function() {
        if (window.top !== window.self) return;
        const host = (location.hostname || "").toLowerCase();
        if (host !== "discord.com" && !host.endsWith(".discord.com")) return;

        let sent = false;
        function tryReadToken() {
            if (sent) return;
            const path = location.pathname || "";
            if (!path.startsWith("/channels")) return;

            try {
                // Discord removes window.localStorage on the main window; a temporary
                // same-origin iframe restores read access without patching any API.
                const iframe = document.createElement("iframe");
                iframe.style.display = "none";
                document.body.appendChild(iframe);
                const raw = iframe.contentWindow && iframe.contentWindow.localStorage
                    ? iframe.contentWindow.localStorage.getItem("token")
                    : null;
                iframe.remove();
                if (raw) {
                    const clean = raw.replace(/^"+|"+$/g, "").trim();
                    if (clean.length >= 20 && window.ipc && typeof window.ipc.postMessage === "function") {
                        sent = true;
                        window.ipc.postMessage(clean);
                    }
                }
            } catch (_) {
                // Retry on next tick until DOM/body is ready.
            }
        }

        setInterval(tryReadToken, 600);
    })();"#;

    let mut webview = Some(
        WebViewBuilder::new()
            .with_url("https://discord.com/login")
            .with_initialization_script(watcher_js)
            .with_ipc_handler(move |req| {
                let token = req.body().trim().to_string();
                if !token.is_empty() {
                    let _ = proxy.send_event(token);
                }
            })
            .build(&window)?,
    );

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;

        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                let _ = webview.take();
                *control_flow = ControlFlow::Exit;
            }
            Event::UserEvent(token) => {
                let mut stdout = io::stdout().lock();
                let _ = writeln!(stdout, "{AUTH_TOKEN_PREFIX}{token}");
                let _ = stdout.flush();
                // Drop WebView cleanly before exiting so msedgewebview2.exe terminates immediately.
                let _ = webview.take();
                *control_flow = ControlFlow::Exit;
            }
            _ => {}
        }
    });
}
