use std::collections::HashMap;

use eframe::egui::{self, Color32, CornerRadius, Pos2, Rect, RichText, Vec2};
use qrcode::{Color as QrColor, QrCode};

use crate::models::{
    ChannelSummary, ChatMessage, GuildSummary, MAX_CACHED_MESSAGES, MAX_MESSAGE_LEN, NetCommand,
    NetEvent, ScreenShareQuality,
};
use crate::worker::WorkerHandle;

// Discord dark palette colors.
const BG_SERVERS: Color32 = Color32::from_rgb(30, 31, 34);
const BG_CHANNELS: Color32 = Color32::from_rgb(43, 45, 49);
const BG_CHAT: Color32 = Color32::from_rgb(49, 51, 56);
const BLURPLE: Color32 = Color32::from_rgb(88, 101, 242);
const TEXT_MUTED: Color32 = Color32::from_rgb(148, 155, 164);
const TEXT_ERROR: Color32 = Color32::from_rgb(242, 63, 66);
const TEXT_SUCCESS: Color32 = Color32::from_rgb(35, 165, 90);

#[derive(Debug, Clone, PartialEq, Eq)]
enum ConnectionState {
    LoggedOut,
    Connecting(String),
    AwaitingMfa { ticket: String },
    Connected,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum QrState {
    Loading,
    Ready { width: usize, modules: Vec<bool> },
    Scanned { username: String },
    Error(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ActiveView {
    DirectMessages,
    Guild(String),
}

/// Top-level `eframe::App` implementing the 2-column Discord Lite Login screen
/// (Email/Password + 2FA + QR Remote Auth v2) and the 3-column Chat workspace.
pub struct DiscordLiteApp {
    worker: WorkerHandle,
    state: ConnectionState,
    email_input: String,
    password_input: String,
    mfa_code_input: String,
    show_token_fallback: bool,
    token_input: String,
    qr_state: QrState,
    username: String,
    guilds: Vec<GuildSummary>,
    dms: Vec<ChannelSummary>,
    active_view: ActiveView,
    selected_channel_id: Option<String>,
    selected_channel_name: String,
    messages_by_channel: HashMap<String, Vec<ChatMessage>>,
    draft_message: String,
    voice_channel_name: Option<String>,
    voice_status: String,
    voice_dave_active: bool,
    voice_muted: bool,
    voice_deafened: bool,
    screen_sharing: bool,
    screen_share_quality: ScreenShareQuality,
    screen_share_status: String,
    last_error: Option<String>,
    scroll_to_bottom: bool,
}

impl DiscordLiteApp {
    /// Initializes the native app state, applies the Discord dark theme, and spawns
    /// the background `tokio` worker (which auto-restores DPAPI sessions or starts QR auth).
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        apply_discord_theme(&cc.egui_ctx);
        let worker = WorkerHandle::spawn(cc.egui_ctx.clone());
        Self {
            worker,
            state: ConnectionState::LoggedOut,
            email_input: String::new(),
            password_input: String::new(),
            mfa_code_input: String::new(),
            show_token_fallback: false,
            token_input: String::new(),
            qr_state: QrState::Loading,
            username: String::new(),
            guilds: Vec::new(),
            dms: Vec::new(),
            active_view: ActiveView::DirectMessages,
            selected_channel_id: None,
            selected_channel_name: String::new(),
            messages_by_channel: HashMap::new(),
            draft_message: String::new(),
            voice_channel_name: None,
            voice_status: String::new(),
            voice_dave_active: false,
            voice_muted: false,
            voice_deafened: false,
            screen_sharing: false,
            screen_share_quality: ScreenShareQuality::FullHd1080p30,
            screen_share_status: String::new(),
            last_error: None,
            scroll_to_bottom: false,
        }
    }

    /// Consumes all pending events from the background worker and updates UI state.
    fn process_events(&mut self) {
        for ev in self.worker.drain_events() {
            match ev {
                NetEvent::Status(msg) => {
                    if !matches!(self.state, ConnectionState::Connected) {
                        self.state = ConnectionState::Connecting(msg);
                    }
                }
                NetEvent::MfaRequired { ticket } => {
                    self.mfa_code_input.clear();
                    self.last_error = None;
                    self.state = ConnectionState::AwaitingMfa { ticket };
                }
                NetEvent::QrLoading => {
                    self.qr_state = QrState::Loading;
                }
                NetEvent::QrReady { url } => {
                    match QrCode::new(url.as_bytes()) {
                        Ok(code) => {
                            let width = code.width();
                            let modules = code
                                .to_colors()
                                .into_iter()
                                .map(|c| c == QrColor::Dark)
                                .collect();
                            self.qr_state = QrState::Ready { width, modules };
                        }
                        Err(e) => {
                            self.qr_state = QrState::Error(format!("Lỗi tạo ma trận QR: {e}"));
                        }
                    }
                }
                NetEvent::QrScanned { username } => {
                    self.qr_state = QrState::Scanned { username };
                }
                NetEvent::QrError(err) => {
                    self.qr_state = QrState::Error(err);
                }
                NetEvent::Connected {
                    user_id: _,
                    username,
                    guilds,
                    dms,
                } => {
                    self.username = username;
                    self.guilds = guilds;
                    self.dms = dms;
                    self.password_input.clear();
                    self.mfa_code_input.clear();
                    self.token_input.clear();
                    self.state = ConnectionState::Connected;
                    self.last_error = None;
                    if !self.dms.is_empty() {
                        self.active_view = ActiveView::DirectMessages;
                    } else if let Some(first) = self.guilds.first() {
                        let gid = first.id.clone();
                        let needs_fetch = first.channels.is_empty();
                        self.active_view = ActiveView::Guild(gid.clone());
                        if needs_fetch {
                            self.worker.send(NetCommand::LoadChannels { guild_id: gid });
                        }
                    }
                }
                NetEvent::GuildChannels { guild_id, channels } => {
                    if let Some(g) = self.guilds.iter_mut().find(|g| g.id == guild_id) {
                        g.channels = channels;
                    }
                }
                NetEvent::MessagesLoaded {
                    channel_id,
                    mut messages,
                } => {
                    if messages.len() > MAX_CACHED_MESSAGES {
                        let drop_n = messages.len() - MAX_CACHED_MESSAGES;
                        messages.drain(0..drop_n);
                    }
                    self.messages_by_channel.insert(channel_id, messages);
                    self.scroll_to_bottom = true;
                }
                NetEvent::NewMessage(msg) => {
                    let ch_id = msg.channel_id.clone();
                    let entry = self.messages_by_channel.entry(ch_id.clone()).or_default();
                    if !entry.iter().any(|m| m.id == msg.id) {
                        entry.push(msg);
                        if entry.len() > MAX_CACHED_MESSAGES {
                            entry.remove(0);
                        }
                    }
                    if self.selected_channel_id.as_deref() == Some(ch_id.as_str()) {
                        self.scroll_to_bottom = true;
                    }
                }
                NetEvent::MessageSent { channel_id } => {
                    self.last_error = None;
                    if self.selected_channel_id.as_deref() == Some(channel_id.as_str()) {
                        self.scroll_to_bottom = true;
                    }
                }
                NetEvent::VoiceStatus {
                    channel_name,
                    status,
                    dave_active,
                } => {
                    self.voice_channel_name = Some(channel_name);
                    self.voice_status = status;
                    self.voice_dave_active = dave_active;
                }
                NetEvent::VoiceDisconnected(err) => {
                    self.voice_channel_name = None;
                    self.voice_status.clear();
                    self.voice_dave_active = false;
                    self.screen_sharing = false;
                    self.screen_share_status.clear();
                    if let Some(msg) = err {
                        self.last_error = Some(msg);
                    }
                }
                NetEvent::ScreenShareStatus { active, status } => {
                    self.screen_sharing = active;
                    self.screen_share_status = status;
                }
                NetEvent::Error(err) => {
                    self.last_error = Some(err);
                }
                NetEvent::Disconnected(reason) => {
                    self.state = ConnectionState::LoggedOut;
                    self.selected_channel_id = None;
                    self.selected_channel_name.clear();
                    self.guilds.clear();
                    self.dms.clear();
                    self.messages_by_channel.clear();
                    if !reason.is_empty() && reason != "Đã ngắt kết nối." {
                        self.last_error = Some(reason);
                    }
                }
            }
        }
    }

    /// Submits Email + Password to `POST /api/v10/auth/login`.
    fn trigger_password_login(&mut self) {
        self.last_error = None;
        self.state = ConnectionState::Connecting("Đang đăng nhập...".to_string());
        self.worker.send(NetCommand::LoginPassword {
            email: self.email_input.clone(),
            password: self.password_input.clone(),
        });
    }

    /// Submits a 6-digit 2FA code for the pending MFA ticket.
    fn trigger_mfa_submit(&mut self, ticket: String) {
        self.last_error = None;
        self.worker.send(NetCommand::SubmitMfa {
            ticket,
            code: self.mfa_code_input.clone(),
        });
    }

    /// Selects a channel/DM and loads its recent messages from Discord REST API.
    fn select_channel(&mut self, id: String, name: String) {
        self.selected_channel_id = Some(id.clone());
        self.selected_channel_name = name;
        self.last_error = None;
        self.worker.send(NetCommand::LoadMessages { channel_id: id });
    }

    /// Sends the current draft message to the selected channel.
    fn send_draft(&mut self) {
        let Some(channel_id) = self.selected_channel_id.clone() else {
            return;
        };
        let content = self.draft_message.trim().to_string();
        if content.is_empty() {
            return;
        }
        if content.chars().count() > MAX_MESSAGE_LEN {
            self.last_error = Some(format!(
                "Tin nhắn vượt quá giới hạn {MAX_MESSAGE_LEN} ký tự."
            ));
            return;
        }
        self.draft_message.clear();
        self.worker.send(NetCommand::SendMessage {
            channel_id,
            content,
        });
    }

    /// Renders the 2-column Discord-style login card (Email/Password + 2FA on left, QR on right).
    fn render_login(&mut self, ui: &mut egui::Ui) {
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(BG_CHAT))
            .show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(64.0);
                    egui::Frame::NONE
                        .fill(BG_CHANNELS)
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(egui::Margin::same(28))
                        .show(ui, |ui| {
                            ui.set_max_width(720.0);
                            ui.columns(2, |cols| {
                                // LEFT COLUMN: Email + Password (or 2FA)
                                self.render_login_left_column(&mut cols[0]);
                                // RIGHT COLUMN: QR Code Remote Auth v2
                                self.render_login_qr_column(&mut cols[1]);
                            });
                        });
                });
            });
    }

    /// Renders the left column of the login card (Email/Password, 2FA, and optional Token fallback).
    fn render_login_left_column(&mut self, ui: &mut egui::Ui) {
        ui.heading(
            RichText::new("Chào mừng trở lại!")
                .size(22.0)
                .strong()
                .color(Color32::WHITE),
        );
        ui.label(
            RichText::new("Discord Lite — thuần Rust, siêu nhẹ")
                .size(12.5)
                .color(TEXT_MUTED),
        );
        ui.add_space(16.0);

        if let ConnectionState::AwaitingMfa { ticket } = self.state.clone() {
            ui.label(RichText::new("Nhập mã xác thực 2 bước (6 chữ số):").strong());
            ui.add_space(6.0);
            let resp = ui.add(
                egui::TextEdit::singleline(&mut self.mfa_code_input)
                    .hint_text("123456")
                    .desired_width(300.0),
            );
            let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            ui.add_space(12.0);
            let btn = egui::Button::new(RichText::new("Xác nhận 2FA").color(Color32::WHITE).strong())
                .fill(BLURPLE)
                .min_size(Vec2::new(300.0, 34.0));
            if ui.add(btn).clicked() || enter {
                self.trigger_mfa_submit(ticket);
            }
            ui.add_space(8.0);
            if ui.link("Quay lại đăng nhập").clicked() {
                self.state = ConnectionState::LoggedOut;
                self.last_error = None;
            }
        } else {
            let is_busy = matches!(self.state, ConnectionState::Connecting(_));

            ui.label(RichText::new("EMAIL HOẶC SỐ ĐIỆN THOẠI").size(11.0).color(TEXT_MUTED));
            ui.add_space(4.0);
            ui.add_enabled(
                !is_busy,
                egui::TextEdit::singleline(&mut self.email_input)
                    .hint_text("email@example.com")
                    .desired_width(310.0),
            );
            ui.add_space(12.0);

            ui.label(RichText::new("MẬT KHẨU").size(11.0).color(TEXT_MUTED));
            ui.add_space(4.0);
            let pass_resp = ui.add_enabled(
                !is_busy,
                egui::TextEdit::singleline(&mut self.password_input)
                    .password(true)
                    .hint_text("••••••••")
                    .desired_width(310.0),
            );
            let enter_login =
                pass_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            ui.add_space(16.0);

            let btn = egui::Button::new(
                RichText::new(if is_busy {
                    "Đang đăng nhập..."
                } else {
                    "Đăng nhập"
                })
                .color(Color32::WHITE)
                .strong(),
            )
            .fill(BLURPLE)
            .min_size(Vec2::new(310.0, 36.0));

            if (ui.add_enabled(!is_busy, btn).clicked() || enter_login) && !is_busy {
                self.trigger_password_login();
            }

            ui.add_space(10.0);
            if ui
                .link(if self.show_token_fallback {
                    "Ẩn đăng nhập bằng Token"
                } else {
                    "Đăng nhập bằng Token (dự phòng)"
                })
                .clicked()
            {
                self.show_token_fallback = !self.show_token_fallback;
            }

            if self.show_token_fallback {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.add_enabled(
                        !is_busy,
                        egui::TextEdit::singleline(&mut self.token_input)
                            .password(true)
                            .hint_text("Dán token...")
                            .desired_width(220.0),
                    );
                    if ui.add_enabled(!is_busy, egui::Button::new("Vào")).clicked() {
                        self.last_error = None;
                        self.state = ConnectionState::Connecting("Đang kết nối...".to_string());
                        self.worker.send(NetCommand::Connect {
                            token: self.token_input.clone(),
                        });
                    }
                });
            }
        }

        if let ConnectionState::Connecting(ref status) = self.state {
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new(status).color(TEXT_MUTED));
            });
        }

        if let Some(ref err) = self.last_error {
            ui.add_space(10.0);
            ui.label(RichText::new(err).color(TEXT_ERROR));
        }
    }

    /// Renders the right column of the login card: crisp vector QR code for Discord mobile scan.
    fn render_login_qr_column(&mut self, ui: &mut egui::Ui) {
        ui.vertical_centered(|ui| {
            ui.add_space(6.0);
            match &self.qr_state {
                QrState::Loading => {
                    ui.add_space(60.0);
                    ui.spinner();
                    ui.add_space(8.0);
                    ui.label(RichText::new("Đang tạo mã QR...").color(TEXT_MUTED));
                }
                QrState::Ready { width, modules } => {
                    draw_qr_matrix(ui, *width, modules, 184.0);
                    ui.add_space(12.0);
                    ui.label(
                        RichText::new("Đăng nhập bằng Mã QR")
                            .size(16.0)
                            .strong()
                            .color(Color32::WHITE),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("Mở app Discord trên điện thoại → Cài đặt → Quét mã QR")
                            .size(12.0)
                            .color(TEXT_MUTED),
                    );
                }
                QrState::Scanned { username } => {
                    ui.add_space(50.0);
                    ui.label(
                        RichText::new(format!("Đã quét mã ({username})!"))
                            .size(16.0)
                            .strong()
                            .color(TEXT_SUCCESS),
                    );
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new("Hãy bấm \"Có, đăng nhập tôi\" trên điện thoại.")
                            .color(TEXT_MUTED),
                    );
                    ui.add_space(10.0);
                    ui.spinner();
                }
                QrState::Error(err) => {
                    ui.add_space(40.0);
                    ui.label(RichText::new(err).color(TEXT_ERROR));
                    ui.add_space(10.0);
                    if ui.button("Tạo lại mã QR").clicked() {
                        self.qr_state = QrState::Loading;
                        self.worker.send(NetCommand::StartQrLogin);
                    }
                }
            }

            if matches!(self.qr_state, QrState::Ready { .. }) {
                ui.add_space(8.0);
                if ui.small_button("Tạo lại mã QR").clicked() {
                    self.qr_state = QrState::Loading;
                    self.worker.send(NetCommand::StartQrLogin);
                }
            }
        });
    }

    /// Renders the 3-column Discord chat interface after `READY`.
    fn render_chat_workspace(&mut self, ui: &mut egui::Ui) {
        // Column 1: Leftmost Server / DM Rail
        egui::Panel::left("servers_panel")
            .exact_size(150.0)
            .resizable(false)
            .frame(egui::Frame::NONE.fill(BG_SERVERS).inner_margin(egui::Margin::same(8)))
            .show(ui, |ui| {
                let dm_selected = self.active_view == ActiveView::DirectMessages;
                let dm_btn = egui::Button::new(
                    RichText::new(format!("Tin nhắn (DM) ({})", self.dms.len()))
                        .color(Color32::WHITE),
                )
                .fill(if dm_selected { BLURPLE } else { BG_CHANNELS })
                .min_size(Vec2::new(134.0, 32.0));

                if ui.add(dm_btn).clicked() {
                    self.active_view = ActiveView::DirectMessages;
                }

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(4.0);
                ui.label(RichText::new("MÁY CHỦ").size(11.0).color(TEXT_MUTED));
                ui.add_space(4.0);

                egui::ScrollArea::vertical().id_salt("guilds_scroll").show(ui, |ui| {
                    let mut clicked_guild: Option<(String, bool)> = None;
                    for g in &self.guilds {
                        let is_selected = self.active_view == ActiveView::Guild(g.id.clone());
                        if ui.selectable_label(is_selected, &g.name).clicked() {
                            clicked_guild = Some((g.id.clone(), g.channels.is_empty()));
                        }
                    }
                    if let Some((gid, needs_fetch)) = clicked_guild {
                        self.active_view = ActiveView::Guild(gid.clone());
                        if needs_fetch {
                            self.worker.send(NetCommand::LoadChannels { guild_id: gid });
                        }
                    }
                });
            });

        // Column 2: Channels / DM list + User Footer
        egui::Panel::left("channels_panel")
            .exact_size(210.0)
            .resizable(true)
            .frame(egui::Frame::NONE.fill(BG_CHANNELS).inner_margin(egui::Margin::same(10)))
            .show(ui, |ui| {
                let header = match &self.active_view {
                    ActiveView::DirectMessages => "Tin nhắn trực tiếp".to_string(),
                    ActiveView::Guild(gid) => self
                        .guilds
                        .iter()
                        .find(|g| &g.id == gid)
                        .map(|g| g.name.clone())
                        .unwrap_or_else(|| "Máy chủ".to_string()),
                };
                ui.heading(RichText::new(header).size(15.0).color(Color32::WHITE));
                ui.separator();

                let mut chosen: Option<(String, String)> = None;
                let mut join_voice: Option<(Option<String>, String, String)> = None;
                let footer_reserve = if self.voice_channel_name.is_some() {
                    158.0
                } else {
                    48.0
                };

                egui::ScrollArea::vertical()
                    .id_salt("channels_scroll")
                    .max_height((ui.available_height() - footer_reserve).max(80.0))
                    .show(ui, |ui| match &self.active_view {
                        ActiveView::DirectMessages => {
                            if self.dms.is_empty() {
                                ui.label(RichText::new("Không có hội thoại DM.").color(TEXT_MUTED));
                            }
                            for dm in &self.dms {
                                let selected =
                                    self.selected_channel_id.as_deref() == Some(dm.id.as_str());
                                if ui.selectable_label(selected, format!("@ {}", dm.name)).clicked()
                                {
                                    chosen = Some((dm.id.clone(), format!("@ {}", dm.name)));
                                }
                            }
                        }
                        ActiveView::Guild(gid) => {
                            if let Some(g) = self.guilds.iter().find(|g| &g.id == gid) {
                                if g.channels.is_empty() {
                                    ui.label(
                                        RichText::new("Đang tải danh sách kênh...").color(TEXT_MUTED),
                                    );
                                }
                                for ch in &g.channels {
                                    if ch.is_voice {
                                        let in_this_voice = self.voice_channel_name.as_deref()
                                            == Some(ch.name.as_str());
                                        let label = RichText::new(format!("🔊 {}", ch.name)).color(
                                            if in_this_voice {
                                                TEXT_SUCCESS
                                            } else {
                                                Color32::from_rgb(181, 186, 193)
                                            },
                                        );
                                        if ui.selectable_label(in_this_voice, label).clicked() {
                                            join_voice = Some((
                                                Some(gid.clone()),
                                                ch.id.clone(),
                                                ch.name.clone(),
                                            ));
                                        }
                                    } else {
                                        let selected = self.selected_channel_id.as_deref()
                                            == Some(ch.id.as_str());
                                        if ui
                                            .selectable_label(selected, format!("# {}", ch.name))
                                            .clicked()
                                        {
                                            chosen =
                                                Some((ch.id.clone(), format!("# {}", ch.name)));
                                        }
                                    }
                                }
                            }
                        }
                    });

                if let Some((cid, cname)) = chosen {
                    self.select_channel(cid, cname);
                }
                if let Some((gid, cid, cname)) = join_voice {
                    self.worker.send(NetCommand::JoinVoice {
                        guild_id: gid,
                        channel_id: cid,
                        channel_name: cname,
                    });
                }

                ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&self.username).strong().color(Color32::WHITE));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("Đăng xuất").clicked() {
                                self.worker.send(NetCommand::Logout);
                                self.state = ConnectionState::LoggedOut;
                                self.qr_state = QrState::Loading;
                                self.voice_channel_name = None;
                                self.last_error = None;
                            }
                        });
                    });
                    ui.separator();

                    // Active Voice Call + Screen Share Control Panel
                    if let Some(ref v_name) = self.voice_channel_name.clone() {
                        ui.horizontal(|ui| {
                            let share_lbl = if self.screen_sharing {
                                "⏹ Dừng share"
                            } else {
                                "🖥 Share màn hình"
                            };
                            let share_color = if self.screen_sharing {
                                TEXT_ERROR
                            } else {
                                BLURPLE
                            };
                            if ui
                                .add(
                                    egui::Button::new(RichText::new(share_lbl).color(Color32::WHITE))
                                        .fill(share_color)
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
                                    .width(88.0)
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
                            ui.label(
                                RichText::new(&self.screen_share_status)
                                    .size(11.0)
                                    .color(if self.screen_sharing {
                                        Color32::from_rgb(0, 168, 252)
                                    } else {
                                        TEXT_MUTED
                                    }),
                            );
                        }
                        ui.horizontal(|ui| {
                            let mute_lbl = if self.voice_muted {
                                "Bật Mic"
                            } else {
                                "Tắt Mic"
                            };
                            if ui.small_button(mute_lbl).clicked() {
                                self.voice_muted = !self.voice_muted;
                                self.worker.send(NetCommand::SetMute(self.voice_muted));
                            }
                            let deaf_lbl = if self.voice_deafened {
                                "Bật Loa"
                            } else {
                                "Tắt Loa"
                            };
                            if ui.small_button(deaf_lbl).clicked() {
                                self.voice_deafened = !self.voice_deafened;
                                self.worker.send(NetCommand::SetDeafen(self.voice_deafened));
                            }
                            if ui
                                .add(
                                    egui::Button::new(RichText::new("Ngắt").color(Color32::WHITE))
                                        .fill(TEXT_ERROR)
                                        .small(),
                                )
                                .clicked()
                            {
                                self.worker.send(NetCommand::LeaveVoice);
                            }
                        });
                        let badge = if self.voice_dave_active {
                            format!("{} [DAVE E2EE]", self.voice_status)
                        } else {
                            self.voice_status.clone()
                        };
                        ui.label(RichText::new(badge).size(11.0).color(TEXT_SUCCESS));
                        ui.label(RichText::new(format!("🔊 {v_name}")).strong().color(Color32::WHITE));
                        ui.separator();
                    }
                });
            });

        // Column 3: Main Chat Area
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(BG_CHAT).inner_margin(egui::Margin::same(12)))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let title = if self.selected_channel_name.is_empty() {
                        "Chọn một kênh hoặc DM ở bên trái".to_string()
                    } else {
                        self.selected_channel_name.clone()
                    };
                    ui.heading(RichText::new(title).size(16.0).color(Color32::WHITE));
                    if let Some(cid) = self.selected_channel_id.clone() {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("Tải lại").clicked() {
                                self.worker.send(NetCommand::LoadMessages {
                                    channel_id: cid.clone(),
                                });
                            }
                            if self.active_view == ActiveView::DirectMessages
                                && ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new("📞 Gọi thoại").color(Color32::WHITE),
                                        )
                                        .fill(TEXT_SUCCESS),
                                    )
                                    .clicked()
                            {
                                self.worker.send(NetCommand::JoinVoice {
                                    guild_id: None,
                                    channel_id: cid,
                                    channel_name: self.selected_channel_name.clone(),
                                });
                            }
                        });
                    }
                });
                ui.separator();

                if let Some(ref err) = self.last_error {
                    ui.label(RichText::new(err).color(TEXT_ERROR));
                    ui.add_space(4.0);
                }

                let input_height = 54.0;
                let scroll_height = (ui.available_height() - input_height).max(80.0);

                egui::ScrollArea::vertical()
                    .id_salt("messages_scroll")
                    .max_height(scroll_height)
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        if let Some(ref cid) = self.selected_channel_id {
                            if let Some(msgs) = self.messages_by_channel.get(cid) {
                                if msgs.is_empty() {
                                    ui.label(
                                        RichText::new("Chưa có tin nhắn nào trong kênh này.")
                                            .color(TEXT_MUTED),
                                    );
                                }
                                for m in msgs {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label(
                                            RichText::new(&m.author_name)
                                                .strong()
                                                .color(Color32::from_rgb(242, 243, 245)),
                                        );
                                        ui.label(
                                            RichText::new(&m.timestamp)
                                                .size(11.0)
                                                .color(TEXT_MUTED),
                                        );
                                    });
                                    if !m.content.is_empty() {
                                        ui.label(
                                            RichText::new(&m.content)
                                                .color(Color32::from_rgb(219, 222, 225)),
                                        );
                                    }
                                    for att in &m.attachments {
                                        ui.label(
                                            RichText::new(format!("[Đính kèm] {att}"))
                                                .size(12.0)
                                                .color(Color32::from_rgb(0, 168, 252)),
                                        );
                                    }
                                    ui.add_space(6.0);
                                }
                            } else {
                                ui.label(RichText::new("Đang tải tin nhắn...").color(TEXT_MUTED));
                            }
                        } else {
                            ui.add_space(20.0);
                            ui.label(
                                RichText::new("Hãy chọn một hội thoại DM hoặc kênh chat bên trái để bắt đầu.")
                                    .color(TEXT_MUTED),
                            );
                        }

                        if self.scroll_to_bottom {
                            ui.scroll_to_cursor(Some(egui::Align::BOTTOM));
                            self.scroll_to_bottom = false;
                        }
                    });

                ui.add_space(6.0);

                let has_channel = self.selected_channel_id.is_some();
                ui.horizontal(|ui| {
                    let edit = egui::TextEdit::singleline(&mut self.draft_message)
                        .hint_text(if has_channel {
                            "Nhập tin nhắn... (nhấn Enter để gửi)"
                        } else {
                            "Chọn kênh để nhắn tin"
                        })
                        .desired_width((ui.available_width() - 80.0).max(120.0));

                    let resp = ui.add_enabled(has_channel, edit);
                    let enter_send =
                        resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));

                    let send_clicked = ui
                        .add_enabled(
                            has_channel && !self.draft_message.trim().is_empty(),
                            egui::Button::new(RichText::new("Gửi").color(Color32::WHITE))
                                .fill(BLURPLE)
                                .min_size(Vec2::new(64.0, 28.0)),
                        )
                        .clicked();

                    if send_clicked || enter_send {
                        self.send_draft();
                        resp.request_focus();
                    }
                });
            });
    }
}

impl eframe::App for DiscordLiteApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.process_events();

        match self.state {
            ConnectionState::LoggedOut
            | ConnectionState::Connecting(_)
            | ConnectionState::AwaitingMfa { .. } => {
                self.render_login(ui);
            }
            ConnectionState::Connected => {
                self.render_chat_workspace(ui);
            }
        }
    }
}

/// Draws a pixel-crisp QR code directly on `egui::Painter` with a 3-module white quiet zone.
fn draw_qr_matrix(ui: &mut egui::Ui, width: usize, modules: &[bool], display_size: f32) {
    if width == 0 || modules.len() < width * width {
        return;
    }
    let quiet = 3usize;
    let total_cells = width + quiet * 2;
    let cell_px = (display_size / total_cells as f32).floor().max(2.0);
    let exact_size = cell_px * total_cells as f32;

    let (rect, _resp) = ui.allocate_exact_size(Vec2::splat(exact_size), egui::Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(8), Color32::WHITE);

    for row in 0..width {
        for col in 0..width {
            if modules[row * width + col] {
                let x = rect.min.x + (col + quiet) as f32 * cell_px;
                let y = rect.min.y + (row + quiet) as f32 * cell_px;
                let cell_rect = Rect::from_min_size(Pos2::new(x, y), Vec2::splat(cell_px));
                painter.rect_filled(cell_rect, CornerRadius::ZERO, Color32::BLACK);
            }
        }
    }
}

/// Applies Discord's dark color palette to `egui`.
fn apply_discord_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = BG_CHAT;
    visuals.window_fill = BG_CHANNELS;
    visuals.extreme_bg_color = BG_SERVERS;
    visuals.selection.bg_fill = BLURPLE;
    ctx.set_visuals(visuals);
}
