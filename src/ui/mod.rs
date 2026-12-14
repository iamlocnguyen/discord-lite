mod chat;
mod composer;
mod members;
mod modals;
mod rail;
mod sidebar;
mod theme;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, CornerRadius, Key, Modifiers, Pos2, Rect, RichText, Vec2};
use qrcode::{Color as QrColor, QrCode};

use crate::audio::{AudioDeviceInventory, list_audio_devices};
use crate::markdown::{MdNode, parse_markdown};
use crate::models::{
    ChannelReadState, ChannelSummary, ChatMessage, DmCallInfo, EmojiKey, FriendInfo,
    GuildMuteSettings, GuildRole, GuildSummary, LocalUserSettings, MAX_CACHED_MESSAGES,
    MAX_MESSAGE_LEN, MAX_UPLOAD_BYTES, MemberInfo, MessagePatch, MessageReaction, NetCommand,
    NetEvent, OpId, PresenceStatus, ScreenShareQuality, UserProfileSummary, VoiceParticipant,
    highest_role_color, parse_snowflake_u64, sanitize_audio_gain, sanitize_noise_gate,
};
use crate::updater::{CURRENT_VERSION, ReleaseUpdateInfo};
use crate::win_shell;
use crate::worker::WorkerHandle;

use theme::{
    BG_CHAT, BLURPLE, TEXT_ERROR, TEXT_MUTED, TEXT_PRIMARY, TEXT_SUCCESS, apply_discord_theme,
};

pub(super) const QUICK_EMOJIS: [&str; 16] = [
    "👍", "❤️", "😂", "🔥", "🎉", "😮", "😢", "🙏", "✅", "👀", "💯", "🚀", "🤔", "👏", "😎", "✨",
];

#[derive(Debug, Clone, PartialEq, Eq)]
enum ConnectionState {
    LoggedOut,
    Connecting(String),
    AwaitingMfa { ticket: String },
    Connected,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum QrState {
    Loading,
    Ready { width: usize, modules: Vec<bool> },
    Scanned { username: String },
    Error(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ActiveView {
    DirectMessages,
    Guild(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum FriendsTab {
    #[default]
    Online,
    All,
    Pending,
    Blocked,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) enum ComposerMode {
    #[default]
    Normal,
    Reply {
        message_id: String,
        author_name: String,
        snippet: String,
    },
    Edit {
        message_id: String,
    },
}

#[derive(Default, Clone)]
struct ChannelDraft {
    text: String,
    mode: ComposerMode,
    attachments: Vec<PathBuf>,
}

/// Outgoing message snapshot kept until `MessageSent`/`SendMessageFailed` so failed sends
/// can roll back safely without overwriting newer drafts.
#[derive(Clone)]
pub(super) struct PendingSendBackup {
    pub op_id: OpId,
    pub channel_id: String,
    pub content: String,
    pub mode: ComposerMode,
    pub attachment_paths: Vec<PathBuf>,
    pub draft_revision: u64,
    pub is_thread: bool,
}

#[derive(Default)]
pub(super) struct ChannelWindow {
    pub messages: Vec<ChatMessage>,
    pub parsed_md: HashMap<String, Vec<MdNode>>,
    pub has_more: bool,
    pub has_newer: bool,
    pub loading_older: bool,
}

pub(super) struct ScrollAnchor {
    pub channel_id: String,
    pub message_id: String,
    pub old_y: f32,
}

#[derive(Default)]
pub(super) struct QuickSwitcherState {
    pub open: bool,
    pub query: String,
    pub selected_idx: usize,
}

pub(super) struct QuickSwitchItem {
    pub guild_id: Option<String>,
    pub channel_id: String,
    pub label: String,
    pub subtitle: String,
    pub is_voice: bool,
}

/// Mutually exclusive right-hand drawer inside the central chat pane (`DEC-015`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) enum RightDrawer {
    #[default]
    None,
    Pins,
    Search,
    Thread(String),
    MentionsInbox,
}

pub(super) enum ChatRowAction {
    Reply {
        message_id: String,
        author_name: String,
        snippet: String,
    },
    StartEdit {
        message_id: String,
        content: String,
    },
    Delete {
        message_id: String,
    },
    TogglePin {
        message_id: String,
        pin: bool,
    },
    ToggleReaction {
        message_id: String,
        emoji: EmojiKey,
        add: bool,
    },
    OpenReactionPicker {
        message_id: String,
    },
    OpenProfile {
        user_id: String,
        display_name: String,
    },
    StartThread {
        message_id: String,
        default_name: String,
    },
    JumpChannel {
        channel_id: String,
    },
    CopyText(String),
}

/// Top-level `eframe::App` implementing the Discord Web-faithful 4-column desktop UI
/// (72px morphing rail -> 240px channels/DMs & #232428 docks -> grouped chat -> 240px members).
pub struct DiscordLiteApp {
    worker: WorkerHandle,
    demo_mode: bool,
    has_bold_font: bool,
    state: ConnectionState,
    email_input: String,
    password_input: String,
    mfa_code_input: String,
    show_token_fallback: bool,
    token_input: String,
    qr_state: QrState,
    self_user_id: String,
    username: String,
    guilds: Vec<GuildSummary>,
    dms: Vec<ChannelSummary>,
    friends: Vec<FriendInfo>,
    active_view: ActiveView,
    dm_home_active: bool,
    friends_tab: FriendsTab,
    friends_filter: String,
    selected_channel_id: Option<String>,
    selected_channel_name: String,
    next_op_id: OpId,
    active_fetch_op: Option<OpId>,
    active_older_op: Option<OpId>,
    active_pins_op: Option<OpId>,
    active_search_op: Option<OpId>,
    channel_windows: HashMap<String, ChannelWindow>,
    pins_by_channel: HashMap<String, Vec<ChatMessage>>,
    right_drawer: RightDrawer,
    thread_draft: String,
    thread_ime_composing: bool,
    thread_fetch_op: Option<OpId>,
    thread_create_modal: Option<(String, String, String)>,
    search_query: String,
    search_active_query: String,
    search_results: Vec<ChatMessage>,
    search_total: u32,
    search_loading: bool,
    scroll_anchor: Option<ScrollAnchor>,
    pending_scroll_offset: Option<f32>,
    near_bottom: bool,
    unseen_new_count: u32,
    scroll_to_bottom: bool,
    highlighted_message_id: Option<String>,
    hovered_toolbar: Option<(String, Rect)>,
    draft_message: String,
    draft_revision: u64,
    drafts_by_channel: HashMap<String, ChannelDraft>,
    pending_sends: HashMap<OpId, PendingSendBackup>,
    failed_send_backup: Option<PendingSendBackup>,
    composer_mode: ComposerMode,
    staged_attachments: Vec<PathBuf>,
    file_picker_rx: Option<(String, Receiver<Option<PathBuf>>)>,
    show_emoji_picker: bool,
    autocomplete_idx: usize,
    reaction_picker_target: Option<String>,
    revealed_spoilers: HashSet<(String, usize)>,
    ime_composing: bool,
    collapsed_categories: HashSet<String>,
    last_channel_by_guild: HashMap<String, String>,
    read_states: HashMap<String, ChannelReadState>,
    guild_settings: HashMap<String, GuildMuteSettings>,
    locked_unread_marker: HashMap<String, String>,
    last_message_ids: HashMap<String, String>,
    pending_ack: Option<(String, String, Instant)>,
    typing_by_channel: HashMap<String, Vec<(String, String, Instant)>>,
    voice_participants: HashMap<String, Vec<VoiceParticipant>>,
    speaking_users: HashSet<String>,
    dm_calls: HashMap<String, DmCallInfo>,
    declined_dm_calls: HashSet<(String, Option<String>)>,
    members_by_guild: HashMap<String, Vec<MemberInfo>>,
    show_members_panel: bool,
    profile_popover: Option<UserProfileSummary>,
    profile_fetch_op: Option<OpId>,
    add_friend_input: String,
    group_dm_modal_open: bool,
    group_dm_name: String,
    group_dm_selected: HashSet<String>,
    quick_switcher: QuickSwitcherState,
    settings_open: bool,
    settings_tab: usize,
    topic_modal_open: bool,
    user_settings: LocalUserSettings,
    audio_inventory: AudioDeviceInventory,
    mic_testing: bool,
    mic_test_level: f32,
    last_title_mentions: u32,
    voice_channel_id: Option<String>,
    voice_channel_name: Option<String>,
    voice_status: String,
    voice_dave_active: bool,
    voice_muted: bool,
    voice_deafened: bool,
    screen_sharing: bool,
    screen_share_quality: ScreenShareQuality,
    screen_share_status: String,
    update_checking: bool,
    update_downloading_pct: Option<u8>,
    available_update: Option<ReleaseUpdateInfo>,
    dismissed_update_version: Option<String>,
    update_status_msg: Option<(bool, String)>,
    last_error: Option<String>,
}

impl DiscordLiteApp {
    /// Initializes the native app state, applies the Discord Web dark theme, loads local
    /// non-sensitive UI preferences, and spawns the background `tokio` worker.
    pub fn new(cc: &eframe::CreationContext<'_>, demo_mode: bool, has_bold_font: bool) -> Self {
        apply_discord_theme(&cc.egui_ctx);
        let mut user_settings = load_local_settings();
        if !demo_mode && win_shell::ensure_desktop_shortcut_on_first_run(&mut user_settings.desktop_shortcut_created) {
            save_local_settings(&user_settings);
        }
        let worker = WorkerHandle::spawn(cc.egui_ctx.clone(), demo_mode);
        if !demo_mode {
            worker.send(NetCommand::CheckForUpdates { manual: false });
        }
        worker.send(NetCommand::SetAudioTuning {
            output_gain: user_settings.output_gain,
            mic_gain: user_settings.mic_gain,
            noise_gate: user_settings.noise_gate,
        });
        if !demo_mode {
            if user_settings.preferred_status != PresenceStatus::Online
                || !user_settings.custom_status.is_empty()
            {
                worker.send(NetCommand::SetPresence {
                    status: user_settings.preferred_status,
                    custom_status: user_settings.custom_status.clone(),
                });
            }
            if user_settings.input_device.is_some() || user_settings.output_device.is_some() {
                worker.send(NetCommand::SetAudioDevices {
                    input_device: user_settings.input_device.clone(),
                    output_device: user_settings.output_device.clone(),
                });
            }
        }

        Self {
            worker,
            demo_mode,
            has_bold_font,
            state: ConnectionState::LoggedOut,
            email_input: String::new(),
            password_input: String::new(),
            mfa_code_input: String::new(),
            show_token_fallback: false,
            token_input: String::new(),
            qr_state: QrState::Loading,
            self_user_id: String::new(),
            username: String::new(),
            guilds: Vec::new(),
            dms: Vec::new(),
            friends: Vec::new(),
            active_view: ActiveView::DirectMessages,
            dm_home_active: false,
            friends_tab: FriendsTab::Online,
            friends_filter: String::new(),
            selected_channel_id: None,
            selected_channel_name: String::new(),
            next_op_id: 1,
            active_fetch_op: None,
            active_older_op: None,
            active_pins_op: None,
            active_search_op: None,
            channel_windows: HashMap::new(),
            pins_by_channel: HashMap::new(),
            right_drawer: RightDrawer::None,
            thread_draft: String::new(),
            thread_ime_composing: false,
            thread_fetch_op: None,
            thread_create_modal: None,
            search_query: String::new(),
            search_active_query: String::new(),
            search_results: Vec::new(),
            search_total: 0,
            search_loading: false,
            scroll_anchor: None,
            pending_scroll_offset: None,
            near_bottom: true,
            unseen_new_count: 0,
            scroll_to_bottom: false,
            highlighted_message_id: None,
            hovered_toolbar: None,
            draft_message: String::new(),
            draft_revision: 0,
            drafts_by_channel: HashMap::new(),
            pending_sends: HashMap::new(),
            failed_send_backup: None,
            composer_mode: ComposerMode::Normal,
            staged_attachments: Vec::new(),
            file_picker_rx: None,
            show_emoji_picker: false,
            autocomplete_idx: 0,
            reaction_picker_target: None,
            revealed_spoilers: HashSet::new(),
            ime_composing: false,
            collapsed_categories: HashSet::new(),
            last_channel_by_guild: HashMap::new(),
            read_states: HashMap::new(),
            guild_settings: HashMap::new(),
            locked_unread_marker: HashMap::new(),
            last_message_ids: HashMap::new(),
            pending_ack: None,
            typing_by_channel: HashMap::new(),
            voice_participants: HashMap::new(),
            speaking_users: HashSet::new(),
            dm_calls: HashMap::new(),
            declined_dm_calls: HashSet::new(),
            members_by_guild: HashMap::new(),
            show_members_panel: true,
            profile_popover: None,
            profile_fetch_op: None,
            add_friend_input: String::new(),
            group_dm_modal_open: false,
            group_dm_name: String::new(),
            group_dm_selected: HashSet::new(),
            quick_switcher: QuickSwitcherState::default(),
            settings_open: false,
            settings_tab: 0,
            topic_modal_open: false,
            user_settings,
            audio_inventory: list_audio_devices(),
            mic_testing: false,
            mic_test_level: 0.0,
            last_title_mentions: 0,
            voice_channel_id: None,
            voice_channel_name: None,
            voice_status: String::new(),
            voice_dave_active: false,
            voice_muted: false,
            voice_deafened: false,
            screen_sharing: false,
            screen_share_quality: ScreenShareQuality::FullHd1080p30,
            screen_share_status: String::new(),
            update_checking: !demo_mode,
            update_downloading_pct: None,
            available_update: None,
            dismissed_update_version: None,
            update_status_msg: None,
            last_error: None,
        }
    }

    pub(super) fn alloc_op_id(&mut self) -> OpId {
        let id = self.next_op_id;
        self.next_op_id = self.next_op_id.wrapping_add(1).max(1);
        id
    }

    /// Joins a guild voice channel or DM call while recording the active `voice_channel_id` for UI sync.
    pub(super) fn join_voice_channel(
        &mut self,
        guild_id: Option<String>,
        channel_id: String,
        channel_name: String,
    ) {
        if self.voice_channel_id.as_deref() == Some(channel_id.as_str()) {
            return;
        }
        // Enforces the single WASAPI input stream invariant if Settings Mic Test was running.
        self.mic_testing = false;
        self.mic_test_level = 0.0;
        self.declined_dm_calls
            .retain(|(cid, _)| cid != &channel_id);
        self.voice_channel_id = Some(channel_id.clone());
        self.worker.send(NetCommand::JoinVoice {
            guild_id,
            channel_id,
            channel_name,
        });
    }

    /// Returns the active incoming ringing DM/group call for `self_user_id` unless the user is
    /// already connected to that call or explicitly declined this ring instance.
    pub(super) fn active_incoming_dm_call(&self) -> Option<&DmCallInfo> {
        if self.self_user_id.is_empty() {
            return None;
        }
        self.dm_calls.values().find(|call| {
            self.voice_channel_id.as_deref() != Some(call.channel_id.as_str())
                && call
                    .ringing_user_ids
                    .iter()
                    .any(|uid| uid == &self.self_user_id)
                && !self
                    .declined_dm_calls
                    .contains(&(call.channel_id.clone(), call.message_id.clone()))
        })
    }

    /// Declines an incoming DM call: suppresses local banner immediately and notifies Discord REST.
    pub(super) fn decline_dm_call(&mut self, channel_id: String, message_id: Option<String>) {
        self.declined_dm_calls
            .insert((channel_id.clone(), message_id));
        if let Some(call) = self.dm_calls.get_mut(&channel_id) {
            call.ringing_user_ids.retain(|id| id != &self.self_user_id);
        }
        self.worker.send(NetCommand::DeclineDmCall { channel_id });
    }

    /// Switches view and selects a channel referenced by `#channel` mention clicks or call actions.
    pub(super) fn jump_to_channel(&mut self, channel_id: &str) {
        for g in &self.guilds {
            if let Some(ch) = g
                .channels
                .iter()
                .find(|c| c.id == channel_id && !c.is_category)
            {
                let gid = g.id.clone();
                let cid = ch.id.clone();
                let cname = ch.name.clone();
                if ch.is_voice {
                    self.join_voice_channel(Some(gid), cid, cname);
                } else {
                    self.active_view = ActiveView::Guild(gid);
                    self.dm_home_active = false;
                    self.select_channel(cid, cname);
                }
                return;
            }
        }
        if let Some(dm) = self.dms.iter().find(|c| c.id == channel_id) {
            let cid = dm.id.clone();
            let cname = dm.name.clone();
            self.active_view = ActiveView::DirectMessages;
            self.dm_home_active = false;
            self.select_channel(cid, cname);
            return;
        }
        self.last_error = Some("Không tìm thấy kênh được nhắc tới trong phiên hiện tại.".to_string());
    }

    /// Restores `failed_send_backup` on explicit user request when auto-rollback was skipped to
    /// protect newer text or channel navigation.
    pub(super) fn restore_failed_send_backup(&mut self) {
        let Some(backup) = self.failed_send_backup.take() else {
            return;
        };
        if backup.is_thread {
            self.right_drawer = RightDrawer::Thread(backup.channel_id);
            self.thread_draft = backup.content;
        } else {
            if self.selected_channel_id.as_deref() != Some(backup.channel_id.as_str()) {
                self.jump_to_channel(&backup.channel_id);
            }
            self.draft_message = backup.content;
            self.composer_mode = backup.mode;
            self.staged_attachments = backup.attachment_paths;
            self.draft_revision = self.draft_revision.wrapping_add(1);
        }
        self.last_error = None;
    }

    fn process_events(&mut self, ctx: &egui::Context) {
        if let Some((target_cid, rx)) = &self.file_picker_rx
            && let Ok(maybe_path) = rx.try_recv()
        {
            let target = target_cid.clone();
            self.file_picker_rx = None;
            if let Some(path) = maybe_path
                && self.selected_channel_id.as_deref() == Some(target.as_str())
            {
                self.try_stage_file(path);
            }
        }

        let now = Instant::now();
        for list in self.typing_by_channel.values_mut() {
            list.retain(|(_, _, t)| now.duration_since(*t) < Duration::from_secs(9));
        }

        if let Some((cid, mid, due)) = &self.pending_ack
            && now >= *due
        {
            let focused = ctx.input(|i| i.focused);
            if focused && self.selected_channel_id.as_deref() == Some(cid.as_str()) && self.near_bottom
            {
                self.worker.send(NetCommand::AckMessage {
                    channel_id: cid.clone(),
                    message_id: mid.clone(),
                });
            }
            self.pending_ack = None;
        }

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
                NetEvent::QrLoading => self.qr_state = QrState::Loading,
                NetEvent::QrReady { url } => match QrCode::new(url.as_bytes()) {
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
                },
                NetEvent::QrScanned { username } => {
                    self.qr_state = QrState::Scanned { username };
                }
                NetEvent::QrError(err) => self.qr_state = QrState::Error(err),
                NetEvent::Connected {
                    user_id,
                    username,
                    guilds,
                    dms,
                } => {
                    self.self_user_id = user_id;
                    self.username = username;
                    self.guilds = guilds;
                    self.dms = dms;
                    self.password_input.clear();
                    self.mfa_code_input.clear();
                    self.token_input.clear();
                    self.state = ConnectionState::Connected;
                    self.last_error = None;

                    if let Some(cid) = self.selected_channel_id.clone() {
                        let op_id = self.alloc_op_id();
                        self.active_fetch_op = Some(op_id);
                        self.worker.send(NetCommand::LoadMessages {
                            op_id,
                            channel_id: cid,
                        });
                    } else if let Some(first) = self.guilds.first() {
                        let gid = first.id.clone();
                        let needs_fetch = first.channels.is_empty();
                        let first_text = first
                            .channels
                            .iter()
                            .find(|c| !c.is_voice && !c.is_category)
                            .cloned();
                        self.active_view = ActiveView::Guild(gid.clone());
                        if needs_fetch {
                            self.worker.send(NetCommand::LoadChannels { guild_id: gid });
                        } else if let Some(ch) = first_text {
                            self.select_channel(ch.id, format!("# {}", ch.name));
                        }
                    } else if !self.dms.is_empty() {
                        self.active_view = ActiveView::DirectMessages;
                        let first_dm = self.dms[0].clone();
                        self.select_channel(first_dm.id, format!("@ {}", first_dm.name));
                    } else {
                        self.active_view = ActiveView::DirectMessages;
                        self.dm_home_active = true;
                    }
                }
                NetEvent::ReadStatesLoaded(states) => {
                    for st in states {
                        self.read_states.insert(st.channel_id.clone(), st);
                    }
                }
                NetEvent::RelationshipsLoaded(friends) => {
                    self.friends = friends;
                }
                NetEvent::RelationshipUpdated(friend) => {
                    if let Some(existing) =
                        self.friends.iter_mut().find(|f| f.user_id == friend.user_id)
                    {
                        *existing = friend.clone();
                    } else {
                        self.friends.push(friend.clone());
                    }
                    if let Some(ref mut pop) = self.profile_popover
                        && pop.user_id == friend.user_id
                    {
                        pop.relationship = Some(friend.relationship);
                    }
                }
                NetEvent::RelationshipRemoved { user_id } => {
                    self.friends.retain(|f| f.user_id != user_id);
                    if let Some(ref mut pop) = self.profile_popover
                        && pop.user_id == user_id
                    {
                        pop.relationship = None;
                    }
                }
                NetEvent::GuildSettingsLoaded(map) => {
                    for (gid, gs) in map {
                        self.guild_settings.insert(gid, gs);
                    }
                }
                NetEvent::GuildMutedUpdated { guild_id, muted } => {
                    self.guild_settings.entry(guild_id).or_default().muted = muted;
                }
                NetEvent::ChannelMutedUpdated {
                    guild_id,
                    channel_id,
                    muted,
                } => {
                    let entry = self.guild_settings.entry(guild_id).or_default();
                    if muted {
                        entry.muted_channels.insert(channel_id);
                    } else {
                        entry.muted_channels.remove(&channel_id);
                    }
                }
                NetEvent::GuildMarkedRead { channel_ids } => {
                    for cid in channel_ids {
                        self.locked_unread_marker.remove(&cid);
                        let last_mid = self.last_message_ids.get(&cid).cloned();
                        let st = self.read_states.entry(cid.clone()).or_insert(ChannelReadState {
                            channel_id: cid,
                            last_read_message_id: None,
                            mention_count: 0,
                        });
                        if let Some(mid) = last_mid {
                            st.last_read_message_id = Some(mid);
                        }
                        st.mention_count = 0;
                    }
                }
                NetEvent::ThreadCreated { guild_id, thread } => {
                    let target_gid = if !guild_id.is_empty() {
                        Some(guild_id)
                    } else {
                        thread
                            .parent_id
                            .as_deref()
                            .and_then(|pid| self.guild_id_of_channel(pid))
                    };
                    if let Some(gid) = target_gid
                        && let Some(g) = self.guilds.iter_mut().find(|g| g.id == gid)
                        && !g.channels.iter().any(|c| c.id == thread.id)
                    {
                        g.channels.push(thread.clone());
                    }
                    // Open the newly created thread in the right drawer if it was triggered from current channel.
                    if thread.parent_id.as_deref() == self.selected_channel_id.as_deref() {
                        self.open_thread_drawer(thread.id);
                    }
                }
                NetEvent::ThreadUpdated { guild_id, thread } => {
                    if let Some(g) = self.guilds.iter_mut().find(|g| g.id == guild_id) {
                        if let Some(existing) = g.channels.iter_mut().find(|c| c.id == thread.id) {
                            *existing = thread;
                        } else {
                            g.channels.push(thread);
                        }
                    }
                }
                NetEvent::ThreadDeleted {
                    guild_id,
                    thread_id,
                } => {
                    if let Some(g) = self.guilds.iter_mut().find(|g| g.id == guild_id) {
                        g.channels.retain(|c| c.id != thread_id);
                    }
                    if self.right_drawer == RightDrawer::Thread(thread_id.clone()) {
                        self.right_drawer = RightDrawer::None;
                    }
                }
                NetEvent::UserProfileLoaded { op_id, profile } => {
                    if self.profile_fetch_op == Some(op_id)
                        && let Some(ref mut pop) = self.profile_popover
                        && pop.user_id == profile.user_id
                        && profile.bio.is_some()
                    {
                        pop.bio = profile.bio;
                    }
                }
                NetEvent::VoiceSpeaking { user_id, speaking } => {
                    if speaking {
                        self.speaking_users.insert(user_id);
                    } else {
                        self.speaking_users.remove(&user_id);
                    }
                }
                NetEvent::DmChannelOpened(ch) => {
                    if !self.dms.iter().any(|d| d.id == ch.id) {
                        self.dms.insert(0, ch.clone());
                    }
                    self.active_view = ActiveView::DirectMessages;
                    self.dm_home_active = false;
                    self.select_channel(ch.id, format!("@ {}", ch.name));
                }
                NetEvent::VoiceStatesSnapshot(list) => {
                    self.voice_participants.clear();
                    for vp in list {
                        self.voice_participants
                            .entry(vp.channel_id.clone())
                            .or_default()
                            .push(vp);
                    }
                }
                NetEvent::MembersLoaded { guild_id, members } => {
                    self.members_by_guild.insert(guild_id, members);
                }
                NetEvent::GuildChannels { guild_id, channels } => {
                    if let Some(g) = self.guilds.iter_mut().find(|g| g.id == guild_id) {
                        // Preserve Gateway-delivered active threads when REST `/guilds/{id}/channels` refreshes.
                        let existing_threads: Vec<ChannelSummary> =
                            g.channels.iter().filter(|c| c.is_thread).cloned().collect();
                        g.channels = channels;
                        for th in existing_threads {
                            if !g.channels.iter().any(|c| c.id == th.id) {
                                g.channels.push(th);
                            }
                        }
                    }
                }
                NetEvent::ChannelTopicUpdated {
                    guild_id,
                    channel_id,
                    topic,
                } => {
                    for g in &mut self.guilds {
                        if guild_id.as_ref().is_none_or(|gid| gid == &g.id)
                            && let Some(ch) = g.channels.iter_mut().find(|c| c.id == channel_id)
                        {
                            ch.topic = topic.clone();
                        }
                    }
                }
                NetEvent::MessagesLoaded {
                    op_id,
                    channel_id,
                    mut messages,
                } => {
                    let matches_thread = self.thread_fetch_op == Some(op_id)
                        && self.right_drawer == RightDrawer::Thread(channel_id.clone());
                    let matches_main = self.active_fetch_op == Some(op_id)
                        && self.selected_channel_id.as_deref() == Some(channel_id.as_str());
                    if !matches_main && !matches_thread {
                        continue;
                    }
                    let has_more = messages.len() >= 50;
                    if messages.len() > MAX_CACHED_MESSAGES {
                        let drop_n = messages.len() - MAX_CACHED_MESSAGES;
                        messages.drain(0..drop_n);
                    }
                    if let Some(last) = messages.last() {
                        self.last_message_ids
                            .insert(channel_id.clone(), last.id.clone());
                        if matches_main {
                            self.schedule_ack(&channel_id, &last.id);
                        }
                    }
                    let mut win = ChannelWindow {
                        messages,
                        parsed_md: HashMap::new(),
                        has_more,
                        has_newer: false,
                        loading_older: false,
                    };
                    for m in &win.messages {
                        win.parsed_md
                            .insert(m.id.clone(), parse_markdown(&m.content));
                    }
                    self.channel_windows.insert(channel_id, win);
                    if matches_main {
                        self.near_bottom = true;
                        self.unseen_new_count = 0;
                        self.scroll_to_bottom = true;
                    }
                }
                NetEvent::OlderMessagesLoaded {
                    op_id,
                    channel_id,
                    messages,
                    has_more,
                } => {
                    if self.active_older_op != Some(op_id)
                        || self.selected_channel_id.as_deref() != Some(channel_id.as_str())
                    {
                        continue;
                    }
                    if let Some(win) = self.channel_windows.get_mut(&channel_id) {
                        win.loading_older = false;
                        win.has_more = has_more;
                        if !messages.is_empty() {
                            if let Some(first_existing) = win.messages.first()
                                && self.scroll_anchor.is_none()
                            {
                                self.scroll_anchor = Some(ScrollAnchor {
                                    channel_id: channel_id.clone(),
                                    message_id: first_existing.id.clone(),
                                    old_y: 1.0,
                                });
                            }
                            let existing_ids: HashSet<String> =
                                win.messages.iter().map(|m| m.id.clone()).collect();
                            let mut combined: Vec<ChatMessage> = messages
                                .into_iter()
                                .filter(|m| !existing_ids.contains(&m.id))
                                .collect();
                            for m in &combined {
                                win.parsed_md
                                    .insert(m.id.clone(), parse_markdown(&m.content));
                            }
                            combined.append(&mut win.messages);
                            if combined.len() > MAX_CACHED_MESSAGES {
                                let removed = combined.drain(MAX_CACHED_MESSAGES..);
                                for rm in removed {
                                    win.parsed_md.remove(&rm.id);
                                }
                                win.has_newer = true;
                            }
                            win.messages = combined;
                        }
                    }
                }
                NetEvent::MessagesAroundLoaded {
                    op_id,
                    channel_id,
                    focus_message_id,
                    mut messages,
                    has_more_before,
                    has_more_after,
                } => {
                    if self.active_fetch_op != Some(op_id)
                        || self.selected_channel_id.as_deref() != Some(channel_id.as_str())
                    {
                        continue;
                    }
                    if messages.len() > MAX_CACHED_MESSAGES {
                        let drop_n = messages.len() - MAX_CACHED_MESSAGES;
                        messages.drain(0..drop_n);
                    }
                    let mut win = ChannelWindow {
                        messages,
                        parsed_md: HashMap::new(),
                        has_more: has_more_before,
                        has_newer: has_more_after,
                        loading_older: false,
                    };
                    for m in &win.messages {
                        win.parsed_md
                            .insert(m.id.clone(), parse_markdown(&m.content));
                    }
                    self.channel_windows.insert(channel_id, win);
                    self.highlighted_message_id = Some(focus_message_id);
                    self.near_bottom = false;
                    self.scroll_to_bottom = false;
                }
                NetEvent::PinnedMessagesLoaded {
                    op_id,
                    channel_id,
                    messages,
                } => {
                    if self.active_pins_op == Some(op_id) {
                        self.pins_by_channel.insert(channel_id, messages);
                    }
                }
                NetEvent::ChannelPinsUpdated { channel_id } => {
                    if self.right_drawer == RightDrawer::Pins
                        && self.selected_channel_id.as_deref() == Some(channel_id.as_str())
                    {
                        let op_id = self.alloc_op_id();
                        self.active_pins_op = Some(op_id);
                        self.worker.send(NetCommand::LoadPinnedMessages {
                            op_id,
                            channel_id,
                        });
                    }
                }
                NetEvent::SearchResultsLoaded {
                    op_id,
                    channel_id,
                    query,
                    total_results,
                    messages,
                } => {
                    if self.active_search_op == Some(op_id)
                        && self.selected_channel_id.as_deref() == Some(channel_id.as_str())
                    {
                        self.search_loading = false;
                        self.search_active_query = query;
                        self.search_total = total_results;
                        self.search_results = messages;
                    }
                }
                NetEvent::NewMessage(msg) => {
                    self.handle_new_message(ctx, *msg);
                }
                NetEvent::MessageUpdated(patch) => {
                    self.apply_message_patch(patch);
                }
                NetEvent::MessageDeleted {
                    channel_id,
                    message_id,
                } => {
                    self.remove_messages(&channel_id, &[message_id]);
                }
                NetEvent::MessagesBulkDeleted {
                    channel_id,
                    message_ids,
                } => {
                    self.remove_messages(&channel_id, &message_ids);
                }
                NetEvent::ReactionAdded {
                    channel_id,
                    message_id,
                    user_id,
                    emoji,
                } => {
                    self.apply_reaction_delta(&channel_id, &message_id, &user_id, emoji, true);
                }
                NetEvent::ReactionRemoved {
                    channel_id,
                    message_id,
                    user_id,
                    emoji,
                } => {
                    self.apply_reaction_delta(&channel_id, &message_id, &user_id, emoji, false);
                }
                NetEvent::ReactionRemovedAll {
                    channel_id,
                    message_id,
                } => {
                    if let Some(win) = self.channel_windows.get_mut(&channel_id)
                        && let Some(m) = win.messages.iter_mut().find(|m| m.id == message_id)
                    {
                        m.reactions.clear();
                    }
                }
                NetEvent::ReactionRemovedEmoji {
                    channel_id,
                    message_id,
                    emoji,
                } => {
                    if let Some(win) = self.channel_windows.get_mut(&channel_id)
                        && let Some(m) = win.messages.iter_mut().find(|m| m.id == message_id)
                    {
                        m.reactions.retain(|r| r.emoji != emoji);
                    }
                }
                NetEvent::TypingStarted(notice) => {
                    let list = self.typing_by_channel.entry(notice.channel_id).or_default();
                    if let Some(existing) = list.iter_mut().find(|(uid, _, _)| *uid == notice.user_id)
                    {
                        existing.1 = notice.username;
                        existing.2 = Instant::now();
                    } else {
                        list.push((notice.user_id, notice.username, Instant::now()));
                    }
                }
                NetEvent::VoiceStateChanged {
                    user_id,
                    username,
                    guild_id,
                    channel_id,
                    self_mute,
                    self_deaf,
                } => {
                    for list in self.voice_participants.values_mut() {
                        list.retain(|p| p.user_id != user_id);
                    }
                    if let Some(cid) = channel_id {
                        self.voice_participants.entry(cid.clone()).or_default().push(
                            VoiceParticipant {
                                user_id,
                                username,
                                guild_id,
                                channel_id: cid,
                                self_mute,
                                self_deaf,
                            },
                        );
                    }
                }
                NetEvent::PresenceUpdated { guild_id, member } => {
                    for f in &mut self.friends {
                        if f.user_id == member.user_id {
                            f.status = member.status;
                            if member.custom_status.is_some() || member.user_id == self.self_user_id
                            {
                                f.custom_status = member.custom_status.clone();
                            }
                        }
                    }
                    if let Some(gid) = guild_id {
                        let list = self.members_by_guild.entry(gid).or_default();
                        if let Some(existing) = list.iter_mut().find(|m| m.user_id == member.user_id)
                        {
                            existing.status = member.status;
                            if !member.username.is_empty() {
                                existing.username = member.username;
                            }
                            if member.custom_status.is_some() || member.user_id == self.self_user_id
                            {
                                existing.custom_status = member.custom_status;
                            }
                        } else {
                            list.push(member);
                        }
                    } else {
                        for list in self.members_by_guild.values_mut() {
                            if let Some(existing) =
                                list.iter_mut().find(|m| m.user_id == member.user_id)
                            {
                                existing.status = member.status;
                                if member.custom_status.is_some()
                                    || member.user_id == self.self_user_id
                                {
                                    existing.custom_status = member.custom_status.clone();
                                }
                            }
                        }
                    }
                }
                NetEvent::ChannelAcked {
                    channel_id,
                    message_id,
                } => {
                    let st = self.read_states.entry(channel_id.clone()).or_insert(
                        ChannelReadState {
                            channel_id,
                            last_read_message_id: None,
                            mention_count: 0,
                        },
                    );
                    st.last_read_message_id = Some(message_id);
                    st.mention_count = 0;
                }
                NetEvent::MessageSent { op_id, channel_id } => {
                    self.pending_sends.remove(&op_id);
                    if self
                        .failed_send_backup
                        .as_ref()
                        .is_some_and(|b| b.op_id == op_id)
                    {
                        self.failed_send_backup = None;
                    }
                    self.last_error = None;
                    if self.selected_channel_id.as_deref() == Some(channel_id.as_str()) {
                        self.scroll_to_bottom = true;
                    }
                }
                NetEvent::SendMessageFailed {
                    op_id,
                    channel_id,
                    error,
                } => {
                    if let Some(backup) = self.pending_sends.remove(&op_id) {
                        // Only auto-restore into the active editor when the user has not moved
                        // elsewhere or started typing a replacement message.
                        if !backup.is_thread
                            && self.selected_channel_id.as_deref() == Some(channel_id.as_str())
                            && self.draft_message.is_empty()
                            && self.staged_attachments.is_empty()
                            && self.draft_revision == backup.draft_revision
                        {
                            self.draft_message = backup.content;
                            self.composer_mode = backup.mode;
                            self.staged_attachments = backup.attachment_paths;
                            self.draft_revision = self.draft_revision.wrapping_add(1);
                            self.failed_send_backup = None;
                        } else if backup.is_thread
                            && matches!(&self.right_drawer, RightDrawer::Thread(tid) if tid == &backup.channel_id)
                            && self.thread_draft.is_empty()
                        {
                            self.thread_draft = backup.content;
                            self.failed_send_backup = None;
                        } else {
                            self.failed_send_backup = Some(backup);
                        }
                    }
                    self.last_error = Some(error);
                }
                NetEvent::DmCallUpdated(info) => {
                    let ch_id = info.channel_id.clone();
                    let was_ringing = self
                        .dm_calls
                        .get(&ch_id)
                        .is_some_and(|prev| prev.ringing_user_ids.contains(&self.self_user_id));
                    let is_ringing = !self.self_user_id.is_empty()
                        && info.ringing_user_ids.contains(&self.self_user_id)
                        && !self
                            .declined_dm_calls
                            .contains(&(ch_id.clone(), info.message_id.clone()));
                    self.dm_calls.insert(ch_id.clone(), info);
                    if !was_ringing
                        && is_ringing
                        && self.voice_channel_id.as_deref() != Some(ch_id.as_str())
                        && !ctx.input(|i| i.focused)
                    {
                        ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
                            egui::UserAttentionType::Informational,
                        ));
                    }
                }
                NetEvent::DmCallDeleted {
                    channel_id,
                    message_id,
                } => {
                    let should_remove = self.dm_calls.get(&channel_id).is_some_and(|cur| {
                        message_id.is_none()
                            || cur.message_id.is_none()
                            || cur.message_id == message_id
                    });
                    if should_remove {
                        self.dm_calls.remove(&channel_id);
                        self.declined_dm_calls
                            .retain(|(cid, _)| cid != &channel_id);
                    }
                }
                NetEvent::MicTestLevel(lvl) => {
                    self.mic_test_level = lvl;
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
                    self.voice_channel_id = None;
                    self.voice_channel_name = None;
                    self.voice_status.clear();
                    self.voice_dave_active = false;
                    self.speaking_users.clear();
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
                NetEvent::UpdateAvailable(info) => {
                    self.update_checking = false;
                    self.update_downloading_pct = None;
                    self.update_status_msg = Some((
                        false,
                        format!("Đã có phiên bản mới v{} (hiện tại v{}).", info.version, CURRENT_VERSION),
                    ));
                    self.available_update = Some(info);
                }
                NetEvent::UpdateUpToDate { manual } => {
                    self.update_checking = false;
                    self.update_downloading_pct = None;
                    if manual {
                        let note = if self.demo_mode {
                            format!("Chế độ Demo đang chạy v{CURRENT_VERSION} (offline).")
                        } else {
                            format!("Bạn đang dùng phiên bản mới nhất (v{CURRENT_VERSION}).")
                        };
                        self.update_status_msg = Some((false, note));
                    }
                }
                NetEvent::UpdateDownloadProgress(pct) => {
                    self.update_downloading_pct = Some(pct);
                }
                NetEvent::UpdateError { manual, message } => {
                    self.update_checking = false;
                    self.update_downloading_pct = None;
                    if manual {
                        self.update_status_msg = Some((true, message.clone()));
                        self.last_error = Some(message);
                    }
                }
                NetEvent::UpdateRestarting => {
                    self.update_downloading_pct = Some(100);
                    self.update_status_msg = Some((
                        false,
                        "Đang khởi động lại phiên bản mới...".to_string(),
                    ));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                NetEvent::Error(err) => {
                    self.search_loading = false;
                    self.last_error = Some(err);
                }
                NetEvent::Disconnected(reason) => {
                    self.clear_session_ui_state();
                    if !reason.is_empty() && reason != "Đã ngắt kết nối." {
                        self.last_error = Some(reason);
                    }
                }
            }
        }

        // Update taskbar/title unread badge (excluding muted guilds/channels)
        let total_mentions: u32 = self
            .read_states
            .iter()
            .filter(|(cid, _)| !self.is_channel_muted(cid))
            .map(|(_, r)| r.mention_count)
            .sum();
        if total_mentions != self.last_title_mentions {
            self.last_title_mentions = total_mentions;
            let base = if self.demo_mode {
                "Discord Lite [Demo]"
            } else {
                "Discord Lite"
            };
            let title = if total_mentions > 0 {
                format!("({total_mentions}) {base}")
            } else {
                base.to_string()
            };
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title));
        }
    }

    fn clear_session_ui_state(&mut self) {
        self.state = ConnectionState::LoggedOut;
        self.selected_channel_id = None;
        self.selected_channel_name.clear();
        self.guilds.clear();
        self.dms.clear();
        self.friends.clear();
        self.channel_windows.clear();
        self.pins_by_channel.clear();
        self.right_drawer = RightDrawer::None;
        self.thread_draft.clear();
        self.thread_create_modal = None;
        self.search_results.clear();
        self.read_states.clear();
        self.guild_settings.clear();
        self.locked_unread_marker.clear();
        self.last_message_ids.clear();
        self.typing_by_channel.clear();
        self.voice_participants.clear();
        self.speaking_users.clear();
        self.voice_channel_id = None;
        self.voice_channel_name = None;
        self.voice_status.clear();
        self.voice_dave_active = false;
        self.screen_sharing = false;
        self.screen_share_status.clear();
        self.members_by_guild.clear();
        self.profile_popover = None;
        self.group_dm_modal_open = false;
        self.group_dm_selected.clear();
        self.staged_attachments.clear();
        self.drafts_by_channel.clear();
        self.pending_sends.clear();
        self.failed_send_backup = None;
        self.dm_calls.clear();
        self.declined_dm_calls.clear();
        self.mic_testing = false;
        self.mic_test_level = 0.0;
        self.thread_ime_composing = false;
        self.composer_mode = ComposerMode::Normal;
        self.quick_switcher.open = false;
        self.settings_open = false;
        self.settings_tab = 0;
        self.topic_modal_open = false;
    }

    fn handle_new_message(&mut self, ctx: &egui::Context, msg: ChatMessage) {
        let ch_id = msg.channel_id.clone();
        let mid = msg.id.clone();
        let author_id = msg.author_id.clone();
        let author_name = msg.author_name.clone();
        let mentions_me = msg.mentions_me;

        self.last_message_ids.insert(ch_id.clone(), mid.clone());

        if let Some(typers) = self.typing_by_channel.get_mut(&ch_id) {
            typers.retain(|(uid, _, _)| *uid != author_id);
        }

        if let Some(gid) = self.guild_id_of_channel(&ch_id) {
            let members = self.members_by_guild.entry(gid).or_default();
            if !members.iter().any(|m| m.user_id == author_id) {
                members.push(MemberInfo {
                    user_id: author_id.clone(),
                    username: author_name,
                    status: PresenceStatus::Unknown,
                    role_ids: Vec::new(),
                    custom_status: None,
                });
            }
        }

        let is_selected = self.selected_channel_id.as_deref() == Some(ch_id.as_str())
            && !(self.active_view == ActiveView::DirectMessages && self.dm_home_active);
        let is_dm_ch = self.dms.iter().any(|d| d.id == ch_id);

        if !is_selected
            && author_id != self.self_user_id
            && (mentions_me || is_dm_ch)
            && !self.is_channel_muted(&ch_id)
        {
            let st = self.read_states.entry(ch_id.clone()).or_insert(ChannelReadState {
                channel_id: ch_id.clone(),
                last_read_message_id: None,
                mention_count: 0,
            });
            st.mention_count = st.mention_count.saturating_add(1);
            if !ctx.input(|i| i.focused) {
                ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
                    egui::UserAttentionType::Informational,
                ));
            }
        }

        let win = self.channel_windows.entry(ch_id.clone()).or_default();
        if !win.has_newer && !win.messages.iter().any(|m| m.id == msg.id) {
            win.parsed_md
                .insert(msg.id.clone(), parse_markdown(&msg.content));
            win.messages.push(msg);
            if win.messages.len() > MAX_CACHED_MESSAGES {
                let evicted = win.messages.remove(0);
                win.parsed_md.remove(&evicted.id);
                win.has_more = true;
            }
        }

        if is_selected {
            if self.near_bottom && !win.has_newer {
                self.scroll_to_bottom = true;
                self.schedule_ack(&ch_id, &mid);
            } else {
                self.unseen_new_count = self.unseen_new_count.saturating_add(1);
            }
        }
    }

    fn apply_message_patch(&mut self, patch: MessagePatch) {
        let Some(win) = self.channel_windows.get_mut(&patch.channel_id) else {
            return;
        };
        let Some(msg) = win.messages.iter_mut().find(|m| m.id == patch.id) else {
            return;
        };
        if let Some(content) = patch.content {
            msg.content = content;
            win.parsed_md
                .insert(msg.id.clone(), parse_markdown(&msg.content));
        }
        if let Some(edited_opt) = patch.edited_timestamp {
            msg.edited = edited_opt.is_some();
        }
        if let Some(pinned) = patch.pinned {
            msg.pinned = pinned;
        }
        if let Some(atts) = patch.attachments {
            msg.attachments = atts;
        }
        if let Some(embeds) = patch.embeds {
            msg.embeds = embeds;
        }
    }

    fn remove_messages(&mut self, channel_id: &str, ids: &[String]) {
        let id_set: HashSet<&str> = ids.iter().map(String::as_str).collect();
        if let Some(win) = self.channel_windows.get_mut(channel_id) {
            win.messages.retain(|m| !id_set.contains(m.id.as_str()));
            for id in ids {
                win.parsed_md.remove(id);
            }
        }
        if let Some((tid, _)) = &self.hovered_toolbar
            && id_set.contains(tid.as_str())
        {
            self.hovered_toolbar = None;
        }
        if let Some(pid) = &self.reaction_picker_target
            && id_set.contains(pid.as_str())
        {
            self.reaction_picker_target = None;
        }

        let target_deleted = match &self.composer_mode {
            ComposerMode::Reply { message_id, .. } | ComposerMode::Edit { message_id } => {
                id_set.contains(message_id.as_str())
            }
            ComposerMode::Normal => false,
        };
        if target_deleted {
            self.composer_mode = ComposerMode::Normal;
        }
    }

    fn apply_reaction_delta(
        &mut self,
        channel_id: &str,
        message_id: &str,
        user_id: &str,
        emoji: EmojiKey,
        added: bool,
    ) {
        let Some(win) = self.channel_windows.get_mut(channel_id) else {
            return;
        };
        let Some(msg) = win.messages.iter_mut().find(|m| m.id == message_id) else {
            return;
        };
        let is_self = !self.self_user_id.is_empty() && user_id == self.self_user_id;

        if added {
            if let Some(r) = msg.reactions.iter_mut().find(|r| r.emoji == emoji) {
                if is_self {
                    if !r.me {
                        r.count = r.count.saturating_add(1);
                        r.me = true;
                    }
                } else {
                    r.count = r.count.saturating_add(1);
                }
            } else {
                msg.reactions.push(MessageReaction {
                    emoji,
                    count: 1,
                    me: is_self,
                });
            }
        } else if let Some(pos) = msg.reactions.iter().position(|r| r.emoji == emoji) {
            if is_self {
                if msg.reactions[pos].me {
                    msg.reactions[pos].count = msg.reactions[pos].count.saturating_sub(1);
                    msg.reactions[pos].me = false;
                }
            } else {
                msg.reactions[pos].count = msg.reactions[pos].count.saturating_sub(1);
            }
            if msg.reactions[pos].count == 0 {
                msg.reactions.remove(pos);
            }
        }
    }

    fn schedule_ack(&mut self, channel_id: &str, message_id: &str) {
        let already_read = self
            .read_states
            .get(channel_id)
            .and_then(|s| s.last_read_message_id.as_deref())
            .and_then(parse_snowflake_u64)
            .zip(parse_snowflake_u64(message_id))
            .is_some_and(|(read_id, new_id)| new_id <= read_id);
        if !already_read {
            self.pending_ack = Some((
                channel_id.to_string(),
                message_id.to_string(),
                Instant::now() + Duration::from_millis(1200),
            ));
        }
    }

    pub(super) fn is_guild_muted(&self, guild_id: &str) -> bool {
        self.guild_settings
            .get(guild_id)
            .is_some_and(|s| s.muted)
    }

    pub(super) fn is_channel_muted(&self, channel_id: &str) -> bool {
        let Some(gid) = self.guild_id_of_channel(channel_id) else {
            return false;
        };
        let Some(gs) = self.guild_settings.get(&gid) else {
            return false;
        };
        gs.muted || gs.muted_channels.contains(channel_id)
    }

    pub(super) fn is_channel_unread(&self, channel_id: &str) -> bool {
        if self.is_channel_muted(channel_id) {
            return false;
        }
        let Some(last_id) = self
            .last_message_ids
            .get(channel_id)
            .and_then(|s| parse_snowflake_u64(s))
        else {
            return false;
        };
        let read_id = self
            .read_states
            .get(channel_id)
            .and_then(|r| r.last_read_message_id.as_deref())
            .and_then(parse_snowflake_u64)
            .unwrap_or(0);
        last_id > read_id
    }

    pub(super) fn channel_mention_count(&self, channel_id: &str) -> u32 {
        if self.is_channel_muted(channel_id) {
            return 0;
        }
        self.read_states
            .get(channel_id)
            .map(|r| r.mention_count)
            .unwrap_or(0)
    }

    /// Returns the highest-ranked Discord role RGB color for `user_id` inside `guild_id`.
    pub(super) fn member_role_color(&self, guild_id: &str, user_id: &str) -> Option<Color32> {
        let guild = self.guilds.iter().find(|g| g.id == guild_id)?;
        let member = self
            .members_by_guild
            .get(guild_id)?
            .iter()
            .find(|m| m.user_id == user_id)?;
        highest_role_color(&guild.roles, &member.role_ids)
            .map(super::ui::theme::rgb_u32_to_color32)
    }

    /// Opens the Thread drawer for `thread_id` and requests its latest messages.
    pub(super) fn open_thread_drawer(&mut self, thread_id: String) {
        self.right_drawer = RightDrawer::Thread(thread_id.clone());
        self.thread_draft.clear();
        let op_id = self.alloc_op_id();
        self.thread_fetch_op = Some(op_id);
        self.worker.send(NetCommand::LoadMessages {
            op_id,
            channel_id: thread_id,
        });
    }

    /// Opens the User Profile Popover from cached Guild/Member/Friend state and fetches bio async.
    pub(super) fn open_user_profile(&mut self, user_id: String, fallback_name: String) {
        let active_gid = match &self.active_view {
            ActiveView::Guild(gid) => Some(gid.clone()),
            ActiveView::DirectMessages => None,
        };
        let mut username = fallback_name;
        let mut status = PresenceStatus::Unknown;
        let mut custom_status = None;
        let mut roles: Vec<GuildRole> = Vec::new();

        if let Some(ref gid) = active_gid
            && let Some(member) = self
                .members_by_guild
                .get(gid)
                .and_then(|list| list.iter().find(|m| m.user_id == user_id))
        {
            username = member.username.clone();
            status = member.status;
            custom_status = member.custom_status.clone();
            if let Some(guild) = self.guilds.iter().find(|g| &g.id == gid) {
                roles = member
                    .role_ids
                    .iter()
                    .filter_map(|rid| guild.roles.iter().find(|r| &r.id == rid).cloned())
                    .collect();
                roles.sort_by_key(|a| std::cmp::Reverse(a.position));
            }
        }
        let relationship = self
            .friends
            .iter()
            .find(|f| f.user_id == user_id)
            .map(|f| {
                if status == PresenceStatus::Unknown {
                    status = f.status;
                }
                if custom_status.is_none() {
                    custom_status = f.custom_status.clone();
                }
                f.relationship
            });
        if user_id == self.self_user_id {
            username = self.username.clone();
            status = self.user_settings.preferred_status;
            if !self.user_settings.custom_status.is_empty() {
                custom_status = Some(self.user_settings.custom_status.clone());
            }
        }

        self.profile_popover = Some(UserProfileSummary {
            user_id: user_id.clone(),
            username,
            bio: None,
            custom_status,
            roles,
            relationship,
            status,
        });
        let op_id = self.alloc_op_id();
        self.profile_fetch_op = Some(op_id);
        self.worker.send(NetCommand::FetchUserProfile {
            op_id,
            guild_id: active_gid,
            user_id,
        });
    }

    pub(super) fn guild_id_of_channel(&self, channel_id: &str) -> Option<String> {
        self.guilds
            .iter()
            .find(|g| g.channels.iter().any(|c| c.id == channel_id))
            .map(|g| g.id.clone())
    }

    pub(super) fn current_channel_topic(&self) -> Option<String> {
        let cid = self.selected_channel_id.as_deref()?;
        for g in &self.guilds {
            if let Some(ch) = g.channels.iter().find(|c| c.id == cid) {
                return ch.topic.clone();
            }
        }
        None
    }

    fn trigger_password_login(&mut self) {
        self.last_error = None;
        self.state = ConnectionState::Connecting("Đang đăng nhập...".to_string());
        self.worker.send(NetCommand::LoginPassword {
            email: self.email_input.clone(),
            password: self.password_input.clone(),
        });
    }

    fn trigger_mfa_submit(&mut self, ticket: String) {
        self.last_error = None;
        self.worker.send(NetCommand::SubmitMfa {
            ticket,
            code: self.mfa_code_input.clone(),
        });
    }

    pub(super) fn select_channel(&mut self, id: String, name: String) {
        if let Some(prev_cid) = self.selected_channel_id.clone() {
            if !self.draft_message.is_empty()
                || !matches!(self.composer_mode, ComposerMode::Normal)
                || !self.staged_attachments.is_empty()
            {
                self.drafts_by_channel.insert(
                    prev_cid,
                    ChannelDraft {
                        text: std::mem::take(&mut self.draft_message),
                        mode: std::mem::take(&mut self.composer_mode),
                        attachments: std::mem::take(&mut self.staged_attachments),
                    },
                );
            } else {
                self.drafts_by_channel.remove(&prev_cid);
            }
        }

        if let Some(gid) = self.guild_id_of_channel(&id) {
            self.last_channel_by_guild.insert(gid, id.clone());
        }

        // Lock the unread "MỚI" divider at channel-entry boundary so background ACKs don't shift rows.
        if self.is_channel_unread(&id)
            && let Some(read_mid) = self
                .read_states
                .get(&id)
                .and_then(|s| s.last_read_message_id.clone())
        {
            self.locked_unread_marker.insert(id.clone(), read_mid);
        } else {
            self.locked_unread_marker.remove(&id);
        }

        let restored = self.drafts_by_channel.remove(&id).unwrap_or_default();
        self.selected_channel_id = Some(id.clone());
        self.selected_channel_name = name;
        self.draft_message = restored.text;
        self.draft_revision = self.draft_revision.wrapping_add(1);
        self.composer_mode = restored.mode;
        self.staged_attachments = restored.attachments;
        self.show_emoji_picker = false;
        self.autocomplete_idx = 0;
        self.reaction_picker_target = None;
        self.hovered_toolbar = None;
        self.right_drawer = RightDrawer::None;
        self.search_results.clear();
        self.highlighted_message_id = None;
        self.ime_composing = false;
        self.last_error = None;
        self.unseen_new_count = 0;

        let op_id = self.alloc_op_id();
        self.active_fetch_op = Some(op_id);
        self.active_older_op = None;
        self.worker.send(NetCommand::LoadMessages {
            op_id,
            channel_id: id,
        });
    }

    pub(super) fn trigger_channel_search(&mut self) {
        let Some(cid) = self.selected_channel_id.clone() else {
            return;
        };
        let q = self.search_query.trim().to_string();
        if q.is_empty() {
            self.last_error = Some("Hãy nhập từ khoá để tìm kiếm tin nhắn.".to_string());
            return;
        }
        self.right_drawer = RightDrawer::Search;
        self.search_loading = true;
        self.search_results.clear();
        let op_id = self.alloc_op_id();
        self.active_search_op = Some(op_id);
        let guild_id = self.guild_id_of_channel(&cid);
        self.worker.send(NetCommand::SearchMessages {
            op_id,
            guild_id,
            channel_id: cid,
            query: q,
        });
    }

    pub(super) fn jump_to_message(&mut self, channel_id: &str, message_id: &str) {
        if self
            .channel_windows
            .get(channel_id)
            .is_some_and(|w| w.messages.iter().any(|m| m.id == message_id))
        {
            self.highlighted_message_id = Some(message_id.to_string());
            return;
        }
        let op_id = self.alloc_op_id();
        self.active_fetch_op = Some(op_id);
        self.worker.send(NetCommand::LoadMessagesAround {
            op_id,
            channel_id: channel_id.to_string(),
            around_id: message_id.to_string(),
        });
    }

    pub(super) fn request_older_messages(&mut self, channel_id: &str) {
        let Some(win) = self.channel_windows.get_mut(channel_id) else {
            return;
        };
        if win.loading_older || !win.has_more {
            return;
        }
        let Some(oldest) = win.messages.first() else {
            return;
        };
        win.loading_older = true;
        let before_id = oldest.id.clone();
        let op_id = self.alloc_op_id();
        self.active_older_op = Some(op_id);
        self.worker.send(NetCommand::LoadOlderMessages {
            op_id,
            channel_id: channel_id.to_string(),
            before_id,
        });
    }

    pub(super) fn submit_composer(&mut self) {
        let Some(channel_id) = self.selected_channel_id.clone() else {
            return;
        };
        let trimmed = self.draft_message.trim().to_string();
        if trimmed.chars().count() > MAX_MESSAGE_LEN {
            self.last_error = Some(format!(
                "Tin nhắn vượt quá giới hạn {MAX_MESSAGE_LEN} ký tự."
            ));
            return;
        }

        let mode = std::mem::take(&mut self.composer_mode);
        match mode {
            ComposerMode::Edit { message_id } => {
                if trimmed.is_empty() {
                    self.composer_mode = ComposerMode::Edit { message_id };
                    self.last_error = Some("Nội dung sửa không được để trống.".to_string());
                    return;
                }
                self.draft_message.clear();
                self.draft_revision = self.draft_revision.wrapping_add(1);
                self.worker.send(NetCommand::EditMessage {
                    channel_id,
                    message_id,
                    content: trimmed,
                });
            }
            mode @ ComposerMode::Reply { .. } => {
                if trimmed.is_empty() && self.staged_attachments.is_empty() {
                    self.composer_mode = mode;
                    return;
                }
                let reply_to = match &mode {
                    ComposerMode::Reply { message_id, .. } => Some(message_id.clone()),
                    _ => None,
                };
                let attachments = std::mem::take(&mut self.staged_attachments);
                let raw_draft = std::mem::take(&mut self.draft_message);
                self.draft_revision = self.draft_revision.wrapping_add(1);
                let op_id = self.alloc_op_id();
                self.pending_sends.insert(
                    op_id,
                    PendingSendBackup {
                        op_id,
                        channel_id: channel_id.clone(),
                        content: raw_draft,
                        mode,
                        attachment_paths: attachments.clone(),
                        draft_revision: self.draft_revision,
                        is_thread: false,
                    },
                );
                self.worker.send(NetCommand::SendMessage {
                    op_id,
                    channel_id,
                    content: trimmed,
                    reply_to_message_id: reply_to,
                    attachment_paths: attachments,
                });
            }
            ComposerMode::Normal => {
                if trimmed.is_empty() && self.staged_attachments.is_empty() {
                    return;
                }
                let attachments = std::mem::take(&mut self.staged_attachments);
                let raw_draft = std::mem::take(&mut self.draft_message);
                self.draft_revision = self.draft_revision.wrapping_add(1);
                let op_id = self.alloc_op_id();
                self.pending_sends.insert(
                    op_id,
                    PendingSendBackup {
                        op_id,
                        channel_id: channel_id.clone(),
                        content: raw_draft,
                        mode: ComposerMode::Normal,
                        attachment_paths: attachments.clone(),
                        draft_revision: self.draft_revision,
                        is_thread: false,
                    },
                );
                self.worker.send(NetCommand::SendMessage {
                    op_id,
                    channel_id,
                    content: trimmed,
                    reply_to_message_id: None,
                    attachment_paths: attachments,
                });
            }
        }
    }

    pub(super) fn apply_message_row_actions(
        &mut self,
        ctx: &egui::Context,
        channel_id: &str,
        actions: Vec<ChatRowAction>,
    ) {
        for act in actions {
            match act {
                ChatRowAction::Reply {
                    message_id,
                    author_name,
                    snippet,
                } => {
                    self.composer_mode = ComposerMode::Reply {
                        message_id,
                        author_name,
                        snippet,
                    };
                    self.reaction_picker_target = None;
                }
                ChatRowAction::StartEdit {
                    message_id,
                    content,
                } => {
                    self.composer_mode = ComposerMode::Edit { message_id };
                    self.draft_message = content;
                    self.draft_revision = self.draft_revision.wrapping_add(1);
                    self.staged_attachments.clear();
                    self.reaction_picker_target = None;
                }
                ChatRowAction::Delete { message_id } => {
                    self.worker.send(NetCommand::DeleteMessage {
                        channel_id: channel_id.to_string(),
                        message_id,
                    });
                }
                ChatRowAction::TogglePin { message_id, pin } => {
                    self.worker.send(NetCommand::PinMessage {
                        channel_id: channel_id.to_string(),
                        message_id,
                        pin,
                    });
                }
                ChatRowAction::ToggleReaction {
                    message_id,
                    emoji,
                    add,
                } => {
                    self.reaction_picker_target = None;
                    self.worker.send(NetCommand::ToggleReaction {
                        channel_id: channel_id.to_string(),
                        message_id,
                        emoji,
                        add,
                    });
                }
                ChatRowAction::OpenReactionPicker { message_id } => {
                    if self.reaction_picker_target.as_deref() == Some(message_id.as_str()) {
                        self.reaction_picker_target = None;
                    } else {
                        self.reaction_picker_target = Some(message_id);
                    }
                }
                ChatRowAction::OpenProfile {
                    user_id,
                    display_name,
                } => {
                    self.open_user_profile(user_id, display_name);
                }
                ChatRowAction::StartThread {
                    message_id,
                    default_name,
                } => {
                    self.thread_create_modal =
                        Some((channel_id.to_string(), message_id, default_name));
                }
                ChatRowAction::JumpChannel { channel_id } => {
                    self.jump_to_channel(&channel_id);
                }
                ChatRowAction::CopyText(text) => {
                    ctx.copy_text(text);
                }
            }
        }
    }

    fn try_stage_file(&mut self, path: PathBuf) {
        if self.staged_attachments.len() >= 10 {
            self.last_error = Some("Tối đa 10 tệp đính kèm mỗi tin nhắn.".to_string());
            return;
        }
        match std::fs::metadata(&path) {
            Ok(meta) => {
                if !meta.is_file() {
                    self.last_error = Some("Không hỗ trợ đính kèm thư mục.".to_string());
                    return;
                }
                if meta.len() == 0 {
                    self.last_error = Some("Tệp đính kèm bị rỗng (0 byte).".to_string());
                    return;
                }
                if meta.len() > MAX_UPLOAD_BYTES {
                    self.last_error =
                        Some("Tệp đính kèm vượt quá giới hạn an toàn 10 MB.".to_string());
                    return;
                }
                self.staged_attachments.push(path);
            }
            Err(e) => {
                self.last_error = Some(format!("Không đọc được tệp đính kèm: {e}"));
            }
        }
    }

    fn handle_drag_and_drop(&mut self, ctx: &egui::Context) {
        let has_target = self.selected_channel_id.is_some()
            && !matches!(self.composer_mode, ComposerMode::Edit { .. })
            && !(self.active_view == ActiveView::DirectMessages && self.dm_home_active);
        if !has_target {
            return;
        }

        let (hovering, dropped) = ctx.input(|i| {
            let paths: Vec<PathBuf> = i
                .raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .collect();
            (!i.raw.hovered_files.is_empty(), paths)
        });

        for p in dropped {
            self.try_stage_file(p);
        }

        if hovering {
            let screen = ctx.content_rect();
            let painter = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                egui::Id::unique("dnd_overlay"),
            ));
            painter.rect_filled(
                screen,
                CornerRadius::ZERO,
                Color32::from_rgba_unmultiplied(30, 31, 34, 190),
            );
            let box_rect = Rect::from_center_size(screen.center(), Vec2::new(360.0, 120.0));
            painter.rect_filled(box_rect, CornerRadius::same(12), BLURPLE);
            painter.text(
                box_rect.center(),
                egui::Align2::CENTER_CENTER,
                format!("📎 Thả tệp để đính kèm vào {}", self.selected_channel_name),
                egui::FontId::proportional(15.0),
                Color32::WHITE,
            );
        }
    }

    fn handle_global_shortcuts(&mut self, ctx: &egui::Context) {
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::K)) {
            self.quick_switcher.open = !self.quick_switcher.open;
            if self.quick_switcher.open {
                self.quick_switcher.query.clear();
                self.quick_switcher.selected_idx = 0;
            }
        }

        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            if self.reaction_picker_target.is_some() {
                self.reaction_picker_target = None;
            } else if self.profile_popover.is_some() {
                self.profile_popover = None;
            } else if self.thread_create_modal.is_some() {
                self.thread_create_modal = None;
            } else if self.group_dm_modal_open {
                self.group_dm_modal_open = false;
            } else if self.show_emoji_picker {
                self.show_emoji_picker = false;
            } else if self.quick_switcher.open {
                self.quick_switcher.open = false;
            } else if self.settings_open {
                self.settings_open = false;
            } else if self.topic_modal_open {
                self.topic_modal_open = false;
            } else if self.right_drawer != RightDrawer::None {
                self.right_drawer = RightDrawer::None;
            } else if !matches!(self.composer_mode, ComposerMode::Normal) {
                self.composer_mode = ComposerMode::Normal;
            }
        }
    }

    fn render_chat_workspace(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        self.handle_global_shortcuts(ctx);
        self.handle_drag_and_drop(ctx);

        self.render_guild_rail(ctx, ui);
        self.render_channels_panel(ui);

        let wide_enough = ctx.content_rect().width() >= 920.0;
        let is_dm_home = self.active_view == ActiveView::DirectMessages && self.dm_home_active;
        if !is_dm_home || self.right_drawer == RightDrawer::MentionsInbox {
            self.render_right_drawer(ctx, ui);
        }
        if wide_enough
            && self.show_members_panel
            && self.right_drawer == RightDrawer::None
            && matches!(self.active_view, ActiveView::Guild(_))
        {
            self.render_members_panel(ui);
        }

        self.render_central_chat(ctx, ui);
        self.render_modals(ctx);
    }

    fn render_login(&mut self, ui: &mut egui::Ui) {
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(Color32::from_rgb(20, 22, 36)))
            .show(ui, |ui| {
                // Subtle Discord-like Blurple glow backdrop painted behind the floating login card.
                let full = ui.max_rect();
                ui.painter().circle_filled(
                    Pos2::new(full.left() + full.width() * 0.16, full.top() + full.height() * 0.22),
                    240.0,
                    Color32::from_rgba_unmultiplied(88, 101, 242, 34),
                );
                ui.painter().circle_filled(
                    Pos2::new(full.right() - full.width() * 0.15, full.bottom() - full.height() * 0.18),
                    260.0,
                    Color32::from_rgba_unmultiplied(88, 101, 242, 24),
                );

                ui.vertical_centered(|ui| {
                    let top_pad = ((full.height() - 430.0) * 0.42).max(32.0);
                    ui.add_space(top_pad);
                    egui::Frame::NONE
                        .fill(BG_CHAT)
                        .stroke(egui::Stroke::new(1.0, Color32::from_rgb(30, 31, 34)))
                        .shadow(egui::Shadow {
                            offset: [0, 8],
                            blur: 24,
                            spread: 0,
                            color: Color32::from_black_alpha(120),
                        })
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(egui::Margin::same(32))
                        .show(ui, |ui| {
                            ui.set_max_width(760.0);
                            ui.columns(2, |cols| {
                                self.render_login_left_column(&mut cols[0]);
                                self.render_login_qr_column(&mut cols[1]);
                            });
                        });
                });
            });
    }

    fn render_login_left_column(&mut self, ui: &mut egui::Ui) {
        ui.vertical_centered(|ui| {
            ui.heading(
                RichText::new("Chào mừng trở lại!")
                    .size(23.0)
                    .strong()
                    .color(TEXT_PRIMARY),
            );
            ui.add_space(2.0);
            ui.label(
                RichText::new("Rất vui được gặp lại bạn trên Discord Lite!")
                    .size(13.5)
                    .color(TEXT_MUTED),
            );
        });
        ui.add_space(20.0);

        if let ConnectionState::AwaitingMfa { ticket } = self.state.clone() {
            ui.label(
                RichText::new("MÃ XÁC THỰC 2 BƯỚC (6 CHỮ SỐ)")
                    .size(11.0)
                    .strong()
                    .color(TEXT_MUTED),
            );
            ui.add_space(6.0);
            let mut enter = false;
            egui::Frame::NONE
                .fill(theme::BG_SEARCH)
                .corner_radius(CornerRadius::same(4))
                .inner_margin(egui::Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.mfa_code_input)
                            .frame(egui::Frame::NONE)
                            .hint_text("123456")
                            .desired_width(300.0),
                    );
                    enter = resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                });
            ui.add_space(16.0);
            let btn =
                egui::Button::new(RichText::new("Xác nhận 2FA").color(Color32::WHITE).strong())
                    .fill(BLURPLE)
                    .corner_radius(CornerRadius::same(4))
                    .min_size(Vec2::new(320.0, 40.0));
            if ui.add(btn).clicked() || enter {
                self.trigger_mfa_submit(ticket);
            }
            ui.add_space(10.0);
            if ui.link("Quay lại đăng nhập").clicked() {
                self.state = ConnectionState::LoggedOut;
                self.last_error = None;
            }
        } else {
            let is_busy = matches!(self.state, ConnectionState::Connecting(_));

            ui.label(
                RichText::new("EMAIL HOẶC SỐ ĐIỆN THOẠI")
                    .size(11.0)
                    .strong()
                    .color(TEXT_MUTED),
            );
            ui.add_space(6.0);
            egui::Frame::NONE
                .fill(theme::BG_SEARCH)
                .corner_radius(CornerRadius::same(4))
                .inner_margin(egui::Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    ui.add_enabled(
                        !is_busy,
                        egui::TextEdit::singleline(&mut self.email_input)
                            .frame(egui::Frame::NONE)
                            .hint_text("email@example.com")
                            .desired_width(300.0),
                    );
                });
            ui.add_space(14.0);

            ui.label(
                RichText::new("MẬT KHẨU")
                    .size(11.0)
                    .strong()
                    .color(TEXT_MUTED),
            );
            ui.add_space(6.0);
            let mut enter_login = false;
            egui::Frame::NONE
                .fill(theme::BG_SEARCH)
                .corner_radius(CornerRadius::same(4))
                .inner_margin(egui::Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    let pass_resp = ui.add_enabled(
                        !is_busy,
                        egui::TextEdit::singleline(&mut self.password_input)
                            .frame(egui::Frame::NONE)
                            .password(true)
                            .hint_text("••••••••")
                            .desired_width(300.0),
                    );
                    enter_login = pass_resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                });
            ui.add_space(18.0);

            let btn = egui::Button::new(
                RichText::new(if is_busy {
                    "Đang đăng nhập..."
                } else {
                    "Đăng nhập"
                })
                .size(14.5)
                .color(Color32::WHITE)
                .strong(),
            )
            .fill(BLURPLE)
            .corner_radius(CornerRadius::same(4))
            .min_size(Vec2::new(320.0, 40.0));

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
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    egui::Frame::NONE
                        .fill(theme::BG_SEARCH)
                        .corner_radius(CornerRadius::same(4))
                        .inner_margin(egui::Margin::symmetric(8, 6))
                        .show(ui, |ui| {
                            ui.add_enabled(
                                !is_busy,
                                egui::TextEdit::singleline(&mut self.token_input)
                                    .frame(egui::Frame::NONE)
                                    .password(true)
                                    .hint_text("Dán token...")
                                    .desired_width(226.0),
                            );
                        });
                    if ui
                        .add_enabled(
                            !is_busy,
                            egui::Button::new(RichText::new("Vào").color(Color32::WHITE))
                                .fill(BLURPLE)
                                .corner_radius(CornerRadius::same(4))
                                .min_size(Vec2::new(56.0, 30.0)),
                        )
                        .clicked()
                    {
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

    fn render_login_qr_column(&mut self, ui: &mut egui::Ui) {
        ui.vertical_centered(|ui| {
            ui.add_space(6.0);
            match &self.qr_state {
                QrState::Loading => {
                    ui.add_space(64.0);
                    ui.spinner();
                    ui.add_space(8.0);
                    ui.label(RichText::new("Đang tạo mã QR...").color(TEXT_MUTED));
                }
                QrState::Ready { width, modules } => {
                    draw_qr_matrix(ui, *width, modules, 184.0);
                    ui.add_space(14.0);
                    ui.label(
                        RichText::new("Đăng nhập bằng Mã QR")
                            .size(17.0)
                            .strong()
                            .color(TEXT_PRIMARY),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("Quét bằng app Discord di động để đăng nhập tức thì")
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
    /// Renders the non-intrusive update notification bar when a newer release is found or downloading.
    fn render_update_banner(&mut self, ui: &mut egui::Ui) {
        let downloading_pct = self.update_downloading_pct;
        let show_available = self.available_update.as_ref().is_some_and(|info| {
            self.dismissed_update_version.as_deref() != Some(info.version.as_str())
        });
        if downloading_pct.is_none() && !show_available {
            return;
        }

        egui::Panel::top("update_notification_bar")
            .frame(
                egui::Frame::NONE
                    .fill(Color32::from_rgb(38, 43, 74))
                    .stroke(egui::Stroke::new(1.0, BLURPLE))
                    .inner_margin(egui::Margin::symmetric(12, 6)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if let Some(pct) = downloading_pct {
                        ui.label(
                            RichText::new(format!("Đang tải & cài đặt bản cập nhật ({pct}%)..."))
                                .size(12.5)
                                .strong()
                                .color(TEXT_PRIMARY),
                        );
                        ui.add(
                            egui::ProgressBar::new((pct as f32 / 100.0).clamp(0.0, 1.0))
                                .desired_width(180.0),
                        );
                    } else if let Some(info) = self.available_update.clone() {
                        ui.label(
                            RichText::new(format!(
                                "Đã có phiên bản mới Discord Lite v{} (hiện tại v{})",
                                info.version, CURRENT_VERSION
                            ))
                            .size(12.5)
                            .strong()
                            .color(TEXT_PRIMARY),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("Để sau").clicked() {
                                self.dismissed_update_version = Some(info.version.clone());
                            }
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("Cập nhật & Khởi động lại")
                                            .size(12.0)
                                            .strong()
                                            .color(Color32::WHITE),
                                    )
                                    .fill(BLURPLE),
                                )
                                .clicked()
                            {
                                self.update_downloading_pct = Some(0);
                                self.update_status_msg = Some((
                                    false,
                                    format!("Đang tải v{}...", info.version),
                                ));
                                self.worker.send(NetCommand::InstallUpdate(info));
                            }
                        });
                    }
                });
            });
    }
}

impl eframe::App for DiscordLiteApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.process_events(&ctx);
        self.render_update_banner(ui);

        match self.state {
            ConnectionState::LoggedOut
            | ConnectionState::Connecting(_)
            | ConnectionState::AwaitingMfa { .. } => {
                self.render_login(ui);
            }
            ConnectionState::Connected => {
                self.render_chat_workspace(&ctx, ui);
            }
        }
    }
}

/// Draws a crisp vector QR matrix using `egui::Painter` (zero bitmap texture overhead).
fn draw_qr_matrix(ui: &mut egui::Ui, width: usize, modules: &[bool], display_size: f32) {
    let total_modules = (width + 8) as f32;
    let cell = (display_size / total_modules).floor().max(2.0);
    let box_size = cell * total_modules;
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(box_size), egui::Sense::hover());

    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, CornerRadius::same(8), Color32::WHITE);

    let origin = rect.min + Vec2::splat(4.0 * cell);
    for y in 0..width {
        for x in 0..width {
            if modules[y * width + x] {
                let min = Pos2::new(origin.x + x as f32 * cell, origin.y + y as f32 * cell);
                let max = Pos2::new(min.x + cell, min.y + cell);
                painter.rect_filled(Rect::from_min_max(min, max), 0.0, Color32::BLACK);
            }
        }
    }
}

fn settings_path() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(|base| PathBuf::from(base).join("DiscordLite").join("settings.json"))
}

fn load_local_settings() -> LocalUserSettings {
    let Some(path) = settings_path() else {
        return LocalUserSettings::default();
    };
    let Ok(raw) = std::fs::read_to_string(path) else {
        return LocalUserSettings::default();
    };
    let clean_raw = raw.trim_start_matches('\u{FEFF}');
    let Ok(val) = serde_json::from_str::<serde_json::Value>(clean_raw) else {
        return LocalUserSettings::default();
    };
    let status = val
        .get("status")
        .and_then(serde_json::Value::as_str)
        .map(PresenceStatus::from_discord_str)
        .unwrap_or(PresenceStatus::Online);
    let custom_status = val
        .get("custom_status")
        .and_then(serde_json::Value::as_str)
        .map(|s| s.chars().take(128).collect())
        .unwrap_or_default();
    let cozy_mode = val
        .get("cozy_mode")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(true);
    let input_device = val
        .get("input_device")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let output_device = val
        .get("output_device")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let defaults = LocalUserSettings::default();
    let output_gain = val
        .get("output_gain")
        .and_then(serde_json::Value::as_f64)
        .map(|v| sanitize_audio_gain(v as f32))
        .unwrap_or(defaults.output_gain);
    let mic_gain = val
        .get("mic_gain")
        .and_then(serde_json::Value::as_f64)
        .map(|v| sanitize_audio_gain(v as f32))
        .unwrap_or(defaults.mic_gain);
    let noise_gate = val
        .get("noise_gate")
        .and_then(serde_json::Value::as_f64)
        .map(|v| sanitize_noise_gate(v as f32))
        .unwrap_or(defaults.noise_gate);
    let desktop_shortcut_created = val
        .get("desktop_shortcut_created")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(defaults.desktop_shortcut_created);
    LocalUserSettings {
        preferred_status: status,
        custom_status,
        cozy_mode,
        input_device,
        output_device,
        output_gain,
        mic_gain,
        noise_gate,
        desktop_shortcut_created,
    }
}

pub(super) fn save_local_settings(settings: &LocalUserSettings) {
    let Some(path) = settings_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let body = serde_json::json!({
        "status": settings.preferred_status.as_discord_op3_str(),
        "custom_status": settings.custom_status,
        "cozy_mode": settings.cozy_mode,
        "input_device": settings.input_device,
        "output_device": settings.output_device,
        "output_gain": sanitize_audio_gain(settings.output_gain),
        "mic_gain": sanitize_audio_gain(settings.mic_gain),
        "noise_gate": sanitize_noise_gate(settings.noise_gate),
        "desktop_shortcut_created": settings.desktop_shortcut_created,
    });
    let _ = std::fs::write(path, body.to_string());
}
