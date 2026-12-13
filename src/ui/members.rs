use eframe::egui::{self, CornerRadius, RichText, Vec2};

use crate::models::{NetCommand, PresenceStatus};

use super::theme::{
    BG_HOVER, BG_SIDEBAR, TEXT_MUTED, TEXT_PRIMARY, clickable_row_child, draw_avatar_circle,
};
use super::{ActiveView, DiscordLiteApp};

impl DiscordLiteApp {
    /// Renders the 240px Discord Web member list sidebar (auto-hidden when window is narrow).
    pub(super) fn render_members_panel(&mut self, ui: &mut egui::Ui) {
        let ActiveView::Guild(ref gid) = self.active_view else {
            return;
        };
        let gid = gid.clone();
        let mut open_dm_user: Option<String> = None;
        let mut open_profile_user: Option<(String, String)> = None;

        egui::Panel::right("members_panel")
            .exact_size(240.0)
            .resizable(false)
            .frame(egui::Frame::NONE.fill(BG_SIDEBAR).inner_margin(egui::Margin::symmetric(8, 12)))
            .show(ui, |ui| {
                let mut members = self.members_by_guild.get(&gid).cloned().unwrap_or_default();
                if members.is_empty() {
                    ui.label(RichText::new("THÀNH VIÊN").size(11.5).strong().color(TEXT_MUTED));
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new("Chưa có dữ liệu thành viên cho máy chủ này.")
                            .size(12.0)
                            .color(TEXT_MUTED),
                    );
                    return;
                }

                members.sort_by(|a, b| {
                    a.status
                        .cmp(&b.status)
                        .then_with(|| a.username.to_lowercase().cmp(&b.username.to_lowercase()))
                });

                egui::ScrollArea::vertical()
                    .id_salt(("members_scroll", &gid))
                    .show(ui, |ui| {
                        let mut current_group: Option<PresenceStatus> = None;
                        for m in &members {
                            if current_group != Some(m.status) {
                                current_group = Some(m.status);
                                let count =
                                    members.iter().filter(|x| x.status == m.status).count();
                                ui.add_space(10.0);
                                ui.label(
                                    RichText::new(format!(
                                        "{} — {count}",
                                        m.status.label().to_uppercase()
                                    ))
                                    .size(11.0)
                                    .strong()
                                    .color(TEXT_MUTED),
                                );
                                ui.add_space(4.0);
                            }

                            let row_h = if m.custom_status.is_some() { 46.0 } else { 42.0 };
                            let (row_rect, row_resp) = ui.allocate_exact_size(
                                Vec2::new(ui.available_width(), row_h),
                                egui::Sense::click(),
                            );
                            let row_resp = row_resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                            if row_resp.hovered() {
                                ui.painter().rect_filled(
                                    row_rect,
                                    CornerRadius::same(4),
                                    BG_HOVER,
                                );
                            }

                            let mut row_ui =
                                clickable_row_child(ui, row_rect.shrink2(Vec2::new(6.0, 5.0)));
                            draw_avatar_circle(
                                &mut row_ui,
                                &m.user_id,
                                &m.username,
                                32.0,
                                Some(m.status),
                                BG_SIDEBAR,
                                egui::Sense::hover(),
                            );
                            row_ui.add_space(8.0);
                            let name_color = if m.status == PresenceStatus::Offline {
                                TEXT_MUTED
                            } else {
                                self.member_role_color(&gid, &m.user_id)
                                    .unwrap_or(TEXT_PRIMARY)
                            };
                            row_ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 0.0;
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&m.username).size(13.5).color(name_color),
                                    )
                                    .truncate()
                                    .selectable(false),
                                );
                                if let Some(ref cs) = m.custom_status {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(cs).size(10.5).color(TEXT_MUTED),
                                        )
                                        .truncate()
                                        .selectable(false),
                                    );
                                }
                            });

                            if row_resp.clicked() {
                                open_profile_user = Some((m.user_id.clone(), m.username.clone()));
                            }

                            row_resp.context_menu(|ui| {
                                if ui.button("👤 Xem hồ sơ").clicked() {
                                    open_profile_user =
                                        Some((m.user_id.clone(), m.username.clone()));
                                    ui.close();
                                }
                                if m.user_id != self.self_user_id
                                    && ui.button("💬 Nhắn tin riêng (DM)").clicked()
                                {
                                    open_dm_user = Some(m.user_id.clone());
                                    ui.close();
                                }
                                if ui.button("📋 Sao chép ID").clicked() {
                                    ui.ctx().copy_text(m.user_id.clone());
                                    ui.close();
                                }
                            });
                        }
                    });
            });

        if let Some((uid, uname)) = open_profile_user {
            self.open_user_profile(uid, uname);
        }
        if let Some(uid) = open_dm_user {
            self.worker.send(NetCommand::OpenDmWithUser { user_id: uid });
        }
    }
}
