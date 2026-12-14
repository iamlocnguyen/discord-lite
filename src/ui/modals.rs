use eframe::egui::{self, Color32, CornerRadius, Key, Modifiers, RichText, Vec2};

use crate::models::{NetCommand, PresenceStatus, RelationshipAction, RelationshipType};
use crate::updater::CURRENT_VERSION;

use super::theme::{
    BG_ACTIVE, BG_CALL_STAGE, BG_CHAT, BG_DOCK, BG_HOVER, BG_RAIL, BG_SIDEBAR, BG_SURFACE,
    BLURPLE, DiscordIcon, TEXT_BODY, TEXT_ERROR, TEXT_MUTED, TEXT_PRIMARY, TEXT_SUCCESS,
    draw_avatar_circle, draw_presence_badge, icon_button, rgb_u32_to_color32, status_color,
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
                let cname = item.label.trim_start_matches("🔊 ").to_string();
                self.join_voice_channel(item.guild_id.clone(), item.channel_id.clone(), cname);
            } else {
                self.select_channel(item.channel_id.clone(), item.label.clone());
            }
            self.quick_switcher.open = false;
        }
    }

    fn render_settings_modal(&mut self, ctx: &egui::Context) {
        let mut open = self.settings_open;
        let mut close_clicked = false;
        let mut trigger_logout = false;
        let mut new_status: Option<PresenceStatus> = None;
        let mut send_custom_status = false;
        let mut audio_changed = false;
        let mut tuning_changed = false;
        let mut toggle_mic_test = false;
        let mut save_prefs = false;

        egui::Window::new("Cài đặt người dùng")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .title_bar(false)
            .frame(
                egui::Frame::NONE
                    .fill(BG_CHAT)
                    .stroke(egui::Stroke::new(1.0, BG_RAIL))
                    .shadow(egui::Shadow {
                        offset: [0, 8],
                        blur: 20,
                        spread: 0,
                        color: Color32::from_black_alpha(120),
                    })
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(egui::Margin::ZERO),
            )
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .fixed_size(Vec2::new(660.0, 500.0))
            .show(ctx, |ui| {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::ZERO;
                    // Left Discord Settings Sidebar (#2B2D31)
                    egui::Frame::NONE
                        .fill(BG_SIDEBAR)
                        .corner_radius(CornerRadius {
                            nw: 8,
                            sw: 8,
                            ne: 0,
                            se: 0,
                        })
                        .inner_margin(egui::Margin::symmetric(10, 16))
                        .show(ui, |ui| {
                            ui.vertical(|ui| {
                                ui.set_width(156.0);
                                ui.set_height(500.0 - 32.0);
                                ui.label(
                                    RichText::new("CÀI ĐẶT NGƯỜI DÙNG")
                                        .size(11.0)
                                        .strong()
                                        .color(TEXT_MUTED),
                                );
                                ui.add_space(6.0);
                                for (idx, lbl) in [
                                    (0usize, "Tài khoản của tôi"),
                                    (1usize, "Giọng nói & Âm thanh"),
                                    (2usize, "Giao diện"),
                                ] {
                                    let active = self.settings_tab == idx;
                                    let (r, resp) = ui.allocate_exact_size(
                                        Vec2::new(156.0, 32.0),
                                        egui::Sense::click(),
                                    );
                                    if active {
                                        ui.painter().rect_filled(r, CornerRadius::same(4), BG_ACTIVE);
                                    } else if resp.hovered() {
                                        ui.painter().rect_filled(r, CornerRadius::same(4), BG_HOVER);
                                    }
                                    ui.painter().text(
                                        egui::pos2(r.left() + 10.0, r.center().y),
                                        egui::Align2::LEFT_CENTER,
                                        lbl,
                                        egui::FontId::proportional(13.5),
                                        if active { TEXT_PRIMARY } else { TEXT_BODY },
                                    );
                                    if resp
                                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                                        .clicked()
                                    {
                                        self.settings_tab = idx;
                                    }
                                    ui.add_space(2.0);
                                }

                                ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new("Đăng xuất")
                                                    .size(13.0)
                                                    .strong()
                                                    .color(TEXT_ERROR),
                                            )
                                            .fill(Color32::from_rgba_unmultiplied(242, 63, 66, 26))
                                            .corner_radius(CornerRadius::same(4))
                                            .min_size(Vec2::new(156.0, 32.0)),
                                        )
                                        .clicked()
                                    {
                                        trigger_logout = true;
                                    }
                                    ui.add_space(8.0);
                                    ui.separator();
                                });
                            });
                        });

                    // Right Settings Content Area (#313338)
                    egui::Frame::NONE
                        .fill(BG_CHAT)
                        .corner_radius(CornerRadius {
                            nw: 0,
                            sw: 0,
                            ne: 8,
                            se: 8,
                        })
                        .inner_margin(egui::Margin::same(20))
                        .show(ui, |ui| {
                            ui.vertical(|ui| {
                                ui.set_width(660.0 - 176.0 - 40.0);
                                ui.set_height(500.0 - 40.0);
                                ui.horizontal(|ui| {
                                let title = match self.settings_tab {
                                    0 => "Tài khoản của tôi",
                                    1 => "Cài đặt Giọng nói & Âm thanh",
                                    _ => "Giao diện hiển thị",
                                };
                                ui.label(
                                    RichText::new(title)
                                        .size(17.5)
                                        .strong()
                                        .color(TEXT_PRIMARY),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if icon_button(
                                            ui,
                                            DiscordIcon::Close,
                                            Vec2::splat(30.0),
                                            14.0,
                                            TEXT_MUTED,
                                            BG_HOVER,
                                            None,
                                            "Đóng (Esc)",
                                        )
                                        .clicked()
                                        {
                                            close_clicked = true;
                                        }
                                    },
                                );
                            });
                            ui.add_space(10.0);

                            egui::ScrollArea::vertical()
                                .id_salt("settings_modal_scroll")
                                .show(ui, |ui| {
                                    if self.settings_tab == 0 {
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
                            PresenceStatus::Online => "Trực tuyến",
                            PresenceStatus::Idle => "Tạm vắng",
                            PresenceStatus::Dnd => "Không làm phiền",
                            PresenceStatus::Offline => "Ẩn (Invisible)",
                            PresenceStatus::Unknown => "",
                        };
                        let (sr, sresp) = ui.allocate_exact_size(
                            Vec2::new(146.0, 32.0),
                            egui::Sense::click(),
                        );
                        let fill = if active {
                            BLURPLE
                        } else if sresp.hovered() {
                            BG_HOVER
                        } else {
                            BG_SIDEBAR
                        };
                        ui.painter().rect_filled(sr, CornerRadius::same(4), fill);
                        draw_presence_badge(
                            ui.painter(),
                            egui::pos2(sr.left() + 16.0, sr.center().y),
                            5.0,
                            st,
                            fill,
                        );
                        ui.painter().text(
                            egui::pos2(sr.left() + 28.0, sr.center().y),
                            egui::Align2::LEFT_CENTER,
                            lbl,
                            egui::FontId::proportional(12.5),
                            if active { Color32::WHITE } else { TEXT_BODY },
                        );
                        if sresp
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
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

                                    } else if self.settings_tab == 1 {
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

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Âm lượng Loa:").size(12.0).color(TEXT_BODY));
                    if ui
                        .add(
                            egui::Slider::new(&mut self.user_settings.output_gain, 0.0..=2.0)
                                .custom_formatter(|v, _| format!("{:.0}%", v * 100.0)),
                        )
                        .changed()
                    {
                        tuning_changed = true;
                    }
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Âm lượng Mic:").size(12.0).color(TEXT_BODY));
                    if ui
                        .add(
                            egui::Slider::new(&mut self.user_settings.mic_gain, 0.0..=2.0)
                                .custom_formatter(|v, _| format!("{:.0}%", v * 100.0)),
                        )
                        .changed()
                    {
                        tuning_changed = true;
                    }
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Lọc ồn (Gate):").size(12.0).color(TEXT_BODY));
                    if ui
                        .add(
                            egui::Slider::new(&mut self.user_settings.noise_gate, 0.0..=0.2)
                                .custom_formatter(|v, _| format!("{:.0}%", (v / 0.2) * 100.0)),
                        )
                        .on_hover_text("Ngưỡng âm lượng tối thiểu để mở micro; kéo về 0% nếu muốn thu liên tục.")
                        .changed()
                    {
                        tuning_changed = true;
                    }
                });

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let test_lbl = if self.mic_testing {
                        "Dừng thử Mic"
                    } else {
                        "Kiểm tra Mic"
                    };
                    if ui
                        .add(
                            egui::Button::new(RichText::new(test_lbl).size(12.0).color(Color32::WHITE))
                                .fill(if self.mic_testing { TEXT_ERROR } else { BLURPLE })
                                .corner_radius(CornerRadius::same(6)),
                        )
                        .clicked()
                    {
                        toggle_mic_test = true;
                    }
                    ui.add_space(8.0);

                    let bar_w = (ui.available_width() - 4.0).max(120.0);
                    let (bar_rect, _) =
                        ui.allocate_exact_size(Vec2::new(bar_w, 16.0), egui::Sense::hover());
                    ui.painter()
                        .rect_filled(bar_rect, CornerRadius::same(4), BG_DOCK);
                    // Scale 0.0..=0.25 RMS smoothly onto the meter so spoken speech (~0.05..0.2)
                    // fills visibly and aligns 1:1 with the 0.0..=0.20 noise gate marker.
                    let level_norm = (self.mic_test_level / 0.25).clamp(0.0, 1.0);
                    if self.mic_testing && level_norm > 0.005 {
                        let fill_rect = egui::Rect::from_min_max(
                            bar_rect.min,
                            egui::pos2(
                                bar_rect.min.x + bar_rect.width() * level_norm,
                                bar_rect.max.y,
                            ),
                        );
                        let fill_color = if self.mic_test_level >= self.user_settings.noise_gate {
                            TEXT_SUCCESS
                        } else {
                            TEXT_MUTED
                        };
                        ui.painter()
                            .rect_filled(fill_rect, CornerRadius::same(4), fill_color);
                    }
                    let gate_norm = (self.user_settings.noise_gate / 0.25).clamp(0.0, 1.0);
                    let gate_x = bar_rect.min.x + bar_rect.width() * gate_norm;
                    ui.painter().line_segment(
                        [
                            egui::pos2(gate_x, bar_rect.top() + 1.0),
                            egui::pos2(gate_x, bar_rect.bottom() - 1.0),
                        ],
                        egui::Stroke::new(2.0, Color32::from_rgb(240, 178, 50)),
                    );
                });

                                    } else {
                ui.label(
                    RichText::new("MẬT ĐỘ HIỂN THỊ TIN NHẮN")
                        .size(11.0)
                        .strong()
                        .color(TEXT_MUTED),
                );
                ui.add_space(8.0);
                for (is_cozy, title, desc) in [
                    (
                        true,
                        "Thoải mái (Cozy — mặc định Discord)",
                        "Gom tin nhắn liền kề với avatar tròn 40px bên trái.",
                    ),
                    (
                        false,
                        "Gọn (Compact)",
                        "Hiển thị nhiều tin nhắn hơn trên một màn hình theo dòng.",
                    ),
                ] {
                    let selected = self.user_settings.cozy_mode == is_cozy;
                    let resp = egui::Frame::NONE
                        .fill(if selected { BG_ACTIVE } else { BG_SIDEBAR })
                        .stroke(egui::Stroke::new(
                            1.0,
                            if selected { BLURPLE } else { BG_RAIL },
                        ))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(egui::Margin::same(12))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(
                                RichText::new(title)
                                    .size(13.5)
                                    .strong()
                                    .color(TEXT_PRIMARY),
                            );
                            ui.label(RichText::new(desc).size(12.0).color(TEXT_MUTED));
                        })
                        .response
                        .interact(egui::Sense::click())
                        .on_hover_cursor(egui::CursorIcon::PointingHand);
                    if resp.clicked() {
                        self.user_settings.cozy_mode = is_cozy;
                        save_prefs = true;
                    }
                    ui.add_space(8.0);
                }
                ui.add_space(8.0);
                ui.separator();
                ui.add_space(8.0);
                ui.label(
                    RichText::new("CẬP NHẬT & BIỂU TƯỢNG DESKTOP")
                        .size(11.0)
                        .strong()
                        .color(TEXT_MUTED),
                );
                ui.add_space(6.0);
                egui::Frame::NONE
                    .fill(BG_SIDEBAR)
                    .stroke(egui::Stroke::new(1.0, BG_RAIL))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(egui::Margin::same(12))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(
                            RichText::new(format!("Discord Lite v{CURRENT_VERSION} — 100% Pure Rust"))
                                .size(13.0)
                                .strong()
                                .color(TEXT_PRIMARY),
                        );
                        ui.add_space(4.0);
                        if let Some((is_err, ref msg)) = self.update_status_msg {
                            ui.label(
                                RichText::new(msg)
                                    .size(12.0)
                                    .color(if is_err { TEXT_ERROR } else { TEXT_SUCCESS }),
                            );
                            ui.add_space(4.0);
                        }
                        if let Some(pct) = self.update_downloading_pct {
                            ui.add(
                                egui::ProgressBar::new((pct as f32 / 100.0).clamp(0.0, 1.0))
                                    .text(format!("Đang tải {pct}%")),
                            );
                            ui.add_space(6.0);
                        }
                        ui.horizontal_wrapped(|ui| {
                            let busy = self.update_checking || self.update_downloading_pct.is_some();
                            let check_label = if self.update_checking {
                                "Đang kiểm tra..."
                            } else {
                                "Kiểm tra cập nhật"
                            };
                            if ui
                                .add_enabled(!busy, egui::Button::new(check_label))
                                .clicked()
                            {
                                self.update_checking = true;
                                self.update_status_msg = Some((
                                    false,
                                    "Đang kiểm tra phiên bản mới trên GitHub...".to_string(),
                                ));
                                self.worker.send(NetCommand::CheckForUpdates { manual: true });
                            }

                            if let Some(info) = self.available_update.clone()
                                && ui
                                    .add_enabled(
                                        self.update_downloading_pct.is_none(),
                                        egui::Button::new(
                                            RichText::new(format!("Cập nhật lên v{}", info.version))
                                                .color(Color32::WHITE),
                                        )
                                        .fill(BLURPLE),
                                    )
                                    .clicked()
                            {
                                self.dismissed_update_version = None;
                                self.update_downloading_pct = Some(0);
                                self.update_status_msg = Some((
                                    false,
                                    format!("Đang tải v{}...", info.version),
                                ));
                                self.worker.send(NetCommand::InstallUpdate(info));
                            }

                            if cfg!(windows) && ui.button("Tạo biểu tượng trên Desktop").clicked() {
                                match std::env::current_exe().map_err(|e| e.to_string()).and_then(
                                    |exe| crate::win_shell::create_desktop_shortcut_for_exe(&exe),
                                ) {
                                    Ok(lnk) => {
                                        self.user_settings.desktop_shortcut_created = true;
                                        save_prefs = true;
                                        self.update_status_msg = Some((
                                            false,
                                            format!(
                                                "Đã tạo biểu tượng ngoài Desktop: {}",
                                                lnk.display()
                                            ),
                                        ));
                                    }
                                    Err(err) => {
                                        self.update_status_msg = Some((true, err));
                                    }
                                }
                            }
                        });
                    });
                                    }
                                });
                            });
                        });
                });
            });

        if close_clicked {
            open = false;
        }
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
            if self.mic_testing {
                self.worker.send(NetCommand::StartMicTest {
                    input_device: self.user_settings.input_device.clone(),
                });
            }
            save_prefs = true;
        }
        if tuning_changed {
            self.worker.send(NetCommand::SetAudioTuning {
                output_gain: self.user_settings.output_gain,
                mic_gain: self.user_settings.mic_gain,
                noise_gate: self.user_settings.noise_gate,
            });
            save_prefs = true;
        }
        if toggle_mic_test {
            self.mic_testing = !self.mic_testing;
            if self.mic_testing {
                self.worker.send(NetCommand::StartMicTest {
                    input_device: self.user_settings.input_device.clone(),
                });
            } else {
                self.mic_test_level = 0.0;
                self.worker.send(NetCommand::StopMicTest);
            }
        }
        if (!open || trigger_logout || self.settings_tab != 1) && self.mic_testing {
            // Releases the WASAPI test stream automatically when leaving Settings.
            self.mic_testing = false;
            self.mic_test_level = 0.0;
            self.worker.send(NetCommand::StopMicTest);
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
        let mut close_clicked = false;
        let mut open_dm = false;
        let mut rel_action: Option<RelationshipAction> = None;
        let is_self = profile.user_id == self.self_user_id;

        egui::Window::new(format!("Hồ sơ — {}", profile.username))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .title_bar(false)
            .frame(
                egui::Frame::NONE
                    .fill(BG_SIDEBAR)
                    .stroke(egui::Stroke::new(1.0, BG_RAIL))
                    .shadow(egui::Shadow {
                        offset: [0, 8],
                        blur: 20,
                        spread: 0,
                        color: Color32::from_black_alpha(120),
                    })
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(egui::Margin::ZERO),
            )
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .fixed_size(Vec2::new(340.0, 340.0))
            .show(ctx, |ui| {
                let (banner_rect, _) =
                    ui.allocate_exact_size(Vec2::new(340.0, 62.0), egui::Sense::hover());
                let (ar, ag, ab) = crate::models::avatar_color_rgb(&profile.user_id);
                ui.painter().rect_filled(
                    banner_rect,
                    CornerRadius {
                        nw: 8,
                        ne: 8,
                        sw: 0,
                        se: 0,
                    },
                    Color32::from_rgb(ar / 2 + 24, ag / 2 + 24, ab / 2 + 28),
                );
                let mut close_ui = ui.new_child(egui::UiBuilder::new().max_rect(
                    egui::Rect::from_min_size(
                        egui::pos2(banner_rect.right() - 34.0, banner_rect.top() + 8.0),
                        Vec2::splat(26.0),
                    ),
                ));
                if icon_button(
                    &mut close_ui,
                    DiscordIcon::Close,
                    Vec2::splat(26.0),
                    12.0,
                    TEXT_PRIMARY,
                    Color32::from_black_alpha(110),
                    Some(Color32::from_black_alpha(80)),
                    "Đóng",
                )
                .clicked()
                {
                    close_clicked = true;
                }

                egui::Frame::NONE
                    .fill(Color32::TRANSPARENT)
                    .inner_margin(egui::Margin::symmetric(16, 10))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            draw_avatar_circle(
                                ui,
                                &profile.user_id,
                                &profile.username,
                                56.0,
                                Some(profile.status),
                                BG_SIDEBAR,
                                egui::Sense::hover(),
                            );
                            ui.add_space(10.0);
                            ui.vertical(|ui| {
                                ui.label(
                                    RichText::new(&profile.username)
                                        .size(17.0)
                                        .strong()
                                        .color(TEXT_PRIMARY),
                                );
                                ui.label(
                                    RichText::new(profile.status.label())
                                        .size(12.0)
                                        .color(status_color(profile.status)),
                                );
                                if let Some(ref cs) = profile.custom_status {
                                    ui.label(RichText::new(cs).size(12.0).color(TEXT_BODY));
                                }
                            });
                        });

                        ui.add_space(10.0);
                        egui::Frame::NONE
                            .fill(BG_CALL_STAGE)
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(egui::Margin::same(12))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                if let Some(ref bio) = profile.bio {
                                    ui.label(
                                        RichText::new("GIỚI THIỆU")
                                            .size(10.5)
                                            .strong()
                                            .color(TEXT_MUTED),
                                    );
                                    ui.add_space(2.0);
                                    ui.label(RichText::new(bio).size(12.5).color(TEXT_BODY));
                                    ui.add_space(8.0);
                                }
                                if !profile.roles.is_empty() {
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
                                                .fill(BG_SIDEBAR)
                                                .stroke(egui::Stroke::new(1.0, BG_RAIL))
                                                .corner_radius(CornerRadius::same(4))
                                                .inner_margin(egui::Margin::symmetric(6, 2))
                                                .show(ui, |ui| {
                                                    ui.horizontal(|ui| {
                                                        let (dr, _) = ui.allocate_exact_size(
                                                            Vec2::splat(10.0),
                                                            egui::Sense::hover(),
                                                        );
                                                        ui.painter()
                                                            .circle_filled(dr.center(), 4.0, dot_col);
                                                        ui.label(
                                                            RichText::new(&r.name)
                                                                .size(11.5)
                                                                .color(TEXT_BODY),
                                                        );
                                                    });
                                                });
                                        }
                                    });
                                }
                                if profile.bio.is_none() && profile.roles.is_empty() {
                                    ui.label(
                                        RichText::new(format!("User ID: {}", profile.user_id))
                                            .size(12.0)
                                            .color(TEXT_MUTED),
                                    );
                                }
                            });

                        ui.add_space(10.0);
                        ui.horizontal_wrapped(|ui| {
                            if !is_self {
                                if profile.relationship != Some(RelationshipType::Blocked)
                                    && ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new("Nhắn tin").color(Color32::WHITE),
                                            )
                                            .fill(BLURPLE)
                                            .corner_radius(CornerRadius::same(4)),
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
                                                    RichText::new("Kết bạn").color(Color32::WHITE),
                                                )
                                                .fill(TEXT_SUCCESS)
                                                .corner_radius(CornerRadius::same(4)),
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
                                                    RichText::new("Chấp nhận").color(Color32::WHITE),
                                                )
                                                .fill(TEXT_SUCCESS)
                                                .corner_radius(CornerRadius::same(4)),
                                            )
                                            .clicked()
                                        {
                                            rel_action = Some(RelationshipAction::Accept);
                                        }
                                    }
                                    Some(
                                        RelationshipType::OutgoingRequest | RelationshipType::Friend,
                                    ) => {
                                        if ui
                                            .add(
                                                egui::Button::new("Xoá bạn")
                                                    .corner_radius(CornerRadius::same(4)),
                                            )
                                            .clicked()
                                        {
                                            rel_action = Some(RelationshipAction::RemoveOrDecline);
                                        }
                                    }
                                    Some(RelationshipType::Blocked) => {
                                        if ui
                                            .add(
                                                egui::Button::new("Bỏ chặn")
                                                    .corner_radius(CornerRadius::same(4)),
                                            )
                                            .clicked()
                                        {
                                            rel_action = Some(RelationshipAction::RemoveOrDecline);
                                        }
                                    }
                                }
                                if profile.relationship != Some(RelationshipType::Blocked)
                                    && ui
                                        .add(
                                            egui::Button::new(RichText::new("Chặn").color(TEXT_ERROR))
                                                .corner_radius(CornerRadius::same(4)),
                                        )
                                        .clicked()
                                {
                                    rel_action = Some(RelationshipAction::Block);
                                }
                            }
                            if ui
                                .add(
                                    egui::Button::new("Sao chép ID")
                                        .corner_radius(CornerRadius::same(4)),
                                )
                                .clicked()
                            {
                                ctx.copy_text(profile.user_id.clone());
                            }
                        });
                    });
            });

        if !open || close_clicked {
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
