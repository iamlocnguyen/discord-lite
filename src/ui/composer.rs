use std::sync::mpsc;

use eframe::egui::{
    self, Color32, CornerRadius, Event, Key, KeyboardShortcut, Modifiers, RichText, TextBuffer, Vec2,
};

use crate::models::{MAX_MESSAGE_LEN, NetCommand};
use crate::win_shell::pick_attachment_file;

use std::time::Duration;

use super::theme::{
    BG_ACTIVE, BG_CHAT, BG_HOVER, BG_RAIL, BG_SIDEBAR, BG_SURFACE, BLURPLE, DiscordIcon,
    TEXT_BODY, TEXT_ERROR, TEXT_LINK, TEXT_MUTED, TEXT_MUTED_DIM, TEXT_PRIMARY, TEXT_WARNING,
    icon_button, paint_icon,
};
use super::{ActiveView, ComposerMode, DiscordLiteApp, QUICK_EMOJIS};

/// Updates `ime_composing` from a slice of frame `egui::Event`s and reports whether an IME
/// commit occurred in this exact frame so a paired `Enter` keypress never submits prematurely.
pub(super) fn track_ime_in_events(events: &[Event], ime_composing: &mut bool) -> bool {
    let mut committed_this_frame = false;
    for ev in events {
        if let Event::Ime(ime_ev) = ev {
            match ime_ev {
                egui::ImeEvent::Preedit { text, .. } => {
                    *ime_composing = !text.is_empty();
                }
                egui::ImeEvent::Commit(_) => {
                    *ime_composing = false;
                    committed_this_frame = true;
                }
                _ => {}
            }
        }
    }
    committed_this_frame
}

/// Consumes an unmodified `Enter` key press from the frame event queue without consuming `Shift+Enter`.
pub(super) fn consume_plain_enter(ctx: &egui::Context) -> bool {
    ctx.input_mut(|i| {
        let mut hit = false;
        i.events.retain(|ev| {
            if let Event::Key {
                key: Key::Enter,
                pressed: true,
                modifiers,
                ..
            } = ev
                && !modifiers.shift
                && !modifiers.ctrl
                && !modifiers.alt
                && !modifiers.command
            {
                hit = true;
                false
            } else {
                true
            }
        });
        hit
    })
}

/// Shared IME-safe Enter-to-send handler for both the main chat composer and the Thread drawer.
pub(super) fn update_ime_and_consume_enter(
    ctx: &egui::Context,
    ime_composing: &mut bool,
    can_consume_enter: bool,
) -> bool {
    let committed_this_frame = ctx.input(|i| track_ime_in_events(&i.events, ime_composing));
    can_consume_enter && !*ime_composing && !committed_this_frame && consume_plain_enter(ctx)
}

const EMOJI_SHORTCODES: [(&str, &str); 24] = [
    ("thumbsup", "👍"),
    ("heart", "❤️"),
    ("joy", "😂"),
    ("fire", "🔥"),
    ("tada", "🎉"),
    ("open_mouth", "😮"),
    ("cry", "😢"),
    ("pray", "🙏"),
    ("white_check_mark", "✅"),
    ("eyes", "👀"),
    ("100", "💯"),
    ("rocket", "🚀"),
    ("thinking", "🤔"),
    ("clap", "👏"),
    ("sunglasses", "😎"),
    ("sparkles", "✨"),
    ("wave", "👋"),
    ("muscle", "💪"),
    ("star", "⭐"),
    ("warning", "⚠️"),
    ("crab", "🦀"),
    ("thread", "🧵"),
    ("pin", "📌"),
    ("bell", "🔔"),
];

enum TriggerKind<'a> {
    Mention(&'a str),
    Channel(&'a str),
    Emoji(&'a str),
}

struct AutocompleteItem {
    label: String,
    subtitle: String,
    insert_text: String,
}

/// Finds an active `@`, `#`, or `:` autocomplete token immediately preceding `byte_cursor`.
///
/// Requires the trigger character to be at offset 0 or preceded by whitespace, and stops
/// if whitespace or newline appears between the trigger and the cursor (S2 UTF-8 safe).
fn detect_autocomplete_trigger(text: &str, byte_cursor: usize) -> Option<(usize, TriggerKind<'_>)> {
    let clamped = byte_cursor.min(text.len());
    if !text.is_char_boundary(clamped) {
        return None;
    }
    let prefix = &text[..clamped];
    for (idx, ch) in prefix.char_indices().rev() {
        if ch.is_whitespace() {
            return None;
        }
        if matches!(ch, '@' | '#' | ':') {
            let preceded_ok = idx == 0
                || prefix[..idx]
                    .chars()
                    .next_back()
                    .is_some_and(char::is_whitespace);
            if !preceded_ok {
                return None;
            }
            let query = &prefix[idx + ch.len_utf8()..];
            // Avoid triggering on closed `:emoji:` or empty `#` alone unless user typed after `#`/`:`
            if ch == ':' && query.is_empty() {
                return None;
            }
            let kind = match ch {
                '@' => TriggerKind::Mention(query),
                '#' => TriggerKind::Channel(query),
                ':' => TriggerKind::Emoji(query),
                _ => return None,
            };
            return Some((idx, kind));
        }
    }
    None
}

impl DiscordLiteApp {
    /// Renders Discord's slim footer row under the composer pill with animated pulsing typing dots.
    pub(super) fn render_typing_bar(&self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let Some(ref cid) = self.selected_channel_id else {
            ui.add_space(18.0);
            return;
        };
        let names: Vec<&str> = self
            .typing_by_channel
            .get(cid)
            .map(|list| list.iter().map(|(_, n, _)| n.as_str()).collect())
            .unwrap_or_default();
        if !names.is_empty() {
            let t = ctx.input(|i| i.time);
            ctx.request_repaint_after(Duration::from_millis(180));
            ui.horizontal(|ui| {
                ui.set_height(18.0);
                ui.add_space(6.0);
                let (dots_rect, _) = ui.allocate_exact_size(Vec2::new(26.0, 14.0), egui::Sense::hover());
                for idx in 0..3 {
                    let phase = (t * 5.0 - (idx as f64) * 0.7).sin() as f32;
                    let r = 2.0 + 0.8 * phase.max(0.0);
                    let alpha = (140.0 + 115.0 * phase.max(0.0)) as u8;
                    let cx = dots_rect.left() + 4.0 + (idx as f32) * 8.0;
                    ui.painter().circle_filled(
                        eframe::egui::Pos2::new(cx, dots_rect.center().y),
                        r,
                        Color32::from_rgba_unmultiplied(242, 243, 245, alpha),
                    );
                }
                let txt = if names.len() == 1 {
                    format!("{} đang nhập...", names[0])
                } else {
                    format!("{} đang nhập...", names.join(", "))
                };
                ui.label(RichText::new(txt).size(11.5).strong().color(TEXT_BODY));
            });
        } else {
            ui.add_space(18.0);
        }
    }

    /// Renders the Discord Web `#383A40` rounded composer pill with docked Reply/Edit bar,
    /// attachment chips, emoji picker, IME-safe Enter, and `↑` quick-edit last own message.
    pub(super) fn render_composer(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let has_channel = self.selected_channel_id.is_some();

        // Docked Reply / Edit banner above the composer pill
        match self.composer_mode.clone() {
            ComposerMode::Reply {
                author_name,
                snippet,
                ..
            } => {
                egui::Frame::NONE
                    .fill(BG_SIDEBAR)
                    .corner_radius(CornerRadius {
                        nw: 8,
                        ne: 8,
                        sw: 0,
                        se: 0,
                    })
                    .inner_margin(egui::Margin::symmetric(12, 6))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let (ir, _) = ui.allocate_exact_size(Vec2::splat(14.0), egui::Sense::hover());
                            paint_icon(ui.painter(), ir, DiscordIcon::Reply, Color32::from_rgb(160, 185, 255), 1.4);
                            ui.label(
                                RichText::new(format!("Đang trả lời {author_name}: {snippet}"))
                                    .size(12.0)
                                    .color(Color32::from_rgb(160, 185, 255)),
                            );
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if icon_button(
                                    ui,
                                    DiscordIcon::Close,
                                    Vec2::splat(22.0),
                                    11.0,
                                    TEXT_MUTED,
                                    BG_HOVER,
                                    None,
                                    "Huỷ trả lời (Esc)",
                                )
                                .clicked()
                                {
                                    self.composer_mode = ComposerMode::Normal;
                                }
                            });
                        });
                    });
            }
            ComposerMode::Edit { .. } => {
                egui::Frame::NONE
                    .fill(BG_SIDEBAR)
                    .corner_radius(CornerRadius {
                        nw: 8,
                        ne: 8,
                        sw: 0,
                        se: 0,
                    })
                    .inner_margin(egui::Margin::symmetric(12, 6))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let (ir, _) = ui.allocate_exact_size(Vec2::splat(14.0), egui::Sense::hover());
                            paint_icon(ui.painter(), ir, DiscordIcon::Edit, TEXT_WARNING, 1.4);
                            ui.label(
                                RichText::new("Đang chỉnh sửa tin nhắn")
                                    .size(12.0)
                                    .color(TEXT_WARNING),
                            );
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if icon_button(
                                    ui,
                                    DiscordIcon::Close,
                                    Vec2::splat(22.0),
                                    11.0,
                                    TEXT_MUTED,
                                    BG_HOVER,
                                    None,
                                    "Huỷ chỉnh sửa (Esc)",
                                )
                                .clicked()
                                {
                                    self.composer_mode = ComposerMode::Normal;
                                    self.draft_message.clear();
                                    self.draft_revision = self.draft_revision.wrapping_add(1);
                                }
                            });
                        });
                    });
            }
            ComposerMode::Normal => {}
        }

        // Staged attachment chips
        if !self.staged_attachments.is_empty() {
            let mut remove_idx: Option<usize> = None;
            egui::Frame::NONE
                .fill(BG_SIDEBAR)
                .inner_margin(egui::Margin::symmetric(12, 6))
                .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        for (idx, path) in self.staged_attachments.iter().enumerate() {
                            let fname = path
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or("tệp");
                            egui::Frame::NONE
                                .fill(BG_CHAT)
                                .corner_radius(CornerRadius::same(4))
                                .inner_margin(egui::Margin::symmetric(8, 3))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new(format!("📎 {fname}"))
                                                .size(11.5)
                                                .color(TEXT_LINK),
                                        );
                                        if ui.small_button("✕").clicked() {
                                            remove_idx = Some(idx);
                                        }
                                    });
                                });
                        }
                    });
                });
            if let Some(idx) = remove_idx {
                self.staged_attachments.remove(idx);
            }
        }

        // Emoji picker popup above composer
        if self.show_emoji_picker && has_channel {
            egui::Frame::NONE
                .fill(BG_SIDEBAR)
                .stroke(egui::Stroke::new(1.0, BG_RAIL))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(egui::Margin::same(8))
                .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        for emo in QUICK_EMOJIS {
                            if ui
                                .add(egui::Button::new(RichText::new(emo).size(16.0)).frame(false))
                                .clicked()
                            {
                                self.draft_message.push_str(emo);
                                self.draft_revision = self.draft_revision.wrapping_add(1);
                            }
                        }
                    });
                });
            ui.add_space(4.0);
        }

        // Track Vietnamese IME composition state BEFORE Enter/autocomplete checks so a same-frame
        // `ImeEvent::Commit` paired with `Key::Enter` never confirms or submits prematurely.
        let ime_committed_this_frame =
            ctx.input(|i| track_ime_in_events(&i.events, &mut self.ime_composing));

        let composer_id = ui.make_persistent_id(("composer_input", self.selected_channel_id.as_deref()));
        let focused = ui.memory(|m| m.has_focus(composer_id));
        if !focused {
            self.ime_composing = false;
        }

        // Resolve active @/#/: autocomplete candidates BEFORE TextEdit consumes Enter/Arrows.
        let cursor_byte_opt = if has_channel && focused && !self.ime_composing {
            egui::TextEdit::load_state(ctx, composer_id)
                .and_then(|st| st.cursor.char_range())
                .map(|r| {
                    let b: usize = self
                        .draft_message
                        .byte_index_from_char_index(r.primary.index)
                        .into();
                    b
                })
        } else {
            None
        };

        let mut ac_replace_span: Option<(usize, usize, Vec<AutocompleteItem>)> = None;
        if let Some(byte_cursor) = cursor_byte_opt
            && let Some((start_byte, kind)) =
                detect_autocomplete_trigger(&self.draft_message, byte_cursor)
        {
            let items = self.build_autocomplete_items(kind);
            if !items.is_empty() {
                ac_replace_span = Some((start_byte, byte_cursor, items));
            }
        }

        let mut picked_ac: Option<(usize, usize, String)> = None;
        if let Some((start_byte, end_byte, ref items)) = ac_replace_span {
            if self.autocomplete_idx >= items.len() {
                self.autocomplete_idx = 0;
            }
            if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowDown)) {
                self.autocomplete_idx = (self.autocomplete_idx + 1) % items.len();
            }
            if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowUp)) {
                self.autocomplete_idx = if self.autocomplete_idx == 0 {
                    items.len() - 1
                } else {
                    self.autocomplete_idx - 1
                };
            }
            let ac_confirm = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Tab))
                || (!self.ime_composing
                    && !ime_committed_this_frame
                    && consume_plain_enter(ctx));
            if ac_confirm {
                picked_ac = Some((
                    start_byte,
                    end_byte,
                    items[self.autocomplete_idx].insert_text.clone(),
                ));
            }

            // Render floating autocomplete list right above the composer pill.
            egui::Frame::NONE
                .fill(BG_SIDEBAR)
                .stroke(egui::Stroke::new(1.0, BG_RAIL))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(egui::Margin::same(6))
                .show(ui, |ui| {
                    for (idx, item) in items.iter().enumerate() {
                        let sel = idx == self.autocomplete_idx;
                        let bg = if sel { BG_ACTIVE } else { Color32::TRANSPARENT };
                        let mut row_clicked = false;
                        egui::Frame::NONE
                            .fill(bg)
                            .corner_radius(CornerRadius::same(4))
                            .inner_margin(egui::Margin::symmetric(8, 4))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new(&item.label)
                                                    .size(12.5)
                                                    .color(TEXT_PRIMARY),
                                            )
                                            .frame(false),
                                        )
                                        .clicked()
                                    {
                                        row_clicked = true;
                                    }
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            ui.label(
                                                RichText::new(&item.subtitle)
                                                    .size(11.0)
                                                    .color(TEXT_MUTED),
                                            );
                                        },
                                    );
                                });
                            });
                        if row_clicked {
                            picked_ac = Some((start_byte, end_byte, item.insert_text.clone()));
                        }
                    }
                });
            ui.add_space(4.0);
        } else {
            self.autocomplete_idx = 0;
        }

        if let Some((start_b, end_b, insert_txt)) = picked_ac
            && start_b <= end_b
            && end_b <= self.draft_message.len()
        {
            self.draft_message.replace_range(start_b..end_b, &insert_txt);
            self.draft_revision = self.draft_revision.wrapping_add(1);
            let new_char = self.draft_message[..start_b + insert_txt.len()]
                .chars()
                .count();
            if let Some(mut st) = egui::TextEdit::load_state(ctx, composer_id) {
                let c = egui::text::CCursor::new(new_char);
                st.cursor
                    .set_char_range(Some(egui::text::CCursorRange::two(c, c)));
                st.store(ctx, composer_id);
            }
            ctx.memory_mut(|m| m.request_focus(composer_id));
            self.autocomplete_idx = 0;
        }
        let ac_active = ac_replace_span.is_some();

        // Discord Web shortcut: ArrowUp when composer is empty edits the user's latest message.
        if has_channel
            && focused
            && self.draft_message.is_empty()
            && matches!(self.composer_mode, ComposerMode::Normal)
            && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowUp))
        {
            self.start_edit_last_own_message();
        }

        let enter_send = has_channel
            && focused
            && !self.ime_composing
            && !ime_committed_this_frame
            && consume_plain_enter(ctx);

        let char_count = self.draft_message.chars().count();
        let over_limit = char_count > MAX_MESSAGE_LEN;
        let can_send = has_channel
            && !over_limit
            && (!self.draft_message.trim().is_empty() || !self.staged_attachments.is_empty());

        let has_top_bar = !matches!(self.composer_mode, ComposerMode::Normal)
            || !self.staged_attachments.is_empty();
        let pill_rounding = if has_top_bar {
            CornerRadius {
                nw: 0,
                ne: 0,
                sw: 8,
                se: 8,
            }
        } else {
            CornerRadius::same(8)
        };

        egui::Frame::NONE
            .fill(BG_SURFACE)
            .corner_radius(pill_rounding)
            .inner_margin(egui::Margin::symmetric(12, 6))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let picking = self.file_picker_rx.is_some();
                    let is_edit = matches!(self.composer_mode, ComposerMode::Edit { .. });
                    let (plus_rect, plus_resp) =
                        ui.allocate_exact_size(Vec2::splat(28.0), egui::Sense::click());
                    let plus_enabled = has_channel && !picking && !is_edit;
                    ui.painter().circle_filled(
                        plus_rect.center(),
                        12.0,
                        if plus_enabled && plus_resp.hovered() {
                            TEXT_PRIMARY
                        } else if plus_enabled {
                            TEXT_MUTED
                        } else {
                            TEXT_MUTED_DIM
                        },
                    );
                    paint_icon(
                        ui.painter(),
                        eframe::egui::Rect::from_center_size(plus_rect.center(), Vec2::splat(13.0)),
                        DiscordIcon::Plus,
                        BG_SURFACE,
                        1.8,
                    );
                    if plus_enabled
                        && plus_resp
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .on_hover_text(
                                "Đính kèm tệp (tối đa 10 tệp, 10 MB/tệp) — hoặc kéo thả vào cửa sổ",
                            )
                            .clicked()
                        && let Some(cid) = self.selected_channel_id.clone()
                    {
                        let (tx, rx) = mpsc::channel();
                        let ctx_clone = ctx.clone();
                        std::thread::spawn(move || {
                            let picked = pick_attachment_file();
                            let _ = tx.send(picked);
                            ctx_clone.request_repaint();
                        });
                        self.file_picker_rx = Some((cid, rx));
                    }

                    let edit_width = (ui.available_width() - 108.0).max(60.0);
                    egui::ScrollArea::vertical()
                        .id_salt("composer_scroll")
                        .max_height(88.0)
                        .show(ui, |ui| {
                            let hint = if has_channel {
                                format!("Nhắn tới {}", self.selected_channel_name)
                            } else {
                                "Chọn kênh để nhắn tin".to_string()
                            };
                            let edit = egui::TextEdit::multiline(&mut self.draft_message)
                                .id(composer_id)
                                .frame(egui::Frame::NONE)
                                .desired_rows(1)
                                .lock_focus(ac_active)
                                .return_key(Some(KeyboardShortcut::new(Modifiers::SHIFT, Key::Enter)))
                                .hint_text(RichText::new(hint).color(TEXT_MUTED_DIM))
                                .desired_width(edit_width);

                            let output = ui.add_enabled_ui(has_channel, |ui| edit.show(ui)).inner;
                            if output.response.changed() {
                                self.draft_revision = self.draft_revision.wrapping_add(1);
                                if has_channel
                                    && !is_edit
                                    && !self.draft_message.trim().is_empty()
                                    && let Some(cid) = self.selected_channel_id.clone()
                                {
                                    self.worker.send(NetCommand::SendTyping { channel_id: cid });
                                }
                            }
                        });

                    if char_count > 1500 || over_limit {
                        let counter_color = if over_limit { TEXT_ERROR } else { TEXT_MUTED };
                        ui.label(
                            RichText::new(format!("{char_count}/{MAX_MESSAGE_LEN}"))
                                .size(11.0)
                                .color(counter_color),
                        );
                    }

                    if has_channel
                        && icon_button(
                            ui,
                            DiscordIcon::Smile,
                            Vec2::splat(30.0),
                            17.0,
                            if self.show_emoji_picker { TEXT_PRIMARY } else { TEXT_MUTED },
                            BG_HOVER,
                            None,
                            "Chèn Emoji",
                        )
                        .clicked()
                    {
                        self.show_emoji_picker = !self.show_emoji_picker;
                    }

                    let send_tip = if is_edit { "Lưu chỉnh sửa" } else { "Gửi tin nhắn (Enter)" };
                    let send_clicked = icon_button(
                        ui,
                        if is_edit { DiscordIcon::Check } else { DiscordIcon::Send },
                        Vec2::splat(30.0),
                        16.0,
                        if can_send { Color32::WHITE } else { TEXT_MUTED_DIM },
                        if can_send { BLURPLE } else { BG_SURFACE },
                        can_send.then_some(BLURPLE),
                        send_tip,
                    )
                    .clicked();

                    if (send_clicked || enter_send) && can_send {
                        self.submit_composer();
                        ctx.memory_mut(|m| m.request_focus(composer_id));
                    }
                });
            });
    }

    /// Filters up to 8 guild members, channels, or emoji shortcodes matching the active trigger.
    fn build_autocomplete_items(&self, kind: TriggerKind<'_>) -> Vec<AutocompleteItem> {
        let mut out = Vec::new();
        match kind {
            TriggerKind::Mention(raw_q) => {
                let q = raw_q.to_lowercase();
                if let ActiveView::Guild(ref gid) = self.active_view
                    && let Some(members) = self.members_by_guild.get(gid)
                {
                    for m in members {
                        if q.is_empty() || m.username.to_lowercase().contains(&q) {
                            out.push(AutocompleteItem {
                                label: format!("@ {}", m.username),
                                subtitle: m.status.label().to_string(),
                                insert_text: format!("<@{}> ", m.user_id),
                            });
                            if out.len() >= 8 {
                                break;
                            }
                        }
                    }
                } else {
                    for f in &self.friends {
                        if q.is_empty() || f.username.to_lowercase().contains(&q) {
                            out.push(AutocompleteItem {
                                label: format!("@ {}", f.username),
                                subtitle: "Bạn bè".to_string(),
                                insert_text: format!("<@{}> ", f.user_id),
                            });
                            if out.len() >= 8 {
                                break;
                            }
                        }
                    }
                }
            }
            TriggerKind::Channel(raw_q) => {
                let q = raw_q.to_lowercase();
                if let ActiveView::Guild(ref gid) = self.active_view
                    && let Some(guild) = self.guilds.iter().find(|g| &g.id == gid)
                {
                    for ch in &guild.channels {
                        if !ch.is_category
                            && !ch.is_voice
                            && (q.is_empty() || ch.name.to_lowercase().contains(&q))
                        {
                            let prefix = if ch.is_thread { "🧵" } else { "#" };
                            out.push(AutocompleteItem {
                                label: format!("{prefix} {}", ch.name),
                                subtitle: guild.name.clone(),
                                insert_text: format!("<#{}> ", ch.id),
                            });
                            if out.len() >= 8 {
                                break;
                            }
                        }
                    }
                }
            }
            TriggerKind::Emoji(raw_q) => {
                let q = raw_q.to_lowercase();
                for (code, emo) in EMOJI_SHORTCODES {
                    if code.contains(&q) {
                        out.push(AutocompleteItem {
                            label: format!("{emo} :{code}:"),
                            subtitle: "Emoji".to_string(),
                            insert_text: format!("{emo} "),
                        });
                        if out.len() >= 8 {
                            break;
                        }
                    }
                }
            }
        }
        out
    }

    fn start_edit_last_own_message(&mut self) {
        let Some(ref cid) = self.selected_channel_id else {
            return;
        };
        let Some(win) = self.channel_windows.get(cid) else {
            return;
        };
        if let Some(last_mine) = win
            .messages
            .iter()
            .rev()
            .find(|m| !self.self_user_id.is_empty() && m.author_id == self.self_user_id && !m.is_system)
        {
            self.composer_mode = ComposerMode::Edit {
                message_id: last_mine.id.clone(),
            };
            self.draft_message = last_mine.content.clone();
            self.draft_revision = self.draft_revision.wrapping_add(1);
            self.staged_attachments.clear();
        }
    }
}
