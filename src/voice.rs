use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::num::NonZeroU16;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use davey::{DaveSession, MediaType, OPUS_SILENCE_PACKET, ProposalsOperationType, SessionStatus};
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::net::UdpSocket;
use tokio::sync::watch;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;

use crate::audio::{AudioControls, AudioEngine};
use crate::models::NetEvent;

const TRANSPORT_MODE: &str = "aead_xchacha20_poly1305_rtpsize";
const DAVE_MARKER_BYTES: [u8; 2] = [0xFA, 0xFA];

/// Tracks authoritative DAVE E2EE protocol state independently of `DaveSession::is_ready()`,
/// because `davey 0.2.0`'s `reset()` preserves key state across downgrades (`protocol_version = 0`).
struct DaveController {
    session: Option<DaveSession>,
    protocol_version: u16,
    external_sender_set: bool,
    pending_epoch_1: bool,
    key_package_sent: bool,
    pending_transitions: HashMap<u16, u16>,
    self_uid: u64,
    channel_u64: u64,
}

impl DaveController {
    fn new(self_uid: u64, channel_u64: u64) -> Self {
        Self {
            session: None,
            protocol_version: 0,
            external_sender_set: false,
            pending_epoch_1: false,
            key_package_sent: false,
            pending_transitions: HashMap::new(),
            self_uid,
            channel_u64,
        }
    }

    /// Returns `true` only when DAVE E2EE is actively encrypting outbound media.
    fn is_dave_active(&self) -> bool {
        self.protocol_version > 0
            && self
                .session
                .as_ref()
                .is_some_and(DaveSession::can_encrypt)
    }

    /// Initializes or re-initializes the local `DaveSession` with 10s receive passthrough enabled.
    fn ensure_or_reinit_session(&mut self, ver: NonZeroU16, reinit_if_present: bool) -> bool {
        if let Some(ref mut sess) = self.session {
            if reinit_if_present && sess.reinit(ver, self.self_uid, self.channel_u64, None).is_err()
            {
                return false;
            }
            sess.set_passthrough_mode(true, Some(10));
            true
        } else if let Ok(mut sess) = DaveSession::new(ver, self.self_uid, self.channel_u64, None) {
            sess.set_passthrough_mode(true, Some(10));
            self.session = Some(sess);
            true
        } else {
            false
        }
    }

    /// Emits a single-use MLS Key Package (`Op 26`) once both External Sender and group intent are ready.
    fn maybe_create_key_package(&mut self) -> Option<Vec<u8>> {
        if !self.external_sender_set
            || self.key_package_sent
            || (!self.pending_epoch_1 && self.protocol_version == 0)
        {
            return None;
        }
        let sess = self.session.as_mut()?;
        if sess.status() != SessionStatus::PENDING {
            return None;
        }
        let kp = sess.create_key_package().ok()?;
        self.key_package_sent = true;
        Some(kp)
    }
}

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
    controls: Arc<AudioControls>,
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

    let dave: Arc<Mutex<DaveController>> =
        Arc::new(Mutex::new(DaveController::new(self_uid, channel_u64)));
    let ssrc_to_user: Arc<Mutex<HashMap<u32, u64>>> = Arc::new(Mutex::new(HashMap::new()));
    let mut connected_users: HashSet<u64> = HashSet::new();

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
                        if my_ssrc != 0 {
                            let speaking_msg = serde_json::json!({
                                "op": 5,
                                "d": {
                                    "speaking": if now_speaking { 1 } else { 0 },
                                    "delay": 0,
                                    "ssrc": my_ssrc
                                }
                            });
                            let _ = write.send(WsMessage::Text(speaking_msg.to_string().into())).await;
                        }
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
                                let dave_on = if let Ok(mut ctrl) = dave.lock() {
                                    ctrl.protocol_version = dave_ver;
                                    ctrl.external_sender_set = false;
                                    ctrl.pending_epoch_1 = false;
                                    ctrl.key_package_sent = false;
                                    ctrl.pending_transitions.clear();
                                    if let Some(ver_nz) = NonZeroU16::new(dave_ver) {
                                        ctrl.session = None;
                                        ctrl.ensure_or_reinit_session(ver_nz, false);
                                    } else {
                                        ctrl.session = None;
                                    }
                                    ctrl.is_dave_active()
                                } else {
                                    false
                                };

                                // Announce initial speaking capability so SFU forwards our RTP stream.
                                let speaking = serde_json::json!({
                                    "op": 5,
                                    "d": {
                                        "speaking": if muted.load(Ordering::Relaxed) { 0 } else { 1 },
                                        "delay": 0,
                                        "ssrc": my_ssrc
                                    }
                                });
                                let _ = write.send(WsMessage::Text(speaking.to_string().into())).await;

                                if let (Some(sock), Some(remote)) = (udp_socket.clone(), remote_udp_addr) {
                                    if let Some(prev) = media_shutdown_tx.take() {
                                        let _ = prev.send(true);
                                    }
                                    let (m_tx, m_rx) = watch::channel(false);
                                    media_shutdown_tx = Some(m_tx);

                                    let (in_dev, out_dev) = audio_devices_rx.borrow().clone();
                                    match AudioEngine::start_with_devices_and_controls(
                                        Arc::clone(&muted),
                                        Arc::clone(&deafened),
                                        in_dev.as_deref(),
                                        out_dev.as_deref(),
                                        Arc::clone(&controls),
                                    ) {
                                        Ok((engine, mic_rx)) => {
                                            if let Some(warn_msg) = engine.take_startup_warning() {
                                                emit(NetEvent::Error(format!(
                                                    "Cảnh báo thiết bị thoại: {warn_msg}"
                                                )));
                                            }
                                            let eng_arc = Arc::new(engine);
                                            active_audio = Some(Arc::clone(&eng_arc));
                                            spawn_media_loops(
                                                sock,
                                                remote,
                                                my_ssrc,
                                                secret_key,
                                                Arc::clone(&muted),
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
                            // Op 9: Resumed -> refresh speaking capability
                            9 => {
                                if my_ssrc != 0 {
                                    let speaking = serde_json::json!({
                                        "op": 5,
                                        "d": {
                                            "speaking": if muted.load(Ordering::Relaxed) { 0 } else { 1 },
                                            "delay": 0,
                                            "ssrc": my_ssrc
                                        }
                                    });
                                    let _ = write.send(WsMessage::Text(speaking.to_string().into())).await;
                                }
                            }
                            // Op 11: Clients Connect -> track connected user_ids
                            11 => {
                                if let Some(arr) = d.get("user_ids").and_then(Value::as_array) {
                                    for v in arr {
                                        if let Some(uid) = v.as_str().and_then(|s| s.parse::<u64>().ok()) {
                                            connected_users.insert(uid);
                                        }
                                    }
                                }
                            }
                            // Op 13: Client Disconnect -> free participant SSRC buffer and clear speaking ring
                            13 => {
                                if let Some(uid_str) = d.get("user_id").and_then(Value::as_str) {
                                    if let Ok(uid) = uid_str.parse::<u64>() {
                                        connected_users.remove(&uid);
                                        let removed_ssrcs: Vec<u32> = if let Ok(mut map) = ssrc_to_user.lock() {
                                            let keys: Vec<u32> = map
                                                .iter()
                                                .filter_map(|(&ssrc, &u)| (u == uid).then_some(ssrc))
                                                .collect();
                                            for ssrc in &keys {
                                                map.remove(ssrc);
                                            }
                                            keys
                                        } else {
                                            Vec::new()
                                        };
                                        if let Some(ref engine) = active_audio {
                                            for ssrc in removed_ssrcs {
                                                engine.remove_ssrc(ssrc);
                                            }
                                        }
                                    }
                                    emit(NetEvent::VoiceSpeaking {
                                        user_id: uid_str.to_string(),
                                        speaking: false,
                                    });
                                }
                            }
                            // Op 21: DAVE Prepare Transition
                            21 => {
                                let tid = d.get("transition_id").and_then(Value::as_u64).unwrap_or(0) as u16;
                                let ver = d.get("protocol_version").and_then(Value::as_u64).unwrap_or(0) as u16;
                                let immediate_active = if let Ok(mut ctrl) = dave.lock() {
                                    ctrl.pending_transitions.insert(tid, ver);
                                    if let Some(ref mut sess) = ctrl.session {
                                        if ver == 0 {
                                            // Allow unencrypted frames during downgrade transition.
                                            sess.set_passthrough_mode(true, Some(10));
                                        }
                                        let _ = sess.prepare_transition(tid, ver);
                                    }
                                    if tid == 0 {
                                        ctrl.pending_transitions.remove(&tid);
                                        ctrl.protocol_version = ver;
                                        Some(ctrl.is_dave_active())
                                    } else {
                                        None
                                    }
                                } else {
                                    None
                                };
                                if let Some(dave_on) = immediate_active {
                                    emit(NetEvent::VoiceStatus {
                                        channel_name: ch_name.clone(),
                                        status: "Đã kết nối thoại".to_string(),
                                        dave_active: dave_on,
                                    });
                                } else {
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
                                let active = if let Ok(mut ctrl) = dave.lock() {
                                    let new_ver = ctrl.pending_transitions.remove(&tid);
                                    if let Some(ref mut sess) = ctrl.session {
                                        let _ = sess.execute_transition(tid);
                                        if let Some(ver) = new_ver {
                                            if ver > 0 {
                                                // Disable passthrough after 10s grace window once DAVE is active.
                                                sess.set_passthrough_mode(false, Some(10));
                                            } else {
                                                sess.set_passthrough_mode(true, None);
                                            }
                                        }
                                    }
                                    if let Some(ver) = new_ver {
                                        ctrl.protocol_version = ver;
                                        if ver == 0 {
                                            ctrl.pending_epoch_1 = false;
                                            ctrl.key_package_sent = false;
                                        }
                                    }
                                    ctrl.is_dave_active()
                                } else {
                                    false
                                };
                                emit(NetEvent::VoiceStatus {
                                    channel_name: ch_name.clone(),
                                    status: "Đã kết nối thoại".to_string(),
                                    dave_active: active,
                                });
                            }
                            // Op 24: DAVE Prepare Epoch (only epoch == 1 resets into a new MLS group)
                            24 => {
                                let epoch = d.get("epoch").and_then(Value::as_u64).unwrap_or(0);
                                let ver = d.get("protocol_version").and_then(Value::as_u64).unwrap_or(1) as u16;
                                let kp_opt = if epoch == 1
                                    && let Some(ver_nz) = NonZeroU16::new(ver)
                                    && let Ok(mut ctrl) = dave.lock()
                                {
                                    if ctrl.ensure_or_reinit_session(ver_nz, true) {
                                        ctrl.pending_epoch_1 = true;
                                        ctrl.key_package_sent = false;
                                        ctrl.maybe_create_key_package()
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
                            // Op 25: External Sender -> configure external sender and emit Op 26 once when ready
                            25 => {
                                let kp_opt = if let Ok(mut ctrl) = dave.lock()
                                    && let Some(ver) = NonZeroU16::new(davey::DAVE_PROTOCOL_VERSION)
                                    && ctrl.ensure_or_reinit_session(ver, false)
                                {
                                    if let Some(ref mut sess) = ctrl.session
                                        && sess.set_external_sender(body).is_ok()
                                    {
                                        ctrl.external_sender_set = true;
                                        ctrl.maybe_create_key_package()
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
                                let commit_opt = if let Ok(mut ctrl) = dave.lock()
                                    && let Some(ref mut sess) = ctrl.session
                                {
                                    match sess.process_proposals(op_type, &body[1..], None) {
                                        Ok(cw) => cw,
                                        Err(e) => {
                                            tracing::warn!(error = ?e, "DAVE process_proposals failed");
                                            None
                                        }
                                    }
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
                            // Op 29: Announce Commit Transition -> process commit + send Op 23 Ready (or Op 31 on error)
                            29 => {
                                if body.len() < 2 {
                                    continue;
                                }
                                let tid = u16::from_be_bytes([body[0], body[1]]);
                                let commit = &body[2..];
                                let (should_ack, invalid_commit, immediate_active) =
                                    if let Ok(mut ctrl) = dave.lock() {
                                        let target_ver = ctrl
                                            .pending_transitions
                                            .get(&tid)
                                            .copied()
                                            .unwrap_or_else(|| ctrl.protocol_version.max(1));
                                        let res = ctrl
                                            .session
                                            .as_mut()
                                            .map(|sess| sess.process_commit(commit));
                                        match res {
                                            Some(Ok(true)) => {
                                                if let Some(ref mut sess) = ctrl.session {
                                                    let _ = sess.prepare_transition(tid, target_ver);
                                                }
                                                ctrl.pending_transitions.insert(tid, target_ver);
                                                if tid == 0 {
                                                    ctrl.pending_transitions.remove(&tid);
                                                    ctrl.protocol_version = target_ver;
                                                    if let Some(ref mut sess) = ctrl.session {
                                                        sess.set_passthrough_mode(false, Some(10));
                                                    }
                                                    (false, false, Some(ctrl.is_dave_active()))
                                                } else {
                                                    (true, false, None)
                                                }
                                            }
                                            Some(Ok(false)) => (false, false, None),
                                            Some(Err(e)) => {
                                                tracing::warn!(tid, error = ?e, "DAVE process_commit failed");
                                                (false, true, None)
                                            }
                                            None => (false, false, None),
                                        }
                                    } else {
                                        (false, false, None)
                                    };
                                if let Some(dave_on) = immediate_active {
                                    emit(NetEvent::VoiceStatus {
                                        channel_name: ch_name.clone(),
                                        status: "Đã kết nối thoại".to_string(),
                                        dave_active: dave_on,
                                    });
                                } else if should_ack {
                                    let ready_msg = serde_json::json!({
                                        "op": 23,
                                        "d": { "transition_id": tid }
                                    });
                                    let _ = write.send(WsMessage::Text(ready_msg.to_string().into())).await;
                                } else if invalid_commit {
                                    let invalid_msg = serde_json::json!({
                                        "op": 31,
                                        "d": { "transition_id": tid }
                                    });
                                    let _ = write.send(WsMessage::Text(invalid_msg.to_string().into())).await;
                                }
                            }
                            // Op 30: Welcome -> join MLS group + send Op 23 Ready (or Op 31 on error)
                            30 => {
                                if body.len() < 2 {
                                    continue;
                                }
                                let tid = u16::from_be_bytes([body[0], body[1]]);
                                let welcome = &body[2..];
                                let (should_ack, invalid_welcome, immediate_active) =
                                    if let Ok(mut ctrl) = dave.lock() {
                                        let target_ver = ctrl
                                            .pending_transitions
                                            .get(&tid)
                                            .copied()
                                            .unwrap_or_else(|| ctrl.protocol_version.max(1));
                                        let res = ctrl
                                            .session
                                            .as_mut()
                                            .map(|sess| sess.process_welcome(welcome, None));
                                        match res {
                                            Some(Ok(())) => {
                                                if let Some(ref mut sess) = ctrl.session {
                                                    let _ = sess.prepare_transition(tid, target_ver);
                                                }
                                                ctrl.pending_transitions.insert(tid, target_ver);
                                                if tid == 0 {
                                                    ctrl.pending_transitions.remove(&tid);
                                                    ctrl.protocol_version = target_ver;
                                                    if let Some(ref mut sess) = ctrl.session {
                                                        sess.set_passthrough_mode(false, Some(10));
                                                    }
                                                    (false, false, Some(ctrl.is_dave_active()))
                                                } else {
                                                    (true, false, None)
                                                }
                                            }
                                            Some(Err(e)) => {
                                                tracing::warn!(tid, error = ?e, "DAVE process_welcome failed");
                                                (false, true, None)
                                            }
                                            None => (false, false, None),
                                        }
                                    } else {
                                        (false, false, None)
                                    };
                                if let Some(dave_on) = immediate_active {
                                    emit(NetEvent::VoiceStatus {
                                        channel_name: ch_name.clone(),
                                        status: "Đã kết nối thoại".to_string(),
                                        dave_active: dave_on,
                                    });
                                } else if should_ack {
                                    let ready_msg = serde_json::json!({
                                        "op": 23,
                                        "d": { "transition_id": tid }
                                    });
                                    let _ = write.send(WsMessage::Text(ready_msg.to_string().into())).await;
                                } else if invalid_welcome {
                                    let invalid_msg = serde_json::json!({
                                        "op": 31,
                                        "d": { "transition_id": tid }
                                    });
                                    let _ = write.send(WsMessage::Text(invalid_msg.to_string().into())).await;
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

/// Outbound RTP sequence, timestamp, and AEAD nonce counters.
struct RtpSendState {
    ssrc: u32,
    seq: u16,
    timestamp: u32,
    nonce_counter: u32,
}

/// Encrypts and transmits one Opus packet over UDP RTP (`aead_xchacha20_poly1305_rtpsize`).
async fn send_rtp_opus(
    sock: &UdpSocket,
    remote: SocketAddr,
    cipher: &XChaCha20Poly1305,
    rtp: &mut RtpSendState,
    payload_bytes: &[u8],
) {
    let mut rtp_hdr = [0u8; 12];
    rtp_hdr[0] = 0x80;
    rtp_hdr[1] = 0x78;
    rtp_hdr[2..4].copy_from_slice(&rtp.seq.to_be_bytes());
    rtp_hdr[4..8].copy_from_slice(&rtp.timestamp.to_be_bytes());
    rtp_hdr[8..12].copy_from_slice(&rtp.ssrc.to_be_bytes());

    let mut nonce_bytes = [0u8; 24];
    let suffix = rtp.nonce_counter.to_be_bytes();
    nonce_bytes[0..4].copy_from_slice(&suffix);
    let nonce = XNonce::from(nonce_bytes);

    if let Ok(ciphertext) = cipher.encrypt(
        &nonce,
        Payload {
            msg: payload_bytes,
            aad: &rtp_hdr,
        },
    ) {
        let mut packet = Vec::with_capacity(12 + ciphertext.len() + 4);
        packet.extend_from_slice(&rtp_hdr);
        packet.extend_from_slice(&ciphertext);
        packet.extend_from_slice(&suffix);
        let _ = sock.send_to(&packet, remote).await;
    }

    rtp.seq = rtp.seq.wrapping_add(1);
    rtp.timestamp = rtp.timestamp.wrapping_add(960);
    rtp.nonce_counter = rtp.nonce_counter.wrapping_add(1);
}

/// Strips encrypted RTP header extension body (`X` bit) and trailing RTP padding (`P` bit).
///
/// Must run after AEAD decryption and before checking DAVE `[0xFA, 0xFA]` frame markers.
fn strip_rtp_extension_and_padding(pkt: &[u8], aad_len: usize, plain: &mut Vec<u8>) -> bool {
    let has_ext = (pkt[0] & 0x10) != 0;
    let has_pad = (pkt[0] & 0x20) != 0;

    if has_ext {
        if aad_len < 4 || aad_len > pkt.len() {
            return false;
        }
        let ext_words = u16::from_be_bytes([pkt[aad_len - 2], pkt[aad_len - 1]]) as usize;
        let ext_bytes = ext_words.saturating_mul(4);
        if plain.len() <= ext_bytes {
            return false;
        }
        plain.drain(..ext_bytes);
    }

    if has_pad {
        let Some(&pad_len) = plain.last() else {
            return false;
        };
        let pad = usize::from(pad_len);
        if pad == 0 || pad > plain.len() {
            return false;
        }
        plain.truncate(plain.len() - pad);
    }

    !plain.is_empty()
}

/// Spawns the bidirectional UDP RTP send/receive tasks using `aead_xchacha20_poly1305_rtpsize`.
#[allow(clippy::too_many_arguments)]
fn spawn_media_loops(
    sock: Arc<UdpSocket>,
    remote: SocketAddr,
    my_ssrc: u32,
    secret_key: [u8; 32],
    muted: Arc<AtomicBool>,
    audio: Arc<AudioEngine>,
    mut mic_rx: tokio::sync::mpsc::Receiver<Vec<u8>>,
    dave: Arc<Mutex<DaveController>>,
    ssrc_to_user: Arc<Mutex<HashMap<u32, u64>>>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    // 1. Outbound mic Opus -> DAVE E2EE -> XChaCha20Poly1305 RTP -> UDP
    let sock_tx = Arc::clone(&sock);
    let dave_tx = Arc::clone(&dave);
    let mut stop_tx = shutdown_rx.clone();
    tokio::spawn(async move {
        let cipher = XChaCha20Poly1305::new(&secret_key.into());
        let mut rtp_state = RtpSendState {
            ssrc: my_ssrc,
            seq: 0,
            timestamp: 0,
            nonce_counter: 1,
        };
        let mut mute_tick = tokio::time::interval(Duration::from_millis(40));
        let mut was_muted = muted.load(Ordering::Relaxed);

        loop {
            tokio::select! {
                _ = stop_tx.changed() => {
                    if *stop_tx.borrow() {
                        return;
                    }
                }
                _ = mute_tick.tick() => {
                    let now_muted = muted.load(Ordering::Relaxed);
                    if now_muted && !was_muted {
                        // Emit 5 Opus silence frames on mute transition so remote decoders transition cleanly.
                        for _ in 0..5 {
                            send_rtp_opus(
                                &sock_tx,
                                remote,
                                &cipher,
                                &mut rtp_state,
                                &OPUS_SILENCE_PACKET,
                            ).await;
                        }
                    }
                    was_muted = now_muted;
                }
                maybe_opus = mic_rx.recv() => {
                    let Some(opus_pkt) = maybe_opus else {
                        return;
                    };
                    if muted.load(Ordering::Relaxed) {
                        was_muted = true;
                        continue;
                    }
                    was_muted = false;

                    // Encrypt with DAVE only when protocol_version > 0 and MLS key ratchet is active.
                    let payload_bytes: Option<Vec<u8>> = if let Ok(mut ctrl) = dave_tx.lock() {
                        if ctrl.protocol_version > 0 {
                            if let Some(ref mut sess) = ctrl.session
                                && sess.can_encrypt()
                            {
                                sess.encrypt_opus(&opus_pkt).ok().map(|c| c.into_owned())
                            } else {
                                // During initial DAVE transition before MLS completes, allow passthrough if protocol_version > 0
                                Some(opus_pkt)
                            }
                        } else {
                            Some(opus_pkt)
                        }
                    } else {
                        None
                    };

                    let Some(bytes) = payload_bytes else {
                        continue;
                    };

                    send_rtp_opus(
                        &sock_tx,
                        remote,
                        &cipher,
                        &mut rtp_state,
                        &bytes,
                    ).await;
                }
            }
        }
    });

    // 2. Inbound UDP -> XChaCha20Poly1305 RTP decrypt -> DAVE decrypt -> Opus speaker playback
    tokio::spawn(async move {
        let cipher = XChaCha20Poly1305::new(&secret_key.into());
        let mut buf = [0u8; 2048];
        let mut flush_deadline: Option<tokio::time::Instant> = None;

        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        return;
                    }
                }
                _ = async {
                    if let Some(deadline) = flush_deadline {
                        tokio::time::sleep_until(deadline).await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                }, if flush_deadline.is_some() => {
                    let still_pending = audio.flush_expired_reorder_packets();
                    flush_deadline = still_pending.then(|| tokio::time::Instant::now() + Duration::from_millis(25));
                }
                recv = sock.recv_from(&mut buf) => {
                    let Ok((n, _)) = recv else {
                        continue;
                    };
                    if n < 12 + 16 + 4 {
                        continue;
                    }
                    let pkt = &buf[..n];
                    // Validate RTP version 2 and ignore RTCP packets (payload types 200..=204).
                    if (pkt[0] >> 6) != 2 {
                        continue;
                    }
                    let pt = pkt[1] & 0x7F;
                    if (200..=204).contains(&pt) {
                        continue;
                    }

                    let csrc_count = (pkt[0] & 0x0F) as usize;
                    let has_ext = (pkt[0] & 0x10) != 0;
                    let rtp_seq = u16::from_be_bytes([pkt[2], pkt[3]]);
                    let ssrc = u32::from_be_bytes([pkt[8], pkt[9], pkt[10], pkt[11]]);
                    // Never play back our own reflected/loopback RTP stream through the local speakers.
                    if ssrc == my_ssrc {
                        continue;
                    }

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

                    if !strip_rtp_extension_and_padding(pkt, aad_len, &mut plain) {
                        continue;
                    }

                    if plain == OPUS_SILENCE_PACKET {
                        audio.push_incoming_opus_seq(ssrc, Some(rtp_seq), &plain);
                        let has_pending = audio.has_pending_reorder();
                        flush_deadline = if has_pending {
                            Some(flush_deadline.unwrap_or_else(|| tokio::time::Instant::now() + Duration::from_millis(25)))
                        } else {
                            None
                        };
                        continue;
                    }

                    // Never pass undecryptable DAVE ciphertext into OpusDecoder (would produce static).
                    let has_dave_marker = plain.ends_with(&DAVE_MARKER_BYTES);
                    let maybe_uid = ssrc_to_user.lock().ok().and_then(|m| m.get(&ssrc).copied());
                    let opus_bytes = if let Ok(mut ctrl) = dave.lock() {
                        if ctrl.protocol_version > 0 || has_dave_marker {
                            if let (Some(sess), Some(uid)) = (ctrl.session.as_mut(), maybe_uid) {
                                match sess.decrypt(uid, MediaType::AUDIO, &plain) {
                                    Ok(dec) => dec,
                                    Err(_) => continue,
                                }
                            } else if !has_dave_marker && ctrl.protocol_version == 0 {
                                plain
                            } else {
                                continue;
                            }
                        } else {
                            plain
                        }
                    } else {
                        continue;
                    };

                    audio.push_incoming_opus_seq(ssrc, Some(rtp_seq), &opus_bytes);
                    let has_pending = audio.has_pending_reorder();
                    flush_deadline = if has_pending {
                        Some(flush_deadline.unwrap_or_else(|| tokio::time::Instant::now() + Duration::from_millis(25)))
                    } else {
                        None
                    };
                }
            }
        }
    });
}
