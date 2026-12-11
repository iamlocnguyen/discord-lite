#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod lite_css;
mod single_instance;
mod tray;
mod url_guard;

use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::window::WindowBuilder;
use tracing_subscriber::EnvFilter;
use wry::{NewWindowResponse, WebContext, WebViewBuilder};
#[cfg(windows)]
use wry::{MemoryUsageLevel, WebViewBuilderExtWindows, WebViewExtWindows};

use crate::single_instance::{SingleInstanceGuard, WINDOW_TITLE};
use crate::tray::{AppTray, UserEvent};

/// Official Discord Web App entry URL.
const DISCORD_APP_URL: &str = "https://discord.com/app";

/// Safe low-memory Chromium / Edge WebView2 flags that preserve WebGL/GPU/Canvas.
///
/// Why we do NOT pass `--disable-gpu`, `--disable-webgl*`, `--disable-software-rasterizer`,
/// or `--disable-site-isolation-trials`: Discord's hCaptcha human verification requires
/// real WebGL/Canvas and isolated iframes; disabling them causes an infinite CAPTCHA loop.
///
/// - `--renderer-process-limit=1` & `--js-flags=--max-old-space-size=64`: cap V8 heap
///   growth without breaking graphics/hCaptcha checks.
/// - `--disk-cache-size` / `--media-cache-size`: bound caches to 5 MB.
#[cfg(windows)]
const LOW_MEMORY_BROWSER_ARGS: &str = concat!(
    "--renderer-process-limit=1 ",
    "--js-flags=--max-old-space-size=64 ",
    "--disk-cache-size=5242880 ",
    "--media-cache-size=5242880 ",
    "--disable-background-networking ",
    "--disable-default-apps ",
    "--no-first-run ",
    "--disable-breakpad ",
    "--disable-extensions ",
    "--disable-component-update ",
    "--disable-domain-reliability ",
    "--disable-sync ",
    "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection,Translate,MediaRouter,OptimizationHints,InterestFeedContentSuggestions"
);

/// Builds a configured Edge WebView2 instance pointing at `DISCORD_APP_URL`
/// and immediately places it into `MemoryUsageLevel::Low` on Windows.
///
/// Reuses `web_context` so persistent Cookies/IndexedDB sessions survive
/// across Park/Wake cycles without requiring re-login.
///
/// # Errors
/// Returns `wry::Error` if the WebView2 controller cannot be created.
fn build_discord_webview(
    window: &tao::window::Window,
    web_context: &mut WebContext,
    lite_mode: bool,
) -> Result<wry::WebView, wry::Error> {
    let builder = WebViewBuilder::new_with_web_context(web_context)
        .with_url(DISCORD_APP_URL)
        .with_initialization_script(lite_css::init_script(lite_mode))
        .with_navigation_handler(|url| url_guard::handle_navigation(&url))
        .with_new_window_req_handler(|url, _features| {
            url_guard::open_external_if_safe(&url);
            NewWindowResponse::Deny
        });

    #[cfg(windows)]
    let builder = builder.with_additional_browser_args(LOW_MEMORY_BROWSER_ARGS);

    let webview = builder.build(window)?;

    // Instruct WebView2 to stay in Low memory target mode from startup.
    #[cfg(windows)]
    if let Err(e) = webview.set_memory_usage_level(MemoryUsageLevel::Low) {
        tracing::warn!(error = %e, "Failed to set WebView2 Low memory usage level");
    }

    Ok(webview)
}

/// Hides the window to the System Tray.
///
/// When `park` is `true`, drops `webview` completely so Windows terminates all
/// `msedgewebview2.exe` child processes (bringing total RAM down to ~4–6 MB).
/// When `park` is `false`, keeps the WebView alive in `MemoryUsageLevel::Low`
/// so Voice calls and live desktop notifications continue in the background.
fn hide_to_tray(
    window: &tao::window::Window,
    webview: &mut Option<wry::WebView>,
    park: bool,
    is_visible: &mut bool,
) {
    if park {
        // Explicit drop releases the COM WebView2 controller and shuts down msedgewebview2.exe.
        *webview = None;
        tracing::info!("Parked Discord Lite (WebView2 unloaded to minimize RAM)");
    } else if let Some(wv) = webview.as_ref() {
        let _ = wv.set_visible(false);
        #[cfg(windows)]
        let _ = wv.set_memory_usage_level(MemoryUsageLevel::Low);
    }
    window.set_visible(false);
    *is_visible = false;
}

/// Restores the window from the System Tray and wakes WebView2 if it was parked.
///
/// Never panics if WebView2 recreation fails: logs the error and keeps the host alive.
fn show_and_wake(
    window: &tao::window::Window,
    web_context: &mut WebContext,
    webview: &mut Option<wry::WebView>,
    lite_mode: bool,
    is_visible: &mut bool,
) {
    window.set_visible(true);
    window.set_minimized(false);
    window.set_focus();

    if let Some(wv) = webview.as_ref() {
        let _ = wv.set_visible(true);
    } else {
        match build_discord_webview(window, web_context, lite_mode) {
            Ok(wv) => {
                *webview = Some(wv);
                tracing::info!("Woke Discord Lite (WebView2 recreated with persistent session)");
            }
            Err(e) => {
                tracing::error!(error = %e, "Failed to recreate WebView2 after Park");
            }
        }
    }

    *is_visible = true;
}

/// Application entry point.
///
/// Enforces single-instance execution, initializes persistent Edge WebView2
/// session storage under `%LOCALAPPDATA%\DiscordLite\data\webview2`, mounts
/// the Windows System Tray, and runs the `tao` native event loop.
fn main() {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("discord_lite=info,warn"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    // Prevent two instances from racing on the same WebView2 User Data Folder.
    let Some(_instance_guard) = SingleInstanceGuard::acquire() else {
        tracing::info!("Another Discord Lite instance is already running; focused existing window");
        return;
    };

    if let Err(err) = run_app() {
        tracing::error!(error = %err, "Discord Lite exited with error");
    }
}

/// Builds the window, WebView2 instance, and System Tray, then enters the event loop.
fn run_app() -> Result<(), Box<dyn std::error::Error>> {
    let mut cfg = config::load_config();
    let data_dir = config::webview_data_dir()?;

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let window = WindowBuilder::new()
        .with_title(WINDOW_TITLE)
        .with_inner_size(LogicalSize::new(1200.0, 760.0))
        .with_min_inner_size(LogicalSize::new(800.0, 540.0))
        .build(&event_loop)?;

    let tray = match AppTray::build(proxy, cfg.lite_mode, cfg.keep_alive_in_tray) {
        Ok(t) => Some(t),
        Err(e) => {
            tracing::warn!(error = %e, "Failed to initialize system tray; continuing without tray");
            None
        }
    };

    let mut web_context = WebContext::new(Some(data_dir));
    let mut webview = Some(build_discord_webview(
        &window,
        &mut web_context,
        cfg.lite_mode,
    )?);

    let mut is_visible = true;

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;

        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                if tray.is_some() {
                    hide_to_tray(
                        &window,
                        &mut webview,
                        !cfg.keep_alive_in_tray,
                        &mut is_visible,
                    );
                } else {
                    webview = None;
                    *control_flow = ControlFlow::Exit;
                }
            }
            // If a second instance restores a hidden/parked window via Win32 ShowWindow
            // (even when Windows blocks SetForegroundWindow from firing Focused(true)),
            // detect the visibility transition and wake WebView2 automatically.
            Event::WindowEvent {
                event: WindowEvent::Focused(true),
                ..
            }
            | Event::RedrawRequested(_)
            | Event::MainEventsCleared => {
                if !is_visible && window.is_visible() {
                    show_and_wake(
                        &window,
                        &mut web_context,
                        &mut webview,
                        cfg.lite_mode,
                        &mut is_visible,
                    );
                }
            }
            Event::UserEvent(user_ev) => match user_ev {
                UserEvent::ToggleWindow => {
                    if is_visible {
                        hide_to_tray(
                            &window,
                            &mut webview,
                            !cfg.keep_alive_in_tray,
                            &mut is_visible,
                        );
                    } else {
                        show_and_wake(
                            &window,
                            &mut web_context,
                            &mut webview,
                            cfg.lite_mode,
                            &mut is_visible,
                        );
                    }
                }
                UserEvent::ParkNow => {
                    // Force deep-sleep even when keep_alive_in_tray is enabled.
                    hide_to_tray(&window, &mut webview, true, &mut is_visible);
                }
                UserEvent::ToggleLiteMode => {
                    cfg.lite_mode = !cfg.lite_mode;
                    if let Some(ref t) = tray {
                        t.lite_mode_item.set_checked(cfg.lite_mode);
                    }
                    config::save_config(&cfg);
                    if let Some(ref wv) = webview {
                        let _ = wv.evaluate_script(&lite_css::toggle_script(cfg.lite_mode));
                    }
                }
                UserEvent::ToggleKeepAlive => {
                    cfg.keep_alive_in_tray = !cfg.keep_alive_in_tray;
                    if let Some(ref t) = tray {
                        t.keep_alive_item.set_checked(cfg.keep_alive_in_tray);
                    }
                    config::save_config(&cfg);
                    // If user turned off keep-alive while already hidden, park immediately to free RAM.
                    if !cfg.keep_alive_in_tray && !is_visible && webview.is_some() {
                        webview = None;
                        tracing::info!("Parked hidden WebView2 after disabling keep-alive");
                    }
                }
                UserEvent::ReloadPage => {
                    if let Some(ref wv) = webview {
                        let _ = wv.load_url(DISCORD_APP_URL);
                    } else {
                        // Reloading while parked wakes the window cleanly.
                        show_and_wake(
                            &window,
                            &mut web_context,
                            &mut webview,
                            cfg.lite_mode,
                            &mut is_visible,
                        );
                    }
                }
                UserEvent::QuitApp => {
                    // Drop WebView before exiting so child msedgewebview2.exe processes exit cleanly.
                    webview = None;
                    *control_flow = ControlFlow::Exit;
                }
            },
            _ => {}
        }
    });
}
