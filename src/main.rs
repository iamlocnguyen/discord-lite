#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod demo;
mod dpapi;
mod gateway;
mod markdown;
mod models;
mod remote_auth;
mod rest;
mod screen_share;
mod ui;
mod updater;
mod voice;
mod win_shell;
mod worker;

use eframe::egui;
use tracing_subscriber::EnvFilter;

use crate::ui::DiscordLiteApp;

/// Entry point for `discord-lite.exe` — a 100% pure-Rust (`eframe/egui`) Discord client.
///
/// Loads Windows' system Segoe UI (regular + optional bold) font for crisp Vietnamese
/// Unicode and markdown rendering without bundling multi-megabyte font files.
fn main() -> eframe::Result<()> {
    updater::cleanup_old_executable_on_startup();

    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("discord_lite=info,warn"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    let demo_mode = std::env::args().any(|a| a == "--demo");

    let mut viewport = egui::ViewportBuilder::default()
        .with_title(if demo_mode {
            "Discord Lite [Demo]"
        } else {
            "Discord Lite"
        })
        .with_inner_size([1180.0, 760.0])
        .with_min_inner_size([780.0, 500.0]);

    if let Ok(icon) = eframe::icon_data::from_png_bytes(include_bytes!("../assets/discord.png")) {
        viewport = viewport.with_icon(icon);
    }

    let native_options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "Discord Lite",
        native_options,
        Box::new(move |cc| {
            let has_bold = install_vietnamese_font(&cc.egui_ctx);
            Ok(Box::new(DiscordLiteApp::new(cc, demo_mode, has_bold)))
        }),
    )
}

/// Loads native Windows Unicode fonts (`segoeui.ttf` + optional `segoeuib.ttf`) into `egui`
/// so Vietnamese diacritics (`ă â ê ô ơ ư đ`) and `**bold**` markdown render cleanly.
///
/// Returns `true` if a dedicated bold font family (`FontFamily::Name("bold")`) was loaded.
fn install_vietnamese_font(ctx: &egui::Context) -> bool {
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

            // Load Windows symbol & emoji fallback fonts so icons (🔊, 🔍, 📎, 😊, 🔥) render cleanly.
            for (key, font_path) in [
                ("win_symbol", r"C:\Windows\Fonts\seguisym.ttf"),
                ("win_emoji", r"C:\Windows\Fonts\seguiemj.ttf"),
            ] {
                if let Ok(extra_bytes) = std::fs::read(font_path) {
                    fonts.font_data.insert(
                        key.to_owned(),
                        egui::FontData::from_owned(extra_bytes).into(),
                    );
                    if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
                        family.push(key.to_owned());
                    }
                    if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Monospace) {
                        family.push(key.to_owned());
                    }
                }
            }

            let mut has_bold = false;
            if let Ok(bold_bytes) = std::fs::read(r"C:\Windows\Fonts\segoeuib.ttf") {
                fonts.font_data.insert(
                    "win_vietnamese_bold".to_owned(),
                    egui::FontData::from_owned(bold_bytes).into(),
                );
                let mut bold_chain = vec!["win_vietnamese_bold".to_owned(), "win_vietnamese".to_owned()];
                if fonts.font_data.contains_key("win_symbol") {
                    bold_chain.push("win_symbol".to_owned());
                }
                if fonts.font_data.contains_key("win_emoji") {
                    bold_chain.push("win_emoji".to_owned());
                }
                fonts
                    .families
                    .insert(egui::FontFamily::Name("bold".into()), bold_chain);
                has_bold = true;
            }

            ctx.set_fonts(fonts);
            return has_bold;
        }
    }
    false
}
