use std::path::PathBuf;
use std::time::Duration;

use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue, USER_AGENT};
use reqwest::multipart::{Form, Part};
use serde::Deserialize;

use crate::models::{
    AttachmentInfo, ChannelSummary, ChatMessage, EmbedSummary, EmojiKey, MAX_MESSAGE_LEN,
    MAX_UPLOAD_BYTES, MessageReaction, MessageReplyPreview, format_full_time, format_short_time,
    is_valid_snowflake, sanitize_filename, validate_friend_username, validate_thread_name,
};

const API_BASE: &str = "https://discord.com/api/v10";
const CLIENT_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// Outcome of `POST /api/v10/auth/login` with email and password.
#[derive(Debug)]
pub enum LoginOutcome {
    Token(String),
    MfaRequired { ticket: String },
    CaptchaRequired,
}

/// Authenticates directly against Discord's `POST /api/v10/auth/login` endpoint.
///
/// Validates non-empty credentials before sending. Never logs email, password, or token.
///
/// # Errors
/// Returns a Vietnamese error message on validation failure, bad credentials, HTTP 429, or network error.
pub async fn login_with_password(email: &str, password: &str) -> Result<LoginOutcome, String> {
    let login = email.trim();
    if login.is_empty() || password.is_empty() {
        return Err("Vui lòng nhập đầy đủ Email/SĐT và Mật khẩu.".to_string());
    }

    let client = build_unauth_client()?;
    let resp = client
        .post(format!("{API_BASE}/auth/login"))
        .header(CONTENT_TYPE, "application/json")
        .json(&serde_json::json!({
            "login": login,
            "password": password,
            "undelete": false,
        }))
        .send()
        .await
        .map_err(|e| format!("Lỗi mạng khi đăng nhập: {e}"))?;

    let status = resp.status().as_u16();
    let body: serde_json::Value = resp
        .json()
        .await
        .unwrap_or_else(|_| serde_json::json!({}));

    if body.get("captcha_key").is_some() {
        return Ok(LoginOutcome::CaptchaRequired);
    }

    if (200..300).contains(&status) {
        if let Some(tok) = body.get("token").and_then(serde_json::Value::as_str) {
            return Ok(LoginOutcome::Token(tok.to_string()));
        }
        if body.get("mfa").and_then(serde_json::Value::as_bool) == Some(true)
            && let Some(ticket) = body.get("ticket").and_then(serde_json::Value::as_str)
        {
            return Ok(LoginOutcome::MfaRequired {
                ticket: ticket.to_string(),
            });
        }
        return Err("Phản hồi đăng nhập không xác định từ Discord.".to_string());
    }

    if status == 429 {
        let retry = body
            .get("retry_after")
            .and_then(serde_json::Value::as_f64)
            .unwrap_or(5.0);
        return Err(format!(
            "Bạn thử đăng nhập quá nhanh (HTTP 429). Vui lòng chờ {retry:.0}s."
        ));
    }

    let msg = body
        .get("message")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("Sai email hoặc mật khẩu.");
    Err(format!("Đăng nhập thất bại (HTTP {status}): {msg}"))
}

/// Submits a 6-digit 2FA TOTP code to `POST /api/v10/auth/mfa/totp`.
///
/// # Errors
/// Returns a Vietnamese error message on invalid code format, wrong code, or network failure.
pub async fn submit_mfa_totp(ticket: &str, code: &str) -> Result<String, String> {
    let clean_code: String = code.chars().filter(|c| !c.is_whitespace()).collect();
    if clean_code.len() != 6 || !clean_code.bytes().all(|b| b.is_ascii_digit()) {
        return Err("Mã xác thực 2FA phải gồm đúng 6 chữ số.".to_string());
    }

    let client = build_unauth_client()?;
    let resp = client
        .post(format!("{API_BASE}/auth/mfa/totp"))
        .header(CONTENT_TYPE, "application/json")
        .json(&serde_json::json!({
            "code": clean_code,
            "ticket": ticket,
        }))
        .send()
        .await
        .map_err(|e| format!("Lỗi mạng khi xác thực 2FA: {e}"))?;

    let status = resp.status().as_u16();
    let body: serde_json::Value = resp
        .json()
        .await
        .unwrap_or_else(|_| serde_json::json!({}));

    if (200..300).contains(&status)
        && let Some(tok) = body.get("token").and_then(serde_json::Value::as_str)
    {
        return Ok(tok.to_string());
    }

    let msg = body
        .get("message")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("Mã 2FA không đúng hoặc đã hết hạn.");
    Err(format!("Xác thực 2FA thất bại (HTTP {status}): {msg}"))
}

/// Builds a short-timeout unauthenticated HTTP client for login endpoints.
fn build_unauth_client() -> Result<reqwest::Client, String> {
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(CLIENT_UA));
    reqwest::Client::builder()
        .default_headers(headers)
        .timeout(Duration::from_secs(15))
        .connect_timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| format!("Không khởi tạo được HTTP client: {e}"))
}

/// Asynchronous Discord REST API v10 client.
///
/// Uses Windows SChannel (`native-tls`) and enforces timeouts, snowflake validation,
/// and friendly error mapping (401/403/413/429). Never logs the token.
#[derive(Clone)]
pub struct DiscordRest {
    client: reqwest::Client,
}

#[derive(Deserialize)]
struct ApiChannel {
    id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    topic: Option<String>,
    #[serde(rename = "type", default)]
    kind: u8,
    #[serde(default)]
    parent_id: Option<String>,
    #[serde(default)]
    position: i32,
}

#[derive(Deserialize)]
struct ApiUser {
    #[serde(default)]
    id: String,
    #[serde(default)]
    username: String,
    #[serde(default)]
    global_name: Option<String>,
}

#[derive(Deserialize)]
struct ApiAttachment {
    #[serde(default)]
    filename: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    size: u64,
}

#[derive(Deserialize)]
struct ApiEmoji {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    name: Option<String>,
}

#[derive(Deserialize)]
struct ApiReaction {
    emoji: ApiEmoji,
    #[serde(default)]
    count: u32,
    #[serde(default)]
    me: bool,
}

#[derive(Deserialize)]
struct ApiReferencedMessage {
    id: String,
    author: ApiUser,
    #[serde(default)]
    content: String,
}

#[derive(Deserialize)]
struct ApiEmbedAuthor {
    #[serde(default)]
    name: Option<String>,
}

#[derive(Deserialize)]
struct ApiEmbedFooter {
    #[serde(default)]
    text: Option<String>,
}

#[derive(Deserialize)]
struct ApiEmbed {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    color: Option<u32>,
    #[serde(default)]
    author: Option<ApiEmbedAuthor>,
    #[serde(default)]
    footer: Option<ApiEmbedFooter>,
}

#[derive(Deserialize)]
struct ApiStickerItem {
    #[serde(default)]
    name: String,
}

#[derive(Deserialize)]
struct ApiSnapshotInner {
    #[serde(default)]
    content: String,
}

#[derive(Deserialize)]
struct ApiMessageSnapshot {
    #[serde(default)]
    message: Option<ApiSnapshotInner>,
}

#[derive(Deserialize)]
struct ApiMessage {
    id: String,
    channel_id: String,
    #[serde(rename = "type", default)]
    kind: u8,
    author: ApiUser,
    #[serde(default)]
    content: String,
    #[serde(default)]
    timestamp: String,
    #[serde(default)]
    edited_timestamp: Option<String>,
    #[serde(default)]
    pinned: bool,
    #[serde(default)]
    attachments: Vec<ApiAttachment>,
    #[serde(default)]
    embeds: Vec<ApiEmbed>,
    #[serde(default)]
    sticker_items: Vec<ApiStickerItem>,
    #[serde(default)]
    message_snapshots: Vec<ApiMessageSnapshot>,
    #[serde(default)]
    reactions: Vec<ApiReaction>,
    #[serde(default)]
    referenced_message: Option<Box<ApiReferencedMessage>>,
    #[serde(default)]
    mention_everyone: bool,
    #[serde(default)]
    mentions: Vec<ApiUser>,
}

#[derive(Deserialize)]
struct ApiPinItem {
    message: ApiMessage,
}

#[derive(Deserialize)]
struct ApiPinsPage {
    #[serde(default)]
    items: Vec<ApiPinItem>,
}

#[derive(Deserialize)]
struct ApiSearchResponse {
    #[serde(default)]
    total_results: u32,
    #[serde(default)]
    messages: Vec<Vec<ApiMessage>>,
}

#[derive(Deserialize)]
struct RateLimitBody {
    #[serde(default)]
    retry_after: f64,
}

impl DiscordRest {
    /// Builds a `DiscordRest` client authenticated with `token`.
    ///
    /// # Errors
    /// Returns an error string if the Authorization header is invalid or the TLS client fails.
    pub fn new(token: &str) -> Result<Self, String> {
        let mut headers = HeaderMap::new();
        let auth_val = HeaderValue::from_str(token)
            .map_err(|_| "Token chứa ký tự không hợp lệ cho HTTP header.".to_string())?;
        headers.insert(AUTHORIZATION, auth_val);
        headers.insert(USER_AGENT, HeaderValue::from_static(CLIENT_UA));

        let client = reqwest::Client::builder()
            .default_headers(headers)
            .timeout(Duration::from_secs(30))
            .connect_timeout(Duration::from_secs(10))
            .build()
            .map_err(|e| format!("Không khởi tạo được HTTP client: {e}"))?;

        Ok(Self { client })
    }

    /// Fetches text, announcement, category, and voice channels for `guild_id`.
    ///
    /// # Errors
    /// Returns a Vietnamese error message on invalid ID, HTTP error, or network failure.
    pub async fn fetch_guild_channels(&self, guild_id: &str) -> Result<Vec<ChannelSummary>, String> {
        if !is_valid_snowflake(guild_id) {
            return Err("Guild ID không hợp lệ.".to_string());
        }
        let url = format!("{API_BASE}/guilds/{guild_id}/channels");
        let resp = self
            .client
            .get(url)
            .send()
            .await
            .map_err(|e| format!("Lỗi mạng khi tải danh sách kênh: {e}"))?;

        let resp = check_response(resp).await?;
        let mut raw: Vec<ApiChannel> = resp
            .json()
            .await
            .map_err(|e| format!("Lỗi đọc JSON danh sách kênh: {e}"))?;

        // Keep categories (4), text/announcement (0, 5), and voice (2).
        raw.retain(|c| matches!(c.kind, 0 | 2 | 4 | 5));
        raw.sort_by_key(|c| (c.kind == 2, c.position));

        Ok(raw
            .into_iter()
            .map(|c| ChannelSummary {
                id: c.id,
                name: c.name.unwrap_or_else(|| "kênh-không-tên".to_string()),
                topic: c.topic.filter(|t| !t.trim().is_empty()),
                parent_id: c.parent_id,
                position: c.position,
                is_voice: c.kind == 2,
                is_category: c.kind == 4,
                is_thread: false,
                archived: false,
                is_group_dm: false,
            })
            .collect())
    }

    /// Fetches up to `limit` (1..=100) messages centered around `around_id` for search/reply jumps.
    ///
    /// # Errors
    /// Returns a Vietnamese error message on invalid IDs, permission error, or network failure.
    pub async fn fetch_messages_around(
        &self,
        channel_id: &str,
        around_id: &str,
        limit: u8,
        self_user_id: &str,
    ) -> Result<Vec<ChatMessage>, String> {
        if !is_valid_snowflake(channel_id) || !is_valid_snowflake(around_id) {
            return Err("ID kênh hoặc tin nhắn đích không hợp lệ.".to_string());
        }
        let clamped = limit.clamp(1, 100);
        let url = format!("{API_BASE}/channels/{channel_id}/messages");
        let resp = self
            .client
            .get(url)
            .query(&[("around", around_id), ("limit", &clamped.to_string())])
            .send()
            .await
            .map_err(|e| format!("Lỗi mạng khi nhảy tới tin nhắn: {e}"))?;
        let resp = check_response(resp).await?;
        let mut raw: Vec<ApiMessage> = resp
            .json()
            .await
            .map_err(|e| format!("Lỗi đọc JSON tin nhắn: {e}"))?;
        raw.reverse();
        Ok(raw
            .into_iter()
            .map(|m| into_chat_message(m, self_user_id))
            .collect())
    }

    /// Fetches pinned messages for `channel_id` using `/messages/pins` (with `/pins` fallback on 404).
    ///
    /// # Errors
    /// Returns a Vietnamese error message on invalid ID, 403 permission error, or network failure.
    pub async fn fetch_pinned_messages(
        &self,
        channel_id: &str,
        self_user_id: &str,
    ) -> Result<Vec<ChatMessage>, String> {
        if !is_valid_snowflake(channel_id) {
            return Err("Channel ID không hợp lệ.".to_string());
        }
        let new_url = format!("{API_BASE}/channels/{channel_id}/messages/pins");
        let resp = self
            .client
            .get(new_url)
            .query(&[("limit", "50")])
            .send()
            .await
            .map_err(|e| format!("Lỗi mạng khi tải tin nhắn đã ghim: {e}"))?;

        if resp.status().as_u16() == 404 {
            let legacy_url = format!("{API_BASE}/channels/{channel_id}/pins");
            let legacy_resp = self
                .client
                .get(legacy_url)
                .send()
                .await
                .map_err(|e| format!("Lỗi mạng khi tải tin nhắn đã ghim: {e}"))?;
            let legacy_resp = check_response(legacy_resp).await?;
            let raw: Vec<ApiMessage> = legacy_resp
                .json()
                .await
                .map_err(|e| format!("Lỗi đọc JSON tin ghim: {e}"))?;
            return Ok(raw
                .into_iter()
                .map(|m| into_chat_message(m, self_user_id))
                .collect());
        }

        let resp = check_response(resp).await?;
        let body_bytes = resp
            .bytes()
            .await
            .map_err(|e| format!("Lỗi đọc phản hồi tin ghim: {e}"))?;
        if let Ok(page) = serde_json::from_slice::<ApiPinsPage>(&body_bytes) {
            return Ok(page
                .items
                .into_iter()
                .map(|it| into_chat_message(it.message, self_user_id))
                .collect());
        }
        let raw: Vec<ApiMessage> = serde_json::from_slice(&body_bytes)
            .map_err(|e| format!("Lỗi đọc JSON tin ghim: {e}"))?;
        Ok(raw
            .into_iter()
            .map(|m| into_chat_message(m, self_user_id))
            .collect())
    }

    /// Pins (`PUT`) or unpins (`DELETE`) a message via `/channels/{id}/messages/pins/{mid}` (with `/pins` fallback on 404).
    ///
    /// # Errors
    /// Returns a Vietnamese error message on invalid IDs, missing `PIN_MESSAGES` permission (403), or network error.
    pub async fn set_message_pinned(
        &self,
        channel_id: &str,
        message_id: &str,
        pin: bool,
    ) -> Result<(), String> {
        if !is_valid_snowflake(channel_id) || !is_valid_snowflake(message_id) {
            return Err("ID kênh hoặc tin nhắn không hợp lệ.".to_string());
        }
        let primary = format!("{API_BASE}/channels/{channel_id}/messages/pins/{message_id}");
        let req = if pin {
            self.client.put(primary)
        } else {
            self.client.delete(primary)
        };
        let resp = req
            .send()
            .await
            .map_err(|e| format!("Lỗi mạng khi ghim/bỏ ghim: {e}"))?;

        if resp.status().as_u16() == 404 {
            let legacy = format!("{API_BASE}/channels/{channel_id}/pins/{message_id}");
            let legacy_req = if pin {
                self.client.put(legacy)
            } else {
                self.client.delete(legacy)
            };
            let legacy_resp = legacy_req
                .send()
                .await
                .map_err(|e| format!("Lỗi mạng khi ghim/bỏ ghim: {e}"))?;
            let _ = check_response(legacy_resp).await?;
            return Ok(());
        }
        let _ = check_response(resp).await?;
        Ok(())
    }

    /// Searches messages in a guild channel or DM, respecting HTTP `202` indexing retries (max 2 waits).
    ///
    /// # Errors
    /// Returns a Vietnamese error message on empty query, HTTP 403/429, or indexing timeout.
    pub async fn search_messages(
        &self,
        guild_id: Option<&str>,
        channel_id: &str,
        query: &str,
        self_user_id: &str,
    ) -> Result<(u32, Vec<ChatMessage>), String> {
        if !is_valid_snowflake(channel_id) {
            return Err("Channel ID không hợp lệ.".to_string());
        }
        if let Some(gid) = guild_id
            && !is_valid_snowflake(gid)
        {
            return Err("Guild ID không hợp lệ.".to_string());
        }
        let trimmed = query.trim();
        if trimmed.is_empty() || trimmed.chars().count() > 200 {
            return Err("Từ khoá tìm kiếm phải từ 1 đến 200 ký tự.".to_string());
        }

        let (url, params): (String, Vec<(&str, &str)>) = if let Some(gid) = guild_id {
            (
                format!("{API_BASE}/guilds/{gid}/messages/search"),
                vec![("content", trimmed), ("channel_id", channel_id)],
            )
        } else {
            (
                format!("{API_BASE}/channels/{channel_id}/messages/search"),
                vec![("content", trimmed)],
            )
        };

        for attempt in 0..3 {
            let resp = self
                .client
                .get(&url)
                .query(&params)
                .send()
                .await
                .map_err(|e| format!("Lỗi mạng khi tìm kiếm tin nhắn: {e}"))?;

            if resp.status().as_u16() == 202 {
                if attempt == 2 {
                    return Err(
                        "Discord đang lập chỉ mục tìm kiếm (HTTP 202). Vui lòng thử lại sau vài giây."
                            .to_string(),
                    );
                }
                let body: RateLimitBody = resp
                    .json()
                    .await
                    .unwrap_or(RateLimitBody { retry_after: 1.5 });
                let wait_ms = ((body.retry_after.clamp(0.5, 2.5)) * 1000.0) as u64;
                tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                continue;
            }

            let resp = check_response(resp).await?;
            let parsed: ApiSearchResponse = resp
                .json()
                .await
                .map_err(|e| format!("Lỗi đọc kết quả tìm kiếm: {e}"))?;
            let hits: Vec<ChatMessage> = parsed
                .messages
                .into_iter()
                .filter_map(|group| group.into_iter().next())
                .map(|m| into_chat_message(m, self_user_id))
                .collect();
            return Ok((parsed.total_results, hits));
        }
        Err("Không nhận được kết quả tìm kiếm.".to_string())
    }

    /// Opens (or retrieves existing) DM channel with `recipient_user_id` via `POST /users/@me/channels`.
    ///
    /// # Errors
    /// Returns a Vietnamese error message on invalid user ID, HTTP error, or network error.
    pub async fn open_dm_channel(&self, recipient_user_id: &str) -> Result<ChannelSummary, String> {
        if !is_valid_snowflake(recipient_user_id) {
            return Err("User ID không hợp lệ.".to_string());
        }
        let url = format!("{API_BASE}/users/@me/channels");
        let resp = self
            .client
            .post(url)
            .header(CONTENT_TYPE, "application/json")
            .json(&serde_json::json!({ "recipient_id": recipient_user_id }))
            .send()
            .await
            .map_err(|e| format!("Lỗi mạng khi mở DM: {e}"))?;
        let resp = check_response(resp).await?;
        let raw: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| format!("Lỗi đọc JSON kênh DM: {e}"))?;
        let id = raw
            .get("id")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| "Phản hồi DM thiếu ID kênh.".to_string())?
            .to_string();
        let name = raw
            .get("recipients")
            .and_then(serde_json::Value::as_array)
            .and_then(|recs| recs.first())
            .and_then(|u| {
                u.get("global_name")
                    .and_then(serde_json::Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| u.get("username").and_then(serde_json::Value::as_str))
            })
            .unwrap_or("DM")
            .to_string();

        Ok(ChannelSummary {
            id,
            name,
            topic: None,
            parent_id: None,
            position: 0,
            is_voice: false,
            is_category: false,
            is_thread: false,
            archived: false,
            is_group_dm: false,
        })
    }

    /// Creates a Group DM channel from `recipient_ids` (`1..=9` friends) via `POST /users/@me/channels`.
    ///
    /// Optionally sets a custom channel name via `PATCH /channels/{id}` after creation.
    ///
    /// # Errors
    /// Returns a Vietnamese error message on validation failure, >9 recipients, 403/429, or network error.
    pub async fn create_group_dm(
        &self,
        recipient_ids: &[String],
        group_name: Option<&str>,
    ) -> Result<ChannelSummary, String> {
        if recipient_ids.is_empty() {
            return Err("Hãy chọn ít nhất 1 người bạn để tạo nhóm DM.".to_string());
        }
        if recipient_ids.len() > 9 {
            return Err("Nhóm DM Discord tối đa 9 người nhận.".to_string());
        }
        if recipient_ids.iter().any(|id| !is_valid_snowflake(id)) {
            return Err("Có User ID người nhận không hợp lệ.".to_string());
        }

        let url = format!("{API_BASE}/users/@me/channels");
        let resp = self
            .client
            .post(url)
            .header(CONTENT_TYPE, "application/json")
            .json(&serde_json::json!({ "recipients": recipient_ids }))
            .send()
            .await
            .map_err(|e| format!("Lỗi mạng khi tạo nhóm DM: {e}"))?;
        let resp = check_response(resp).await?;
        let raw: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| format!("Lỗi đọc JSON nhóm DM: {e}"))?;
        let id = raw
            .get("id")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| "Phản hồi tạo nhóm DM thiếu ID kênh.".to_string())?
            .to_string();

        let mut final_name = raw
            .get("name")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(ToString::to_string);

        if let Some(custom) = group_name.map(str::trim).filter(|s| !s.is_empty()) {
            let trimmed: String = custom.chars().take(100).collect();
            let patch_url = format!("{API_BASE}/channels/{id}");
            if let Ok(r) = self
                .client
                .patch(patch_url)
                .header(CONTENT_TYPE, "application/json")
                .json(&serde_json::json!({ "name": trimmed }))
                .send()
                .await
                && r.status().is_success()
            {
                final_name = Some(trimmed);
            }
        }

        let fallback_name = raw
            .get("recipients")
            .and_then(serde_json::Value::as_array)
            .map(|recs| {
                recs.iter()
                    .filter_map(|u| {
                        u.get("global_name")
                            .and_then(serde_json::Value::as_str)
                            .filter(|s| !s.trim().is_empty())
                            .or_else(|| u.get("username").and_then(serde_json::Value::as_str))
                            .map(ToString::to_string)
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Nhóm DM".to_string());

        Ok(ChannelSummary {
            id,
            name: final_name.unwrap_or(fallback_name),
            topic: None,
            parent_id: None,
            position: 0,
            is_voice: false,
            is_category: false,
            is_thread: false,
            archived: false,
            is_group_dm: true,
        })
    }

    /// Fetches up to `limit` (1..=100) messages in chronological order, optionally before `before_id`.
    ///
    /// # Errors
    /// Returns a Vietnamese error message on invalid IDs, permission error, or network failure.
    pub async fn fetch_messages(
        &self,
        channel_id: &str,
        before_id: Option<&str>,
        limit: u8,
        self_user_id: &str,
    ) -> Result<Vec<ChatMessage>, String> {
        if !is_valid_snowflake(channel_id) {
            return Err("Channel ID không hợp lệ.".to_string());
        }
        if let Some(before) = before_id
            && !is_valid_snowflake(before)
        {
            return Err("Message ID mốc phân trang không hợp lệ.".to_string());
        }

        let clamped = limit.clamp(1, 100);
        let url = format!("{API_BASE}/channels/{channel_id}/messages");
        let mut req = self.client.get(url).query(&[("limit", clamped.to_string())]);
        if let Some(before) = before_id {
            req = req.query(&[("before", before)]);
        }

        let resp = req
            .send()
            .await
            .map_err(|e| format!("Lỗi mạng khi tải tin nhắn: {e}"))?;

        let resp = check_response(resp).await?;
        let mut raw: Vec<ApiMessage> = resp
            .json()
            .await
            .map_err(|e| format!("Lỗi đọc JSON tin nhắn: {e}"))?;

        // Discord returns newest-first; reverse so oldest appears at top of chat.
        raw.reverse();

        Ok(raw
            .into_iter()
            .map(|m| into_chat_message(m, self_user_id))
            .collect())
    }

    /// Sends a message (with optional reply reference and multipart file attachments) to `channel_id`.
    ///
    /// Validates snowflake IDs, 2000-char limit, non-empty payload, and file sizes (`<= MAX_UPLOAD_BYTES`)
    /// before hitting the network. Never blind-retries POST on timeout to avoid duplicate messages.
    ///
    /// # Errors
    /// Returns a Vietnamese error message on validation failure, oversized file, rate limit, or HTTP error.
    pub async fn send_message(
        &self,
        channel_id: &str,
        content: &str,
        reply_to_message_id: Option<&str>,
        attachment_paths: &[PathBuf],
    ) -> Result<(), String> {
        if !is_valid_snowflake(channel_id) {
            return Err("Channel ID không hợp lệ.".to_string());
        }
        if let Some(rid) = reply_to_message_id
            && !is_valid_snowflake(rid)
        {
            return Err("ID tin nhắn được trả lời không hợp lệ.".to_string());
        }

        let trimmed = content.trim();
        if trimmed.is_empty() && attachment_paths.is_empty() {
            return Err("Tin nhắn không được để trống.".to_string());
        }
        if trimmed.chars().count() > MAX_MESSAGE_LEN {
            return Err(format!(
                "Tin nhắn vượt quá giới hạn {MAX_MESSAGE_LEN} ký tự của Discord."
            ));
        }
        if attachment_paths.len() > 10 {
            return Err("Tối đa 10 tệp đính kèm mỗi tin nhắn.".to_string());
        }

        let mut payload = serde_json::Map::new();
        if !trimmed.is_empty() {
            payload.insert(
                "content".to_string(),
                serde_json::Value::String(trimmed.to_string()),
            );
        }
        if let Some(rid) = reply_to_message_id {
            payload.insert(
                "message_reference".to_string(),
                serde_json::json!({
                    "message_id": rid,
                    "fail_if_not_exists": false,
                }),
            );
            payload.insert(
                "allowed_mentions".to_string(),
                serde_json::json!({
                    "parse": ["users", "roles", "everyone"],
                    "replied_user": true,
                }),
            );
        }

        let url = format!("{API_BASE}/channels/{channel_id}/messages");

        if attachment_paths.is_empty() {
            let resp = self
                .client
                .post(url)
                .header(CONTENT_TYPE, "application/json")
                .json(&serde_json::Value::Object(payload))
                .send()
                .await
                .map_err(|e| format!("Lỗi mạng khi gửi tin nhắn: {e}"))?;
            let _ = check_response(resp).await?;
            return Ok(());
        }

        // Validate file metadata & read bytes on a blocking pool thread so tokio worker never stalls (S1/S2).
        let paths_owned = attachment_paths.to_vec();
        let read_files = tokio::task::spawn_blocking(move || -> Result<Vec<(String, Vec<u8>)>, String> {
            let mut total_bytes: u64 = 0;
            let mut files = Vec::with_capacity(paths_owned.len());
            for path in &paths_owned {
                let meta = std::fs::metadata(path)
                    .map_err(|e| format!("Không đọc được tệp {}: {e}", path.display()))?;
                if !meta.is_file() {
                    return Err(format!("Đường dẫn không phải tệp hợp lệ: {}", path.display()));
                }
                let size = meta.len();
                if size == 0 {
                    return Err(format!("Tệp đính kèm bị rỗng (0 byte): {}", path.display()));
                }
                if size > MAX_UPLOAD_BYTES {
                    return Err(format!(
                        "Tệp {} vượt quá giới hạn an toàn 10 MB.",
                        path.display()
                    ));
                }
                total_bytes = total_bytes.saturating_add(size);
                if total_bytes > 24 * 1024 * 1024 {
                    return Err("Tổng dung lượng tệp đính kèm vượt quá 24 MB.".to_string());
                }

                let raw_name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("attachment.bin");
                let safe_name = sanitize_filename(raw_name);
                let bytes = std::fs::read(path)
                    .map_err(|e| format!("Lỗi đọc nội dung tệp {safe_name}: {e}"))?;
                files.push((safe_name, bytes));
            }
            Ok(files)
        })
        .await
        .map_err(|e| format!("Lỗi đọc tệp nền: {e}"))??;

        let mut files_meta = Vec::with_capacity(read_files.len());
        let mut form = Form::new();
        for (idx, (safe_name, bytes)) in read_files.into_iter().enumerate() {
            files_meta.push(serde_json::json!({
                "id": idx,
                "filename": safe_name,
            }));
            let part = Part::bytes(bytes).file_name(safe_name);
            form = form.part(format!("files[{idx}]"), part);
        }

        payload.insert(
            "attachments".to_string(),
            serde_json::Value::Array(files_meta),
        );
        form = form.text(
            "payload_json",
            serde_json::Value::Object(payload).to_string(),
        );

        let resp = self
            .client
            .post(url)
            .multipart(form)
            .send()
            .await
            .map_err(|e| format!("Lỗi mạng khi tải tệp lên Discord: {e}"))?;
        let _ = check_response(resp).await?;
        Ok(())
    }

    /// Edits the text content of the user's own message via `PATCH`.
    ///
    /// Only sends `"content"` so existing attachments on the message are preserved.
    ///
    /// # Errors
    /// Returns a Vietnamese error message on validation failure, 403, or network error.
    pub async fn edit_message(
        &self,
        channel_id: &str,
        message_id: &str,
        content: &str,
    ) -> Result<(), String> {
        if !is_valid_snowflake(channel_id) || !is_valid_snowflake(message_id) {
            return Err("ID kênh hoặc tin nhắn không hợp lệ.".to_string());
        }
        let trimmed = content.trim();
        if trimmed.is_empty() {
            return Err("Nội dung sửa không được để trống.".to_string());
        }
        if trimmed.chars().count() > MAX_MESSAGE_LEN {
            return Err(format!(
                "Tin nhắn vượt quá giới hạn {MAX_MESSAGE_LEN} ký tự."
            ));
        }

        let url = format!("{API_BASE}/channels/{channel_id}/messages/{message_id}");
        let resp = self
            .client
            .patch(url)
            .header(CONTENT_TYPE, "application/json")
            .json(&serde_json::json!({ "content": trimmed }))
            .send()
            .await
            .map_err(|e| format!("Lỗi mạng khi sửa tin nhắn: {e}"))?;
        let _ = check_response(resp).await?;
        Ok(())
    }

    /// Deletes a message via `DELETE /channels/{channel_id}/messages/{message_id}`.
    ///
    /// # Errors
    /// Returns a Vietnamese error message on invalid IDs, 403, or network error.
    pub async fn delete_message(&self, channel_id: &str, message_id: &str) -> Result<(), String> {
        if !is_valid_snowflake(channel_id) || !is_valid_snowflake(message_id) {
            return Err("ID kênh hoặc tin nhắn không hợp lệ.".to_string());
        }
        let url = format!("{API_BASE}/channels/{channel_id}/messages/{message_id}");
        let resp = self
            .client
            .delete(url)
            .send()
            .await
            .map_err(|e| format!("Lỗi mạng khi xoá tin nhắn: {e}"))?;
        let _ = check_response(resp).await?;
        Ok(())
    }

    /// Adds (`PUT`) or removes (`DELETE`) the current user's reaction on a message.
    ///
    /// # Errors
    /// Returns a Vietnamese error message on invalid IDs, rate limit, or HTTP error.
    pub async fn set_reaction(
        &self,
        channel_id: &str,
        message_id: &str,
        emoji: &EmojiKey,
        add: bool,
    ) -> Result<(), String> {
        if !is_valid_snowflake(channel_id) || !is_valid_snowflake(message_id) {
            return Err("ID kênh hoặc tin nhắn không hợp lệ.".to_string());
        }
        let seg = emoji.to_rest_segment();
        if seg.is_empty() {
            return Err("Emoji reaction không hợp lệ.".to_string());
        }
        let url =
            format!("{API_BASE}/channels/{channel_id}/messages/{message_id}/reactions/{seg}/@me");
        let req = if add {
            self.client.put(url)
        } else {
            self.client.delete(url)
        };
        let resp = req
            .send()
            .await
            .map_err(|e| format!("Lỗi mạng khi thả reaction: {e}"))?;
        let _ = check_response(resp).await?;
        Ok(())
    }

    /// Notifies Discord that the user is typing in `channel_id`. Best-effort (ignores 429).
    pub async fn send_typing(&self, channel_id: &str) {
        if !is_valid_snowflake(channel_id) {
            return;
        }
        let url = format!("{API_BASE}/channels/{channel_id}/typing");
        let _ = self.client.post(url).send().await;
    }

    /// Acknowledges reading up to `message_id` in `channel_id` (`{"token": null}`).
    pub async fn ack_message(&self, channel_id: &str, message_id: &str) -> Result<(), String> {
        if !is_valid_snowflake(channel_id) || !is_valid_snowflake(message_id) {
            return Err("ID kênh hoặc tin nhắn ack không hợp lệ.".to_string());
        }
        let url = format!("{API_BASE}/channels/{channel_id}/messages/{message_id}/ack");
        let resp = self
            .client
            .post(url)
            .header(CONTENT_TYPE, "application/json")
            .json(&serde_json::json!({ "token": serde_json::Value::Null }))
            .send()
            .await
            .map_err(|e| format!("Lỗi mạng khi đánh dấu đã đọc: {e}"))?;
        let _ = check_response(resp).await?;
        Ok(())
    }

    /// Marks all provided `(channel_id, last_message_id)` pairs as read via `/read-states/ack-bulk`.
    ///
    /// Falls back cleanly if the list is empty; returns any HTTP 401/403/429 error to caller.
    pub async fn mark_guild_read(&self, channels: &[(String, String)]) -> Result<(), String> {
        let valid: Vec<serde_json::Value> = channels
            .iter()
            .filter(|(cid, mid)| is_valid_snowflake(cid) && is_valid_snowflake(mid))
            .map(|(cid, mid)| {
                serde_json::json!({
                    "channel_id": cid,
                    "message_id": mid,
                    "read_state_type": 0,
                })
            })
            .collect();
        if valid.is_empty() {
            return Ok(());
        }

        let url = format!("{API_BASE}/read-states/ack-bulk");
        let resp = self
            .client
            .post(url)
            .header(CONTENT_TYPE, "application/json")
            .json(&serde_json::json!({ "read_states": valid }))
            .send()
            .await
            .map_err(|e| format!("Lỗi mạng khi đánh dấu đọc máy chủ: {e}"))?;
        let _ = check_response(resp).await?;
        Ok(())
    }

    /// Toggles guild-level mute via `PATCH /users/@me/guilds/settings`.
    pub async fn set_guild_muted(&self, guild_id: &str, muted: bool) -> Result<(), String> {
        if !is_valid_snowflake(guild_id) {
            return Err("Guild ID không hợp lệ.".to_string());
        }
        let url = format!("{API_BASE}/users/@me/guilds/settings");
        let resp = self
            .client
            .patch(url)
            .header(CONTENT_TYPE, "application/json")
            .json(&serde_json::json!({
                "guild_settings": [{
                    "guild_id": guild_id,
                    "muted": muted,
                }]
            }))
            .send()
            .await
            .map_err(|e| format!("Lỗi mạng khi tắt/bật thông báo máy chủ: {e}"))?;
        let _ = check_response(resp).await?;
        Ok(())
    }

    /// Toggles per-channel mute override via `PATCH /users/@me/guilds/settings`.
    pub async fn set_channel_muted(
        &self,
        guild_id: &str,
        channel_id: &str,
        muted: bool,
    ) -> Result<(), String> {
        if !is_valid_snowflake(guild_id) || !is_valid_snowflake(channel_id) {
            return Err("Guild ID hoặc Channel ID không hợp lệ.".to_string());
        }
        let url = format!("{API_BASE}/users/@me/guilds/settings");
        let resp = self
            .client
            .patch(url)
            .header(CONTENT_TYPE, "application/json")
            .json(&serde_json::json!({
                "guild_settings": [{
                    "guild_id": guild_id,
                    "channel_overrides": {
                        channel_id: {
                            "muted": muted,
                        }
                    }
                }]
            }))
            .send()
            .await
            .map_err(|e| format!("Lỗi mạng khi tắt/bật thông báo kênh: {e}"))?;
        let _ = check_response(resp).await?;
        Ok(())
    }

    /// Starts a public thread from an existing message via `POST /channels/{id}/messages/{mid}/threads`.
    ///
    /// Validates snowflake IDs and `1..=100` char thread names before hitting Discord REST.
    pub async fn create_thread_from_message(
        &self,
        channel_id: &str,
        message_id: &str,
        name: &str,
    ) -> Result<ChannelSummary, String> {
        if !is_valid_snowflake(channel_id) || !is_valid_snowflake(message_id) {
            return Err("ID kênh hoặc tin nhắn tạo chủ đề không hợp lệ.".to_string());
        }
        let clean_name = validate_thread_name(name)?;
        let url = format!("{API_BASE}/channels/{channel_id}/messages/{message_id}/threads");
        let resp = self
            .client
            .post(url)
            .header(CONTENT_TYPE, "application/json")
            .json(&serde_json::json!({
                "name": clean_name,
                "auto_archive_duration": 1440,
            }))
            .send()
            .await
            .map_err(|e| format!("Lỗi mạng khi tạo chủ đề (Thread): {e}"))?;
        let resp = check_response(resp).await?;
        let raw: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| format!("Lỗi đọc JSON chủ đề mới: {e}"))?;
        let id = raw
            .get("id")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| "Phản hồi tạo chủ đề thiếu ID.".to_string())?
            .to_string();
        let out_name = raw
            .get("name")
            .and_then(serde_json::Value::as_str)
            .unwrap_or(&clean_name)
            .to_string();
        Ok(ChannelSummary {
            id,
            name: out_name,
            topic: None,
            parent_id: Some(channel_id.to_string()),
            position: 0,
            is_voice: false,
            is_category: false,
            is_thread: true,
            archived: false,
            is_group_dm: false,
        })
    }

    /// Sends a friend request by Discord username (or legacy `name#1234` tag).
    pub async fn send_friend_request(&self, raw_username: &str) -> Result<(), String> {
        let clean = validate_friend_username(raw_username)?;
        let body = if let Some((name, disc)) = clean.rsplit_once('#')
            && disc.len() == 4
            && disc.bytes().all(|b| b.is_ascii_digit())
        {
            serde_json::json!({ "username": name.trim(), "discriminator": disc })
        } else {
            serde_json::json!({ "username": clean, "discriminator": serde_json::Value::Null })
        };

        let url = format!("{API_BASE}/users/@me/relationships");
        let resp = self
            .client
            .post(url)
            .header(CONTENT_TYPE, "application/json")
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("Lỗi mạng khi gửi lời mời kết bạn: {e}"))?;
        let _ = check_response(resp).await?;
        Ok(())
    }

    /// Accepts an incoming friend request (or adds friend by ID) via `PUT /users/@me/relationships/{id}`.
    pub async fn accept_friend_request(&self, user_id: &str) -> Result<(), String> {
        if !is_valid_snowflake(user_id) {
            return Err("User ID kết bạn không hợp lệ.".to_string());
        }
        let url = format!("{API_BASE}/users/@me/relationships/{user_id}");
        let resp = self
            .client
            .put(url)
            .header(CONTENT_TYPE, "application/json")
            .json(&serde_json::json!({}))
            .send()
            .await
            .map_err(|e| format!("Lỗi mạng khi chấp nhận kết bạn: {e}"))?;
        let _ = check_response(resp).await?;
        Ok(())
    }

    /// Blocks `user_id` via `PUT /users/@me/relationships/{id}` (`{"type": 2}`).
    pub async fn block_user(&self, user_id: &str) -> Result<(), String> {
        if !is_valid_snowflake(user_id) {
            return Err("User ID cần chặn không hợp lệ.".to_string());
        }
        let url = format!("{API_BASE}/users/@me/relationships/{user_id}");
        let resp = self
            .client
            .put(url)
            .header(CONTENT_TYPE, "application/json")
            .json(&serde_json::json!({ "type": 2 }))
            .send()
            .await
            .map_err(|e| format!("Lỗi mạng khi chặn người dùng: {e}"))?;
        let _ = check_response(resp).await?;
        Ok(())
    }

    /// Removes a friend, declines/cancels a pending request, or unblocks `user_id`.
    pub async fn remove_relationship(&self, user_id: &str) -> Result<(), String> {
        if !is_valid_snowflake(user_id) {
            return Err("User ID cần gỡ quan hệ không hợp lệ.".to_string());
        }
        let url = format!("{API_BASE}/users/@me/relationships/{user_id}");
        let resp = self
            .client
            .delete(url)
            .send()
            .await
            .map_err(|e| format!("Lỗi mạng khi cập nhật danh sách bạn bè: {e}"))?;
        let _ = check_response(resp).await?;
        Ok(())
    }

    /// Best-effort fetch of a user's bio via `GET /users/{id}/profile`.
    ///
    /// Returns `Ok(None)` cleanly on HTTP 403/404 or rate limits so the profile popover
    /// still opens immediately using cached Gateway/Member data.
    pub async fn fetch_user_profile_bio(
        &self,
        user_id: &str,
        guild_id: Option<&str>,
    ) -> Option<String> {
        if !is_valid_snowflake(user_id) {
            return None;
        }
        let url = format!("{API_BASE}/users/{user_id}/profile");
        let mut req = self.client.get(url);
        if let Some(gid) = guild_id.filter(|g| is_valid_snowflake(g)) {
            req = req.query(&[("guild_id", gid)]);
        }
        let resp = req.send().await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let val: serde_json::Value = resp.json().await.ok()?;
        val.get("user_profile")
            .and_then(|p| p.get("bio"))
            .and_then(serde_json::Value::as_str)
            .or_else(|| val.get("user").and_then(|u| u.get("bio")).and_then(serde_json::Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
    }

    /// Triggers an incoming call ring notification for recipients in a DM / Group DM channel.
    ///
    /// Best-effort helper: validates `channel_id` snowflake and returns an error string only on
    /// network/HTTP failure so callers can log without aborting the `Op 4` voice join.
    pub async fn ring_dm_call(&self, channel_id: &str) -> Result<(), String> {
        if !is_valid_snowflake(channel_id) {
            return Err("DM Channel ID không hợp lệ.".to_string());
        }
        let url = format!("{API_BASE}/channels/{channel_id}/call/ring");
        let resp = self
            .client
            .post(url)
            .json(&serde_json::json!({ "recipients": null }))
            .send()
            .await
            .map_err(|e| format!("Lỗi mạng khi đổ chuông DM: {e}"))?;
        check_response(resp).await?;
        Ok(())
    }

    /// Stops/declines an incoming DM or Group DM call ring (`POST /channels/{id}/call/stop-ringing`).
    pub async fn stop_ringing_dm_call(&self, channel_id: &str) -> Result<(), String> {
        if !is_valid_snowflake(channel_id) {
            return Err("DM Channel ID không hợp lệ.".to_string());
        }
        let url = format!("{API_BASE}/channels/{channel_id}/call/stop-ringing");
        let resp = self
            .client
            .post(url)
            .json(&serde_json::json!({}))
            .send()
            .await
            .map_err(|e| format!("Lỗi mạng khi từ chối cuộc gọi DM: {e}"))?;
        check_response(resp).await?;
        Ok(())
    }
}

/// Picks display name preferring `global_name` over `username`.
fn display_name_of(u: &ApiUser) -> String {
    u.global_name
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&u.username)
        .to_string()
}

/// Converts a raw API message into a display-ready [`ChatMessage`].
fn into_chat_message(msg: ApiMessage, self_user_id: &str) -> ChatMessage {
    let author_name = display_name_of(&msg.author);

    let attachments = msg
        .attachments
        .into_iter()
        .map(|a| AttachmentInfo {
            filename: sanitize_filename(&a.filename),
            url: a.url,
            size: a.size,
        })
        .collect();

    let reactions = msg
        .reactions
        .into_iter()
        .filter_map(|r| {
            let name = r.emoji.name?;
            Some(MessageReaction {
                emoji: EmojiKey {
                    id: r.emoji.id,
                    name,
                },
                count: r.count,
                me: r.me,
            })
        })
        .collect();

    let reply_to = msg.referenced_message.map(|rm| {
        let mut snippet: String = rm.content.chars().take(72).collect();
        if rm.content.chars().count() > 72 {
            snippet.push_str("...");
        }
        if snippet.is_empty() {
            snippet = "[Tệp đính kèm / Embed]".to_string();
        }
        MessageReplyPreview {
            message_id: rm.id,
            author_name: display_name_of(&rm.author),
            content_snippet: snippet,
        }
    });

    let mentions_me = msg.mention_everyone
        || (!self_user_id.is_empty() && msg.mentions.iter().any(|u| u.id == self_user_id));

    let embeds = msg
        .embeds
        .into_iter()
        .map(|e| EmbedSummary {
            title: e.title.filter(|s| !s.trim().is_empty()),
            description: e.description.filter(|s| !s.trim().is_empty()),
            url: e.url.filter(|s| !s.trim().is_empty()),
            author_name: e.author.and_then(|a| a.name).filter(|s| !s.trim().is_empty()),
            footer_text: e.footer.and_then(|f| f.text).filter(|s| !s.trim().is_empty()),
            color: e.color,
        })
        .collect();

    let sticker_names = msg
        .sticker_items
        .into_iter()
        .map(|s| s.name)
        .filter(|s| !s.trim().is_empty())
        .collect();

    let forwarded_snippet = msg
        .message_snapshots
        .into_iter()
        .filter_map(|s| s.message)
        .map(|m| m.content.trim().to_string())
        .find(|s| !s.is_empty());

    let is_system = !matches!(msg.kind, 0 | 19);
    let content = if msg.content.is_empty() && is_system {
        match msg.kind {
            3 => "📞 Đã bắt đầu cuộc gọi.".to_string(),
            6 => "📌 Đã ghim một tin nhắn vào kênh này.".to_string(),
            7 => "👋 Đã tham gia máy chủ.".to_string(),
            8..=11 => "💎 Đã tăng cường máy chủ!".to_string(),
            _ => format!("[Tin nhắn hệ thống loại {}]", msg.kind),
        }
    } else {
        msg.content
    };

    ChatMessage {
        id: msg.id,
        channel_id: msg.channel_id,
        author_id: msg.author.id,
        author_name,
        content,
        timestamp: format_short_time(&msg.timestamp),
        timestamp_full: format_full_time(&msg.timestamp),
        edited: msg.edited_timestamp.is_some(),
        pinned: msg.pinned,
        is_system,
        reply_to,
        reactions,
        attachments,
        embeds,
        sticker_names,
        forwarded_snippet,
        mentions_me,
    }
}

/// Maps non-2xx Discord HTTP statuses (401, 403, 404, 413, 429, 5xx) to clear Vietnamese errors.
async fn check_response(resp: reqwest::Response) -> Result<reqwest::Response, String> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }

    let code = status.as_u16();
    match code {
        401 => Err("Token không hợp lệ hoặc đã hết hạn (HTTP 401).".to_string()),
        403 => Err("Bạn không có quyền thực hiện thao tác này (HTTP 403).".to_string()),
        404 => Err("Không tìm thấy kênh hoặc tin nhắn (HTTP 404).".to_string()),
        413 => Err("Tệp đính kèm vượt quá dung lượng cho phép của máy chủ (HTTP 413).".to_string()),
        429 => {
            let retry = resp
                .json::<RateLimitBody>()
                .await
                .map(|b| b.retry_after)
                .unwrap_or(2.0);
            Err(format!(
                "Discord đang giới hạn tốc độ (HTTP 429). Vui lòng thử lại sau {retry:.1}s."
            ))
        }
        _ => Err(format!("Discord API trả về lỗi HTTP {code}.")),
    }
}
