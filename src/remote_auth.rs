use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD as BASE64_STD, URL_SAFE_NO_PAD};
use futures_util::{SinkExt, StreamExt};
use reqwest::header::{
    ACCEPT, ACCEPT_LANGUAGE, CONTENT_TYPE, HeaderMap, HeaderValue, ORIGIN, REFERER, USER_AGENT,
};
use rsa::pkcs8::EncodePublicKey;
use rsa::{Generate, PrivateKey};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use crate::models::NetEvent;

const REMOTE_AUTH_WS: &str = "wss://remote-auth-gateway.discord.gg/?v=2";
const REMOTE_AUTH_LOGIN_API: &str = "https://discord.com/api/v9/users/@me/remote-auth/login";
const DISCORD_ORIGIN: &str = "https://discord.com";
const CLIENT_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// Runs a Discord Remote Auth v2 QR login session until a token is obtained,
/// the QR expires/cancels, or `shutdown_rx` is signalled.
///
/// Protocol flow:
/// 1. Generates an ephemeral RSA-2048 keypair on a blocking thread.
/// 2. Connects to `wss://remote-auth-gateway.discord.gg/?v=2` with `Origin: https://discord.com`.
/// 3. Sends `init` with SPKI public key -> proves ownership via `nonce_proof` (SHA-256 base64url).
/// 4. Receives `pending_remote_init` -> emits `NetEvent::QrReady` (`https://discord.com/ra/<fp>`).
/// 5. Receives `pending_ticket` (phone scanned) -> emits `NetEvent::QrScanned`.
/// 6. Receives `pending_login` (`ticket`) -> exchanges ticket via REST for `encrypted_token`
///    -> decrypts with RSA-OAEP-SHA256 -> invokes `on_token(token)`.
pub async fn run_qr_auth<F, T>(mut shutdown_rx: watch::Receiver<bool>, emit: F, on_token: T)
where
    F: Fn(NetEvent) + Send + Sync + 'static,
    T: FnOnce(String) + Send + 'static,
{
    emit(NetEvent::QrLoading);

    // Generate RSA-2048 keypair off the async executor so UI/networking stay responsive.
    let keypair = tokio::task::spawn_blocking(|| {
        let priv_key = PrivateKey::try_generate().map_err(|e| e.to_string())?;
        let pub_der = priv_key
            .to_public_key()
            .to_public_key_der()
            .map_err(|e| e.to_string())?;
        let encoded_pub = BASE64_STD.encode(pub_der.as_bytes());
        Ok::<(PrivateKey, String), String>((priv_key, encoded_pub))
    })
    .await;

    let (priv_key, encoded_pub) = match keypair {
        Ok(Ok(pair)) => pair,
        Ok(Err(e)) => {
            emit(NetEvent::QrError(format!("Lỗi tạo khoá RSA: {e}")));
            return;
        }
        Err(e) => {
            emit(NetEvent::QrError(format!("Lỗi luồng tạo khoá RSA: {e}")));
            return;
        }
    };

    if *shutdown_rx.borrow() {
        return;
    }

    let mut req = match REMOTE_AUTH_WS.into_client_request() {
        Ok(r) => r,
        Err(e) => {
            emit(NetEvent::QrError(format!("URL Remote Auth lỗi: {e}")));
            return;
        }
    };
    req.headers_mut()
        .insert("Origin", HeaderValue::from_static(DISCORD_ORIGIN));
    req.headers_mut()
        .insert("User-Agent", HeaderValue::from_static(CLIENT_UA));

    let ws_stream = match tokio::time::timeout(Duration::from_secs(15), connect_async(req)).await {
        Ok(Ok((stream, _))) => stream,
        Ok(Err(e)) => {
            emit(NetEvent::QrError(format!(
                "Không kết nối được máy chủ QR Discord: {e}"
            )));
            return;
        }
        Err(_) => {
            emit(NetEvent::QrError(
                "Hết thời gian chờ kết nối máy chủ QR Discord.".to_string(),
            ));
            return;
        }
    };

    let (mut write, mut read) = ws_stream.split();
    let mut heartbeat_tick = tokio::time::interval(Duration::from_secs(41));
    heartbeat_tick.tick().await;

    let mut on_token = Some(on_token);

    loop {
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    let _ = write.send(WsMessage::Close(None)).await;
                    return;
                }
            }
            _ = heartbeat_tick.tick() => {
                let hb = serde_json::json!({ "op": "heartbeat" });
                if write.send(WsMessage::Text(hb.to_string().into())).await.is_err() {
                    emit(NetEvent::QrError("Mã QR đã hết hạn. Bấm Tạo lại mã QR.".to_string()));
                    return;
                }
            }
            incoming = read.next() => {
                match incoming {
                    Some(Ok(WsMessage::Text(txt))) => {
                        let Ok(payload) = serde_json::from_str::<Value>(&txt) else {
                            continue;
                        };
                        let op = payload.get("op").and_then(Value::as_str).unwrap_or("");
                        match op {
                            "hello" => {
                                if let Some(ms) = payload.get("heartbeat_interval").and_then(Value::as_u64) {
                                    heartbeat_tick = tokio::time::interval(Duration::from_millis(ms.max(5_000)));
                                    heartbeat_tick.tick().await;
                                }
                                let init = serde_json::json!({
                                    "op": "init",
                                    "encoded_public_key": encoded_pub,
                                });
                                if let Err(e) = write.send(WsMessage::Text(init.to_string().into())).await {
                                    emit(NetEvent::QrError(format!("Lỗi gửi init QR: {e}")));
                                    return;
                                }
                            }
                            "nonce_proof" => {
                                let Some(enc_nonce) = payload.get("encrypted_nonce").and_then(Value::as_str) else {
                                    emit(NetEvent::QrError("Thiếu encrypted_nonce từ Discord.".to_string()));
                                    return;
                                };
                                match decrypt_rsa_oaep(&priv_key, enc_nonce) {
                                    Ok(raw_nonce) => {
                                        let digest = Sha256::digest(&raw_nonce);
                                        let proof = URL_SAFE_NO_PAD.encode(digest);
                                        let reply = serde_json::json!({
                                            "op": "nonce_proof",
                                            "proof": proof,
                                        });
                                        if let Err(e) = write.send(WsMessage::Text(reply.to_string().into())).await {
                                            emit(NetEvent::QrError(format!("Lỗi gửi nonce_proof: {e}")));
                                            return;
                                        }
                                    }
                                    Err(e) => {
                                        emit(NetEvent::QrError(format!("Lỗi giải mã nonce QR: {e}")));
                                        return;
                                    }
                                }
                            }
                            "pending_remote_init" => {
                                if let Some(fp) = payload.get("fingerprint").and_then(Value::as_str) {
                                    emit(NetEvent::QrReady {
                                        url: format!("https://discord.com/ra/{fp}"),
                                    });
                                }
                            }
                            "pending_ticket" => {
                                let scanned_user = payload
                                    .get("encrypted_user_payload")
                                    .and_then(Value::as_str)
                                    .and_then(|enc| decrypt_rsa_oaep(&priv_key, enc).ok())
                                    .and_then(|bytes| String::from_utf8(bytes).ok())
                                    .and_then(|raw| raw.split(':').nth(3).map(ToString::to_string))
                                    .unwrap_or_else(|| "tài khoản của bạn".to_string());
                                emit(NetEvent::QrScanned { username: scanned_user });
                            }
                            "pending_login" => {
                                let Some(ticket) = payload.get("ticket").and_then(Value::as_str) else {
                                    emit(NetEvent::QrError("Thiếu ticket đăng nhập từ Discord.".to_string()));
                                    return;
                                };
                                match exchange_ticket_for_token(ticket, &priv_key).await {
                                    Ok(token) => {
                                        let _ = write.send(WsMessage::Close(None)).await;
                                        if let Some(cb) = on_token.take() {
                                            cb(token);
                                        }
                                        return;
                                    }
                                    Err(e) => {
                                        emit(NetEvent::QrError(e));
                                        return;
                                    }
                                }
                            }
                            // Fallback for older v1 finish frame if ever returned
                            "finish" => {
                                if let Some(enc_tok) = payload.get("encrypted_token").and_then(Value::as_str) {
                                    match decrypt_rsa_oaep(&priv_key, enc_tok)
                                        .and_then(|b| String::from_utf8(b).map_err(|_| "Token UTF-8 lỗi".to_string()))
                                    {
                                        Ok(token) => {
                                            let _ = write.send(WsMessage::Close(None)).await;
                                            if let Some(cb) = on_token.take() {
                                                cb(token);
                                            }
                                            return;
                                        }
                                        Err(e) => {
                                            emit(NetEvent::QrError(format!("Lỗi giải mã token QR: {e}")));
                                            return;
                                        }
                                    }
                                }
                            }
                            "cancel" => {
                                emit(NetEvent::QrError("Đã huỷ xác nhận trên điện thoại. Bấm Tạo lại mã QR.".to_string()));
                                return;
                            }
                            "heartbeat_ack" => {}
                            _ => {}
                        }
                    }
                    Some(Ok(WsMessage::Close(_))) | None => {
                        emit(NetEvent::QrError("Mã QR đã hết hạn (2 phút). Bấm Tạo lại mã QR.".to_string()));
                        return;
                    }
                    Some(Ok(WsMessage::Ping(data))) => {
                        let _ = write.send(WsMessage::Pong(data)).await;
                    }
                    Some(Ok(_)) => {}
                    Some(Err(e)) => {
                        emit(NetEvent::QrError(format!("Lỗi kết nối QR: {e}")));
                        return;
                    }
                }
            }
        }
    }
}

/// Builds the Base64-encoded `X-Super-Properties` JSON expected by Discord's web/desktop API.
fn build_super_properties() -> String {
    let props = serde_json::json!({
        "os": "Windows",
        "browser": "Chrome",
        "device": "",
        "system_locale": "vi-VN",
        "browser_user_agent": CLIENT_UA,
        "browser_version": "131.0.0.0",
        "os_version": "10",
        "referrer": "",
        "referring_domain": "",
        "release_channel": "stable",
        "client_build_number": 350000,
        "client_event_source": null
    });
    BASE64_STD.encode(props.to_string().as_bytes())
}

/// Exchanges a Remote Auth v2 `ticket` via REST for `encrypted_token` and decrypts it.
///
/// Includes the standard client headers (`Origin`, `Referer`, `X-Super-Properties`,
/// `X-Discord-Locale`, and `X-Fingerprint` fetched from `/api/v9/experiments`) that
/// Discord's `/users/@me/remote-auth/login` endpoint expects.
async fn exchange_ticket_for_token(ticket: &str, priv_key: &PrivateKey) -> Result<String, String> {
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(CLIENT_UA));
    headers.insert(ORIGIN, HeaderValue::from_static(DISCORD_ORIGIN));
    headers.insert(
        REFERER,
        HeaderValue::from_static("https://discord.com/login"),
    );
    headers.insert(ACCEPT, HeaderValue::from_static("*/*"));
    headers.insert(
        ACCEPT_LANGUAGE,
        HeaderValue::from_static("vi-VN,vi;q=0.9,en-US;q=0.8,en;q=0.7"),
    );
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers.insert("X-Discord-Locale", HeaderValue::from_static("vi"));
    if let Ok(sp) = HeaderValue::from_str(&build_super_properties()) {
        headers.insert("X-Super-Properties", sp);
    }

    let client = reqwest::Client::builder()
        .default_headers(headers)
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| format!("Lỗi HTTP client đổi ticket QR: {e}"))?;

    // Fetch a fresh anonymous X-Fingerprint from Discord's public experiments endpoint.
    let mut req_builder = client
        .post(REMOTE_AUTH_LOGIN_API)
        .json(&serde_json::json!({ "ticket": ticket }));

    if let Ok(exp_resp) = client
        .get("https://discord.com/api/v9/experiments")
        .send()
        .await
        && let Ok(exp_json) = exp_resp.json::<Value>().await
        && let Some(fp) = exp_json.get("fingerprint").and_then(Value::as_str)
        && let Ok(fp_val) = HeaderValue::from_str(fp)
    {
        req_builder = req_builder.header("X-Fingerprint", fp_val);
    }

    let resp = req_builder
        .send()
        .await
        .map_err(|e| format!("Lỗi mạng khi đổi ticket QR: {e}"))?;

    let status = resp.status();
    let body_text = resp.text().await.unwrap_or_default();
    let body: Value = serde_json::from_str(&body_text).unwrap_or(Value::Null);

    if !status.is_success() {
        if body.get("captcha_key").is_some() {
            return Err(format!(
                "Discord yêu cầu xác thực hCaptcha cho phiên QR (HTTP {}). Bạn có thể dùng mục 'Đăng nhập bằng Token (dự phòng)' ở góc trái.",
                status.as_u16()
            ));
        }
        let detail = body
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or(body_text.trim());
        return Err(format!(
            "Discord từ chối ticket QR (HTTP {}): {}",
            status.as_u16(),
            if detail.is_empty() {
                "Không rõ chi tiết"
            } else {
                detail
            }
        ));
    }

    let enc_token = body
        .get("encrypted_token")
        .and_then(Value::as_str)
        .ok_or_else(|| "Phản hồi QR không có encrypted_token.".to_string())?;

    let raw = decrypt_rsa_oaep(priv_key, enc_token)?;
    String::from_utf8(raw).map_err(|_| "Token giải mã không phải UTF-8 hợp lệ.".to_string())
}

/// Base64-decodes `b64_cipher` and decrypts it with RSA-OAEP-SHA256.
fn decrypt_rsa_oaep(priv_key: &PrivateKey, b64_cipher: &str) -> Result<Vec<u8>, String> {
    let cipher = BASE64_STD
        .decode(b64_cipher.trim())
        .map_err(|e| format!("Base64 lỗi: {e}"))?;
    priv_key
        .oaep_decrypt::<Sha256>(&cipher)
        .map_err(|e| format!("RSA-OAEP decrypt lỗi: {e}"))
}
