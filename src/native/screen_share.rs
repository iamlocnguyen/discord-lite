use std::net::SocketAddr;
use std::num::NonZeroU16;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use davey::{Codec, DaveSession, MediaType, ProposalsOperationType};
use futures_util::{SinkExt, StreamExt};
use openh264::OpenH264API;
use openh264::encoder::{BitRate, Encoder, EncoderConfig, FrameRate};
use openh264::formats::{RgbaSliceU8, YUVBuffer};
use serde_json::Value;
use tokio::net::UdpSocket;
use tokio::sync::watch;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use xcap::Monitor;

use crate::models::NetEvent;

const TRANSPORT_MODE: &str = "aead_xchacha20_poly1305_rtpsize";
const VIDEO_PAYLOAD_TYPE: u8 = 101;
const TARGET_FPS: u32 = 15;
const MAX_WIDTH: usize = 1280;
const MAX_HEIGHT: usize = 720;
const MAX_RTP_PAYLOAD: usize = 1150;

/// Parameters required to connect a Discord Go Live Stream Voice Gateway v8 session.
#[derive(Debug, Clone)]
pub struct ScreenShareParams {
    pub rtc_server_id: String,
    pub rtc_channel_id: String,
    pub user_id: String,
    pub session_id: String,
    pub token: String,
    pub endpoint: String,
}

/// Runs a pure-Rust Discord Go Live screen-sharing session (Voice Gateway v8 + DAVE E2EE
/// + `xcap` monitor capture + `openh264` H.264 encoding + RFC 6184 FU-A RTP over UDP).
pub async fn run_screen_share<F>(
    params: ScreenShareParams,
    mut shutdown_rx: watch::Receiver<bool>,
    emit: F,
) where
    F: Fn(NetEvent) + Send + Sync + 'static,
{
    emit(NetEvent::ScreenShareStatus {
        active: true,
        status: "Đang kết nối Stream Server...".to_string(),
    });

    let ws_url = normalize_endpoint(&params.endpoint);
    let ws_stream = match tokio::time::timeout(Duration::from_secs(15), connect_async(&ws_url)).await
    {
        Ok(Ok((stream, _))) => stream,
        Ok(Err(e)) => {
            emit(NetEvent::ScreenShareStatus {
                active: false,
                status: format!("Lỗi kết nối Stream Server: {e}"),
            });
            return;
        }
        Err(_) => {
            emit(NetEvent::ScreenShareStatus {
                active: false,
                status: "Timeout kết nối Stream Server.".to_string(),
            });
            return;
        }
    };

    let (mut write, mut read) = ws_stream.split();

    let identify = serde_json::json!({
        "op": 0,
        "d": {
            "server_id": params.rtc_server_id,
            "user_id": params.user_id,
            "session_id": params.session_id,
            "token": params.token,
            "video": true,
            "streams": [{ "type": "screen", "rid": "100", "quality": 100 }],
            "max_dave_protocol_version": davey::DAVE_PROTOCOL_VERSION
        }
    });
    if let Err(e) = write.send(WsMessage::Text(identify.to_string().into())).await {
        emit(NetEvent::ScreenShareStatus {
            active: false,
            status: format!("Lỗi gửi Stream Identify: {e}"),
        });
        return;
    }

    let mut heartbeat_tick = tokio::time::interval(Duration::from_secs(15));
    heartbeat_tick.tick().await;
    let mut last_seq_ack: i64 = -1;

    let self_uid: u64 = params.user_id.parse().unwrap_or(0);
    let rtc_ch_u64: u64 = params.rtc_channel_id.parse().unwrap_or(0);
    let dave: Arc<Mutex<Option<DaveSession>>> = Arc::new(Mutex::new(None));

    let mut video_ssrc: u32 = 0;
    let mut rtx_ssrc: u32 = 0;
    let mut udp_socket: Option<Arc<UdpSocket>> = None;
    let mut remote_udp_addr: Option<SocketAddr> = None;
    let mut video_stop_tx: Option<watch::Sender<bool>> = None;

    loop {
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    if let Some(tx) = video_stop_tx.take() {
                        let _ = tx.send(true);
                    }
                    let _ = write.send(WsMessage::Close(None)).await;
                    emit(NetEvent::ScreenShareStatus {
                        active: false,
                        status: String::new(),
                    });
                    return;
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
                    if let Some(tx) = video_stop_tx.take() {
                        let _ = tx.send(true);
                    }
                    emit(NetEvent::ScreenShareStatus {
                        active: false,
                        status: "Mất kết nối Stream Heartbeat.".to_string(),
                    });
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
                            8 => {
                                if let Some(ms) = d.get("heartbeat_interval").and_then(Value::as_f64) {
                                    let clamped = (ms as u64).clamp(5_000, 60_000);
                                    heartbeat_tick = tokio::time::interval(Duration::from_millis(clamped));
                                    heartbeat_tick.tick().await;
                                }
                            }
                            2 => {
                                let base_ssrc = d.get("ssrc").and_then(Value::as_u64).unwrap_or(1) as u32;
                                // Extract assigned video/rtx SSRCs from `streams[0]` if provided.
                                let stream0 = d.get("streams").and_then(Value::as_array).and_then(|a| a.first());
                                video_ssrc = stream0
                                    .and_then(|s| s.get("ssrc"))
                                    .and_then(Value::as_u64)
                                    .map(|v| v as u32)
                                    .unwrap_or(base_ssrc.wrapping_add(1));
                                rtx_ssrc = stream0
                                    .and_then(|s| s.get("rtx_ssrc"))
                                    .and_then(Value::as_u64)
                                    .map(|v| v as u32)
                                    .unwrap_or(video_ssrc.wrapping_add(1));

                                let ip = d.get("ip").and_then(Value::as_str).unwrap_or("");
                                let port = d.get("port").and_then(Value::as_u64).unwrap_or(0) as u16;
                                let Ok(target_addr) = format!("{ip}:{port}").parse::<SocketAddr>() else {
                                    emit(NetEvent::ScreenShareStatus {
                                        active: false,
                                        status: "Địa chỉ Stream UDP không hợp lệ.".to_string(),
                                    });
                                    return;
                                };

                                match discover_udp(target_addr, base_ssrc).await {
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
                                                },
                                                "codecs": [
                                                    {
                                                        "name": "opus",
                                                        "type": "audio",
                                                        "priority": 1000,
                                                        "payload_type": 120
                                                    },
                                                    {
                                                        "name": "H264",
                                                        "type": "video",
                                                        "priority": 1000,
                                                        "payload_type": VIDEO_PAYLOAD_TYPE,
                                                        "rtx_payload_type": 102,
                                                        "encode": true,
                                                        "decode": true
                                                    }
                                                ]
                                            }
                                        });
                                        if let Err(e) = write.send(WsMessage::Text(select_proto.to_string().into())).await {
                                            emit(NetEvent::ScreenShareStatus {
                                                active: false,
                                                status: format!("Lỗi Select Protocol Stream: {e}"),
                                            });
                                            return;
                                        }
                                    }
                                    Err(e) => {
                                        emit(NetEvent::ScreenShareStatus { active: false, status: e });
                                        return;
                                    }
                                }
                            }
                            4 => {
                                let Some(secret_key) = d.get("secret_key").and_then(Value::as_array).and_then(|arr| {
                                    if arr.len() != 32 {
                                        return None;
                                    }
                                    let mut k = [0u8; 32];
                                    for (i, v) in arr.iter().enumerate() {
                                        k[i] = v.as_u64()? as u8;
                                    }
                                    Some(k)
                                }) else {
                                    emit(NetEvent::ScreenShareStatus {
                                        active: false,
                                        status: "Thiếu secret_key Stream.".to_string(),
                                    });
                                    return;
                                };

                                let dave_ver = d.get("dave_protocol_version").and_then(Value::as_u64).unwrap_or(0) as u16;
                                if let Some(ver_nz) = NonZeroU16::new(dave_ver)
                                    && let Ok(sess) = DaveSession::new(ver_nz, self_uid, rtc_ch_u64, None)
                                    && let Ok(mut guard) = dave.lock()
                                {
                                    *guard = Some(sess);
                                }

                                // Announce active H.264 720p screen stream via Op 12 Video.
                                let op12 = serde_json::json!({
                                    "op": 12,
                                    "d": {
                                        "audio_ssrc": 0,
                                        "video_ssrc": video_ssrc,
                                        "rtx_ssrc": rtx_ssrc,
                                        "streams": [{
                                            "active": true,
                                            "max_bitrate": 2_500_000,
                                            "max_framerate": TARGET_FPS,
                                            "max_resolution": {
                                                "type": "fixed",
                                                "width": MAX_WIDTH,
                                                "height": MAX_HEIGHT
                                            },
                                            "quality": 100,
                                            "rid": "100",
                                            "ssrc": video_ssrc,
                                            "rtx_ssrc": rtx_ssrc,
                                            "type": "screen"
                                        }]
                                    }
                                });
                                let _ = write.send(WsMessage::Text(op12.to_string().into())).await;

                                if let (Some(sock), Some(remote)) = (udp_socket.clone(), remote_udp_addr) {
                                    if let Some(prev) = video_stop_tx.take() {
                                        let _ = prev.send(true);
                                    }
                                    let (v_tx, v_rx) = watch::channel(false);
                                    video_stop_tx = Some(v_tx);
                                    spawn_screen_capture_sender(
                                        sock,
                                        remote,
                                        video_ssrc,
                                        secret_key,
                                        Arc::clone(&dave),
                                        v_rx,
                                    );
                                    emit(NetEvent::ScreenShareStatus {
                                        active: true,
                                        status: "Đang chia sẻ màn hình (720p H.264)".to_string(),
                                    });
                                }
                            }
                            21 => {
                                let tid = d.get("transition_id").and_then(Value::as_u64).unwrap_or(0) as u16;
                                let ver = d.get("protocol_version").and_then(Value::as_u64).unwrap_or(0) as u16;
                                if let Ok(mut guard) = dave.lock()
                                    && let Some(ref mut sess) = *guard
                                {
                                    let _ = sess.prepare_transition(tid, ver);
                                }
                                if tid != 0 {
                                    let ready = serde_json::json!({ "op": 23, "d": { "transition_id": tid } });
                                    let _ = write.send(WsMessage::Text(ready.to_string().into())).await;
                                }
                            }
                            22 => {
                                let tid = d.get("transition_id").and_then(Value::as_u64).unwrap_or(0) as u16;
                                if let Ok(mut guard) = dave.lock()
                                    && let Some(ref mut sess) = *guard
                                {
                                    let _ = sess.execute_transition(tid);
                                }
                            }
                            24 => {
                                let epoch = d.get("epoch").and_then(Value::as_u64).unwrap_or(0);
                                let ver = d.get("protocol_version").and_then(Value::as_u64).unwrap_or(1) as u16;
                                let kp_opt = if epoch == 1
                                    && let Some(ver_nz) = NonZeroU16::new(ver)
                                    && let Ok(mut guard) = dave.lock()
                                {
                                    if let Some(ref mut sess) = *guard {
                                        let _ = sess.reinit(ver_nz, self_uid, rtc_ch_u64, None);
                                    } else if let Ok(sess) = DaveSession::new(ver_nz, self_uid, rtc_ch_u64, None) {
                                        *guard = Some(sess);
                                    }
                                    guard.as_mut().and_then(|s| s.create_key_package().ok())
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
                    Some(Ok(WsMessage::Binary(bin))) => {
                        if bin.len() < 3 {
                            continue;
                        }
                        last_seq_ack = u16::from_be_bytes([bin[0], bin[1]]) as i64;
                        let op = bin[2];
                        let body = &bin[3..];
                        match op {
                            25 => {
                                let kp_opt = if let Ok(mut guard) = dave.lock() {
                                    if guard.is_none()
                                        && let Some(ver) = NonZeroU16::new(davey::DAVE_PROTOCOL_VERSION)
                                        && let Ok(sess) = DaveSession::new(ver, self_uid, rtc_ch_u64, None)
                                    {
                                        *guard = Some(sess);
                                    }
                                    guard.as_mut().and_then(|s| {
                                        let _ = s.set_external_sender(body);
                                        s.create_key_package().ok()
                                    })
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
                            27 => {
                                if body.is_empty() {
                                    continue;
                                }
                                let op_type = if body[0] == 1 {
                                    ProposalsOperationType::REVOKE
                                } else {
                                    ProposalsOperationType::APPEND
                                };
                                let cw_opt = if let Ok(mut guard) = dave.lock()
                                    && let Some(ref mut sess) = *guard
                                {
                                    sess.process_proposals(op_type, &body[1..], None).ok().flatten()
                                } else {
                                    None
                                };
                                if let Some(cw) = cw_opt {
                                    let mut frame = Vec::with_capacity(
                                        1 + cw.commit.len() + cw.welcome.as_ref().map_or(0, Vec::len),
                                    );
                                    frame.push(28u8);
                                    frame.extend_from_slice(&cw.commit);
                                    if let Some(w) = cw.welcome {
                                        frame.extend_from_slice(&w);
                                    }
                                    let _ = write.send(WsMessage::Binary(frame.into())).await;
                                }
                            }
                            29 => {
                                if body.len() < 2 {
                                    continue;
                                }
                                let tid = u16::from_be_bytes([body[0], body[1]]);
                                let ok = if let Ok(mut guard) = dave.lock()
                                    && let Some(ref mut sess) = *guard
                                {
                                    if sess.process_commit(&body[2..]).is_ok() {
                                        let _ = sess.prepare_transition(tid, davey::DAVE_PROTOCOL_VERSION);
                                        true
                                    } else {
                                        false
                                    }
                                } else {
                                    false
                                };
                                if ok && tid != 0 {
                                    let ready = serde_json::json!({ "op": 23, "d": { "transition_id": tid } });
                                    let _ = write.send(WsMessage::Text(ready.to_string().into())).await;
                                }
                            }
                            30 => {
                                if body.len() < 2 {
                                    continue;
                                }
                                let tid = u16::from_be_bytes([body[0], body[1]]);
                                let ok = if let Ok(mut guard) = dave.lock()
                                    && let Some(ref mut sess) = *guard
                                {
                                    if sess.process_welcome(&body[2..], None).is_ok() {
                                        let _ = sess.prepare_transition(tid, davey::DAVE_PROTOCOL_VERSION);
                                        true
                                    } else {
                                        false
                                    }
                                } else {
                                    false
                                };
                                if ok && tid != 0 {
                                    let ready = serde_json::json!({ "op": 23, "d": { "transition_id": tid } });
                                    let _ = write.send(WsMessage::Text(ready.to_string().into())).await;
                                }
                            }
                            _ => {}
                        }
                    }
                    Some(Ok(WsMessage::Close(_))) | None | Some(Err(_)) => {
                        if let Some(tx) = video_stop_tx.take() {
                            let _ = tx.send(true);
                        }
                        emit(NetEvent::ScreenShareStatus {
                            active: false,
                            status: "Đã dừng chia sẻ màn hình.".to_string(),
                        });
                        return;
                    }
                    Some(Ok(WsMessage::Ping(data))) => {
                        let _ = write.send(WsMessage::Pong(data)).await;
                    }
                    Some(Ok(_)) => {}
                }
            }
        }
    }
}

/// Captures the primary monitor at 15 FPS (downscaled to <= 1280x720 even dims),
/// encodes H.264 via OpenH264, applies DAVE E2EE video encryption when active,
/// and transmits RFC 6184 FU-A RTP packets encrypted with XChaCha20Poly1305.
fn spawn_screen_capture_sender(
    sock: Arc<UdpSocket>,
    remote: SocketAddr,
    video_ssrc: u32,
    secret_key: [u8; 32],
    dave: Arc<Mutex<Option<DaveSession>>>,
    shutdown_rx: watch::Receiver<bool>,
) {
    let (frame_tx, mut frame_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(4);
    let cap_stop = shutdown_rx.clone();

    // Blocking thread: capture monitor + downscale + H.264 encode (keeps async runtime free).
    std::thread::Builder::new()
        .name("discord-screen-capture".to_string())
        .spawn(move || {
            let Ok(monitors) = Monitor::all() else {
                return;
            };
            let Some(monitor) = monitors
                .into_iter()
                .find(|m| m.is_primary().unwrap_or(false))
                .or_else(|| Monitor::all().ok().and_then(|mut v| v.pop()))
            else {
                return;
            };

            let cfg = EncoderConfig::new()
                .bitrate(BitRate::from_bps(1_500_000))
                .max_frame_rate(FrameRate::from_hz(TARGET_FPS as f32));
            let Ok(mut encoder) = Encoder::with_api_config(OpenH264API::from_source(), cfg) else {
                return;
            };

            let frame_interval = Duration::from_millis(1000 / u64::from(TARGET_FPS));
            let mut frame_count: u64 = 0;

            while !*cap_stop.borrow() {
                let tick_start = Instant::now();
                if let Ok(img) = monitor.capture_image() {
                    let src_w = img.width() as usize;
                    let src_h = img.height() as usize;
                    let (dst_w, dst_h, rgba) =
                        downscale_rgba_even(img.as_raw(), src_w, src_h, MAX_WIDTH, MAX_HEIGHT);

                    // Force periodic keyframe every 2 seconds so new viewers decode quickly.
                    if frame_count.is_multiple_of((TARGET_FPS * 2) as u64) {
                        encoder.force_intra_frame();
                    }

                    let yuv = YUVBuffer::from_rgb_source(RgbaSliceU8::new(&rgba, (dst_w, dst_h)));
                    if let Ok(bitstream) = encoder.encode(&yuv) {
                        let bytes = bitstream.to_vec();
                        if !bytes.is_empty() {
                            let _ = frame_tx.try_send(bytes);
                        }
                    }
                    frame_count = frame_count.wrapping_add(1);
                }

                let elapsed = tick_start.elapsed();
                if elapsed < frame_interval {
                    std::thread::sleep(frame_interval - elapsed);
                }
            }
        })
        .ok();

    // Async task: DAVE encrypt + RFC 6184 H.264 RTP packetize + XChaCha20Poly1305 UDP send.
    tokio::spawn(async move {
        let cipher = XChaCha20Poly1305::new(&secret_key.into());
        let mut seq: u16 = 0;
        let mut timestamp: u32 = 0;
        let mut nonce_counter: u32 = 1;
        let mut stop = shutdown_rx;

        loop {
            tokio::select! {
                _ = stop.changed() => {
                    if *stop.borrow() {
                        return;
                    }
                }
                maybe_frame = frame_rx.recv() => {
                    let Some(annex_b) = maybe_frame else {
                        return;
                    };

                    // Apply DAVE E2EE video frame encryption when MLS group is established.
                    let payload_bytes: Vec<u8> = if let Ok(mut guard) = dave.lock()
                        && let Some(ref mut sess) = *guard
                        && sess.can_encrypt()
                    {
                        match sess.encrypt(MediaType::VIDEO, Codec::H264, &annex_b) {
                            Ok(enc) => enc.into_owned(),
                            Err(_) => annex_b,
                        }
                    } else {
                        annex_b
                    };

                    let nals = split_annex_b_nals(&payload_bytes);
                    let total_nals = nals.len();

                    for (nal_idx, nal) in nals.into_iter().enumerate() {
                        if nal.is_empty() {
                            continue;
                        }
                        let is_last_nal = nal_idx + 1 == total_nals;

                        if nal.len() <= MAX_RTP_PAYLOAD {
                            send_video_rtp(
                                &sock,
                                remote,
                                &cipher,
                                video_ssrc,
                                seq,
                                timestamp,
                                nonce_counter,
                                is_last_nal,
                                nal,
                            )
                            .await;
                            seq = seq.wrapping_add(1);
                            nonce_counter = nonce_counter.wrapping_add(1);
                        } else {
                            // RFC 6184 FU-A fragmentation for NAL units larger than MTU.
                            let nal_hdr = nal[0];
                            let fu_indicator = (nal_hdr & 0xE0) | 28;
                            let nal_type = nal_hdr & 0x1F;
                            let chunks: Vec<&[u8]> = nal[1..].chunks(MAX_RTP_PAYLOAD - 2).collect();
                            let total_chunks = chunks.len();

                            for (c_idx, chunk) in chunks.into_iter().enumerate() {
                                let is_first = c_idx == 0;
                                let is_last_chunk = c_idx + 1 == total_chunks;
                                let mut fu_header = nal_type;
                                if is_first {
                                    fu_header |= 0x80;
                                }
                                if is_last_chunk {
                                    fu_header |= 0x40;
                                }
                                let mut fu_buf = Vec::with_capacity(2 + chunk.len());
                                fu_buf.push(fu_indicator);
                                fu_buf.push(fu_header);
                                fu_buf.extend_from_slice(chunk);

                                send_video_rtp(
                                    &sock,
                                    remote,
                                    &cipher,
                                    video_ssrc,
                                    seq,
                                    timestamp,
                                    nonce_counter,
                                    is_last_nal && is_last_chunk,
                                    &fu_buf,
                                )
                                .await;
                                seq = seq.wrapping_add(1);
                                nonce_counter = nonce_counter.wrapping_add(1);
                            }
                        }
                    }

                    // 90 kHz RTP clock increment per frame at TARGET_FPS.
                    timestamp = timestamp.wrapping_add(90_000 / TARGET_FPS);
                }
            }
        }
    });
}

/// Encrypts a single H.264 RTP packet with `aead_xchacha20_poly1305_rtpsize` and sends via UDP.
#[allow(clippy::too_many_arguments)]
async fn send_video_rtp(
    sock: &UdpSocket,
    remote: SocketAddr,
    cipher: &XChaCha20Poly1305,
    ssrc: u32,
    seq: u16,
    timestamp: u32,
    nonce_counter: u32,
    marker: bool,
    rtp_payload: &[u8],
) {
    let mut hdr = [0u8; 12];
    hdr[0] = 0x80;
    hdr[1] = if marker {
        0x80 | VIDEO_PAYLOAD_TYPE
    } else {
        VIDEO_PAYLOAD_TYPE
    };
    hdr[2..4].copy_from_slice(&seq.to_be_bytes());
    hdr[4..8].copy_from_slice(&timestamp.to_be_bytes());
    hdr[8..12].copy_from_slice(&ssrc.to_be_bytes());

    let mut nonce_bytes = [0u8; 24];
    let suffix = nonce_counter.to_be_bytes();
    nonce_bytes[0..4].copy_from_slice(&suffix);
    let nonce = XNonce::from(nonce_bytes);

    if let Ok(ct) = cipher.encrypt(
        &nonce,
        Payload {
            msg: rtp_payload,
            aad: &hdr,
        },
    ) {
        let mut pkt = Vec::with_capacity(12 + ct.len() + 4);
        pkt.extend_from_slice(&hdr);
        pkt.extend_from_slice(&ct);
        pkt.extend_from_slice(&suffix);
        let _ = sock.send_to(&pkt, remote).await;
    }
}

/// Fast nearest-neighbor RGBA downscaler ensuring even dimensions required by YUV420/OpenH264.
fn downscale_rgba_even(
    src: &[u8],
    src_w: usize,
    src_h: usize,
    max_w: usize,
    max_h: usize,
) -> (usize, usize, Vec<u8>) {
    let scale = (max_w as f64 / src_w.max(1) as f64)
        .min(max_h as f64 / src_h.max(1) as f64)
        .min(1.0);
    let dst_w = (((src_w as f64 * scale) as usize) & !1).max(2);
    let dst_h = (((src_h as f64 * scale) as usize) & !1).max(2);

    if dst_w == src_w && dst_h == src_h {
        return (dst_w, dst_h, src.to_vec());
    }

    let mut out = vec![0u8; dst_w * dst_h * 4];
    for y in 0..dst_h {
        let sy = (y * src_h / dst_h).min(src_h - 1);
        for x in 0..dst_w {
            let sx = (x * src_w / dst_w).min(src_w - 1);
            let s_idx = (sy * src_w + sx) * 4;
            let d_idx = (y * dst_w + x) * 4;
            if s_idx + 4 <= src.len() {
                out[d_idx..d_idx + 4].copy_from_slice(&src[s_idx..s_idx + 4]);
            }
        }
    }
    (dst_w, dst_h, out)
}

/// Splits an Annex-B H.264 bitstream (`00 00 01` or `00 00 00 01`) into raw NAL unit slices.
fn split_annex_b_nals(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if i + 4 <= data.len()
            && data[i] == 0
            && data[i + 1] == 0
            && data[i + 2] == 0
            && data[i + 3] == 1
        {
            starts.push((i, 4usize));
            i += 4;
        } else if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push((i, 3usize));
            i += 3;
        } else {
            i += 1;
        }
    }

    if starts.is_empty() {
        return vec![data];
    }

    let mut nals = Vec::with_capacity(starts.len());
    for idx in 0..starts.len() {
        let nal_start = starts[idx].0 + starts[idx].1;
        let nal_end = if idx + 1 < starts.len() {
            starts[idx + 1].0
        } else {
            data.len()
        };
        if nal_start < nal_end {
            nals.push(&data[nal_start..nal_end]);
        }
    }
    nals
}

fn normalize_endpoint(endpoint: &str) -> String {
    let trimmed = endpoint
        .trim()
        .trim_start_matches("wss://")
        .trim_start_matches("https://")
        .trim_end_matches('/');
    format!("wss://{trimmed}/?v=8")
}

async fn discover_udp(remote: SocketAddr, ssrc: u32) -> Result<(UdpSocket, String, u16), String> {
    let sock = UdpSocket::bind("0.0.0.0:0")
        .await
        .map_err(|e| format!("Không mở được Stream UDP socket: {e}"))?;
    let mut req = [0u8; 74];
    req[0..2].copy_from_slice(&1u16.to_be_bytes());
    req[2..4].copy_from_slice(&70u16.to_be_bytes());
    req[4..8].copy_from_slice(&ssrc.to_be_bytes());
    sock.send_to(&req, remote)
        .await
        .map_err(|e| format!("Lỗi gửi Stream IP Discovery: {e}"))?;
    let mut resp = [0u8; 74];
    let (n, _) = tokio::time::timeout(Duration::from_secs(5), sock.recv_from(&mut resp))
        .await
        .map_err(|_| "Timeout Stream IP Discovery.".to_string())?
        .map_err(|e| format!("Lỗi nhận Stream IP Discovery: {e}"))?;
    if n < 74 {
        return Err("Phản hồi Stream IP Discovery không hợp lệ.".to_string());
    }
    let ip_end = resp[8..72].iter().position(|&b| b == 0).unwrap_or(64);
    let ext_ip = String::from_utf8_lossy(&resp[8..8 + ip_end]).to_string();
    let ext_port = u16::from_be_bytes([resp[72], resp[73]]);
    Ok((sock, ext_ip, ext_port))
}
