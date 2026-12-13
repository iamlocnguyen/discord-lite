use eframe::egui::{self, Color32, CornerRadius, FontId, Pos2, Rect, Vec2};

use crate::models::{PresenceStatus, avatar_color_rgb, initials_of};

// Authentic Discord Web / Desktop dark palette.
pub const BG_RAIL: Color32 = Color32::from_rgb(30, 31, 34);            // #1E1F22
pub const BG_SIDEBAR: Color32 = Color32::from_rgb(43, 45, 49);         // #2B2D31
pub const BG_DOCK: Color32 = Color32::from_rgb(35, 36, 40);            // #232428
pub const BG_CHAT: Color32 = Color32::from_rgb(49, 51, 56);            // #313338
pub const BG_CHAT_HOVER: Color32 = Color32::from_rgb(46, 48, 53);      // #2E3035
pub const BG_SURFACE: Color32 = Color32::from_rgb(56, 58, 64);         // #383A40
pub const BG_HOVER: Color32 = Color32::from_rgb(53, 55, 60);           // #35373C
pub const BG_ACTIVE: Color32 = Color32::from_rgb(64, 66, 73);          // #404249
pub const BG_DIVIDER: Color32 = Color32::from_rgb(63, 65, 71);         // #3F4147
pub const BG_SEARCH: Color32 = Color32::from_rgb(30, 31, 34);          // #1E1F22
pub const BG_CALL_STAGE: Color32 = Color32::from_rgb(17, 18, 20);      // #111214
pub const REACTION_ACTIVE_BG: Color32 = Color32::from_rgb(55, 58, 84); // #373A54

pub const BLURPLE: Color32 = Color32::from_rgb(88, 101, 242);
pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(242, 243, 245);
pub const TEXT_BODY: Color32 = Color32::from_rgb(219, 222, 225);
pub const TEXT_MUTED: Color32 = Color32::from_rgb(148, 155, 164);
pub const TEXT_MUTED_DIM: Color32 = Color32::from_rgb(109, 112, 120);  // #6D7078
pub const TEXT_CHANNEL: Color32 = Color32::from_rgb(148, 155, 164);
pub const TEXT_ERROR: Color32 = Color32::from_rgb(242, 63, 66);
pub const TEXT_SUCCESS: Color32 = Color32::from_rgb(35, 165, 90);
pub const TEXT_WARNING: Color32 = Color32::from_rgb(240, 178, 50);
pub const TEXT_LINK: Color32 = Color32::from_rgb(0, 168, 252);

/// Pure-vector Discord Desktop iconography painted directly via `egui::Painter`
/// to avoid inconsistent Windows Unicode emoji fallback across controls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscordIcon {
    Logo,
    ChannelHash,
    VoiceSpeaker,
    ThreadBranch,
    At,
    People,
    ChevronRight,
    ChevronDown,
    Mic { muted: bool },
    Headphones { deafened: bool },
    SettingsGear,
    Search,
    Pin,
    Thread,
    Inbox,
    Members,
    Phone,
    PhoneOff,
    Smile,
    Reply,
    Edit,
    Trash,
    Plus,
    Send,
    Refresh,
    Close,
    Check,
    Signal,
}

/// Paints a crisp geometric [`DiscordIcon`] centered inside `rect` with zero heap allocations.
pub fn paint_icon(
    painter: &egui::Painter,
    rect: Rect,
    icon: DiscordIcon,
    color: Color32,
    stroke_w: f32,
) {
    let c = rect.center();
    let w = rect.width();
    let h = rect.height();
    let stroke = egui::Stroke::new(stroke_w, color);

    match icon {
        DiscordIcon::Logo => {
            // Stylized Discord Clyde silhouette (rounded visor dome + ears + two eyes).
            let hood = Rect::from_center_size(c, Vec2::new(w * 0.88, h * 0.62));
            painter.rect_filled(hood, CornerRadius::same((h * 0.24).round() as u8), color);
            let ear_r = w * 0.14;
            painter.circle_filled(Pos2::new(c.x - w * 0.25, c.y + h * 0.22), ear_r, color);
            painter.circle_filled(Pos2::new(c.x + w * 0.25, c.y + h * 0.22), ear_r, color);
            let eye_r = (w * 0.095).max(2.0);
            painter.circle_filled(Pos2::new(c.x - w * 0.16, c.y - h * 0.01), eye_r, BG_RAIL);
            painter.circle_filled(Pos2::new(c.x + w * 0.16, c.y - h * 0.01), eye_r, BG_RAIL);
        }
        DiscordIcon::ChannelHash => {
            let s = w.min(h) * 0.34;
            let tilt = s * 0.16;
            painter.line_segment(
                [Pos2::new(c.x - s, c.y - s * 0.38), Pos2::new(c.x + s, c.y - s * 0.38)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x - s, c.y + s * 0.38), Pos2::new(c.x + s, c.y + s * 0.38)],
                stroke,
            );
            painter.line_segment(
                [
                    Pos2::new(c.x - s * 0.38 + tilt, c.y - s),
                    Pos2::new(c.x - s * 0.38 - tilt, c.y + s),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    Pos2::new(c.x + s * 0.38 + tilt, c.y - s),
                    Pos2::new(c.x + s * 0.38 - tilt, c.y + s),
                ],
                stroke,
            );
        }
        DiscordIcon::VoiceSpeaker => {
            let r = w.min(h) * 0.38;
            let body = Rect::from_min_max(
                Pos2::new(c.x - r * 0.95, c.y - r * 0.34),
                Pos2::new(c.x - r * 0.38, c.y + r * 0.34),
            );
            painter.rect_filled(body, 1.0, color);
            // Speaker cone front via thick diagonal segments forming cone top/bottom + vertical face.
            painter.line_segment(
                [Pos2::new(c.x - r * 0.42, c.y - r * 0.32), Pos2::new(c.x + r * 0.05, c.y - r * 0.72)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x - r * 0.42, c.y + r * 0.32), Pos2::new(c.x + r * 0.05, c.y + r * 0.72)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x + r * 0.05, c.y - r * 0.72), Pos2::new(c.x + r * 0.05, c.y + r * 0.72)],
                stroke,
            );
            // Inner & outer acoustic wave arcs approximated cleanly.
            painter.line_segment(
                [Pos2::new(c.x + r * 0.42, c.y - r * 0.35), Pos2::new(c.x + r * 0.55, c.y)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x + r * 0.55, c.y), Pos2::new(c.x + r * 0.42, c.y + r * 0.35)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x + r * 0.74, c.y - r * 0.62), Pos2::new(c.x + r * 0.94, c.y)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x + r * 0.94, c.y), Pos2::new(c.x + r * 0.74, c.y + r * 0.62)],
                stroke,
            );
        }
        DiscordIcon::ThreadBranch => {
            let s = w.min(h) * 0.36;
            painter.line_segment(
                [Pos2::new(c.x - s * 0.45, c.y - s * 0.9), Pos2::new(c.x - s * 0.45, c.y + s * 0.35)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x - s * 0.45, c.y + s * 0.35), Pos2::new(c.x + s * 0.75, c.y + s * 0.35)],
                stroke,
            );
        }
        DiscordIcon::At => {
            let r = w.min(h) * 0.38;
            painter.circle_stroke(c, r, stroke);
            painter.circle_stroke(c, r * 0.44, stroke);
            painter.line_segment(
                [Pos2::new(c.x + r * 0.44, c.y - r * 0.25), Pos2::new(c.x + r * 0.44, c.y + r * 0.48)],
                stroke,
            );
        }
        DiscordIcon::People => {
            let r = w.min(h) * 0.42;
            painter.circle_filled(Pos2::new(c.x - r * 0.28, c.y - r * 0.28), r * 0.32, color);
            let s1 = Rect::from_center_size(
                Pos2::new(c.x - r * 0.28, c.y + r * 0.42),
                Vec2::new(r * 0.95, r * 0.48),
            );
            painter.rect_filled(s1, CornerRadius::same(3), color);
            painter.circle_filled(Pos2::new(c.x + r * 0.42, c.y - r * 0.20), r * 0.25, color);
            let s2 = Rect::from_center_size(
                Pos2::new(c.x + r * 0.48, c.y + r * 0.42),
                Vec2::new(r * 0.68, r * 0.40),
            );
            painter.rect_filled(s2, CornerRadius::same(2), color);
        }
        DiscordIcon::ChevronRight => {
            let r = w.min(h) * 0.26;
            painter.line_segment([Pos2::new(c.x - r * 0.5, c.y - r), Pos2::new(c.x + r * 0.6, c.y)], stroke);
            painter.line_segment([Pos2::new(c.x + r * 0.6, c.y), Pos2::new(c.x - r * 0.5, c.y + r)], stroke);
        }
        DiscordIcon::ChevronDown => {
            let r = w.min(h) * 0.26;
            painter.line_segment([Pos2::new(c.x - r, c.y - r * 0.45), Pos2::new(c.x, c.y + r * 0.55)], stroke);
            painter.line_segment([Pos2::new(c.x, c.y + r * 0.55), Pos2::new(c.x + r, c.y - r * 0.45)], stroke);
        }
        DiscordIcon::Mic { muted } => {
            let r = w.min(h) * 0.42;
            let cap = Rect::from_center_size(
                Pos2::new(c.x, c.y - r * 0.22),
                Vec2::new(r * 0.68, r * 1.05),
            );
            painter.rect_filled(cap, CornerRadius::same((r * 0.34).max(2.0).round() as u8), color);
            // U cradle around mic
            painter.line_segment(
                [Pos2::new(c.x - r * 0.66, c.y - r * 0.12), Pos2::new(c.x - r * 0.66, c.y + r * 0.35)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x + r * 0.66, c.y - r * 0.12), Pos2::new(c.x + r * 0.66, c.y + r * 0.35)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x - r * 0.66, c.y + r * 0.35), Pos2::new(c.x + r * 0.66, c.y + r * 0.35)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x, c.y + r * 0.35), Pos2::new(c.x, c.y + r * 0.85)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x - r * 0.45, c.y + r * 0.85), Pos2::new(c.x + r * 0.45, c.y + r * 0.85)],
                stroke,
            );
            if muted {
                painter.line_segment(
                    [Pos2::new(c.x - r * 0.9, c.y + r * 0.8), Pos2::new(c.x + r * 0.9, c.y - r * 0.8)],
                    egui::Stroke::new(stroke_w + 0.4, TEXT_ERROR),
                );
            }
        }
        DiscordIcon::Headphones { deafened } => {
            let r = w.min(h) * 0.42;
            // Headband segments
            painter.line_segment(
                [Pos2::new(c.x - r * 0.82, c.y + r * 0.12), Pos2::new(c.x - r * 0.72, c.y - r * 0.52)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x - r * 0.72, c.y - r * 0.52), Pos2::new(c.x, c.y - r * 0.80)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x, c.y - r * 0.80), Pos2::new(c.x + r * 0.72, c.y - r * 0.52)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x + r * 0.72, c.y - r * 0.52), Pos2::new(c.x + r * 0.82, c.y + r * 0.12)],
                stroke,
            );
            // Left and right earcups
            let l_cup = Rect::from_center_size(
                Pos2::new(c.x - r * 0.68, c.y + r * 0.40),
                Vec2::new(r * 0.42, r * 0.68),
            );
            let r_cup = Rect::from_center_size(
                Pos2::new(c.x + r * 0.68, c.y + r * 0.40),
                Vec2::new(r * 0.42, r * 0.68),
            );
            painter.rect_filled(l_cup, 2.0, color);
            painter.rect_filled(r_cup, 2.0, color);
            if deafened {
                painter.line_segment(
                    [Pos2::new(c.x - r * 0.9, c.y + r * 0.8), Pos2::new(c.x + r * 0.9, c.y - r * 0.8)],
                    egui::Stroke::new(stroke_w + 0.4, TEXT_ERROR),
                );
            }
        }
        DiscordIcon::SettingsGear => {
            let r = w.min(h) * 0.38;
            painter.circle_stroke(c, r * 0.68, egui::Stroke::new(stroke_w + 0.5, color));
            painter.circle_stroke(c, r * 0.28, stroke);
            for i in 0..8 {
                let ang = (i as f32) * std::f32::consts::FRAC_PI_4;
                let (sy, cx) = ang.sin_cos();
                let p0 = Pos2::new(c.x + cx * (r * 0.66), c.y + sy * (r * 0.66));
                let p1 = Pos2::new(c.x + cx * (r * 0.98), c.y + sy * (r * 0.98));
                painter.line_segment([p0, p1], egui::Stroke::new(stroke_w + 0.6, color));
            }
        }
        DiscordIcon::Search => {
            let r = w.min(h) * 0.30;
            let lc = Pos2::new(c.x - r * 0.3, c.y - r * 0.3);
            painter.circle_stroke(lc, r, stroke);
            let dir = Vec2::splat(std::f32::consts::FRAC_1_SQRT_2);
            painter.line_segment([lc + dir * r, lc + dir * (r * 2.05)], stroke);
        }
        DiscordIcon::Pin => {
            let r = w.min(h) * 0.38;
            // Tilted pushpin head + collar + needle down-left
            painter.line_segment(
                [Pos2::new(c.x - r * 0.1, c.y - r * 0.85), Pos2::new(c.x + r * 0.85, c.y + r * 0.1)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x - r * 0.6, c.y + r * 0.15), Pos2::new(c.x - r * 0.15, c.y + r * 0.6)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x + r * 0.1, c.y - r * 0.65), Pos2::new(c.x - r * 0.42, c.y + r * 0.15)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x + r * 0.65, c.y - r * 0.1), Pos2::new(c.x - r * 0.15, c.y + r * 0.42)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x - r * 0.38, c.y + r * 0.38), Pos2::new(c.x - r * 0.88, c.y + r * 0.88)],
                stroke,
            );
        }
        DiscordIcon::Thread => {
            let r = w.min(h) * 0.38;
            let bubble = Rect::from_center_size(
                Pos2::new(c.x, c.y - r * 0.12),
                Vec2::new(r * 1.65, r * 1.25),
            );
            painter.rect_stroke(bubble, CornerRadius::same(3), stroke, egui::StrokeKind::Middle);
            painter.line_segment(
                [Pos2::new(c.x - r * 0.45, c.y - r * 0.25), Pos2::new(c.x + r * 0.45, c.y - r * 0.25)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x - r * 0.45, c.y + r * 0.08), Pos2::new(c.x + r * 0.2, c.y + r * 0.08)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x - r * 0.35, c.y + r * 0.50), Pos2::new(c.x - r * 0.55, c.y + r * 0.90)],
                stroke,
            );
        }
        DiscordIcon::Inbox => {
            let r = w.min(h) * 0.38;
            let bx = Rect::from_center_size(c, Vec2::new(r * 1.75, r * 1.45));
            painter.rect_stroke(bx, CornerRadius::same(3), stroke, egui::StrokeKind::Middle);
            painter.line_segment(
                [Pos2::new(bx.left(), c.y + r * 0.15), Pos2::new(c.x - r * 0.32, c.y + r * 0.15)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x + r * 0.32, c.y + r * 0.15), Pos2::new(bx.right(), c.y + r * 0.15)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x - r * 0.32, c.y + r * 0.15), Pos2::new(c.x, c.y + r * 0.40)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x, c.y + r * 0.40), Pos2::new(c.x + r * 0.32, c.y + r * 0.15)],
                stroke,
            );
        }
        DiscordIcon::Members => paint_icon(painter, rect, DiscordIcon::People, color, stroke_w),
        DiscordIcon::Phone => {
            let r = w.min(h) * 0.38;
            painter.line_segment(
                [Pos2::new(c.x - r * 0.72, c.y - r * 0.55), Pos2::new(c.x - r * 0.28, c.y - r * 0.75)],
                egui::Stroke::new(stroke_w + 1.0, color),
            );
            painter.line_segment(
                [Pos2::new(c.x - r * 0.65, c.y - r * 0.52), Pos2::new(c.x + r * 0.52, c.y + r * 0.65)],
                egui::Stroke::new(stroke_w + 1.2, color),
            );
            painter.line_segment(
                [Pos2::new(c.x + r * 0.75, c.y + r * 0.28), Pos2::new(c.x + r * 0.55, c.y + r * 0.72)],
                egui::Stroke::new(stroke_w + 1.0, color),
            );
        }
        DiscordIcon::PhoneOff => {
            let r = w.min(h) * 0.40;
            // Curved horizontal hang-up bar like Discord red hangup button
            painter.line_segment(
                [Pos2::new(c.x - r * 0.9, c.y + r * 0.25), Pos2::new(c.x - r * 0.45, c.y - r * 0.20)],
                egui::Stroke::new(stroke_w + 1.2, color),
            );
            painter.line_segment(
                [Pos2::new(c.x - r * 0.45, c.y - r * 0.20), Pos2::new(c.x + r * 0.45, c.y - r * 0.20)],
                egui::Stroke::new(stroke_w + 1.2, color),
            );
            painter.line_segment(
                [Pos2::new(c.x + r * 0.45, c.y - r * 0.20), Pos2::new(c.x + r * 0.9, c.y + r * 0.25)],
                egui::Stroke::new(stroke_w + 1.2, color),
            );
        }
        DiscordIcon::Smile => {
            let r = w.min(h) * 0.40;
            painter.circle_stroke(c, r, stroke);
            let er = (r * 0.14).max(1.2);
            painter.circle_filled(Pos2::new(c.x - r * 0.34, c.y - r * 0.18), er, color);
            painter.circle_filled(Pos2::new(c.x + r * 0.34, c.y - r * 0.18), er, color);
            painter.line_segment(
                [Pos2::new(c.x - r * 0.42, c.y + r * 0.18), Pos2::new(c.x - r * 0.18, c.y + r * 0.40)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x - r * 0.18, c.y + r * 0.40), Pos2::new(c.x + r * 0.18, c.y + r * 0.40)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x + r * 0.18, c.y + r * 0.40), Pos2::new(c.x + r * 0.42, c.y + r * 0.18)],
                stroke,
            );
        }
        DiscordIcon::Reply => {
            let r = w.min(h) * 0.38;
            painter.line_segment(
                [Pos2::new(c.x - r * 0.8, c.y - r * 0.1), Pos2::new(c.x - r * 0.25, c.y - r * 0.65)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x - r * 0.8, c.y - r * 0.1), Pos2::new(c.x - r * 0.25, c.y + r * 0.45)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x - r * 0.75, c.y - r * 0.1), Pos2::new(c.x + r * 0.45, c.y - r * 0.1)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x + r * 0.45, c.y - r * 0.1), Pos2::new(c.x + r * 0.80, c.y + r * 0.55)],
                stroke,
            );
        }
        DiscordIcon::Edit => {
            let r = w.min(h) * 0.38;
            painter.line_segment(
                [Pos2::new(c.x - r * 0.65, c.y + r * 0.65), Pos2::new(c.x + r * 0.58, c.y - r * 0.58)],
                egui::Stroke::new(stroke_w + 0.8, color),
            );
            painter.line_segment(
                [Pos2::new(c.x - r * 0.78, c.y + r * 0.78), Pos2::new(c.x - r * 0.45, c.y + r * 0.68)],
                stroke,
            );
        }
        DiscordIcon::Trash => {
            let r = w.min(h) * 0.38;
            painter.line_segment(
                [Pos2::new(c.x - r * 0.78, c.y - r * 0.45), Pos2::new(c.x + r * 0.78, c.y - r * 0.45)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x - r * 0.30, c.y - r * 0.72), Pos2::new(c.x + r * 0.30, c.y - r * 0.72)],
                stroke,
            );
            let can = Rect::from_min_max(
                Pos2::new(c.x - r * 0.55, c.y - r * 0.45),
                Pos2::new(c.x + r * 0.55, c.y + r * 0.78),
            );
            painter.rect_stroke(can, 2.0, stroke, egui::StrokeKind::Middle);
            painter.line_segment(
                [Pos2::new(c.x - r * 0.18, c.y - r * 0.15), Pos2::new(c.x - r * 0.18, c.y + r * 0.48)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x + r * 0.18, c.y - r * 0.15), Pos2::new(c.x + r * 0.18, c.y + r * 0.48)],
                stroke,
            );
        }
        DiscordIcon::Plus => {
            let r = w.min(h) * 0.36;
            painter.line_segment([Pos2::new(c.x - r, c.y), Pos2::new(c.x + r, c.y)], stroke);
            painter.line_segment([Pos2::new(c.x, c.y - r), Pos2::new(c.x, c.y + r)], stroke);
        }
        DiscordIcon::Send => {
            let r = w.min(h) * 0.40;
            // Sleek paper-plane arrow pointing right
            painter.line_segment(
                [Pos2::new(c.x - r * 0.80, c.y - r * 0.72), Pos2::new(c.x + r * 0.90, c.y)],
                egui::Stroke::new(stroke_w + 0.3, color),
            );
            painter.line_segment(
                [Pos2::new(c.x + r * 0.90, c.y), Pos2::new(c.x - r * 0.80, c.y + r * 0.72)],
                egui::Stroke::new(stroke_w + 0.3, color),
            );
            painter.line_segment(
                [Pos2::new(c.x - r * 0.80, c.y - r * 0.72), Pos2::new(c.x - r * 0.42, c.y)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x - r * 0.80, c.y + r * 0.72), Pos2::new(c.x - r * 0.42, c.y)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x - r * 0.42, c.y), Pos2::new(c.x + r * 0.55, c.y)],
                stroke,
            );
        }
        DiscordIcon::Refresh => {
            let r = w.min(h) * 0.35;
            painter.circle_stroke(c, r, stroke);
            painter.line_segment(
                [Pos2::new(c.x + r * 0.5, c.y - r * 0.95), Pos2::new(c.x + r * 0.95, c.y - r * 0.45)],
                stroke,
            );
        }
        DiscordIcon::Close => {
            let r = w.min(h) * 0.32;
            painter.line_segment([Pos2::new(c.x - r, c.y - r), Pos2::new(c.x + r, c.y + r)], stroke);
            painter.line_segment([Pos2::new(c.x + r, c.y - r), Pos2::new(c.x - r, c.y + r)], stroke);
        }
        DiscordIcon::Check => {
            let r = w.min(h) * 0.36;
            painter.line_segment(
                [Pos2::new(c.x - r * 0.85, c.y + r * 0.05), Pos2::new(c.x - r * 0.2, c.y + r * 0.65)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x - r * 0.2, c.y + r * 0.65), Pos2::new(c.x + r * 0.85, c.y - r * 0.55)],
                stroke,
            );
        }
        DiscordIcon::Signal => {
            let r = w.min(h) * 0.40;
            for (idx, frac) in [(0, 0.42f32), (1, 0.68), (2, 1.0)] {
                let x = c.x - r * 0.62 + (idx as f32) * (r * 0.62);
                let top = c.y + r * 0.72 - frac * (r * 1.35);
                let bot = c.y + r * 0.72;
                painter.line_segment(
                    [Pos2::new(x, bot), Pos2::new(x, top)],
                    egui::Stroke::new(stroke_w + 0.8, color),
                );
            }
        }
    }
}

/// Allocates a hitbox `box_size` (`>= 32x32` recommended) independent of the smaller `icon_size`
/// so controls stay crisp visually while feeling effortless to click.
#[allow(clippy::too_many_arguments)]
pub fn icon_button(
    ui: &mut egui::Ui,
    icon: DiscordIcon,
    box_size: Vec2,
    icon_size: f32,
    color: Color32,
    hover_bg: Color32,
    active_bg: Option<Color32>,
    tooltip: &str,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(box_size, egui::Sense::click());
    if let Some(bg) = active_bg {
        ui.painter().rect_filled(rect, CornerRadius::same(4), bg);
    } else if resp.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(4), hover_bg);
    }
    let ic_rect = Rect::from_center_size(rect.center(), Vec2::splat(icon_size));
    let draw_color = if resp.hovered() && active_bg.is_none() && color == TEXT_MUTED {
        TEXT_PRIMARY
    } else {
        color
    };
    paint_icon(ui.painter(), ic_rect, icon, draw_color, 1.6);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(tooltip)
}

/// Draws Discord's distinct geometric status badge (`Online` dot, `Idle` crescent moon,
/// `Dnd` horizontal dash, `Offline` hollow ring) with a crisp cutout matching `cutout_bg`.
pub fn draw_presence_badge(
    painter: &egui::Painter,
    center: Pos2,
    dot_r: f32,
    status: PresenceStatus,
    cutout_bg: Color32,
) {
    painter.circle_filled(center, dot_r + 2.0, cutout_bg);
    let col = status_color(status);
    match status {
        PresenceStatus::Online => {
            painter.circle_filled(center, dot_r, col);
        }
        PresenceStatus::Idle => {
            painter.circle_filled(center, dot_r, col);
            painter.circle_filled(
                center - Vec2::splat(dot_r * 0.34),
                dot_r * 0.72,
                cutout_bg,
            );
        }
        PresenceStatus::Dnd => {
            painter.circle_filled(center, dot_r, col);
            let bar = Rect::from_center_size(
                center,
                Vec2::new(dot_r * 1.25, (dot_r * 0.36).max(2.0)),
            );
            painter.rect_filled(bar, 1.0, cutout_bg);
        }
        PresenceStatus::Offline | PresenceStatus::Unknown => {
            painter.circle_filled(center, dot_r, col);
            painter.circle_filled(center, dot_r * 0.50, cutout_bg);
        }
    }
}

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
        draw_presence_badge(&painter, dot_center, dot_r, st, ring_bg);
    }

    if sense != egui::Sense::hover() {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    }
}

/// Creates a child `Ui` inside `rect` with `selectable_labels = false` so inner labels
/// never steal hover/click or show a text-selection cursor on top of clickable list rows.
pub fn clickable_row_child(ui: &mut egui::Ui, rect: Rect) -> egui::Ui {
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    child.style_mut().interaction.selectable_labels = false;
    child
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
    // Show pointing-hand cursor on interactive buttons/links like Discord Web.
    visuals.interact_cursor = Some(egui::CursorIcon::PointingHand);
    ctx.set_visuals(visuals);
    ctx.all_styles_mut(|style| {
        style.spacing.scroll.floating = true;
        style.spacing.scroll.bar_width = 6.0;
        style.spacing.scroll.bar_inner_margin = 2.0;
        style.spacing.scroll.bar_outer_margin = 2.0;
    });
}
