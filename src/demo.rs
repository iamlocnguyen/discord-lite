use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use eframe::egui;
use tokio::sync::{mpsc as tokio_mpsc, watch};

use crate::audio::{AudioControls, MicTestSession};

use crate::models::{
    AttachmentInfo, ChannelReadState, ChannelSummary, ChatMessage, EmbedSummary, EmojiKey,
    FriendInfo, GuildRole, GuildSummary, MAX_MESSAGE_LEN, MAX_UPLOAD_BYTES, MemberInfo,
    MessagePatch, MessageReaction, MessageReplyPreview, NetCommand, NetEvent, PresenceStatus,
    RelationshipAction, RelationshipType, TypingNotice, UserProfileSummary, VoiceParticipant,
    guild_initials, sanitize_filename, validate_custom_status, validate_friend_username,
    validate_thread_name,
};

const DEMO_SELF_ID: &str = "100000000000000001";
const DEMO_SELF_NAME: &str = "BanThanDemo";
const DEMO_GUILD_ID: &str = "200000000000000001";
const DEMO_GUILD_2_ID: &str = "200000000000000002";
const DEMO_CH_GENERAL: &str = "300000000000000001";
const DEMO_CH_DEV: &str = "300000000000000002";
const DEMO_CH_VOICE: &str = "300000000000000003";
const DEMO_CH_LAB: &str = "300000000000000004";
const DEMO_TH_RUST: &str = "350000000000000001";
const DEMO_DM_ALICE: &str = "400000000000000001";
const DEMO_DM_HOANG: &str = "400000000000000002";

/// Encodes a Discord-epoch snowflake ID from milliseconds offset so date dividers & 5-min grouping work in `--demo`.
const fn demo_snowflake(unix_ms: u64, seq: u64) -> u64 {
    const DISCORD_EPOCH_MS: u64 = 1_420_070_400_000;
    ((unix_ms.saturating_sub(DISCORD_EPOCH_MS)) << 22) | (seq & 0x3FFFFF)
}

/// Runs an offline in-memory simulation when `discord-lite.exe --demo` is launched.
///
/// Never reads DPAPI tokens and never opens network sockets, allowing safe live-GUI
/// testing of Reply, Edit, Delete, Reactions, Upload, Pagination, and S1-S11 error paths.
pub async fn run_demo_worker(
    mut cmd_rx: tokio_mpsc::Receiver<NetCommand>,
    emit: impl Fn(NetEvent) + Clone + Send + Sync + 'static,
) {
    let mut store = DemoStore::new();
    let audio_controls = Arc::new(AudioControls::new());
    let mut mic_test: Option<MicTestSession> = None;
    let mut mic_stop: Option<watch::Sender<bool>> = None;
    store.emit_initial_snapshot(&emit);

    while let Some(cmd) = cmd_rx.recv().await {
        match cmd {
            NetCommand::LoadMessages { op_id, channel_id } => {
                let msgs = store.latest(&channel_id, 50);
                emit(NetEvent::MessagesLoaded {
                    op_id,
                    channel_id,
                    messages: msgs,
                });
            }
            NetCommand::LoadOlderMessages {
                op_id,
                channel_id,
                before_id,
            } => {
                let (msgs, has_more) = store.older(&channel_id, &before_id, 50);
                emit(NetEvent::OlderMessagesLoaded {
                    op_id,
                    channel_id,
                    messages: msgs,
                    has_more,
                });
            }
            NetCommand::SendMessage {
                op_id,
                channel_id,
                content,
                reply_to_message_id,
                attachment_paths,
            } => {
                if content.contains("__send_err__") {
                    emit(NetEvent::SendMessageFailed {
                        op_id,
                        channel_id,
                        error: "Mô phỏng lỗi gửi tin (Demo __send_err__).".to_string(),
                    });
                } else if let Err(err) = store.send(
                    &channel_id,
                    &content,
                    reply_to_message_id.as_deref(),
                    &attachment_paths,
                    &emit,
                ) {
                    emit(NetEvent::SendMessageFailed {
                        op_id,
                        channel_id,
                        error: err,
                    });
                } else {
                    emit(NetEvent::MessageSent { op_id, channel_id });
                }
            }
            NetCommand::EditMessage {
                channel_id,
                message_id,
                content,
            } => {
                if let Err(err) = store.edit(&channel_id, &message_id, &content, &emit) {
                    emit(NetEvent::Error(err));
                }
            }
            NetCommand::DeleteMessage {
                channel_id,
                message_id,
            } => {
                if let Err(err) = store.delete(&channel_id, &message_id, &emit) {
                    emit(NetEvent::Error(err));
                }
            }
            NetCommand::ToggleReaction {
                channel_id,
                message_id,
                emoji,
                add,
            } => {
                store.toggle_reaction(&channel_id, &message_id, emoji, add, &emit);
            }
            NetCommand::SendTyping { channel_id } => {
                emit(NetEvent::TypingStarted(TypingNotice {
                    channel_id,
                    user_id: "100000000000000002".to_string(),
                    username: "MinhAnh".to_string(),
                }));
            }
            NetCommand::AckMessage {
                channel_id,
                message_id,
            } => {
                emit(NetEvent::ChannelAcked {
                    channel_id,
                    message_id,
                });
            }
            NetCommand::JoinVoice {
                guild_id,
                channel_id,
                channel_name,
            } => {
                // Stop any active Demo mic test before opening voice in case a user switches to call while testing.
                if let Some(tx) = mic_stop.take() {
                    let _ = tx.send(true);
                }
                drop(mic_test.take());
                emit(NetEvent::MicTestLevel(0.0));
                emit(NetEvent::VoiceStatus {
                    channel_name,
                    status: "Đã kết nối thoại (Demo)".to_string(),
                    dave_active: true,
                });
                emit(NetEvent::VoiceStateChanged {
                    user_id: DEMO_SELF_ID.to_string(),
                    username: DEMO_SELF_NAME.to_string(),
                    guild_id,
                    channel_id: Some(channel_id),
                    self_mute: false,
                    self_deaf: false,
                });
                emit(NetEvent::VoiceSpeaking {
                    user_id: "100000000000000003".to_string(),
                    speaking: true,
                });
            }
            NetCommand::LeaveVoice => {
                emit(NetEvent::VoiceSpeaking {
                    user_id: "100000000000000003".to_string(),
                    speaking: false,
                });
                emit(NetEvent::VoiceStateChanged {
                    user_id: DEMO_SELF_ID.to_string(),
                    username: DEMO_SELF_NAME.to_string(),
                    guild_id: Some(DEMO_GUILD_ID.to_string()),
                    channel_id: None,
                    self_mute: false,
                    self_deaf: false,
                });
                emit(NetEvent::VoiceDisconnected(None));
            }
            NetCommand::Logout => {
                emit(NetEvent::Disconnected("Đã đăng xuất (Demo).".to_string()));
            }
            NetCommand::Connect { .. } => {
                store.emit_initial_snapshot(&emit);
            }
            NetCommand::LoadMessagesAround {
                op_id,
                channel_id,
                around_id,
            } => {
                let (msgs, before, after) = store.around(&channel_id, &around_id, 50);
                emit(NetEvent::MessagesAroundLoaded {
                    op_id,
                    channel_id,
                    focus_message_id: around_id,
                    messages: msgs,
                    has_more_before: before,
                    has_more_after: after,
                });
            }
            NetCommand::LoadPinnedMessages { op_id, channel_id } => {
                emit(NetEvent::PinnedMessagesLoaded {
                    op_id,
                    channel_id: channel_id.clone(),
                    messages: store.pinned(&channel_id),
                });
            }
            NetCommand::PinMessage {
                channel_id,
                message_id,
                pin,
            } => {
                if let Err(err) = store.set_pinned(&channel_id, &message_id, pin, &emit) {
                    emit(NetEvent::Error(err));
                }
            }
            NetCommand::SearchMessages {
                op_id,
                channel_id,
                query,
                ..
            } => {
                let q = query.trim();
                if q == "__202__" {
                    emit(NetEvent::Error(
                        "Discord đang lập chỉ mục tìm kiếm (HTTP 202). Vui lòng thử lại sau vài giây."
                            .to_string(),
                    ));
                    continue;
                }
                if q.is_empty() {
                    emit(NetEvent::Error(
                        "Từ khoá tìm kiếm không được để trống.".to_string(),
                    ));
                    continue;
                }
                let hits = store.search(&channel_id, q);
                emit(NetEvent::SearchResultsLoaded {
                    op_id,
                    channel_id,
                    query,
                    total_results: hits.len() as u32,
                    messages: hits,
                });
            }
            NetCommand::SetPresence {
                status,
                custom_status,
            } => {
                match validate_custom_status(&custom_status) {
                    Ok(clean) => {
                        emit(NetEvent::PresenceUpdated {
                            guild_id: Some(DEMO_GUILD_ID.to_string()),
                            member: MemberInfo {
                                user_id: DEMO_SELF_ID.to_string(),
                                username: DEMO_SELF_NAME.to_string(),
                                status,
                                role_ids: vec!["500000000000000001".to_string()],
                                custom_status: if clean.is_empty() { None } else { Some(clean) },
                            },
                        });
                    }
                    Err(e) => emit(NetEvent::Error(e)),
                }
            }
            NetCommand::SetAudioDevices { .. } => {}
            NetCommand::MarkGuildRead { channels } => {
                let channel_ids = channels.into_iter().map(|(cid, _)| cid).collect();
                emit(NetEvent::GuildMarkedRead { channel_ids });
            }
            NetCommand::SetGuildMuted { guild_id, muted } => {
                emit(NetEvent::GuildMutedUpdated { guild_id, muted });
            }
            NetCommand::SetChannelMuted {
                guild_id,
                channel_id,
                muted,
            } => {
                emit(NetEvent::ChannelMutedUpdated {
                    guild_id,
                    channel_id,
                    muted,
                });
            }
            NetCommand::CreateThreadFromMessage {
                channel_id,
                message_id,
                name,
            } => {
                match store.create_thread(&channel_id, &message_id, &name) {
                    Ok(thread) => emit(NetEvent::ThreadCreated {
                        guild_id: DEMO_GUILD_ID.to_string(),
                        thread,
                    }),
                    Err(e) => emit(NetEvent::Error(e)),
                }
            }
            NetCommand::UpdateRelationship { user_id, action } => {
                store.handle_relationship(user_id.as_deref(), action, &emit);
            }
            NetCommand::CreateGroupDm {
                recipient_ids,
                name,
            } => {
                if recipient_ids.is_empty() {
                    emit(NetEvent::Error(
                        "Hãy chọn ít nhất 1 người bạn để tạo nhóm DM.".to_string(),
                    ));
                    continue;
                }
                if recipient_ids.len() > 9 {
                    emit(NetEvent::Error(
                        "Nhóm DM Discord tối đa 9 người nhận.".to_string(),
                    ));
                    continue;
                }
                let id = store.alloc_id().to_string();
                let group_title = name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .unwrap_or_else(|| format!("Nhóm ({} người)", recipient_ids.len()));
                let sys_msg_id = store.alloc_id().to_string();
                store.messages.entry(id.clone()).or_insert_with(|| {
                    vec![ChatMessage {
                        id: sys_msg_id,
                        channel_id: id.clone(),
                        author_id: DEMO_SELF_ID.to_string(),
                        author_name: DEMO_SELF_NAME.to_string(),
                        content: format!("Đã tạo nhóm DM \"{group_title}\" (Demo)."),
                        timestamp: "12-13 19:30".to_string(),
                        timestamp_full: "13/12/2026 19:30".to_string(),
                        edited: false,
                        pinned: false,
                        is_system: true,
                        reply_to: None,
                        reactions: Vec::new(),
                        attachments: Vec::new(),
                        embeds: Vec::new(),
                        sticker_names: Vec::new(),
                        forwarded_snippet: None,
                        mentions_me: false,
                    }]
                });
                emit(NetEvent::DmChannelOpened(ChannelSummary {
                    id,
                    name: group_title,
                    topic: None,
                    parent_id: None,
                    position: 0,
                    is_voice: false,
                    is_category: false,
                    is_thread: false,
                    archived: false,
                    is_group_dm: true,
                }));
            }
            NetCommand::FetchUserProfile { op_id, user_id, .. } => {
                let bio = match user_id.as_str() {
                    DEMO_SELF_ID => Some("Đang xây dựng Discord Lite thuần Rust (0 WebView2).".to_string()),
                    "100000000000000002" => Some("Rustacean & UI/UX Reviewer.".to_string()),
                    "100000000000000003" => Some("Audio WASAPI + DAVE E2EE maintainer.".to_string()),
                    _ => Some("Thành viên cộng đồng Discord Lite Demo.".to_string()),
                };
                emit(NetEvent::UserProfileLoaded {
                    op_id,
                    profile: UserProfileSummary {
                        user_id,
                        username: String::new(),
                        bio,
                        custom_status: None,
                        roles: Vec::new(),
                        relationship: None,
                        status: PresenceStatus::Unknown,
                    },
                });
            }
            NetCommand::OpenDmWithUser { user_id } => {
                let name = match user_id.as_str() {
                    "100000000000000002" => "MinhAnh",
                    "100000000000000003" => "TuanDev",
                    "100000000000000004" => "HoangNam",
                    _ => "Bạn bè Demo",
                };
                let ch_id = if user_id == "100000000000000002" {
                    DEMO_DM_ALICE.to_string()
                } else {
                    DEMO_DM_HOANG.to_string()
                };
                emit(NetEvent::DmChannelOpened(ChannelSummary {
                    id: ch_id,
                    name: name.to_string(),
                    topic: None,
                    parent_id: None,
                    position: 0,
                    is_voice: false,
                    is_category: false,
                    is_thread: false,
                    archived: false,
                    is_group_dm: false,
                }));
            }
            NetCommand::SetAudioTuning {
                output_gain,
                mic_gain,
                noise_gate,
            } => {
                audio_controls.set_tuning(output_gain, mic_gain, noise_gate);
            }
            NetCommand::StartMicTest { input_device } => {
                if let Some(tx) = mic_stop.take() {
                    let _ = tx.send(true);
                }
                drop(mic_test.take());
                match MicTestSession::start(input_device.as_deref(), Arc::clone(&audio_controls)) {
                    Ok(s) => {
                        mic_test = Some(s);
                        let (stx, mut srx) = watch::channel(false);
                        mic_stop = Some(stx);
                        let ctrls = Arc::clone(&audio_controls);
                        let emit_c = emit.clone();
                        tokio::spawn(async move {
                            let mut tick = tokio::time::interval(Duration::from_millis(60));
                            loop {
                                tokio::select! {
                                    _ = srx.changed() => {
                                        if *srx.borrow() { return; }
                                    }
                                    _ = tick.tick() => {
                                        emit_c(NetEvent::MicTestLevel(ctrls.latest_mic_rms()));
                                    }
                                }
                            }
                        });
                    }
                    Err(e) => emit(NetEvent::Error(format!("Micro Demo: {e}"))),
                }
            }
            NetCommand::StopMicTest => {
                if let Some(tx) = mic_stop.take() {
                    let _ = tx.send(true);
                }
                drop(mic_test.take());
                emit(NetEvent::MicTestLevel(0.0));
            }
            NetCommand::DeclineDmCall { .. } => {}
            NetCommand::CheckForUpdates { manual } => {
                if manual {
                    emit(NetEvent::UpdateUpToDate { manual: true });
                }
            }
            NetCommand::InstallUpdate(_) => {
                emit(NetEvent::UpdateError {
                    manual: true,
                    message: "Chế độ Demo không hỗ trợ tự cập nhật.".to_string(),
                });
            }
            NetCommand::LoadChannels { .. }
            | NetCommand::LoginPassword { .. }
            | NetCommand::SubmitMfa { .. }
            | NetCommand::StartQrLogin
            | NetCommand::SetMute(_)
            | NetCommand::SetDeafen(_)
            | NetCommand::StartScreenShare { .. }
            | NetCommand::StopScreenShare => {}
        }
    }
    drop(mic_test);
}

struct DemoStore {
    next_id: u64,
    messages: HashMap<String, Vec<ChatMessage>>,
    friends: Vec<FriendInfo>,
}

impl DemoStore {
    fn new() -> Self {
        let mut messages: HashMap<String, Vec<ChatMessage>> = HashMap::new();
        let mut general = Vec::new();
        // Base timestamp: 2026-12-12 09:00 UTC in ms (~1797066000000) and Dec 13 (~1797152400000).
        let day1_ms: u64 = 1_797_066_000_000;
        let day2_ms: u64 = 1_797_152_400_000;

        for i in 1..=115u32 {
            // Put messages 1..=80 on Day 1, and 81..=115 on Day 2, grouped every ~40s for consecutive same-author rows.
            let is_day2 = i > 80;
            let base_ms = if is_day2 { day2_ms } else { day1_ms };
            let ts_ms = base_ms + (i as u64) * 35_000;
            let id = demo_snowflake(ts_ms, i as u64).to_string();

            // Alternate authors in pairs of 3 so Message Grouping is clearly visible!
            let block = (i - 1) / 3;
            let (author_id, author_name) = match block % 3 {
                0 => (DEMO_SELF_ID, DEMO_SELF_NAME),
                1 => ("100000000000000002", "MinhAnh"),
                _ => ("100000000000000003", "TuanDev"),
            };

            let (content, embeds, sticker_names, forwarded_snippet, pinned, is_system) = match i {
                115 => (
                    "Chào mừng đến **Discord Lite**! Hỗ trợ *in nghiêng*, __gạch dưới__, ~~gạch ngang~~, ||**spoiler lồng đậm**||, `inline code`, và [Discord](https://discord.com)."
                        .to_string(),
                    vec![EmbedSummary {
                        title: Some("Discord Lite — 100% Pure Rust".to_string()),
                        description: Some("Giao diện thuần Rust eframe/egui nhẹ chỉ ~86 MB RAM, không WebView2.".to_string()),
                        url: Some("https://discord.com".to_string()),
                        author_name: Some("Rust Desktop".to_string()),
                        footer_text: Some("Open Source Demo".to_string()),
                        color: Some(0x5865F2),
                    }],
                    Vec::new(),
                    None,
                    true,
                    false,
                ),
                114 => (
                    "> Trích dẫn: Mọi tin nhắn cùng tác giả trong 5 phút được gom nhóm tự động.\n```rust\nfn hello() { println!(\"100% Pure Rust!\"); }\n```"
                        .to_string(),
                    Vec::new(),
                    Vec::new(),
                    None,
                    false,
                    false,
                ),
                113 => (
                    "Nhắc nhẹ <@100000000000000001> xem thử kênh <#300000000000000002> và tính năng ghim 📌!".to_string(),
                    Vec::new(),
                    vec!["FerrisWave".to_string()],
                    Some("Tin nhắn được chuyển tiếp: Đừng quên kiểm tra phím mũi tên lên ↑ để sửa nhanh!".to_string()),
                    false,
                    false,
                ),
                110 => (
                    "📌 Đã ghim một tin nhắn vào kênh này.".to_string(),
                    Vec::new(),
                    Vec::new(),
                    None,
                    false,
                    true,
                ),
                _ => (
                    format!("Tin nhắn lịch sử số #{i} — kiểm tra tiếng Việt ă â ê ô ơ ư đ."),
                    Vec::new(),
                    Vec::new(),
                    None,
                    false,
                    false,
                ),
            };

            general.push(ChatMessage {
                id,
                channel_id: DEMO_CH_GENERAL.to_string(),
                author_id: author_id.to_string(),
                author_name: author_name.to_string(),
                content,
                timestamp: format!("{:02}-{:02} {:02}:{:02}", 12, if is_day2 { 13 } else { 12 }, 9 + (i / 60), i % 60),
                timestamp_full: format!("{:02}/12/2026 {:02}:{:02}", if is_day2 { 13 } else { 12 }, 9 + (i / 60), i % 60),
                edited: false,
                pinned,
                is_system,
                reply_to: None,
                reactions: if i == 115 {
                    vec![MessageReaction {
                        emoji: EmojiKey::unicode("🔥"),
                        count: 2,
                        me: false,
                    }]
                } else {
                    Vec::new()
                },
                attachments: Vec::new(),
                embeds,
                sticker_names,
                forwarded_snippet,
                mentions_me: i == 113,
            });
        }

        let dev = vec![
            ChatMessage {
                id: demo_snowflake(day2_ms + 4_100_000, 1).to_string(),
                channel_id: DEMO_CH_DEV.to_string(),
                author_id: "100000000000000003".to_string(),
                author_name: "TuanDev".to_string(),
                content: "Kênh này có tin nhắn chưa đọc và mention @BanThanDemo!".to_string(),
                timestamp: "12-13 17:45".to_string(),
                timestamp_full: "13/12/2026 17:45".to_string(),
                edited: false,
                pinned: true,
                is_system: false,
                reply_to: None,
                reactions: Vec::new(),
                attachments: vec![AttachmentInfo {
                    filename: "architecture.txt".to_string(),
                    url: "https://example.com/architecture.txt".to_string(),
                    size: 4096,
                }],
                embeds: Vec::new(),
                sticker_names: Vec::new(),
                forwarded_snippet: None,
                mentions_me: true,
            },
            ChatMessage {
                id: demo_snowflake(day2_ms + 4_120_000, 2).to_string(),
                channel_id: DEMO_CH_DEV.to_string(),
                author_id: "100000000000000003".to_string(),
                author_name: "TuanDev".to_string(),
                content: "Thử chuột phải lên tin nhắn để Ghim, Trả lời hoặc Chép nhé.".to_string(),
                timestamp: "12-13 17:45".to_string(),
                timestamp_full: "13/12/2026 17:45".to_string(),
                edited: false,
                pinned: false,
                is_system: false,
                reply_to: None,
                reactions: Vec::new(),
                attachments: Vec::new(),
                embeds: Vec::new(),
                sticker_names: Vec::new(),
                forwarded_snippet: None,
                mentions_me: false,
            },
        ];

        let lab = vec![ChatMessage {
            id: demo_snowflake(day2_ms + 4_200_000, 3).to_string(),
            channel_id: DEMO_CH_LAB.to_string(),
            author_id: "100000000000000004".to_string(),
            author_name: "HoangNam".to_string(),
            content: "Chào mừng sang máy chủ thứ 2! Kiểm tra badge chưa đọc trên rail trái.".to_string(),
            timestamp: "12-13 17:55".to_string(),
            timestamp_full: "13/12/2026 17:55".to_string(),
            edited: false,
            pinned: false,
            is_system: false,
            reply_to: None,
            reactions: Vec::new(),
            attachments: Vec::new(),
            embeds: Vec::new(),
            sticker_names: Vec::new(),
            forwarded_snippet: None,
            mentions_me: false,
        }];

        let dm = vec![ChatMessage {
            id: demo_snowflake(day2_ms + 4_150_000, 4).to_string(),
            channel_id: DEMO_DM_ALICE.to_string(),
            author_id: "100000000000000002".to_string(),
            author_name: "MinhAnh".to_string(),
            content: "Ê thử nút **Trả lời**, **Sửa**, **Xoá**, `Ctrl+K`, kéo-thả tệp vào cửa sổ và `↑` đi!".to_string(),
            timestamp: "12-13 17:50".to_string(),
            timestamp_full: "13/12/2026 17:50".to_string(),
            edited: false,
            pinned: false,
            is_system: false,
            reply_to: None,
            reactions: Vec::new(),
            attachments: Vec::new(),
            embeds: Vec::new(),
            sticker_names: Vec::new(),
            forwarded_snippet: None,
            mentions_me: false,
        }];

        let dm_hoang = vec![ChatMessage {
            id: demo_snowflake(day2_ms + 4_180_000, 5).to_string(),
            channel_id: DEMO_DM_HOANG.to_string(),
            author_id: "100000000000000004".to_string(),
            author_name: "HoangNam".to_string(),
            content: "Đã mở DM từ danh sách Bạn bè!".to_string(),
            timestamp: "12-13 17:52".to_string(),
            timestamp_full: "13/12/2026 17:52".to_string(),
            edited: false,
            pinned: false,
            is_system: false,
            reply_to: None,
            reactions: Vec::new(),
            attachments: Vec::new(),
            embeds: Vec::new(),
            sticker_names: Vec::new(),
            forwarded_snippet: None,
            mentions_me: false,
        }];

        let thread_msgs = vec![ChatMessage {
            id: demo_snowflake(day2_ms + 4_160_000, 6).to_string(),
            channel_id: DEMO_TH_RUST.to_string(),
            author_id: "100000000000000002".to_string(),
            author_name: "MinhAnh".to_string(),
            content: "Đây là Thread con của #trò-chuyện! Thử gửi trả lời trực tiếp trong Thread drawer bên phải nhé.".to_string(),
            timestamp: "12-13 17:51".to_string(),
            timestamp_full: "13/12/2026 17:51".to_string(),
            edited: false,
            pinned: false,
            is_system: false,
            reply_to: None,
            reactions: Vec::new(),
            attachments: Vec::new(),
            embeds: Vec::new(),
            sticker_names: Vec::new(),
            forwarded_snippet: None,
            mentions_me: false,
        }];

        messages.insert(DEMO_CH_GENERAL.to_string(), general);
        messages.insert(DEMO_CH_DEV.to_string(), dev);
        messages.insert(DEMO_CH_LAB.to_string(), lab);
        messages.insert(DEMO_TH_RUST.to_string(), thread_msgs);
        messages.insert(DEMO_DM_ALICE.to_string(), dm);
        messages.insert(DEMO_DM_HOANG.to_string(), dm_hoang);

        let friends = vec![
            FriendInfo {
                user_id: "100000000000000002".to_string(),
                username: "MinhAnh".to_string(),
                relationship: RelationshipType::Friend,
                status: PresenceStatus::Online,
                custom_status: Some("Đang review UI Discord Lite".to_string()),
            },
            FriendInfo {
                user_id: "100000000000000003".to_string(),
                username: "TuanDev".to_string(),
                relationship: RelationshipType::Friend,
                status: PresenceStatus::Dnd,
                custom_status: Some("Đang tối ưu Opus WASAPI".to_string()),
            },
            FriendInfo {
                user_id: "100000000000000004".to_string(),
                username: "HoangNam".to_string(),
                relationship: RelationshipType::Friend,
                status: PresenceStatus::Idle,
                custom_status: None,
            },
            FriendInfo {
                user_id: "100000000000000005".to_string(),
                username: "LanVy".to_string(),
                relationship: RelationshipType::IncomingRequest,
                status: PresenceStatus::Online,
                custom_status: None,
            },
            FriendInfo {
                user_id: "100000000000000006".to_string(),
                username: "SpamBot99".to_string(),
                relationship: RelationshipType::Blocked,
                status: PresenceStatus::Offline,
                custom_status: None,
            },
        ];

        Self {
            next_id: demo_snowflake(day2_ms + 5_000_000, 100),
            messages,
            friends,
        }
    }

    /// Allocates a monotonically increasing demo snowflake ID.
    fn alloc_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// Validates and creates an offline demo thread anchored to `message_id`.
    fn create_thread(
        &mut self,
        parent_channel_id: &str,
        message_id: &str,
        raw_name: &str,
    ) -> Result<ChannelSummary, String> {
        let name = validate_thread_name(raw_name)?;
        let tid = self.alloc_id().to_string();
        let starter_snippet = self
            .messages
            .get(parent_channel_id)
            .and_then(|list| list.iter().find(|m| m.id == message_id))
            .map(|m| m.content.chars().take(100).collect::<String>())
            .unwrap_or_else(|| "Chủ đề thảo luận mới".to_string());
        let first_msg = ChatMessage {
            id: self.alloc_id().to_string(),
            channel_id: tid.clone(),
            author_id: DEMO_SELF_ID.to_string(),
            author_name: DEMO_SELF_NAME.to_string(),
            content: format!("🧵 Đã mở chủ đề từ tin nhắn: \"{starter_snippet}\""),
            timestamp: "12-13 19:30".to_string(),
            timestamp_full: "13/12/2026 19:30".to_string(),
            edited: false,
            pinned: false,
            is_system: true,
            reply_to: None,
            reactions: Vec::new(),
            attachments: Vec::new(),
            embeds: Vec::new(),
            sticker_names: Vec::new(),
            forwarded_snippet: None,
            mentions_me: false,
        };
        self.messages.insert(tid.clone(), vec![first_msg]);
        Ok(ChannelSummary {
            id: tid,
            name,
            topic: None,
            parent_id: Some(parent_channel_id.to_string()),
            position: 0,
            is_voice: false,
            is_category: false,
            is_thread: true,
            archived: false,
            is_group_dm: false,
        })
    }

    /// Simulates Add/Accept/Block/Remove friend operations with S1/S2/S6/S8 boundary checks.
    fn handle_relationship(
        &mut self,
        user_id: Option<&str>,
        action: RelationshipAction,
        emit: &impl Fn(NetEvent),
    ) {
        match action {
            RelationshipAction::SendRequest { username } => {
                let clean = match validate_friend_username(&username) {
                    Ok(u) => u,
                    Err(e) => {
                        emit(NetEvent::Error(e));
                        return;
                    }
                };
                if clean == "__429__" {
                    emit(NetEvent::Error(
                        "Discord đang giới hạn tốc độ (HTTP 429). Vui lòng thử lại sau 2.0s."
                            .to_string(),
                    ));
                    return;
                }
                if clean.eq_ignore_ascii_case(DEMO_SELF_NAME) {
                    emit(NetEvent::Error("Không thể tự kết bạn với chính mình.".to_string()));
                    return;
                }
                if self
                    .friends
                    .iter()
                    .any(|f| f.username.eq_ignore_ascii_case(&clean))
                {
                    emit(NetEvent::Error(format!(
                        "Đã có quan hệ hoặc lời mời với \"{clean}\"."
                    )));
                    return;
                }
                let new_friend = FriendInfo {
                    user_id: self.alloc_id().to_string(),
                    username: clean,
                    relationship: RelationshipType::OutgoingRequest,
                    status: PresenceStatus::Offline,
                    custom_status: None,
                };
                self.friends.push(new_friend.clone());
                emit(NetEvent::RelationshipUpdated(new_friend));
            }
            RelationshipAction::Accept => {
                let Some(uid) = user_id else {
                    return;
                };
                if let Some(f) = self.friends.iter_mut().find(|x| x.user_id == uid) {
                    f.relationship = RelationshipType::Friend;
                    emit(NetEvent::RelationshipUpdated(f.clone()));
                }
            }
            RelationshipAction::Block => {
                let Some(uid) = user_id else {
                    return;
                };
                if uid == DEMO_SELF_ID {
                    emit(NetEvent::Error("Không thể tự chặn chính mình.".to_string()));
                    return;
                }
                if let Some(f) = self.friends.iter_mut().find(|x| x.user_id == uid) {
                    f.relationship = RelationshipType::Blocked;
                    f.status = PresenceStatus::Offline;
                    emit(NetEvent::RelationshipUpdated(f.clone()));
                } else {
                    let blocked = FriendInfo {
                        user_id: uid.to_string(),
                        username: format!("User {}", &uid[..uid.len().min(6)]),
                        relationship: RelationshipType::Blocked,
                        status: PresenceStatus::Offline,
                        custom_status: None,
                    };
                    self.friends.push(blocked.clone());
                    emit(NetEvent::RelationshipUpdated(blocked));
                }
            }
            RelationshipAction::RemoveOrDecline => {
                let Some(uid) = user_id else {
                    return;
                };
                self.friends.retain(|x| x.user_id != uid);
                emit(NetEvent::RelationshipRemoved {
                    user_id: uid.to_string(),
                });
            }
        }
    }

    fn emit_initial_snapshot(&self, emit: &impl Fn(NetEvent)) {
        let channels = vec![
            ChannelSummary {
                id: "390000000000000001".to_string(),
                name: "KÊNH CHÍNH".to_string(),
                topic: None,
                parent_id: None,
                position: 0,
                is_voice: false,
                is_category: true,
                is_thread: false,
                archived: false,
                is_group_dm: false,
            },
            ChannelSummary {
                id: DEMO_CH_GENERAL.to_string(),
                name: "trò-chuyện".to_string(),
                topic: Some("Thảo luận chung về Rust, egui, tối ưu RAM & giao diện Discord Web thuần bản địa — bấm vào đây để xem toàn bộ chủ đề kênh!".to_string()),
                parent_id: Some("390000000000000001".to_string()),
                position: 1,
                is_voice: false,
                is_category: false,
                is_thread: false,
                archived: false,
                is_group_dm: false,
            },
            ChannelSummary {
                id: DEMO_TH_RUST.to_string(),
                name: "Thảo luận Thread thuần Rust".to_string(),
                topic: None,
                parent_id: Some(DEMO_CH_GENERAL.to_string()),
                position: 0,
                is_voice: false,
                is_category: false,
                is_thread: true,
                archived: false,
                is_group_dm: false,
            },
            ChannelSummary {
                id: DEMO_CH_DEV.to_string(),
                name: "lập-trình-rust".to_string(),
                topic: Some("Chia sẻ crate thuần Rust & debug WASAPI / DAVE E2EE".to_string()),
                parent_id: Some("390000000000000001".to_string()),
                position: 2,
                is_voice: false,
                is_category: false,
                is_thread: false,
                archived: false,
                is_group_dm: false,
            },
            ChannelSummary {
                id: "390000000000000002".to_string(),
                name: "PHÒNG THOẠI".to_string(),
                topic: None,
                parent_id: None,
                position: 3,
                is_voice: false,
                is_category: true,
                is_thread: false,
                archived: false,
                is_group_dm: false,
            },
            ChannelSummary {
                id: DEMO_CH_VOICE.to_string(),
                name: "Phòng Họp Chung".to_string(),
                topic: None,
                parent_id: Some("390000000000000002".to_string()),
                position: 4,
                is_voice: true,
                is_category: false,
                is_thread: false,
                archived: false,
                is_group_dm: false,
            },
        ];

        let channels_2 = vec![ChannelSummary {
            id: DEMO_CH_LAB.to_string(),
            name: "thử-nghiệm".to_string(),
            topic: Some("Kênh thử nghiệm giao diện web".to_string()),
            parent_id: None,
            position: 0,
            is_voice: false,
            is_category: false,
            is_thread: false,
            archived: false,
            is_group_dm: false,
        }];

        let roles_1 = vec![
            GuildRole {
                id: "500000000000000001".to_string(),
                name: "Core Maintainer".to_string(),
                color: 0x5865F2,
                position: 3,
            },
            GuildRole {
                id: "500000000000000002".to_string(),
                name: "UI Reviewer".to_string(),
                color: 0xEB459E,
                position: 2,
            },
            GuildRole {
                id: "500000000000000003".to_string(),
                name: "Audio Engineer".to_string(),
                color: 0x23A55A,
                position: 1,
            },
        ];

        emit(NetEvent::Connected {
            user_id: DEMO_SELF_ID.to_string(),
            username: DEMO_SELF_NAME.to_string(),
            guilds: vec![
                GuildSummary {
                    id: DEMO_GUILD_ID.to_string(),
                    name: "Cộng Đồng Rust VN".to_string(),
                    initials: guild_initials("Cộng Đồng Rust VN"),
                    channels,
                    roles: roles_1,
                },
                GuildSummary {
                    id: DEMO_GUILD_2_ID.to_string(),
                    name: "Open Source Lab".to_string(),
                    initials: guild_initials("Open Source Lab"),
                    channels: channels_2,
                    roles: Vec::new(),
                },
            ],
            dms: vec![ChannelSummary {
                id: DEMO_DM_ALICE.to_string(),
                name: "MinhAnh".to_string(),
                topic: None,
                parent_id: None,
                position: 0,
                is_voice: false,
                is_category: false,
                is_thread: false,
                archived: false,
                is_group_dm: false,
            }],
        });

        emit(NetEvent::ReadStatesLoaded(vec![
            ChannelReadState {
                channel_id: DEMO_CH_DEV.to_string(),
                last_read_message_id: Some("100000000000000000".to_string()),
                mention_count: 1,
            },
            ChannelReadState {
                channel_id: DEMO_CH_LAB.to_string(),
                last_read_message_id: Some("100000000000000000".to_string()),
                mention_count: 0,
            },
        ]));

        emit(NetEvent::RelationshipsLoaded(self.friends.clone()));

        emit(NetEvent::VoiceStatesSnapshot(vec![VoiceParticipant {
            user_id: "100000000000000003".to_string(),
            username: "TuanDev".to_string(),
            guild_id: Some(DEMO_GUILD_ID.to_string()),
            channel_id: DEMO_CH_VOICE.to_string(),
            self_mute: false,
            self_deaf: false,
        }]));

        emit(NetEvent::MembersLoaded {
            guild_id: DEMO_GUILD_ID.to_string(),
            members: vec![
                MemberInfo {
                    user_id: DEMO_SELF_ID.to_string(),
                    username: DEMO_SELF_NAME.to_string(),
                    status: PresenceStatus::Online,
                    role_ids: vec!["500000000000000001".to_string()],
                    custom_status: Some("Đang code Discord Lite".to_string()),
                },
                MemberInfo {
                    user_id: "100000000000000002".to_string(),
                    username: "MinhAnh".to_string(),
                    status: PresenceStatus::Online,
                    role_ids: vec!["500000000000000002".to_string()],
                    custom_status: Some("Đang review UI Discord Lite".to_string()),
                },
                MemberInfo {
                    user_id: "100000000000000003".to_string(),
                    username: "TuanDev".to_string(),
                    status: PresenceStatus::Dnd,
                    role_ids: vec!["500000000000000003".to_string()],
                    custom_status: Some("Đang tối ưu Opus WASAPI".to_string()),
                },
                MemberInfo {
                    user_id: "100000000000000004".to_string(),
                    username: "HoangNam".to_string(),
                    status: PresenceStatus::Idle,
                    role_ids: Vec::new(),
                    custom_status: None,
                },
            ],
        });
        emit(NetEvent::MembersLoaded {
            guild_id: DEMO_GUILD_2_ID.to_string(),
            members: vec![
                MemberInfo {
                    user_id: DEMO_SELF_ID.to_string(),
                    username: DEMO_SELF_NAME.to_string(),
                    status: PresenceStatus::Online,
                    role_ids: Vec::new(),
                    custom_status: None,
                },
                MemberInfo {
                    user_id: "100000000000000004".to_string(),
                    username: "HoangNam".to_string(),
                    status: PresenceStatus::Idle,
                    role_ids: Vec::new(),
                    custom_status: None,
                },
            ],
        });
    }

    fn latest(&self, channel_id: &str, limit: usize) -> Vec<ChatMessage> {
        let Some(list) = self.messages.get(channel_id) else {
            return Vec::new();
        };
        let start = list.len().saturating_sub(limit);
        list[start..].to_vec()
    }

    fn around(&self, channel_id: &str, around_id: &str, limit: usize) -> (Vec<ChatMessage>, bool, bool) {
        let Some(list) = self.messages.get(channel_id) else {
            return (Vec::new(), false, false);
        };
        let Some(pos) = list.iter().position(|m| m.id == around_id) else {
            return (self.latest(channel_id, limit), list.len() > limit, false);
        };
        let half = limit / 2;
        let start = pos.saturating_sub(half);
        let end = (start + limit).min(list.len());
        (list[start..end].to_vec(), start > 0, end < list.len())
    }

    fn pinned(&self, channel_id: &str) -> Vec<ChatMessage> {
        self.messages
            .get(channel_id)
            .map(|list| list.iter().filter(|m| m.pinned).cloned().collect())
            .unwrap_or_default()
    }

    fn search(&self, channel_id: &str, query: &str) -> Vec<ChatMessage> {
        let q = query.to_lowercase();
        self.messages
            .get(channel_id)
            .map(|list| {
                list.iter()
                    .rev()
                    .filter(|m| {
                        m.content.to_lowercase().contains(&q)
                            || m.author_name.to_lowercase().contains(&q)
                    })
                    .take(25)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    fn set_pinned(
        &mut self,
        channel_id: &str,
        message_id: &str,
        pin: bool,
        emit: &impl Fn(NetEvent),
    ) -> Result<(), String> {
        let Some(list) = self.messages.get_mut(channel_id) else {
            return Err("Không tìm thấy kênh (HTTP 404).".to_string());
        };
        let Some(msg) = list.iter_mut().find(|m| m.id == message_id) else {
            return Err("Không tìm thấy tin nhắn (HTTP 404).".to_string());
        };
        if msg.is_system {
            return Err("Không thể ghim tin nhắn hệ thống (HTTP 403).".to_string());
        }
        msg.pinned = pin;
        emit(NetEvent::MessageUpdated(MessagePatch {
            id: message_id.to_string(),
            channel_id: channel_id.to_string(),
            content: None,
            edited_timestamp: None,
            pinned: Some(pin),
            attachments: None,
            embeds: None,
        }));
        emit(NetEvent::ChannelPinsUpdated {
            channel_id: channel_id.to_string(),
        });
        Ok(())
    }

    fn older(&self, channel_id: &str, before_id: &str, limit: usize) -> (Vec<ChatMessage>, bool) {
        let Some(list) = self.messages.get(channel_id) else {
            return (Vec::new(), false);
        };
        let Some(pos) = list.iter().position(|m| m.id == before_id) else {
            return (Vec::new(), false);
        };
        let start = pos.saturating_sub(limit);
        (list[start..pos].to_vec(), start > 0)
    }

    fn send(
        &mut self,
        channel_id: &str,
        content: &str,
        reply_to: Option<&str>,
        paths: &[PathBuf],
        emit: &impl Fn(NetEvent),
    ) -> Result<(), String> {
        let trimmed = content.trim();
        if trimmed.is_empty() && paths.is_empty() {
            return Err("Tin nhắn không được để trống.".to_string());
        }
        if trimmed.chars().count() > MAX_MESSAGE_LEN {
            return Err(format!("Tin nhắn vượt quá giới hạn {MAX_MESSAGE_LEN} ký tự."));
        }
        let mut attachments = Vec::new();
        for p in paths {
            let meta = std::fs::metadata(p)
                .map_err(|e| format!("Không đọc được tệp {}: {e}", p.display()))?;
            if meta.len() == 0 {
                return Err("Tệp đính kèm bị rỗng (0 byte).".to_string());
            }
            if meta.len() > MAX_UPLOAD_BYTES {
                return Err("Tệp đính kèm vượt quá 10 MB.".to_string());
            }
            let name = sanitize_filename(
                p.file_name().and_then(|n| n.to_str()).unwrap_or("file.bin"),
            );
            attachments.push(AttachmentInfo {
                filename: name,
                url: "https://example.com/demo-attachment".to_string(),
                size: meta.len(),
            });
        }

        self.next_id += 1 << 22;
        let reply_preview = reply_to.and_then(|rid| {
            self.messages
                .get(channel_id)?
                .iter()
                .find(|m| m.id == rid)
                .map(|m| MessageReplyPreview {
                    message_id: m.id.clone(),
                    author_name: m.author_name.clone(),
                    content_snippet: m.content.chars().take(60).collect(),
                })
        });

        let msg = ChatMessage {
            id: self.next_id.to_string(),
            channel_id: channel_id.to_string(),
            author_id: DEMO_SELF_ID.to_string(),
            author_name: DEMO_SELF_NAME.to_string(),
            content: trimmed.to_string(),
            timestamp: "12-13 18:40".to_string(),
            timestamp_full: "13/12/2026 18:40".to_string(),
            edited: false,
            pinned: false,
            is_system: false,
            reply_to: reply_preview,
            reactions: Vec::new(),
            attachments,
            embeds: Vec::new(),
            sticker_names: Vec::new(),
            forwarded_snippet: None,
            mentions_me: false,
        };
        self.messages
            .entry(channel_id.to_string())
            .or_default()
            .push(msg.clone());
        emit(NetEvent::NewMessage(Box::new(msg)));
        Ok(())
    }

    fn edit(
        &mut self,
        channel_id: &str,
        message_id: &str,
        content: &str,
        emit: &impl Fn(NetEvent),
    ) -> Result<(), String> {
        let trimmed = content.trim();
        if trimmed.is_empty() || trimmed.chars().count() > MAX_MESSAGE_LEN {
            return Err("Nội dung chỉnh sửa không hợp lệ.".to_string());
        }
        let Some(list) = self.messages.get_mut(channel_id) else {
            return Err("Không tìm thấy kênh (HTTP 404).".to_string());
        };
        let Some(msg) = list.iter_mut().find(|m| m.id == message_id) else {
            return Err("Không tìm thấy tin nhắn (HTTP 404).".to_string());
        };
        if msg.author_id != DEMO_SELF_ID {
            return Err("Bạn không có quyền sửa tin nhắn của người khác (HTTP 403).".to_string());
        }
        msg.content = trimmed.to_string();
        msg.edited = true;
        emit(NetEvent::MessageUpdated(MessagePatch {
            id: message_id.to_string(),
            channel_id: channel_id.to_string(),
            content: Some(trimmed.to_string()),
            edited_timestamp: Some(Some("2026-12-13T18:01:00Z".to_string())),
            pinned: None,
            attachments: None,
            embeds: None,
        }));
        Ok(())
    }

    fn delete(
        &mut self,
        channel_id: &str,
        message_id: &str,
        emit: &impl Fn(NetEvent),
    ) -> Result<(), String> {
        let Some(list) = self.messages.get_mut(channel_id) else {
            return Err("Không tìm thấy kênh (HTTP 404).".to_string());
        };
        let Some(pos) = list.iter().position(|m| m.id == message_id) else {
            return Err("Không tìm thấy tin nhắn (HTTP 404).".to_string());
        };
        if list[pos].author_id != DEMO_SELF_ID {
            return Err("Bạn không có quyền xoá tin nhắn của người khác (HTTP 403).".to_string());
        }
        list.remove(pos);
        emit(NetEvent::MessageDeleted {
            channel_id: channel_id.to_string(),
            message_id: message_id.to_string(),
        });
        Ok(())
    }

    fn toggle_reaction(
        &mut self,
        channel_id: &str,
        message_id: &str,
        emoji: EmojiKey,
        add: bool,
        emit: &impl Fn(NetEvent),
    ) {
        let Some(list) = self.messages.get_mut(channel_id) else {
            return;
        };
        let Some(msg) = list.iter_mut().find(|m| m.id == message_id) else {
            return;
        };
        if add {
            if let Some(r) = msg.reactions.iter_mut().find(|r| r.emoji == emoji) {
                if !r.me {
                    r.count += 1;
                    r.me = true;
                }
            } else {
                msg.reactions.push(MessageReaction {
                    emoji: emoji.clone(),
                    count: 1,
                    me: true,
                });
            }
            emit(NetEvent::ReactionAdded {
                channel_id: channel_id.to_string(),
                message_id: message_id.to_string(),
                user_id: DEMO_SELF_ID.to_string(),
                emoji,
            });
        } else {
            if let Some(pos) = msg.reactions.iter().position(|r| r.emoji == emoji) {
                if msg.reactions[pos].me {
                    msg.reactions[pos].count = msg.reactions[pos].count.saturating_sub(1);
                    msg.reactions[pos].me = false;
                }
                if msg.reactions[pos].count == 0 {
                    msg.reactions.remove(pos);
                }
            }
            emit(NetEvent::ReactionRemoved {
                channel_id: channel_id.to_string(),
                message_id: message_id.to_string(),
                user_id: DEMO_SELF_ID.to_string(),
                emoji,
            });
        }
    }
}

/// Keeps `egui::Context` parameter usage consistent for future repaint needs.
#[allow(dead_code)]
fn _touch(_ctx: &egui::Context) {}
