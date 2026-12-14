use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui;
use tokio::sync::{mpsc as tokio_mpsc, watch};

use crate::audio::{AudioControls, MicTestSession};
use crate::demo;
use crate::dpapi;
use crate::gateway;
use crate::models::{
    GatewayVoiceSignal, GuildRole, NetCommand, NetEvent, PresenceStatus, RelationshipAction,
    ScreenShareQuality, UserProfileSummary, is_valid_snowflake, validate_custom_status,
    validate_token,
};
use crate::remote_auth;
use crate::rest::{self, DiscordRest, LoginOutcome};
use crate::screen_share::{self, ScreenShareParams};
use crate::updater::{self, CURRENT_VERSION, GITHUB_LATEST_RELEASE_API};
use crate::voice::{self, VoiceConnectParams};

/// Handle held by the `egui` UI thread to communicate with the background `tokio` worker.
///
/// Dropping `WorkerHandle` closes the command channel, causing the background worker,
/// any active Gateway connection, and any QR Remote Auth session to shut down cleanly.
pub struct WorkerHandle {
    cmd_tx: tokio_mpsc::Sender<NetCommand>,
    event_rx: Receiver<NetEvent>,
}

impl WorkerHandle {
    /// Spawns a dedicated background OS thread running a 2-thread `tokio` runtime.
    ///
    /// In normal mode, auto-restores any DPAPI-encrypted session or starts Remote Auth v2 QR.
    /// When `demo_mode` is `true`, runs offline in-memory simulation for safe GUI verification.
    pub fn spawn(ctx: egui::Context, demo_mode: bool) -> Self {
        let (cmd_tx, cmd_rx) = tokio_mpsc::channel::<NetCommand>(64);
        let (event_tx, event_rx) = mpsc::channel::<NetEvent>();
        let internal_tx = cmd_tx.clone();

        thread::Builder::new()
            .name("discord-lite-worker".to_string())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build();

                match rt {
                    Ok(runtime) => runtime.block_on(worker_loop(
                        cmd_rx,
                        internal_tx,
                        event_tx,
                        ctx,
                        demo_mode,
                    )),
                    Err(e) => {
                        let _ = event_tx.send(NetEvent::Error(format!(
                            "Không thể khởi tạo Tokio runtime: {e}"
                        )));
                        ctx.request_repaint();
                    }
                }
            })
            .expect("Failed to spawn worker thread");

        Self { cmd_tx, event_rx }
    }

    /// Sends a command to the background worker without blocking the UI thread.
    pub fn send(&self, cmd: NetCommand) {
        let _ = self.cmd_tx.try_send(cmd);
    }

    /// Drains all currently queued events from the background worker.
    pub fn drain_events(&self) -> Vec<NetEvent> {
        let mut out = Vec::new();
        while let Ok(ev) = self.event_rx.try_recv() {
            out.push(ev);
        }
        out
    }
}

/// Tracks in-flight voice & Go Live stream handshake credentials.
#[derive(Default)]
struct PendingVoice {
    self_user_id: String,
    voice_seq: u64,
    guild_id: Option<String>,
    channel_id: String,
    channel_name: String,
    session_id: Option<String>,
    token: Option<String>,
    endpoint: Option<String>,
    launched: bool,
    // Go Live screen share state
    stream_key: Option<String>,
    stream_rtc_server_id: Option<String>,
    stream_rtc_channel_id: Option<String>,
    stream_token: Option<String>,
    stream_endpoint: Option<String>,
    stream_quality: ScreenShareQuality,
    stream_launched: bool,
}

/// Main async command dispatcher running inside the background `tokio` runtime.
async fn worker_loop(
    mut cmd_rx: tokio_mpsc::Receiver<NetCommand>,
    internal_tx: tokio_mpsc::Sender<NetCommand>,
    event_tx: Sender<NetEvent>,
    ctx: egui::Context,
    demo_mode: bool,
) {
    let mut rest: Option<DiscordRest> = None;
    let mut gw_shutdown: Option<watch::Sender<bool>> = None;
    let mut gw_outbound: Option<tokio_mpsc::Sender<serde_json::Value>> = None;
    let mut qr_shutdown: Option<watch::Sender<bool>> = None;
    let voice_shutdown: Arc<Mutex<Option<watch::Sender<bool>>>> = Arc::new(Mutex::new(None));
    let stream_shutdown: Arc<Mutex<Option<watch::Sender<bool>>>> = Arc::new(Mutex::new(None));
    let pending_voice: Arc<Mutex<PendingVoice>> = Arc::new(Mutex::new(PendingVoice::default()));
    let active_voice_seq = Arc::new(AtomicU64::new(0));
    let voice_muted = Arc::new(AtomicBool::new(false));
    let voice_deafened = Arc::new(AtomicBool::new(false));
    let (audio_devices_tx, audio_devices_rx) =
        watch::channel::<(Option<String>, Option<String>)>((None, None));
    let audio_controls = Arc::new(AudioControls::new());
    let mut mic_test_session: Option<MicTestSession> = None;
    let mut mic_meter_stop: Option<watch::Sender<bool>> = None;
    let mut preferred_status = PresenceStatus::Online;
    let mut preferred_custom_status = String::new();
    let mut last_presence_sent: Option<Instant> = None;
    let mut typing_cooldowns: HashMap<String, Instant> = HashMap::new();
    let update_busy = Arc::new(AtomicBool::new(false));
    let updater_client = reqwest::Client::new();

    let emit = move |ev: NetEvent| {
        let _ = event_tx.send(ev);
        ctx.request_repaint();
    };

    if demo_mode {
        demo::run_demo_worker(cmd_rx, emit).await;
        return;
    }

    // Auto-restore encrypted DPAPI session on startup, or immediately fetch a QR code.
    if let Some(saved) = dpapi::load_session_token() {
        emit(NetEvent::Status(
            "Đang khôi phục phiên đăng nhập đã lưu...".to_string(),
        ));
        let _ = internal_tx.try_send(NetCommand::Connect { token: saved });
    } else {
        let _ = internal_tx.try_send(NetCommand::StartQrLogin);
    }

    while let Some(cmd) = cmd_rx.recv().await {
        match cmd {
            NetCommand::Connect { token } => {
                // Cancel any active QR session and previous Gateway session before connecting.
                if let Some(tx) = qr_shutdown.take() {
                    let _ = tx.send(true);
                }
                if let Some(prev_tx) = gw_shutdown.take() {
                    let _ = prev_tx.send(true);
                }

                let clean_token = match validate_token(&token) {
                    Ok(t) => t,
                    Err(msg) => {
                        emit(NetEvent::Disconnected(msg));
                        continue;
                    }
                };

                match DiscordRest::new(&clean_token) {
                    Ok(client) => rest = Some(client),
                    Err(msg) => {
                        emit(NetEvent::Disconnected(msg));
                        continue;
                    }
                }

                let (stop_tx, stop_rx) = watch::channel(false);
                let (out_tx, out_rx) = tokio_mpsc::channel::<serde_json::Value>(32);
                gw_shutdown = Some(stop_tx);
                gw_outbound = Some(out_tx);
                let emit_clone = emit.clone();
                let emit_voice = emit.clone();
                let token_for_save = clean_token.clone();
                let tx_for_qr = internal_tx.clone();
                let pv_ready = Arc::clone(&pending_voice);
                let pv_signal = Arc::clone(&pending_voice);
                let seq_signal = Arc::clone(&active_voice_seq);
                let vs_signal = Arc::clone(&voice_shutdown);
                let ss_signal = Arc::clone(&stream_shutdown);
                let muted_signal = Arc::clone(&voice_muted);
                let deaf_signal = Arc::clone(&voice_deafened);
                let controls_signal = Arc::clone(&audio_controls);
                let dev_rx_signal = audio_devices_rx.clone();
                let init_status = preferred_status;
                let init_custom = preferred_custom_status.clone();

                tokio::spawn(async move {
                    gateway::run_gateway(
                        clean_token,
                        init_status,
                        init_custom,
                        out_rx,
                        stop_rx,
                        move |ev| {
                            match &ev {
                                // Persist token via Windows DPAPI only after Discord confirms READY.
                                NetEvent::Connected { user_id, .. } => {
                                    dpapi::save_session_token(&token_for_save);
                                    if let Ok(mut pv) = pv_ready.lock() {
                                        pv.self_user_id = user_id.clone();
                                    }
                                }
                                NetEvent::Disconnected(reason)
                                    if reason.contains("4004") || reason.contains("401") =>
                                {
                                    dpapi::clear_session_token();
                                    let _ = tx_for_qr.try_send(NetCommand::StartQrLogin);
                                }
                                _ => {}
                            }
                            emit_clone(ev);
                        },
                        move |sig| {
                            handle_voice_signal(
                                sig,
                                &pv_signal,
                                &seq_signal,
                                &vs_signal,
                                &ss_signal,
                                &muted_signal,
                                &deaf_signal,
                                &controls_signal,
                                &dev_rx_signal,
                                emit_voice.clone(),
                            );
                        },
                    )
                    .await;
                });
            }
            NetCommand::LoginPassword { email, password } => {
                let emit_clone = emit.clone();
                let tx_clone = internal_tx.clone();
                emit(NetEvent::Status(
                    "Đang gửi thông tin đăng nhập tới Discord...".to_string(),
                ));
                tokio::spawn(async move {
                    match rest::login_with_password(&email, &password).await {
                        Ok(LoginOutcome::Token(token)) => {
                            let _ = tx_clone.try_send(NetCommand::Connect { token });
                        }
                        Ok(LoginOutcome::MfaRequired { ticket }) => {
                            emit_clone(NetEvent::MfaRequired { ticket });
                        }
                        Ok(LoginOutcome::CaptchaRequired) => {
                            emit_clone(NetEvent::Disconnected(
                                "Discord yêu cầu xác thực hCaptcha cho Email/Mật khẩu. Hãy quét mã QR ngay bên phải bằng app Discord điện thoại để vào thẳng!".to_string(),
                            ));
                        }
                        Err(e) => {
                            emit_clone(NetEvent::Disconnected(e));
                        }
                    }
                });
            }
            NetCommand::SubmitMfa { ticket, code } => {
                let emit_clone = emit.clone();
                let tx_clone = internal_tx.clone();
                emit(NetEvent::Status("Đang xác thực mã 2FA...".to_string()));
                tokio::spawn(async move {
                    match rest::submit_mfa_totp(&ticket, &code).await {
                        Ok(token) => {
                            let _ = tx_clone.try_send(NetCommand::Connect { token });
                        }
                        Err(e) => {
                            emit_clone(NetEvent::Error(e));
                        }
                    }
                });
            }
            NetCommand::StartQrLogin => {
                if let Some(prev_qr) = qr_shutdown.take() {
                    let _ = prev_qr.send(true);
                }
                let (stop_tx, stop_rx) = watch::channel(false);
                qr_shutdown = Some(stop_tx);
                let emit_clone = emit.clone();
                let tx_clone = internal_tx.clone();

                tokio::spawn(async move {
                    remote_auth::run_qr_auth(stop_rx, emit_clone, move |token| {
                        let _ = tx_clone.try_send(NetCommand::Connect { token });
                    })
                    .await;
                });
            }
            NetCommand::Logout => {
                if let Ok(mut ss) = stream_shutdown.lock()
                    && let Some(tx) = ss.take()
                {
                    let _ = tx.send(true);
                }
                if let Ok(mut vs) = voice_shutdown.lock()
                    && let Some(tx) = vs.take()
                {
                    let _ = tx.send(true);
                }
                if let Some(prev_tx) = gw_shutdown.take() {
                    let _ = prev_tx.send(true);
                }
                gw_outbound = None;
                rest = None;
                dpapi::clear_session_token();
                let _ = internal_tx.try_send(NetCommand::StartQrLogin);
            }
            NetCommand::JoinVoice {
                guild_id,
                channel_id,
                channel_name,
            } => {
                if !is_valid_snowflake(&channel_id) {
                    emit(NetEvent::Error("Voice Channel ID không hợp lệ.".to_string()));
                    continue;
                }
                let Some(ref out_tx) = gw_outbound else {
                    emit(NetEvent::Error("Chưa kết nối Discord Gateway.".to_string()));
                    continue;
                };

                // Release any active Settings Mic Test stream before opening call WASAPI mic (single-stream invariant).
                stop_mic_test(&mut mic_test_session, &mut mic_meter_stop, &emit);
                // Invalidate any stale voice session events before stopping the old session.
                let new_seq = active_voice_seq.fetch_add(1, Ordering::AcqRel) + 1;
                if let Ok(mut vs) = voice_shutdown.lock()
                    && let Some(tx) = vs.take()
                {
                    let _ = tx.send(true);
                }

                if let Ok(mut pv) = pending_voice.lock() {
                    pv.voice_seq = new_seq;
                    pv.guild_id = guild_id.clone();
                    pv.channel_id = channel_id.clone();
                    pv.channel_name = channel_name.clone();
                    pv.session_id = None;
                    pv.token = None;
                    pv.endpoint = None;
                    pv.launched = false;
                }

                emit(NetEvent::VoiceStatus {
                    channel_name,
                    status: "Đang xin quyền vào kênh thoại (Op 4)...".to_string(),
                    dave_active: false,
                });

                let op4 = serde_json::json!({
                    "op": 4,
                    "d": {
                        "guild_id": guild_id,
                        "channel_id": channel_id,
                        "self_mute": voice_muted.load(Ordering::Relaxed),
                        "self_deaf": voice_deafened.load(Ordering::Relaxed),
                        "self_video": false
                    }
                });
                let _ = out_tx.try_send(op4);

                // Ring DM / Group DM recipients (best-effort; never blocks joining the voice room).
                if guild_id.is_none()
                    && let Some(client) = rest.clone()
                {
                    let cid_ring = channel_id.clone();
                    tokio::spawn(async move {
                        if let Err(e) = client.ring_dm_call(&cid_ring).await {
                            tracing::warn!(channel_id = %cid_ring, error = %e, "DM call ring failed");
                        }
                    });
                }
            }
            NetCommand::DeclineDmCall { channel_id } => {
                if let Some(client) = rest.clone() {
                    tokio::spawn(async move {
                        if let Err(e) = client.stop_ringing_dm_call(&channel_id).await {
                            tracing::warn!(channel_id = %channel_id, error = %e, "DM call stop-ringing failed");
                        }
                    });
                }
            }
            NetCommand::LeaveVoice => {
                active_voice_seq.fetch_add(1, Ordering::AcqRel);
                if let Ok(mut ss) = stream_shutdown.lock()
                    && let Some(tx) = ss.take()
                {
                    let _ = tx.send(true);
                }
                if let Ok(mut vs) = voice_shutdown.lock()
                    && let Some(tx) = vs.take()
                {
                    let _ = tx.send(true);
                }
                let (old_guild, old_stream_key) = pending_voice
                    .lock()
                    .ok()
                    .map(|mut pv| {
                        pv.channel_id.clear();
                        pv.launched = false;
                        pv.stream_launched = false;
                        (pv.guild_id.take(), pv.stream_key.take())
                    })
                    .unwrap_or((None, None));
                if let Some(ref out_tx) = gw_outbound {
                    if let Some(sk) = old_stream_key {
                        let _ = out_tx.try_send(serde_json::json!({
                            "op": 19,
                            "d": { "stream_key": sk }
                        }));
                    }
                    let op4 = serde_json::json!({
                        "op": 4,
                        "d": {
                            "guild_id": old_guild,
                            "channel_id": null,
                            "self_mute": false,
                            "self_deaf": false
                        }
                    });
                    let _ = out_tx.try_send(op4);
                }
                emit(NetEvent::ScreenShareStatus {
                    active: false,
                    status: String::new(),
                });
                emit(NetEvent::VoiceDisconnected(None));
            }
            NetCommand::StartScreenShare { quality } => {
                let Some(ref out_tx) = gw_outbound else {
                    emit(NetEvent::Error("Chưa kết nối Discord Gateway.".to_string()));
                    continue;
                };
                let (gid, cid) = pending_voice
                    .lock()
                    .ok()
                    .map(|mut pv| {
                        pv.stream_key = None;
                        pv.stream_rtc_server_id = None;
                        pv.stream_rtc_channel_id = None;
                        pv.stream_token = None;
                        pv.stream_endpoint = None;
                        pv.stream_quality = quality;
                        pv.stream_launched = false;
                        (pv.guild_id.clone(), pv.channel_id.clone())
                    })
                    .unwrap_or((None, String::new()));

                if cid.is_empty() {
                    emit(NetEvent::Error(
                        "Hãy vào một kênh thoại hoặc cuộc gọi trước khi chia sẻ màn hình."
                            .to_string(),
                    ));
                    continue;
                }

                if let Ok(mut ss) = stream_shutdown.lock()
                    && let Some(tx) = ss.take()
                {
                    let _ = tx.send(true);
                }

                emit(NetEvent::ScreenShareStatus {
                    active: true,
                    status: "Đang tạo luồng Go Live (Op 18)...".to_string(),
                });

                let op18 = if let Some(g) = gid {
                    serde_json::json!({
                        "op": 18,
                        "d": {
                            "type": "guild",
                            "guild_id": g,
                            "channel_id": cid,
                            "preferred_region": null
                        }
                    })
                } else {
                    serde_json::json!({
                        "op": 18,
                        "d": {
                            "type": "call",
                            "guild_id": null,
                            "channel_id": cid,
                            "preferred_region": null
                        }
                    })
                };
                let _ = out_tx.try_send(op18);
            }
            NetCommand::StopScreenShare => {
                if let Ok(mut ss) = stream_shutdown.lock()
                    && let Some(tx) = ss.take()
                {
                    let _ = tx.send(true);
                }
                let old_sk = pending_voice.lock().ok().and_then(|mut pv| {
                    pv.stream_launched = false;
                    pv.stream_key.take()
                });
                if let (Some(out_tx), Some(sk)) = (gw_outbound.as_ref(), old_sk) {
                    let _ = out_tx.try_send(serde_json::json!({
                        "op": 19,
                        "d": { "stream_key": sk }
                    }));
                }
                emit(NetEvent::ScreenShareStatus {
                    active: false,
                    status: String::new(),
                });
            }
            NetCommand::SetMute(m) => {
                voice_muted.store(m, Ordering::Relaxed);
                send_voice_state_flags(&gw_outbound, &pending_voice, &voice_muted, &voice_deafened);
            }
            NetCommand::SetDeafen(d) => {
                voice_deafened.store(d, Ordering::Relaxed);
                send_voice_state_flags(&gw_outbound, &pending_voice, &voice_muted, &voice_deafened);
            }
            NetCommand::LoadChannels { guild_id } => {
                let Some(client) = rest.clone() else {
                    continue;
                };
                let emit_clone = emit.clone();
                tokio::spawn(async move {
                    match client.fetch_guild_channels(&guild_id).await {
                        Ok(channels) => {
                            emit_clone(NetEvent::GuildChannels { guild_id, channels });
                        }
                        Err(e) => emit_clone(NetEvent::Error(e)),
                    }
                });
            }
            NetCommand::LoadMessages { op_id, channel_id } => {
                let Some(client) = rest.clone() else {
                    continue;
                };
                let self_id = pending_voice
                    .lock()
                    .ok()
                    .map(|pv| pv.self_user_id.clone())
                    .unwrap_or_default();
                let emit_clone = emit.clone();
                tokio::spawn(async move {
                    match client.fetch_messages(&channel_id, None, 50, &self_id).await {
                        Ok(messages) => {
                            emit_clone(NetEvent::MessagesLoaded {
                                op_id,
                                channel_id,
                                messages,
                            });
                        }
                        Err(e) => emit_clone(NetEvent::Error(e)),
                    }
                });
            }
            NetCommand::LoadOlderMessages {
                op_id,
                channel_id,
                before_id,
            } => {
                let Some(client) = rest.clone() else {
                    continue;
                };
                let self_id = pending_voice
                    .lock()
                    .ok()
                    .map(|pv| pv.self_user_id.clone())
                    .unwrap_or_default();
                let emit_clone = emit.clone();
                tokio::spawn(async move {
                    match client
                        .fetch_messages(&channel_id, Some(&before_id), 50, &self_id)
                        .await
                    {
                        Ok(messages) => {
                            let has_more = messages.len() >= 50;
                            emit_clone(NetEvent::OlderMessagesLoaded {
                                op_id,
                                channel_id,
                                messages,
                                has_more,
                            });
                        }
                        Err(e) => emit_clone(NetEvent::Error(e)),
                    }
                });
            }
            NetCommand::SendMessage {
                op_id,
                channel_id,
                content,
                reply_to_message_id,
                attachment_paths,
            } => {
                let Some(client) = rest.clone() else {
                    emit(NetEvent::SendMessageFailed {
                        op_id,
                        channel_id,
                        error: "Chưa kết nối tới Discord.".to_string(),
                    });
                    continue;
                };
                let emit_clone = emit.clone();
                tokio::spawn(async move {
                    match client
                        .send_message(
                            &channel_id,
                            &content,
                            reply_to_message_id.as_deref(),
                            &attachment_paths,
                        )
                        .await
                    {
                        Ok(()) => emit_clone(NetEvent::MessageSent { op_id, channel_id }),
                        Err(error) => emit_clone(NetEvent::SendMessageFailed {
                            op_id,
                            channel_id,
                            error,
                        }),
                    }
                });
            }
            NetCommand::EditMessage {
                channel_id,
                message_id,
                content,
            } => {
                let Some(client) = rest.clone() else {
                    continue;
                };
                let emit_clone = emit.clone();
                tokio::spawn(async move {
                    if let Err(e) = client.edit_message(&channel_id, &message_id, &content).await {
                        emit_clone(NetEvent::Error(e));
                    }
                });
            }
            NetCommand::DeleteMessage {
                channel_id,
                message_id,
            } => {
                let Some(client) = rest.clone() else {
                    continue;
                };
                let emit_clone = emit.clone();
                tokio::spawn(async move {
                    if let Err(e) = client.delete_message(&channel_id, &message_id).await {
                        emit_clone(NetEvent::Error(e));
                    }
                });
            }
            NetCommand::ToggleReaction {
                channel_id,
                message_id,
                emoji,
                add,
            } => {
                let Some(client) = rest.clone() else {
                    continue;
                };
                let emit_clone = emit.clone();
                tokio::spawn(async move {
                    if let Err(e) = client
                        .set_reaction(&channel_id, &message_id, &emoji, add)
                        .await
                    {
                        emit_clone(NetEvent::Error(e));
                    }
                });
            }
            NetCommand::SendTyping { channel_id } => {
                let Some(client) = rest.clone() else {
                    continue;
                };
                let now = Instant::now();
                if typing_cooldowns
                    .get(&channel_id)
                    .is_some_and(|prev| now.duration_since(*prev) < Duration::from_secs(8))
                {
                    continue;
                }
                typing_cooldowns.insert(channel_id.clone(), now);
                tokio::spawn(async move {
                    client.send_typing(&channel_id).await;
                });
            }
            NetCommand::AckMessage {
                channel_id,
                message_id,
            } => {
                let Some(client) = rest.clone() else {
                    continue;
                };
                let emit_clone = emit.clone();
                tokio::spawn(async move {
                    if client.ack_message(&channel_id, &message_id).await.is_ok() {
                        emit_clone(NetEvent::ChannelAcked {
                            channel_id,
                            message_id,
                        });
                    }
                });
            }
            NetCommand::LoadMessagesAround {
                op_id,
                channel_id,
                around_id,
            } => {
                let Some(client) = rest.clone() else {
                    continue;
                };
                let self_id = pending_voice
                    .lock()
                    .ok()
                    .map(|pv| pv.self_user_id.clone())
                    .unwrap_or_default();
                let emit_clone = emit.clone();
                tokio::spawn(async move {
                    match client
                        .fetch_messages_around(&channel_id, &around_id, 50, &self_id)
                        .await
                    {
                        Ok(messages) => {
                            let has_more = messages.len() >= 50;
                            emit_clone(NetEvent::MessagesAroundLoaded {
                                op_id,
                                channel_id,
                                focus_message_id: around_id,
                                messages,
                                has_more_before: has_more,
                                has_more_after: true,
                            });
                        }
                        Err(e) => emit_clone(NetEvent::Error(e)),
                    }
                });
            }
            NetCommand::LoadPinnedMessages { op_id, channel_id } => {
                let Some(client) = rest.clone() else {
                    continue;
                };
                let self_id = pending_voice
                    .lock()
                    .ok()
                    .map(|pv| pv.self_user_id.clone())
                    .unwrap_or_default();
                let emit_clone = emit.clone();
                tokio::spawn(async move {
                    match client.fetch_pinned_messages(&channel_id, &self_id).await {
                        Ok(messages) => emit_clone(NetEvent::PinnedMessagesLoaded {
                            op_id,
                            channel_id,
                            messages,
                        }),
                        Err(e) => emit_clone(NetEvent::Error(e)),
                    }
                });
            }
            NetCommand::PinMessage {
                channel_id,
                message_id,
                pin,
            } => {
                let Some(client) = rest.clone() else {
                    continue;
                };
                let emit_clone = emit.clone();
                tokio::spawn(async move {
                    match client.set_message_pinned(&channel_id, &message_id, pin).await {
                        Ok(()) => emit_clone(NetEvent::ChannelPinsUpdated { channel_id }),
                        Err(e) => emit_clone(NetEvent::Error(e)),
                    }
                });
            }
            NetCommand::SearchMessages {
                op_id,
                guild_id,
                channel_id,
                query,
            } => {
                let Some(client) = rest.clone() else {
                    continue;
                };
                let self_id = pending_voice
                    .lock()
                    .ok()
                    .map(|pv| pv.self_user_id.clone())
                    .unwrap_or_default();
                let emit_clone = emit.clone();
                tokio::spawn(async move {
                    match client
                        .search_messages(guild_id.as_deref(), &channel_id, &query, &self_id)
                        .await
                    {
                        Ok((total_results, messages)) => emit_clone(NetEvent::SearchResultsLoaded {
                            op_id,
                            channel_id,
                            query,
                            total_results,
                            messages,
                        }),
                        Err(e) => emit_clone(NetEvent::Error(e)),
                    }
                });
            }
            NetCommand::SetPresence {
                status,
                custom_status,
            } => {
                let validated_custom = match validate_custom_status(&custom_status) {
                    Ok(s) => s,
                    Err(e) => {
                        emit(NetEvent::Error(e));
                        continue;
                    }
                };
                preferred_status = status;
                preferred_custom_status = validated_custom.clone();
                let now = Instant::now();
                // Debounce Op 3 presence updates to stay safely under Gateway rate limits.
                if last_presence_sent
                    .is_some_and(|prev| now.duration_since(prev) < Duration::from_secs(2))
                {
                    continue;
                }
                last_presence_sent = Some(now);
                if let Some(ref out_tx) = gw_outbound {
                    let op3 = serde_json::json!({
                        "op": 3,
                        "d": gateway::build_presence_d(status, &validated_custom),
                    });
                    let _ = out_tx.try_send(op3);
                }
            }
            NetCommand::SetAudioDevices {
                input_device,
                output_device,
            } => {
                if mic_test_session.is_some() {
                    stop_mic_test(&mut mic_test_session, &mut mic_meter_stop, &emit);
                    start_mic_test_session(
                        input_device.as_deref(),
                        false,
                        &audio_controls,
                        &mut mic_test_session,
                        &mut mic_meter_stop,
                        &emit,
                    );
                }
                let _ = audio_devices_tx.send((input_device, output_device));
            }
            NetCommand::SetAudioTuning {
                output_gain,
                mic_gain,
                noise_gate,
            } => {
                audio_controls.set_tuning(output_gain, mic_gain, noise_gate);
            }
            NetCommand::StartMicTest { input_device } => {
                stop_mic_test(&mut mic_test_session, &mut mic_meter_stop, &emit);
                let in_call = pending_voice
                    .lock()
                    .ok()
                    .is_some_and(|pv| !pv.channel_id.is_empty());
                start_mic_test_session(
                    input_device.as_deref(),
                    in_call,
                    &audio_controls,
                    &mut mic_test_session,
                    &mut mic_meter_stop,
                    &emit,
                );
            }
            NetCommand::StopMicTest => {
                stop_mic_test(&mut mic_test_session, &mut mic_meter_stop, &emit);
            }
            NetCommand::MarkGuildRead { channels } => {
                let Some(client) = rest.clone() else {
                    continue;
                };
                let emit_clone = emit.clone();
                tokio::spawn(async move {
                    let channel_ids: Vec<String> =
                        channels.iter().map(|(cid, _)| cid.clone()).collect();
                    match client.mark_guild_read(&channels).await {
                        Ok(()) => emit_clone(NetEvent::GuildMarkedRead { channel_ids }),
                        Err(e) => emit_clone(NetEvent::Error(e)),
                    }
                });
            }
            NetCommand::SetGuildMuted { guild_id, muted } => {
                let Some(client) = rest.clone() else {
                    continue;
                };
                let emit_clone = emit.clone();
                tokio::spawn(async move {
                    match client.set_guild_muted(&guild_id, muted).await {
                        Ok(()) => emit_clone(NetEvent::GuildMutedUpdated { guild_id, muted }),
                        Err(e) => emit_clone(NetEvent::Error(e)),
                    }
                });
            }
            NetCommand::SetChannelMuted {
                guild_id,
                channel_id,
                muted,
            } => {
                let Some(client) = rest.clone() else {
                    continue;
                };
                let emit_clone = emit.clone();
                tokio::spawn(async move {
                    match client.set_channel_muted(&guild_id, &channel_id, muted).await {
                        Ok(()) => emit_clone(NetEvent::ChannelMutedUpdated {
                            guild_id,
                            channel_id,
                            muted,
                        }),
                        Err(e) => emit_clone(NetEvent::Error(e)),
                    }
                });
            }
            NetCommand::CreateThreadFromMessage {
                channel_id,
                message_id,
                name,
            } => {
                let Some(client) = rest.clone() else {
                    continue;
                };
                let emit_clone = emit.clone();
                tokio::spawn(async move {
                    match client
                        .create_thread_from_message(&channel_id, &message_id, &name)
                        .await
                    {
                        Ok(thread) => {
                            // UI resolves the parent guild from `thread.parent_id` when Gateway hasn't emitted yet.
                            emit_clone(NetEvent::ThreadCreated {
                                guild_id: String::new(),
                                thread,
                            });
                        }
                        Err(e) => emit_clone(NetEvent::Error(e)),
                    }
                });
            }
            NetCommand::UpdateRelationship { user_id, action } => {
                let Some(client) = rest.clone() else {
                    continue;
                };
                let emit_clone = emit.clone();
                tokio::spawn(async move {
                    let res = match action {
                        RelationshipAction::SendRequest { username } => {
                            client.send_friend_request(&username).await
                        }
                        RelationshipAction::Accept => {
                            let Some(uid) = user_id else {
                                emit_clone(NetEvent::Error("Thiếu User ID.".to_string()));
                                return;
                            };
                            client.accept_friend_request(&uid).await
                        }
                        RelationshipAction::Block => {
                            let Some(uid) = user_id else {
                                emit_clone(NetEvent::Error("Thiếu User ID.".to_string()));
                                return;
                            };
                            client.block_user(&uid).await
                        }
                        RelationshipAction::RemoveOrDecline => {
                            let Some(uid) = user_id else {
                                emit_clone(NetEvent::Error("Thiếu User ID.".to_string()));
                                return;
                            };
                            client.remove_relationship(&uid).await
                        }
                    };
                    if let Err(e) = res {
                        emit_clone(NetEvent::Error(e));
                    }
                });
            }
            NetCommand::CreateGroupDm {
                recipient_ids,
                name,
            } => {
                let Some(client) = rest.clone() else {
                    continue;
                };
                let emit_clone = emit.clone();
                tokio::spawn(async move {
                    match client
                        .create_group_dm(&recipient_ids, name.as_deref())
                        .await
                    {
                        Ok(ch) => emit_clone(NetEvent::DmChannelOpened(ch)),
                        Err(e) => emit_clone(NetEvent::Error(e)),
                    }
                });
            }
            NetCommand::FetchUserProfile {
                op_id,
                guild_id,
                user_id,
            } => {
                let Some(client) = rest.clone() else {
                    continue;
                };
                let emit_clone = emit.clone();
                tokio::spawn(async move {
                    let bio = client
                        .fetch_user_profile_bio(&user_id, guild_id.as_deref())
                        .await;
                    emit_clone(NetEvent::UserProfileLoaded {
                        op_id,
                        profile: UserProfileSummary {
                            user_id,
                            username: String::new(),
                            bio,
                            custom_status: None,
                            roles: Vec::<GuildRole>::new(),
                            relationship: None,
                            status: PresenceStatus::Unknown,
                        },
                    });
                });
            }
            NetCommand::OpenDmWithUser { user_id } => {
                let Some(client) = rest.clone() else {
                    continue;
                };
                let emit_clone = emit.clone();
                tokio::spawn(async move {
                    match client.open_dm_channel(&user_id).await {
                        Ok(ch) => emit_clone(NetEvent::DmChannelOpened(ch)),
                        Err(e) => emit_clone(NetEvent::Error(e)),
                    }
                });
            }
            NetCommand::CheckForUpdates { manual } => {
                // Guard against overlapping check/download operations on double-clicks (S7).
                if update_busy
                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                    .is_err()
                {
                    continue;
                }
                let client = updater_client.clone();
                let busy = Arc::clone(&update_busy);
                let emit_clone = emit.clone();
                tokio::spawn(async move {
                    let result = updater::check_latest_release(
                        &client,
                        GITHUB_LATEST_RELEASE_API,
                        CURRENT_VERSION,
                    )
                    .await;
                    busy.store(false, Ordering::Release);
                    match result {
                        Ok(Some(info)) => emit_clone(NetEvent::UpdateAvailable(info)),
                        Ok(None) => emit_clone(NetEvent::UpdateUpToDate { manual }),
                        Err(message) => emit_clone(NetEvent::UpdateError { manual, message }),
                    }
                });
            }
            NetCommand::InstallUpdate(info) => {
                if update_busy
                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                    .is_err()
                {
                    continue;
                }
                let Ok(target_exe) = std::env::current_exe() else {
                    update_busy.store(false, Ordering::Release);
                    emit(NetEvent::UpdateError {
                        manual: true,
                        message: "Không xác định được đường dẫn discord-lite.exe đang chạy."
                            .to_string(),
                    });
                    continue;
                };
                let client = updater_client.clone();
                let busy = Arc::clone(&update_busy);
                let emit_clone = emit.clone();
                tokio::spawn(async move {
                    let progress_emit = emit_clone.clone();
                    let staged = match updater::download_and_stage_update(
                        &client,
                        &info,
                        &target_exe,
                        move |pct| progress_emit(NetEvent::UpdateDownloadProgress(pct)),
                    )
                    .await
                    {
                        Ok(path) => path,
                        Err(message) => {
                            busy.store(false, Ordering::Release);
                            emit_clone(NetEvent::UpdateError {
                                manual: true,
                                message,
                            });
                            return;
                        }
                    };

                    let extra_args: Vec<std::ffi::OsString> =
                        std::env::args_os().skip(1).collect();
                    let res = tokio::task::spawn_blocking(move || {
                        updater::apply_staged_update_and_spawn(&staged, &target_exe, &extra_args)
                    })
                    .await;
                    busy.store(false, Ordering::Release);

                    match res {
                        Ok(Ok(())) => emit_clone(NetEvent::UpdateRestarting),
                        Ok(Err(message)) => emit_clone(NetEvent::UpdateError {
                            manual: true,
                            message,
                        }),
                        Err(e) => emit_clone(NetEvent::UpdateError {
                            manual: true,
                            message: format!("Lỗi tác vụ cài đặt cập nhật: {e}"),
                        }),
                    }
                });
            }
        }
    }

    // Ensure all background WebSocket, voice, and stream sessions shut down cleanly on close.
    if let Ok(mut ss) = stream_shutdown.lock()
        && let Some(tx) = ss.take()
    {
        let _ = tx.send(true);
    }
    if let Ok(mut vs) = voice_shutdown.lock()
        && let Some(tx) = vs.take()
    {
        let _ = tx.send(true);
    }
    if let Some(tx) = qr_shutdown.take() {
        let _ = tx.send(true);
    }
    if let Some(tx) = gw_shutdown.take() {
        let _ = tx.send(true);
    }
}

/// Sends an updated `Op 4 VOICE_STATE_UPDATE` when toggling Mute/Deafen during an active call.
fn send_voice_state_flags(
    gw_outbound: &Option<tokio_mpsc::Sender<serde_json::Value>>,
    pending_voice: &Mutex<PendingVoice>,
    muted: &AtomicBool,
    deafened: &AtomicBool,
) {
    let Some(out_tx) = gw_outbound.as_ref() else {
        return;
    };
    let Ok(pv) = pending_voice.lock() else {
        return;
    };
    if pv.channel_id.is_empty() {
        return;
    }
    let op4 = serde_json::json!({
        "op": 4,
        "d": {
            "guild_id": pv.guild_id,
            "channel_id": pv.channel_id,
            "self_mute": muted.load(Ordering::Relaxed),
            "self_deaf": deafened.load(Ordering::Relaxed),
            "self_video": false
        }
    });
    let _ = out_tx.try_send(op4);
}

/// Stops any active live microphone test stream and RMS meter ticker cleanly.
fn stop_mic_test(
    session: &mut Option<MicTestSession>,
    meter_stop: &mut Option<watch::Sender<bool>>,
    emit: &impl Fn(NetEvent),
) {
    if let Some(tx) = meter_stop.take() {
        let _ = tx.send(true);
    }
    *session = None;
    emit(NetEvent::MicTestLevel(0.0));
}

/// Starts the Settings live RMS meter; opens a temporary WASAPI capture stream only when idle
/// (`in_call == false`) so an active voice call's microphone stream is never duplicated.
fn start_mic_test_session<F>(
    input_device: Option<&str>,
    in_call: bool,
    controls: &Arc<AudioControls>,
    session: &mut Option<MicTestSession>,
    meter_stop: &mut Option<watch::Sender<bool>>,
    emit: &F,
) where
    F: Fn(NetEvent) + Clone + Send + Sync + 'static,
{
    if !in_call {
        match MicTestSession::start(input_device, Arc::clone(controls)) {
            Ok(s) => *session = Some(s),
            Err(e) => {
                emit(NetEvent::Error(format!("Không mở được Micro để thử: {e}")));
                return;
            }
        }
    }

    let (stop_tx, mut stop_rx) = watch::channel(false);
    *meter_stop = Some(stop_tx);
    let ctrls = Arc::clone(controls);
    let emit_clone = emit.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_millis(60));
        loop {
            tokio::select! {
                _ = stop_rx.changed() => {
                    if *stop_rx.borrow() {
                        return;
                    }
                }
                _ = tick.tick() => {
                    emit_clone(NetEvent::MicTestLevel(ctrls.latest_mic_rms()));
                }
            }
        }
    });
}

/// Pairs `VOICE_STATE_UPDATE` / `VOICE_SERVER_UPDATE` (for voice calls) and
/// `STREAM_CREATE` / `STREAM_SERVER_UPDATE` (for Go Live screen sharing).
#[allow(clippy::too_many_arguments)]
fn handle_voice_signal<F>(
    sig: GatewayVoiceSignal,
    pending_voice: &Mutex<PendingVoice>,
    active_voice_seq: &Arc<AtomicU64>,
    voice_shutdown: &Mutex<Option<watch::Sender<bool>>>,
    stream_shutdown: &Mutex<Option<watch::Sender<bool>>>,
    muted: &Arc<AtomicBool>,
    deafened: &Arc<AtomicBool>,
    audio_controls: &Arc<AudioControls>,
    audio_devices_rx: &watch::Receiver<(Option<String>, Option<String>)>,
    emit: F,
) where
    F: Fn(NetEvent) + Send + Sync + 'static,
{
    let mut emit_unlaunched_disconnect = false;
    let (maybe_voice, maybe_stream) = {
        let Ok(mut pv) = pending_voice.lock() else {
            return;
        };
        if pv.channel_id.is_empty() {
            return;
        }
        match sig {
            GatewayVoiceSignal::StateUpdate {
                user_id,
                session_id,
                channel_id,
            } => {
                if user_id != pv.self_user_id {
                    return;
                }
                if channel_id.is_none() {
                    active_voice_seq.fetch_add(1, Ordering::AcqRel);
                    let was_launched = pv.launched;
                    if let Ok(mut ss) = stream_shutdown.lock()
                        && let Some(tx) = ss.take()
                    {
                        let _ = tx.send(true);
                    }
                    if let Ok(mut vs) = voice_shutdown.lock()
                        && let Some(tx) = vs.take()
                    {
                        let _ = tx.send(true);
                    }
                    pv.channel_id.clear();
                    pv.launched = false;
                    pv.stream_launched = false;
                    emit_unlaunched_disconnect = !was_launched;
                } else {
                    pv.session_id = Some(session_id);
                }
            }
            GatewayVoiceSignal::ServerUpdate {
                guild_id,
                channel_id,
                token,
                endpoint,
            } => {
                let matches_guild = guild_id.is_some() && guild_id == pv.guild_id;
                let matches_dm = channel_id.as_deref() == Some(pv.channel_id.as_str());
                if !matches_guild && !matches_dm {
                    return;
                }
                pv.token = Some(token);
                pv.endpoint = endpoint;
            }
            GatewayVoiceSignal::StreamCreate {
                stream_key,
                rtc_server_id,
                rtc_channel_id,
            } => {
                if !stream_key.ends_with(&pv.self_user_id) {
                    return;
                }
                pv.stream_key = Some(stream_key);
                pv.stream_rtc_server_id = Some(rtc_server_id);
                pv.stream_rtc_channel_id = Some(rtc_channel_id);
            }
            GatewayVoiceSignal::StreamServerUpdate {
                stream_key,
                token,
                endpoint,
            } => {
                if !stream_key.ends_with(&pv.self_user_id) {
                    return;
                }
                pv.stream_key = Some(stream_key);
                pv.stream_token = Some(token);
                pv.stream_endpoint = endpoint;
            }
        }

        let voice_params = if !emit_unlaunched_disconnect
            && !pv.launched
            && let (Some(session_id), Some(token), Some(endpoint)) = (
                pv.session_id.clone(),
                pv.token.clone(),
                pv.endpoint.clone(),
            ) {
            pv.launched = true;
            let server_id = pv
                .guild_id
                .clone()
                .unwrap_or_else(|| pv.channel_id.clone());
            Some((
                pv.voice_seq,
                VoiceConnectParams {
                    server_id,
                    channel_id: pv.channel_id.clone(),
                    channel_name: pv.channel_name.clone(),
                    user_id: pv.self_user_id.clone(),
                    session_id,
                    token,
                    endpoint,
                },
            ))
        } else {
            None
        };

        let stream_params = if !pv.stream_launched
            && let (
                Some(session_id),
                Some(rtc_server_id),
                Some(rtc_channel_id),
                Some(token),
                Some(endpoint),
            ) = (
                pv.session_id.clone(),
                pv.stream_rtc_server_id.clone(),
                pv.stream_rtc_channel_id.clone(),
                pv.stream_token.clone(),
                pv.stream_endpoint.clone(),
            ) {
            pv.stream_launched = true;
            Some(ScreenShareParams {
                rtc_server_id,
                rtc_channel_id,
                user_id: pv.self_user_id.clone(),
                session_id,
                token,
                endpoint,
                quality: pv.stream_quality,
            })
        } else {
            None
        };

        (voice_params, stream_params)
    };

    if emit_unlaunched_disconnect {
        emit(NetEvent::VoiceDisconnected(None));
        return;
    }

    if let Some((session_seq, params)) = maybe_voice {
        let (stop_tx, stop_rx) = watch::channel(false);
        if let Ok(mut vs) = voice_shutdown.lock() {
            if let Some(prev) = vs.take() {
                let _ = prev.send(true);
            }
            *vs = Some(stop_tx);
        }
        let m = Arc::clone(muted);
        let d = Arc::clone(deafened);
        let ctrls = Arc::clone(audio_controls);
        let dev_rx = audio_devices_rx.clone();
        let seq_guard = Arc::clone(active_voice_seq);
        let scoped_emit = move |ev: NetEvent| {
            // Drop stale voice session events if the user already switched channels or hung up.
            if matches!(
                ev,
                NetEvent::VoiceStatus { .. }
                    | NetEvent::VoiceDisconnected(_)
                    | NetEvent::VoiceSpeaking { .. }
            ) && seq_guard.load(Ordering::Acquire) != session_seq
            {
                return;
            }
            emit(ev);
        };
        tokio::spawn(async move {
            voice::run_voice_session(params, m, d, ctrls, dev_rx, stop_rx, scoped_emit).await;
        });
    } else if let Some(s_params) = maybe_stream {
        let (stop_tx, stop_rx) = watch::channel(false);
        if let Ok(mut ss) = stream_shutdown.lock() {
            if let Some(prev) = ss.take() {
                let _ = prev.send(true);
            }
            *ss = Some(stop_tx);
        }
        tokio::spawn(async move {
            screen_share::run_screen_share(s_params, stop_rx, emit).await;
        });
    }
}
