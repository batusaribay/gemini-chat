use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    layout::{Constraint, Layout},
    style::{Color, Modifier, Style},
    text::{Line, Span, Text},
    widgets::{Paragraph, Wrap},
};
use std::{sync::mpsc, thread, time::Duration};

use crate::{instructions, markdown, rpc, usage};

enum Command {
    Ask(String),
}

enum Event_ {
    Delta(String),
    Done,
    Failed(String),
    Remaining(u32),
}

enum Role {
    You,
    Model,
    Note,
}

struct Message {
    role: Role,
    text: String,
}

struct App {
    messages: Vec<Message>,
    input: String,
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
}

pub fn run(
    chat: rpc::Chat,
    model: String,
    effort: String,
    markdown_on: bool,
    instruction_files: Vec<String>,
) -> Result<()> {
    let remaining = usage::Usage::load().remaining();
    let mut app = App {
        messages: Vec::new(),
        input: String::new(),
        history: Vec::new(),
        history_index: 0,
        streaming: false,
        abandoned: false,
        scroll: 0,
        follow: true,
        markdown: markdown_on,
        remaining,
        model,
        effort,
        instructions: instruction_files,
    };

    let (command_tx, command_rx) = mpsc::channel::<Command>();
    let (event_tx, event_rx) = mpsc::channel::<Event_>();
    thread::spawn(move || worker(chat, command_rx, event_tx));

    let mut terminal = ratatui::init();
    let result = event_loop(&mut terminal, &mut app, command_tx, event_rx);
    ratatui::restore();
    result
}

fn worker(mut chat: rpc::Chat, commands: mpsc::Receiver<Command>, events: mpsc::Sender<Event_>) {
    let mut usage = usage::Usage::load();
    while let Ok(Command::Ask(prompt)) = commands.recv() {
        let sender = events.clone();
        let result = chat.ask(&prompt, |delta| {
            let _ = sender.send(Event_::Delta(delta.to_string()));
            Ok(())
        });
        usage.record();
        match result {
            Ok(()) => {
                let _ = events.send(Event_::Done);
            }
            Err(err) => {
                let _ = events.send(Event_::Failed(format!("{err:#}")));
            }
        }
        let _ = events.send(Event_::Remaining(usage.remaining()));
    }
}

fn event_loop(
    terminal: &mut ratatui::DefaultTerminal,
    app: &mut App,
    commands: mpsc::Sender<Command>,
    events: mpsc::Receiver<Event_>,
) -> Result<()> {
    loop {
        while let Ok(event) = events.try_recv() {
            match event {
                Event_::Delta(delta) => {
                    if !app.abandoned {
                        if let Some(message) = app.messages.last_mut() {
                            if matches!(message.role, Role::Model) {
                                message.text.push_str(&delta);
                            }
                        }
                        app.follow = true;
                    }
                }
                Event_::Done => {
                    app.streaming = false;
                    app.abandoned = false;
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

        terminal.draw(|frame| draw(frame, app))?;

        if !event::poll(Duration::from_millis(50))? {
            continue;
        }
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        if !handle_key(app, key, &commands)? {
            return Ok(());
        }
    }
}

fn handle_key(app: &mut App, key: KeyEvent, commands: &mpsc::Sender<Command>) -> Result<bool> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Char('d') if ctrl => return Ok(false),
        KeyCode::Char('c') if ctrl => {
            if app.input.is_empty() {
                return Ok(false);
            }
            app.input.clear();
        }
        KeyCode::Char('m') if ctrl => app.markdown = !app.markdown,
        KeyCode::Char('i') if ctrl => {
            let text = if app.instructions.is_empty() {
                "no instruction files loaded".to_string()
            } else {
                app.instructions.join("\n")
            };
            app.messages.push(Message {
                role: Role::Note,
                text,
            });
        }
        KeyCode::Enter if key.modifiers.contains(KeyModifiers::ALT) => app.input.push('\n'),
        KeyCode::Char('j') if ctrl => app.input.push('\n'),
        KeyCode::Enter => {
            let prompt = app.input.trim().to_string();
            if prompt.is_empty() {
                return Ok(true);
            }
            if app.streaming {
                app.messages.push(Message {
                    role: Role::Note,
                    text: "still answering; Esc stops it".to_string(),
                });
                return Ok(true);
            }
            if app.remaining == 0 {
                app.messages.push(Message {
                    role: Role::Note,
                    text: "daily budget spent; run `gemini-chat budget <n>`".to_string(),
                });
                return Ok(true);
            }
            app.history.push(prompt.clone());
            app.history_index = app.history.len();
            app.input.clear();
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
        KeyCode::PageDown => {
            app.scroll = app.scroll.saturating_add(10);
        }
        KeyCode::Up => {
            if app.history_index > 0 {
                app.history_index -= 1;
                app.input = app.history[app.history_index].clone();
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
        }
        KeyCode::Backspace => {
            app.input.pop();
        }
        KeyCode::Char(ch) => app.input.push(ch),
        _ => {}
    }
    Ok(true)
}

fn draw(frame: &mut ratatui::Frame, app: &mut App) {
    let areas: [ratatui::layout::Rect; 3] = Layout::vertical([
        Constraint::Min(3),
        Constraint::Length(3),
        Constraint::Length(1),
    ])
    .areas(frame.area());

    let width = areas[0].width.max(10);
    let lines = message_lines(app);
    let total = wrapped_height(&lines, width);
    let paragraph = Paragraph::new(Text::from(lines)).wrap(Wrap { trim: false });
    let visible = areas[0].height;
    let max_scroll = total.saturating_sub(visible);
    if app.follow {
        app.scroll = max_scroll;
    } else {
        app.scroll = app.scroll.min(max_scroll);
    }
    frame.render_widget(paragraph.scroll((app.scroll, 0)), areas[0]);

    let mut input_lines: Vec<Line> = app
        .input
        .split('\n')
        .map(|line| Line::from(line.to_string()))
        .collect();
    if input_lines.is_empty() {
        input_lines.push(Line::from(""));
    }
    let first = input_lines.remove(0);
    let mut prefixed = vec![Line::from(vec![
        Span::styled("> ", Style::default().add_modifier(Modifier::DIM)),
        first.spans.into_iter().next().unwrap_or_default(),
    ])];
    prefixed.extend(input_lines);
    frame.render_widget(
        Paragraph::new(Text::from(prefixed)).wrap(Wrap { trim: false }),
        areas[1],
    );

    let mode = if app.markdown { "md on" } else { "md off" };
    let state = if app.streaming { "streaming" } else { "idle" };
    let status = format!(
        "{} · {} effort · {} left · {} · {} · Ctrl-D quit",
        app.model, app.effort, app.remaining, mode, state
    );
    frame.render_widget(
        Paragraph::new(status).style(Style::default().add_modifier(Modifier::DIM)),
        areas[2],
    );
}

/// Ratatui 0.29 keeps Paragraph::line_count private, so estimate the wrapped
/// height to clamp scrolling.
fn wrapped_height(lines: &[Line<'static>], width: u16) -> u16 {
    use unicode_width::UnicodeWidthStr;
    let width = width.max(1) as usize;
    lines
        .iter()
        .map(|line| {
            let used: usize = line.spans.iter().map(|span| span.content.width()).sum();
            used.div_ceil(width).max(1) as u16
        })
        .sum()
}

fn message_lines(app: &App) -> Vec<Line<'static>> {
    let mut lines: Vec<Line<'static>> = Vec::new();
    for message in &app.messages {
        let (label, colour) = match message.role {
            Role::You => ("you: ", Color::Cyan),
            Role::Model => ("gemini: ", Color::Green),
            Role::Note => ("note: ", Color::Yellow),
        };
        let mut first = true;
        if app.markdown && matches!(message.role, Role::Model) {
            for line in markdown::parse(&message.text) {
                let mut spans: Vec<Span<'static>> = Vec::new();
                if first {
                    spans.push(Span::styled(
                        label,
                        Style::default().fg(colour).add_modifier(Modifier::BOLD),
                    ));
                    first = false;
                }
                for span in line {
                    spans.push(Span::styled(
                        span.text,
                        match span.style {
                            markdown::Style::Bold | markdown::Style::Heading => {
                                Style::default().add_modifier(Modifier::BOLD)
                            }
                            markdown::Style::Italic => {
                                Style::default().add_modifier(Modifier::ITALIC)
                            }
                            markdown::Style::Code
                            | markdown::Style::Dim
                            | markdown::Style::Quote => {
                                Style::default().add_modifier(Modifier::DIM)
                            }
                            markdown::Style::Link => Style::default().fg(Color::Blue),
                            markdown::Style::Plain => Style::default(),
                        },
                    ));
                }
                lines.push(Line::from(spans));
            }
        } else {
            for (index, text) in message.text.split('\n').enumerate() {
                let mut spans = Vec::new();
                if index == 0 {
                    spans.push(Span::styled(
                        label,
                        Style::default().fg(colour).add_modifier(Modifier::BOLD),
                    ));
                }
                spans.push(Span::raw(text.to_string()));
                lines.push(Line::from(spans));
            }
            if message.text.is_empty() {
                lines.push(Line::from(Span::styled(
                    label,
                    Style::default().fg(colour).add_modifier(Modifier::BOLD),
                )));
            }
        }
        lines.push(Line::from(""));
    }
    lines
}

#[allow(dead_code)]
fn load_instruction_summary() -> Vec<String> {
    instructions::load(None, true)
        .into_iter()
        .map(|item| format!("{} ({} bytes)", item.path.display(), item.text.len()))
        .collect()
}
