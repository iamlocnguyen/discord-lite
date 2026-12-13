use std::collections::{HashMap, HashSet};

use eframe::egui::{self, Color32, CornerRadius, FontId, Pos2, Rect, RichText, Vec2};

use crate::markdown::{
    MarkdownClickAction, MarkdownRenderCtx, MdNode, parse_markdown, render_markdown,
};
use crate::models::{
    ChatMessage, EmojiKey, GuildSummary, MAX_MESSAGE_LEN, MemberInfo, NetCommand, PresenceStatus,
    RelationshipAction, RelationshipType, format_bytes, highest_role_color, parse_snowflake_u64,
    snowflake_local_parts,
};
use crate::win_shell::open_safe_url;

use super::theme::{
    BG_ACTIVE, BG_CALL_STAGE, BG_CHAT, BG_CHAT_HOVER, BG_DOCK, BG_DIVIDER, BG_HOVER, BG_RAIL,
    BG_SEARCH, BG_SIDEBAR, BG_SURFACE, BLURPLE, DiscordIcon, REACTION_ACTIVE_BG, TEXT_BODY,
    TEXT_ERROR, TEXT_LINK, TEXT_MUTED, TEXT_MUTED_DIM, TEXT_PRIMARY, TEXT_SUCCESS, TEXT_WARNING,
    draw_avatar_circle, draw_avatar_circle_speaking, icon_button, paint_icon, rgb_u32_to_color32,
};
use super::{
    ActiveView, ChatRowAction, DiscordLiteApp, FriendsTab, PendingSendBackup, QUICK_EMOJIS,
    RightDrawer,
};

enum ChatRow {
    DateDivider { label: String },
    UnreadDivider,
    Message { idx: usize, grouped: bool, short_hh_mm: String },
}

#[derive(Clone, Copy)]
struct BodyAnchor {
    message_id_hash: u64,
    body_rel_y: f32,
}

impl DiscordLiteApp {
    /// Renders the active right-hand drawer (`Pins`, `Search`, `Thread`, or `MentionsInbox`)
    /// as a top-level `egui::Panel::right` sibling to `CentralPanel` so widths never clip.
    pub(super) fn render_right_drawer(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        match self.right_drawer.clone() {
            RightDrawer::None => {}
            RightDrawer::Pins => self.render_pins_drawer(ui),
            RightDrawer::Search => self.render_search_drawer(ui),
            RightDrawer::Thread(tid) => self.render_thread_drawer(ctx, ui, &tid),
            RightDrawer::MentionsInbox => self.render_mentions_inbox_drawer(ui),
        }
    }

    /// Renders the central Discord Web pane: 48px header,
    /// DM Home ("Bạn bè") or grouped chat scroll + typing bar + unified composer.
    pub(super) fn render_central_chat(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(BG_CHAT).inner_margin(egui::Margin::ZERO))
            .show(ui, |ui| {
                // 1. 48px Chat / Friends Header
                self.render_chat_header(ui);

                // Dismissible error banner (with safe draft recovery / copy actions if a send failed)
                if let Some(ref err) = self.last_error.clone() {
                    let backup_preview = self
                        .failed_send_backup
                        .as_ref()
                        .map(|b| b.content.clone());
                    let mut do_restore = false;
                    let mut do_copy: Option<String> = None;
                    let mut do_dismiss = false;

                    egui::Frame::NONE
                        .fill(Color32::from_rgba_unmultiplied(242, 63, 66, 36))
                        .inner_margin(egui::Margin::symmetric(14, 6))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(err).size(12.5).color(TEXT_ERROR));
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui.small_button("✕").clicked() {
                                            do_dismiss = true;
                                        }
                                        if let Some(ref txt) = backup_preview {
                                            if ui
                                                .small_button("📋 Chép")
                                                .on_hover_text("Chép lại nội dung tin nhắn bị lỗi")
                                                .clicked()
                                            {
                                                do_copy = Some(txt.clone());
                                            }
                                            if ui
                                                .small_button("↩ Khôi phục vào ô nhập")
                                                .on_hover_text(
                                                    "Khôi phục nội dung gửi lỗi vào ô soạn thảo",
                                                )
                                                .clicked()
                                            {
                                                do_restore = true;
                                            }
                                        }
                                    },
                                );
                            });
                        });

                    if let Some(txt) = do_copy {
                        ctx.copy_text(txt);
                    }
                    if do_restore {
                        self.restore_failed_send_backup();
                    } else if do_dismiss {
                        self.last_error = None;
                        self.failed_send_backup = None;
                    }
                }

                // Incoming DM / group call banner (visible across tabs so user never misses a ring)
                self.render_incoming_dm_call_banner(ui);

                // 2. DM Home / Friends view
                if self.active_view == ActiveView::DirectMessages && self.dm_home_active {
                    self.render_friends_home(ui);
                    return;
                }

                // Active DM call stage / participant strip under the DM header
                self.render_active_dm_call_bar(ui);

                // 3. Main Chat Stream + Composer
                egui::Frame::NONE
                    .fill(BG_CHAT)
                    .inner_margin(egui::Margin::symmetric(12, 4))
                    .show(ui, |ui| {
                        let mut bottom_reserve = 82.0;
                        if !matches!(self.composer_mode, super::ComposerMode::Normal) {
                            bottom_reserve += 32.0;
                        }
                        if !self.staged_attachments.is_empty() {
                            bottom_reserve += 32.0;
                        }
                        if self.show_emoji_picker {
                            bottom_reserve += 52.0;
                        }
                        let scroll_height = (ui.available_height() - bottom_reserve).max(90.0);

                        self.render_messages_scroll(ctx, ui, scroll_height);
                        self.render_composer(ctx, ui);
                        self.render_typing_bar(ctx, ui);
                    });
            });
    }

    /// Resolves a user ID to a human-readable display name across friends, DM titles, and cached members.
    fn resolve_user_display_name(&self, uid: &str) -> String {
        if uid == self.self_user_id && !self.username.is_empty() {
            return self.username.clone();
        }
        if let Some(f) = self.friends.iter().find(|f| f.user_id == uid) {
            return f.username.clone();
        }
        for members in self.members_by_guild.values() {
            if let Some(m) = members.iter().find(|m| m.user_id == uid) {
                return m.username.clone();
            }
        }
        for list in self.voice_participants.values() {
            if let Some(p) = list.iter().find(|p| p.user_id == uid) {
                return p.username.clone();
            }
        }
        format!("Người dùng {}", &uid[..uid.len().min(6)])
    }

    /// Renders a dismissible Answer / Decline banner when another user is ringing a DM call.
    fn render_incoming_dm_call_banner(&mut self, ui: &mut egui::Ui) {
        let Some(call) = self.active_incoming_dm_call().cloned() else {
            return;
        };
        let dm_name = self
            .dms
            .iter()
            .find(|c| c.id == call.channel_id)
            .map(|c| c.name.clone())
            .unwrap_or_else(|| "Cuộc gọi DM".to_string());
        let caller_hint = call
            .participant_ids
            .iter()
            .find(|uid| *uid != &self.self_user_id)
            .map(|uid| self.resolve_user_display_name(uid))
            .unwrap_or_else(|| dm_name.clone());

        let mut answer_clicked = false;
        let mut decline_clicked = false;
        egui::Frame::NONE
            .fill(Color32::from_rgba_unmultiplied(35, 165, 89, 44))
            .stroke(egui::Stroke::new(1.0, TEXT_SUCCESS))
            .inner_margin(egui::Margin::symmetric(14, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("📞 Cuộc gọi đến từ {caller_hint}"))
                            .size(13.5)
                            .strong()
                            .color(TEXT_PRIMARY),
                    );
                    ui.label(
                        RichText::new(format!("({dm_name})"))
                            .size(12.0)
                            .color(TEXT_MUTED),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("✕ Từ chối").size(12.5).color(Color32::WHITE),
                                )
                                .fill(TEXT_ERROR)
                                .corner_radius(CornerRadius::same(6)),
                            )
                            .clicked()
                        {
                            decline_clicked = true;
                        }
                        ui.add_space(6.0);
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("📞 Nghe máy").size(12.5).color(Color32::WHITE),
                                )
                                .fill(TEXT_SUCCESS)
                                .corner_radius(CornerRadius::same(6)),
                            )
                            .clicked()
                        {
                            answer_clicked = true;
                        }
                    });
                });
            });

        if answer_clicked {
            self.active_view = ActiveView::DirectMessages;
            self.dm_home_active = false;
            self.select_channel(call.channel_id.clone(), dm_name.clone());
            self.join_voice_channel(None, call.channel_id, dm_name);
        } else if decline_clicked {
            self.decline_dm_call(call.channel_id, call.message_id);
        }
    }

    /// Renders the live participant stage and quick audio controls under an active DM chat header.
    fn render_active_dm_call_bar(&mut self, ui: &mut egui::Ui) {
        if self.active_view != ActiveView::DirectMessages || self.dm_home_active {
            return;
        }
        let Some(cid) = self.selected_channel_id.clone() else {
            return;
        };
        let in_this_call = self.voice_channel_id.as_deref() == Some(cid.as_str());
        let dm_call = self.dm_calls.get(&cid).cloned();
        if !in_this_call && dm_call.is_none() {
            return;
        }

        // Prefer live VOICE_STATE_UPDATE entries; fall back to CALL_CREATE/UPDATE IDs until synced.
        let mut participant_list: Vec<(String, String, bool)> = self
            .voice_participants
            .get(&cid)
            .map(|list| {
                list.iter()
                    .map(|p| (p.user_id.clone(), p.username.clone(), p.self_mute || p.self_deaf))
                    .collect()
            })
            .unwrap_or_default();
        if participant_list.is_empty()
            && let Some(ref call) = dm_call
        {
            for uid in &call.participant_ids {
                participant_list.push((uid.clone(), self.resolve_user_display_name(uid), false));
            }
        }
        if participant_list.is_empty() && in_this_call && !self.self_user_id.is_empty() {
            participant_list.push((
                self.self_user_id.clone(),
                self.username.clone(),
                self.voice_muted || self.voice_deafened,
            ));
        }

        let mut join_clicked = false;
        let mut mute_clicked = false;
        let mut deaf_clicked = false;
        let mut hangup_clicked = false;

        egui::Frame::NONE
            .fill(BG_CALL_STAGE)
            .stroke(egui::Stroke::new(1.0, BG_RAIL))
            .inner_margin(egui::Margin::symmetric(16, 12))
            .show(ui, |ui| {
                let stage_w = ui.available_width();
                ui.set_width(stage_w);
                ui.vertical_centered(|ui| {
                    ui.set_width(stage_w);
                    ui.horizontal(|ui| {
                        let status_color = if in_this_call { TEXT_SUCCESS } else { TEXT_PRIMARY };
                        let (sig_r, _) =
                            ui.allocate_exact_size(Vec2::splat(14.0), egui::Sense::hover());
                        paint_icon(ui.painter(), sig_r, DiscordIcon::Signal, status_color, 1.5);
                        let status_text = if in_this_call {
                            if self.voice_status.is_empty() {
                                "Cuộc gọi thoại DM".to_string()
                            } else {
                                self.voice_status.clone()
                            }
                        } else {
                            "Cuộc gọi DM đang diễn ra".to_string()
                        };
                        ui.label(
                            RichText::new(status_text)
                                .size(12.5)
                                .strong()
                                .color(status_color),
                        );
                    });

                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        let count = participant_list.len().max(1) as f32;
                        let side_pad = ((ui.available_width() - count * 84.0) * 0.5).max(0.0);
                        if side_pad > 0.0 {
                            ui.add_space(side_pad);
                        }
                        for (uid, uname, muted) in &participant_list {
                            let speaking = self.speaking_users.contains(uid);
                            ui.vertical(|ui| {
                                ui.set_width(78.0);
                                ui.vertical_centered(|ui| {
                                    draw_avatar_circle_speaking(
                                        ui,
                                        uid,
                                        uname,
                                        56.0,
                                        None,
                                        BG_CALL_STAGE,
                                        speaking,
                                        egui::Sense::hover(),
                                    );
                                    ui.add_space(4.0);
                                    ui.horizontal(|ui| {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(uname).size(12.0).color(TEXT_PRIMARY),
                                            )
                                            .truncate(),
                                        );
                                        if *muted {
                                            let (mr, _) = ui.allocate_exact_size(
                                                Vec2::splat(12.0),
                                                egui::Sense::hover(),
                                            );
                                            paint_icon(
                                                ui.painter(),
                                                mr,
                                                DiscordIcon::Mic { muted: true },
                                                TEXT_ERROR,
                                                1.3,
                                            );
                                        }
                                    });
                                });
                            });
                        }
                    });

                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if in_this_call {
                            let total_w = 38.0 * 3.0 + 16.0;
                            let pad = ((ui.available_width() - total_w) * 0.5).max(0.0);
                            if pad > 0.0 {
                                ui.add_space(pad);
                            }
                            let mic_bg = if self.voice_muted { TEXT_PRIMARY } else { BG_SURFACE };
                            let mic_fg = if self.voice_muted { BG_CALL_STAGE } else { TEXT_PRIMARY };
                            let (m_rect, m_resp) =
                                ui.allocate_exact_size(Vec2::splat(38.0), egui::Sense::click());
                            ui.painter().circle_filled(
                                m_rect.center(),
                                19.0,
                                if m_resp.hovered() && !self.voice_muted { BG_ACTIVE } else { mic_bg },
                            );
                            paint_icon(
                                ui.painter(),
                                Rect::from_center_size(m_rect.center(), Vec2::splat(18.0)),
                                DiscordIcon::Mic { muted: self.voice_muted },
                                mic_fg,
                                1.6,
                            );
                            if m_resp
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .on_hover_text(if self.voice_muted { "Bật micro" } else { "Tắt micro" })
                                .clicked()
                            {
                                mute_clicked = true;
                            }

                            ui.add_space(8.0);
                            let deaf_bg = if self.voice_deafened { TEXT_PRIMARY } else { BG_SURFACE };
                            let deaf_fg = if self.voice_deafened { BG_CALL_STAGE } else { TEXT_PRIMARY };
                            let (d_rect, d_resp) =
                                ui.allocate_exact_size(Vec2::splat(38.0), egui::Sense::click());
                            ui.painter().circle_filled(
                                d_rect.center(),
                                19.0,
                                if d_resp.hovered() && !self.voice_deafened { BG_ACTIVE } else { deaf_bg },
                            );
                            paint_icon(
                                ui.painter(),
                                Rect::from_center_size(d_rect.center(), Vec2::splat(18.0)),
                                DiscordIcon::Headphones { deafened: self.voice_deafened },
                                deaf_fg,
                                1.6,
                            );
                            if d_resp
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .on_hover_text(if self.voice_deafened { "Bật loa" } else { "Tắt loa" })
                                .clicked()
                            {
                                deaf_clicked = true;
                            }

                            ui.add_space(8.0);
                            let (h_rect, h_resp) =
                                ui.allocate_exact_size(Vec2::splat(38.0), egui::Sense::click());
                            ui.painter().circle_filled(
                                h_rect.center(),
                                19.0,
                                if h_resp.hovered() { Color32::from_rgb(218, 55, 60) } else { TEXT_ERROR },
                            );
                            paint_icon(
                                ui.painter(),
                                Rect::from_center_size(h_rect.center(), Vec2::splat(18.0)),
                                DiscordIcon::PhoneOff,
                                Color32::WHITE,
                                1.7,
                            );
                            if h_resp
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .on_hover_text("Ngắt cuộc gọi")
                                .clicked()
                            {
                                hangup_clicked = true;
                            }
                        } else {
                            let pad = ((ui.available_width() - 126.0) * 0.5).max(0.0);
                            if pad > 0.0 {
                                ui.add_space(pad);
                            }
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("Tham gia gọi").size(12.5).strong().color(Color32::WHITE),
                                    )
                                    .fill(TEXT_SUCCESS)
                                    .corner_radius(CornerRadius::same(16))
                                    .min_size(Vec2::new(126.0, 34.0)),
                                )
                                .clicked()
                            {
                                join_clicked = true;
                            }
                        }
                    });
                });
            });

        if hangup_clicked {
            self.worker.send(NetCommand::LeaveVoice);
        } else if mute_clicked {
            self.voice_muted = !self.voice_muted;
            self.worker.send(NetCommand::SetMute(self.voice_muted));
        } else if deaf_clicked {
            self.voice_deafened = !self.voice_deafened;
            self.worker.send(NetCommand::SetDeafen(self.voice_deafened));
        } else if join_clicked {
            let cname = self.selected_channel_name.clone();
            self.join_voice_channel(None, cid, cname);
        }
    }

    fn render_chat_header(&mut self, ui: &mut egui::Ui) {
        let is_dm_home =
            self.active_view == ActiveView::DirectMessages && self.dm_home_active;

        let (rect, _) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), 48.0), egui::Sense::hover());
        ui.painter().line_segment(
            [
                Pos2::new(rect.left(), rect.bottom() - 0.5),
                Pos2::new(rect.right(), rect.bottom() - 0.5),
            ],
            egui::Stroke::new(1.0, BG_RAIL),
        );

        let mut hdr = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(rect.shrink2(Vec2::new(14.0, 8.0)))
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );

        if is_dm_home {
            let (ic_r, _) = hdr.allocate_exact_size(Vec2::splat(20.0), egui::Sense::hover());
            paint_icon(hdr.painter(), ic_r, DiscordIcon::People, TEXT_MUTED, 1.6);
            hdr.add_space(4.0);
            hdr.label(
                RichText::new("Bạn bè")
                    .size(15.5)
                    .strong()
                    .color(TEXT_PRIMARY),
            );
            hdr.add_space(12.0);
            for (tab, lbl) in [
                (FriendsTab::Online, "Trực tuyến"),
                (FriendsTab::All, "Tất cả"),
                (FriendsTab::Pending, "Đang chờ"),
                (FriendsTab::Blocked, "Đã chặn"),
            ] {
                let active = self.friends_tab == tab;
                if hdr
                    .add(
                        egui::Button::new(
                            RichText::new(lbl)
                                .size(12.5)
                                .color(if active { Color32::WHITE } else { TEXT_MUTED }),
                        )
                        .fill(if active { BG_ACTIVE } else { Color32::TRANSPARENT })
                        .corner_radius(CornerRadius::same(4)),
                    )
                    .clicked()
                {
                    self.friends_tab = tab;
                }
            }
            return;
        }

        // Channel / DM title with crisp vector prefix (# or @)
        if let Some(clean) = self.selected_channel_name.strip_prefix("# ") {
            let (ic_r, _) = hdr.allocate_exact_size(Vec2::splat(18.0), egui::Sense::hover());
            paint_icon(hdr.painter(), ic_r, DiscordIcon::ChannelHash, TEXT_MUTED, 1.6);
            hdr.add_space(4.0);
            hdr.label(RichText::new(clean).size(15.5).strong().color(TEXT_PRIMARY));
        } else if let Some(clean) = self.selected_channel_name.strip_prefix("@ ") {
            let (ic_r, _) = hdr.allocate_exact_size(Vec2::splat(18.0), egui::Sense::hover());
            paint_icon(hdr.painter(), ic_r, DiscordIcon::At, TEXT_MUTED, 1.5);
            hdr.add_space(4.0);
            hdr.label(RichText::new(clean).size(15.5).strong().color(TEXT_PRIMARY));
        } else {
            let title = if self.selected_channel_name.is_empty() {
                "Chọn một kênh hoặc DM ở bên trái"
            } else {
                self.selected_channel_name.as_str()
            };
            hdr.label(RichText::new(title).size(15.5).strong().color(TEXT_PRIMARY));
        }

        // Render right-side header controls FIRST so topic fills strictly the remaining middle width!
        let mut clicked_pins = false;
        let mut clicked_inbox = false;
        let mut clicked_threads = false;
        let mut clicked_reload = false;
        let mut clicked_members = false;
        let mut clicked_call = false;
        let mut submitted_search = false;
        let selected_cid = self.selected_channel_id.clone();

        let first_child_thread: Option<String> = selected_cid.as_ref().and_then(|cid| {
            self.guilds.iter().find_map(|g| {
                g.channels
                    .iter()
                    .find(|c| c.is_thread && !c.archived && c.parent_id.as_deref() == Some(cid))
                    .map(|c| c.id.clone())
            })
        });

        hdr.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            if selected_cid.is_some() {
                egui::Frame::NONE
                    .fill(BG_SEARCH)
                    .corner_radius(CornerRadius::same(4))
                    .inner_margin(egui::Margin::symmetric(8, 3))
                    .show(ui, |ui| {
                        ui.set_width(148.0);
                        ui.horizontal(|ui| {
                            let search_edit = ui.add(
                                egui::TextEdit::singleline(&mut self.search_query)
                                    .frame(egui::Frame::NONE)
                                    .hint_text(RichText::new("Tìm kiếm").color(TEXT_MUTED_DIM))
                                    .desired_width(116.0),
                            );
                            if search_edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                                submitted_search = true;
                            }
                            let (sr, _) =
                                ui.allocate_exact_size(Vec2::splat(14.0), egui::Sense::hover());
                            paint_icon(ui.painter(), sr, DiscordIcon::Search, TEXT_MUTED, 1.4);
                        });
                    });

                if icon_button(
                    ui,
                    DiscordIcon::Refresh,
                    Vec2::splat(30.0),
                    15.0,
                    TEXT_MUTED,
                    BG_HOVER,
                    None,
                    "Tải lại tin nhắn",
                )
                .clicked()
                {
                    clicked_reload = true;
                }

                let inbox_active = self.right_drawer == RightDrawer::MentionsInbox;
                if icon_button(
                    ui,
                    DiscordIcon::Inbox,
                    Vec2::splat(30.0),
                    16.0,
                    if inbox_active { TEXT_PRIMARY } else { TEXT_MUTED },
                    BG_HOVER,
                    inbox_active.then_some(BG_ACTIVE),
                    "Hộp thư @Mentions",
                )
                .clicked()
                {
                    clicked_inbox = true;
                }

                if matches!(self.active_view, ActiveView::Guild(_))
                    && icon_button(
                        ui,
                        DiscordIcon::Members,
                        Vec2::splat(30.0),
                        17.0,
                        if self.show_members_panel {
                            TEXT_PRIMARY
                        } else {
                            TEXT_MUTED
                        },
                        BG_HOVER,
                        self.show_members_panel.then_some(BG_ACTIVE),
                        "Ẩn/Hiện danh sách thành viên",
                    )
                    .clicked()
                {
                    clicked_members = true;
                }

                if first_child_thread.is_some() {
                    let th_active = matches!(self.right_drawer, RightDrawer::Thread(_));
                    if icon_button(
                        ui,
                        DiscordIcon::Thread,
                        Vec2::splat(30.0),
                        16.0,
                        if th_active { TEXT_PRIMARY } else { TEXT_MUTED },
                        BG_HOVER,
                        th_active.then_some(BG_ACTIVE),
                        "Mở Thread đang hoạt động",
                    )
                    .clicked()
                    {
                        clicked_threads = true;
                    }
                }

                let pins_active = self.right_drawer == RightDrawer::Pins;
                if icon_button(
                    ui,
                    DiscordIcon::Pin,
                    Vec2::splat(30.0),
                    16.0,
                    if pins_active { TEXT_PRIMARY } else { TEXT_MUTED },
                    BG_HOVER,
                    pins_active.then_some(BG_ACTIVE),
                    "Tin nhắn đã ghim",
                )
                .clicked()
                {
                    clicked_pins = true;
                }

                if self.active_view == ActiveView::DirectMessages {
                    let in_dm_call = self.selected_channel_id.is_some()
                        && self.voice_channel_id == self.selected_channel_id;
                    if icon_button(
                        ui,
                        if in_dm_call { DiscordIcon::PhoneOff } else { DiscordIcon::Phone },
                        Vec2::splat(30.0),
                        16.0,
                        if in_dm_call { TEXT_ERROR } else { TEXT_MUTED },
                        BG_HOVER,
                        in_dm_call.then_some(Color32::from_rgba_unmultiplied(242, 63, 66, 36)),
                        if in_dm_call { "Ngắt cuộc gọi DM" } else { "Bắt đầu gọi thoại DM" },
                    )
                    .clicked()
                    {
                        clicked_call = true;
                    }
                }
            }

            // Fill remaining space on the left (in right-to-left layout) with truncated clickable Topic
            if let Some(topic) = self.current_channel_topic() {
                let rem_w = ui.available_width();
                if rem_w > 60.0 {
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.set_max_width(rem_w);
                        ui.add_space(8.0);
                        ui.label(RichText::new("|").color(BG_DIVIDER));
                        ui.add_space(6.0);
                        let resp = ui
                            .add(
                                egui::Label::new(
                                    RichText::new(&topic).size(12.5).color(TEXT_MUTED),
                                )
                                .truncate()
                                .selectable(false)
                                .sense(egui::Sense::click()),
                            )
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .on_hover_text("Bấm để xem toàn bộ chủ đề kênh");
                        if resp.clicked() {
                            self.topic_modal_open = true;
                        }
                    });
                }
            }
        });

        if submitted_search {
            self.trigger_channel_search();
        }
        if clicked_inbox {
            self.right_drawer = if self.right_drawer == RightDrawer::MentionsInbox {
                RightDrawer::None
            } else {
                RightDrawer::MentionsInbox
            };
        }
        if clicked_threads
            && let Some(tid) = first_child_thread
        {
            if self.right_drawer == RightDrawer::Thread(tid.clone()) {
                self.right_drawer = RightDrawer::None;
            } else {
                self.open_thread_drawer(tid);
            }
        }
        if let Some(cid) = selected_cid {
            if clicked_reload {
                let op_id = self.alloc_op_id();
                self.active_fetch_op = Some(op_id);
                self.worker.send(NetCommand::LoadMessages {
                    op_id,
                    channel_id: cid.clone(),
                });
            }
            if clicked_members {
                self.show_members_panel = !self.show_members_panel;
            }
            if clicked_pins {
                if self.right_drawer == RightDrawer::Pins {
                    self.right_drawer = RightDrawer::None;
                } else {
                    self.right_drawer = RightDrawer::Pins;
                    let op_id = self.alloc_op_id();
                    self.active_pins_op = Some(op_id);
                    self.worker.send(NetCommand::LoadPinnedMessages {
                        op_id,
                        channel_id: cid.clone(),
                    });
                }
            }
            if clicked_call {
                if self.voice_channel_id.as_deref() == Some(cid.as_str()) {
                    self.worker.send(NetCommand::LeaveVoice);
                } else {
                    let cname = self.selected_channel_name.clone();
                    self.join_voice_channel(None, cid, cname);
                }
            }
        }
    }

    fn render_friends_home(&mut self, ui: &mut egui::Ui) {
        let mut open_dm_uid: Option<String> = None;
        let mut rel_cmd: Option<(Option<String>, RelationshipAction)> = None;
        let mut open_profile: Option<(String, String)> = None;

        egui::Frame::NONE
            .fill(BG_CHAT)
            .inner_margin(egui::Margin::same(16))
            .show(ui, |ui| {
                // Add Friend + Create Group DM quick bar
                egui::Frame::NONE
                    .fill(BG_SIDEBAR)
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(egui::Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("Thêm bạn:")
                                    .size(12.5)
                                    .strong()
                                    .color(TEXT_PRIMARY),
                            );
                            let add_edit = ui.add(
                                egui::TextEdit::singleline(&mut self.add_friend_input)
                                    .hint_text("Nhập tên người dùng Discord...")
                                    .desired_width(220.0),
                            );
                            let enter_add =
                                add_edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("Gửi lời mời").size(12.0).color(Color32::WHITE),
                                    )
                                    .fill(BLURPLE),
                                )
                                .clicked()
                                || enter_add
                            {
                                rel_cmd = Some((
                                    None,
                                    RelationshipAction::SendRequest {
                                        username: self.add_friend_input.clone(),
                                    },
                                ));
                                self.add_friend_input.clear();
                            }
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new("+ Tạo Nhóm DM")
                                                .size(12.0)
                                                .color(Color32::WHITE),
                                        )
                                        .fill(TEXT_SUCCESS),
                                    )
                                    .clicked()
                                {
                                    self.group_dm_modal_open = true;
                                    self.group_dm_name.clear();
                                    self.group_dm_selected.clear();
                                }
                            });
                        });
                    });

                ui.add_space(10.0);
                ui.add(
                    egui::TextEdit::singleline(&mut self.friends_filter)
                        .hint_text("Tìm kiếm trong danh sách bạn bè...")
                        .desired_width(ui.available_width().min(480.0)),
                );
                ui.add_space(10.0);

                let q = self.friends_filter.trim().to_lowercase();
                let list: Vec<_> = self
                    .friends
                    .iter()
                    .filter(|f| {
                        let tab_match = match self.friends_tab {
                            FriendsTab::Online => {
                                f.relationship == RelationshipType::Friend
                                    && matches!(
                                        f.status,
                                        PresenceStatus::Online
                                            | PresenceStatus::Idle
                                            | PresenceStatus::Dnd
                                    )
                            }
                            FriendsTab::All => f.relationship == RelationshipType::Friend,
                            FriendsTab::Pending => matches!(
                                f.relationship,
                                RelationshipType::IncomingRequest
                                    | RelationshipType::OutgoingRequest
                            ),
                            FriendsTab::Blocked => f.relationship == RelationshipType::Blocked,
                        };
                        let q_match = q.is_empty() || f.username.to_lowercase().contains(&q);
                        tab_match && q_match
                    })
                    .cloned()
                    .collect();

                ui.label(
                    RichText::new(format!("DANH SÁCH — {}", list.len()))
                        .size(11.5)
                        .strong()
                        .color(TEXT_MUTED),
                );
                ui.add_space(6.0);

                egui::ScrollArea::vertical().id_salt("friends_home_scroll").show(ui, |ui| {
                    if list.is_empty() {
                        ui.add_space(20.0);
                        ui.label(
                            RichText::new("Không có ai trong mục này.")
                                .size(13.0)
                                .color(TEXT_MUTED),
                        );
                        return;
                    }

                    for f in &list {
                        let sub = match f.relationship {
                            RelationshipType::IncomingRequest => "Lời mời kết bạn đến".to_string(),
                            RelationshipType::OutgoingRequest => "Lời mời kết bạn đã gửi".to_string(),
                            RelationshipType::Blocked => "Đã chặn".to_string(),
                            RelationshipType::Friend => f
                                .custom_status
                                .clone()
                                .unwrap_or_else(|| f.status.label().to_string()),
                        };

                        egui::Frame::NONE
                            .fill(BG_SIDEBAR)
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(egui::Margin::symmetric(12, 8))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    if draw_avatar_circle(
                                        ui,
                                        &f.user_id,
                                        &f.username,
                                        36.0,
                                        Some(f.status),
                                        BG_SIDEBAR,
                                        egui::Sense::click(),
                                    )
                                    .clicked()
                                    {
                                        open_profile =
                                            Some((f.user_id.clone(), f.username.clone()));
                                    }
                                    ui.add_space(8.0);
                                    ui.vertical(|ui| {
                                        if ui
                                            .add(
                                                egui::Button::new(
                                                    RichText::new(&f.username)
                                                        .size(14.0)
                                                        .strong()
                                                        .color(TEXT_PRIMARY),
                                                )
                                                .frame(false),
                                            )
                                            .clicked()
                                        {
                                            open_profile =
                                                Some((f.user_id.clone(), f.username.clone()));
                                        }
                                        ui.label(RichText::new(sub).size(11.5).color(TEXT_MUTED));
                                    });
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            match f.relationship {
                                                RelationshipType::IncomingRequest => {
                                                    if ui
                                                        .add(
                                                            egui::Button::new("✕ Từ chối")
                                                                .fill(BG_SURFACE),
                                                        )
                                                        .clicked()
                                                    {
                                                        rel_cmd = Some((
                                                            Some(f.user_id.clone()),
                                                            RelationshipAction::RemoveOrDecline,
                                                        ));
                                                    }
                                                    if ui
                                                        .add(
                                                            egui::Button::new(
                                                                RichText::new("✓ Chấp nhận")
                                                                    .color(Color32::WHITE),
                                                            )
                                                            .fill(TEXT_SUCCESS),
                                                        )
                                                        .clicked()
                                                    {
                                                        rel_cmd = Some((
                                                            Some(f.user_id.clone()),
                                                            RelationshipAction::Accept,
                                                        ));
                                                    }
                                                }
                                                RelationshipType::OutgoingRequest => {
                                                    if ui
                                                        .add(
                                                            egui::Button::new("✕ Huỷ lời mời")
                                                                .fill(BG_SURFACE),
                                                        )
                                                        .clicked()
                                                    {
                                                        rel_cmd = Some((
                                                            Some(f.user_id.clone()),
                                                            RelationshipAction::RemoveOrDecline,
                                                        ));
                                                    }
                                                }
                                                RelationshipType::Blocked => {
                                                    if ui
                                                        .add(
                                                            egui::Button::new("🔓 Bỏ chặn")
                                                                .fill(BG_SURFACE),
                                                        )
                                                        .clicked()
                                                    {
                                                        rel_cmd = Some((
                                                            Some(f.user_id.clone()),
                                                            RelationshipAction::RemoveOrDecline,
                                                        ));
                                                    }
                                                }
                                                RelationshipType::Friend => {
                                                    if ui
                                                        .add(
                                                            egui::Button::new(
                                                                RichText::new("🚫")
                                                                    .color(TEXT_ERROR),
                                                            )
                                                            .fill(BG_SURFACE),
                                                        )
                                                        .on_hover_text("Chặn người dùng")
                                                        .clicked()
                                                    {
                                                        rel_cmd = Some((
                                                            Some(f.user_id.clone()),
                                                            RelationshipAction::Block,
                                                        ));
                                                    }
                                                    if ui
                                                        .add(
                                                            egui::Button::new("✕ Xoá")
                                                                .fill(BG_SURFACE),
                                                        )
                                                        .on_hover_text("Xoá bạn")
                                                        .clicked()
                                                    {
                                                        rel_cmd = Some((
                                                            Some(f.user_id.clone()),
                                                            RelationshipAction::RemoveOrDecline,
                                                        ));
                                                    }
                                                    if ui
                                                        .add(
                                                            egui::Button::new("💬 Nhắn tin")
                                                                .fill(BG_SURFACE),
                                                        )
                                                        .clicked()
                                                    {
                                                        open_dm_uid = Some(f.user_id.clone());
                                                    }
                                                }
                                            }
                                        },
                                    );
                                });
                            });
                        ui.add_space(6.0);
                    }
                });
            });

        if let Some((uid, name)) = open_profile {
            self.open_user_profile(uid, name);
        }
        if let Some((user_id, action)) = rel_cmd {
            self.worker
                .send(NetCommand::UpdateRelationship { user_id, action });
        }
        if let Some(uid) = open_dm_uid {
            self.worker.send(NetCommand::OpenDmWithUser { user_id: uid });
        }
    }

    fn render_pins_drawer(&mut self, ui: &mut egui::Ui) {
        let Some(cid) = self.selected_channel_id.clone() else {
            return;
        };
        let mut jump_to: Option<String> = None;
        let mut unpin_id: Option<String> = None;

        egui::Panel::right("pins_drawer")
            .exact_size(290.0)
            .resizable(false)
            .frame(
                egui::Frame::NONE
                    .fill(BG_SIDEBAR)
                    .stroke(egui::Stroke::new(1.0, BG_RAIL))
                    .inner_margin(egui::Margin::same(12)),
            )
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let (pr, _) = ui.allocate_exact_size(Vec2::splat(16.0), egui::Sense::hover());
                    paint_icon(ui.painter(), pr, DiscordIcon::Pin, TEXT_PRIMARY, 1.5);
                    ui.label(
                        RichText::new("Tin nhắn đã ghim")
                            .size(14.5)
                            .strong()
                            .color(TEXT_PRIMARY),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("✕").clicked() {
                            self.right_drawer = RightDrawer::None;
                        }
                    });
                });
                ui.separator();

                let pinned = self.pins_by_channel.get(&cid).cloned().unwrap_or_default();
                if pinned.is_empty() {
                    ui.add_space(16.0);
                    ui.label(
                        RichText::new("Chưa có tin nhắn nào được ghim trong kênh này.")
                            .size(12.5)
                            .color(TEXT_MUTED),
                    );
                    return;
                }

                egui::ScrollArea::vertical().id_salt(("pins_scroll", &cid)).show(ui, |ui| {
                    for pm in &pinned {
                        egui::Frame::NONE
                            .fill(BG_CHAT)
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(egui::Margin::same(10))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(&pm.author_name)
                                            .strong()
                                            .color(TEXT_PRIMARY),
                                    );
                                    ui.label(
                                        RichText::new(&pm.timestamp).size(11.0).color(TEXT_MUTED),
                                    );
                                });
                                ui.add_space(4.0);
                                let preview: String = pm.content.chars().take(180).collect();
                                ui.label(RichText::new(preview).size(12.5).color(TEXT_BODY));
                                ui.add_space(6.0);
                                ui.horizontal(|ui| {
                                    if ui.small_button("Nhảy tới").clicked() {
                                        jump_to = Some(pm.id.clone());
                                    }
                                    if ui.small_button("Bỏ ghim").clicked() {
                                        unpin_id = Some(pm.id.clone());
                                    }
                                });
                            });
                        ui.add_space(8.0);
                    }
                });
            });

        if let Some(mid) = jump_to {
            self.jump_to_message(&cid, &mid);
        }
        if let Some(mid) = unpin_id {
            self.worker.send(NetCommand::PinMessage {
                channel_id: cid,
                message_id: mid,
                pin: false,
            });
        }
    }

    fn render_search_drawer(&mut self, ui: &mut egui::Ui) {
        let Some(cid) = self.selected_channel_id.clone() else {
            return;
        };
        let mut jump_to: Option<String> = None;

        egui::Panel::right("search_drawer")
            .exact_size(290.0)
            .resizable(false)
            .frame(
                egui::Frame::NONE
                    .fill(BG_SIDEBAR)
                    .stroke(egui::Stroke::new(1.0, BG_RAIL))
                    .inner_margin(egui::Margin::same(12)),
            )
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let (sr, _) = ui.allocate_exact_size(Vec2::splat(15.0), egui::Sense::hover());
                    paint_icon(ui.painter(), sr, DiscordIcon::Search, TEXT_PRIMARY, 1.5);
                    let hdr_txt = if self.search_active_query.is_empty() {
                        format!("Kết quả ({})", self.search_total)
                    } else {
                        format!(" \"{}\" ({})", self.search_active_query, self.search_total)
                    };
                    ui.label(
                        RichText::new(hdr_txt)
                            .size(14.5)
                            .strong()
                            .color(TEXT_PRIMARY),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("✕").clicked() {
                            self.right_drawer = RightDrawer::None;
                        }
                    });
                });
                ui.separator();

                if self.search_loading {
                    ui.add_space(14.0);
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(RichText::new("Đang tìm kiếm...").color(TEXT_MUTED));
                    });
                    return;
                }

                if self.search_results.is_empty() {
                    ui.add_space(16.0);
                    ui.label(
                        RichText::new("Không tìm thấy tin nhắn nào khớp từ khoá.")
                            .size(12.5)
                            .color(TEXT_MUTED),
                    );
                    return;
                }

                egui::ScrollArea::vertical().id_salt("search_results_scroll").show(ui, |ui| {
                    for hit in &self.search_results {
                        egui::Frame::NONE
                            .fill(BG_CHAT)
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(egui::Margin::same(10))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(&hit.author_name)
                                            .strong()
                                            .color(TEXT_PRIMARY),
                                    );
                                    ui.label(
                                        RichText::new(&hit.timestamp).size(11.0).color(TEXT_MUTED),
                                    );
                                });
                                ui.add_space(4.0);
                                let preview: String = hit.content.chars().take(180).collect();
                                ui.label(RichText::new(preview).size(12.5).color(TEXT_BODY));
                                ui.add_space(6.0);
                                if ui.small_button("Nhảy tới tin nhắn").clicked() {
                                    jump_to = Some(hit.id.clone());
                                }
                            });
                        ui.add_space(8.0);
                    }
                });
            });

        if let Some(mid) = jump_to {
            self.jump_to_message(&cid, &mid);
        }
    }

    /// Renders the docked right-hand Thread drawer with its message history and inline reply box.
    fn render_thread_drawer(&mut self, ctx: &egui::Context, ui: &mut egui::Ui, thread_id: &str) {
        let thread_name = self
            .guilds
            .iter()
            .flat_map(|g| g.channels.iter())
            .find(|c| c.id == thread_id)
            .map(|c| c.name.clone())
            .unwrap_or_else(|| "Chủ đề (Thread)".to_string());
        let active_gid = self.guild_id_of_channel(thread_id);
        let mut send_thread_msg = false;

        egui::Panel::right("thread_drawer")
            .exact_size(320.0)
            .resizable(false)
            .frame(
                egui::Frame::NONE
                    .fill(BG_SIDEBAR)
                    .stroke(egui::Stroke::new(1.0, BG_RAIL))
                    .inner_margin(egui::Margin::same(12)),
            )
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.set_max_width(ui.available_width());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("✕").clicked() {
                            self.right_drawer = RightDrawer::None;
                        }
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            let (tr, _) =
                                ui.allocate_exact_size(Vec2::splat(16.0), egui::Sense::hover());
                            paint_icon(ui.painter(), tr, DiscordIcon::Thread, TEXT_PRIMARY, 1.5);
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&thread_name)
                                        .size(14.5)
                                        .strong()
                                        .color(TEXT_PRIMARY),
                                )
                                .truncate(),
                            );
                        });
                    });
                });
                ui.separator();

                let scroll_h = (ui.available_height() - 56.0).max(80.0);
                let mut actions = Vec::new();
                let mut jump_dummy = None;
                let mut link_err = None;

                egui::ScrollArea::vertical()
                    .id_salt(("thread_scroll", thread_id))
                    .max_height(scroll_h)
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        let Some(win) = self.channel_windows.get(thread_id) else {
                            ui.add_space(16.0);
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(
                                    RichText::new("Đang tải tin nhắn Thread...").color(TEXT_MUTED),
                                );
                            });
                            return;
                        };
                        if win.messages.is_empty() {
                            ui.add_space(16.0);
                            ui.label(
                                RichText::new("Chưa có phản hồi nào trong Thread này.")
                                    .size(12.5)
                                    .color(TEXT_MUTED),
                            );
                            return;
                        }
                        for m in &win.messages {
                            let is_mine =
                                !self.self_user_id.is_empty() && m.author_id == self.self_user_id;
                            let parsed = win.parsed_md.get(&m.id).map(Vec::as_slice);
                            ui.push_id(("th_msg", &m.id), |ui| {
                                render_message_row(
                                    ui,
                                    m,
                                    parsed,
                                    false,
                                    &m.timestamp,
                                    is_mine,
                                    false,
                                    self.has_bold_font,
                                    active_gid.as_deref(),
                                    None,
                                    &mut self.revealed_spoilers,
                                    &self.guilds,
                                    &self.members_by_guild,
                                    &mut actions,
                                    &mut jump_dummy,
                                    &mut link_err,
                                );
                            });
                        }
                    });

                if let Some(err) = link_err {
                    self.last_error = Some(err);
                }
                self.apply_message_row_actions(ctx, thread_id, actions);

                ui.add_space(6.0);
                let char_count = self.thread_draft.chars().count();
                let over_limit = char_count > MAX_MESSAGE_LEN;
                let can = !self.thread_draft.trim().is_empty() && !over_limit;
                let thread_edit_id = ui.make_persistent_id(("thread_composer_edit", thread_id));
                let thread_focused = ctx.memory(|m| m.has_focus(thread_edit_id));
                let enter_hit = super::composer::update_ime_and_consume_enter(
                    ctx,
                    &mut self.thread_ime_composing,
                    thread_focused,
                );

                ui.horizontal(|ui| {
                    let edit_width = (ui.available_width() - 60.0).max(80.0);
                    egui::ScrollArea::vertical()
                        .id_salt(("thread_composer_scroll", thread_id))
                        .max_height(88.0)
                        .show(ui, |ui| {
                            ui.add(
                                egui::TextEdit::multiline(&mut self.thread_draft)
                                    .id(thread_edit_id)
                                    .desired_rows(2)
                                    .return_key(Some(egui::KeyboardShortcut::new(
                                        egui::Modifiers::SHIFT,
                                        egui::Key::Enter,
                                    )))
                                    .hint_text(format!(
                                        "Nhắn vào #{thread_name}... (Enter gửi, Shift+Enter xuống dòng)"
                                    ))
                                    .desired_width(edit_width),
                            );
                        });
                    if ui
                        .add_enabled(
                            can,
                            egui::Button::new(RichText::new("Gửi").color(Color32::WHITE))
                                .fill(if can { BLURPLE } else { BG_SURFACE }),
                        )
                        .clicked()
                        || (enter_hit && can)
                    {
                        send_thread_msg = true;
                    }
                });
                if char_count > 1500 || over_limit {
                    let counter_color = if over_limit { TEXT_ERROR } else { TEXT_MUTED };
                    ui.label(
                        RichText::new(format!("{char_count}/{MAX_MESSAGE_LEN}"))
                            .size(11.0)
                            .color(counter_color),
                    );
                }
            });

        if send_thread_msg {
            let content = self.thread_draft.trim().to_string();
            if !content.is_empty() && content.chars().count() <= MAX_MESSAGE_LEN {
                let raw_draft = std::mem::take(&mut self.thread_draft);
                let op_id = self.alloc_op_id();
                self.pending_sends.insert(
                    op_id,
                    PendingSendBackup {
                        op_id,
                        channel_id: thread_id.to_string(),
                        content: raw_draft,
                        mode: super::ComposerMode::Normal,
                        attachment_paths: Vec::new(),
                        draft_revision: 0,
                        is_thread: true,
                    },
                );
                self.worker.send(NetCommand::SendMessage {
                    op_id,
                    channel_id: thread_id.to_string(),
                    content,
                    reply_to_message_id: None,
                    attachment_paths: Vec::new(),
                });
                ctx.memory_mut(|m| {
                    m.request_focus(ui.make_persistent_id(("thread_composer_edit", thread_id)))
                });
            }
        }
    }

    /// Renders the `@Mentions` Inbox drawer aggregating cached mentions and unread mention channels.
    fn render_mentions_inbox_drawer(&mut self, ui: &mut egui::Ui) {
        struct InboxHit {
            guild_id: Option<String>,
            guild_name: String,
            channel_id: String,
            channel_name: String,
            author_name: String,
            timestamp: String,
            preview: String,
            message_id: Option<String>,
        }

        let mut hits: Vec<InboxHit> = Vec::new();
        for (cid, win) in &self.channel_windows {
            for m in win.messages.iter().rev() {
                if m.mentions_me {
                    let (gid, gname, cname) = self.describe_channel(cid);
                    hits.push(InboxHit {
                        guild_id: gid,
                        guild_name: gname,
                        channel_id: cid.clone(),
                        channel_name: cname,
                        author_name: m.author_name.clone(),
                        timestamp: m.timestamp.clone(),
                        preview: m.content.chars().take(140).collect(),
                        message_id: Some(m.id.clone()),
                    });
                    if hits.len() >= 25 {
                        break;
                    }
                }
            }
        }
        // Also surface unread mention counters from channels not yet opened in RAM.
        for (cid, rs) in &self.read_states {
            if rs.mention_count > 0
                && !self.is_channel_muted(cid)
                && !hits.iter().any(|h| &h.channel_id == cid)
            {
                let (gid, gname, cname) = self.describe_channel(cid);
                hits.push(InboxHit {
                    guild_id: gid,
                    guild_name: gname,
                    channel_id: cid.clone(),
                    channel_name: cname,
                    author_name: "Thông báo chưa đọc".to_string(),
                    timestamp: format!("{} @mention", rs.mention_count),
                    preview: "Bấm để mở kênh và xem tin nhắc tên.".to_string(),
                    message_id: None,
                });
            }
        }

        let mut jump_target: Option<(Option<String>, String, String, Option<String>)> = None;

        egui::Panel::right("inbox_drawer")
            .exact_size(300.0)
            .resizable(false)
            .frame(
                egui::Frame::NONE
                    .fill(BG_SIDEBAR)
                    .stroke(egui::Stroke::new(1.0, BG_RAIL))
                    .inner_margin(egui::Margin::same(12)),
            )
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let (ir, _) = ui.allocate_exact_size(Vec2::splat(16.0), egui::Sense::hover());
                    paint_icon(ui.painter(), ir, DiscordIcon::Inbox, TEXT_PRIMARY, 1.5);
                    ui.label(
                        RichText::new(format!("Hộp thư @Mentions ({})", hits.len()))
                            .size(14.5)
                            .strong()
                            .color(TEXT_PRIMARY),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("✕").clicked() {
                            self.right_drawer = RightDrawer::None;
                        }
                    });
                });
                ui.separator();

                if hits.is_empty() {
                    ui.add_space(16.0);
                    ui.label(
                        RichText::new("Chưa có tin nhắn nhắc tên (@mention) nào.")
                            .size(12.5)
                            .color(TEXT_MUTED),
                    );
                    return;
                }

                egui::ScrollArea::vertical().id_salt("mentions_inbox_scroll").show(ui, |ui| {
                    for hit in &hits {
                        egui::Frame::NONE
                            .fill(BG_CHAT)
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(egui::Margin::same(10))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(format!("{} • {}", hit.guild_name, hit.channel_name))
                                        .size(11.0)
                                        .strong()
                                        .color(TEXT_LINK),
                                );
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(&hit.author_name)
                                            .strong()
                                            .color(TEXT_PRIMARY),
                                    );
                                    ui.label(
                                        RichText::new(&hit.timestamp).size(11.0).color(TEXT_MUTED),
                                    );
                                });
                                ui.label(RichText::new(&hit.preview).size(12.5).color(TEXT_BODY));
                                ui.add_space(4.0);
                                if ui.small_button("Mở kênh / Nhảy tới").clicked() {
                                    jump_target = Some((
                                        hit.guild_id.clone(),
                                        hit.channel_id.clone(),
                                        hit.channel_name.clone(),
                                        hit.message_id.clone(),
                                    ));
                                }
                            });
                        ui.add_space(8.0);
                    }
                });
            });

        if let Some((gid, cid, cname, maybe_mid)) = jump_target {
            match gid {
                Some(g) => self.active_view = ActiveView::Guild(g),
                None => self.active_view = ActiveView::DirectMessages,
            }
            self.dm_home_active = false;
            self.select_channel(cid.clone(), cname);
            if let Some(mid) = maybe_mid {
                self.jump_to_message(&cid, &mid);
            }
        }
    }

    /// Resolves `(guild_id, guild_name, prefixed_channel_name)` for inbox navigation.
    fn describe_channel(&self, cid: &str) -> (Option<String>, String, String) {
        for g in &self.guilds {
            if let Some(ch) = g.channels.iter().find(|c| c.id == cid) {
                let prefix = if ch.is_thread { "🧵 " } else { "# " };
                return (Some(g.id.clone()), g.name.clone(), format!("{prefix}{}", ch.name));
            }
        }
        if let Some(dm) = self.dms.iter().find(|d| d.id == cid) {
            return (None, "Tin nhắn trực tiếp".to_string(), format!("@ {}", dm.name));
        }
        (None, "Kênh".to_string(), cid.to_string())
    }

    fn render_messages_scroll(&mut self, ctx: &egui::Context, ui: &mut egui::Ui, scroll_height: f32) {
        let mut actions: Vec<ChatRowAction> = Vec::new();
        let mut trigger_load_older: Option<String> = None;
        let mut trigger_jump_latest: Option<String> = None;
        let mut jump_to_mid: Option<String> = None;
        let mut link_err: Option<String> = None;

        let selected_cid = self.selected_channel_id.clone();
        let has_newer = selected_cid
            .as_ref()
            .and_then(|c| self.channel_windows.get(c))
            .is_some_and(|w| w.has_newer);

        let mut scroll_area = egui::ScrollArea::vertical()
            .id_salt(("messages_scroll", selected_cid.as_deref().unwrap_or("none")))
            .max_height(scroll_height)
            .auto_shrink([false, false])
            .stick_to_bottom(!has_newer && self.near_bottom && self.highlighted_message_id.is_none());
        if let Some(offset_y) = self.pending_scroll_offset.take() {
            scroll_area = scroll_area.vertical_scroll_offset(offset_y);
        }

        let mut new_anchor_body_y: Option<f32> = None;
        let mut top_visible_candidate: Option<BodyAnchor> = None;
        let mut scroll_to_highlight_y: Option<f32> = None;
        let mut new_hovered_toolbar: Option<(String, Rect)> = None;

        let out = scroll_area.show(ui, |ui| {
            ui.set_width(ui.available_width());
            let Some(ref cid) = selected_cid else {
                ui.add_space(32.0);
                ui.vertical_centered(|ui| {
                    ui.label(
                        RichText::new("Hãy chọn một hội thoại DM hoặc kênh chat bên trái để bắt đầu.")
                            .size(14.0)
                            .color(TEXT_MUTED),
                    );
                });
                return;
            };

            let Some(win) = self.channel_windows.get(cid) else {
                ui.add_space(20.0);
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new("Đang tải tin nhắn...").color(TEXT_MUTED));
                });
                return;
            };

            if win.has_more {
                ui.horizontal(|ui| {
                    if win.loading_older {
                        ui.spinner();
                        ui.label(RichText::new("Đang tải tin nhắn cũ hơn...").color(TEXT_MUTED));
                    } else if ui
                        .add(
                            egui::Button::new(
                                RichText::new("⬆ Tải tin nhắn cũ hơn").size(12.0).color(TEXT_MUTED),
                            )
                            .fill(BG_SIDEBAR),
                        )
                        .clicked()
                    {
                        trigger_load_older = Some(cid.clone());
                    }
                });
                ui.add_space(6.0);
            }

            if win.messages.is_empty() {
                ui.add_space(24.0);
                ui.label(
                    RichText::new(format!("Chào mừng đến với {}!", self.selected_channel_name))
                        .size(18.0)
                        .strong()
                        .color(TEXT_PRIMARY),
                );
                ui.label(
                    RichText::new("Đây là khởi đầu của kênh này.")
                        .size(13.0)
                        .color(TEXT_MUTED),
                );
                return;
            }

            let locked_unread = self.locked_unread_marker.get(cid).map(String::as_str);
            let rows = build_chat_rows(&win.messages, locked_unread, self.user_settings.cozy_mode);
            let content_top = ui.min_rect().top();
            let anchor_hash = self
                .scroll_anchor
                .as_ref()
                .filter(|a| &a.channel_id == cid)
                .map(|a| hash_id(&a.message_id));

            struct HoveredRowCandidate {
                id: String,
                rect: Rect,
                is_mine: bool,
                pinned: bool,
                is_system: bool,
                content: String,
                author_name: String,
            }
            let mut hovered_candidate: Option<HoveredRowCandidate> = None;

            let active_guild_id = match &self.active_view {
                ActiveView::Guild(gid) => Some(gid.as_str()),
                ActiveView::DirectMessages => None,
            };

            for row in rows {
                match row {
                    ChatRow::DateDivider { label } => {
                        render_horizontal_divider(ui, &label, BG_DIVIDER, TEXT_MUTED);
                    }
                    ChatRow::UnreadDivider => {
                        render_horizontal_divider(ui, "MỚI", TEXT_ERROR, TEXT_ERROR);
                    }
                    ChatRow::Message {
                        idx,
                        grouped,
                        short_hh_mm,
                    } => {
                        let m = &win.messages[idx];
                        let is_mine =
                            !self.self_user_id.is_empty() && m.author_id == self.self_user_id;
                        let is_highlighted =
                            self.highlighted_message_id.as_deref() == Some(m.id.as_str());
                        let parsed = win.parsed_md.get(&m.id).map(Vec::as_slice);

                        let bg_shape = ui.painter().add(egui::Shape::Noop);
                        let mut body_top_y = 0.0;

                        let scope_resp = ui.push_id(&m.id, |ui| {
                            body_top_y = render_message_row(
                                ui,
                                m,
                                parsed,
                                grouped,
                                &short_hh_mm,
                                is_mine,
                                self.user_settings.cozy_mode,
                                self.has_bold_font,
                                active_guild_id,
                                self.reaction_picker_target.as_deref(),
                                &mut self.revealed_spoilers,
                                &self.guilds,
                                &self.members_by_guild,
                                &mut actions,
                                &mut jump_to_mid,
                                &mut link_err,
                            );
                        });
                        let mut row_rect = scope_resp.response.rect;
                        row_rect.max.x = ui.max_rect().right();

                        let on_tb = self
                            .hovered_toolbar
                            .as_ref()
                            .is_some_and(|(id, r)| id == &m.id && ui.rect_contains_pointer(*r));
                        let locked_other = self
                            .hovered_toolbar
                            .as_ref()
                            .is_some_and(|(id, r)| id != &m.id && ui.rect_contains_pointer(*r));
                        let is_picker_pinned =
                            self.reaction_picker_target.as_deref() == Some(m.id.as_str());
                        let is_hovered = is_picker_pinned
                            || on_tb
                            || (!locked_other && ui.rect_contains_pointer(row_rect));

                        if is_highlighted {
                            ui.painter().set(
                                bg_shape,
                                egui::Shape::rect_filled(
                                    row_rect,
                                    CornerRadius::same(4),
                                    Color32::from_rgba_unmultiplied(88, 101, 242, 42),
                                ),
                            );
                            scroll_to_highlight_y = Some(body_top_y - content_top);
                        } else if m.mentions_me {
                            ui.painter().set(
                                bg_shape,
                                egui::Shape::rect_filled(
                                    row_rect,
                                    CornerRadius::same(4),
                                    Color32::from_rgba_unmultiplied(240, 178, 50, 22),
                                ),
                            );
                            // Left amber accent bar like Discord Web mentions
                            ui.painter().rect_filled(
                                Rect::from_min_max(
                                    row_rect.min,
                                    Pos2::new(row_rect.min.x + 2.5, row_rect.max.y),
                                ),
                                CornerRadius::ZERO,
                                TEXT_WARNING,
                            );
                        } else if is_hovered {
                            ui.painter().set(
                                bg_shape,
                                egui::Shape::rect_filled(
                                    row_rect,
                                    CornerRadius::same(4),
                                    BG_CHAT_HOVER,
                                ),
                            );
                        }

                        // Subtle left-gutter HH:MM on grouped rows only when hovered (zero layout shift!)
                        if grouped && is_hovered && self.user_settings.cozy_mode {
                            ui.painter().text(
                                Pos2::new(row_rect.left() + 26.0, body_top_y + 9.0),
                                egui::Align2::CENTER_CENTER,
                                &short_hh_mm,
                                FontId::proportional(10.0),
                                TEXT_MUTED,
                            );
                        }

                        if is_hovered {
                            hovered_candidate = Some(HoveredRowCandidate {
                                id: m.id.clone(),
                                rect: row_rect,
                                is_mine,
                                pinned: m.pinned,
                                is_system: m.is_system,
                                content: m.content.clone(),
                                author_name: m.author_name.clone(),
                            });
                        }

                        // Only arm click-sense on the full row overlay during secondary mouse actions
                        // so left-clicks on avatar, author name, links, and spoilers are never shadowed.
                        let ctx_sense = if ui.input(|i| {
                            i.pointer.secondary_down() || i.pointer.secondary_released()
                        }) {
                            egui::Sense::click()
                        } else {
                            egui::Sense::hover()
                        };
                        let ctx_resp = ui.interact(
                            row_rect,
                            ui.scope_id().with(("msg_ctx", &m.id)),
                            ctx_sense,
                        );
                        ctx_resp.context_menu(|ui| {
                            if ui.button("↩ Trả lời").clicked() {
                                let snippet: String = m.content.chars().take(60).collect();
                                actions.push(ChatRowAction::Reply {
                                    message_id: m.id.clone(),
                                    author_name: m.author_name.clone(),
                                    snippet,
                                });
                                ui.close();
                            }
                            if !m.is_system
                                && active_guild_id.is_some()
                                && ui.button("🧵 Tạo Thread").clicked()
                            {
                                let default_name: String = m
                                    .content
                                    .split_whitespace()
                                    .take(6)
                                    .collect::<Vec<_>>()
                                    .join(" ");
                                actions.push(ChatRowAction::StartThread {
                                    message_id: m.id.clone(),
                                    default_name,
                                });
                                ui.close();
                            }
                            if ui.button("😊 Thả biểu cảm").clicked() {
                                actions.push(ChatRowAction::OpenReactionPicker {
                                    message_id: m.id.clone(),
                                });
                                ui.close();
                            }
                            if !m.content.is_empty() && ui.button("📋 Sao chép nội dung").clicked() {
                                actions.push(ChatRowAction::CopyText(m.content.clone()));
                                ui.close();
                            }
                            if ui.button("🆔 Sao chép ID tin nhắn").clicked() {
                                actions.push(ChatRowAction::CopyText(m.id.clone()));
                                ui.close();
                            }
                            if !m.is_system {
                                let pin_lbl = if m.pinned { "📌 Bỏ ghim" } else { "📌 Ghim tin nhắn" };
                                if ui.button(pin_lbl).clicked() {
                                    actions.push(ChatRowAction::TogglePin {
                                        message_id: m.id.clone(),
                                        pin: !m.pinned,
                                    });
                                    ui.close();
                                }
                            }
                            if is_mine && !m.is_system && ui.button("✏ Sửa tin nhắn").clicked() {
                                actions.push(ChatRowAction::StartEdit {
                                    message_id: m.id.clone(),
                                    content: m.content.clone(),
                                });
                                ui.close();
                            }
                            if is_mine && ui.button("🗑 Xoá tin nhắn").clicked() {
                                actions.push(ChatRowAction::Delete {
                                    message_id: m.id.clone(),
                                });
                                ui.close();
                            }
                        });

                        let rel_body_y = body_top_y - content_top;
                        if top_visible_candidate.is_none() {
                            top_visible_candidate = Some(BodyAnchor {
                                message_id_hash: hash_id(&m.id),
                                body_rel_y: rel_body_y,
                            });
                        }
                        if anchor_hash == Some(hash_id(&m.id)) {
                            new_anchor_body_y = Some(rel_body_y);
                        }
                    }
                }
            }

            // Floating Hover Action Toolbar drawn via ui.new_child inside ScrollArea (no flicker, auto-clipped)
            if let Some(hc) = hovered_candidate {
                let extra_edit = if hc.is_mine && !hc.is_system { 1 } else { 0 };
                let extra_thread = if !hc.is_system && active_guild_id.is_some() { 1 } else { 0 };
                let extra_pin = if !hc.is_system { 1 } else { 0 };
                let extra_del = if hc.is_mine { 1 } else { 0 };
                let icon_btn_cnt = 2 + extra_edit + extra_thread + extra_pin + extra_del;
                let tb_w = 58.0 + (icon_btn_cnt as f32) * 30.0 + 14.0;
                let tb_h = 34.0;
                let tb_top = (hc.rect.top() - 12.0).max(ui.clip_rect().top() + 2.0);
                let tb_rect = Rect::from_min_size(
                    Pos2::new((hc.rect.right() - tb_w - 10.0).max(hc.rect.left()), tb_top),
                    Vec2::new(tb_w, tb_h),
                );
                let mut child = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(tb_rect)
                        .id_salt(("hover_tb", &hc.id)),
                );
                egui::Frame::NONE
                    .fill(BG_CHAT)
                    .stroke(egui::Stroke::new(1.0, BG_RAIL))
                    .shadow(egui::Shadow {
                        offset: [0, 2],
                        blur: 8,
                        spread: 0,
                        color: Color32::from_black_alpha(90),
                    })
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(egui::Margin::symmetric(6, 3))
                    .show(&mut child, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 2.0;
                            let btn_sz = Vec2::new(28.0, 28.0);
                            for quick in ["👍", "❤️"] {
                                if ui
                                    .add(
                                        egui::Button::new(quick)
                                            .frame(false)
                                            .min_size(btn_sz),
                                    )
                                    .on_hover_text("Thả nhanh")
                                    .clicked()
                                {
                                    actions.push(ChatRowAction::ToggleReaction {
                                        message_id: hc.id.clone(),
                                        emoji: EmojiKey::unicode(quick),
                                        add: true,
                                    });
                                }
                            }
                            if icon_button(
                                ui,
                                DiscordIcon::Smile,
                                btn_sz,
                                15.0,
                                TEXT_MUTED,
                                BG_HOVER,
                                None,
                                "Chọn biểu cảm",
                            )
                            .clicked()
                            {
                                actions.push(ChatRowAction::OpenReactionPicker {
                                    message_id: hc.id.clone(),
                                });
                            }
                            if icon_button(
                                ui,
                                DiscordIcon::Reply,
                                btn_sz,
                                15.0,
                                TEXT_MUTED,
                                BG_HOVER,
                                None,
                                "Trả lời",
                            )
                            .clicked()
                            {
                                let snippet: String = hc.content.chars().take(60).collect();
                                actions.push(ChatRowAction::Reply {
                                    message_id: hc.id.clone(),
                                    author_name: hc.author_name.clone(),
                                    snippet,
                                });
                            }
                            if hc.is_mine
                                && !hc.is_system
                                && icon_button(
                                    ui,
                                    DiscordIcon::Edit,
                                    btn_sz,
                                    15.0,
                                    TEXT_MUTED,
                                    BG_HOVER,
                                    None,
                                    "Chỉnh sửa",
                                )
                                .clicked()
                            {
                                actions.push(ChatRowAction::StartEdit {
                                    message_id: hc.id.clone(),
                                    content: hc.content.clone(),
                                });
                            }
                            if !hc.is_system
                                && active_guild_id.is_some()
                                && icon_button(
                                    ui,
                                    DiscordIcon::Thread,
                                    btn_sz,
                                    15.0,
                                    TEXT_MUTED,
                                    BG_HOVER,
                                    None,
                                    "Tạo Thread từ tin nhắn này",
                                )
                                .clicked()
                            {
                                let default_name: String = hc
                                    .content
                                    .split_whitespace()
                                    .take(6)
                                    .collect::<Vec<_>>()
                                    .join(" ");
                                actions.push(ChatRowAction::StartThread {
                                    message_id: hc.id.clone(),
                                    default_name,
                                });
                            }
                            if !hc.is_system
                                && icon_button(
                                    ui,
                                    DiscordIcon::Pin,
                                    btn_sz,
                                    15.0,
                                    if hc.pinned { TEXT_WARNING } else { TEXT_MUTED },
                                    BG_HOVER,
                                    None,
                                    if hc.pinned { "Bỏ ghim" } else { "Ghim" },
                                )
                                .clicked()
                            {
                                actions.push(ChatRowAction::TogglePin {
                                    message_id: hc.id.clone(),
                                    pin: !hc.pinned,
                                });
                            }
                            if hc.is_mine
                                && icon_button(
                                    ui,
                                    DiscordIcon::Trash,
                                    btn_sz,
                                    15.0,
                                    TEXT_ERROR,
                                    Color32::from_rgba_unmultiplied(242, 63, 66, 36),
                                    None,
                                    "Xoá tin nhắn",
                                )
                                .clicked()
                            {
                                actions.push(ChatRowAction::Delete {
                                    message_id: hc.id.clone(),
                                });
                            }
                        });
                    });
                new_hovered_toolbar = Some((hc.id, tb_rect));
            }

            if self.scroll_to_bottom {
                ui.scroll_to_cursor(Some(egui::Align::BOTTOM));
                self.scroll_to_bottom = false;
            }
        });

        self.hovered_toolbar = new_hovered_toolbar;

        if let Some(err) = link_err {
            self.last_error = Some(err);
        }

        // Jump scroll to search/reply highlight target once
        if let Some(hy) = scroll_to_highlight_y {
            let target_offset = (hy - scroll_height * 0.35).max(0.0);
            self.pending_scroll_offset = Some(target_offset);
            self.highlighted_message_id = None;
            ctx.request_discard("jump to highlighted message");
        }

        // Preserve exact body-top scroll anchor across Load Older prepends
        if let (Some(a), Some(new_y)) = (self.scroll_anchor.take(), new_anchor_body_y)
            && Some(&a.channel_id) == selected_cid.as_ref()
            && a.old_y > 0.0
        {
            self.pending_scroll_offset =
                Some((out.state.clamped_offset().y + (new_y - a.old_y)).max(0.0));
            ctx.request_discard("prepend body anchor");
        }

        // Track near-bottom state
        let max_offset = (out.content_size.y - out.inner_rect.height()).max(0.0);
        self.near_bottom = !has_newer && (max_offset - out.state.clamped_offset().y) <= 90.0;
        if self.near_bottom {
            self.unseen_new_count = 0;
        }

        // Prepare anchor if user clicks Load Older near top
        if let (Some(cid), Some(cand)) = (&selected_cid, top_visible_candidate)
            && (out.state.clamped_offset().y < 24.0 || trigger_load_older.is_some())
            && self
                .channel_windows
                .get(cid)
                .is_some_and(|w| w.has_more && !w.loading_older && !w.messages.is_empty())
        {
            let first_mid = self
                .channel_windows
                .get(cid)
                .and_then(|w| w.messages.first())
                .map(|m| m.id.clone())
                .unwrap_or_default();
            if !first_mid.is_empty() && cand.message_id_hash == hash_id(&first_mid) {
                self.scroll_anchor = Some(super::ScrollAnchor {
                    channel_id: cid.clone(),
                    message_id: first_mid,
                    old_y: cand.body_rel_y.max(1.0),
                });
            }
        }

        // Jump to latest floating pill
        if has_newer || self.unseen_new_count > 0 {
            ui.horizontal(|ui| {
                let lbl = if self.unseen_new_count > 0 {
                    format!("⬇ Về tin nhắn mới nhất ({})", self.unseen_new_count)
                } else {
                    "⬇ Về tin nhắn mới nhất".to_string()
                };
                if ui
                    .add(
                        egui::Button::new(RichText::new(lbl).size(12.0).color(Color32::WHITE))
                            .fill(BLURPLE)
                            .corner_radius(CornerRadius::same(12))
                            .small(),
                    )
                    .clicked()
                    && let Some(cid) = selected_cid.clone()
                {
                    trigger_jump_latest = Some(cid);
                }
            });
        }

        if let Some(cid) = trigger_load_older {
            self.request_older_messages(&cid);
        }
        if let Some(cid) = trigger_jump_latest {
            let op_id = self.alloc_op_id();
            self.active_fetch_op = Some(op_id);
            self.highlighted_message_id = None;
            self.worker.send(NetCommand::LoadMessages {
                op_id,
                channel_id: cid,
            });
        }
        if let (Some(cid), Some(mid)) = (&selected_cid, jump_to_mid) {
            self.jump_to_message(cid, &mid);
        }
        if let Some(cid) = selected_cid {
            self.apply_message_row_actions(ctx, &cid, actions);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_message_row(
    ui: &mut egui::Ui,
    m: &ChatMessage,
    parsed_nodes: Option<&[MdNode]>,
    grouped: bool,
    short_hh_mm: &str,
    is_mine: bool,
    cozy: bool,
    has_bold_font: bool,
    active_guild_id: Option<&str>,
    reaction_picker_target: Option<&str>,
    revealed_spoilers: &mut HashSet<(String, usize)>,
    guilds: &[GuildSummary],
    members_by_guild: &HashMap<String, Vec<MemberInfo>>,
    actions: &mut Vec<ChatRowAction>,
    jump_to_mid: &mut Option<String>,
    link_err: &mut Option<String>,
) -> f32 {
    let top_pad = if grouped || !cozy { 1.5 } else { 8.0 };
    ui.add_space(top_pad);

    let mut body_top_y = ui.cursor().top();

    // Discord-authentic vector L-elbow reply preview above avatar & author header.
    if cozy && let Some(ref rep) = m.reply_to {
        let (rep_rect, rep_resp) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), 20.0), egui::Sense::click());
        let rep_resp = rep_resp
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text("Bấm để nhảy tới tin nhắn gốc");
        let spine_x = rep_rect.left() + 26.0;
        let spine_y = rep_rect.center().y;
        let elbow_col = if rep_resp.hovered() {
            TEXT_BODY
        } else {
            Color32::from_rgb(78, 80, 88)
        };
        let stroke = egui::Stroke::new(2.0, elbow_col);
        ui.painter()
            .line_segment([Pos2::new(spine_x, rep_rect.bottom() + 4.0), Pos2::new(spine_x, spine_y + 3.0)], stroke);
        ui.painter()
            .line_segment([Pos2::new(spine_x, spine_y + 3.0), Pos2::new(spine_x + 3.0, spine_y)], stroke);
        ui.painter()
            .line_segment([Pos2::new(spine_x + 3.0, spine_y), Pos2::new(rep_rect.left() + 48.0, spine_y)], stroke);

        let mut rep_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(Rect::from_min_max(
                    Pos2::new(rep_rect.left() + 52.0, rep_rect.top()),
                    rep_rect.max,
                ))
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        rep_ui.style_mut().interaction.selectable_labels = false;
        draw_avatar_circle(
            &mut rep_ui,
            &rep.author_name,
            &rep.author_name,
            16.0,
            None,
            BG_CHAT,
            egui::Sense::hover(),
        );
        rep_ui.add_space(5.0);
        rep_ui.add(
            egui::Label::new(
                RichText::new(format!("@{}", rep.author_name))
                    .size(12.0)
                    .strong()
                    .color(if rep_resp.hovered() { TEXT_PRIMARY } else { TEXT_BODY }),
            )
            .selectable(false),
        );
        rep_ui.add_space(6.0);
        rep_ui.add(
            egui::Label::new(
                RichText::new(&rep.content_snippet)
                    .size(12.0)
                    .color(if rep_resp.hovered() { TEXT_BODY } else { TEXT_MUTED }),
            )
            .truncate()
            .selectable(false),
        );
        if rep_resp.clicked() {
            *jump_to_mid = Some(rep.message_id.clone());
        }
    }

    ui.horizontal_top(|ui| {
        ui.set_width(ui.available_width());

        if cozy {
            // 52px left avatar gutter
            let (gutter_rect, _) = ui.allocate_exact_size(
                Vec2::new(52.0, if grouped { 18.0 } else { 42.0 }),
                egui::Sense::hover(),
            );
            if !grouped {
                let av_rect = Rect::from_center_size(
                    Pos2::new(gutter_rect.center().x, gutter_rect.top() + 21.0),
                    Vec2::splat(40.0),
                );
                let mut av_ui = ui.new_child(egui::UiBuilder::new().max_rect(av_rect));
                if draw_avatar_circle(
                    &mut av_ui,
                    &m.author_id,
                    &m.author_name,
                    40.0,
                    None,
                    BG_CHAT,
                    egui::Sense::click(),
                )
                .on_hover_text("Xem hồ sơ")
                .clicked()
                {
                    actions.push(ChatRowAction::OpenProfile {
                        user_id: m.author_id.clone(),
                        display_name: m.author_name.clone(),
                    });
                }
            }
        }

        ui.vertical(|ui| {
            ui.set_width(ui.available_width() - 8.0);

            if !cozy
                && let Some(ref rep) = m.reply_to
                && ui
                    .add(
                        egui::Button::new(
                            RichText::new(format!(
                                "Trả lời {}: {}",
                                rep.author_name, rep.content_snippet
                            ))
                            .size(11.5)
                            .color(TEXT_MUTED),
                        )
                        .frame(false),
                    )
                    .on_hover_text("Bấm để nhảy tới tin nhắn gốc")
                    .clicked()
            {
                *jump_to_mid = Some(rep.message_id.clone());
            }

            // Author header (only on ungrouped rows in Cozy mode, or compact inline in Compact mode)
            if !grouped || !cozy {
                ui.horizontal_wrapped(|ui| {
                    if !cozy {
                        ui.label(
                            RichText::new(format!("[{short_hh_mm}]"))
                                .size(11.0)
                                .color(TEXT_MUTED),
                        );
                    }
                    let role_col = active_guild_id.and_then(|gid| {
                        let g = guilds.iter().find(|g| g.id == gid)?;
                        let mem = members_by_guild
                            .get(gid)?
                            .iter()
                            .find(|mem| mem.user_id == m.author_id)?;
                        highest_role_color(&g.roles, &mem.role_ids).map(rgb_u32_to_color32)
                    });
                    let author_col = if m.is_system {
                        TEXT_SUCCESS
                    } else if let Some(rc) = role_col {
                        rc
                    } else if is_mine {
                        Color32::from_rgb(165, 190, 255)
                    } else {
                        TEXT_PRIMARY
                    };
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new(&m.author_name)
                                    .strong()
                                    .size(14.0)
                                    .color(author_col),
                            )
                            .frame(false),
                        )
                        .clicked()
                    {
                        actions.push(ChatRowAction::OpenProfile {
                            user_id: m.author_id.clone(),
                            display_name: m.author_name.clone(),
                        });
                    }
                    if cozy {
                        ui.label(RichText::new(&m.timestamp).size(11.0).color(TEXT_MUTED))
                            .on_hover_text(&m.timestamp_full);
                    }
                    if m.edited {
                        ui.label(RichText::new("(đã chỉnh sửa)").size(10.5).color(TEXT_MUTED));
                    }
                    if m.pinned {
                        let (pr, _) = ui.allocate_exact_size(Vec2::splat(13.0), egui::Sense::hover());
                        paint_icon(ui.painter(), pr, DiscordIcon::Pin, TEXT_WARNING, 1.3);
                    }
                });
            }

            body_top_y = ui.cursor().top();

            // Inline reaction quick-picker row if open on this message
            if reaction_picker_target == Some(m.id.as_str()) {
                egui::Frame::NONE
                    .fill(BG_SIDEBAR)
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(egui::Margin::symmetric(6, 4))
                    .show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            for emo in &QUICK_EMOJIS[..10] {
                                if ui
                                    .add(egui::Button::new(*emo).frame(false).small())
                                    .clicked()
                                {
                                    let key = EmojiKey::unicode(*emo);
                                    let already_me =
                                        m.reactions.iter().any(|r| r.emoji == key && r.me);
                                    actions.push(ChatRowAction::ToggleReaction {
                                        message_id: m.id.clone(),
                                        emoji: key,
                                        add: !already_me,
                                    });
                                }
                            }
                        });
                    });
            }

            // Extended Markdown body
            if !m.content.is_empty() {
                let resolve_user = |uid: &str| -> Option<String> {
                    for list in members_by_guild.values() {
                        if let Some(mem) = list.iter().find(|x| x.user_id == uid) {
                            return Some(mem.username.clone());
                        }
                    }
                    None
                };
                let resolve_channel = |cid: &str| -> Option<String> {
                    for g in guilds {
                        if let Some(ch) = g.channels.iter().find(|c| c.id == cid) {
                            return Some(ch.name.clone());
                        }
                    }
                    None
                };
                let mut md_ctx = MarkdownRenderCtx {
                    message_id: &m.id,
                    has_bold_font,
                    revealed_spoilers,
                    resolve_user: &resolve_user,
                    resolve_channel: &resolve_channel,
                    clicked_action: None,
                };
                if let Some(nodes) = parsed_nodes {
                    if let Some(err) = render_markdown(ui, nodes, &mut md_ctx) {
                        *link_err = Some(err);
                    }
                } else {
                    let fallback = parse_markdown(&m.content);
                    if let Some(err) = render_markdown(ui, &fallback, &mut md_ctx) {
                        *link_err = Some(err);
                    }
                }
                if let Some(click) = md_ctx.clicked_action {
                    match click {
                        MarkdownClickAction::OpenProfile {
                            user_id,
                            display_name,
                        } => actions.push(ChatRowAction::OpenProfile {
                            user_id,
                            display_name,
                        }),
                        MarkdownClickAction::JumpChannel { channel_id } => {
                            actions.push(ChatRowAction::JumpChannel { channel_id });
                        }
                    }
                }
            }

            // Forwarded snapshot fallback card
            if let Some(ref fwd) = m.forwarded_snippet {
                egui::Frame::NONE
                    .fill(BG_SIDEBAR)
                    .corner_radius(CornerRadius::same(4))
                    .inner_margin(egui::Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new("↪ Tin nhắn được chuyển tiếp")
                                .size(11.0)
                                .italics()
                                .color(TEXT_MUTED),
                        );
                        ui.label(RichText::new(fwd).size(13.0).color(TEXT_BODY));
                    });
            }

            // Stickers fallback pill
            for st in &m.sticker_names {
                ui.label(
                    RichText::new(format!("🏷 Nhãn dán: {st}"))
                        .size(12.0)
                        .italics()
                        .color(TEXT_MUTED),
                );
            }

            // Embeds fallback cards (with left colored bar like Discord Web)
            for emb in &m.embeds {
                let accent = emb
                    .color
                    .map(|c| {
                        Color32::from_rgb(
                            ((c >> 16) & 0xFF) as u8,
                            ((c >> 8) & 0xFF) as u8,
                            (c & 0xFF) as u8,
                        )
                    })
                    .unwrap_or(BLURPLE);
                egui::Frame::NONE
                    .fill(BG_SIDEBAR)
                    .corner_radius(CornerRadius::same(4))
                    .inner_margin(egui::Margin::same(8))
                    .show(ui, |ui| {
                        ui.set_max_width(440.0);
                        ui.horizontal(|ui| {
                            let (bar_r, _) =
                                ui.allocate_exact_size(Vec2::new(3.5, 36.0), egui::Sense::hover());
                            ui.painter().rect_filled(bar_r, 2.0, accent);
                            ui.add_space(6.0);
                            ui.vertical(|ui| {
                                if let Some(ref auth) = emb.author_name {
                                    ui.label(
                                        RichText::new(auth).size(11.5).strong().color(TEXT_MUTED),
                                    );
                                }
                                if let Some(ref title) = emb.title {
                                    if let Some(ref url) = emb.url {
                                        if ui
                                            .add(
                                                egui::Button::new(
                                                    RichText::new(title).strong().color(TEXT_LINK),
                                                )
                                                .frame(false),
                                            )
                                            .on_hover_text(url)
                                            .clicked()
                                            && let Err(e) = open_safe_url(url)
                                        {
                                            *link_err = Some(e);
                                        }
                                    } else {
                                        ui.label(
                                            RichText::new(title).strong().color(TEXT_PRIMARY),
                                        );
                                    }
                                }
                                if let Some(ref desc) = emb.description {
                                    ui.label(RichText::new(desc).size(12.5).color(TEXT_BODY));
                                }
                                if let Some(ref foot) = emb.footer_text {
                                    ui.label(RichText::new(foot).size(11.0).color(TEXT_MUTED));
                                }
                            });
                        });
                    });
                ui.add_space(3.0);
            }

            // Attachments (safe clickable HTTPS chips — Option A zero CDN texture overhead)
            for att in &m.attachments {
                let size_lbl = if att.size > 0 {
                    format!(" ({})", format_bytes(att.size))
                } else {
                    String::new()
                };
                if ui
                    .add(
                        egui::Button::new(
                            RichText::new(format!("📎 {}{}", att.filename, size_lbl))
                                .size(12.5)
                                .color(TEXT_LINK),
                        )
                        .fill(BG_SIDEBAR)
                        .stroke(egui::Stroke::new(1.0, BG_DOCK))
                        .corner_radius(CornerRadius::same(6)),
                    )
                    .on_hover_text(&att.url)
                    .clicked()
                    && let Err(e) = open_safe_url(&att.url)
                {
                    *link_err = Some(e);
                }
            }

            // Reaction pills
            if !m.reactions.is_empty() {
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(5.0, 4.0);
                    for r in &m.reactions {
                        let fill = if r.me { REACTION_ACTIVE_BG } else { BG_SIDEBAR };
                        let stroke_col = if r.me { BLURPLE } else { BG_DOCK };
                        let text_col = if r.me {
                            Color32::WHITE
                        } else {
                            Color32::from_rgb(200, 205, 212)
                        };
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new(format!(
                                        "{} {}",
                                        r.emoji.display_label(),
                                        r.count
                                    ))
                                    .size(12.5)
                                    .color(text_col),
                                )
                                .fill(fill)
                                .stroke(egui::Stroke::new(1.0, stroke_col))
                                .corner_radius(CornerRadius::same(8))
                                .min_size(Vec2::new(38.0, 24.0)),
                            )
                            .clicked()
                        {
                            actions.push(ChatRowAction::ToggleReaction {
                                message_id: m.id.clone(),
                                emoji: r.emoji.clone(),
                                add: !r.me,
                            });
                        }
                    }
                });
            }
        });
    });

    body_top_y
}

fn build_chat_rows(
    messages: &[ChatMessage],
    locked_unread_after: Option<&str>,
    cozy_mode: bool,
) -> Vec<ChatRow> {
    let mut rows = Vec::with_capacity(messages.len() + 4);
    let mut prev_day: Option<(i32, u8, u8)> = None;
    let mut prev_author: Option<&str> = None;
    let mut prev_epoch_ms: Option<u64> = None;
    let mut prev_system = true;
    let mut inserted_unread = false;
    let unread_num = locked_unread_after.and_then(parse_snowflake_u64);

    for (idx, m) in messages.iter().enumerate() {
        let parts = snowflake_local_parts(&m.id);
        let day_key = parts.map(|p| (p.year, p.month, p.day));
        let short_hh_mm = parts
            .map(|p| format!("{:02}:{:02}", p.hour, p.minute))
            .unwrap_or_else(|| m.timestamp.clone());

        let mut broke_group = false;
        if let Some(dk) = day_key
            && prev_day != Some(dk)
        {
            prev_day = Some(dk);
            rows.push(ChatRow::DateDivider {
                label: format!("{:02}/{:02}/{:04}", dk.2, dk.1, dk.0),
            });
            broke_group = true;
        }

        if !inserted_unread
            && let (Some(u_num), Some(m_num)) = (unread_num, parse_snowflake_u64(&m.id))
            && m_num > u_num
            && idx > 0
        {
            inserted_unread = true;
            rows.push(ChatRow::UnreadDivider);
            broke_group = true;
        }

        let within_5m = match (prev_epoch_ms, parts) {
            (Some(pm), Some(p)) => p.epoch_ms.saturating_sub(pm) < 5 * 60 * 1000,
            _ => false,
        };

        let grouped = cozy_mode
            && !broke_group
            && !m.is_system
            && !prev_system
            && m.reply_to.is_none()
            && prev_author == Some(m.author_id.as_str())
            && within_5m;

        rows.push(ChatRow::Message {
            idx,
            grouped,
            short_hh_mm,
        });

        prev_author = Some(m.author_id.as_str());
        prev_epoch_ms = parts.map(|p| p.epoch_ms);
        prev_system = m.is_system;
    }
    rows
}

fn render_horizontal_divider(
    ui: &mut egui::Ui,
    label: &str,
    line_col: Color32,
    text_col: Color32,
) {
    ui.add_space(6.0);
    let (rect, _) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 18.0), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    let cy = rect.center().y;

    if label == "MỚI" {
        let tag_w = 34.0;
        painter.line_segment(
            [
                Pos2::new(rect.left() + 12.0, cy),
                Pos2::new((rect.right() - tag_w - 8.0).max(rect.left() + 20.0), cy),
            ],
            egui::Stroke::new(1.0, line_col),
        );
        let tag_rect = Rect::from_min_size(
            Pos2::new(rect.right() - tag_w - 8.0, cy - 8.0),
            Vec2::new(tag_w, 16.0),
        );
        painter.rect_filled(tag_rect, CornerRadius::same(4), line_col);
        painter.text(
            tag_rect.center(),
            egui::Align2::CENTER_CENTER,
            label,
            FontId::proportional(10.0),
            Color32::WHITE,
        );
    } else {
        let label_w = (label.chars().count() as f32 * 6.5 + 18.0).min(rect.width() * 0.5);
        let mid_x = rect.center().x;

        painter.line_segment(
            [Pos2::new(rect.left() + 8.0, cy), Pos2::new(mid_x - label_w * 0.5, cy)],
            egui::Stroke::new(1.0, line_col),
        );
        painter.line_segment(
            [Pos2::new(mid_x + label_w * 0.5, cy), Pos2::new(rect.right() - 8.0, cy)],
            egui::Stroke::new(1.0, line_col),
        );
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            label,
            FontId::proportional(11.0),
            text_col,
        );
    }
    ui.add_space(4.0);
}

fn hash_id(id: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in id.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}
