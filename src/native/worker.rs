use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;

use eframe::egui;
use tokio::sync::{mpsc as tokio_mpsc, watch};

use crate::auth_popup;
use crate::dpapi;
use crate::gateway;
use crate::models::{GatewayVoiceSignal, NetCommand, NetEvent, is_valid_snowflake, validate_token};
use crate::remote_auth;
use crate::rest::{self, DiscordRest, LoginOutcome};
use crate::screen_share::{self, ScreenShareParams};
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
    /// On startup, automatically restores any DPAPI-encrypted saved session; if none exists,
    /// starts a Discord Remote Auth v2 QR session immediately for the login screen.
    pub fn spawn(ctx: egui::Context) -> Self {
        let (cmd_tx, cmd_rx) = tokio_mpsc::channel::<NetCommand>(64);
        let (event_tx, event_rx) = mpsc::channel::<NetEvent>();
        let internal_tx = cmd_tx.clone();

        thread::Builder::new()
            .name("discord-native-worker".to_string())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build();

                match rt {
                    Ok(runtime) => runtime.block_on(worker_loop(cmd_rx, internal_tx, event_tx, ctx)),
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
    stream_launched: bool,
}

/// Main async command dispatcher running inside the background `tokio` runtime.
async fn worker_loop(
    mut cmd_rx: tokio_mpsc::Receiver<NetCommand>,
    internal_tx: tokio_mpsc::Sender<NetCommand>,
    event_tx: Sender<NetEvent>,
    ctx: egui::Context,
) {
    let mut rest: Option<DiscordRest> = None;
    let mut gw_shutdown: Option<watch::Sender<bool>> = None;
    let mut gw_outbound: Option<tokio_mpsc::Sender<serde_json::Value>> = None;
    let mut qr_shutdown: Option<watch::Sender<bool>> = None;
    let voice_shutdown: Arc<Mutex<Option<watch::Sender<bool>>>> = Arc::new(Mutex::new(None));
    let stream_shutdown: Arc<Mutex<Option<watch::Sender<bool>>>> = Arc::new(Mutex::new(None));
    let pending_voice: Arc<Mutex<PendingVoice>> = Arc::new(Mutex::new(PendingVoice::default()));
    let voice_muted = Arc::new(AtomicBool::new(false));
    let voice_deafened = Arc::new(AtomicBool::new(false));

    let emit = move |ev: NetEvent| {
        let _ = event_tx.send(ev);
        ctx.request_repaint();
    };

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
                let vs_signal = Arc::clone(&voice_shutdown);
                let ss_signal = Arc::clone(&stream_shutdown);
                let muted_signal = Arc::clone(&voice_muted);
                let deaf_signal = Arc::clone(&voice_deafened);

                tokio::spawn(async move {
                    gateway::run_gateway(
                        clean_token,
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
                                &vs_signal,
                                &ss_signal,
                                &muted_signal,
                                &deaf_signal,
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
            NetCommand::OpenAuthPopup => {
                let emit_clone = emit.clone();
                let tx_clone = internal_tx.clone();
                emit(NetEvent::Status(
                    "Đang mở cửa sổ đăng nhập Discord (hCaptcha)...".to_string(),
                ));

                tokio::spawn(async move {
                    let res = tokio::task::spawn_blocking(|| -> Result<Option<String>, String> {
                        let exe = std::env::current_exe()
                            .map_err(|e| format!("Không tìm thấy file thực thi: {e}"))?;
                        let output = std::process::Command::new(exe)
                            .arg("--auth-popup")
                            .stdout(std::process::Stdio::piped())
                            .stderr(std::process::Stdio::null())
                            .output()
                            .map_err(|e| format!("Không mở được cửa sổ đăng nhập tạm: {e}"))?;

                        let stdout = String::from_utf8_lossy(&output.stdout);
                        for line in stdout.lines() {
                            if let Some(tok) = line.strip_prefix(auth_popup::AUTH_TOKEN_PREFIX) {
                                let clean = tok.trim();
                                if !clean.is_empty() {
                                    return Ok(Some(clean.to_string()));
                                }
                            }
                        }
                        Ok(None)
                    })
                    .await;

                    match res {
                        Ok(Ok(Some(token))) => {
                            let _ = tx_clone.try_send(NetCommand::Connect { token });
                        }
                        Ok(Ok(None)) => {
                            emit_clone(NetEvent::Disconnected(
                                "Cửa sổ đăng nhập đã đóng trước khi hoàn tất.".to_string(),
                            ));
                        }
                        Ok(Err(e)) => emit_clone(NetEvent::Disconnected(e)),
                        Err(e) => emit_clone(NetEvent::Disconnected(format!(
                            "Lỗi luồng đăng nhập tạm: {e}"
                        ))),
                    }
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

                // Stop any existing voice call before joining a new channel.
                if let Ok(mut vs) = voice_shutdown.lock()
                    && let Some(tx) = vs.take()
                {
                    let _ = tx.send(true);
                }

                if let Ok(mut pv) = pending_voice.lock() {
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
            }
            NetCommand::LeaveVoice => {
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
            NetCommand::StartScreenShare => {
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
            NetCommand::LoadMessages { channel_id } => {
                let Some(client) = rest.clone() else {
                    continue;
                };
                let emit_clone = emit.clone();
                tokio::spawn(async move {
                    match client.fetch_messages(&channel_id, 50).await {
                        Ok(messages) => {
                            emit_clone(NetEvent::MessagesLoaded {
                                channel_id,
                                messages,
                            });
                        }
                        Err(e) => emit_clone(NetEvent::Error(e)),
                    }
                });
            }
            NetCommand::SendMessage {
                channel_id,
                content,
            } => {
                let Some(client) = rest.clone() else {
                    emit(NetEvent::Error("Chưa kết nối tới Discord.".to_string()));
                    continue;
                };
                let emit_clone = emit.clone();
                tokio::spawn(async move {
                    match client.send_message(&channel_id, &content).await {
                        Ok(()) => emit_clone(NetEvent::MessageSent { channel_id }),
                        Err(e) => emit_clone(NetEvent::Error(e)),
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

/// Pairs `VOICE_STATE_UPDATE` / `VOICE_SERVER_UPDATE` (for voice calls) and
/// `STREAM_CREATE` / `STREAM_SERVER_UPDATE` (for Go Live screen sharing).
fn handle_voice_signal<F>(
    sig: GatewayVoiceSignal,
    pending_voice: &Mutex<PendingVoice>,
    voice_shutdown: &Mutex<Option<watch::Sender<bool>>>,
    stream_shutdown: &Mutex<Option<watch::Sender<bool>>>,
    muted: &Arc<AtomicBool>,
    deafened: &Arc<AtomicBool>,
    emit: F,
) where
    F: Fn(NetEvent) + Send + Sync + 'static,
{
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
                    return;
                }
                pv.session_id = Some(session_id);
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

        let voice_params = if !pv.launched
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
            Some(VoiceConnectParams {
                server_id,
                channel_id: pv.channel_id.clone(),
                channel_name: pv.channel_name.clone(),
                user_id: pv.self_user_id.clone(),
                session_id,
                token,
                endpoint,
            })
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
            })
        } else {
            None
        };

        (voice_params, stream_params)
    };

    if let Some(params) = maybe_voice {
        let (stop_tx, stop_rx) = watch::channel(false);
        if let Ok(mut vs) = voice_shutdown.lock() {
            if let Some(prev) = vs.take() {
                let _ = prev.send(true);
            }
            *vs = Some(stop_tx);
        }
        let m = Arc::clone(muted);
        let d = Arc::clone(deafened);
        tokio::spawn(async move {
            voice::run_voice_session(params, m, d, stop_rx, emit).await;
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
