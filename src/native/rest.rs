use std::time::Duration;

use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue, USER_AGENT};
use serde::Deserialize;

use crate::models::{
    ChannelSummary, ChatMessage, MAX_MESSAGE_LEN, format_short_time, is_valid_snowflake,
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
/// and friendly error mapping (401/403/429). Never logs the token.
#[derive(Clone)]
pub struct DiscordRest {
    client: reqwest::Client,
}

#[derive(Deserialize)]
struct ApiChannel {
    id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(rename = "type", default)]
    kind: u8,
    #[serde(default)]
    position: i32,
}

#[derive(Deserialize)]
struct ApiAuthor {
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
}

#[derive(Deserialize)]
struct ApiMessage {
    id: String,
    channel_id: String,
    author: ApiAuthor,
    #[serde(default)]
    content: String,
    #[serde(default)]
    timestamp: String,
    #[serde(default)]
    attachments: Vec<ApiAttachment>,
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
            .timeout(Duration::from_secs(15))
            .connect_timeout(Duration::from_secs(10))
            .build()
            .map_err(|e| format!("Không khởi tạo được HTTP client: {e}"))?;

        Ok(Self { client })
    }

    /// Fetches text/announcement channels for `guild_id`, sorted by channel position.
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

        // Keep readable text channels (0, 5) and voice channels (2).
        raw.retain(|c| c.kind == 0 || c.kind == 5 || c.kind == 2);
        raw.sort_by_key(|c| (c.kind == 2, c.position));

        Ok(raw
            .into_iter()
            .map(|c| ChannelSummary {
                id: c.id,
                name: c.name.unwrap_or_else(|| "kênh-không-tên".to_string()),
                is_voice: c.kind == 2,
            })
            .collect())
    }

    /// Fetches the most recent `limit` messages (1..=100) for `channel_id` in chronological order.
    ///
    /// # Errors
    /// Returns a Vietnamese error message on invalid ID, permission error, or network failure.
    pub async fn fetch_messages(
        &self,
        channel_id: &str,
        limit: u8,
    ) -> Result<Vec<ChatMessage>, String> {
        if !is_valid_snowflake(channel_id) {
            return Err("Channel ID không hợp lệ.".to_string());
        }
        let clamped = limit.clamp(1, 100);
        let url = format!("{API_BASE}/channels/{channel_id}/messages?limit={clamped}");
        let resp = self
            .client
            .get(url)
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

        Ok(raw.into_iter().map(into_chat_message).collect())
    }

    /// Sends a plain-text message to `channel_id`.
    ///
    /// Validates non-empty content and Discord's 2000-character limit before hitting the network.
    ///
    /// # Errors
    /// Returns a Vietnamese error message on validation failure, rate limit, or HTTP error.
    pub async fn send_message(&self, channel_id: &str, content: &str) -> Result<(), String> {
        if !is_valid_snowflake(channel_id) {
            return Err("Channel ID không hợp lệ.".to_string());
        }
        let trimmed = content.trim();
        if trimmed.is_empty() {
            return Err("Tin nhắn không được để trống.".to_string());
        }
        if trimmed.chars().count() > MAX_MESSAGE_LEN {
            return Err(format!(
                "Tin nhắn vượt quá giới hạn {MAX_MESSAGE_LEN} ký tự của Discord."
            ));
        }

        let url = format!("{API_BASE}/channels/{channel_id}/messages");
        let resp = self
            .client
            .post(url)
            .header(CONTENT_TYPE, "application/json")
            .json(&serde_json::json!({ "content": trimmed }))
            .send()
            .await
            .map_err(|e| format!("Lỗi mạng khi gửi tin nhắn: {e}"))?;

        let _ = check_response(resp).await?;
        Ok(())
    }
}

/// Converts a raw API message into a display-ready `ChatMessage`.
fn into_chat_message(msg: ApiMessage) -> ChatMessage {
    let author_name = msg
        .author
        .global_name
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(msg.author.username);

    let attachments = msg
        .attachments
        .into_iter()
        .map(|a| {
            if a.filename.is_empty() {
                a.url
            } else {
                format!("{} ({})", a.filename, a.url)
            }
        })
        .collect();

    ChatMessage {
        id: msg.id,
        channel_id: msg.channel_id,
        author_name,
        content: msg.content,
        timestamp: format_short_time(&msg.timestamp),
        attachments,
    }
}

/// Maps non-2xx Discord HTTP statuses (401, 403, 429, 5xx) to clear Vietnamese errors.
async fn check_response(resp: reqwest::Response) -> Result<reqwest::Response, String> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }

    let code = status.as_u16();
    match code {
        401 => Err("Token không hợp lệ hoặc đã hết hạn (HTTP 401).".to_string()),
        403 => Err("Bạn không có quyền xem hoặc gửi tin nhắn ở kênh này (HTTP 403).".to_string()),
        404 => Err("Không tìm thấy kênh hoặc máy chủ (HTTP 404).".to_string()),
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
