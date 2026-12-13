use eframe::egui::{self, Color32, CornerRadius, FontId, Pos2, Rect, Vec2};

use crate::models::{PresenceStatus, avatar_color_rgb, initials_of};

// Authentic Discord Web dark palette.
pub const BG_RAIL: Color32 = Color32::from_rgb(30, 31, 34);
pub const BG_SIDEBAR: Color32 = Color32::from_rgb(43, 45, 49);
pub const BG_DOCK: Color32 = Color32::from_rgb(35, 36, 40);
pub const BG_CHAT: Color32 = Color32::from_rgb(49, 51, 56);
pub const BG_SURFACE: Color32 = Color32::from_rgb(56, 58, 64);
pub const BG_HOVER: Color32 = Color32::from_rgb(46, 48, 53);
pub const BG_ACTIVE: Color32 = Color32::from_rgb(64, 66, 73);
pub const BG_DIVIDER: Color32 = Color32::from_rgb(63, 65, 71);

pub const BLURPLE: Color32 = Color32::from_rgb(88, 101, 242);
pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(242, 243, 245);
pub const TEXT_BODY: Color32 = Color32::from_rgb(219, 222, 225);
pub const TEXT_MUTED: Color32 = Color32::from_rgb(148, 155, 164);
pub const TEXT_CHANNEL: Color32 = Color32::from_rgb(148, 155, 164);
pub const TEXT_ERROR: Color32 = Color32::from_rgb(242, 63, 66);
pub const TEXT_SUCCESS: Color32 = Color32::from_rgb(35, 165, 90);
pub const TEXT_WARNING: Color32 = Color32::from_rgb(240, 178, 50);
pub const TEXT_LINK: Color32 = Color32::from_rgb(0, 168, 252);

/// Maps a Discord [`PresenceStatus`] to its standard Discord Web indicator color.
pub fn status_color(status: PresenceStatus) -> Color32 {
    match status {
        PresenceStatus::Online => TEXT_SUCCESS,
        PresenceStatus::Idle => TEXT_WARNING,
        PresenceStatus::Dnd => TEXT_ERROR,
        PresenceStatus::Offline | PresenceStatus::Unknown => Color32::from_rgb(128, 132, 142),
    }
}

/// Converts a 24-bit Discord RGB role/embed integer into an `egui::Color32`.
pub const fn rgb_u32_to_color32(rgb: u32) -> Color32 {
    Color32::from_rgb(
        ((rgb >> 16) & 0xFF) as u8,
        ((rgb >> 8) & 0xFF) as u8,
        (rgb & 0xFF) as u8,
    )
}

/// Draws an Option-A pure-vector colored avatar circle with initials, optional status dot,
/// and an optional bright green Discord speaking ring.
#[allow(clippy::too_many_arguments)]
pub fn draw_avatar_circle_speaking(
    ui: &mut egui::Ui,
    id_key: &str,
    display_name: &str,
    size: f32,
    status: Option<PresenceStatus>,
    ring_bg: Color32,
    speaking: bool,
    sense: egui::Sense,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), sense);
    let painter = ui.painter_at(rect);
    let (r, g, b) = avatar_color_rgb(id_key);
    let fill = Color32::from_rgb(r, g, b);
    let radius = size * 0.5;
    painter.circle_filled(rect.center(), radius, fill);

    if speaking {
        painter.circle_stroke(
            rect.center(),
            (radius - 1.5).max(1.0),
            egui::Stroke::new(2.5, TEXT_SUCCESS),
        );
    }

    let initials = initials_of(display_name, "?");
    let font_size = (size * 0.40).clamp(10.0, 18.0);
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        initials,
        FontId::proportional(font_size),
        Color32::WHITE,
    );

    if let Some(st) = status {
        let dot_r = (size * 0.17).clamp(4.0, 6.5);
        let dot_center = Pos2::new(rect.right() - dot_r + 1.0, rect.bottom() - dot_r + 1.0);
        painter.circle_filled(dot_center, dot_r + 2.0, ring_bg);
        painter.circle_filled(dot_center, dot_r, status_color(st));
    }

    resp
}

/// Draws an Option-A pure-vector colored avatar circle with initials and an optional bottom-right status dot.
///
/// `ring_bg` should match the container background so the status indicator has Discord's crisp cutout ring.
pub fn draw_avatar_circle(
    ui: &mut egui::Ui,
    id_key: &str,
    display_name: &str,
    size: f32,
    status: Option<PresenceStatus>,
    ring_bg: Color32,
    sense: egui::Sense,
) -> egui::Response {
    draw_avatar_circle_speaking(ui, id_key, display_name, size, status, ring_bg, false, sense)
}

/// Draws a Discord-red pill badge with a numeric count (clamped to `99+`).
pub fn draw_mention_badge(painter: &egui::Painter, center: Pos2, count: u32) {
    let text = if count > 99 {
        "99+".to_string()
    } else {
        count.to_string()
    };
    let w = if text.len() > 2 {
        26.0
    } else if text.len() == 2 {
        21.0
    } else {
        16.0
    };
    let badge_rect = Rect::from_center_size(center, Vec2::new(w, 16.0));
    painter.rect_filled(badge_rect, CornerRadius::same(8), TEXT_ERROR);
    painter.text(
        badge_rect.center(),
        egui::Align2::CENTER_CENTER,
        text,
        FontId::proportional(10.5),
        Color32::WHITE,
    );
}

/// Configures Discord Web dark visual styling and crisp widget rounding for `egui`.
pub fn apply_discord_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = BG_CHAT;
    visuals.window_fill = BG_SIDEBAR;
    visuals.extreme_bg_color = BG_RAIL;
    visuals.faint_bg_color = BG_DOCK;
    visuals.selection.bg_fill = BLURPLE;
    visuals.selection.stroke = egui::Stroke::new(1.0, Color32::WHITE);
    visuals.widgets.noninteractive.bg_fill = BG_SIDEBAR;
    visuals.widgets.noninteractive.fg_stroke = egui::Stroke::new(1.0, TEXT_BODY);
    visuals.widgets.inactive.bg_fill = BG_SURFACE;
    visuals.widgets.inactive.corner_radius = CornerRadius::same(4);
    visuals.widgets.hovered.bg_fill = BG_ACTIVE;
    visuals.widgets.hovered.corner_radius = CornerRadius::same(4);
    visuals.widgets.active.bg_fill = BLURPLE;
    visuals.widgets.active.corner_radius = CornerRadius::same(4);
    visuals.window_corner_radius = CornerRadius::same(8);
    ctx.set_visuals(visuals);
}
