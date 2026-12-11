use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::sync::{mpsc as tokio_mpsc, watch};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;

use crate::models::{
    ChannelSummary, ChatMessage, GatewayVoiceSignal, GuildSummary, NetEvent, format_short_time,
};

const GATEWAY_URL: &str = "wss://gateway.discord.gg/?v=10&encoding=json";

/// Runs the Discord Gateway v10 WebSocket session until disconnected or cancelled.
///
/// Lifecycle:
/// 1. Connects to `wss://gateway.discord.gg/?v=10&encoding=json`.
/// 2. Waits for `Op 10 Hello` to obtain `heartbeat_interval`.
/// 3. Sends `Op 2 Identify` with the user's token (never logged).
/// 4. Maintains periodic `Op 1 Heartbeat` frames and forwards `READY` + `MESSAGE_CREATE`
///    events to the UI via `emit`.
///
/// Stops immediately on fatal close code `4004` (authentication failed) so it never
/// loops against Discord with a bad token.
pub async fn run_gateway<F, V>(
    token: String,
    mut outbound_rx: tokio_mpsc::Receiver<Value>,
    mut shutdown_rx: watch::Receiver<bool>,
    emit: F,
    on_voice_signal: V,
) where
    F: Fn(NetEvent) + Send + Sync + 'static,
    V: Fn(GatewayVoiceSignal) + Send + Sync + 'static,
{
    emit(NetEvent::Status(
        "Đang kết nối Discord Gateway v10...".to_string(),
    ));

    let ws_stream = match tokio::time::timeout(Duration::from_secs(15), connect_async(GATEWAY_URL))
        .await
    {
        Ok(Ok((stream, _))) => stream,
        Ok(Err(e)) => {
            emit(NetEvent::Disconnected(format!(
                "Không thể kết nối Gateway: {e}"
            )));
            return;
        }
        Err(_) => {
            emit(NetEvent::Disconnected(
                "Hết thời gian chờ kết nối tới Discord Gateway (timeout 15s).".to_string(),
            ));
            return;
        }
    };

    let (mut write, mut read) = ws_stream.split();

    // Step 1: Read Op 10 Hello to extract heartbeat_interval.
    let heartbeat_ms = match tokio::time::timeout(Duration::from_secs(10), read.next()).await {
        Ok(Some(Ok(WsMessage::Text(txt)))) => parse_hello_interval(&txt).unwrap_or(41_250),
        Ok(Some(Ok(WsMessage::Close(frame)))) => {
            let reason = format_close_frame(frame.as_ref());
            emit(NetEvent::Disconnected(reason));
            return;
        }
        _ => {
            emit(NetEvent::Disconnected(
                "Không nhận được gói Hello từ Discord Gateway.".to_string(),
            ));
            return;
        }
    };

    // Step 2: Send Op 2 Identify.
    let identify = serde_json::json!({
        "op": 2,
        "d": {
            "token": token,
            "capabilities": 16381,
            "properties": {
                "os": "Windows",
                "browser": "Chrome",
                "device": ""
            }
        }
    });

    if let Err(e) = write.send(WsMessage::Text(identify.to_string().into())).await {
        emit(NetEvent::Disconnected(format!(
            "Không gửi được gói Identify: {e}"
        )));
        return;
    }

    emit(NetEvent::Status(
        "Đã gửi xác thực, đang chờ READY...".to_string(),
    ));

    let mut heartbeat_tick = tokio::time::interval(Duration::from_millis(heartbeat_ms.max(5_000)));
    // Consume the immediate first tick so we wait one interval before the first heartbeat.
    heartbeat_tick.tick().await;

    let mut last_seq: Option<u64> = None;

    loop {
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    let _ = write.send(WsMessage::Close(None)).await;
                    emit(NetEvent::Disconnected("Đã ngắt kết nối.".to_string()));
                    return;
                }
            }
            _ = heartbeat_tick.tick() => {
                let hb = serde_json::json!({ "op": 1, "d": last_seq });
                if let Err(e) = write.send(WsMessage::Text(hb.to_string().into())).await {
                    emit(NetEvent::Disconnected(format!("Mất kết nối khi gửi Heartbeat: {e}")));
                    return;
                }
            }
            maybe_out = outbound_rx.recv() => {
                if let Some(payload) = maybe_out {
                    let _ = write.send(WsMessage::Text(payload.to_string().into())).await;
                }
            }
            incoming = read.next() => {
                match incoming {
                    Some(Ok(WsMessage::Text(txt))) => {
                        let Ok(payload) = serde_json::from_str::<Value>(&txt) else {
                            continue;
                        };
                        if let Some(s) = payload.get("s").and_then(Value::as_u64) {
                            last_seq = Some(s);
                        }
                        let op = payload.get("op").and_then(Value::as_u64).unwrap_or(99);
                        match op {
                            // Op 0: Dispatch event (READY, MESSAGE_CREATE, VOICE_*)
                            0 => {
                                let event_name = payload.get("t").and_then(Value::as_str).unwrap_or("");
                                if let Some(d) = payload.get("d") {
                                    handle_dispatch(event_name, d, &emit, &on_voice_signal);
                                }
                            }
                            // Op 1: Server requested an immediate heartbeat.
                            1 => {
                                let hb = serde_json::json!({ "op": 1, "d": last_seq });
                                let _ = write.send(WsMessage::Text(hb.to_string().into())).await;
                            }
                            // Op 7: Server requested reconnect.
                            7 => {
                                emit(NetEvent::Disconnected("Discord yêu cầu kết nối lại (Op 7). Vui lòng bấm Kết nối lại.".to_string()));
                                return;
                            }
                            // Op 9: Invalid session.
                            9 => {
                                emit(NetEvent::Disconnected("Phiên Gateway không hợp lệ (Op 9). Kiểm tra lại token.".to_string()));
                                return;
                            }
                            // Op 11: Heartbeat ACK (expected, no-op).
                            11 => {}
                            _ => {}
                        }
                    }
                    Some(Ok(WsMessage::Close(frame))) => {
                        let reason = format_close_frame(frame.as_ref());
                        emit(NetEvent::Disconnected(reason));
                        return;
                    }
                    Some(Ok(WsMessage::Ping(data))) => {
                        let _ = write.send(WsMessage::Pong(data)).await;
                    }
                    Some(Ok(_)) => {}
                    Some(Err(e)) => {
                        emit(NetEvent::Disconnected(format!("Lỗi WebSocket: {e}")));
                        return;
                    }
                    None => {
                        emit(NetEvent::Disconnected("Kết nối Discord Gateway đã đóng.".to_string()));
                        return;
                    }
                }
            }
        }
    }
}

/// Extracts `d.heartbeat_interval` from a Gateway `Op 10 Hello` text frame.
fn parse_hello_interval(raw: &str) -> Option<u64> {
    let val: Value = serde_json::from_str(raw).ok()?;
    if val.get("op")?.as_u64()? != 10 {
        return None;
    }
    val.get("d")?.get("heartbeat_interval")?.as_u64()
}

/// Converts a WebSocket close frame into a clear Vietnamese disconnect reason.
fn format_close_frame(
    frame: Option<&tokio_tungstenite::tungstenite::protocol::CloseFrame>,
) -> String {
    match frame {
        Some(f) => {
            let code: u16 = f.code.into();
            match code {
                4004 => "Xác thực thất bại (mã 4004): Token sai hoặc đã hết hạn.".to_string(),
                4010 | 4011 | 4013 | 4014 => {
                    format!("Discord từ chối phiên Gateway (mã {code}).")
                }
                _ => format!("Gateway đóng kết nối (mã {code}: {}).", f.reason),
            }
        }
        None => "Gateway đã đóng kết nối.".to_string(),
    }
}

/// Processes Gateway `Op 0` dispatch payloads and forwards UI/voice-relevant events.
fn handle_dispatch<F, V>(event_name: &str, d: &Value, emit: &F, on_voice_signal: &V)
where
    F: Fn(NetEvent),
    V: Fn(GatewayVoiceSignal),
{
    match event_name {
        "READY" => {
            let user_id = d
                .get("user")
                .and_then(|u| u.get("id"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let username = d
                .get("user")
                .and_then(|u| {
                    u.get("global_name")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .or_else(|| u.get("username").and_then(Value::as_str))
                })
                .unwrap_or("Discord User")
                .to_string();

            let guilds = parse_ready_guilds(d);
            let dms = parse_ready_dms(d);

            emit(NetEvent::Connected {
                user_id,
                username,
                guilds,
                dms,
            });
        }
        "MESSAGE_CREATE" => {
            if let Some(msg) = parse_gateway_message(d) {
                emit(NetEvent::NewMessage(msg));
            }
        }
        "VOICE_STATE_UPDATE" => {
            if let (Some(uid), Some(sid)) = (
                d.get("user_id").and_then(Value::as_str),
                d.get("session_id").and_then(Value::as_str),
            ) {
                let ch_id = d
                    .get("channel_id")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                on_voice_signal(GatewayVoiceSignal::StateUpdate {
                    user_id: uid.to_string(),
                    session_id: sid.to_string(),
                    channel_id: ch_id,
                });
            }
        }
        "VOICE_SERVER_UPDATE" => {
            if let Some(token) = d.get("token").and_then(Value::as_str) {
                on_voice_signal(GatewayVoiceSignal::ServerUpdate {
                    guild_id: d
                        .get("guild_id")
                        .and_then(Value::as_str)
                        .map(ToString::to_string),
                    channel_id: d
                        .get("channel_id")
                        .and_then(Value::as_str)
                        .map(ToString::to_string),
                    token: token.to_string(),
                    endpoint: d
                        .get("endpoint")
                        .and_then(Value::as_str)
                        .map(ToString::to_string),
                });
            }
        }
        "STREAM_CREATE" => {
            if let (Some(sk), Some(rsid), Some(rcid)) = (
                d.get("stream_key").and_then(Value::as_str),
                d.get("rtc_server_id").and_then(Value::as_str),
                d.get("rtc_channel_id").and_then(Value::as_str),
            ) {
                on_voice_signal(GatewayVoiceSignal::StreamCreate {
                    stream_key: sk.to_string(),
                    rtc_server_id: rsid.to_string(),
                    rtc_channel_id: rcid.to_string(),
                });
            }
        }
        "STREAM_SERVER_UPDATE" => {
            if let (Some(sk), Some(tok)) = (
                d.get("stream_key").and_then(Value::as_str),
                d.get("token").and_then(Value::as_str),
            ) {
                on_voice_signal(GatewayVoiceSignal::StreamServerUpdate {
                    stream_key: sk.to_string(),
                    token: tok.to_string(),
                    endpoint: d
                        .get("endpoint")
                        .and_then(Value::as_str)
                        .map(ToString::to_string),
                });
            }
        }
        _ => {}
    }
}

/// Parses guilds (and any embedded text channels) from the `READY` payload.
fn parse_ready_guilds(d: &Value) -> Vec<GuildSummary> {
    let Some(arr) = d.get("guilds").and_then(Value::as_array) else {
        return Vec::new();
    };

    arr.iter()
        .filter_map(|g| {
            let id = g.get("id")?.as_str()?.to_string();
            // User READY payloads may store guild name under `name` or `properties.name`.
            let name = g
                .get("name")
                .and_then(Value::as_str)
                .or_else(|| {
                    g.get("properties")
                        .and_then(|p| p.get("name"))
                        .and_then(Value::as_str)
                })
                .unwrap_or("Server")
                .to_string();

            let mut channels = Vec::new();
            if let Some(ch_arr) = g.get("channels").and_then(Value::as_array) {
                let mut temp: Vec<(bool, i64, ChannelSummary)> = ch_arr
                    .iter()
                    .filter_map(|c| {
                        let kind = c.get("type")?.as_u64()? as u8;
                        if kind != 0 && kind != 5 && kind != 2 {
                            return None;
                        }
                        let cid = c.get("id")?.as_str()?.to_string();
                        let cname = c
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("kênh")
                            .to_string();
                        let pos = c.get("position").and_then(Value::as_i64).unwrap_or(0);
                        let is_voice = kind == 2;
                        Some((
                            is_voice,
                            pos,
                            ChannelSummary {
                                id: cid,
                                name: cname,
                                is_voice,
                            },
                        ))
                    })
                    .collect();
                temp.sort_by_key(|(is_voice, pos, _)| (*is_voice, *pos));
                channels = temp.into_iter().map(|(_, _, c)| c).collect();
            }

            Some(GuildSummary { id, name, channels })
        })
        .collect()
}

/// Parses DM / Group DM channels from `READY.private_channels`.
fn parse_ready_dms(d: &Value) -> Vec<ChannelSummary> {
    let Some(arr) = d.get("private_channels").and_then(Value::as_array) else {
        return Vec::new();
    };

    arr.iter()
        .filter_map(|c| {
            let id = c.get("id")?.as_str()?.to_string();

            // Prefer explicit group name; otherwise join recipient names.
            let name = c
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| {
                    let names: Vec<&str> = c
                        .get("recipients")
                        .and_then(Value::as_array)
                        .map(|recs| {
                            recs.iter()
                                .filter_map(|r| {
                                    r.get("global_name")
                                        .and_then(Value::as_str)
                                        .filter(|s| !s.trim().is_empty())
                                        .or_else(|| r.get("username").and_then(Value::as_str))
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    if names.is_empty() {
                        format!("DM #{id}")
                    } else {
                        names.join(", ")
                    }
                });

            Some(ChannelSummary {
                id,
                name,
                is_voice: false,
            })
        })
        .collect()
}

/// Parses a `MESSAGE_CREATE` dispatch payload into a `ChatMessage`.
fn parse_gateway_message(d: &Value) -> Option<ChatMessage> {
    let id = d.get("id")?.as_str()?.to_string();
    let channel_id = d.get("channel_id")?.as_str()?.to_string();
    let author = d.get("author")?;
    let author_name = author
        .get("global_name")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .or_else(|| author.get("username").and_then(Value::as_str))
        .unwrap_or("Unknown")
        .to_string();
    let content = d
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let timestamp = d
        .get("timestamp")
        .and_then(Value::as_str)
        .map(format_short_time)
        .unwrap_or_default();

    let attachments = d
        .get("attachments")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|a| {
                    let url = a.get("url")?.as_str()?;
                    let filename = a.get("filename").and_then(Value::as_str).unwrap_or("");
                    if filename.is_empty() {
                        Some(url.to_string())
                    } else {
                        Some(format!("{filename} ({url})"))
                    }
                })
                .collect()
        })
        .unwrap_or_default();

    Some(ChatMessage {
        id,
        channel_id,
        author_name,
        content,
        timestamp,
        attachments,
    })
}
