use std::collections::HashMap;
use std::net::SocketAddr;
use std::num::NonZeroU16;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use davey::{DaveSession, MediaType, ProposalsOperationType};
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::net::UdpSocket;
use tokio::sync::watch;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;

use crate::audio::AudioEngine;
use crate::models::NetEvent;

const TRANSPORT_MODE: &str = "aead_xchacha20_poly1305_rtpsize";

/// Parameters required to establish a Discord Voice Gateway v8 + UDP/DAVE call session.
#[derive(Debug, Clone)]
pub struct VoiceConnectParams {
    /// Guild ID for server voice channels, or Channel ID for DM calls.
    pub server_id: String,
    pub channel_id: String,
    pub channel_name: String,
    pub user_id: String,
    pub session_id: String,
    pub token: String,
    pub endpoint: String,
}

/// Runs a complete Discord Voice Gateway v8 + DAVE E2EE + UDP/RTP audio session.
///
/// Lifecycle:
/// 1. Connects to `wss://<endpoint>/?v=8`.
/// 2. Receives `Op 8 Hello`, sends `Op 0 Identify` with `max_dave_protocol_version: 1`.
/// 3. Receives `Op 2 Ready`, performs 74-byte UDP IP Discovery, sends `Op 1 Select Protocol`.
/// 4. Receives `Op 4 Session Description` (`secret_key` + `dave_protocol_version`).
/// 5. Negotiates DAVE E2EE (`Op 21..30`) via `davey::DaveSession`.
/// 6. Streams 20 ms Opus audio bidirectionally over UDP using `aead_xchacha20_poly1305_rtpsize`.
pub async fn run_voice_session<F>(
    params: VoiceConnectParams,
    muted: Arc<AtomicBool>,
    deafened: Arc<AtomicBool>,
    mut audio_devices_rx: watch::Receiver<(Option<String>, Option<String>)>,
    mut shutdown_rx: watch::Receiver<bool>,
    emit: F,
) where
    F: Fn(NetEvent) + Send + Sync + 'static,
{
    let ch_name = params.channel_name.clone();
    emit(NetEvent::VoiceStatus {
        channel_name: ch_name.clone(),
        status: "Đang kết nối Voice Gateway v8...".to_string(),
        dave_active: false,
    });

    let ws_url = normalize_voice_endpoint(&params.endpoint);
    let ws_stream = match tokio::time::timeout(Duration::from_secs(15), connect_async(&ws_url)).await
    {
        Ok(Ok((stream, _))) => stream,
        Ok(Err(e)) => {
            emit(NetEvent::VoiceDisconnected(Some(format!(
                "Không kết nối được Voice Gateway: {e}"
            ))));
            return;
        }
        Err(_) => {
            emit(NetEvent::VoiceDisconnected(Some(
                "Hết thời gian chờ kết nối Voice Gateway.".to_string(),
            )));
            return;
        }
    };

    let (mut write, mut read) = ws_stream.split();

    // Send Op 0 Identify with DAVE v1 enabled so Discord does not reject with close code 4017.
    let identify = serde_json::json!({
        "op": 0,
        "d": {
            "server_id": params.server_id,
            "user_id": params.user_id,
            "session_id": params.session_id,
            "token": params.token,
            "max_dave_protocol_version": davey::DAVE_PROTOCOL_VERSION
        }
    });
    if let Err(e) = write.send(WsMessage::Text(identify.to_string().into())).await {
        emit(NetEvent::VoiceDisconnected(Some(format!(
            "Lỗi gửi Voice Identify: {e}"
        ))));
        return;
    }

    let mut heartbeat_tick = tokio::time::interval(Duration::from_secs(15));
    heartbeat_tick.tick().await;
    let mut last_seq_ack: i64 = -1;

    let self_uid: u64 = params.user_id.parse().unwrap_or(0);
    let channel_u64: u64 = params.channel_id.parse().unwrap_or(0);

    let dave: Arc<Mutex<Option<DaveSession>>> = Arc::new(Mutex::new(None));
    let ssrc_to_user: Arc<Mutex<HashMap<u32, u64>>> = Arc::new(Mutex::new(HashMap::new()));

    let mut my_ssrc: u32 = 0;
    let mut udp_socket: Option<Arc<UdpSocket>> = None;
    let mut remote_udp_addr: Option<SocketAddr> = None;
    let mut media_shutdown_tx: Option<watch::Sender<bool>> = None;
    let mut active_audio: Option<Arc<AudioEngine>> = None;
    let mut local_speak_tick = tokio::time::interval(Duration::from_millis(120));
    local_speak_tick.tick().await;
    let mut last_local_speaking = false;

    loop {
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    if let Some(tx) = media_shutdown_tx.take() {
                        let _ = tx.send(true);
                    }
                    let _ = write.send(WsMessage::Close(None)).await;
                    emit(NetEvent::VoiceDisconnected(None));
                    return;
                }
            }
            Ok(()) = audio_devices_rx.changed() => {
                let (in_dev, out_dev) = audio_devices_rx.borrow().clone();
                if let Some(ref engine) = active_audio {
                    let eng = Arc::clone(engine);
                    let res = tokio::task::spawn_blocking(move || {
                        eng.switch_devices(in_dev.as_deref(), out_dev.as_deref())
                    })
                    .await;
                    if let Ok(Err(e)) = res {
                        emit(NetEvent::Error(format!("Lỗi chuyển thiết bị âm thanh: {e}")));
                    }
                }
            }
            _ = local_speak_tick.tick(), if active_audio.is_some() => {
                if let Some(ref engine) = active_audio {
                    let now_speaking = engine.is_local_speaking();
                    if now_speaking != last_local_speaking {
                        last_local_speaking = now_speaking;
                        emit(NetEvent::VoiceSpeaking {
                            user_id: params.user_id.clone(),
                            speaking: now_speaking,
                        });
                    }
                }
            }
            _ = heartbeat_tick.tick() => {
                let nonce = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(1);
                let hb = serde_json::json!({
                    "op": 3,
                    "d": { "t": nonce, "seq_ack": last_seq_ack }
                });
                if write.send(WsMessage::Text(hb.to_string().into())).await.is_err() {
                    if let Some(tx) = media_shutdown_tx.take() {
                        let _ = tx.send(true);
                    }
                    emit(NetEvent::VoiceDisconnected(Some("Mất kết nối Voice Heartbeat.".to_string())));
                    return;
                }
            }
            incoming = read.next() => {
                match incoming {
                    Some(Ok(WsMessage::Text(txt))) => {
                        let Ok(payload) = serde_json::from_str::<Value>(&txt) else {
                            continue;
                        };
                        if let Some(seq) = payload.get("seq").and_then(Value::as_i64) {
                            last_seq_ack = seq;
                        }
                        let op = payload.get("op").and_then(Value::as_u64).unwrap_or(999);
                        let d = payload.get("d").unwrap_or(&Value::Null);

                        match op {
                            // Op 8: Hello
                            8 => {
                                if let Some(ms) = d.get("heartbeat_interval").and_then(Value::as_f64) {
                                    let clamped = (ms as u64).clamp(5_000, 60_000);
                                    heartbeat_tick = tokio::time::interval(Duration::from_millis(clamped));
                                    heartbeat_tick.tick().await;
                                }
                            }
                            // Op 2: Ready -> perform UDP IP Discovery & send Op 1 Select Protocol
                            2 => {
                                my_ssrc = d.get("ssrc").and_then(Value::as_u64).unwrap_or(0) as u32;
                                let ip = d.get("ip").and_then(Value::as_str).unwrap_or("");
                                let port = d.get("port").and_then(Value::as_u64).unwrap_or(0) as u16;
                                let addr_str = format!("{ip}:{port}");

                                let Ok(target_addr) = addr_str.parse::<SocketAddr>() else {
                                    emit(NetEvent::VoiceDisconnected(Some(format!(
                                        "Địa chỉ UDP Voice không hợp lệ: {addr_str}"
                                    ))));
                                    return;
                                };

                                emit(NetEvent::VoiceStatus {
                                    channel_name: ch_name.clone(),
                                    status: "Đang dò địa chỉ UDP (IP Discovery)...".to_string(),
                                    dave_active: false,
                                });

                                match bind_and_discover_udp(target_addr, my_ssrc).await {
                                    Ok((sock, ext_ip, ext_port)) => {
                                        udp_socket = Some(Arc::new(sock));
                                        remote_udp_addr = Some(target_addr);

                                        let select_proto = serde_json::json!({
                                            "op": 1,
                                            "d": {
                                                "protocol": "udp",
                                                "data": {
                                                    "address": ext_ip,
                                                    "port": ext_port,
                                                    "mode": TRANSPORT_MODE
                                                }
                                            }
                                        });
                                        if let Err(e) = write.send(WsMessage::Text(select_proto.to_string().into())).await {
                                            emit(NetEvent::VoiceDisconnected(Some(format!("Lỗi gửi Select Protocol: {e}"))));
                                            return;
                                        }
                                    }
                                    Err(e) => {
                                        emit(NetEvent::VoiceDisconnected(Some(e)));
                                        return;
                                    }
                                }
                            }
                            // Op 4: Session Description -> secret_key + start audio/UDP loops
                            4 => {
                                let key_arr = d.get("secret_key").and_then(Value::as_array);
                                let Some(secret_key) = key_arr.and_then(|arr| {
                                    if arr.len() != 32 {
                                        return None;
                                    }
                                    let mut k = [0u8; 32];
                                    for (i, v) in arr.iter().enumerate() {
                                        k[i] = v.as_u64()? as u8;
                                    }
                                    Some(k)
                                }) else {
                                    emit(NetEvent::VoiceDisconnected(Some("Thiếu secret_key 32 byte từ Voice Server.".to_string())));
                                    return;
                                };

                                let dave_ver = d.get("dave_protocol_version").and_then(Value::as_u64).unwrap_or(0) as u16;
                                let dave_on = dave_ver > 0;
                                if let Some(ver_nz) = NonZeroU16::new(dave_ver)
                                    && let Ok(sess) = DaveSession::new(ver_nz, self_uid, channel_u64, None)
                                    && let Ok(mut guard) = dave.lock()
                                {
                                    *guard = Some(sess);
                                }

                                // Announce speaking capability so SFU forwards our RTP packets.
                                let speaking = serde_json::json!({
                                    "op": 5,
                                    "d": { "speaking": 1, "delay": 0, "ssrc": my_ssrc }
                                });
                                let _ = write.send(WsMessage::Text(speaking.to_string().into())).await;

                                if let (Some(sock), Some(remote)) = (udp_socket.clone(), remote_udp_addr) {
                                    if let Some(prev) = media_shutdown_tx.take() {
                                        let _ = prev.send(true);
                                    }
                                    let (m_tx, m_rx) = watch::channel(false);
                                    media_shutdown_tx = Some(m_tx);

                                    let (in_dev, out_dev) = audio_devices_rx.borrow().clone();
                                    match AudioEngine::start_with_devices(
                                        Arc::clone(&muted),
                                        Arc::clone(&deafened),
                                        in_dev.as_deref(),
                                        out_dev.as_deref(),
                                    ) {
                                        Ok((engine, mic_rx)) => {
                                            let eng_arc = Arc::new(engine);
                                            active_audio = Some(Arc::clone(&eng_arc));
                                            spawn_media_loops(
                                                sock,
                                                remote,
                                                my_ssrc,
                                                secret_key,
                                                eng_arc,
                                                mic_rx,
                                                Arc::clone(&dave),
                                                Arc::clone(&ssrc_to_user),
                                                m_rx,
                                            );
                                            emit(NetEvent::VoiceStatus {
                                                channel_name: ch_name.clone(),
                                                status: "Đã kết nối thoại".to_string(),
                                                dave_active: dave_on,
                                            });
                                        }
                                        Err(e) => {
                                            emit(NetEvent::VoiceDisconnected(Some(e)));
                                            return;
                                        }
                                    }
                                }
                            }
                            // Op 5: Speaking -> map other participants' SSRC to user_id and notify UI speaking ring
                            5 => {
                                if let (Some(uid_str), Some(ssrc)) = (
                                    d.get("user_id").and_then(Value::as_str),
                                    d.get("ssrc").and_then(Value::as_u64),
                                ) {
                                    if let Ok(uid) = uid_str.parse::<u64>()
                                        && let Ok(mut map) = ssrc_to_user.lock()
                                    {
                                        map.insert(ssrc as u32, uid);
                                    }
                                    let is_speaking =
                                        d.get("speaking").and_then(Value::as_u64).unwrap_or(0) != 0;
                                    emit(NetEvent::VoiceSpeaking {
                                        user_id: uid_str.to_string(),
                                        speaking: is_speaking,
                                    });
                                }
                            }
                            // Op 21: DAVE Prepare Transition
                            21 => {
                                let tid = d.get("transition_id").and_then(Value::as_u64).unwrap_or(0) as u16;
                                let ver = d.get("protocol_version").and_then(Value::as_u64).unwrap_or(0) as u16;
                                if let Ok(mut guard) = dave.lock()
                                    && let Some(ref mut sess) = *guard
                                {
                                    let _ = sess.prepare_transition(tid, ver);
                                }
                                if tid != 0 {
                                    let ready_msg = serde_json::json!({
                                        "op": 23,
                                        "d": { "transition_id": tid }
                                    });
                                    let _ = write.send(WsMessage::Text(ready_msg.to_string().into())).await;
                                }
                            }
                            // Op 22: DAVE Execute Transition
                            22 => {
                                let tid = d.get("transition_id").and_then(Value::as_u64).unwrap_or(0) as u16;
                                let active = if let Ok(mut guard) = dave.lock()
                                    && let Some(ref mut sess) = *guard
                                {
                                    let _ = sess.execute_transition(tid);
                                    sess.is_ready()
                                } else {
                                    false
                                };
                                emit(NetEvent::VoiceStatus {
                                    channel_name: ch_name.clone(),
                                    status: "Đã kết nối thoại".to_string(),
                                    dave_active: active,
                                });
                            }
                            // Op 24: DAVE Prepare Epoch
                            24 => {
                                let epoch = d.get("epoch").and_then(Value::as_u64).unwrap_or(0);
                                let ver = d.get("protocol_version").and_then(Value::as_u64).unwrap_or(1) as u16;
                                let kp_opt = if epoch == 1
                                    && let Some(ver_nz) = NonZeroU16::new(ver)
                                    && let Ok(mut guard) = dave.lock()
                                {
                                    if let Some(ref mut sess) = *guard {
                                        let _ = sess.reinit(ver_nz, self_uid, channel_u64, None);
                                    } else if let Ok(sess) = DaveSession::new(ver_nz, self_uid, channel_u64, None) {
                                        *guard = Some(sess);
                                    }
                                    guard
                                        .as_mut()
                                        .and_then(|sess| sess.create_key_package().ok())
                                } else {
                                    None
                                };
                                if let Some(kp) = kp_opt {
                                    let mut frame = Vec::with_capacity(1 + kp.len());
                                    frame.push(26u8);
                                    frame.extend_from_slice(&kp);
                                    let _ = write.send(WsMessage::Binary(frame.into())).await;
                                }
                            }
                            _ => {}
                        }
                    }
                    // Binary WebSocket frames: DAVE MLS opcodes (25, 27, 29, 30)
                    Some(Ok(WsMessage::Binary(bin))) => {
                        if bin.len() < 3 {
                            continue;
                        }
                        let seq = u16::from_be_bytes([bin[0], bin[1]]) as i64;
                        last_seq_ack = seq;
                        let op = bin[2];
                        let body = &bin[3..];

                        match op {
                            // Op 25: External Sender -> set external sender & send Op 26 Key Package
                            25 => {
                                let kp_opt = if let Ok(mut guard) = dave.lock() {
                                    if guard.is_none()
                                        && let Some(ver) = NonZeroU16::new(davey::DAVE_PROTOCOL_VERSION)
                                        && let Ok(sess) = DaveSession::new(ver, self_uid, channel_u64, None)
                                    {
                                        *guard = Some(sess);
                                    }
                                    if let Some(ref mut sess) = *guard {
                                        let _ = sess.set_external_sender(body);
                                        sess.create_key_package().ok()
                                    } else {
                                        None
                                    }
                                } else {
                                    None
                                };
                                if let Some(kp) = kp_opt {
                                    let mut frame = Vec::with_capacity(1 + kp.len());
                                    frame.push(26u8);
                                    frame.extend_from_slice(&kp);
                                    let _ = write.send(WsMessage::Binary(frame.into())).await;
                                }
                            }
                            // Op 27: MLS Proposals -> reply Op 28 Commit/Welcome if generated
                            27 => {
                                if body.is_empty() {
                                    continue;
                                }
                                let op_type = if body[0] == 1 {
                                    ProposalsOperationType::REVOKE
                                } else {
                                    ProposalsOperationType::APPEND
                                };
                                let commit_opt = if let Ok(mut guard) = dave.lock()
                                    && let Some(ref mut sess) = *guard
                                {
                                    sess.process_proposals(op_type, &body[1..], None).ok().flatten()
                                } else {
                                    None
                                };
                                if let Some(cw) = commit_opt {
                                    let mut frame = Vec::with_capacity(
                                        1 + cw.commit.len() + cw.welcome.as_ref().map_or(0, Vec::len),
                                    );
                                    frame.push(28u8);
                                    frame.extend_from_slice(&cw.commit);
                                    if let Some(welcome) = cw.welcome {
                                        frame.extend_from_slice(&welcome);
                                    }
                                    let _ = write.send(WsMessage::Binary(frame.into())).await;
                                }
                            }
                            // Op 29: Announce Commit Transition -> process commit + send Op 23 Ready
                            29 => {
                                if body.len() < 2 {
                                    continue;
                                }
                                let tid = u16::from_be_bytes([body[0], body[1]]);
                                let commit = &body[2..];
                                let ok = if let Ok(mut guard) = dave.lock()
                                    && let Some(ref mut sess) = *guard
                                {
                                    if sess.process_commit(commit).is_ok() {
                                        let _ = sess.prepare_transition(tid, davey::DAVE_PROTOCOL_VERSION);
                                        true
                                    } else {
                                        false
                                    }
                                } else {
                                    false
                                };
                                if ok && tid != 0 {
                                    let ready_msg = serde_json::json!({
                                        "op": 23,
                                        "d": { "transition_id": tid }
                                    });
                                    let _ = write.send(WsMessage::Text(ready_msg.to_string().into())).await;
                                }
                            }
                            // Op 30: Welcome -> join MLS group + send Op 23 Ready
                            30 => {
                                if body.len() < 2 {
                                    continue;
                                }
                                let tid = u16::from_be_bytes([body[0], body[1]]);
                                let welcome = &body[2..];
                                let ok = if let Ok(mut guard) = dave.lock()
                                    && let Some(ref mut sess) = *guard
                                {
                                    if sess.process_welcome(welcome, None).is_ok() {
                                        let _ = sess.prepare_transition(tid, davey::DAVE_PROTOCOL_VERSION);
                                        true
                                    } else {
                                        false
                                    }
                                } else {
                                    false
                                };
                                if ok && tid != 0 {
                                    let ready_msg = serde_json::json!({
                                        "op": 23,
                                        "d": { "transition_id": tid }
                                    });
                                    let _ = write.send(WsMessage::Text(ready_msg.to_string().into())).await;
                                }
                            }
                            _ => {}
                        }
                    }
                    Some(Ok(WsMessage::Close(frame))) => {
                        if let Some(tx) = media_shutdown_tx.take() {
                            let _ = tx.send(true);
                        }
                        let msg = match frame {
                            Some(f) => {
                                let code: u16 = f.code.into();
                                if code == 4017 {
                                    "Voice bị từ chối (mã 4017: yêu cầu DAVE E2EE).".to_string()
                                } else {
                                    format!("Voice Gateway đóng (mã {code}: {}).", f.reason)
                                }
                            }
                            None => "Voice Gateway đã đóng kết nối.".to_string(),
                        };
                        emit(NetEvent::VoiceDisconnected(Some(msg)));
                        return;
                    }
                    Some(Ok(WsMessage::Ping(data))) => {
                        let _ = write.send(WsMessage::Pong(data)).await;
                    }
                    Some(Ok(_)) => {}
                    Some(Err(e)) => {
                        if let Some(tx) = media_shutdown_tx.take() {
                            let _ = tx.send(true);
                        }
                        emit(NetEvent::VoiceDisconnected(Some(format!("Lỗi Voice WebSocket: {e}"))));
                        return;
                    }
                    None => {
                        if let Some(tx) = media_shutdown_tx.take() {
                            let _ = tx.send(true);
                        }
                        emit(NetEvent::VoiceDisconnected(Some("Mất kết nối Voice Gateway.".to_string())));
                        return;
                    }
                }
            }
        }
    }
}

/// Normalizes Discord's `endpoint` string into `wss://<host>/?v=8`.
fn normalize_voice_endpoint(endpoint: &str) -> String {
    let trimmed = endpoint
        .trim()
        .trim_start_matches("wss://")
        .trim_start_matches("https://")
        .trim_end_matches('/');
    format!("wss://{trimmed}/?v=8")
}

/// Binds a local UDP socket and executes Discord's 74-byte IP Discovery handshake.
async fn bind_and_discover_udp(
    remote: SocketAddr,
    ssrc: u32,
) -> Result<(UdpSocket, String, u16), String> {
    let sock = UdpSocket::bind("0.0.0.0:0")
        .await
        .map_err(|e| format!("Không mở được UDP socket: {e}"))?;

    let mut req = [0u8; 74];
    req[0..2].copy_from_slice(&1u16.to_be_bytes()); // Type 1 = Request
    req[2..4].copy_from_slice(&70u16.to_be_bytes()); // Length = 70
    req[4..8].copy_from_slice(&ssrc.to_be_bytes());

    sock.send_to(&req, remote)
        .await
        .map_err(|e| format!("Lỗi gửi UDP IP Discovery: {e}"))?;

    let mut resp = [0u8; 74];
    let (n, _) = tokio::time::timeout(Duration::from_secs(5), sock.recv_from(&mut resp))
        .await
        .map_err(|_| "Timeout UDP IP Discovery (kiểm tra tường lửa UDP).".to_string())?
        .map_err(|e| format!("Lỗi nhận UDP IP Discovery: {e}"))?;

    if n < 74 {
        return Err("Gói phản hồi UDP IP Discovery không hợp lệ.".to_string());
    }

    let ip_end = resp[8..72].iter().position(|&b| b == 0).unwrap_or(64);
    let ext_ip = String::from_utf8_lossy(&resp[8..8 + ip_end]).to_string();
    let ext_port = u16::from_be_bytes([resp[72], resp[73]]);

    Ok((sock, ext_ip, ext_port))
}

/// Spawns the bidirectional UDP RTP send/receive tasks using `aead_xchacha20_poly1305_rtpsize`.
#[allow(clippy::too_many_arguments)]
fn spawn_media_loops(
    sock: Arc<UdpSocket>,
    remote: SocketAddr,
    my_ssrc: u32,
    secret_key: [u8; 32],
    audio: Arc<AudioEngine>,
    mut mic_rx: tokio::sync::mpsc::Receiver<Vec<u8>>,
    dave: Arc<Mutex<Option<DaveSession>>>,
    ssrc_to_user: Arc<Mutex<HashMap<u32, u64>>>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    // 1. Outbound mic Opus -> DAVE E2EE -> XChaCha20Poly1305 RTP -> UDP
    let sock_tx = Arc::clone(&sock);
    let dave_tx = Arc::clone(&dave);
    let mut stop_tx = shutdown_rx.clone();
    tokio::spawn(async move {
        let cipher = XChaCha20Poly1305::new(&secret_key.into());
        let mut seq: u16 = 0;
        let mut timestamp: u32 = 0;
        let mut nonce_counter: u32 = 1;

        loop {
            tokio::select! {
                _ = stop_tx.changed() => {
                    if *stop_tx.borrow() {
                        return;
                    }
                }
                maybe_opus = mic_rx.recv() => {
                    let Some(opus_pkt) = maybe_opus else {
                        return;
                    };

                    // Apply DAVE E2EE frame encryption when MLS group is established.
                    let payload_bytes: Vec<u8> = if let Ok(mut guard) = dave_tx.lock()
                        && let Some(ref mut sess) = *guard
                        && sess.can_encrypt()
                    {
                        match sess.encrypt_opus(&opus_pkt) {
                            Ok(enc) => enc.into_owned(),
                            Err(_) => opus_pkt,
                        }
                    } else {
                        opus_pkt
                    };

                    // Build 12-byte RTP header (Version=2, PayloadType=120 Opus).
                    let mut rtp_hdr = [0u8; 12];
                    rtp_hdr[0] = 0x80;
                    rtp_hdr[1] = 0x78;
                    rtp_hdr[2..4].copy_from_slice(&seq.to_be_bytes());
                    rtp_hdr[4..8].copy_from_slice(&timestamp.to_be_bytes());
                    rtp_hdr[8..12].copy_from_slice(&my_ssrc.to_be_bytes());

                    let mut nonce_bytes = [0u8; 24];
                    let suffix = nonce_counter.to_be_bytes();
                    nonce_bytes[0..4].copy_from_slice(&suffix);
                    let nonce = XNonce::from(nonce_bytes);

                    if let Ok(ciphertext) = cipher.encrypt(
                        &nonce,
                        Payload {
                            msg: &payload_bytes,
                            aad: &rtp_hdr,
                        },
                    ) {
                        let mut packet = Vec::with_capacity(12 + ciphertext.len() + 4);
                        packet.extend_from_slice(&rtp_hdr);
                        packet.extend_from_slice(&ciphertext);
                        packet.extend_from_slice(&suffix);
                        let _ = sock_tx.send_to(&packet, remote).await;
                    }

                    seq = seq.wrapping_add(1);
                    timestamp = timestamp.wrapping_add(960);
                    nonce_counter = nonce_counter.wrapping_add(1);
                }
            }
        }
    });

    // 2. Inbound UDP -> XChaCha20Poly1305 RTP decrypt -> DAVE decrypt -> Opus speaker playback
    tokio::spawn(async move {
        let cipher = XChaCha20Poly1305::new(&secret_key.into());
        let mut buf = [0u8; 2048];

        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        return;
                    }
                }
                recv = sock.recv_from(&mut buf) => {
                    let Ok((n, _)) = recv else {
                        continue;
                    };
                    if n < 12 + 16 + 4 {
                        continue;
                    }
                    let pkt = &buf[..n];
                    // Ignore RTCP packets (payload types 200..=204).
                    let pt = pkt[1] & 0x7F;
                    if (200..=204).contains(&pt) {
                        continue;
                    }

                    let csrc_count = (pkt[0] & 0x0F) as usize;
                    let has_ext = (pkt[0] & 0x10) != 0;
                    let ssrc = u32::from_be_bytes([pkt[8], pkt[9], pkt[10], pkt[11]]);

                    // In aead_xchacha20_poly1305_rtpsize, AAD covers fixed header + CSRC + 4-byte ext header.
                    let aad_len = 12 + csrc_count * 4 + if has_ext { 4 } else { 0 };
                    if n <= aad_len + 4 {
                        continue;
                    }

                    let aad = &pkt[..aad_len];
                    let ciphertext = &pkt[aad_len..n - 4];
                    let mut nonce_bytes = [0u8; 24];
                    nonce_bytes[0..4].copy_from_slice(&pkt[n - 4..n]);
                    let nonce = XNonce::from(nonce_bytes);

                    let Ok(mut plain) = cipher.decrypt(&nonce, Payload { msg: ciphertext, aad }) else {
                        continue;
                    };

                    // Strip encrypted RTP extension body (4 * ext_words bytes) if X bit is set.
                    if has_ext {
                        let ext_words = u16::from_be_bytes([pkt[aad_len - 2], pkt[aad_len - 1]]) as usize;
                        let ext_bytes = ext_words * 4;
                        if plain.len() <= ext_bytes {
                            continue;
                        }
                        plain.drain(..ext_bytes);
                    }

                    // Decrypt DAVE E2EE media frame when active for this participant.
                    let opus_bytes = if let Ok(mut guard) = dave.lock()
                        && let Some(ref mut sess) = *guard
                        && sess.is_ready()
                    {
                        let maybe_uid = ssrc_to_user.lock().ok().and_then(|m| m.get(&ssrc).copied());
                        if let Some(uid) = maybe_uid {
                            sess.decrypt(uid, MediaType::AUDIO, &plain).unwrap_or(plain)
                        } else {
                            plain
                        }
                    } else {
                        plain
                    };

                    audio.push_incoming_opus(ssrc, &opus_bytes);
                }
            }
        }
    });
}
