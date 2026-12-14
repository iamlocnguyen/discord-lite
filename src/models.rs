use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

/// Maximum message length accepted by Discord REST API v10.
pub const MAX_MESSAGE_LEN: usize = 2000;

/// Maximum number of messages kept in RAM per channel to keep memory usage bounded.
pub const MAX_CACHED_MESSAGES: usize = 200;

/// Safe default per-file attachment upload limit (10 MiB) validated before reading into RAM.
pub const MAX_UPLOAD_BYTES: u64 = 10 * 1024 * 1024;

/// Correlation ID used to discard stale async fetch responses after channel switches.
pub type OpId = u64;

/// Discord guild role metadata used for colored names and user profile badges.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuildRole {
    pub id: String,
    pub name: String,
    /// 24-bit RGB integer (`0` means default/uncolored role).
    pub color: u32,
    pub position: i32,
}

/// Summary of a Discord server (guild) displayed in the left sidebar.
#[derive(Debug, Clone)]
pub struct GuildSummary {
    pub id: String,
    pub name: String,
    pub initials: String,
    pub channels: Vec<ChannelSummary>,
    pub roles: Vec<GuildRole>,
}

/// Summary of a text channel, announcement channel, category, voice channel, thread, or DM.
#[derive(Debug, Clone)]
pub struct ChannelSummary {
    pub id: String,
    pub name: String,
    pub topic: Option<String>,
    pub parent_id: Option<String>,
    pub position: i32,
    /// `true` for Discord Guild Voice channels (`type == 2`).
    pub is_voice: bool,
    /// `true` for Discord Channel Categories (`type == 4`).
    pub is_category: bool,
    /// `true` for Guild Public/Private Threads (`type == 11 || type == 12`).
    pub is_thread: bool,
    /// `true` when thread metadata marks the thread archived.
    pub archived: bool,
    /// `true` for Group DMs (`type == 3`).
    pub is_group_dm: bool,
}

/// Lightweight text summary of a Discord message embed so bot/link cards never appear blank.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmbedSummary {
    pub title: Option<String>,
    pub description: Option<String>,
    pub url: Option<String>,
    pub author_name: Option<String>,
    pub footer_text: Option<String>,
    pub color: Option<u32>,
}

/// Normalized attachment metadata for rendering clickable file chips without auto-downloading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentInfo {
    pub filename: String,
    pub url: String,
    pub size: u64,
}

/// Compact preview of a quoted/replied-to message shown above the reply body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageReplyPreview {
    pub message_id: String,
    pub author_name: String,
    pub content_snippet: String,
}

/// Canonical reaction key distinguishing Unicode emoji (`id == None`) from custom guild emoji.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EmojiKey {
    pub id: Option<String>,
    pub name: String,
}

impl EmojiKey {
    /// Creates a key for a standard Unicode emoji (e.g. `"👍"`).
    pub fn unicode(emoji: impl Into<String>) -> Self {
        Self {
            id: None,
            name: emoji.into(),
        }
    }

    /// Formats this emoji for Discord's `/reactions/{emoji}/@me` REST route segment.
    ///
    /// Custom guild emojis use `name:id`; Unicode emojis are UTF-8 percent-encoded.
    pub fn to_rest_segment(&self) -> String {
        match &self.id {
            Some(id) if !id.is_empty() => format!("{}:{id}", percent_encode_emoji(&self.name)),
            _ => percent_encode_emoji(&self.name),
        }
    }

    /// Returns a compact display label for reaction pills in the chat UI.
    pub fn display_label(&self) -> String {
        if self.id.is_some() {
            format!(":{}:", self.name)
        } else {
            self.name.clone()
        }
    }
}

/// Reaction pill count and self-reacted state attached to a [`ChatMessage`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageReaction {
    pub emoji: EmojiKey,
    pub count: u32,
    pub me: bool,
}

/// Normalized chat message rendered in the native chat pane.
#[derive(Debug, Clone)]
pub struct ChatMessage {
    pub id: String,
    pub channel_id: String,
    pub author_id: String,
    pub author_name: String,
    pub content: String,
    pub timestamp: String,
    pub timestamp_full: String,
    pub edited: bool,
    pub pinned: bool,
    pub is_system: bool,
    pub reply_to: Option<MessageReplyPreview>,
    pub reactions: Vec<MessageReaction>,
    pub attachments: Vec<AttachmentInfo>,
    pub embeds: Vec<EmbedSummary>,
    pub sticker_names: Vec<String>,
    pub forwarded_snippet: Option<String>,
    pub mentions_me: bool,
}

/// Partial update patch emitted by Gateway `MESSAGE_UPDATE`.
///
/// Only fields present in the payload (`Some(...)`) are applied so embed-resolution updates
/// never wipe existing author, timestamp, or attachment metadata.
#[derive(Debug, Clone)]
pub struct MessagePatch {
    pub id: String,
    pub channel_id: String,
    pub content: Option<String>,
    pub edited_timestamp: Option<Option<String>>,
    pub pinned: Option<bool>,
    pub attachments: Option<Vec<AttachmentInfo>>,
    pub embeds: Option<Vec<EmbedSummary>>,
}

/// Active user inside a guild voice channel or DM call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceParticipant {
    pub user_id: String,
    pub username: String,
    pub guild_id: Option<String>,
    pub channel_id: String,
    pub self_mute: bool,
    pub self_deaf: bool,
}

/// Online availability status displayed in the collapsible member sidebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum PresenceStatus {
    Online,
    Idle,
    Dnd,
    Offline,
    #[default]
    Unknown,
}

impl PresenceStatus {
    /// Parses a Discord presence status string (`online`, `idle`, `dnd`, `offline`).
    pub fn from_discord_str(raw: &str) -> Self {
        match raw {
            "online" => Self::Online,
            "idle" => Self::Idle,
            "dnd" => Self::Dnd,
            "offline" | "invisible" => Self::Offline,
            _ => Self::Unknown,
        }
    }

    /// Returns a localized Vietnamese group title for the member sidebar.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Online => "Trực tuyến",
            Self::Idle => "Tạm vắng",
            Self::Dnd => "Không làm phiền",
            Self::Offline => "Ẩn / Ngoại tuyến",
            Self::Unknown => "Hoạt động gần đây",
        }
    }

    /// Maps status to Discord Gateway Op 3 `d.status` string (uses `"invisible"` instead of `"offline"`).
    pub const fn as_discord_op3_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Dnd => "dnd",
            Self::Offline => "invisible",
            Self::Online | Self::Unknown => "online",
        }
    }
}

/// Discord user relationship kind parsed from `READY.relationships`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelationshipType {
    Friend,
    Blocked,
    IncomingRequest,
    OutgoingRequest,
}

impl RelationshipType {
    /// Converts Discord relationship `type` integer (`1..=4`) into [`RelationshipType`].
    pub const fn from_discord_u64(raw: u64) -> Option<Self> {
        match raw {
            1 => Some(Self::Friend),
            2 => Some(Self::Blocked),
            3 => Some(Self::IncomingRequest),
            4 => Some(Self::OutgoingRequest),
            _ => None,
        }
    }
}

/// Friend / relationship entry displayed in the DM Home ("Bạn bè") view.
#[derive(Debug, Clone)]
pub struct FriendInfo {
    pub user_id: String,
    pub username: String,
    pub relationship: RelationshipType,
    pub status: PresenceStatus,
    pub custom_status: Option<String>,
}

/// Local non-sensitive UI preferences persisted in `%LOCALAPPDATA%\DiscordLite\settings.json`.
#[derive(Debug, Clone)]
pub struct LocalUserSettings {
    pub preferred_status: PresenceStatus,
    pub custom_status: String,
    pub cozy_mode: bool,
    /// Selected WASAPI input device description (`None` = OS default).
    pub input_device: Option<String>,
    /// Selected WASAPI output device description (`None` = OS default).
    pub output_device: Option<String>,
    /// Speaker output volume multiplier (`0.0..=2.0`, default `1.0`).
    pub output_gain: f32,
    /// Microphone capture volume multiplier (`0.0..=2.0`, default `1.0`).
    pub mic_gain: f32,
    /// Smooth RMS noise gate threshold (`0.0..=0.2`, `0.0` = disabled).
    pub noise_gate: f32,
    /// Tracks whether the first-run Desktop shortcut was already created (respects manual deletion).
    pub desktop_shortcut_created: bool,
}

impl Default for LocalUserSettings {
    fn default() -> Self {
        Self {
            preferred_status: PresenceStatus::Online,
            custom_status: String::new(),
            cozy_mode: true,
            input_device: None,
            output_device: None,
            output_gain: 1.0,
            mic_gain: 1.0,
            noise_gate: 0.0,
            desktop_shortcut_created: false,
        }
    }
}

/// Snapshot of an active or ringing DM / Group DM call from Gateway `CALL_CREATE`/`CALL_UPDATE`.
#[derive(Debug, Clone)]
pub struct DmCallInfo {
    pub channel_id: String,
    pub message_id: Option<String>,
    pub ringing_user_ids: Vec<String>,
    pub participant_ids: Vec<String>,
}

/// Member entry displayed in the collapsible right-hand member sidebar.
#[derive(Debug, Clone)]
pub struct MemberInfo {
    pub user_id: String,
    pub username: String,
    pub status: PresenceStatus,
    pub role_ids: Vec<String>,
    pub custom_status: Option<String>,
}

/// Per-guild mute and channel notification override state from Discord user settings.
#[derive(Debug, Clone, Default)]
pub struct GuildMuteSettings {
    pub muted: bool,
    pub muted_channels: HashSet<String>,
}

/// Detailed user profile snapshot displayed in the User Profile Popover.
#[derive(Debug, Clone)]
pub struct UserProfileSummary {
    pub user_id: String,
    pub username: String,
    pub bio: Option<String>,
    pub custom_status: Option<String>,
    pub roles: Vec<GuildRole>,
    pub relationship: Option<RelationshipType>,
    pub status: PresenceStatus,
}

/// Action requested from the Friends Home or User Profile Popover.
#[derive(Debug, Clone)]
pub enum RelationshipAction {
    SendRequest { username: String },
    Accept,
    RemoveOrDecline,
    Block,
}

/// Per-channel read marker and mention count received from `READY.read_state`.
#[derive(Debug, Clone)]
pub struct ChannelReadState {
    pub channel_id: String,
    pub last_read_message_id: Option<String>,
    pub mention_count: u32,
}

/// Real-time typing notification emitted by Gateway `TYPING_START`.
#[derive(Debug, Clone)]
pub struct TypingNotice {
    pub channel_id: String,
    pub user_id: String,
    pub username: String,
}

/// Quality presets for native Go Live H.264 screen sharing.
///
/// Defaults to [`Self::FullHd1080p30`] for crisp desktop text at reasonable CPU usage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScreenShareQuality {
    /// Downscaled up to 1280x720 at 30 FPS (3.0 Mbps) for low CPU / limited bandwidth.
    Hd720p30,
    /// Up to 1920x1080 at 30 FPS (6.0 Mbps) — default sharp desktop preset.
    #[default]
    FullHd1080p30,
    /// Native monitor resolution (even-aligned, no downscale) at 30 FPS (8.0 Mbps).
    Source30,
}

impl ScreenShareQuality {
    /// Ordered list of presets displayed in the UI selector.
    pub const ALL: [Self; 3] = [Self::Hd720p30, Self::FullHd1080p30, Self::Source30];

    /// Short human-readable label for the UI dropdown and status bar.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Hd720p30 => "720p 30fps",
            Self::FullHd1080p30 => "1080p 30fps",
            Self::Source30 => "Gốc 30fps",
        }
    }

    /// Returns `(max_dims, fps, target_bitrate_bps, op12_max_bitrate_bps)` for this preset.
    ///
    /// `max_dims == None` means preserve the monitor's native resolution without downscaling.
    pub const fn profile(self) -> (Option<(usize, usize)>, u32, u32, u32) {
        match self {
            Self::Hd720p30 => (Some((1280, 720)), 30, 3_000_000, 3_500_000),
            Self::FullHd1080p30 => (Some((1920, 1080)), 30, 6_000_000, 6_500_000),
            Self::Source30 => (None, 30, 8_000_000, 9_000_000),
        }
    }
}

/// Commands sent from the synchronous `egui` UI thread to the `tokio` worker thread.
#[derive(Debug)]
pub enum NetCommand {
    Connect {
        token: String,
    },
    LoginPassword {
        email: String,
        password: String,
    },
    SubmitMfa {
        ticket: String,
        code: String,
    },
    StartQrLogin,
    Logout,
    LoadChannels {
        guild_id: String,
    },
    LoadMessages {
        op_id: OpId,
        channel_id: String,
    },
    LoadOlderMessages {
        op_id: OpId,
        channel_id: String,
        before_id: String,
    },
    LoadMessagesAround {
        op_id: OpId,
        channel_id: String,
        around_id: String,
    },
    LoadPinnedMessages {
        op_id: OpId,
        channel_id: String,
    },
    PinMessage {
        channel_id: String,
        message_id: String,
        pin: bool,
    },
    SearchMessages {
        op_id: OpId,
        guild_id: Option<String>,
        channel_id: String,
        query: String,
    },
    SendMessage {
        op_id: OpId,
        channel_id: String,
        content: String,
        reply_to_message_id: Option<String>,
        attachment_paths: Vec<PathBuf>,
    },
    EditMessage {
        channel_id: String,
        message_id: String,
        content: String,
    },
    DeleteMessage {
        channel_id: String,
        message_id: String,
    },
    ToggleReaction {
        channel_id: String,
        message_id: String,
        emoji: EmojiKey,
        add: bool,
    },
    SendTyping {
        channel_id: String,
    },
    AckMessage {
        channel_id: String,
        message_id: String,
    },
    MarkGuildRead {
        channels: Vec<(String, String)>,
    },
    SetGuildMuted {
        guild_id: String,
        muted: bool,
    },
    SetChannelMuted {
        guild_id: String,
        channel_id: String,
        muted: bool,
    },
    CreateThreadFromMessage {
        channel_id: String,
        message_id: String,
        name: String,
    },
    UpdateRelationship {
        user_id: Option<String>,
        action: RelationshipAction,
    },
    CreateGroupDm {
        recipient_ids: Vec<String>,
        name: Option<String>,
    },
    FetchUserProfile {
        op_id: OpId,
        guild_id: Option<String>,
        user_id: String,
    },
    SetPresence {
        status: PresenceStatus,
        custom_status: String,
    },
    SetAudioDevices {
        input_device: Option<String>,
        output_device: Option<String>,
    },
    SetAudioTuning {
        output_gain: f32,
        mic_gain: f32,
        noise_gate: f32,
    },
    StartMicTest {
        input_device: Option<String>,
    },
    StopMicTest,
    OpenDmWithUser {
        user_id: String,
    },
    JoinVoice {
        guild_id: Option<String>,
        channel_id: String,
        channel_name: String,
    },
    DeclineDmCall {
        channel_id: String,
    },
    LeaveVoice,
    SetMute(bool),
    SetDeafen(bool),
    StartScreenShare {
        quality: ScreenShareQuality,
    },
    StopScreenShare,
    CheckForUpdates {
        manual: bool,
    },
    InstallUpdate(crate::updater::ReleaseUpdateInfo),
}

/// Internal voice & Go Live stream signaling events received from the Main Gateway.
#[derive(Debug, Clone)]
pub enum GatewayVoiceSignal {
    StateUpdate {
        user_id: String,
        session_id: String,
        channel_id: Option<String>,
    },
    ServerUpdate {
        guild_id: Option<String>,
        channel_id: Option<String>,
        token: String,
        endpoint: Option<String>,
    },
    StreamCreate {
        stream_key: String,
        rtc_server_id: String,
        rtc_channel_id: String,
    },
    StreamServerUpdate {
        stream_key: String,
        token: String,
        endpoint: Option<String>,
    },
}

/// Events sent from the `tokio` worker thread back to the `egui` UI thread.
#[derive(Debug)]
pub enum NetEvent {
    Status(String),
    MfaRequired {
        ticket: String,
    },
    QrLoading,
    QrReady {
        url: String,
    },
    QrScanned {
        username: String,
    },
    QrError(String),
    Connected {
        user_id: String,
        username: String,
        guilds: Vec<GuildSummary>,
        dms: Vec<ChannelSummary>,
    },
    ReadStatesLoaded(Vec<ChannelReadState>),
    VoiceStatesSnapshot(Vec<VoiceParticipant>),
    MembersLoaded {
        guild_id: String,
        members: Vec<MemberInfo>,
    },
    GuildChannels {
        guild_id: String,
        channels: Vec<ChannelSummary>,
    },
    MessagesLoaded {
        op_id: OpId,
        channel_id: String,
        messages: Vec<ChatMessage>,
    },
    OlderMessagesLoaded {
        op_id: OpId,
        channel_id: String,
        messages: Vec<ChatMessage>,
        has_more: bool,
    },
    MessagesAroundLoaded {
        op_id: OpId,
        channel_id: String,
        focus_message_id: String,
        messages: Vec<ChatMessage>,
        has_more_before: bool,
        has_more_after: bool,
    },
    PinnedMessagesLoaded {
        op_id: OpId,
        channel_id: String,
        messages: Vec<ChatMessage>,
    },
    ChannelPinsUpdated {
        channel_id: String,
    },
    ChannelTopicUpdated {
        guild_id: Option<String>,
        channel_id: String,
        topic: Option<String>,
    },
    SearchResultsLoaded {
        op_id: OpId,
        channel_id: String,
        query: String,
        total_results: u32,
        messages: Vec<ChatMessage>,
    },
    RelationshipsLoaded(Vec<FriendInfo>),
    RelationshipUpdated(FriendInfo),
    RelationshipRemoved {
        user_id: String,
    },
    GuildSettingsLoaded(HashMap<String, GuildMuteSettings>),
    GuildMutedUpdated {
        guild_id: String,
        muted: bool,
    },
    ChannelMutedUpdated {
        guild_id: String,
        channel_id: String,
        muted: bool,
    },
    GuildMarkedRead {
        channel_ids: Vec<String>,
    },
    ThreadCreated {
        guild_id: String,
        thread: ChannelSummary,
    },
    ThreadUpdated {
        guild_id: String,
        thread: ChannelSummary,
    },
    ThreadDeleted {
        guild_id: String,
        thread_id: String,
    },
    UserProfileLoaded {
        op_id: OpId,
        profile: UserProfileSummary,
    },
    VoiceSpeaking {
        user_id: String,
        speaking: bool,
    },
    DmChannelOpened(ChannelSummary),
    NewMessage(Box<ChatMessage>),
    MessageUpdated(MessagePatch),
    MessageDeleted {
        channel_id: String,
        message_id: String,
    },
    MessagesBulkDeleted {
        channel_id: String,
        message_ids: Vec<String>,
    },
    ReactionAdded {
        channel_id: String,
        message_id: String,
        user_id: String,
        emoji: EmojiKey,
    },
    ReactionRemoved {
        channel_id: String,
        message_id: String,
        user_id: String,
        emoji: EmojiKey,
    },
    ReactionRemovedAll {
        channel_id: String,
        message_id: String,
    },
    ReactionRemovedEmoji {
        channel_id: String,
        message_id: String,
        emoji: EmojiKey,
    },
    TypingStarted(TypingNotice),
    VoiceStateChanged {
        user_id: String,
        username: String,
        guild_id: Option<String>,
        channel_id: Option<String>,
        self_mute: bool,
        self_deaf: bool,
    },
    PresenceUpdated {
        guild_id: Option<String>,
        member: MemberInfo,
    },
    ChannelAcked {
        channel_id: String,
        message_id: String,
    },
    MessageSent {
        op_id: OpId,
        channel_id: String,
    },
    SendMessageFailed {
        op_id: OpId,
        channel_id: String,
        error: String,
    },
    DmCallUpdated(DmCallInfo),
    DmCallDeleted {
        channel_id: String,
        message_id: Option<String>,
    },
    MicTestLevel(f32),
    VoiceStatus {
        channel_name: String,
        status: String,
        dave_active: bool,
    },
    VoiceDisconnected(Option<String>),
    ScreenShareStatus {
        active: bool,
        status: String,
    },
    UpdateAvailable(crate::updater::ReleaseUpdateInfo),
    UpdateUpToDate {
        manual: bool,
    },
    UpdateDownloadProgress(u8),
    UpdateError {
        manual: bool,
        message: String,
    },
    UpdateRestarting,
    Error(String),
    Disconnected(String),
}

/// Clamps speaker/microphone gain multipliers into safe finite bounds (`0.0..=2.0`).
pub fn sanitize_audio_gain(v: f32) -> f32 {
    if v.is_finite() {
        v.clamp(0.0, 2.0)
    } else {
        1.0
    }
}

/// Clamps RMS noise gate threshold into safe finite bounds (`0.0..=0.2`).
pub fn sanitize_noise_gate(v: f32) -> f32 {
    if v.is_finite() {
        v.clamp(0.0, 0.2)
    } else {
        0.0
    }
}

/// Validates that a Discord ID is a numeric snowflake before interpolating into URLs.
///
/// Prevents path traversal or malformed REST endpoints (S2/S3).
pub fn is_valid_snowflake(id: &str) -> bool {
    let len = id.len();
    (15..=22).contains(&len) && id.bytes().all(|b| b.is_ascii_digit())
}

/// Parses a Discord snowflake ID into `u64` for chronological ordering and read-state checks.
pub fn parse_snowflake_u64(id: &str) -> Option<u64> {
    if is_valid_snowflake(id) {
        id.parse::<u64>().ok()
    } else {
        None
    }
}

/// Validates and trims a raw Discord token at the UI/worker boundary.
///
/// Rejects empty strings and control characters (e.g. CR/LF) that would break
/// HTTP Authorization headers (S1/S2/S3).
///
/// # Errors
/// Returns a Vietnamese user-facing error message if the token is invalid.
pub fn validate_token(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_matches('"');
    if trimmed.is_empty() {
        return Err("Token không được để trống.".to_string());
    }
    if trimmed.len() < 20 || trimmed.len() > 256 {
        return Err("Độ dài token không hợp lệ.".to_string());
    }
    if !trimmed.bytes().all(|b| (0x21..=0x7E).contains(&b)) {
        return Err("Token chứa khoảng trắng hoặc ký tự điều khiển không hợp lệ.".to_string());
    }
    Ok(trimmed.to_string())
}

/// Checks whether a URL is safe to open in the user's browser (`http://` or `https://` only).
///
/// Rejects `javascript:`, `file://`, UNC paths, whitespace, and control characters (S3).
pub fn is_safe_https_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 {
        return false;
    }
    if trimmed
        .bytes()
        .any(|b| b <= 0x20 || b == 0x7F || b == b'\\')
    {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    (lower.starts_with("https://") && trimmed.len() > "https://".len())
        || (lower.starts_with("http://") && trimmed.len() > "http://".len())
}

/// Strips path separators, traversal segments, and control characters from an attachment name.
pub fn sanitize_filename(raw: &str) -> String {
    let leaf = raw.rsplit(['/', '\\']).next().unwrap_or(raw);
    let cleaned: String = leaf
        .chars()
        .filter(|&c| !c.is_control() && c != '/' && c != '\\')
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        "file".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Percent-encodes an emoji string (UTF-8 bytes) for Discord reaction REST paths.
pub fn percent_encode_emoji(raw: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(raw.len() * 3);
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
    out
}

/// Computes up to 2 uppercase initials from a guild or user name for Option A vector avatars.
pub fn guild_initials(name: &str) -> String {
    initials_of(name, "SV")
}

/// Computes up to 2 uppercase initials from any display name, returning `fallback` when empty.
pub fn initials_of(name: &str, fallback: &str) -> String {
    let mut out = String::new();
    for word in name.split_whitespace() {
        if let Some(ch) = word.chars().find(|c| c.is_alphanumeric()) {
            for upper in ch.to_uppercase() {
                out.push(upper);
            }
            if out.chars().count() >= 2 {
                return out.chars().take(2).collect();
            }
        }
    }
    if out.is_empty() {
        fallback.to_string()
    } else {
        out
    }
}

/// Deterministically picks a pleasant Discord avatar/badge RGB color from a snowflake or name.
pub fn avatar_color_rgb(key: &str) -> (u8, u8, u8) {
    const PALETTE: [(u8, u8, u8); 7] = [
        (88, 101, 242),  // Blurple
        (35, 165, 90),   // Green
        (235, 69, 158),  // Fuchsia
        (242, 63, 66),   // Red
        (230, 126, 34),  // Orange
        (0, 168, 252),   // Cyan
        (155, 89, 182),  // Purple
    ];
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in key.bytes() {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    PALETTE[(hash as usize) % PALETTE.len()]
}

/// Local calendar date + time `(year, month, day, hour, minute)` extracted from a Discord snowflake.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalTimestampParts {
    pub year: i32,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub epoch_ms: u64,
}

/// Extracts local date & time from a Discord snowflake ID using Windows timezone conversion.
/// Converts a Unix timestamp (seconds) into `(year, month, day, hour, minute)` in local time on Windows,
/// or UTC on non-Windows platforms.
#[cfg(windows)]
fn unix_secs_to_parts(unix_secs: u64) -> Option<(i32, u8, u8, u8, u8)> {
    // Windows FILETIME counts 100ns intervals since 1601-01-01; Unix epoch offset is 11644473600s.
    const UNIX_TO_WIN_EPOCH_100NS: u64 = 116_444_736_000_000_000;
    let ft_ticks = unix_secs
        .saturating_mul(10_000_000)
        .saturating_add(UNIX_TO_WIN_EPOCH_100NS);
    let ft = windows_sys::Win32::Foundation::FILETIME {
        dwLowDateTime: ft_ticks as u32,
        dwHighDateTime: (ft_ticks >> 32) as u32,
    };
    let mut utc_st: windows_sys::Win32::Foundation::SYSTEMTIME = unsafe { std::mem::zeroed() };
    let mut local_st: windows_sys::Win32::Foundation::SYSTEMTIME = unsafe { std::mem::zeroed() };
    // SAFETY: All structs are stack-allocated and properly aligned Win32 POD types.
    let ok_utc = unsafe {
        windows_sys::Win32::System::Time::FileTimeToSystemTime(&ft, &mut utc_st)
    };
    if ok_utc == 0 {
        return None;
    }
    let ok_local = unsafe {
        windows_sys::Win32::System::Time::SystemTimeToTzSpecificLocalTime(
            std::ptr::null(),
            &utc_st,
            &mut local_st,
        )
    };
    let st = if ok_local != 0 { local_st } else { utc_st };
    Some((
        st.wYear as i32,
        st.wMonth as u8,
        st.wDay as u8,
        st.wHour as u8,
        st.wMinute as u8,
    ))
}

#[cfg(not(windows))]
fn unix_secs_to_parts(unix_secs: u64) -> Option<(i32, u8, u8, u8, u8)> {
    let days = (unix_secs / 86_400) as i64;
    let secs_of_day = unix_secs % 86_400;
    let hour = (secs_of_day / 3_600) as u8;
    let minute = ((secs_of_day % 3_600) / 60) as u8;

    // Howard Hinnant's civil_from_days algorithm (days since 1970-01-01).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u8;
    let year = (y + if m <= 2 { 1 } else { 0 }) as i32;
    Some((year, m, d, hour, minute))
}

/// Converts a Discord snowflake ID into local calendar components.
///
/// Discord snowflakes encode UTC milliseconds since `2015-01-01T00:00:00Z` in bits `22..`.
/// Falls back cleanly to `None` if `id` is not a valid snowflake.
pub fn snowflake_local_parts(id: &str) -> Option<LocalTimestampParts> {
    let snow = parse_snowflake_u64(id)?;
    const DISCORD_EPOCH_MS: u64 = 1_420_070_400_000;
    let unix_ms = (snow >> 22).saturating_add(DISCORD_EPOCH_MS);
    let (year, month, day, hour, minute) = unix_secs_to_parts(unix_ms / 1_000)?;

    Some(LocalTimestampParts {
        year,
        month,
        day,
        hour,
        minute,
        epoch_ms: unix_ms,
    })
}

/// Formats a Unix epoch timestamp (seconds) into local `DD/MM/YYYY HH:MM` for `<t:unix:...>` tags.
pub fn format_unix_local(unix_secs: i64) -> String {
    if unix_secs < 0 {
        return "Thời gian không hợp lệ".to_string();
    }
    match unix_secs_to_parts(unix_secs as u64) {
        Some((year, month, day, hour, minute)) => {
            format!("{day:02}/{month:02}/{year:04} {hour:02}:{minute:02}")
        }
        None => format!("{unix_secs}"),
    }
}

/// Formats an ISO-8601 Discord timestamp into a compact `MM-DD HH:MM` string.
pub fn format_short_time(iso: &str) -> String {
    // Example input: "2026-12-11T07:42:00.123000+00:00"
    if iso.len() >= 16 && iso.as_bytes()[10] == b'T' {
        let month_day = &iso[5..10];
        let hh_mm = &iso[11..16];
        format!("{month_day} {hh_mm}")
    } else {
        iso.to_string()
    }
}

/// Formats an ISO-8601 Discord timestamp into `DD/MM/YYYY HH:MM` for hover tooltips.
pub fn format_full_time(iso: &str) -> String {
    if iso.len() >= 16 && iso.as_bytes()[10] == b'T' {
        let year = &iso[0..4];
        let month = &iso[5..7];
        let day = &iso[8..10];
        let hh_mm = &iso[11..16];
        format!("{day}/{month}/{year} {hh_mm} UTC")
    } else {
        iso.to_string()
    }
}

/// Returns the highest-positioned non-zero RGB role color for a guild member.
pub fn highest_role_color(roles: &[GuildRole], member_role_ids: &[String]) -> Option<u32> {
    member_role_ids
        .iter()
        .filter_map(|rid| roles.iter().find(|r| &r.id == rid && r.color != 0))
        .max_by_key(|r| r.position)
        .map(|r| r.color)
}

/// Validates a target username when sending a friend request (S1/S2/S3).
///
/// Supports modern Discord handles (`alice`) or legacy `name#1234` tags.
///
/// # Errors
/// Returns a Vietnamese error message if empty, over 37 chars, or containing control chars.
pub fn validate_friend_username(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Tên người dùng kết bạn không được để trống.".to_string());
    }
    if trimmed.chars().count() > 37 {
        return Err("Tên người dùng quá dài (tối đa 37 ký tự).".to_string());
    }
    if trimmed.chars().any(char::is_control) {
        return Err("Tên người dùng chứa ký tự điều khiển không hợp lệ.".to_string());
    }
    Ok(trimmed.to_string())
}

/// Validates a Discord thread title (`1..=100` chars, no control chars) before REST calls (S1/S2).
///
/// # Errors
/// Returns a Vietnamese error message if blank or longer than 100 characters.
pub fn validate_thread_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Tên chủ đề (Thread) không được để trống.".to_string());
    }
    if trimmed.chars().count() > 100 {
        return Err("Tên chủ đề tối đa 100 ký tự.".to_string());
    }
    if trimmed.chars().any(char::is_control) {
        return Err("Tên chủ đề chứa ký tự không hợp lệ.".to_string());
    }
    Ok(trimmed.to_string())
}

/// Validates and trims custom status text (`<= 128` chars, single line) for `Op 3` (S2/S3).
///
/// # Errors
/// Returns a Vietnamese error message if longer than 128 characters.
pub fn validate_custom_status(raw: &str) -> Result<String, String> {
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = cleaned.trim().to_string();
    if trimmed.chars().count() > 128 {
        return Err("Trạng thái tuỳ chỉnh tối đa 128 ký tự.".to_string());
    }
    Ok(trimmed)
}

/// Formats byte counts into compact human-readable units (`B`, `KB`, `MB`).
pub fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}
