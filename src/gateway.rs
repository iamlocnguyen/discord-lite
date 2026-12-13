use std::collections::{HashMap, HashSet};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::sync::{mpsc as tokio_mpsc, watch};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;

use crate::models::{
    AttachmentInfo, ChannelReadState, ChannelSummary, ChatMessage, DmCallInfo, EmbedSummary,
    EmojiKey, FriendInfo, GatewayVoiceSignal, GuildMuteSettings, GuildRole, GuildSummary,
    MemberInfo, MessagePatch, MessageReaction, MessageReplyPreview, NetEvent, PresenceStatus,
    RelationshipType, TypingNotice, VoiceParticipant, format_full_time, format_short_time,
    guild_initials, sanitize_filename,
};

const GATEWAY_URL: &str = "wss://gateway.discord.gg/?v=10&encoding=json";

/// Runs the Discord Gateway v10 WebSocket session until disconnected or cancelled.
///
/// Lifecycle:
/// 1. Connects to `wss://gateway.discord.gg/?v=10&encoding=json`.
/// 2. Waits for `Op 10 Hello` to obtain `heartbeat_interval`.
/// 3. Sends `Op 2 Identify` with the user's token (never logged).
/// 4. Maintains periodic `Op 1 Heartbeat` frames and dispatches chat, reaction, typing,
///    presence, read-state, voice-participant, and Go Live signaling events.
pub async fn run_gateway<F, V>(
    token: String,
    initial_status: PresenceStatus,
    initial_custom_status: String,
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

    let heartbeat_ms = match tokio::time::timeout(Duration::from_secs(10), read.next()).await {
        Ok(Some(Ok(WsMessage::Text(txt)))) => parse_hello_interval(&txt).unwrap_or(41_250),
        Ok(Some(Ok(WsMessage::Close(frame)))) => {
            emit(NetEvent::Disconnected(format_close_frame(frame.as_ref())));
            return;
        }
        _ => {
            emit(NetEvent::Disconnected(
                "Không nhận được gói Hello từ Discord Gateway.".to_string(),
            ));
            return;
        }
    };

    let presence_d = build_presence_d(initial_status, &initial_custom_status);
    let identify = serde_json::json!({
        "op": 2,
        "d": {
            "token": token,
            "capabilities": 16381,
            "properties": {
                "os": "Windows",
                "browser": "Chrome",
                "device": ""
            },
            "presence": presence_d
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
    heartbeat_tick.tick().await;

    let mut last_seq: Option<u64> = None;
    let mut self_user_id = String::new();
    let mut user_names: HashMap<String, String> = HashMap::new();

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
                            0 => {
                                let event_name = payload.get("t").and_then(Value::as_str).unwrap_or("");
                                if let Some(d) = payload.get("d") {
                                    handle_dispatch(
                                        event_name,
                                        d,
                                        &mut self_user_id,
                                        &mut user_names,
                                        &emit,
                                        &on_voice_signal,
                                    );
                                }
                            }
                            1 => {
                                let hb = serde_json::json!({ "op": 1, "d": last_seq });
                                let _ = write.send(WsMessage::Text(hb.to_string().into())).await;
                            }
                            7 => {
                                emit(NetEvent::Disconnected("Discord yêu cầu kết nối lại (Op 7). Vui lòng bấm Kết nối lại.".to_string()));
                                return;
                            }
                            9 => {
                                emit(NetEvent::Disconnected("Phiên Gateway không hợp lệ (Op 9). Kiểm tra lại token.".to_string()));
                                return;
                            }
                            11 => {}
                            _ => {}
                        }
                    }
                    Some(Ok(WsMessage::Close(frame))) => {
                        emit(NetEvent::Disconnected(format_close_frame(frame.as_ref())));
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
fn handle_dispatch<F, V>(
    event_name: &str,
    d: &Value,
    self_user_id: &mut String,
    user_names: &mut HashMap<String, String>,
    emit: &F,
    on_voice_signal: &V,
) where
    F: Fn(NetEvent),
    V: Fn(GatewayVoiceSignal),
{
    match event_name {
        "READY" => {
            let uid = d
                .get("user")
                .and_then(|u| u.get("id"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let username = d
                .get("user")
                .and_then(extract_user_display_name)
                .unwrap_or_else(|| "Discord User".to_string());

            *self_user_id = uid.clone();
            if !uid.is_empty() {
                user_names.insert(uid.clone(), username.clone());
            }

            // Populate global user cache from deduped `READY.users` when present.
            if let Some(users) = d.get("users").and_then(Value::as_array) {
                for u in users {
                    if let (Some(id), Some(name)) = (
                        u.get("id").and_then(Value::as_str),
                        extract_user_display_name(u),
                    ) {
                        user_names.insert(id.to_string(), name);
                    }
                }
            }

            let guilds = parse_ready_guilds(d, user_names, emit);
            let dms = parse_ready_dms(d, user_names);
            let read_states = parse_read_states(d);
            let voice_participants = parse_ready_voice_states(d, user_names);
            let friends = parse_ready_relationships(d, user_names);
            let guild_settings = parse_user_guild_settings(d);

            emit(NetEvent::Connected {
                user_id: uid,
                username,
                guilds,
                dms,
            });
            if !read_states.is_empty() {
                emit(NetEvent::ReadStatesLoaded(read_states));
            }
            if !voice_participants.is_empty() {
                emit(NetEvent::VoiceStatesSnapshot(voice_participants));
            }
            if !friends.is_empty() {
                emit(NetEvent::RelationshipsLoaded(friends));
            }
            if !guild_settings.is_empty() {
                emit(NetEvent::GuildSettingsLoaded(guild_settings));
            }
        }
        "THREAD_CREATE" => {
            if let (Some(gid), Some(thread)) = (
                d.get("guild_id").and_then(Value::as_str),
                parse_thread_channel(d),
            ) {
                emit(NetEvent::ThreadCreated {
                    guild_id: gid.to_string(),
                    thread,
                });
            }
        }
        "THREAD_UPDATE" => {
            if let (Some(gid), Some(thread)) = (
                d.get("guild_id").and_then(Value::as_str),
                parse_thread_channel(d),
            ) {
                emit(NetEvent::ThreadUpdated {
                    guild_id: gid.to_string(),
                    thread,
                });
            }
        }
        "THREAD_DELETE" => {
            if let (Some(gid), Some(tid)) = (
                d.get("guild_id").and_then(Value::as_str),
                d.get("id").and_then(Value::as_str),
            ) {
                emit(NetEvent::ThreadDeleted {
                    guild_id: gid.to_string(),
                    thread_id: tid.to_string(),
                });
            }
        }
        "THREAD_LIST_SYNC" => {
            if let (Some(gid), Some(arr)) = (
                d.get("guild_id").and_then(Value::as_str),
                d.get("threads").and_then(Value::as_array),
            ) {
                for item in arr {
                    if let Some(thread) = parse_thread_channel(item) {
                        emit(NetEvent::ThreadCreated {
                            guild_id: gid.to_string(),
                            thread,
                        });
                    }
                }
            }
        }
        "RELATIONSHIP_ADD" => {
            if let Some(friend) = parse_single_relationship(d, user_names, &HashMap::new()) {
                emit(NetEvent::RelationshipUpdated(friend));
            }
        }
        "RELATIONSHIP_REMOVE" => {
            if let Some(uid) = d.get("id").and_then(Value::as_str) {
                emit(NetEvent::RelationshipRemoved {
                    user_id: uid.to_string(),
                });
            }
        }
        "USER_GUILD_SETTINGS_UPDATE" => {
            if let Some(gid) = d.get("guild_id").and_then(Value::as_str) {
                let mut map = HashMap::new();
                if let Some(gs) = parse_single_guild_setting(d) {
                    map.insert(gid.to_string(), gs);
                    emit(NetEvent::GuildSettingsLoaded(map));
                }
            }
        }
        "CHANNEL_CREATE" => {
            let kind = d.get("type").and_then(Value::as_u64).unwrap_or(99);
            if matches!(kind, 1 | 3)
                && let Some(dm) = parse_single_dm(d, user_names)
            {
                emit(NetEvent::DmChannelOpened(dm));
            }
        }
        "CHANNEL_UPDATE" => {
            if let Some(cid) = d.get("id").and_then(Value::as_str) {
                let guild_id = d
                    .get("guild_id")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                let topic = d
                    .get("topic")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
                emit(NetEvent::ChannelTopicUpdated {
                    guild_id,
                    channel_id: cid.to_string(),
                    topic,
                });
            }
        }
        "CHANNEL_PINS_UPDATE" => {
            if let Some(cid) = d.get("channel_id").and_then(Value::as_str) {
                emit(NetEvent::ChannelPinsUpdated {
                    channel_id: cid.to_string(),
                });
            }
        }
        "MESSAGE_CREATE" => {
            if let Some(msg) = parse_gateway_message(d, self_user_id) {
                user_names.insert(msg.author_id.clone(), msg.author_name.clone());
                emit(NetEvent::NewMessage(Box::new(msg)));
            }
        }
        "MESSAGE_UPDATE" => {
            if let Some(patch) = parse_message_patch(d) {
                emit(NetEvent::MessageUpdated(patch));
            }
        }
        "MESSAGE_DELETE" => {
            if let (Some(id), Some(channel_id)) = (
                d.get("id").and_then(Value::as_str),
                d.get("channel_id").and_then(Value::as_str),
            ) {
                emit(NetEvent::MessageDeleted {
                    channel_id: channel_id.to_string(),
                    message_id: id.to_string(),
                });
            }
        }
        "MESSAGE_DELETE_BULK" => {
            if let (Some(channel_id), Some(ids)) = (
                d.get("channel_id").and_then(Value::as_str),
                d.get("ids").and_then(Value::as_array),
            ) {
                let message_ids: Vec<String> = ids
                    .iter()
                    .filter_map(Value::as_str)
                    .map(ToString::to_string)
                    .collect();
                if !message_ids.is_empty() {
                    emit(NetEvent::MessagesBulkDeleted {
                        channel_id: channel_id.to_string(),
                        message_ids,
                    });
                }
            }
        }
        "MESSAGE_REACTION_ADD" => {
            if let (Some(uid), Some(cid), Some(mid), Some(emoji)) = (
                d.get("user_id").and_then(Value::as_str),
                d.get("channel_id").and_then(Value::as_str),
                d.get("message_id").and_then(Value::as_str),
                d.get("emoji").and_then(parse_emoji_key),
            ) {
                emit(NetEvent::ReactionAdded {
                    channel_id: cid.to_string(),
                    message_id: mid.to_string(),
                    user_id: uid.to_string(),
                    emoji,
                });
            }
        }
        "MESSAGE_REACTION_REMOVE" => {
            if let (Some(uid), Some(cid), Some(mid), Some(emoji)) = (
                d.get("user_id").and_then(Value::as_str),
                d.get("channel_id").and_then(Value::as_str),
                d.get("message_id").and_then(Value::as_str),
                d.get("emoji").and_then(parse_emoji_key),
            ) {
                emit(NetEvent::ReactionRemoved {
                    channel_id: cid.to_string(),
                    message_id: mid.to_string(),
                    user_id: uid.to_string(),
                    emoji,
                });
            }
        }
        "MESSAGE_REACTION_REMOVE_ALL" => {
            if let (Some(cid), Some(mid)) = (
                d.get("channel_id").and_then(Value::as_str),
                d.get("message_id").and_then(Value::as_str),
            ) {
                emit(NetEvent::ReactionRemovedAll {
                    channel_id: cid.to_string(),
                    message_id: mid.to_string(),
                });
            }
        }
        "MESSAGE_REACTION_REMOVE_EMOJI" => {
            if let (Some(cid), Some(mid), Some(emoji)) = (
                d.get("channel_id").and_then(Value::as_str),
                d.get("message_id").and_then(Value::as_str),
                d.get("emoji").and_then(parse_emoji_key),
            ) {
                emit(NetEvent::ReactionRemovedEmoji {
                    channel_id: cid.to_string(),
                    message_id: mid.to_string(),
                    emoji,
                });
            }
        }
        "TYPING_START" => {
            if let (Some(cid), Some(uid)) = (
                d.get("channel_id").and_then(Value::as_str),
                d.get("user_id").and_then(Value::as_str),
            ) && uid != self_user_id.as_str()
            {
                let username = d
                    .get("member")
                    .and_then(|m| extract_member_display_name(m, user_names))
                    .or_else(|| user_names.get(uid).cloned())
                    .unwrap_or_else(|| "Ai đó".to_string());
                emit(NetEvent::TypingStarted(TypingNotice {
                    channel_id: cid.to_string(),
                    user_id: uid.to_string(),
                    username,
                }));
            }
        }
        "PRESENCE_UPDATE" => {
            if let Some(uid) = d
                .get("user")
                .and_then(|u| u.get("id"))
                .and_then(Value::as_str)
            {
                let name = d
                    .get("user")
                    .and_then(extract_user_display_name)
                    .or_else(|| user_names.get(uid).cloned())
                    .unwrap_or_else(|| format!("User {}", &uid[..uid.len().min(6)]));
                user_names.insert(uid.to_string(), name.clone());
                let status = d
                    .get("status")
                    .and_then(Value::as_str)
                    .map(PresenceStatus::from_discord_str)
                    .unwrap_or(PresenceStatus::Unknown);
                let custom_status = extract_custom_status(d);
                let guild_id = d
                    .get("guild_id")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                emit(NetEvent::PresenceUpdated {
                    guild_id,
                    member: MemberInfo {
                        user_id: uid.to_string(),
                        username: name,
                        status,
                        role_ids: Vec::new(),
                        custom_status,
                    },
                });
            }
        }
        "MESSAGE_ACK" => {
            if let (Some(cid), Some(mid)) = (
                d.get("channel_id").and_then(Value::as_str),
                d.get("message_id").and_then(Value::as_str),
            ) {
                emit(NetEvent::ChannelAcked {
                    channel_id: cid.to_string(),
                    message_id: mid.to_string(),
                });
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
                let guild_id = d
                    .get("guild_id")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                let username = d
                    .get("member")
                    .and_then(|m| extract_member_display_name(m, user_names))
                    .or_else(|| user_names.get(uid).cloned())
                    .unwrap_or_else(|| format!("User {}", &uid[..uid.len().min(6)]));
                user_names.insert(uid.to_string(), username.clone());

                emit(NetEvent::VoiceStateChanged {
                    user_id: uid.to_string(),
                    username,
                    guild_id,
                    channel_id: ch_id.clone(),
                    self_mute: d.get("self_mute").and_then(Value::as_bool).unwrap_or(false)
                        || d.get("mute").and_then(Value::as_bool).unwrap_or(false),
                    self_deaf: d.get("self_deaf").and_then(Value::as_bool).unwrap_or(false)
                        || d.get("deaf").and_then(Value::as_bool).unwrap_or(false),
                });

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
        "CALL_CREATE" | "CALL_UPDATE" => {
            if let Some(channel_id) = d.get("channel_id").and_then(Value::as_str) {
                let message_id = d
                    .get("message_id")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                let ringing_user_ids = d
                    .get("ringing")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(ToString::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                let mut participant_ids = Vec::new();
                if let Some(vs_arr) = d.get("voice_states").and_then(Value::as_array) {
                    for vs in vs_arr {
                        if let Some(uid) = vs.get("user_id").and_then(Value::as_str) {
                            participant_ids.push(uid.to_string());
                            let ch_opt = vs
                                .get("channel_id")
                                .and_then(Value::as_str)
                                .map(ToString::to_string)
                                .or_else(|| Some(channel_id.to_string()));
                            let uname = user_names
                                .get(uid)
                                .cloned()
                                .unwrap_or_else(|| format!("User {}", &uid[..uid.len().min(6)]));
                            emit(NetEvent::VoiceStateChanged {
                                user_id: uid.to_string(),
                                username: uname,
                                guild_id: None,
                                channel_id: ch_opt,
                                self_mute: vs.get("self_mute").and_then(Value::as_bool).unwrap_or(false),
                                self_deaf: vs.get("self_deaf").and_then(Value::as_bool).unwrap_or(false),
                            });
                        }
                    }
                }
                emit(NetEvent::DmCallUpdated(DmCallInfo {
                    channel_id: channel_id.to_string(),
                    message_id,
                    ringing_user_ids,
                    participant_ids,
                }));
            }
        }
        "CALL_DELETE" => {
            if let Some(channel_id) = d.get("channel_id").and_then(Value::as_str) {
                let message_id = d
                    .get("message_id")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                emit(NetEvent::DmCallDeleted {
                    channel_id: channel_id.to_string(),
                    message_id,
                });
            }
        }
        _ => {}
    }
}

/// Extracts a user's preferred display name (`global_name` fallback `username`).
fn extract_user_display_name(u: &Value) -> Option<String> {
    u.get("global_name")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .or_else(|| u.get("username").and_then(Value::as_str))
        .map(ToString::to_string)
}

/// Extracts a guild member's display name (`nick` -> `user.global_name` -> `user.username`).
fn extract_member_display_name(m: &Value, user_names: &mut HashMap<String, String>) -> Option<String> {
    let uid = m
        .get("user")
        .and_then(|u| u.get("id"))
        .and_then(Value::as_str)
        .or_else(|| m.get("user_id").and_then(Value::as_str));

    if let Some(u) = m.get("user")
        && let (Some(id), Some(uname)) = (u.get("id").and_then(Value::as_str), extract_user_display_name(u))
    {
        user_names.insert(id.to_string(), uname);
    }

    m.get("nick")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(ToString::to_string)
        .or_else(|| m.get("user").and_then(extract_user_display_name))
        .or_else(|| uid.and_then(|id| user_names.get(id).cloned()))
}

/// Builds the Gateway `presence` object (`Op 2` / `Op 3`) including optional `type: 4` custom status.
pub fn build_presence_d(status: PresenceStatus, custom_status: &str) -> Value {
    let trimmed = custom_status.trim();
    let activities = if trimmed.is_empty() {
        Vec::new()
    } else {
        vec![serde_json::json!({
            "name": "Custom Status",
            "type": 4,
            "state": trimmed,
        })]
    };
    serde_json::json!({
        "status": status.as_discord_op3_str(),
        "since": 0,
        "activities": activities,
        "afk": false,
    })
}

/// Extracts custom status text (`activities` entry with `type == 4`) from a presence payload.
fn extract_custom_status(presence: &Value) -> Option<String> {
    presence
        .get("activities")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter().find_map(|act| {
                if act.get("type").and_then(Value::as_u64) == Some(4) {
                    act.get("state")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string)
                } else {
                    None
                }
            })
        })
}

/// Parses a Gateway thread channel object (`type == 11 || 12`) into [`ChannelSummary`].
fn parse_thread_channel(c: &Value) -> Option<ChannelSummary> {
    let kind = c.get("type")?.as_u64()? as u8;
    if !matches!(kind, 10..=12) {
        return None;
    }
    let id = c.get("id")?.as_str()?.to_string();
    let name = c
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("chủ-đề")
        .to_string();
    let parent_id = c
        .get("parent_id")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let archived = c
        .get("thread_metadata")
        .and_then(|tm| tm.get("archived"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Some(ChannelSummary {
        id,
        name,
        topic: None,
        parent_id,
        position: 0,
        is_voice: false,
        is_category: false,
        is_thread: true,
        archived,
        is_group_dm: false,
    })
}

/// Parses guilds, categories/channels, active threads, roles, and initial known members/presences from `READY`.
fn parse_ready_guilds<F>(
    d: &Value,
    user_names: &mut HashMap<String, String>,
    emit: &F,
) -> Vec<GuildSummary>
where
    F: Fn(NetEvent),
{
    let Some(arr) = d.get("guilds").and_then(Value::as_array) else {
        return Vec::new();
    };

    arr.iter()
        .filter_map(|g| {
            let id = g.get("id")?.as_str()?.to_string();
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
            let initials = guild_initials(&name);

            let roles: Vec<GuildRole> = g
                .get("roles")
                .and_then(Value::as_array)
                .map(|r_arr| {
                    r_arr
                        .iter()
                        .filter_map(|r| {
                            Some(GuildRole {
                                id: r.get("id")?.as_str()?.to_string(),
                                name: r
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .unwrap_or("role")
                                    .to_string(),
                                color: r.get("color").and_then(Value::as_u64).unwrap_or(0) as u32,
                                position: r.get("position").and_then(Value::as_i64).unwrap_or(0) as i32,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();

            let mut channels = Vec::new();
            if let Some(ch_arr) = g.get("channels").and_then(Value::as_array) {
                let mut temp: Vec<(bool, i32, ChannelSummary)> = ch_arr
                    .iter()
                    .filter_map(|c| {
                        let kind = c.get("type")?.as_u64()? as u8;
                        if !matches!(kind, 0 | 2 | 4 | 5) {
                            return None;
                        }
                        let cid = c.get("id")?.as_str()?.to_string();
                        let cname = c
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("kênh")
                            .to_string();
                        let pos = c.get("position").and_then(Value::as_i64).unwrap_or(0) as i32;
                        let parent_id = c
                            .get("parent_id")
                            .and_then(Value::as_str)
                            .map(ToString::to_string);
                        let topic = c
                            .get("topic")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string);
                        let is_voice = kind == 2;
                        Some((
                            is_voice,
                            pos,
                            ChannelSummary {
                                id: cid,
                                name: cname,
                                topic,
                                parent_id,
                                position: pos,
                                is_voice,
                                is_category: kind == 4,
                                is_thread: false,
                                archived: false,
                                is_group_dm: false,
                            },
                        ))
                    })
                    .collect();
                temp.sort_by_key(|(is_voice, pos, _)| (*is_voice, *pos));
                channels = temp.into_iter().map(|(_, _, c)| c).collect();
            }

            if let Some(th_arr) = g.get("threads").and_then(Value::as_array) {
                for th in th_arr {
                    if let Some(parsed) = parse_thread_channel(th)
                        && !channels.iter().any(|c| c.id == parsed.id)
                    {
                        channels.push(parsed);
                    }
                }
            }

            // Collect known guild members and presences present in READY.
            let mut status_map: HashMap<String, (PresenceStatus, Option<String>)> = HashMap::new();
            if let Some(presences) = g.get("presences").and_then(Value::as_array) {
                for p in presences {
                    if let Some(uid) = p.get("user").and_then(|u| u.get("id")).and_then(Value::as_str) {
                        let st = p
                            .get("status")
                            .and_then(Value::as_str)
                            .map(PresenceStatus::from_discord_str)
                            .unwrap_or(PresenceStatus::Unknown);
                        let custom = extract_custom_status(p);
                        status_map.insert(uid.to_string(), (st, custom));
                    }
                }
            }

            let mut members_map: HashMap<String, MemberInfo> = HashMap::new();
            if let Some(m_arr) = g.get("members").and_then(Value::as_array) {
                for m in m_arr {
                    let uid = m
                        .get("user")
                        .and_then(|u| u.get("id"))
                        .and_then(Value::as_str)
                        .or_else(|| m.get("user_id").and_then(Value::as_str));
                    if let Some(uid) = uid {
                        let uname = extract_member_display_name(m, user_names)
                            .unwrap_or_else(|| format!("User {}", &uid[..uid.len().min(6)]));
                        let (status, custom_status) = status_map
                            .get(uid)
                            .cloned()
                            .unwrap_or((PresenceStatus::Unknown, None));
                        let role_ids = m
                            .get("roles")
                            .and_then(Value::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(Value::as_str)
                                    .map(ToString::to_string)
                                    .collect()
                            })
                            .unwrap_or_default();
                        members_map.insert(
                            uid.to_string(),
                            MemberInfo {
                                user_id: uid.to_string(),
                                username: uname,
                                status,
                                role_ids,
                                custom_status,
                            },
                        );
                    }
                }
            }

            if !members_map.is_empty() {
                emit(NetEvent::MembersLoaded {
                    guild_id: id.clone(),
                    members: members_map.into_values().collect(),
                });
            }

            Some(GuildSummary {
                id,
                name,
                initials,
                channels,
                roles,
            })
        })
        .collect()
}

/// Parses a single DM or Group DM channel JSON object (`type == 1 | 3`).
fn parse_single_dm(c: &Value, user_names: &mut HashMap<String, String>) -> Option<ChannelSummary> {
    let id = c.get("id")?.as_str()?.to_string();
    let kind = c.get("type").and_then(Value::as_u64).unwrap_or(1);

    if let Some(recs) = c.get("recipients").and_then(Value::as_array) {
        for r in recs {
            if let (Some(rid), Some(rname)) = (
                r.get("id").and_then(Value::as_str),
                extract_user_display_name(r),
            ) {
                user_names.insert(rid.to_string(), rname);
            }
        }
    }

    let name = c
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| {
            let names: Vec<String> = c
                .get("recipients")
                .and_then(Value::as_array)
                .map(|recs| recs.iter().filter_map(extract_user_display_name).collect())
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
        topic: None,
        parent_id: None,
        position: 0,
        is_voice: false,
        is_category: false,
        is_thread: false,
        archived: false,
        is_group_dm: kind == 3,
    })
}

/// Parses DM / Group DM channels from `READY.private_channels`.
fn parse_ready_dms(d: &Value, user_names: &mut HashMap<String, String>) -> Vec<ChannelSummary> {
    let Some(arr) = d.get("private_channels").and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|c| parse_single_dm(c, user_names))
        .collect()
}

/// Parses one relationship entry from `READY.relationships` or `RELATIONSHIP_ADD`.
fn parse_single_relationship(
    rel: &Value,
    user_names: &HashMap<String, String>,
    status_map: &HashMap<String, (PresenceStatus, Option<String>)>,
) -> Option<FriendInfo> {
    let kind = rel
        .get("type")
        .and_then(Value::as_u64)
        .and_then(RelationshipType::from_discord_u64)?;
    let user_obj = rel.get("user");
    let uid = rel
        .get("id")
        .and_then(Value::as_str)
        .or_else(|| user_obj.and_then(|u| u.get("id")).and_then(Value::as_str))?
        .to_string();
    let username = user_obj
        .and_then(extract_user_display_name)
        .or_else(|| rel.get("nickname").and_then(Value::as_str).map(ToString::to_string))
        .or_else(|| user_names.get(&uid).cloned())
        .unwrap_or_else(|| format!("User {}", &uid[..uid.len().min(6)]));
    let (status, custom_status) = status_map
        .get(&uid)
        .cloned()
        .unwrap_or((PresenceStatus::Offline, None));
    Some(FriendInfo {
        user_id: uid,
        username,
        relationship: kind,
        status,
        custom_status,
    })
}

/// Parses `READY.relationships` (and cross-references top-level `READY.presences` if present).
fn parse_ready_relationships(d: &Value, user_names: &HashMap<String, String>) -> Vec<FriendInfo> {
    let mut status_map: HashMap<String, (PresenceStatus, Option<String>)> = HashMap::new();
    if let Some(presences) = d.get("presences").and_then(Value::as_array) {
        for p in presences {
            if let Some(uid) = p.get("user").and_then(|u| u.get("id")).and_then(Value::as_str) {
                let st = p
                    .get("status")
                    .and_then(Value::as_str)
                    .map(PresenceStatus::from_discord_str)
                    .unwrap_or(PresenceStatus::Unknown);
                status_map.insert(uid.to_string(), (st, extract_custom_status(p)));
            }
        }
    }

    let Some(arr) = d.get("relationships").and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|rel| parse_single_relationship(rel, user_names, &status_map))
        .collect()
}

/// Parses one guild entry in `user_guild_settings` or `USER_GUILD_SETTINGS_UPDATE`.
fn parse_single_guild_setting(entry: &Value) -> Option<GuildMuteSettings> {
    let muted = entry.get("muted").and_then(Value::as_bool).unwrap_or(false);
    let mut muted_channels = HashSet::new();
    if let Some(overrides) = entry.get("channel_overrides") {
        if let Some(obj) = overrides.as_object() {
            for (cid, ov) in obj {
                if ov.get("muted").and_then(Value::as_bool) == Some(true) {
                    muted_channels.insert(cid.clone());
                }
            }
        } else if let Some(arr) = overrides.as_array() {
            for ov in arr {
                if ov.get("muted").and_then(Value::as_bool) == Some(true)
                    && let Some(cid) = ov.get("channel_id").and_then(Value::as_str)
                {
                    muted_channels.insert(cid.to_string());
                }
            }
        }
    }
    Some(GuildMuteSettings {
        muted,
        muted_channels,
    })
}

/// Parses `READY.user_guild_settings` (supports flat array or `{ "entries": [...] }`).
fn parse_user_guild_settings(d: &Value) -> HashMap<String, GuildMuteSettings> {
    let entries = d.get("user_guild_settings").and_then(|s| {
        s.as_array()
            .or_else(|| s.get("entries").and_then(Value::as_array))
    });
    let Some(arr) = entries else {
        return HashMap::new();
    };
    let mut out = HashMap::new();
    for item in arr {
        if let Some(gid) = item.get("guild_id").and_then(Value::as_str)
            && let Some(gs) = parse_single_guild_setting(item)
        {
            out.insert(gid.to_string(), gs);
        }
    }
    out
}

/// Parses `READY.read_state` whether encoded as a flat array or versioned `{ "entries": [...] }`.
fn parse_read_states(d: &Value) -> Vec<ChannelReadState> {
    let entries = d
        .get("read_state")
        .and_then(|rs| {
            rs.as_array()
                .or_else(|| rs.get("entries").and_then(Value::as_array))
        });
    let Some(arr) = entries else {
        return Vec::new();
    };

    arr.iter()
        .filter_map(|entry| {
            let channel_id = entry.get("id")?.as_str()?.to_string();
            let last_read_message_id = entry
                .get("last_message_id")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            let mention_count = entry
                .get("mention_count")
                .and_then(Value::as_u64)
                .unwrap_or(0) as u32;
            Some(ChannelReadState {
                channel_id,
                last_read_message_id,
                mention_count,
            })
        })
        .collect()
}

/// Parses initial `voice_states` embedded in `READY.guilds[]` so populated voice channels appear right away.
fn parse_ready_voice_states(
    d: &Value,
    user_names: &HashMap<String, String>,
) -> Vec<VoiceParticipant> {
    let Some(guilds) = d.get("guilds").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for g in guilds {
        let gid = g.get("id").and_then(Value::as_str).map(ToString::to_string);
        let Some(v_states) = g.get("voice_states").and_then(Value::as_array) else {
            continue;
        };
        for vs in v_states {
            let Some(uid) = vs.get("user_id").and_then(Value::as_str) else {
                continue;
            };
            let Some(cid) = vs.get("channel_id").and_then(Value::as_str) else {
                continue;
            };
            let username = user_names
                .get(uid)
                .cloned()
                .unwrap_or_else(|| format!("User {}", &uid[..uid.len().min(6)]));
            out.push(VoiceParticipant {
                user_id: uid.to_string(),
                username,
                guild_id: gid.clone(),
                channel_id: cid.to_string(),
                self_mute: vs.get("self_mute").and_then(Value::as_bool).unwrap_or(false)
                    || vs.get("mute").and_then(Value::as_bool).unwrap_or(false),
                self_deaf: vs.get("self_deaf").and_then(Value::as_bool).unwrap_or(false)
                    || vs.get("deaf").and_then(Value::as_bool).unwrap_or(false),
            });
        }
    }
    out
}

/// Parses a `MESSAGE_CREATE` dispatch payload into a [`ChatMessage`].
fn parse_gateway_message(d: &Value, self_user_id: &str) -> Option<ChatMessage> {
    let id = d.get("id")?.as_str()?.to_string();
    let channel_id = d.get("channel_id")?.as_str()?.to_string();
    let author = d.get("author")?;
    let author_id = author
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let author_name = extract_user_display_name(author).unwrap_or_else(|| "Unknown".to_string());
    let content = d
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let raw_ts = d.get("timestamp").and_then(Value::as_str).unwrap_or("");
    let timestamp = format_short_time(raw_ts);
    let timestamp_full = format_full_time(raw_ts);
    let edited = d
        .get("edited_timestamp")
        .is_some_and(|v| !v.is_null());
    let pinned = d.get("pinned").and_then(Value::as_bool).unwrap_or(false);
    let msg_type = d.get("type").and_then(Value::as_u64).unwrap_or(0) as u8;
    let is_system = !matches!(msg_type, 0 | 19);

    let attachments = parse_attachments_array(d.get("attachments"));
    let embeds = parse_embeds_array(d.get("embeds"));
    let sticker_names = d
        .get("sticker_items")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|s| s.get("name").and_then(Value::as_str))
                .filter(|s| !s.trim().is_empty())
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();
    let forwarded_snippet = d
        .get("message_snapshots")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter()
                .filter_map(|snap| snap.get("message")?.get("content")?.as_str())
                .map(str::trim)
                .find(|s| !s.is_empty())
                .map(ToString::to_string)
        });

    let content = if content.is_empty() && is_system {
        match msg_type {
            3 => "📞 Đã bắt đầu cuộc gọi.".to_string(),
            6 => "📌 Đã ghim một tin nhắn vào kênh này.".to_string(),
            7 => "👋 Đã tham gia máy chủ.".to_string(),
            8..=11 => "💎 Đã tăng cường máy chủ!".to_string(),
            _ => format!("[Tin nhắn hệ thống loại {msg_type}]"),
        }
    } else {
        content
    };

    let reactions = d
        .get("reactions")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|r| {
                    let emoji = parse_emoji_key(r.get("emoji")?)?;
                    let count = r.get("count").and_then(Value::as_u64).unwrap_or(1) as u32;
                    let me = r.get("me").and_then(Value::as_bool).unwrap_or(false);
                    Some(MessageReaction { emoji, count, me })
                })
                .collect()
        })
        .unwrap_or_default();

    let reply_to = d.get("referenced_message").and_then(|rm| {
        let rid = rm.get("id")?.as_str()?.to_string();
        let rauthor = rm
            .get("author")
            .and_then(extract_user_display_name)
            .unwrap_or_else(|| "Unknown".to_string());
        let rcontent = rm.get("content").and_then(Value::as_str).unwrap_or("");
        let mut snippet: String = rcontent.chars().take(72).collect();
        if rcontent.chars().count() > 72 {
            snippet.push_str("...");
        }
        if snippet.is_empty() {
            snippet = "[Tệp đính kèm / Embed]".to_string();
        }
        Some(MessageReplyPreview {
            message_id: rid,
            author_name: rauthor,
            content_snippet: snippet,
        })
    });

    let mentions_me = d
        .get("mention_everyone")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || (!self_user_id.is_empty()
            && d.get("mentions")
                .and_then(Value::as_array)
                .is_some_and(|ms| {
                    ms.iter()
                        .any(|u| u.get("id").and_then(Value::as_str) == Some(self_user_id))
                }));

    Some(ChatMessage {
        id,
        channel_id,
        author_id,
        author_name,
        content,
        timestamp,
        timestamp_full,
        edited,
        pinned,
        is_system,
        reply_to,
        reactions,
        attachments,
        embeds,
        sticker_names,
        forwarded_snippet,
        mentions_me,
    })
}

/// Parses partial `MESSAGE_UPDATE` payload into [`MessagePatch`], preserving omitted fields.
fn parse_message_patch(d: &Value) -> Option<MessagePatch> {
    let id = d.get("id")?.as_str()?.to_string();
    let channel_id = d.get("channel_id")?.as_str()?.to_string();
    let content = d.get("content").and_then(Value::as_str).map(ToString::to_string);
    let edited_timestamp = d.get("edited_timestamp").map(|v| v.as_str().map(ToString::to_string));
    let pinned = d.get("pinned").and_then(Value::as_bool);
    let attachments = d.get("attachments").map(|v| parse_attachments_array(Some(v)));
    let embeds = d.get("embeds").map(|v| parse_embeds_array(Some(v)));

    Some(MessagePatch {
        id,
        channel_id,
        content,
        edited_timestamp,
        pinned,
        attachments,
        embeds,
    })
}

/// Parses an optional JSON array of Discord embeds into lightweight [`EmbedSummary`] items.
fn parse_embeds_array(val: Option<&Value>) -> Vec<EmbedSummary> {
    val.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|e| EmbedSummary {
                    title: e
                        .get("title")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .map(ToString::to_string),
                    description: e
                        .get("description")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .map(ToString::to_string),
                    url: e
                        .get("url")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .map(ToString::to_string),
                    author_name: e
                        .get("author")
                        .and_then(|a| a.get("name"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .map(ToString::to_string),
                    footer_text: e
                        .get("footer")
                        .and_then(|f| f.get("text"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .map(ToString::to_string),
                    color: e.get("color").and_then(Value::as_u64).map(|c| c as u32),
                })
                .filter(|em| {
                    em.title.is_some()
                        || em.description.is_some()
                        || em.author_name.is_some()
                        || em.url.is_some()
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Parses an optional JSON array of Discord attachments into [`AttachmentInfo`].
fn parse_attachments_array(val: Option<&Value>) -> Vec<AttachmentInfo> {
    val.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|a| {
                    let url = a.get("url")?.as_str()?.to_string();
                    let raw_name = a.get("filename").and_then(Value::as_str).unwrap_or("file");
                    let size = a.get("size").and_then(Value::as_u64).unwrap_or(0);
                    Some(AttachmentInfo {
                        filename: sanitize_filename(raw_name),
                        url,
                        size,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Parses a Discord Gateway emoji object (`{ id, name }`) into [`EmojiKey`].
fn parse_emoji_key(val: &Value) -> Option<EmojiKey> {
    let name = val.get("name")?.as_str()?.to_string();
    let id = val.get("id").and_then(Value::as_str).map(ToString::to_string);
    Some(EmojiKey { id, name })
}
