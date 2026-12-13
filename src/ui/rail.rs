use eframe::egui::{self, Color32, CornerRadius, FontId, Pos2, Rect, Vec2};

use crate::models::{NetCommand, avatar_color_rgb};

use super::theme::{
    BG_CHAT, BG_DIVIDER, BG_RAIL, BLURPLE, DiscordIcon, draw_mention_badge, paint_icon,
};
use super::{ActiveView, DiscordLiteApp};

struct ClickedGuild {
    gid: String,
    needs_fetch: bool,
    target_ch: Option<(String, String)>,
}

impl DiscordLiteApp {
    /// Renders the 72px Discord Web left server rail with morphing icons,
    /// left white unread/hover/active pills, and red mention badges.
    pub(super) fn render_guild_rail(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        egui::Panel::left("guild_rail")
            .exact_size(72.0)
            .resizable(false)
            .frame(egui::Frame::NONE.fill(BG_RAIL).inner_margin(egui::Margin::symmetric(0, 10)))
            .show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    // 1. Top Discord Home / Direct Messages icon
                    let dm_active = self.active_view == ActiveView::DirectMessages;
                    let dm_mentions: u32 = self
                        .dms
                        .iter()
                        .map(|d| self.channel_mention_count(&d.id))
                        .sum();
                    let dm_unread = self.dms.iter().any(|d| self.is_channel_unread(&d.id));

                    if draw_rail_badge(
                        ctx,
                        ui,
                        "rail_home",
                        None,
                        "Tin nhắn trực tiếp & Bạn bè",
                        dm_active,
                        dm_unread,
                        dm_mentions,
                        BLURPLE,
                        BG_CHAT,
                    )
                    .clicked()
                    {
                        self.active_view = ActiveView::DirectMessages;
                        if self.selected_channel_id.is_none() || self.guild_id_of_channel(self.selected_channel_id.as_deref().unwrap_or("")).is_some() {
                            self.dm_home_active = true;
                        }
                    }

                    // 2. Crisp 32x2px Discord divider
                    ui.add_space(4.0);
                    let (div_rect, _) =
                        ui.allocate_exact_size(Vec2::new(32.0, 2.0), egui::Sense::hover());
                    ui.painter().rect_filled(div_rect, 1.0, BG_DIVIDER);
                    ui.add_space(6.0);

                    // 3. Scrollable server icons
                    let mut clicked_guild: Option<ClickedGuild> = None;
                    let mut mark_read_guild: Option<String> = None;
                    let mut toggle_mute_guild: Option<(String, bool)> = None;
                    egui::ScrollArea::vertical()
                        .id_salt("rail_guilds_scroll")
                        .scroll_bar_visibility(
                            egui::scroll_area::ScrollBarVisibility::AlwaysHidden,
                        )
                        .show(ui, |ui| {
                            for g in &self.guilds {
                                let is_active = self.active_view == ActiveView::Guild(g.id.clone());
                                let guild_muted = self.is_guild_muted(&g.id);
                                let guild_mentions: u32 = if guild_muted {
                                    0
                                } else {
                                    g.channels
                                        .iter()
                                        .map(|c| self.channel_mention_count(&c.id))
                                        .sum()
                                };
                                let guild_unread = !guild_muted
                                    && g.channels
                                        .iter()
                                        .any(|c| !c.is_category && self.is_channel_unread(&c.id));

                                let (r, gr, b) = avatar_color_rgb(&g.id);
                                let hover_fill = Color32::from_rgb(r, g_clamp(gr), b);
                                let tip = if guild_muted {
                                    format!("{} (Đã tắt thông báo)", g.name)
                                } else {
                                    g.name.clone()
                                };
                                let resp = draw_rail_badge(
                                    ctx,
                                    ui,
                                    &g.id,
                                    Some(&g.initials),
                                    &tip,
                                    is_active,
                                    guild_unread,
                                    guild_mentions,
                                    hover_fill,
                                    BG_CHAT,
                                );

                                resp.context_menu(|ui| {
                                    if ui.button("✓ Đánh dấu máy chủ đã đọc").clicked() {
                                        mark_read_guild = Some(g.id.clone());
                                        ui.close();
                                    }
                                    let mute_lbl = if guild_muted {
                                        "🔔 Bật thông báo máy chủ"
                                    } else {
                                        "🔕 Tắt thông báo máy chủ"
                                    };
                                    if ui.button(mute_lbl).clicked() {
                                        toggle_mute_guild = Some((g.id.clone(), !guild_muted));
                                        ui.close();
                                    }
                                });

                                if resp.clicked() {
                                    let remembered = self
                                        .last_channel_by_guild
                                        .get(&g.id)
                                        .and_then(|cid| g.channels.iter().find(|c| &c.id == cid))
                                        .or_else(|| {
                                            g.channels
                                                .iter()
                                                .find(|c| !c.is_voice && !c.is_category && !c.is_thread)
                                        })
                                        .map(|c| (c.id.clone(), format!("# {}", c.name)));
                                    clicked_guild = Some(ClickedGuild {
                                        gid: g.id.clone(),
                                        needs_fetch: g.channels.is_empty(),
                                        target_ch: remembered,
                                    });
                                }
                            }
                        });

                    if let Some(gid) = mark_read_guild
                        && let Some(g) = self.guilds.iter().find(|g| g.id == gid)
                    {
                        let pairs: Vec<(String, String)> = g
                            .channels
                            .iter()
                            .filter(|c| !c.is_category && !c.is_voice)
                            .filter_map(|c| {
                                self.last_message_ids
                                    .get(&c.id)
                                    .map(|mid| (c.id.clone(), mid.clone()))
                            })
                            .collect();
                        self.worker.send(NetCommand::MarkGuildRead { channels: pairs });
                    }
                    if let Some((gid, muted)) = toggle_mute_guild {
                        self.worker
                            .send(NetCommand::SetGuildMuted { guild_id: gid, muted });
                    }

                    if let Some(ClickedGuild {
                        gid,
                        needs_fetch,
                        target_ch,
                    }) = clicked_guild {
                        self.active_view = ActiveView::Guild(gid.clone());
                        self.dm_home_active = false;
                        if needs_fetch {
                            self.worker.send(NetCommand::LoadChannels { guild_id: gid });
                        } else if let Some((cid, cname)) = target_ch
                            && self.selected_channel_id.as_deref() != Some(cid.as_str())
                        {
                            self.select_channel(cid, cname);
                        }
                    }
                });
            });
    }
}

const fn g_clamp(v: u8) -> u8 {
    v
}

#[allow(clippy::too_many_arguments)]
fn draw_rail_badge(
    ctx: &egui::Context,
    ui: &mut egui::Ui,
    salt: &str,
    label: Option<&str>,
    tooltip: &str,
    active: bool,
    unread: bool,
    mentions: u32,
    active_fill: Color32,
    idle_fill: Color32,
) -> egui::Response {
    let (row_rect, resp) = ui.allocate_exact_size(Vec2::new(72.0, 54.0), egui::Sense::click());
    let hovered = resp.hovered();

    let anim_t = ctx.animate_bool_with_time(
        ui.make_persistent_id(("rail_morph", salt)),
        active || hovered,
        0.14,
    );

    // Paint inside row_rect so indicators never clip outside panel bounds.
    let painter = ui.painter_at(row_rect);

    // Left white pill: 40px active, 20px hovered, 8px unread dot
    let pill_h = if active {
        40.0
    } else if hovered {
        20.0
    } else if unread || mentions > 0 {
        8.0
    } else {
        0.0
    };
    if pill_h > 0.0 {
        let pill = Rect::from_center_size(
            Pos2::new(row_rect.left() + 2.0, row_rect.center().y),
            Vec2::new(4.0, pill_h),
        );
        painter.rect_filled(pill, CornerRadius::same(2), Color32::WHITE);
    }

    // 48x48 morphing circle (radius 24) -> rounded square (radius 16)
    let icon_rect = Rect::from_center_size(row_rect.center(), Vec2::splat(48.0));
    let radius = 24.0 - 8.0 * anim_t;
    let fill = if active || hovered {
        active_fill
    } else {
        idle_fill
    };
    painter.rect_filled(icon_rect, CornerRadius::same(radius.round() as u8), fill);

    if let Some(txt) = label {
        let font_sz = if txt.chars().count() >= 3 { 13.0 } else { 15.0 };
        painter.text(
            icon_rect.center(),
            egui::Align2::CENTER_CENTER,
            txt,
            FontId::proportional(font_sz),
            Color32::WHITE,
        );
    } else {
        let logo_rect = Rect::from_center_size(icon_rect.center(), Vec2::splat(26.0));
        paint_icon(&painter, logo_rect, DiscordIcon::Logo, Color32::WHITE, 1.5);
    }

    if mentions > 0 {
        let badge_center = icon_rect.right_bottom() - Vec2::new(7.0, 7.0);
        painter.circle_filled(badge_center, 10.0, BG_RAIL);
        draw_mention_badge(&painter, badge_center, mentions);
    }

    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(tooltip)
}
