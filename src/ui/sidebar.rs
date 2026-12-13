use eframe::egui::{self, Color32, CornerRadius, FontId, Pos2, Rect, RichText, Vec2};

use crate::models::{
    ChannelSummary, NetCommand, PresenceStatus, RelationshipType, ScreenShareQuality,
};

use super::theme::{
    BG_ACTIVE, BG_DOCK, BG_HOVER, BG_RAIL, BG_SIDEBAR, BLURPLE, TEXT_CHANNEL, TEXT_ERROR,
    TEXT_LINK, TEXT_MUTED, TEXT_PRIMARY, TEXT_SUCCESS, draw_avatar_circle,
    draw_avatar_circle_speaking, draw_mention_badge,
};
use super::{ActiveView, DiscordLiteApp, RightDrawer};

impl DiscordLiteApp {
    /// Renders the 240px Discord Web channel/DM sidebar with 48px header,
    /// scrollable list, and bottom `#232428` Voice/Go Live & User Docks.
    pub(super) fn render_channels_panel(&mut self, ui: &mut egui::Ui) {
        egui::Panel::left("channels_panel")
            .exact_size(240.0)
            .resizable(false)
            .frame(egui::Frame::NONE.fill(BG_SIDEBAR).inner_margin(egui::Margin::ZERO))
            .show(ui, |ui| {
                // 1. 48px Discord Web Sidebar Header
                self.render_sidebar_header(ui);

                let mut chosen: Option<(String, String)> = None;
                let mut open_thread: Option<String> = None;
                let mut open_friends_home = false;
                let mut open_group_dm = false;
                let mut join_voice: Option<(Option<String>, String, String)> = None;
                let mut toggle_category: Option<String> = None;
                let mut ack_channel: Option<(String, String)> = None;
                let mut mute_channel: Option<(String, String, bool)> = None;

                let voice_dock_h = if self.voice_channel_name.is_some() {
                    if self.screen_share_status.is_empty() {
                        100.0
                    } else {
                        118.0
                    }
                } else {
                    0.0
                };
                let user_dock_h = 68.0;
                let scroll_h = (ui.available_height() - voice_dock_h - user_dock_h).max(80.0);

                egui::ScrollArea::vertical()
                    .id_salt("channels_scroll")
                    .max_height(scroll_h)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.add_space(6.0);
                        match &self.active_view {
                            ActiveView::DirectMessages => {
                                self.render_dm_sidebar_list(
                                    ui,
                                    &mut open_friends_home,
                                    &mut open_group_dm,
                                    &mut chosen,
                                    &mut ack_channel,
                                );
                            }
                            ActiveView::Guild(gid) => {
                                if let Some(g) = self.guilds.iter().find(|g| &g.id == gid) {
                                    if g.channels.is_empty() {
                                        ui.add_space(10.0);
                                        ui.horizontal(|ui| {
                                            ui.add_space(12.0);
                                            ui.label(
                                                RichText::new("Đang tải danh sách kênh...")
                                                    .color(TEXT_MUTED),
                                            );
                                        });
                                    } else {
                                        self.render_guild_channel_tree(
                                            ui,
                                            gid,
                                            &g.channels,
                                            &mut chosen,
                                            &mut open_thread,
                                            &mut join_voice,
                                            &mut toggle_category,
                                            &mut ack_channel,
                                            &mut mute_channel,
                                        );
                                    }
                                }
                            }
                        }
                        ui.add_space(8.0);
                    });

                if open_friends_home {
                    self.dm_home_active = true;
                }
                if open_group_dm {
                    self.group_dm_modal_open = true;
                    self.group_dm_name.clear();
                    self.group_dm_selected.clear();
                }
                if let Some(cat_id) = toggle_category
                    && !self.collapsed_categories.remove(&cat_id)
                {
                    self.collapsed_categories.insert(cat_id);
                }
                if let Some((cid, cname)) = chosen {
                    self.dm_home_active = false;
                    self.select_channel(cid, cname);
                }
                if let Some(tid) = open_thread {
                    self.dm_home_active = false;
                    self.open_thread_drawer(tid);
                }
                if let Some((cid, mid)) = ack_channel {
                    self.worker.send(NetCommand::AckMessage {
                        channel_id: cid,
                        message_id: mid,
                    });
                }
                if let Some((gid, cid, muted)) = mute_channel {
                    self.worker.send(NetCommand::SetChannelMuted {
                        guild_id: gid,
                        channel_id: cid,
                        muted,
                    });
                }
                if let Some((gid, cid, cname)) = join_voice {
                    self.worker.send(NetCommand::JoinVoice {
                        guild_id: gid,
                        channel_id: cid,
                        channel_name: cname,
                    });
                }

                // 2. Bottom Voice/Go Live & User Docks (#232428)
                ui.spacing_mut().item_spacing.y = 0.0;
                self.render_sidebar_docks(ui);
            });
    }

    fn render_sidebar_header(&mut self, ui: &mut egui::Ui) {
        let (rect, _) = ui.allocate_exact_size(Vec2::new(240.0, 48.0), egui::Sense::hover());
        let painter = ui.painter_at(rect);
        painter.line_segment(
            [
                Pos2::new(rect.left(), rect.bottom() - 0.5),
                Pos2::new(rect.right(), rect.bottom() - 0.5),
            ],
            egui::Stroke::new(1.0, BG_RAIL),
        );

        let mut inner = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(rect.shrink2(Vec2::new(10.0, 8.0)))
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );

        match &self.active_view {
            ActiveView::DirectMessages => {
                if inner
                    .add(
                        egui::Button::new(
                            RichText::new("Tìm hoặc bắt đầu trò chuyện")
                                .size(12.5)
                                .color(TEXT_MUTED),
                        )
                        .fill(BG_RAIL)
                        .corner_radius(CornerRadius::same(4))
                        .min_size(Vec2::new(220.0, 28.0)),
                    )
                    .on_hover_text("Mở trình chuyển nhanh (Ctrl+K)")
                    .clicked()
                {
                    self.quick_switcher.open = true;
                    self.quick_switcher.query.clear();
                    self.quick_switcher.selected_idx = 0;
                }
            }
            ActiveView::Guild(gid) => {
                let name = self
                    .guilds
                    .iter()
                    .find(|g| &g.id == gid)
                    .map(|g| g.name.clone())
                    .unwrap_or_else(|| "Máy chủ".to_string());
                inner.add(
                    egui::Label::new(
                        RichText::new(name)
                            .size(15.0)
                            .strong()
                            .color(TEXT_PRIMARY),
                    )
                    .truncate(),
                );
            }
        }
    }

    fn render_dm_sidebar_list(
        &self,
        ui: &mut egui::Ui,
        open_friends_home: &mut bool,
        open_group_dm: &mut bool,
        chosen: &mut Option<(String, String)>,
        ack_channel: &mut Option<(String, String)>,
    ) {
        let pending_in = self
            .friends
            .iter()
            .filter(|f| f.relationship == RelationshipType::IncomingRequest)
            .count() as u32;

        // "Friends" button at top of DM sidebar
        let (f_rect, f_resp) =
            ui.allocate_exact_size(Vec2::new(224.0, 38.0), egui::Sense::click());
        let f_rect = f_rect.translate(Vec2::new(8.0, 0.0));
        if self.dm_home_active {
            ui.painter()
                .rect_filled(f_rect, CornerRadius::same(4), BG_ACTIVE);
        } else if f_resp.hovered() {
            ui.painter()
                .rect_filled(f_rect, CornerRadius::same(4), BG_HOVER);
        }
        let mut f_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(f_rect.shrink2(Vec2::new(10.0, 0.0)))
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        f_ui.label(
            RichText::new("👥  Bạn bè")
                .size(14.0)
                .strong()
                .color(if self.dm_home_active {
                    Color32::WHITE
                } else {
                    TEXT_CHANNEL
                }),
        );
        if pending_in > 0 {
            draw_mention_badge(
                ui.painter(),
                Pos2::new(f_rect.right() - 16.0, f_rect.center().y),
                pending_in,
            );
        }
        if f_resp.clicked() {
            *open_friends_home = true;
        }

        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.add_space(14.0);
            ui.label(
                RichText::new("TIN NHẮN TRỰC TIẾP")
                    .size(11.0)
                    .strong()
                    .color(TEXT_MUTED),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_space(10.0);
                if ui
                    .add(egui::Button::new(RichText::new("+").size(14.0).color(TEXT_MUTED)).frame(false))
                    .on_hover_text("Tạo nhóm DM")
                    .clicked()
                {
                    *open_group_dm = true;
                }
            });
        });
        ui.add_space(4.0);

        if self.dms.is_empty() {
            ui.horizontal(|ui| {
                ui.add_space(14.0);
                ui.label(RichText::new("Không có hội thoại DM.").size(12.5).color(TEXT_MUTED));
            });
            return;
        }

        for dm in &self.dms {
            let selected =
                !self.dm_home_active && self.selected_channel_id.as_deref() == Some(dm.id.as_str());
            let unread = self.is_channel_unread(&dm.id);
            let mentions = self.channel_mention_count(&dm.id);

            let (row_rect, row_resp) =
                ui.allocate_exact_size(Vec2::new(240.0, 42.0), egui::Sense::click());
            let pill_rect = row_rect.shrink2(Vec2::new(8.0, 1.0));
            if selected {
                ui.painter()
                    .rect_filled(pill_rect, CornerRadius::same(4), BG_ACTIVE);
            } else if row_resp.hovered() {
                ui.painter()
                    .rect_filled(pill_rect, CornerRadius::same(4), BG_HOVER);
            }
            if unread && !selected {
                ui.painter().circle_filled(
                    Pos2::new(row_rect.left() + 3.0, row_rect.center().y),
                    2.5,
                    Color32::WHITE,
                );
            }

            let status_opt = self.find_dm_peer_status(&dm.name);
            let mut inner = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(pill_rect.shrink2(Vec2::new(8.0, 4.0)))
                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
            );
            draw_avatar_circle(
                &mut inner,
                &dm.id,
                &dm.name,
                30.0,
                status_opt,
                if selected { BG_ACTIVE } else { BG_SIDEBAR },
                egui::Sense::hover(),
            );
            inner.add_space(8.0);
            let name_color = if selected || unread || mentions > 0 {
                TEXT_PRIMARY
            } else {
                TEXT_CHANNEL
            };
            let dm_label = if dm.is_group_dm {
                format!("👥 {}", dm.name)
            } else {
                dm.name.clone()
            };
            inner.add(
                egui::Label::new(RichText::new(dm_label).size(13.5).color(name_color)).truncate(),
            );

            if mentions > 0 {
                draw_mention_badge(
                    ui.painter(),
                    Pos2::new(pill_rect.right() - 16.0, pill_rect.center().y),
                    mentions,
                );
            }

            if row_resp.clicked() {
                *chosen = Some((dm.id.clone(), format!("@ {}", dm.name)));
            }
            if let Some(last_mid) = self.last_message_ids.get(&dm.id).cloned() {
                row_resp.context_menu(|ui| {
                    if ui.button("✓ Đánh dấu đã đọc").clicked() {
                        *ack_channel = Some((dm.id.clone(), last_mid.clone()));
                        ui.close();
                    }
                });
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_guild_channel_tree(
        &self,
        ui: &mut egui::Ui,
        gid: &str,
        channels: &[ChannelSummary],
        chosen: &mut Option<(String, String)>,
        open_thread: &mut Option<String>,
        join_voice: &mut Option<(Option<String>, String, String)>,
        toggle_category: &mut Option<String>,
        ack_channel: &mut Option<(String, String)>,
        mute_channel: &mut Option<(String, String, bool)>,
    ) {
        let mut categories: Vec<&ChannelSummary> =
            channels.iter().filter(|c| c.is_category).collect();
        categories.sort_by_key(|c| c.position);

        let category_ids: std::collections::HashSet<&str> =
            categories.iter().map(|c| c.id.as_str()).collect();

        let uncategorized: Vec<&ChannelSummary> = channels
            .iter()
            .filter(|c| {
                !c.is_category
                    && !c.is_thread
                    && c.parent_id
                        .as_deref()
                        .is_none_or(|pid| !category_ids.contains(pid))
            })
            .collect();
        for ch in uncategorized {
            self.render_single_channel_row(
                ui,
                gid,
                ch,
                channels,
                chosen,
                open_thread,
                join_voice,
                ack_channel,
                mute_channel,
            );
        }

        for cat in categories {
            let collapsed = self.collapsed_categories.contains(&cat.id);
            let arrow = if collapsed { "▸" } else { "▾" };
            ui.add_space(10.0);
            let (cat_rect, cat_resp) =
                ui.allocate_exact_size(Vec2::new(240.0, 22.0), egui::Sense::click());
            let col = if cat_resp.hovered() {
                TEXT_PRIMARY
            } else {
                TEXT_MUTED
            };
            ui.painter().text(
                Pos2::new(cat_rect.left() + 10.0, cat_rect.center().y),
                egui::Align2::LEFT_CENTER,
                format!("{arrow}  {}", cat.name.to_uppercase()),
                FontId::proportional(11.0),
                col,
            );
            if cat_resp.clicked() {
                *toggle_category = Some(cat.id.clone());
            }

            if !collapsed {
                let mut children: Vec<&ChannelSummary> = channels
                    .iter()
                    .filter(|c| {
                        !c.is_category
                            && !c.is_thread
                            && c.parent_id.as_deref() == Some(cat.id.as_str())
                    })
                    .collect();
                children.sort_by_key(|c| (c.is_voice, c.position));
                for ch in children {
                    self.render_single_channel_row(
                        ui,
                        gid,
                        ch,
                        channels,
                        chosen,
                        open_thread,
                        join_voice,
                        ack_channel,
                        mute_channel,
                    );
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_single_channel_row(
        &self,
        ui: &mut egui::Ui,
        gid: &str,
        ch: &ChannelSummary,
        all_channels: &[ChannelSummary],
        chosen: &mut Option<(String, String)>,
        open_thread: &mut Option<String>,
        join_voice: &mut Option<(Option<String>, String, String)>,
        ack_channel: &mut Option<(String, String)>,
        mute_channel: &mut Option<(String, String, bool)>,
    ) {
        if ch.is_voice {
            let in_this_voice = self.voice_channel_name.as_deref() == Some(ch.name.as_str());
            let (row_rect, row_resp) =
                ui.allocate_exact_size(Vec2::new(240.0, 32.0), egui::Sense::click());
            let pill_rect = row_rect.shrink2(Vec2::new(8.0, 1.0));
            if in_this_voice {
                ui.painter()
                    .rect_filled(pill_rect, CornerRadius::same(4), BG_ACTIVE);
            } else if row_resp.hovered() {
                ui.painter()
                    .rect_filled(pill_rect, CornerRadius::same(4), BG_HOVER);
            }
            let text_col = if in_this_voice {
                TEXT_SUCCESS
            } else if row_resp.hovered() {
                TEXT_PRIMARY
            } else {
                TEXT_CHANNEL
            };
            let mut inner = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(pill_rect.shrink2(Vec2::new(8.0, 0.0)))
                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
            );
            inner.label(RichText::new("🔊").size(13.5).color(TEXT_MUTED));
            inner.add_space(6.0);
            inner.add(egui::Label::new(RichText::new(&ch.name).size(13.5).color(text_col)).truncate());

            if row_resp.clicked() {
                *join_voice = Some((Some(gid.to_string()), ch.id.clone(), ch.name.clone()));
            }

            if let Some(parts) = self.voice_participants.get(&ch.id) {
                for p in parts {
                    let speaking = self.speaking_users.contains(&p.user_id);
                    ui.horizontal(|ui| {
                        ui.add_space(28.0);
                        draw_avatar_circle_speaking(
                            ui,
                            &p.user_id,
                            &p.username,
                            20.0,
                            None,
                            BG_SIDEBAR,
                            speaking,
                            egui::Sense::hover(),
                        );
                        ui.add_space(6.0);
                        let flags = match (p.self_deaf, p.self_mute) {
                            (true, _) => " 🎧",
                            (false, true) => " 🔇",
                            (false, false) => "",
                        };
                        ui.label(
                            RichText::new(format!("{}{flags}", p.username))
                                .size(12.5)
                                .color(if speaking { TEXT_SUCCESS } else { TEXT_MUTED }),
                        );
                    });
                    ui.add_space(2.0);
                }
            }
        } else {
            let selected = self.selected_channel_id.as_deref() == Some(ch.id.as_str());
            let unread = self.is_channel_unread(&ch.id);
            let mentions = self.channel_mention_count(&ch.id);
            let ch_muted = self.is_channel_muted(&ch.id);

            let (row_rect, row_resp) =
                ui.allocate_exact_size(Vec2::new(240.0, 32.0), egui::Sense::click());
            let pill_rect = row_rect.shrink2(Vec2::new(8.0, 1.0));
            if selected {
                ui.painter()
                    .rect_filled(pill_rect, CornerRadius::same(4), BG_ACTIVE);
            } else if row_resp.hovered() {
                ui.painter()
                    .rect_filled(pill_rect, CornerRadius::same(4), BG_HOVER);
            }
            if unread && !selected {
                ui.painter().circle_filled(
                    Pos2::new(row_rect.left() + 3.0, row_rect.center().y),
                    2.5,
                    Color32::WHITE,
                );
            }

            let text_col = if selected || unread || mentions > 0 {
                TEXT_PRIMARY
            } else if ch_muted {
                Color32::from_rgb(100, 106, 114)
            } else if row_resp.hovered() {
                TEXT_BODY_HOVER
            } else {
                TEXT_CHANNEL
            };
            let mut inner = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(pill_rect.shrink2(Vec2::new(8.0, 0.0)))
                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
            );
            inner.label(RichText::new("#").size(16.0).color(TEXT_MUTED));
            inner.add_space(6.0);
            let suffix = if ch_muted { " 🔕" } else { "" };
            inner.add(
                egui::Label::new(
                    RichText::new(format!("{}{suffix}", ch.name))
                        .size(13.5)
                        .color(text_col),
                )
                .truncate(),
            );

            if mentions > 0 {
                draw_mention_badge(
                    ui.painter(),
                    Pos2::new(pill_rect.right() - 16.0, pill_rect.center().y),
                    mentions,
                );
            }

            if row_resp.clicked() {
                *chosen = Some((ch.id.clone(), format!("# {}", ch.name)));
            }
            let last_mid_opt = self.last_message_ids.get(&ch.id).cloned();
            row_resp.context_menu(|ui| {
                if let Some(ref last_mid) = last_mid_opt
                    && ui.button("✓ Đánh dấu đã đọc").clicked()
                {
                    *ack_channel = Some((ch.id.clone(), last_mid.clone()));
                    ui.close();
                }
                let mute_lbl = if ch_muted {
                    "🔔 Bật thông báo kênh"
                } else {
                    "🔕 Tắt tiếng kênh"
                };
                if ui.button(mute_lbl).clicked() {
                    *mute_channel = Some((gid.to_string(), ch.id.clone(), !ch_muted));
                    ui.close();
                }
            });

            // Indented active threads nested under this parent text channel
            for th in all_channels
                .iter()
                .filter(|t| t.is_thread && !t.archived && t.parent_id.as_deref() == Some(ch.id.as_str()))
            {
                let th_active = self.right_drawer == RightDrawer::Thread(th.id.clone());
                let (th_rect, th_resp) =
                    ui.allocate_exact_size(Vec2::new(240.0, 26.0), egui::Sense::click());
                let th_pill = Rect::from_min_max(
                    Pos2::new(th_rect.left() + 26.0, th_rect.top() + 1.0),
                    Pos2::new(th_rect.right() - 8.0, th_rect.bottom() - 1.0),
                );
                if th_active {
                    ui.painter()
                        .rect_filled(th_pill, CornerRadius::same(4), BG_ACTIVE);
                } else if th_resp.hovered() {
                    ui.painter()
                        .rect_filled(th_pill, CornerRadius::same(4), BG_HOVER);
                }
                let mut th_ui = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(th_pill.shrink2(Vec2::new(6.0, 0.0)))
                        .layout(egui::Layout::left_to_right(egui::Align::Center)),
                );
                th_ui.add(
                    egui::Label::new(
                        RichText::new(format!("↳ 🧵 {}", th.name))
                            .size(12.5)
                            .color(if th_active { TEXT_PRIMARY } else { TEXT_MUTED }),
                    )
                    .truncate(),
                );
                if th_resp.clicked() {
                    *open_thread = Some(th.id.clone());
                }
            }
        }
    }

    fn render_sidebar_docks(&mut self, ui: &mut egui::Ui) {
        ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
            // 1. 58px Discord Web User Dock (#232428)
            egui::Frame::NONE
                .fill(BG_DOCK)
                .inner_margin(egui::Margin {
                    left: 8,
                    right: 8,
                    top: 8,
                    bottom: 12,
                })
                .show(ui, |ui| {
                    ui.set_width(240.0 - 16.0);
                    ui.horizontal(|ui| {
                        let self_speaking = self.speaking_users.contains(&self.self_user_id);
                        let av_resp = draw_avatar_circle_speaking(
                            ui,
                            &self.self_user_id,
                            &self.username,
                            34.0,
                            Some(self.user_settings.preferred_status),
                            BG_DOCK,
                            self_speaking,
                            egui::Sense::click(),
                        )
                        .on_hover_text("Đổi trạng thái / Mở cài đặt");

                        if av_resp.clicked() {
                            self.audio_inventory = crate::audio::list_audio_devices();
                            self.settings_open = true;
                        }

                        ui.add_space(4.0);
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 0.0;
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&self.username)
                                        .size(13.0)
                                        .strong()
                                        .color(TEXT_PRIMARY),
                                )
                                .truncate(),
                            );
                            let sub_txt = if self.user_settings.custom_status.trim().is_empty() {
                                self.user_settings.preferred_status.label().to_string()
                            } else {
                                self.user_settings.custom_status.clone()
                            };
                            ui.add(
                                egui::Label::new(RichText::new(sub_txt).size(11.0).color(TEXT_MUTED))
                                    .truncate(),
                            );
                        });

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add(egui::Button::new("⚙").frame(false))
                                .on_hover_text("Cài đặt người dùng")
                                .clicked()
                            {
                                self.audio_inventory = crate::audio::list_audio_devices();
                                self.settings_open = true;
                            }
                            let deaf_lbl = if self.voice_deafened { "🔕" } else { "🎧" };
                            let deaf_btn = ui
                                .add(
                                    egui::Button::new(
                                        RichText::new(deaf_lbl).color(if self.voice_deafened {
                                            TEXT_ERROR
                                        } else {
                                            TEXT_PRIMARY
                                        }),
                                    )
                                    .frame(false),
                                )
                                .on_hover_text(if self.voice_deafened {
                                    "Bật loa"
                                } else {
                                    "Tắt loa"
                                });
                            if deaf_btn.clicked() {
                                self.voice_deafened = !self.voice_deafened;
                                self.worker.send(NetCommand::SetDeafen(self.voice_deafened));
                            }
                            let mic_lbl = if self.voice_muted { "🔇" } else { "🎤" };
                            let mic_btn = ui
                                .add(
                                    egui::Button::new(
                                        RichText::new(mic_lbl).color(if self.voice_muted {
                                            TEXT_ERROR
                                        } else {
                                            TEXT_PRIMARY
                                        }),
                                    )
                                    .frame(false),
                                )
                                .on_hover_text(if self.voice_muted {
                                    "Bật micro"
                                } else {
                                    "Tắt micro"
                                });
                            if mic_btn.clicked() {
                                self.voice_muted = !self.voice_muted;
                                self.worker.send(NetCommand::SetMute(self.voice_muted));
                            }
                        });
                    });
                });

            // 2. Voice & Go Live Dock (when connected to voice)
            if let Some(ref v_name) = self.voice_channel_name.clone() {
                egui::Frame::NONE
                    .fill(BG_DOCK)
                    .stroke(egui::Stroke::new(1.0, BG_RAIL))
                    .inner_margin(egui::Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.set_width(240.0 - 20.0);
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                let badge = if self.voice_dave_active {
                                    "Thoại đã kết nối • DAVE"
                                } else {
                                    "Đang kết nối thoại..."
                                };
                                ui.label(
                                    RichText::new(badge)
                                        .size(12.0)
                                        .strong()
                                        .color(TEXT_SUCCESS),
                                );
                                ui.label(
                                    RichText::new(format!("🔊 {v_name}"))
                                        .size(11.5)
                                        .color(TEXT_MUTED),
                                );
                            });
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new("Ngắt").size(11.5).color(Color32::WHITE),
                                            )
                                            .fill(TEXT_ERROR)
                                            .small(),
                                        )
                                        .clicked()
                                    {
                                        self.worker.send(NetCommand::LeaveVoice);
                                    }
                                },
                            );
                        });
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            let share_lbl = if self.screen_sharing {
                                "⏹ Dừng Share"
                            } else {
                                "🖥 Go Live"
                            };
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new(share_lbl)
                                            .size(11.5)
                                            .color(Color32::WHITE),
                                    )
                                    .fill(if self.screen_sharing {
                                        TEXT_ERROR
                                    } else {
                                        BLURPLE
                                    })
                                    .small(),
                                )
                                .clicked()
                            {
                                if self.screen_sharing {
                                    self.worker.send(NetCommand::StopScreenShare);
                                } else {
                                    self.worker.send(NetCommand::StartScreenShare {
                                        quality: self.screen_share_quality,
                                    });
                                }
                            }
                            ui.add_enabled_ui(!self.screen_sharing, |ui| {
                                egui::ComboBox::from_id_salt("screen_share_quality")
                                    .width(96.0)
                                    .selected_text(self.screen_share_quality.label())
                                    .show_ui(ui, |ui| {
                                        for q in ScreenShareQuality::ALL {
                                            ui.selectable_value(
                                                &mut self.screen_share_quality,
                                                q,
                                                q.label(),
                                            );
                                        }
                                    });
                            });
                        });
                        if !self.screen_share_status.is_empty() {
                            ui.add_space(2.0);
                            ui.label(
                                RichText::new(&self.screen_share_status)
                                    .size(10.5)
                                    .color(if self.screen_sharing {
                                        TEXT_LINK
                                    } else {
                                        TEXT_MUTED
                                    }),
                            );
                        }
                    });
            }
        });
    }

    fn find_dm_peer_status(&self, dm_name: &str) -> Option<PresenceStatus> {
        self.friends
            .iter()
            .find(|f| f.username == dm_name)
            .map(|f| f.status)
    }
}

const TEXT_BODY_HOVER: Color32 = Color32::from_rgb(219, 222, 225);
