use std::collections::HashSet;

use eframe::egui::{self, Color32, CornerRadius, FontFamily, FontId, RichText};

use crate::models::{format_unix_local, is_safe_https_url};
use crate::win_shell::open_safe_url;

const MAX_AST_DEPTH: usize = 6;

/// Kind of Discord inline entity mention parsed from `<@...>` / `<#...>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MentionKind {
    User,
    Role,
    Channel,
}

/// Recursive AST node for Discord-flavored markdown.
///
/// Pre-parsed once per message into `Vec<MdNode>` so nested styles like `||**spoiler**||`
/// render accurately without re-parsing on every `egui` frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MdNode {
    Text(String),
    Bold(Vec<MdNode>),
    Italic(Vec<MdNode>),
    Underline(Vec<MdNode>),
    Strike(Vec<MdNode>),
    Spoiler(Vec<MdNode>),
    InlineCode(String),
    CodeBlock(String),
    Heading { level: u8, children: Vec<MdNode> },
    Blockquote(Vec<MdNode>),
    Link { label: Option<String>, url: String },
    Mention { kind: MentionKind, id: String },
    CustomEmoji { name: String },
    Timestamp { unix: i64 },
}

/// Interactive action triggered when the user clicks a rendered `@user` or `#channel` mention pill.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarkdownClickAction {
    OpenProfile {
        user_id: String,
        display_name: String,
    },
    JumpChannel {
        channel_id: String,
    },
}

/// Context passed into [`render_markdown`] to resolve `@user` / `#channel` mentions and track revealed spoilers.
pub struct MarkdownRenderCtx<'a> {
    pub message_id: &'a str,
    pub has_bold_font: bool,
    pub revealed_spoilers: &'a mut HashSet<(String, usize)>,
    pub resolve_user: &'a dyn Fn(&str) -> Option<String>,
    pub resolve_channel: &'a dyn Fn(&str) -> Option<String>,
    /// Populated by [`render_markdown`] when a clickable mention pill is clicked in this frame.
    pub clicked_action: Option<MarkdownClickAction>,
}

/// Parses Discord markdown into a block+inline AST, keeping code regions verbatim.
///
/// Unrecognized or unclosed delimiters are kept as literal text rather than dropping content.
pub fn parse_markdown(input: &str) -> Vec<MdNode> {
    let mut out = Vec::new();
    let mut rest = input;

    while !rest.is_empty() {
        // 1. Fenced code block ```...``` (takes absolute precedence)
        if rest.starts_with("```")
            && let Some(end_rel) = rest[3..].find("```")
        {
            let inner = &rest[3..3 + end_rel];
            let code = if let Some(nl) = inner.find('\n') {
                let head = inner[..nl].trim();
                if !head.is_empty() && head.len() <= 16 && !head.contains(' ') {
                    &inner[nl + 1..]
                } else {
                    inner
                }
            } else {
                inner
            };
            out.push(MdNode::CodeBlock(code.trim_matches('\n').to_string()));
            rest = &rest[3 + end_rel + 3..];
            if rest.starts_with('\n') {
                rest = &rest[1..];
            }
            continue;
        }

        // Consume until next fenced code block and split by line-level block structures.
        let next_fence = rest.find("```").unwrap_or(rest.len());
        let chunk = if next_fence == 0 {
            // Unclosed ``` -> treat opening ``` as literal text to guarantee forward progress.
            out.extend(parse_inline("```", 0));
            rest = &rest[3..];
            continue;
        } else {
            &rest[..next_fence]
        };

        parse_blocks(chunk, &mut out);
        rest = &rest[next_fence..];
    }

    out
}

/// Parses line-level Discord block constructs (`>>>`, `>`, `#`, `##`, `###`) on non-code chunks.
fn parse_blocks(input: &str, out: &mut Vec<MdNode>) {
    let lines: Vec<&str> = input.split('\n').collect();
    let mut i = 0;
    let mut plain_buf = String::new();

    let flush_plain = |buf: &mut String, out: &mut Vec<MdNode>| {
        if !buf.is_empty() {
            out.extend(parse_inline(buf, 0));
            buf.clear();
        }
    };

    while i < lines.len() {
        let line = lines[i];

        // Multi-line quote >>> ...
        if let Some(after) = line.strip_prefix(">>> ") {
            flush_plain(&mut plain_buf, out);
            let mut quoted = String::from(after);
            for extra in &lines[i + 1..] {
                quoted.push('\n');
                quoted.push_str(extra);
            }
            out.push(MdNode::Blockquote(parse_inline(&quoted, 0)));
            return;
        }

        // Single/consecutive > quote lines
        if line.starts_with("> ") || line == ">" {
            flush_plain(&mut plain_buf, out);
            let mut quoted = String::new();
            while i < lines.len() && (lines[i].starts_with("> ") || lines[i] == ">") {
                if !quoted.is_empty() {
                    quoted.push('\n');
                }
                quoted.push_str(lines[i].strip_prefix("> ").unwrap_or(""));
                i += 1;
            }
            out.push(MdNode::Blockquote(parse_inline(&quoted, 0)));
            continue;
        }

        // Headings # / ## / ###
        if let Some((level, body)) = parse_heading_line(line) {
            flush_plain(&mut plain_buf, out);
            out.push(MdNode::Heading {
                level,
                children: parse_inline(body, 0),
            });
            i += 1;
            continue;
        }

        if !plain_buf.is_empty() {
            plain_buf.push('\n');
        }
        plain_buf.push_str(line);
        i += 1;
    }

    flush_plain(&mut plain_buf, out);
}

fn parse_heading_line(line: &str) -> Option<(u8, &str)> {
    if let Some(rest) = line.strip_prefix("### ") {
        Some((3, rest))
    } else if let Some(rest) = line.strip_prefix("## ") {
        Some((2, rest))
    } else if let Some(rest) = line.strip_prefix("# ") {
        Some((1, rest))
    } else {
        None
    }
}

/// Recursively parses inline formatting (`code`, `**`, `__`, `~~`, `||`, `*`, `_`, links, mentions).
fn parse_inline(input: &str, depth: usize) -> Vec<MdNode> {
    if depth >= MAX_AST_DEPTH {
        return vec![MdNode::Text(input.to_string())];
    }

    let mut out = Vec::new();
    let mut rest = input;

    while !rest.is_empty() {
        // Inline code `...`
        if rest.starts_with('`')
            && let Some(end_rel) = rest[1..].find('`')
            && end_rel > 0
            && !rest[1..1 + end_rel].contains('\n')
        {
            out.push(MdNode::InlineCode(rest[1..1 + end_rel].to_string()));
            rest = &rest[1 + end_rel + 1..];
            continue;
        }

        // Delimited recursive pairs: **bold**, __underline__, ~~strike~~, ||spoiler||
        if let Some((node, rem)) = try_delim(rest, "**", depth, MdNode::Bold)
            .or_else(|| try_delim(rest, "__", depth, MdNode::Underline))
            .or_else(|| try_delim(rest, "~~", depth, MdNode::Strike))
            .or_else(|| try_delim(rest, "||", depth, MdNode::Spoiler))
        {
            out.push(node);
            rest = rem;
            continue;
        }

        // Single-char italic *...* or _..._
        if rest.starts_with('*')
            && !rest.starts_with("**")
            && let Some((node, rem)) = try_delim(rest, "*", depth, MdNode::Italic)
        {
            out.push(node);
            rest = rem;
            continue;
        }
        if rest.starts_with('_')
            && !rest.starts_with("__")
            && let Some((node, rem)) = try_delim(rest, "_", depth, MdNode::Italic)
        {
            out.push(node);
            rest = rem;
            continue;
        }

        // Markdown link [label](https://...)
        if rest.starts_with('[')
            && let Some((node, rem)) = try_markdown_link(rest)
        {
            out.push(node);
            rest = rem;
            continue;
        }

        // Discord entities: <@id>, <@!id>, <@&id>, <#id>, <:name:id>, <a:name:id>, <t:unix:style>
        if rest.starts_with('<')
            && let Some((node, rem)) = try_discord_token(rest)
        {
            out.push(node);
            rest = rem;
            continue;
        }

        // Bare HTTP/HTTPS link
        if (rest.starts_with("https://") || rest.starts_with("http://"))
            && let Some((url, rem)) = take_url_token(rest)
        {
            out.push(MdNode::Link { label: None, url });
            rest = rem;
            continue;
        }

        let step = next_plain_chunk_len(rest);
        let chunk = &rest[..step];
        if let Some(MdNode::Text(prev)) = out.last_mut() {
            prev.push_str(chunk);
        } else {
            out.push(MdNode::Text(chunk.to_string()));
        }
        rest = &rest[step..];
    }

    out
}

fn try_delim<'a>(
    rest: &'a str,
    delim: &str,
    depth: usize,
    wrap: fn(Vec<MdNode>) -> MdNode,
) -> Option<(MdNode, &'a str)> {
    let inner_start = rest.strip_prefix(delim)?;
    let end_rel = inner_start.find(delim)?;
    if end_rel == 0 {
        return None;
    }
    let inner = &inner_start[..end_rel];
    if inner.contains('\n') {
        return None;
    }
    Some((
        wrap(parse_inline(inner, depth + 1)),
        &inner_start[end_rel + delim.len()..],
    ))
}

fn try_markdown_link(rest: &str) -> Option<(MdNode, &str)> {
    let close_bracket = rest.find("](")?;
    let label = &rest[1..close_bracket];
    if label.is_empty() || label.contains('\n') || label.contains('[') {
        return None;
    }
    let after_paren = &rest[close_bracket + 2..];
    let close_paren = after_paren.find(')')?;
    let url = after_paren[..close_paren].trim();
    if is_safe_https_url(url) {
        Some((
            MdNode::Link {
                label: Some(label.to_string()),
                url: url.to_string(),
            },
            &after_paren[close_paren + 1..],
        ))
    } else {
        None
    }
}

fn try_discord_token(rest: &str) -> Option<(MdNode, &str)> {
    let close = rest.find('>')?;
    if close > 64 {
        return None;
    }
    let inner = &rest[1..close];
    let after = &rest[close + 1..];

    if let Some(id) = inner.strip_prefix("@!").or_else(|| inner.strip_prefix('@')) {
        if let Some(role_id) = id.strip_prefix('&')
            && !role_id.is_empty()
            && role_id.bytes().all(|b| b.is_ascii_digit())
        {
            return Some((
                MdNode::Mention {
                    kind: MentionKind::Role,
                    id: role_id.to_string(),
                },
                after,
            ));
        }
        if !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) {
            return Some((
                MdNode::Mention {
                    kind: MentionKind::User,
                    id: id.to_string(),
                },
                after,
            ));
        }
    }

    if let Some(cid) = inner.strip_prefix('#')
        && !cid.is_empty()
        && cid.bytes().all(|b| b.is_ascii_digit())
    {
        return Some((
            MdNode::Mention {
                kind: MentionKind::Channel,
                id: cid.to_string(),
            },
            after,
        ));
    }

    if let Some(emoji_body) = inner.strip_prefix("a:").or_else(|| inner.strip_prefix(':'))
        && let Some((name, id)) = emoji_body.split_once(':')
        && !name.is_empty()
        && id.bytes().all(|b| b.is_ascii_digit())
    {
        return Some((
            MdNode::CustomEmoji {
                name: name.to_string(),
            },
            after,
        ));
    }

    if let Some(ts_body) = inner.strip_prefix("t:") {
        let secs_str = ts_body.split(':').next().unwrap_or(ts_body);
        if let Ok(unix) = secs_str.parse::<i64>() {
            return Some((MdNode::Timestamp { unix }, after));
        }
    }

    None
}

/// Renders parsed [`MdNode`] AST into `egui`, returning any link-open error for UI display.
pub fn render_markdown(
    ui: &mut egui::Ui,
    nodes: &[MdNode],
    ctx: &mut MarkdownRenderCtx<'_>,
) -> Option<String> {
    let mut link_err: Option<String> = None;
    let mut spoiler_counter: usize = 0;

    let mut idx = 0;
    while idx < nodes.len() {
        match &nodes[idx] {
            MdNode::CodeBlock(code) => {
                egui::Frame::NONE
                    .fill(Color32::from_rgb(30, 31, 34))
                    .stroke(egui::Stroke::new(1.0, Color32::from_rgb(43, 45, 49)))
                    .corner_radius(CornerRadius::same(4))
                    .inner_margin(egui::Margin::same(8))
                    .show(ui, |ui| {
                        ui.set_max_width(ui.available_width());
                        ui.label(
                            RichText::new(code)
                                .monospace()
                                .size(12.5)
                                .color(Color32::from_rgb(210, 215, 220)),
                        );
                    });
                idx += 1;
            }
            MdNode::Blockquote(children) => {
                egui::Frame::NONE
                    .fill(Color32::TRANSPARENT)
                    .inner_margin(egui::Margin::symmetric(0, 2))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let (bar_rect, _) =
                                ui.allocate_exact_size(egui::vec2(4.0, 18.0), egui::Sense::hover());
                            ui.painter().rect_filled(
                                bar_rect,
                                2.0,
                                Color32::from_rgb(78, 80, 88),
                            );
                            ui.add_space(6.0);
                            ui.vertical(|ui| {
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing.x = 0.0;
                                    render_inline_slice(
                                        ui,
                                        children,
                                        InlineStyle::default(),
                                        ctx,
                                        &mut spoiler_counter,
                                        &mut link_err,
                                    );
                                });
                            });
                        });
                    });
                idx += 1;
            }
            MdNode::Heading { level, children } => {
                let sz = match level {
                    1 => 18.0,
                    2 => 16.0,
                    _ => 14.5,
                };
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    render_inline_slice(
                        ui,
                        children,
                        InlineStyle {
                            bold: true,
                            size: sz,
                            ..InlineStyle::default()
                        },
                        ctx,
                        &mut spoiler_counter,
                        &mut link_err,
                    );
                });
                idx += 1;
            }
            _ => {
                let start = idx;
                while idx < nodes.len()
                    && !matches!(
                        nodes[idx],
                        MdNode::CodeBlock(_) | MdNode::Blockquote(_) | MdNode::Heading { .. }
                    )
                {
                    idx += 1;
                }
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    render_inline_slice(
                        ui,
                        &nodes[start..idx],
                        InlineStyle::default(),
                        ctx,
                        &mut spoiler_counter,
                        &mut link_err,
                    );
                });
            }
        }
    }

    link_err
}

#[derive(Clone, Copy)]
struct InlineStyle {
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
    size: f32,
}

impl Default for InlineStyle {
    fn default() -> Self {
        Self {
            bold: false,
            italic: false,
            underline: false,
            strike: false,
            size: 14.0,
        }
    }
}

fn render_inline_slice(
    ui: &mut egui::Ui,
    nodes: &[MdNode],
    style: InlineStyle,
    ctx: &mut MarkdownRenderCtx<'_>,
    spoiler_counter: &mut usize,
    link_err: &mut Option<String>,
) {
    let body_color = Color32::from_rgb(219, 222, 225);
    let code_bg = Color32::from_rgb(35, 36, 40);
    let link_color = Color32::from_rgb(0, 168, 252);

    for node in nodes {
        match node {
            MdNode::Text(t) => {
                let mut rt = RichText::new(t).size(style.size).color(if style.bold {
                    Color32::WHITE
                } else {
                    body_color
                });
                if style.bold {
                    rt = rt.strong();
                    if ctx.has_bold_font {
                        rt = rt.font(FontId::new(style.size, FontFamily::Name("bold".into())));
                    }
                }
                if style.italic {
                    rt = rt.italics();
                }
                if style.underline {
                    rt = rt.underline();
                }
                if style.strike {
                    rt = rt.strikethrough();
                }
                ui.label(rt);
            }
            MdNode::Bold(ch) => render_inline_slice(
                ui,
                ch,
                InlineStyle {
                    bold: true,
                    ..style
                },
                ctx,
                spoiler_counter,
                link_err,
            ),
            MdNode::Italic(ch) => render_inline_slice(
                ui,
                ch,
                InlineStyle {
                    italic: true,
                    ..style
                },
                ctx,
                spoiler_counter,
                link_err,
            ),
            MdNode::Underline(ch) => render_inline_slice(
                ui,
                ch,
                InlineStyle {
                    underline: true,
                    ..style
                },
                ctx,
                spoiler_counter,
                link_err,
            ),
            MdNode::Strike(ch) => render_inline_slice(
                ui,
                ch,
                InlineStyle {
                    strike: true,
                    ..style
                },
                ctx,
                spoiler_counter,
                link_err,
            ),
            MdNode::Spoiler(ch) => {
                let my_idx = *spoiler_counter;
                *spoiler_counter += 1;
                let key = (ctx.message_id.to_string(), my_idx);
                let revealed = ctx.revealed_spoilers.contains(&key);
                if revealed {
                    let resp = egui::Frame::NONE
                        .fill(Color32::from_rgb(65, 68, 75))
                        .corner_radius(CornerRadius::same(3))
                        .inner_margin(egui::Margin::symmetric(4, 0))
                        .show(ui, |ui| {
                            render_inline_slice(
                                ui,
                                ch,
                                style,
                                ctx,
                                spoiler_counter,
                                link_err,
                            );
                        });
                    if resp
                        .response
                        .interact(egui::Sense::click())
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .on_hover_text("Bấm để ẩn spoiler")
                        .clicked()
                    {
                        ctx.revealed_spoilers.remove(&key);
                    }
                } else if ui
                    .add(
                        egui::Button::new(
                            RichText::new("  spoiler  ")
                                .size(12.5)
                                .color(Color32::from_rgb(30, 31, 34)),
                        )
                        .fill(Color32::from_rgb(30, 31, 34))
                        .corner_radius(CornerRadius::same(3))
                        .small(),
                    )
                    .on_hover_text("Bấm để xem nội dung ẩn (spoiler)")
                    .clicked()
                {
                    ctx.revealed_spoilers.insert(key);
                }
            }
            MdNode::InlineCode(c) => {
                ui.label(
                    RichText::new(format!(" {c} "))
                        .monospace()
                        .size(12.5)
                        .background_color(code_bg)
                        .color(Color32::from_rgb(230, 232, 235)),
                );
            }
            MdNode::Link { label, url } => {
                let display = label.as_deref().unwrap_or(url.as_str());
                let resp = ui
                    .add(
                        egui::Button::new(RichText::new(display).size(style.size).color(link_color).underline())
                            .frame(false),
                    )
                    .on_hover_text(url);
                if resp.clicked()
                    && let Err(e) = open_safe_url(url)
                {
                    *link_err = Some(e);
                }
            }
            MdNode::Mention { kind, id } => {
                let mention_bg = Color32::from_rgba_unmultiplied(88, 101, 242, 76);
                let mention_fg = Color32::from_rgb(201, 205, 251);
                match kind {
                    MentionKind::User => {
                        let display_name = (ctx.resolve_user)(id)
                            .unwrap_or_else(|| format!("user-{}", &id[..id.len().min(4)]));
                        let resp = ui
                            .add(
                                egui::Button::new(
                                    RichText::new(format!(" @{display_name} "))
                                        .size(13.0)
                                        .background_color(mention_bg)
                                        .color(mention_fg),
                                )
                                .frame(false)
                                .min_size(egui::Vec2::ZERO),
                            )
                            .on_hover_text("Mở hồ sơ thành viên")
                            .on_hover_cursor(egui::CursorIcon::PointingHand);
                        if resp.clicked() {
                            ctx.clicked_action = Some(MarkdownClickAction::OpenProfile {
                                user_id: id.clone(),
                                display_name,
                            });
                        }
                    }
                    MentionKind::Channel => {
                        let resolved = (ctx.resolve_channel)(id);
                        let text = format!("#{}", resolved.unwrap_or_else(|| "kenh".to_string()));
                        let resp = ui
                            .add(
                                egui::Button::new(
                                    RichText::new(format!(" {text} "))
                                        .size(13.0)
                                        .background_color(mention_bg)
                                        .color(mention_fg),
                                )
                                .frame(false)
                                .min_size(egui::Vec2::ZERO),
                            )
                            .on_hover_text("Chuyển tới kênh này")
                            .on_hover_cursor(egui::CursorIcon::PointingHand);
                        if resp.clicked() {
                            ctx.clicked_action = Some(MarkdownClickAction::JumpChannel {
                                channel_id: id.clone(),
                            });
                        }
                    }
                    MentionKind::Role => {
                        let text = format!("@vai-tro-{}", &id[..id.len().min(4)]);
                        ui.label(
                            RichText::new(format!(" {text} "))
                                .size(13.0)
                                .background_color(mention_bg)
                                .color(mention_fg),
                        );
                    }
                }
            }
            MdNode::CustomEmoji { name } => {
                ui.label(
                    RichText::new(format!(":{name}:"))
                        .size(13.0)
                        .color(Color32::from_rgb(200, 205, 212)),
                );
            }
            MdNode::Timestamp { unix } => {
                ui.label(
                    RichText::new(format!(" {} ", format_unix_local(*unix)))
                        .size(12.5)
                        .background_color(code_bg)
                        .color(Color32::from_rgb(210, 215, 220)),
                );
            }
            MdNode::CodeBlock(_) | MdNode::Blockquote(_) | MdNode::Heading { .. } => {}
        }
    }
}

/// Extracts a safe URL token up to whitespace, trimming trailing sentence punctuation.
fn take_url_token(input: &str) -> Option<(String, &str)> {
    let end = input
        .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\''))
        .unwrap_or(input.len());
    let mut candidate = &input[..end];
    while candidate.ends_with(['.', ',', ';', '!', '?', ')']) {
        if candidate.ends_with(')') && candidate.contains('(') {
            break;
        }
        candidate = &candidate[..candidate.len() - 1];
    }
    if is_safe_https_url(candidate) {
        Some((candidate.to_string(), &input[candidate.len()..]))
    } else {
        None
    }
}

/// Advances at least one UTF-8 character past the current position to the next inline trigger.
fn next_plain_chunk_len(input: &str) -> usize {
    let mut iter = input.char_indices();
    let _ = iter.next();
    for (idx, ch) in iter {
        if matches!(ch, '`' | '*' | '_' | '~' | '|' | '[' | '<')
            || input[idx..].starts_with("https://")
            || input[idx..].starts_with("http://")
        {
            return idx;
        }
    }
    input.len()
}
