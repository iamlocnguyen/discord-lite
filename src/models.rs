/// Maximum message length accepted by Discord REST API v10.
pub const MAX_MESSAGE_LEN: usize = 2000;

/// Maximum number of messages kept in RAM per channel to keep memory usage bounded.
pub const MAX_CACHED_MESSAGES: usize = 200;

/// Summary of a Discord server (guild) displayed in the left sidebar.
#[derive(Debug, Clone)]
pub struct GuildSummary {
    pub id: String,
    pub name: String,
    pub channels: Vec<ChannelSummary>,
}

/// Summary of a text channel, voice channel, or DM conversation.
#[derive(Debug, Clone)]
pub struct ChannelSummary {
    pub id: String,
    pub name: String,
    /// `true` for Discord Guild Voice channels (`type == 2`).
    pub is_voice: bool,
}

/// Normalized chat message rendered in the native chat pane.
#[derive(Debug, Clone)]
pub struct ChatMessage {
    pub id: String,
    pub channel_id: String,
    pub author_name: String,
    pub content: String,
    pub timestamp: String,
    pub attachments: Vec<String>,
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
    Connect { token: String },
    LoginPassword { email: String, password: String },
    SubmitMfa { ticket: String, code: String },
    StartQrLogin,
    Logout,
    LoadChannels { guild_id: String },
    LoadMessages { channel_id: String },
    SendMessage { channel_id: String, content: String },
    JoinVoice {
        guild_id: Option<String>,
        channel_id: String,
        channel_name: String,
    },
    LeaveVoice,
    SetMute(bool),
    SetDeafen(bool),
    StartScreenShare {
        quality: ScreenShareQuality,
    },
    StopScreenShare,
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
    GuildChannels {
        guild_id: String,
        channels: Vec<ChannelSummary>,
    },
    MessagesLoaded {
        channel_id: String,
        messages: Vec<ChatMessage>,
    },
    NewMessage(ChatMessage),
    MessageSent {
        channel_id: String,
    },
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
    Error(String),
    Disconnected(String),
}

/// Validates that a Discord ID is a numeric snowflake before interpolating into URLs.
///
/// Prevents path traversal or malformed REST endpoints (S2/S3).
pub fn is_valid_snowflake(id: &str) -> bool {
    let len = id.len();
    (15..=22).contains(&len) && id.bytes().all(|b| b.is_ascii_digit())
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
    if !trimmed
        .bytes()
        .all(|b| (0x21..=0x7E).contains(&b))
    {
        return Err("Token chứa khoảng trắng hoặc ký tự điều khiển không hợp lệ.".to_string());
    }
    Ok(trimmed.to_string())
}

/// Formats an ISO-8601 Discord timestamp into a compact `HH:MM` or `DD/MM HH:MM` string.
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
