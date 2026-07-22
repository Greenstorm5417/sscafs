use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use chrono::{Local, TimeZone};
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use ratatui::Terminal;
use russh::{Channel, ChannelMsg};
use tracing::{info, warn};
use uuid::Uuid;

use super::input::{InputParser, Key, MouseKind};
use super::terminal::AnsiTerminal;
use crate::rate_limit::RateLimiter;
use crate::state::{
    AppState, ChatEvent, MessageType, SessionInfo, SessionKind, StoredMessage, TypingEvent,
};
use crate::util::{abbreviate_sha256, format_bytes, sanitize_text};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Chat,
    Search,
    Detail,
    Help,
}

pub struct ChatOptions {
    pub cols: u16,
    pub rows: u16,
    pub mouse: bool,
}

pub async fn run_chat_session(
    state: Arc<AppState>,
    mut channel: Channel<russh::server::Msg>,
    user_id: String,
    display_name: String,
    peer_addr: Option<String>,
    opts: ChatOptions,
) -> Result<()> {
    let session_id = state
        .sessions
        .register(SessionInfo {
            session_id: 0,
            user_id: user_id.clone(),
            display_name: display_name.clone(),
            peer_addr,
            kind: SessionKind::Chat,
        })
        .await;

    let _ = state.chat_events.send(ChatEvent::Presence);
    info!(user = %user_id, session_id, "chat session started");

    let page = state.configuration.server.history_page_size;
    let mut messages = state.database.recent_messages(page).await.unwrap_or_default();
    enrich_display_names(&state, &mut messages);

    let mut terminal = AnsiTerminal::new(opts.cols, opts.rows);
    terminal.enter(opts.mouse);
    flush_terminal(&mut channel, &mut terminal).await?;

    let mut ui = Terminal::new(terminal)?;
    let mut input = String::new();
    let mut parser = InputParser::new();
    let mut mode = Mode::Chat;
    let mut scroll_offset: usize = 0;
    let mut selected: Option<usize> = None;
    let mut search_query = String::new();
    let mut search_results: Vec<StoredMessage> = Vec::new();
    let mut search_idx: usize = 0;
    let mut detail_msg: Option<StoredMessage> = None;
    let mut typing_users: Vec<String> = Vec::new();
    let rate = RateLimiter::new();
    let mut last_typing_sent = std::time::Instant::now()
        .checked_sub(Duration::from_secs(10))
        .unwrap_or_else(std::time::Instant::now);

    let mut chat_rx = state.chat_events.subscribe();
    let mut typing_rx = state.typing_events.subscribe();

    let mut dirty = true;
    let mut running = true;
    let tick = tokio::time::interval(Duration::from_millis(200));
    tokio::pin!(tick);

    while running {
        if dirty {
            let online = state.sessions.online_user_count().await;
            let room = state.configuration.chat.room_name.clone();
            let host = state.configuration.chat.sftp_host.clone();
            draw_ui(
                &mut ui,
                &room,
                online,
                &messages,
                &input,
                &typing_users,
                scroll_offset,
                selected,
                mode,
                &search_query,
                &search_results,
                search_idx,
                detail_msg.as_ref(),
                &host,
                &display_name,
            )?;
            flush_terminal_from_ui(&mut channel, &mut ui).await?;
            dirty = false;
        }

        tokio::select! {
            _ = tick.tick() => {
                let active = state.typing.active(state.configuration.typing_timeout()).await;
                let names: Vec<String> = active
                    .into_iter()
                    .filter(|u| u != &user_id)
                    .filter_map(|uid| {
                        state.allowlist.values().find(|a| a.username == uid).map(|a| a.display_name.clone())
                    })
                    .collect();
                if names != typing_users {
                    typing_users = names;
                    dirty = true;
                }
                let _ = parser.flush_esc();
            }
            msg = channel.wait() => {
                match msg {
                    Some(ChannelMsg::Data { ref data }) => {
                        let keys = parser.push(data);
                        for key in keys {
                            let action = handle_key(
                                key,
                                &mut mode,
                                &mut input,
                                &mut scroll_offset,
                                &mut selected,
                                &mut search_query,
                                &mut search_results,
                                &mut search_idx,
                                &mut detail_msg,
                                &messages,
                                opts.mouse,
                            );
                            match action {
                                Action::Quit => {
                                    running = false;
                                }
                                Action::Send => {
                                    let text = input.trim().to_string();
                                    input.clear();
                                    state.typing.clear(&user_id).await;
                                    let _ = state.typing_events.send(TypingEvent {
                                        user_id: user_id.clone(),
                                        display_name: display_name.clone(),
                                        active: false,
                                    });
                                    if text.is_empty() {
                                        dirty = true;
                                        continue;
                                    }
                                    if text == "/help" {
                                        mode = Mode::Help;
                                        dirty = true;
                                        continue;
                                    }
                                    if text == "/search" || text.starts_with("/search ") {
                                        mode = Mode::Search;
                                        search_query = text.strip_prefix("/search").unwrap_or("").trim().to_string();
                                        if !search_query.is_empty() {
                                            search_results = run_search(&state, &search_query).await;
                                            search_idx = 0;
                                        }
                                        dirty = true;
                                        continue;
                                    }
                                    let max_bytes = state
                                        .configuration
                                        .limits
                                        .maximum_message_bytes
                                        .min(state.configuration.chat.maximum_message_bytes);
                                    if text.len() > max_bytes {
                                        warn!(user = %user_id, "message too long");
                                        dirty = true;
                                        continue;
                                    }
                                    if !rate.check_window(
                                        &format!("msg:{user_id}"),
                                        state.configuration.limits.messages_per_10_seconds,
                                        Duration::from_secs(10),
                                    ) {
                                        warn!(user = %user_id, "message rate limit");
                                        dirty = true;
                                        continue;
                                    }
                                    let content = sanitize_text(&text);
                                    let now = chrono::Utc::now().timestamp();
                                    let uuid = Uuid::new_v4().to_string();
                                    match state
                                        .database
                                        .insert_message(&uuid, &user_id, MessageType::Text, Some(&content), now, None)
                                        .await
                                    {
                                        Ok(mut msg) => {
                                            msg.display_name = display_name.clone();
                                            let _ = state.chat_events.send(ChatEvent::Message(msg));
                                        }
                                        Err(e) => warn!(error = %e, "failed to store message"),
                                    }
                                    dirty = true;
                                }
                                Action::Typing => {
                                    if !input.is_empty()
                                        && last_typing_sent.elapsed() > Duration::from_millis(500)
                                        && rate.check(
                                            &format!("typing:{user_id}"),
                                            state.configuration.limits.typing_events_per_second as f64,
                                            state.configuration.limits.typing_events_per_second as f64,
                                        )
                                    {
                                        state.typing.set_typing(&user_id).await;
                                        let _ = state.typing_events.send(TypingEvent {
                                            user_id: user_id.clone(),
                                            display_name: display_name.clone(),
                                            active: true,
                                        });
                                        last_typing_sent = std::time::Instant::now();
                                    } else if input.is_empty() {
                                        state.typing.clear(&user_id).await;
                                        let _ = state.typing_events.send(TypingEvent {
                                            user_id: user_id.clone(),
                                            display_name: display_name.clone(),
                                            active: false,
                                        });
                                    }
                                    dirty = true;
                                }
                                Action::SearchRun => {
                                    search_results = run_search(&state, &search_query).await;
                                    search_idx = 0;
                                    dirty = true;
                                }
                                Action::LoadOlder => {
                                    if let Some(first) = messages.first() {
                                        let older = state
                                            .database
                                            .messages_before(first.id, page)
                                            .await
                                            .unwrap_or_default();
                                        if !older.is_empty() {
                                            let mut older = older;
                                            enrich_display_names(&state, &mut older);
                                            let added = older.len();
                                            older.append(&mut messages);
                                            messages = older;
                                            scroll_offset = scroll_offset.saturating_add(added);
                                        }
                                    }
                                    dirty = true;
                                }
                                Action::Redraw => dirty = true,
                                Action::None => {}
                            }
                        }
                    }
                    Some(ChannelMsg::WindowChange { col_width, row_height, .. }) => {
                        ui.backend_mut().resize(col_width as u16, row_height as u16);
                        let _ = ui.resize(ratatui::layout::Rect {
                            x: 0,
                            y: 0,
                            width: col_width as u16,
                            height: row_height as u16,
                        });
                        dirty = true;
                    }
                    Some(ChannelMsg::Eof) | None | Some(ChannelMsg::Close) => {
                        running = false;
                    }
                    _ => {}
                }
            }
            event = chat_rx.recv() => {
                match event {
                    Ok(ChatEvent::Message(msg)) => {
                        let mut msg = msg;
                        if msg.display_name.is_empty() {
                            enrich_one(&state, &mut msg);
                        }
                        let at_bottom = scroll_offset == 0;
                        messages.push(msg);
                        if !at_bottom {
                            scroll_offset = scroll_offset.saturating_add(1);
                        }
                        dirty = true;
                    }
                    Ok(ChatEvent::Presence) => dirty = true,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => dirty = true,
                    Err(_) => {}
                }
            }
            event = typing_rx.recv() => {
                if event.is_ok() {
                    dirty = true;
                }
            }
        }
    }

    state.typing.clear(&user_id).await;
    let _ = state.typing_events.send(TypingEvent {
        user_id: user_id.clone(),
        display_name: display_name.clone(),
        active: false,
    });
    state.sessions.unregister(session_id).await;
    let _ = state.chat_events.send(ChatEvent::Presence);

    ui.backend_mut().leave();
    let _ = flush_terminal_from_ui(&mut channel, &mut ui).await;
    let _ = channel.eof().await;
    let _ = channel.close().await;
    info!(user = %user_id, session_id, "chat session ended");
    Ok(())
}

enum Action {
    None,
    Redraw,
    Send,
    Typing,
    SearchRun,
    LoadOlder,
    Quit,
}

fn handle_key(
    key: Key,
    mode: &mut Mode,
    input: &mut String,
    scroll_offset: &mut usize,
    selected: &mut Option<usize>,
    search_query: &mut String,
    search_results: &mut Vec<StoredMessage>,
    search_idx: &mut usize,
    detail_msg: &mut Option<StoredMessage>,
    messages: &[StoredMessage],
    mouse: bool,
) -> Action {
    match *mode {
        Mode::Help => {
            if matches!(key, Key::Esc | Key::Char('q') | Key::Enter | Key::Ctrl('c')) {
                *mode = Mode::Chat;
                return Action::Redraw;
            }
            Action::None
        }
        Mode::Detail => {
            if matches!(key, Key::Esc | Key::Char('q') | Key::Enter) {
                *mode = Mode::Chat;
                *detail_msg = None;
                return Action::Redraw;
            }
            Action::None
        }
        Mode::Search => match key {
            Key::Esc => {
                *mode = Mode::Chat;
                Action::Redraw
            }
            Key::Ctrl('c') => Action::Quit,
            Key::Enter => {
                if let Some(msg) = search_results.get(*search_idx) {
                    *detail_msg = Some(msg.clone());
                    *mode = Mode::Detail;
                }
                Action::Redraw
            }
            Key::Down | Key::Ctrl('n') => {
                if !search_results.is_empty() {
                    *search_idx = (*search_idx + 1) % search_results.len();
                }
                Action::Redraw
            }
            Key::Up | Key::Ctrl('p') => {
                if !search_results.is_empty() {
                    *search_idx = if *search_idx == 0 {
                        search_results.len() - 1
                    } else {
                        *search_idx - 1
                    };
                }
                Action::Redraw
            }
            Key::Backspace => {
                search_query.pop();
                Action::SearchRun
            }
            Key::Char(c) => {
                search_query.push(c);
                Action::SearchRun
            }
            _ => Action::None,
        },
        Mode::Chat => match key {
            Key::Ctrl('c') | Key::Ctrl('d') => Action::Quit,
            Key::Esc => {
                if !input.is_empty() {
                    input.clear();
                    Action::Typing
                } else {
                    Action::None
                }
            }
            Key::Enter => Action::Send,
            Key::Backspace => {
                input.pop();
                Action::Typing
            }
            Key::Char('/') if input.is_empty() => {
                input.push('/');
                Action::Typing
            }
            Key::Char(c) => {
                input.push(c);
                Action::Typing
            }
            Key::PageUp | Key::Up => {
                *scroll_offset = scroll_offset.saturating_add(3);
                Action::LoadOlder
            }
            Key::PageDown | Key::Down => {
                *scroll_offset = scroll_offset.saturating_sub(3);
                Action::Redraw
            }
            Key::Home => {
                *scroll_offset = messages.len().saturating_sub(1);
                Action::LoadOlder
            }
            Key::End => {
                *scroll_offset = 0;
                Action::Redraw
            }
            Key::Ctrl('f') => {
                *mode = Mode::Search;
                search_query.clear();
                search_results.clear();
                *search_idx = 0;
                Action::Redraw
            }
            Key::Ctrl('o') => {
                if let Some(idx) = *selected {
                    if let Some(msg) = messages.get(idx) {
                        *detail_msg = Some(msg.clone());
                        *mode = Mode::Detail;
                    }
                } else if let Some(msg) = messages.last() {
                    *detail_msg = Some(msg.clone());
                    *mode = Mode::Detail;
                }
                Action::Redraw
            }
            Key::Tab => {
                *mode = Mode::Help;
                Action::Redraw
            }
            Key::Mouse(ev) if mouse => {
                if matches!(ev.kind, MouseKind::ScrollUp) {
                    *scroll_offset = scroll_offset.saturating_add(2);
                    Action::LoadOlder
                } else if matches!(ev.kind, MouseKind::ScrollDown) {
                    *scroll_offset = scroll_offset.saturating_sub(2);
                    Action::Redraw
                } else {
                    Action::None
                }
            }
            _ => Action::None,
        },
    }
}

async fn run_search(state: &AppState, query: &str) -> Vec<StoredMessage> {
    let mut results = state
        .database
        .search_messages(query, None, None, None, 50)
        .await
        .unwrap_or_default();
    enrich_display_names(state, &mut results);
    results
}

fn enrich_display_names(state: &AppState, messages: &mut [StoredMessage]) {
    for m in messages.iter_mut() {
        enrich_one(state, m);
    }
}

fn enrich_one(state: &AppState, m: &mut StoredMessage) {
    if let Some(u) = state.allowlist.values().find(|a| a.username == m.user_id) {
        m.display_name = u.display_name.clone();
    } else if m.display_name.is_empty() {
        m.display_name = m.user_id.clone();
    }
}

fn draw_ui(
    ui: &mut Terminal<AnsiTerminal>,
    room: &str,
    online: usize,
    messages: &[StoredMessage],
    input: &str,
    typing_users: &[String],
    scroll_offset: usize,
    selected: Option<usize>,
    mode: Mode,
    search_query: &str,
    search_results: &[StoredMessage],
    search_idx: usize,
    detail: Option<&StoredMessage>,
    sftp_host: &str,
    me: &str,
) -> Result<()> {
    ui.draw(|f| {
        let area = f.area();
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(3),
                Constraint::Min(3),
                Constraint::Length(3),
            ])
            .split(area);

        let title = Paragraph::new(Line::from(vec![
            Span::styled(
                format!(" {room}"),
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(" ".repeat(
                area.width
                    .saturating_sub(room.len() as u16 + 20)
                    .min(80) as usize,
            )),
            Span::styled(
                format!("{online} users online "),
                Style::default().fg(Color::DarkGray),
            ),
        ]))
        .block(Block::default().borders(Borders::ALL));
        f.render_widget(title, chunks[0]);

        let msg_area = chunks[1];
        let visible_h = msg_area.height.saturating_sub(2) as usize;
        let lines = render_message_lines(messages, selected, me);
        let total = lines.len();
        let end = total.saturating_sub(scroll_offset);
        let start = end.saturating_sub(visible_h);
        let view: Vec<Line> = lines[start..end].to_vec();

        let mut typing_line = String::new();
        if !typing_users.is_empty() {
            typing_line = if typing_users.len() == 1 {
                format!("{} is typing…", typing_users[0])
            } else {
                format!("{} are typing…", typing_users.join(", "))
            };
        }

        let mut body_lines = view;
        if !typing_line.is_empty() {
            body_lines.push(Line::from(Span::styled(
                typing_line,
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::ITALIC),
            )));
        }

        let messages_widget = Paragraph::new(body_lines)
            .block(Block::default().borders(Borders::ALL))
            .wrap(Wrap { trim: false });
        f.render_widget(messages_widget, msg_area);

        let prompt = match mode {
            Mode::Search => format!(" Search: {search_query}"),
            _ => format!(" > {input}"),
        };
        let input_widget = Paragraph::new(prompt).block(
            Block::default()
                .borders(Borders::ALL)
                .title(match mode {
                    Mode::Chat => " Message  (^F search · Tab help · ^C quit) ",
                    Mode::Search => " Search  (Enter open · Esc cancel) ",
                    Mode::Detail => " Detail ",
                    Mode::Help => " Help ",
                }),
        );
        f.render_widget(input_widget, chunks[2]);

        if mode == Mode::Search && !search_results.is_empty() {
            let popup = centered_rect(70, 50, area);
            f.render_widget(Clear, popup);
            let items: Vec<Line> = search_results
                .iter()
                .enumerate()
                .map(|(i, m)| {
                    let mark = if i == search_idx { ">" } else { " " };
                    let preview = m.content.clone().unwrap_or_default();
                    Line::from(format!(
                        "{mark} {} {}: {}",
                        format_time(m.created_at),
                        m.display_name,
                        sanitize_text(&preview)
                    ))
                })
                .collect();
            f.render_widget(
                Paragraph::new(items).block(
                    Block::default()
                        .borders(Borders::ALL)
                        .title(" Search results "),
                ),
                popup,
            );
        }

        if mode == Mode::Detail {
            if let Some(msg) = detail {
                let popup = centered_rect(72, 60, area);
                f.render_widget(Clear, popup);
                let text = detail_text(msg, sftp_host);
                f.render_widget(
                    Paragraph::new(text)
                        .block(Block::default().borders(Borders::ALL).title(" Message "))
                        .wrap(Wrap { trim: false }),
                    popup,
                );
            }
        }

        if mode == Mode::Help {
            let popup = centered_rect(70, 55, area);
            f.render_widget(Clear, popup);
            let help = vec![
                Line::from("sscafs — simple SSH chat and file server"),
                Line::from(""),
                Line::from("Enter          send message"),
                Line::from("Ctrl+F         search history"),
                Line::from("/search q      search from input"),
                Line::from("Ctrl+O         open selected / latest detail"),
                Line::from("Up/PageUp      scroll back (loads older)"),
                Line::from("Down/PageDown  scroll forward"),
                Line::from("Tab            this help"),
                Line::from("Ctrl+C         disconnect"),
                Line::from(""),
                Line::from(format!("Files: sftp files@{sftp_host}")),
            ];
            f.render_widget(
                Paragraph::new(help).block(Block::default().borders(Borders::ALL).title(" Help ")),
                popup,
            );
        }
    })?;
    Ok(())
}

fn render_message_lines(
    messages: &[StoredMessage],
    selected: Option<usize>,
    _me: &str,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    for (idx, m) in messages.iter().enumerate() {
        let sel = selected == Some(idx);
        let style = if sel {
            Style::default().add_modifier(Modifier::REVERSED)
        } else {
            Style::default()
        };
        let time = format_time(m.created_at);
        match m.message_type {
            MessageType::Text => {
                let name = sanitize_text(&m.display_name);
                let content = sanitize_text(m.content.as_deref().unwrap_or(""));
                lines.push(Line::from(Span::styled(
                    format!("{time}  {name}"),
                    style.fg(Color::Green).add_modifier(Modifier::BOLD),
                )));
                lines.push(Line::from(Span::styled(
                    format!("       {content}"),
                    style.fg(Color::White),
                )));
                lines.push(Line::from(""));
            }
            MessageType::FileUpload => {
                let name = sanitize_text(&m.display_name);
                let file = sanitize_text(m.content.as_deref().unwrap_or("file"));
                let size = m
                    .file_size
                    .map(|s| format_bytes(s as u64))
                    .unwrap_or_else(|| "?".into());
                let sha = m
                    .file_sha256
                    .as_deref()
                    .map(abbreviate_sha256)
                    .unwrap_or_else(|| "…".into());
                lines.push(Line::from(Span::styled(
                    format!("{time}  {name} uploaded {file}"),
                    style.fg(Color::Magenta).add_modifier(Modifier::BOLD),
                )));
                lines.push(Line::from(Span::styled(
                    format!("       {size} · SHA-256: {sha}"),
                    style.fg(Color::DarkGray),
                )));
                lines.push(Line::from(""));
            }
            MessageType::System => {
                let content = sanitize_text(m.content.as_deref().unwrap_or(""));
                lines.push(Line::from(Span::styled(
                    format!("{time}  {content}"),
                    style.fg(Color::DarkGray).add_modifier(Modifier::ITALIC),
                )));
                lines.push(Line::from(""));
            }
        }
    }
    lines
}

fn detail_text(msg: &StoredMessage, sftp_host: &str) -> String {
    match msg.message_type {
        MessageType::FileUpload => {
            let file = msg.content.clone().unwrap_or_default();
            let size = msg
                .file_size
                .map(|s| format_bytes(s as u64))
                .unwrap_or_else(|| "?".into());
            let sha = msg.file_sha256.clone().unwrap_or_default();
            format!(
                "Filename: {}\nUploader: {}\nUploaded: {}\nSize: {}\nSHA-256: {}\nFile ID: {}\n\nDownload with:\nsftp files@{}\nget {}",
                sanitize_text(&file),
                sanitize_text(&msg.display_name),
                format_time(msg.created_at),
                size,
                sha,
                msg.file_id.clone().unwrap_or_default(),
                sftp_host,
                sanitize_text(&file),
            )
        }
        _ => format!(
            "From: {}\nAt: {}\n\n{}",
            sanitize_text(&msg.display_name),
            format_time(msg.created_at),
            sanitize_text(msg.content.as_deref().unwrap_or("")),
        ),
    }
}

fn format_time(ts: i64) -> String {
    Local
        .timestamp_opt(ts, 0)
        .single()
        .map(|t| t.format("%H:%M").to_string())
        .unwrap_or_else(|| "--:--".into())
}

fn centered_rect(percent_x: u16, percent_y: u16, area: Rect) -> Rect {
    let popup = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(area);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(popup[1])[1]
}

async fn flush_terminal(
    channel: &mut Channel<russh::server::Msg>,
    term: &mut AnsiTerminal,
) -> Result<()> {
    let bytes = term.take_bytes();
    if !bytes.is_empty() {
        channel.data(&bytes[..]).await?;
    }
    Ok(())
}

async fn flush_terminal_from_ui(
    channel: &mut Channel<russh::server::Msg>,
    ui: &mut Terminal<AnsiTerminal>,
) -> Result<()> {
    let bytes = ui.backend_mut().take_bytes();
    if !bytes.is_empty() {
        channel.data(&bytes[..]).await?;
    }
    Ok(())
}
