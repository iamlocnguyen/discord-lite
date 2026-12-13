use eframe::egui::{self, Color32, CornerRadius, Key, Modifiers, RichText, Vec2};

use crate::models::{NetCommand, PresenceStatus, RelationshipAction, RelationshipType};

use super::theme::{
    BG_ACTIVE, BG_DOCK, BG_RAIL, BG_SIDEBAR, BG_SURFACE, BLURPLE, TEXT_BODY, TEXT_ERROR,
    TEXT_MUTED, TEXT_PRIMARY, TEXT_SUCCESS, draw_avatar_circle, rgb_u32_to_color32, status_color,
};
use super::{ActiveView, DiscordLiteApp, QrState, QuickSwitchItem, save_local_settings};

impl DiscordLiteApp {
    /// Renders active modal overlays: Quick Switcher, User Settings, Topic, Profile Popover,
    /// Create Thread, and Create Group DM.
    pub(super) fn render_modals(&mut self, ctx: &egui::Context) {
        if self.quick_switcher.open {
            self.render_quick_switcher_modal(ctx);
        }
        if self.settings_open {
            self.render_settings_modal(ctx);
        }
        if self.topic_modal_open {
            self.render_topic_modal(ctx);
        }
        if self.profile_popover.is_some() {
            self.render_profile_popover(ctx);
        }
        if self.thread_create_modal.is_some() {
            self.render_thread_create_modal(ctx);
        }
        if self.group_dm_modal_open {
            self.render_group_dm_modal(ctx);
        }
    }

    fn render_quick_switcher_modal(&mut self, ctx: &egui::Context) {
        let mut candidates = Vec::new();
        for dm in &self.dms {
            candidates.push(QuickSwitchItem {
                guild_id: None,
                channel_id: dm.id.clone(),
                label: format!("@ {}", dm.name),
                subtitle: "Tin nhắn trực tiếp".to_string(),
                is_voice: false,
            });
        }
        for g in &self.guilds {
            for ch in &g.channels {
                if ch.is_category {
                    continue;
                }
                let prefix = if ch.is_voice { "🔊" } else { "#" };
                candidates.push(QuickSwitchItem {
                    guild_id: Some(g.id.clone()),
                    channel_id: ch.id.clone(),
                    label: format!("{prefix} {}", ch.name),
                    subtitle: g.name.clone(),
                    is_voice: ch.is_voice,
                });
            }
        }

        let q = self.quick_switcher.query.trim().to_lowercase();
        let mut filtered: Vec<(bool, QuickSwitchItem)> = candidates
            .into_iter()
            .filter_map(|item| {
                let label_match = q.is_empty() || item.label.to_lowercase().contains(&q);
                let sub_match = item.subtitle.to_lowercase().contains(&q);
                if label_match || sub_match {
                    Some((!label_match, item))
                } else {
                    None
                }
            })
            .collect();
        filtered.sort_by_key(|(sub_only, _)| *sub_only);
        let filtered: Vec<QuickSwitchItem> =
            filtered.into_iter().map(|(_, i)| i).take(14).collect();

        if !filtered.is_empty() && self.quick_switcher.selected_idx >= filtered.len() {
            self.quick_switcher.selected_idx = filtered.len() - 1;
        }

        let down = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowDown));
        let up = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowUp));
        let enter = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));

        if down && !filtered.is_empty() {
            self.quick_switcher.selected_idx =
                (self.quick_switcher.selected_idx + 1) % filtered.len();
        }
        if up && !filtered.is_empty() {
            self.quick_switcher.selected_idx = if self.quick_switcher.selected_idx == 0 {
                filtered.len() - 1
            } else {
                self.quick_switcher.selected_idx - 1
            };
        }

        let mut pick_item: Option<usize> = if enter && !filtered.is_empty() {
            Some(self.quick_switcher.selected_idx)
        } else {
            None
        };

        egui::Window::new("Chuyển nhanh kênh / DM (Ctrl+K)")
            .collapsible(false)
            .resizable(false)
            .frame(
                egui::Frame::NONE
                    .fill(BG_SIDEBAR)
                    .stroke(egui::Stroke::new(1.0, BG_RAIL))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(egui::Margin::same(14)),
            )
            .anchor(egui::Align2::CENTER_TOP, Vec2::new(0.0, 88.0))
            .fixed_size(Vec2::new(480.0, 340.0))
            .show(ctx, |ui| {
                let edit_resp = ui.add(
                    egui::TextEdit::singleline(&mut self.quick_switcher.query)
                        .hint_text("Bạn muốn đi đâu? Nhập tên kênh, máy chủ hoặc DM...")
                        .desired_width(f32::INFINITY),
                );
                edit_resp.request_focus();
                ui.add_space(6.0);
                ui.separator();

                egui::ScrollArea::vertical().max_height(255.0).show(ui, |ui| {
                    if filtered.is_empty() {
                        ui.add_space(16.0);
                        ui.label(
                            RichText::new("Không tìm thấy kênh hoặc cuộc trò chuyện phù hợp.")
                                .color(TEXT_MUTED),
                        );
                    }
                    for (idx, item) in filtered.iter().enumerate() {
                        let selected = idx == self.quick_switcher.selected_idx;
                        let bg = if selected { BG_ACTIVE } else { Color32::TRANSPARENT };
                        egui::Frame::NONE
                            .fill(bg)
                            .corner_radius(CornerRadius::same(4))
                            .inner_margin(egui::Margin::symmetric(8, 5))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new(&item.label).color(TEXT_PRIMARY),
                                            )
                                            .frame(false),
                                        )
                                        .clicked()
                                    {
                                        pick_item = Some(idx);
                                    }
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            ui.label(
                                                RichText::new(&item.subtitle)
                                                    .size(11.0)
                                                    .color(TEXT_MUTED),
                                            );
                                        },
                                    );
                                });
                            });
                    }
                });
            });

        if let Some(idx) = pick_item
            && let Some(item) = filtered.get(idx)
        {
            match &item.guild_id {
                Some(gid) => self.active_view = ActiveView::Guild(gid.clone()),
                None => self.active_view = ActiveView::DirectMessages,
            }
            self.dm_home_active = false;
            if item.is_voice {
                self.worker.send(NetCommand::JoinVoice {
                    guild_id: item.guild_id.clone(),
                    channel_id: item.channel_id.clone(),
                    channel_name: item.label.trim_start_matches("🔊 ").to_string(),
                });
            } else {
                self.select_channel(item.channel_id.clone(), item.label.clone());
            }
            self.quick_switcher.open = false;
        }
    }

    fn render_settings_modal(&mut self, ctx: &egui::Context) {
        let mut open = self.settings_open;
        let mut trigger_logout = false;
        let mut new_status: Option<PresenceStatus> = None;
        let mut send_custom_status = false;
        let mut audio_changed = false;
        let mut save_prefs = false;

        egui::Window::new("Cài đặt người dùng")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .frame(
                egui::Frame::NONE
                    .fill(BG_SIDEBAR)
                    .stroke(egui::Stroke::new(1.0, BG_RAIL))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(egui::Margin::same(16)),
            )
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .fixed_size(Vec2::new(460.0, 500.0))
            .show(ctx, |ui| {
                // Account card
                egui::Frame::NONE
                    .fill(BG_DOCK)
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(egui::Margin::same(12))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            draw_avatar_circle(
                                ui,
                                &self.self_user_id,
                                &self.username,
                                44.0,
                                Some(self.user_settings.preferred_status),
                                BG_DOCK,
                                egui::Sense::hover(),
                            );
                            ui.add_space(10.0);
                            ui.vertical(|ui| {
                                ui.label(
                                    RichText::new(&self.username)
                                        .size(16.0)
                                        .strong()
                                        .color(TEXT_PRIMARY),
                                );
                                ui.label(
                                    RichText::new(format!("ID: {}", self.self_user_id))
                                        .size(11.5)
                                        .color(TEXT_MUTED),
                                );
                            });
                        });
                    });

                ui.add_space(12.0);
                ui.label(
                    RichText::new("TRẠNG THÁI HOẠT ĐỘNG (OP 3)")
                        .size(11.0)
                        .strong()
                        .color(TEXT_MUTED),
                );
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    for st in [
                        PresenceStatus::Online,
                        PresenceStatus::Idle,
                        PresenceStatus::Dnd,
                        PresenceStatus::Offline,
                    ] {
                        let active = self.user_settings.preferred_status == st;
                        let lbl = match st {
                            PresenceStatus::Online => "● Trực tuyến",
                            PresenceStatus::Idle => "● Tạm vắng",
                            PresenceStatus::Dnd => "● Không làm phiền",
                            PresenceStatus::Offline => "● Ẩn (Invisible)",
                            PresenceStatus::Unknown => "",
                        };
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new(lbl)
                                        .color(if active { Color32::WHITE } else { status_color(st) }),
                                )
                                .fill(if active { BLURPLE } else { BG_SURFACE }),
                            )
                            .clicked()
                        {
                            new_status = Some(st);
                        }
                    }
                });

                ui.add_space(8.0);
                ui.label(
                    RichText::new("TRẠNG THÁI TUỲ CHỈNH (CUSTOM STATUS)")
                        .size(11.0)
                        .strong()
                        .color(TEXT_MUTED),
                );
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let cs_edit = ui.add(
                        egui::TextEdit::singleline(&mut self.user_settings.custom_status)
                            .hint_text("Nhập trạng thái tuỳ chỉnh (tối đa 128 ký tự)...")
                            .desired_width(270.0),
                    );
                    if cs_edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        send_custom_status = true;
                    }
                    if ui.add(egui::Button::new("Đặt").fill(BLURPLE)).clicked() {
                        send_custom_status = true;
                    }
                    if ui.add(egui::Button::new("Xoá").fill(BG_SURFACE)).clicked() {
                        self.user_settings.custom_status.clear();
                        send_custom_status = true;
                    }
                });

                ui.add_space(12.0);
                ui.label(
                    RichText::new("THIẾT BỊ ÂM THANH (WASAPI)")
                        .size(11.0)
                        .strong()
                        .color(TEXT_MUTED),
                );
                ui.add_space(4.0);
                let in_label = self
                    .user_settings
                    .input_device
                    .clone()
                    .unwrap_or_else(|| "Mặc định hệ thống".to_string());
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Micro:").size(12.0).color(TEXT_BODY));
                    egui::ComboBox::from_id_salt("settings_audio_in")
                        .width(340.0)
                        .selected_text(&in_label)
                        .show_ui(ui, |ui| {
                            if ui
                                .selectable_value(
                                    &mut self.user_settings.input_device,
                                    None,
                                    "Mặc định hệ thống",
                                )
                                .changed()
                            {
                                audio_changed = true;
                            }
                            for dev in &self.audio_inventory.inputs {
                                if ui
                                    .selectable_value(
                                        &mut self.user_settings.input_device,
                                        Some(dev.clone()),
                                        dev,
                                    )
                                    .changed()
                                {
                                    audio_changed = true;
                                }
                            }
                        });
                });

                let out_label = self
                    .user_settings
                    .output_device
                    .clone()
                    .unwrap_or_else(|| "Mặc định hệ thống".to_string());
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Loa:   ").size(12.0).color(TEXT_BODY));
                    egui::ComboBox::from_id_salt("settings_audio_out")
                        .width(340.0)
                        .selected_text(&out_label)
                        .show_ui(ui, |ui| {
                            if ui
                                .selectable_value(
                                    &mut self.user_settings.output_device,
                                    None,
                                    "Mặc định hệ thống",
                                )
                                .changed()
                            {
                                audio_changed = true;
                            }
                            for dev in &self.audio_inventory.outputs {
                                if ui
                                    .selectable_value(
                                        &mut self.user_settings.output_device,
                                        Some(dev.clone()),
                                        dev,
                                    )
                                    .changed()
                                {
                                    audio_changed = true;
                                }
                            }
                        });
                });

                ui.add_space(12.0);
                ui.label(
                    RichText::new("GIAO DIỆN HIỂN THỊ TIN NHẮN")
                        .size(11.0)
                        .strong()
                        .color(TEXT_MUTED),
                );
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui
                        .selectable_label(
                            self.user_settings.cozy_mode,
                            "Thoải mái (Cozy — giống Discord Web)",
                        )
                        .clicked()
                    {
                        self.user_settings.cozy_mode = true;
                        save_prefs = true;
                    }
                    if ui
                        .selectable_label(
                            !self.user_settings.cozy_mode,
                            "Gọn (Compact)",
                        )
                        .clicked()
                    {
                        self.user_settings.cozy_mode = false;
                        save_prefs = true;
                    }
                });

                ui.add_space(14.0);
                ui.separator();
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("Discord Lite — 100% Pure Rust")
                            .size(11.5)
                            .color(TEXT_MUTED),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("Đăng xuất").color(Color32::WHITE).strong(),
                                )
                                .fill(TEXT_ERROR)
                                .min_size(Vec2::new(96.0, 30.0)),
                            )
                            .clicked()
                        {
                            trigger_logout = true;
                        }
                    });
                });
            });

        self.settings_open = open;

        if let Some(st) = new_status {
            self.user_settings.preferred_status = st;
            send_custom_status = true;
        }
        if send_custom_status {
            self.worker.send(NetCommand::SetPresence {
                status: self.user_settings.preferred_status,
                custom_status: self.user_settings.custom_status.clone(),
            });
            save_prefs = true;
        }
        if audio_changed {
            self.worker.send(NetCommand::SetAudioDevices {
                input_device: self.user_settings.input_device.clone(),
                output_device: self.user_settings.output_device.clone(),
            });
            save_prefs = true;
        }
        if save_prefs {
            save_local_settings(&self.user_settings);
        }
        if trigger_logout {
            self.settings_open = false;
            self.worker.send(NetCommand::Logout);
            self.clear_session_ui_state();
            self.qr_state = QrState::Loading;
            self.voice_channel_name = None;
            self.last_error = None;
        }
    }

    fn render_topic_modal(&mut self, ctx: &egui::Context) {
        let mut open = self.topic_modal_open;
        let topic = self
            .current_channel_topic()
            .unwrap_or_else(|| "Kênh này chưa có chủ đề.".to_string());
        egui::Window::new(format!("Chủ đề kênh {}", self.selected_channel_name))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .default_size(Vec2::new(440.0, 180.0))
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    ui.label(RichText::new(topic).size(13.5).color(TEXT_PRIMARY));
                });
            });
        self.topic_modal_open = open;
    }

    /// Renders the User Profile Popover with presence, bio, role pills, and relationship actions.
    fn render_profile_popover(&mut self, ctx: &egui::Context) {
        let Some(profile) = self.profile_popover.clone() else {
            return;
        };
        let mut open = true;
        let mut open_dm = false;
        let mut rel_action: Option<RelationshipAction> = None;
        let is_self = profile.user_id == self.self_user_id;

        egui::Window::new(format!("Hồ sơ — {}", profile.username))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .frame(
                egui::Frame::NONE
                    .fill(BG_SIDEBAR)
                    .stroke(egui::Stroke::new(1.0, BG_RAIL))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(egui::Margin::same(16)),
            )
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .fixed_size(Vec2::new(360.0, 310.0))
            .show(ctx, |ui| {
                egui::Frame::NONE
                    .fill(BG_DOCK)
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(egui::Margin::same(12))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            draw_avatar_circle(
                                ui,
                                &profile.user_id,
                                &profile.username,
                                52.0,
                                Some(profile.status),
                                BG_DOCK,
                                egui::Sense::hover(),
                            );
                            ui.add_space(10.0);
                            ui.vertical(|ui| {
                                ui.label(
                                    RichText::new(&profile.username)
                                        .size(16.5)
                                        .strong()
                                        .color(TEXT_PRIMARY),
                                );
                                ui.label(
                                    RichText::new(profile.status.label())
                                        .size(11.5)
                                        .color(status_color(profile.status)),
                                );
                                if let Some(ref cs) = profile.custom_status {
                                    ui.label(RichText::new(cs).size(12.0).color(TEXT_BODY));
                                }
                            });
                        });
                    });

                if let Some(ref bio) = profile.bio {
                    ui.add_space(10.0);
                    ui.label(
                        RichText::new("GIỚI THIỆU")
                            .size(10.5)
                            .strong()
                            .color(TEXT_MUTED),
                    );
                    ui.label(RichText::new(bio).size(12.5).color(TEXT_BODY));
                }

                if !profile.roles.is_empty() {
                    ui.add_space(10.0);
                    ui.label(
                        RichText::new("VAI TRÒ")
                            .size(10.5)
                            .strong()
                            .color(TEXT_MUTED),
                    );
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        for r in &profile.roles {
                            let dot_col = if r.color != 0 {
                                rgb_u32_to_color32(r.color)
                            } else {
                                TEXT_MUTED
                            };
                            egui::Frame::NONE
                                .fill(BG_DOCK)
                                .corner_radius(CornerRadius::same(4))
                                .inner_margin(egui::Margin::symmetric(6, 2))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.label(RichText::new("●").size(10.0).color(dot_col));
                                        ui.label(RichText::new(&r.name).size(11.5).color(TEXT_BODY));
                                    });
                                });
                        }
                    });
                }

                ui.add_space(12.0);
                ui.separator();
                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    if !is_self {
                        if profile.relationship != Some(RelationshipType::Blocked)
                            && ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("💬 Nhắn tin").color(Color32::WHITE),
                                    )
                                    .fill(BLURPLE),
                                )
                                .clicked()
                        {
                            open_dm = true;
                        }
                        match profile.relationship {
                            None => {
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new("➕ Kết bạn").color(Color32::WHITE),
                                        )
                                        .fill(TEXT_SUCCESS),
                                    )
                                    .clicked()
                                {
                                    rel_action = Some(RelationshipAction::Accept);
                                }
                            }
                            Some(RelationshipType::IncomingRequest) => {
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new("✓ Chấp nhận").color(Color32::WHITE),
                                        )
                                        .fill(TEXT_SUCCESS),
                                    )
                                    .clicked()
                                {
                                    rel_action = Some(RelationshipAction::Accept);
                                }
                            }
                            Some(RelationshipType::OutgoingRequest | RelationshipType::Friend) => {
                                if ui.button("✕ Xoá bạn").clicked() {
                                    rel_action = Some(RelationshipAction::RemoveOrDecline);
                                }
                            }
                            Some(RelationshipType::Blocked) => {
                                if ui.button("🔓 Bỏ chặn").clicked() {
                                    rel_action = Some(RelationshipAction::RemoveOrDecline);
                                }
                            }
                        }
                        if profile.relationship != Some(RelationshipType::Blocked)
                            && ui
                                .add(egui::Button::new(RichText::new("🚫 Chặn").color(TEXT_ERROR)))
                                .clicked()
                        {
                            rel_action = Some(RelationshipAction::Block);
                        }
                    }
                    if ui.button("📋 ID").clicked() {
                        ctx.copy_text(profile.user_id.clone());
                    }
                });
            });

        if !open {
            self.profile_popover = None;
        }
        if open_dm {
            self.profile_popover = None;
            self.worker.send(NetCommand::OpenDmWithUser {
                user_id: profile.user_id.clone(),
            });
        }
        if let Some(action) = rel_action {
            self.worker.send(NetCommand::UpdateRelationship {
                user_id: Some(profile.user_id),
                action,
            });
        }
    }

    /// Renders the modal dialog for creating a public thread from a guild message.
    fn render_thread_create_modal(&mut self, ctx: &egui::Context) {
        let Some((cid, mid, mut name)) = self.thread_create_modal.take() else {
            return;
        };
        let mut open = true;
        let mut cancel = false;
        let mut submit = false;

        egui::Window::new("🧵 Tạo chủ đề (Thread)")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .fixed_size(Vec2::new(380.0, 145.0))
            .show(ctx, |ui| {
                ui.label(
                    RichText::new("TÊN CHỦ ĐỀ (1–100 KÝ TỰ)")
                        .size(11.0)
                        .strong()
                        .color(TEXT_MUTED),
                );
                ui.add_space(6.0);
                let edit = ui.add(
                    egui::TextEdit::singleline(&mut name)
                        .hint_text("Nhập tên Thread...")
                        .desired_width(f32::INFINITY),
                );
                if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    submit = true;
                }
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if ui
                        .add(
                            egui::Button::new(RichText::new("Tạo Thread").color(Color32::WHITE))
                                .fill(BLURPLE),
                        )
                        .clicked()
                    {
                        submit = true;
                    }
                    if ui.button("Huỷ").clicked() {
                        cancel = true;
                    }
                });
            });

        if submit {
            self.worker.send(NetCommand::CreateThreadFromMessage {
                channel_id: cid,
                message_id: mid,
                name,
            });
        } else if open && !cancel {
            self.thread_create_modal = Some((cid, mid, name));
        }
    }

    /// Renders the modal dialog for creating a Group DM with 1–9 selected friends.
    fn render_group_dm_modal(&mut self, ctx: &egui::Context) {
        let mut open = self.group_dm_modal_open;
        let mut cancel = false;
        let mut submit = false;

        egui::Window::new("👥 Tạo Nhóm DM (tối đa 9 bạn)")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .fixed_size(Vec2::new(380.0, 340.0))
            .show(ctx, |ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.group_dm_name)
                        .hint_text("Tên nhóm (tuỳ chọn)...")
                        .desired_width(f32::INFINITY),
                );
                ui.add_space(8.0);
                ui.label(
                    RichText::new(format!("ĐÃ CHỌN: {}/9", self.group_dm_selected.len()))
                        .size(11.0)
                        .strong()
                        .color(TEXT_MUTED),
                );
                ui.separator();

                let friends: Vec<_> = self
                    .friends
                    .iter()
                    .filter(|f| f.relationship == RelationshipType::Friend)
                    .cloned()
                    .collect();

                egui::ScrollArea::vertical().max_height(190.0).show(ui, |ui| {
                    if friends.is_empty() {
                        ui.label(RichText::new("Chưa có bạn bè nào để chọn.").color(TEXT_MUTED));
                    }
                    for f in &friends {
                        let mut checked = self.group_dm_selected.contains(&f.user_id);
                        if ui.checkbox(&mut checked, &f.username).changed() {
                            if checked {
                                if self.group_dm_selected.len() < 9 {
                                    self.group_dm_selected.insert(f.user_id.clone());
                                }
                            } else {
                                self.group_dm_selected.remove(&f.user_id);
                            }
                        }
                    }
                });

                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui
                        .add(
                            egui::Button::new(RichText::new("Tạo Nhóm").color(Color32::WHITE))
                                .fill(BLURPLE),
                        )
                        .clicked()
                    {
                        submit = true;
                    }
                    if ui.button("Huỷ").clicked() {
                        cancel = true;
                    }
                });
            });

        self.group_dm_modal_open = open && !cancel;
        if submit {
            let recipients: Vec<String> = self.group_dm_selected.iter().cloned().collect();
            let name = self.group_dm_name.trim().to_string();
            self.group_dm_modal_open = false;
            self.group_dm_selected.clear();
            self.group_dm_name.clear();
            self.worker.send(NetCommand::CreateGroupDm {
                recipient_ids: recipients,
                name: if name.is_empty() { None } else { Some(name) },
            });
        }
    }
}
