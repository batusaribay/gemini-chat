use anyhow::{Context, Result};
use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, MouseEventKind,
};
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span, Text},
    widgets::{Block, Clear, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState},
};
use std::{
    process::{Command as Process, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use crate::{markdown, rpc, sessions, usage};

enum Command {
    Ask(String),
    Thread(Option<[String; 3]>),
    Effort(rpc::Effort),
}

enum Event_ {
    Delta(String),
    Done(Option<[String; 3]>),
    Failed(String),
    Remaining(u32),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    You,
    Model,
    Note,
}

struct Message {
    role: Role,
    text: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    NewSession,
    Sessions,
    Markdown,
    Effort,
    Models,
    Budget,
    Instructions,
    Copy,
    Export,
    Retry,
    Help,
    Quit,
}

impl Action {
    const ALL: [Action; 12] = [
        Action::NewSession,
        Action::Sessions,
        Action::Markdown,
        Action::Effort,
        Action::Models,
        Action::Budget,
        Action::Instructions,
        Action::Copy,
        Action::Export,
        Action::Retry,
        Action::Help,
        Action::Quit,
    ];

    fn label(self) -> &'static str {
        match self {
            Action::NewSession => "new session",
            Action::Sessions => "sessions",
            Action::Markdown => "toggle markdown",
            Action::Effort => "cycle effort",
            Action::Models => "models",
            Action::Budget => "budget",
            Action::Instructions => "instructions",
            Action::Copy => "copy last answer",
            Action::Export => "export transcript",
            Action::Retry => "retry last prompt",
            Action::Help => "keys",
            Action::Quit => "quit",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Action::NewSession => "ctrl-n",
            Action::Sessions => "ctrl-l",
            Action::Markdown => "ctrl-m",
            Action::Effort => "ctrl-e",
            Action::Models => "ctrl-o",
            Action::Budget => "ctrl-b",
            Action::Instructions => "ctrl-i",
            Action::Copy => "ctrl-y",
            Action::Export => "ctrl-s",
            Action::Retry => "ctrl-r",
            Action::Help => "f1",
            Action::Quit => "ctrl-q",
        }
    }
}

#[derive(PartialEq, Eq)]
enum Overlay {
    None,
    Palette,
    Sessions,
    Models,
    Help,
}

struct App {
    messages: Vec<Message>,
    input: String,
    cursor: usize,
    history: Vec<String>,
    history_index: usize,
    streaming: bool,
    abandoned: bool,
    scroll: u16,
    follow: bool,
    markdown: bool,
    remaining: u32,
    model: String,
    effort: String,
    instructions: Vec<String>,
    session: Option<sessions::Session>,
    overlay: Overlay,
    filter: String,
    selected: usize,
    listing: Vec<sessions::Session>,
    notice: Option<(String, Instant)>,
}

pub fn run(
    chat: rpc::Chat,
    model: String,
    effort: String,
    markdown_on: bool,
    instruction_files: Vec<String>,
    saved: Option<sessions::Session>,
) -> Result<()> {
    let mut app = App {
        messages: saved
            .as_ref()
            .map(|session| {
                session
                    .messages
                    .iter()
                    .map(|message| Message {
                        role: if message.role == "user" {
                            Role::You
                        } else {
                            Role::Model
                        },
                        text: message.text.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default(),
        input: String::new(),
        cursor: 0,
        history: Vec::new(),
        history_index: 0,
        streaming: false,
        abandoned: false,
        scroll: 0,
        follow: true,
        markdown: markdown_on,
        remaining: usage::Usage::load().remaining(),
        model,
        effort,
        instructions: instruction_files,
        session: saved,
        overlay: Overlay::None,
        filter: String::new(),
        selected: 0,
        listing: Vec::new(),
        notice: None,
    };

    let (command_tx, command_rx) = mpsc::channel::<Command>();
    let (event_tx, event_rx) = mpsc::channel::<Event_>();
    thread::spawn(move || worker(chat, command_rx, event_tx));

    crossterm::execute!(std::io::stdout(), EnableMouseCapture)?;
    let mut terminal = ratatui::init();
    let result = event_loop(&mut terminal, &mut app, command_tx, event_rx);
    ratatui::restore();
    let _ = crossterm::execute!(std::io::stdout(), DisableMouseCapture);
    result
}

fn worker(mut chat: rpc::Chat, commands: mpsc::Receiver<Command>, events: mpsc::Sender<Event_>) {
    let mut usage = usage::Usage::load();
    while let Ok(command) = commands.recv() {
        match command {
            Command::Ask(prompt) => {
                let sender = events.clone();
                let result = chat.ask(&prompt, |delta| {
                    let _ = sender.send(Event_::Delta(delta.to_string()));
                    Ok(())
                });
                usage.record();
                match result {
                    Ok(()) => {
                        let _ = events.send(Event_::Done(chat.thread()));
                    }
                    Err(err) => {
                        let _ = events.send(Event_::Failed(format!("{err:#}")));
                    }
                }
                let _ = events.send(Event_::Remaining(usage.remaining()));
            }
            Command::Thread(thread) => chat.set_thread(thread),
            Command::Effort(effort) => {
                chat.set_effort(effort);
                chat.set_thread(None);
            }
        }
    }
}

fn event_loop(
    terminal: &mut ratatui::DefaultTerminal,
    app: &mut App,
    commands: mpsc::Sender<Command>,
    events: mpsc::Receiver<Event_>,
) -> Result<()> {
    loop {
        drain_events(app, &events);

        terminal.draw(|frame| draw(frame, app))?;

        if !event::poll(Duration::from_millis(50))? {
            continue;
        }
        match event::read()? {
            Event::Key(key) => {
                if key.kind != KeyEventKind::Press {
                    continue;
                }
                if !handle_key(app, key, &commands)? {
                    return Ok(());
                }
            }
            Event::Mouse(mouse) => match mouse.kind {
                MouseEventKind::ScrollUp => {
                    app.follow = false;
                    app.scroll = app.scroll.saturating_sub(3);
                }
                MouseEventKind::ScrollDown => app.scroll = app.scroll.saturating_add(3),
                _ => {}
            },
            _ => {}
        }
    }
}

fn drain_events(app: &mut App, events: &mpsc::Receiver<Event_>) {
    while let Ok(event) = events.try_recv() {
        match event {
            Event_::Delta(delta) => {
                if !app.abandoned {
                    if let Some(message) = app.messages.last_mut() {
                        if message.role == Role::Model {
                            message.text.push_str(&delta);
                        }
                    }
                    if app.follow {
                        app.scroll = u16::MAX;
                    }
                }
            }
            Event_::Done(thread) => {
                app.streaming = false;
                app.abandoned = false;
                save_turn(app, thread);
            }
            Event_::Failed(error) => {
                app.streaming = false;
                app.abandoned = false;
                app.messages.push(Message {
                    role: Role::Note,
                    text: error,
                });
            }
            Event_::Remaining(count) => app.remaining = count,
        }
    }
}

fn save_turn(app: &mut App, thread: Option<[String; 3]>) {
    let answer = app
        .messages
        .iter()
        .rev()
        .find(|message| message.role == Role::Model)
        .map(|message| message.text.clone())
        .unwrap_or_default();
    if answer.is_empty() {
        return;
    }
    let prompt = app.history.last().cloned().unwrap_or_default();
    let session = app
        .session
        .get_or_insert_with(|| sessions::Session::new(&app.model, &app.effort));
    session.push("user", &prompt);
    session.push("model", &answer);
    session.thread = thread;
    let _ = session.save();
}

fn handle_key(app: &mut App, key: KeyEvent, commands: &mpsc::Sender<Command>) -> Result<bool> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);

    if app.overlay != Overlay::None {
        return Ok(handle_overlay(app, key, commands));
    }

    match key.code {
        KeyCode::Char('q') if ctrl => return Ok(false),
        KeyCode::Char('d') if ctrl => return Ok(false),
        KeyCode::Char('c') if ctrl => {
            if app.input.is_empty() {
                return Ok(false);
            }
            app.input.clear();
            app.cursor = 0;
        }
        KeyCode::Char('p') if ctrl => open_palette(app),
        KeyCode::Char('l') if ctrl => open_sessions(app),
        KeyCode::Char('o') if ctrl => {
            app.overlay = Overlay::Models;
            app.selected = 0;
        }
        KeyCode::Char('m') if ctrl => {
            app.markdown = !app.markdown;
            notice(
                app,
                format!("markdown {}", if app.markdown { "on" } else { "off" }),
            );
        }
        KeyCode::Char('e') if ctrl => cycle_effort(app, commands),
        KeyCode::Char('n') if ctrl => new_session(app, commands),
        KeyCode::Char('b') if ctrl => {
            let usage = usage::Usage::load();
            notice(app, format!("{}/{} used today", usage.count, usage.limit));
        }
        KeyCode::Char('i') if ctrl => {
            let text = if app.instructions.is_empty() {
                "no instruction files".to_string()
            } else {
                app.instructions.join(", ")
            };
            notice(app, text);
        }
        KeyCode::Char('y') if ctrl => copy_answer(app),
        KeyCode::Char('s') if ctrl => export(app)?,
        KeyCode::Char('r') if ctrl => retry(app, commands),
        KeyCode::F(1) => app.overlay = Overlay::Help,
        KeyCode::Enter if key.modifiers.contains(KeyModifiers::ALT) => insert(app, '\n'),
        KeyCode::Char('j') if ctrl => insert(app, '\n'),
        KeyCode::Enter => send(app, commands),
        KeyCode::Esc => {
            if app.streaming {
                app.abandoned = true;
                app.streaming = false;
            }
        }
        KeyCode::PageUp => {
            app.follow = false;
            app.scroll = app.scroll.saturating_sub(10);
        }
        KeyCode::PageDown => app.scroll = app.scroll.saturating_add(10),
        KeyCode::Char('u') if ctrl => {
            app.follow = false;
            app.scroll = app.scroll.saturating_sub(5);
        }
        KeyCode::Char('d') if ctrl => app.scroll = app.scroll.saturating_add(5),
        KeyCode::Home if ctrl => {
            app.follow = false;
            app.scroll = 0;
        }
        KeyCode::End if ctrl => app.follow = true,
        KeyCode::Up => {
            if app.history_index > 0 {
                app.history_index -= 1;
                app.input = app.history[app.history_index].clone();
                app.cursor = app.input.len();
            }
        }
        KeyCode::Down => {
            if app.history_index + 1 < app.history.len() {
                app.history_index += 1;
                app.input = app.history[app.history_index].clone();
            } else {
                app.history_index = app.history.len();
                app.input.clear();
            }
            app.cursor = app.input.len();
        }
        KeyCode::Left => app.cursor = previous_boundary(&app.input, app.cursor),
        KeyCode::Right => app.cursor = next_boundary(&app.input, app.cursor),
        KeyCode::Home => app.cursor = 0,
        KeyCode::End => app.cursor = app.input.len(),
        KeyCode::Backspace => {
            if app.cursor > 0 {
                let previous = previous_boundary(&app.input, app.cursor);
                app.input.replace_range(previous..app.cursor, "");
                app.cursor = previous;
            }
        }
        KeyCode::Delete => {
            if app.cursor < app.input.len() {
                let next = next_boundary(&app.input, app.cursor);
                app.input.replace_range(app.cursor..next, "");
            }
        }
        KeyCode::Char(ch) => insert(app, ch),
        _ => {}
    }
    Ok(true)
}

fn handle_overlay(app: &mut App, key: KeyEvent, commands: &mpsc::Sender<Command>) -> bool {
    match key.code {
        KeyCode::Esc => {
            app.overlay = Overlay::None;
            app.filter.clear();
        }
        KeyCode::Up => app.selected = app.selected.saturating_sub(1),
        KeyCode::Down => app.selected = app.selected.saturating_add(1),
        KeyCode::Backspace => {
            if app.overlay == Overlay::Palette {
                app.filter.pop();
                app.selected = 0;
            }
        }
        KeyCode::Enter => match app.overlay {
            Overlay::Palette => {
                let actions = filtered(app);
                if let Some(action) = actions.get(app.selected).copied() {
                    app.overlay = Overlay::None;
                    app.filter.clear();
                    run_action(app, action, commands);
                }
            }
            Overlay::Sessions => {
                if let Some(session) = filtered_sessions(app).get(app.selected).cloned() {
                    resume(app, session, commands);
                }
            }
            Overlay::Models | Overlay::Help => app.overlay = Overlay::None,
            Overlay::None => {}
        },
        KeyCode::Char('n') if app.overlay == Overlay::Sessions => {
            new_session(app, commands);
        }
        KeyCode::Char('d') if app.overlay == Overlay::Sessions => {
            if let Some(session) = filtered_sessions(app).get(app.selected) {
                let _ = sessions::Session::delete(&session.id);
                app.listing = sessions::list();
                app.selected = app.selected.min(app.listing.len().saturating_sub(1));
            }
        }
        KeyCode::Char(ch) => {
            if app.overlay == Overlay::Palette && !key.modifiers.contains(KeyModifiers::CONTROL) {
                app.filter.push(ch);
                app.selected = 0;
            }
        }
        KeyCode::F(1) => app.overlay = Overlay::None,
        _ => {}
    }
    true
}

fn filtered(app: &App) -> Vec<Action> {
    let filter = app.filter.to_lowercase();
    Action::ALL
        .iter()
        .copied()
        .filter(|action| action.label().contains(&filter))
        .collect()
}

fn run_action(app: &mut App, action: Action, commands: &mpsc::Sender<Command>) {
    match action {
        Action::NewSession => new_session(app, commands),
        Action::Sessions => open_sessions(app),
        Action::Markdown => app.markdown = !app.markdown,
        Action::Effort => cycle_effort(app, commands),
        Action::Models => {
            app.overlay = Overlay::Models;
            app.selected = 0;
        }
        Action::Budget => {
            let usage = usage::Usage::load();
            notice(app, format!("{}/{} used today", usage.count, usage.limit));
        }
        Action::Instructions => {
            let text = if app.instructions.is_empty() {
                "no instruction files".to_string()
            } else {
                app.instructions.join(", ")
            };
            notice(app, text);
        }
        Action::Copy => copy_answer(app),
        Action::Export => {
            let _ = export(app);
        }
        Action::Retry => retry(app, commands),
        Action::Help => app.overlay = Overlay::Help,
        Action::Quit => {}
    }
}

fn open_palette(app: &mut App) {
    app.overlay = Overlay::Palette;
    app.filter.clear();
    app.selected = 0;
}

fn open_sessions(app: &mut App) {
    app.listing = sessions::list();
    app.overlay = Overlay::Sessions;
    app.selected = 0;
}

fn new_session(app: &mut App, commands: &mpsc::Sender<Command>) {
    app.messages.clear();
    app.session = None;
    app.overlay = Overlay::None;
    let _ = commands.send(Command::Thread(None));
    notice(app, "new session");
}

fn resume(app: &mut App, session: sessions::Session, commands: &mpsc::Sender<Command>) {
    app.messages = session
        .messages
        .iter()
        .map(|message| Message {
            role: if message.role == "user" {
                Role::You
            } else {
                Role::Model
            },
            text: message.text.clone(),
        })
        .collect();
    let _ = commands.send(Command::Thread(session.thread.clone()));
    app.session = Some(session);
    app.overlay = Overlay::None;
    app.follow = true;
}

fn cycle_effort(app: &mut App, commands: &mpsc::Sender<Command>) {
    let next = match app.effort.as_str() {
        "low" => rpc::Effort::Medium,
        "medium" => rpc::Effort::High,
        _ => rpc::Effort::Low,
    };
    app.effort = next.label().to_string();
    let _ = commands.send(Command::Effort(next));
    app.messages.clear();
    app.session = None;
    notice(app, format!("effort {}, new thread", next.label()));
}

fn send(app: &mut App, commands: &mpsc::Sender<Command>) {
    let prompt = app.input.trim().to_string();
    if prompt.is_empty() {
        return;
    }
    if app.streaming {
        notice(app, "still answering, esc stops");
        return;
    }
    if app.remaining == 0 {
        notice(app, "budget spent, run gemini-chat budget <n>");
        return;
    }
    app.history.push(prompt.clone());
    app.history_index = app.history.len();
    app.input.clear();
    app.cursor = 0;
    app.messages.push(Message {
        role: Role::You,
        text: prompt.clone(),
    });
    app.messages.push(Message {
        role: Role::Model,
        text: String::new(),
    });
    app.streaming = true;
    app.abandoned = false;
    app.follow = true;
    let _ = commands.send(Command::Ask(prompt));
}

fn retry(app: &mut App, commands: &mpsc::Sender<Command>) {
    let Some(prompt) = app.history.last().cloned() else {
        notice(app, "nothing to retry");
        return;
    };
    if app.streaming {
        return;
    }
    app.messages.push(Message {
        role: Role::Model,
        text: String::new(),
    });
    app.streaming = true;
    app.abandoned = false;
    app.follow = true;
    let _ = commands.send(Command::Ask(prompt));
}

fn copy_answer(app: &mut App) {
    let Some(text) = app
        .messages
        .iter()
        .rev()
        .find(|message| message.role == Role::Model)
        .map(|message| message.text.clone())
    else {
        notice(app, "no answer to copy");
        return;
    };
    let copied = copy_to_clipboard(&text);
    notice(
        app,
        if copied {
            "copied"
        } else {
            "clipboard unavailable"
        },
    );
}

fn copy_to_clipboard(text: &str) -> bool {
    for (program, args) in [
        ("wl-copy", &[][..]),
        ("xclip", &["-selection", "clipboard"][..]),
    ] {
        if let Ok(mut child) = Process::new(program)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                use std::io::Write;
                let _ = stdin.write_all(text.as_bytes());
            }
            if child.wait().map(|status| status.success()).unwrap_or(false) {
                return true;
            }
        }
    }
    false
}

fn export(app: &mut App) -> Result<()> {
    let id = app
        .session
        .as_ref()
        .map(|session| session.id.clone())
        .unwrap_or_else(|| "draft".to_string());
    let path = std::env::current_dir()?.join(format!("gemini-chat-{id}.md"));
    let title = app
        .session
        .as_ref()
        .map(|session| session.title.clone())
        .unwrap_or_else(|| "conversation".to_string());
    let mut body = format!("# {title}\n\n");
    for message in &app.messages {
        match message.role {
            Role::You => body.push_str(&format!("> {}\n\n", message.text.replace('\n', "\n> "))),
            Role::Model => body.push_str(&format!("{}\n\n", message.text)),
            Role::Note => {}
        }
    }
    std::fs::write(&path, body).context("write transcript")?;
    notice(app, format!("saved {}", path.display()));
    Ok(())
}

fn insert(app: &mut App, ch: char) {
    app.input.insert(app.cursor, ch);
    app.cursor += ch.len_utf8();
}

fn notice(app: &mut App, text: impl Into<String>) {
    app.notice = Some((text.into(), Instant::now()));
}

fn draw(frame: &mut ratatui::Frame, app: &mut App) {
    let area = frame.area();
    let width = area.width.max(10);
    let transient = app
        .notice
        .as_ref()
        .is_some_and(|(_, at)| at.elapsed() < Duration::from_secs(4));
    let transient_height = u16::from(transient);
    let input_limit = (area.height / 3).max(1);
    let input_height = wrapped_height(&[Line::from(format!("> {}", app.input))], width as usize)
        .clamp(1, input_limit);
    let message_height = area.height.saturating_sub(input_height + transient_height);

    let chunks: [Rect; 3] = Layout::vertical([
        Constraint::Length(message_height),
        Constraint::Length(transient_height),
        Constraint::Length(input_height),
    ])
    .areas(area);

    draw_messages(frame, app, chunks[0], width as usize);
    if transient {
        if let Some((text, _)) = &app.notice {
            frame.render_widget(
                Paragraph::new(text.as_str()).style(Style::default().add_modifier(Modifier::DIM)),
                chunks[1],
            );
        }
    }
    draw_input(frame, app, chunks[2]);

    match app.overlay {
        Overlay::None => {}
        Overlay::Palette => draw_palette(frame, app),
        Overlay::Sessions => draw_sessions(frame, app),
        Overlay::Models => draw_models(frame, app),
        Overlay::Help => draw_help(frame, app),
    }
}

fn draw_messages(frame: &mut ratatui::Frame, app: &mut App, area: Rect, width: usize) {
    let lines = wrap_lines(message_lines(app), width);
    let total = lines.len() as u16;
    let max_scroll = total.saturating_sub(area.height);
    if app.follow {
        app.scroll = max_scroll;
    } else {
        app.scroll = app.scroll.min(max_scroll);
        if app.scroll == max_scroll {
            app.follow = true;
        }
    }
    frame.render_widget(
        Paragraph::new(Text::from(lines)).scroll((app.scroll, 0)),
        area,
    );
    if total > area.height {
        let mut bar = ScrollbarState::new(max_scroll as usize).position(app.scroll as usize);
        frame.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::VerticalRight),
            area,
            &mut bar,
        );
    }
}

fn draw_input(frame: &mut ratatui::Frame, app: &mut App, area: Rect) {
    let width = area.width.max(1);
    let lines = wrap_lines(
        vec![Line::from(vec![
            Span::styled("> ", Style::default().fg(Color::Cyan)),
            Span::raw(app.input.clone()),
        ])],
        width as usize,
    );
    let total = lines.len() as u16;
    let offset = total.saturating_sub(area.height);
    frame.render_widget(Paragraph::new(Text::from(lines)).scroll((offset, 0)), area);

    let (column, row) = cursor_spot(&app.input, app.cursor, width as usize);
    let y = area.y + row.saturating_sub(offset);
    let x = area.x + column.min(width.saturating_sub(1));
    frame.set_cursor_position((x, y.min(area.bottom().saturating_sub(1))));
}

struct PanelRow {
    label: String,
    meta: String,
}

struct Panel<'a> {
    query: &'a str,
    cursor: usize,
    rows: Vec<PanelRow>,
    selected: usize,
    footer: &'a str,
    counter: String,
    empty: &'a str,
}

/// One overlay widget for commands, sessions, models and keys: a reverse video
/// slab sized to its content, a query row, a full width selection bar, and a
/// dim footer. Returns the cursor position for the query row.
fn draw_panel(frame: &mut ratatui::Frame, area: Rect, panel: Panel) -> (u16, u16) {
    use unicode_width::UnicodeWidthStr;

    let base = Style::default().add_modifier(Modifier::REVERSED);
    let dim = base.add_modifier(Modifier::DIM);

    let widest = panel
        .rows
        .iter()
        .map(|row| row.label.width() + row.meta.width() + 8)
        .max()
        .unwrap_or(40)
        .max(40);
    let width = widest.min(area.width.saturating_sub(4) as usize) as u16;
    let height = (panel.rows.len().max(1) + 4).min(area.height.saturating_sub(2) as usize) as u16;
    let rect = Rect::new(
        area.x + (area.width.saturating_sub(width)) / 2,
        area.y + (area.height.saturating_sub(height)) / 2,
        width,
        height,
    );

    frame.render_widget(Clear, rect);
    frame.render_widget(Block::default().style(base), rect);

    let query = format!("> {}", panel.query);
    frame.render_widget(
        Paragraph::new(query).style(base),
        Rect::new(rect.x + 1, rect.y + 1, rect.width.saturating_sub(2), 1),
    );

    let rows = height.saturating_sub(4) as usize;
    let top = if panel.rows.is_empty() {
        0
    } else {
        panel.selected.saturating_sub(rows.saturating_sub(1))
    };

    if panel.rows.is_empty() {
        frame.render_widget(
            Paragraph::new(panel.empty).style(dim),
            Rect::new(rect.x + 1, rect.y + 2, rect.width.saturating_sub(2), 1),
        );
    } else {
        for (index, row) in panel.rows.iter().enumerate().skip(top).take(rows) {
            let y = rect.y + 2 + (index - top) as u16;
            let row_rect = Rect::new(rect.x, y, rect.width, 1);
            let selected = index == panel.selected;
            let style = if selected {
                // Punch a normal strip out of the reversed slab: that is the
                // selection bar, edge to edge.
                frame.render_widget(Clear, row_rect);
                frame.render_widget(Block::default().style(Style::default()), row_rect);
                Style::default().add_modifier(Modifier::BOLD)
            } else {
                base
            };

            let meta_width = row.meta.width() as u16;
            let room = rect.width.saturating_sub(meta_width + 4) as usize;
            let label: String = row.label.chars().take(room).collect();
            frame.render_widget(
                Paragraph::new(label).style(style),
                Rect::new(rect.x + 1, y, rect.width.saturating_sub(2), 1),
            );
            if meta_width > 0 {
                frame.render_widget(
                    Paragraph::new(row.meta.clone()).style(style),
                    Rect::new(
                        rect.x + rect.width.saturating_sub(meta_width + 1),
                        y,
                        meta_width,
                        1,
                    ),
                );
            }
        }
    }

    let footer_y = rect.y + height.saturating_sub(1);
    let counter_width = panel.counter.width() as u16;
    frame.render_widget(
        Paragraph::new(panel.footer).style(dim),
        Rect::new(
            rect.x + 1,
            footer_y,
            rect.width.saturating_sub(counter_width + 3),
            1,
        ),
    );
    if counter_width > 0 {
        frame.render_widget(
            Paragraph::new(panel.counter).style(dim),
            Rect::new(
                rect.x + rect.width.saturating_sub(counter_width + 1),
                footer_y,
                counter_width,
                1,
            ),
        );
    }

    let before = &panel.query[..panel.cursor.min(panel.query.len())];
    let x = (rect.x + 3 + before.width() as u16).min(rect.right().saturating_sub(2));
    (x, rect.y + 1)
}

fn filtered_actions(app: &App) -> Vec<Action> {
    let filter = app.filter.to_lowercase();
    Action::ALL
        .iter()
        .copied()
        .filter(|action| action.label().contains(&filter) || action.key().contains(&filter))
        .collect()
}

fn filtered_sessions(app: &App) -> Vec<sessions::Session> {
    let filter = app.filter.to_lowercase();
    app.listing
        .iter()
        .filter(|session| filter.is_empty() || session.title.to_lowercase().contains(&filter))
        .cloned()
        .collect()
}

fn draw_palette(frame: &mut ratatui::Frame, app: &mut App) {
    let actions = filtered_actions(app);
    let rows = actions
        .iter()
        .map(|action| PanelRow {
            label: action.label().to_string(),
            meta: action.key().to_string(),
        })
        .collect();
    app.selected = app.selected.min(actions.len().saturating_sub(1));
    let (x, y) = draw_panel(
        frame,
        frame.area(),
        Panel {
            query: &app.filter,
            cursor: app.filter.len(),
            rows,
            selected: app.selected,
            footer: "enter run · esc close",
            counter: format!("{}", actions.len()),
            empty: "no matches",
        },
    );
    frame.set_cursor_position((x, y));
}

fn draw_sessions(frame: &mut ratatui::Frame, app: &mut App) {
    let listing = filtered_sessions(app);
    let rows = listing
        .iter()
        .map(|session| PanelRow {
            label: session.title.clone(),
            meta: format!("{} msgs", session.messages.len()),
        })
        .collect();
    app.selected = app.selected.min(listing.len().saturating_sub(1));
    let (x, y) = draw_panel(
        frame,
        frame.area(),
        Panel {
            query: &app.filter,
            cursor: app.filter.len(),
            rows,
            selected: app.selected,
            footer: "enter open · n new · d delete",
            counter: format!("{}", listing.len()),
            empty: "no sessions",
        },
    );
    frame.set_cursor_position((x, y));
}

fn draw_models(frame: &mut ratatui::Frame, app: &mut App) {
    let rows = vec![PanelRow {
        label: app.model.clone(),
        meta: app.effort.clone(),
    }];
    let (x, y) = draw_panel(
        frame,
        frame.area(),
        Panel {
            query: &app.filter,
            cursor: app.filter.len(),
            rows,
            selected: 0,
            footer: "enter close · esc close",
            counter: "1".to_string(),
            empty: "no models",
        },
    );
    frame.set_cursor_position((x, y));
}

fn draw_help(frame: &mut ratatui::Frame, app: &mut App) {
    let entries = [
        ("enter", "send"),
        ("alt+enter", "newline"),
        ("esc", "stop or close"),
        ("ctrl-p", "commands"),
        ("ctrl-l", "sessions"),
        ("ctrl-n", "new session"),
        ("ctrl-m", "markdown"),
        ("ctrl-e", "effort"),
        ("ctrl-o", "models"),
        ("ctrl-b", "budget"),
        ("ctrl-i", "instructions"),
        ("ctrl-y", "copy answer"),
        ("ctrl-s", "export"),
        ("ctrl-r", "retry"),
        ("ctrl-home", "top"),
        ("ctrl-end", "follow"),
        ("ctrl-c", "clear, then quit"),
        ("ctrl-q", "quit"),
    ];
    let filter = app.filter.to_lowercase();
    let rows: Vec<PanelRow> = entries
        .iter()
        .filter(|(key, what)| filter.is_empty() || key.contains(&filter) || what.contains(&filter))
        .map(|(key, what)| PanelRow {
            label: (*key).to_string(),
            meta: (*what).to_string(),
        })
        .collect();
    let (x, y) = draw_panel(
        frame,
        frame.area(),
        Panel {
            query: &app.filter,
            cursor: app.filter.len(),
            rows,
            selected: 0,
            footer: "esc close",
            counter: format!("{}", entries.len()),
            empty: "no matches",
        },
    );
    frame.set_cursor_position((x, y));
}

fn message_lines(app: &App) -> Vec<Line<'static>> {
    let mut lines: Vec<Line<'static>> = Vec::new();
    for message in &app.messages {
        let (marker, colour) = match message.role {
            Role::You => ("> ", Color::Cyan),
            Role::Model => ("  ", Color::Reset),
            Role::Note => ("! ", Color::Yellow),
        };
        let gutter = Span::styled(marker, Style::default().fg(colour));

        if app.markdown && message.role == Role::Model {
            let parsed = markdown::parse(&message.text);
            if parsed.is_empty() {
                lines.push(Line::from(vec![gutter.clone()]));
            }
            for (index, line) in parsed.into_iter().enumerate() {
                let mut spans = Vec::new();
                if index == 0 {
                    spans.push(gutter.clone());
                } else {
                    spans.push(Span::raw("  "));
                }
                for span in line {
                    spans.push(Span::styled(span.text, style_for(span.style)));
                }
                lines.push(Line::from(spans));
            }
        } else {
            for (index, text) in message.text.split('\n').enumerate() {
                let mut spans = Vec::new();
                if index == 0 {
                    spans.push(gutter.clone());
                } else {
                    spans.push(Span::raw("  "));
                }
                spans.push(Span::raw(text.to_string()));
                lines.push(Line::from(spans));
            }
        }
        lines.push(Line::from(""));
    }
    lines
}

fn style_for(style: markdown::Style) -> Style {
    match style {
        markdown::Style::Plain => Style::default(),
        markdown::Style::Bold | markdown::Style::Heading => Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
        markdown::Style::Italic => Style::default().add_modifier(Modifier::ITALIC),
        markdown::Style::Code | markdown::Style::Quote => Style::default().fg(Color::Yellow),
        markdown::Style::Dim => Style::default().add_modifier(Modifier::DIM),
        markdown::Style::Link => Style::default().fg(Color::Blue),
    }
}

fn wrap_lines(lines: Vec<Line<'static>>, width: usize) -> Vec<Line<'static>> {
    use unicode_width::UnicodeWidthChar;

    let width = width.max(1);
    let mut out: Vec<Line<'static>> = Vec::new();

    for line in lines {
        let chars: Vec<(char, Style)> = line
            .spans
            .into_iter()
            .flat_map(|span| {
                let style = span.style;
                span.content
                    .chars()
                    .map(move |ch| (ch, style))
                    .collect::<Vec<_>>()
            })
            .collect();

        if chars.is_empty() {
            out.push(Line::from(""));
            continue;
        }

        let mut start = 0;
        while start < chars.len() {
            let mut end = start;
            let mut used = 0usize;
            let mut last_space = None;
            while end < chars.len() {
                let advance = chars[end].0.width().unwrap_or(0);
                if used + advance > width {
                    break;
                }
                used += advance;
                if chars[end].0 == ' ' {
                    last_space = Some(end);
                }
                end += 1;
            }
            if end < chars.len() {
                if let Some(space) = last_space {
                    if space > start {
                        end = space;
                    }
                } else if end == start {
                    end = start + 1;
                }
            }

            let mut spans: Vec<Span<'static>> = Vec::new();
            for (ch, style) in &chars[start..end] {
                match spans.last_mut() {
                    Some(last) if last.style == *style => last.content.to_mut().push(*ch),
                    _ => spans.push(Span::styled(ch.to_string(), *style)),
                }
            }
            out.push(Line::from(spans));

            start = end;
            while start < chars.len() && chars[start].0 == ' ' {
                start += 1;
            }
        }
    }
    out
}

fn wrapped_height(lines: &[Line<'static>], width: usize) -> u16 {
    wrap_lines(lines.to_vec(), width).len() as u16
}

fn cursor_spot(input: &str, cursor: usize, width: usize) -> (u16, u16) {
    use unicode_width::UnicodeWidthChar;
    let width = width.max(1);
    let mut column = 2usize; // "> "
    let mut row = 0usize;
    for ch in input[..cursor].chars() {
        if ch == '\n' {
            row += 1;
            column = 0;
            continue;
        }
        let advance = ch.width().unwrap_or(0);
        if column + advance > width {
            row += 1;
            column = 0;
        }
        column += advance;
    }
    (column as u16, row as u16)
}

fn previous_boundary(text: &str, index: usize) -> usize {
    text[..index]
        .char_indices()
        .next_back()
        .map(|(position, _)| position)
        .unwrap_or(0)
}

fn next_boundary(text: &str, index: usize) -> usize {
    text[index..]
        .chars()
        .next()
        .map(|ch| index + ch.len_utf8())
        .unwrap_or(index)
}
