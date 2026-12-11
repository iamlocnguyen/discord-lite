#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod auth_popup;
mod dpapi;
mod gateway;
mod models;
mod remote_auth;
mod rest;
mod screen_share;
mod ui;
mod voice;
mod worker;

use eframe::egui;
use tracing_subscriber::EnvFilter;

use crate::ui::DiscordNativeApp;

/// Entry point for `discord-native.exe` — a 100% native Rust (`eframe/egui`) Discord client.
///
/// Loads Windows' system Segoe UI font for full Vietnamese Unicode rendering without
/// bundling multi-megabyte font files into the executable.
fn main() -> eframe::Result<()> {
    // Subprocess mode: open a temporary visible WebView2 login popup for hCaptcha,
    // hand off the session token via stdout pipe, and exit so 0 MB WebView2 RAM remains.
    if std::env::args().any(|a| a == "--auth-popup") {
        if let Err(e) = auth_popup::run_auth_popup() {
            eprintln!("Auth popup error: {e}");
        }
        return Ok(());
    }

    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("discord_native=info,warn"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Discord Lite")
        .with_inner_size([1120.0, 720.0])
        .with_min_inner_size([760.0, 480.0]);

    if let Ok(icon) = eframe::icon_data::from_png_bytes(include_bytes!("../../assets/discord.png")) {
        viewport = viewport.with_icon(icon);
    }

    let native_options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "Discord Lite",
        native_options,
        Box::new(|cc| {
            install_vietnamese_font(&cc.egui_ctx);
            Ok(Box::new(DiscordNativeApp::new(cc)))
        }),
    )
}

/// Loads a native Windows Unicode font (`segoeui.ttf`, fallback `arial.ttf` / `tahoma.ttf`)
/// into `egui` so Vietnamese diacritics (`ă â ê ô ơ ư đ`) render cleanly.
///
/// Falls back silently to `egui`'s default font if no system font file can be read.
fn install_vietnamese_font(ctx: &egui::Context) {
    let candidates = [
        r"C:\Windows\Fonts\segoeui.ttf",
        r"C:\Windows\Fonts\arial.ttf",
        r"C:\Windows\Fonts\tahoma.ttf",
    ];

    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            let mut fonts = egui::FontDefinitions::default();
            fonts.font_data.insert(
                "win_vietnamese".to_owned(),
                egui::FontData::from_owned(bytes).into(),
            );
            if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
                family.insert(0, "win_vietnamese".to_owned());
            }
            if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Monospace) {
                family.push("win_vietnamese".to_owned());
            }
            ctx.set_fonts(fonts);
            return;
        }
    }
}
