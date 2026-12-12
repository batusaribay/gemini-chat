use anyhow::Result;
use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, MouseEventKind,
};
use ratatui::{
    layout::{Constraint, Layout},
    style::{Color, Modifier, Style},
    text::{Line, Span, Text},
    widgets::{Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState, Wrap},
};
use std::{sync::mpsc, thread, time::Duration};

use crate::{instructions, markdown, rpc, sessions, usage};

enum Command {
    Ask(String),
}

enum Event_ {
    Delta(String),
    Done(Option<[String; 3]>),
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
}

pub fn run(
    chat: rpc::Chat,
    model: String,
    effort: String,
    markdown_on: bool,
    instruction_files: Vec<String>,
    saved: Option<sessions::Session>,
) -> Result<()> {
    let remaining = usage::Usage::load().remaining();
    let mut messages: Vec<Message> = saved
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
        .unwrap_or_default();
    messages.push(Message {
        role: Role::Note,
        text: "ctrl-m markdown, ctrl-i instructions, g/G scroll".to_string(),
    });
    let mut app = App {
        messages,
        input: String::new(),
        cursor: 0,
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
        session: saved,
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
    while let Ok(Command::Ask(prompt)) = commands.recv() {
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
                        // Keep the user's position if they scrolled up.
                        if app.follow {
                            app.scroll = u16::MAX;
                        }
                    }
                }
                Event_::Done(thread) => {
                    app.streaming = false;
                    app.abandoned = false;
                    let answer = app
                        .messages
                        .iter()
                        .rev()
                        .find(|message| matches!(message.role, Role::Model))
                        .map(|message| message.text.clone())
                        .unwrap_or_default();
                    let prompt = app.history.last().cloned().unwrap_or_default();
                    let session = app
                        .session
                        .get_or_insert_with(|| sessions::Session::new(&app.model, &app.effort));
                    session.push("user", &prompt);
                    session.push("model", &answer);
                    session.thread = thread;
                    let _ = session.save();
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
                MouseEventKind::ScrollDown => {
                    app.scroll = app.scroll.saturating_add(3);
                }
                _ => {}
            },
            _ => {}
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
            app.cursor = 0;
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
        KeyCode::Enter if key.modifiers.contains(KeyModifiers::ALT) => {
            app.input.insert(app.cursor, '\n');
            app.cursor += 1;
        }
        KeyCode::Char('j') if ctrl => {
            app.input.insert(app.cursor, '\n');
            app.cursor += 1;
        }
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
        KeyCode::Char('u') if ctrl => {
            app.follow = false;
            app.scroll = app.scroll.saturating_sub(5);
        }
        KeyCode::Char('d') if ctrl => {
            app.scroll = app.scroll.saturating_add(5);
        }
        KeyCode::Char('g') => {
            app.follow = false;
            app.scroll = 0;
        }
        KeyCode::Char('G') => app.follow = true,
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
        KeyCode::Left => {
            app.cursor = previous_boundary(&app.input, app.cursor);
        }
        KeyCode::Right => {
            app.cursor = next_boundary(&app.input, app.cursor);
        }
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
        KeyCode::Char(ch) => {
            app.input.insert(app.cursor, ch);
            app.cursor += ch.len_utf8();
        }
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

    let width = areas[0].width.max(10) as usize;
    let lines = wrap_lines(message_lines(app), width);
    let total = lines.len() as u16;
    let visible = areas[0].height;
    let max_scroll = total.saturating_sub(visible);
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
        areas[0],
    );
    let mut scrollbar = ScrollbarState::new(max_scroll as usize).position(app.scroll as usize);
    frame.render_stateful_widget(
        Scrollbar::new(ScrollbarOrientation::VerticalRight),
        areas[0],
        &mut scrollbar,
    );

    let mut input_lines: Vec<Line> = vec![Line::from(vec![
        Span::styled("> ", Style::default().add_modifier(Modifier::DIM)),
        Span::raw(app.input.clone()),
    ])];
    let _ = &mut input_lines;
    frame.render_widget(
        Paragraph::new(Text::from(input_lines)).wrap(Wrap { trim: false }),
        areas[1],
    );
    let (cursor_x, cursor_y) = cursor_position(app, areas[1]);
    frame.set_cursor_position((cursor_x, cursor_y));

    let mode = if app.markdown { "md" } else { "plain" };
    let state = if app.streaming {
        "streaming · esc stops"
    } else if app.follow {
        "idle · g top"
    } else {
        "scrolled · G follows"
    };
    let left = format!("{} · {}", app.model, app.effort);
    let right = format!("{} left · {} · {}", app.remaining, mode, state);
    let right_width = unicode_width::UnicodeWidthStr::width(right.as_str()) as u16;
    let columns =
        Layout::horizontal([Constraint::Min(0), Constraint::Length(right_width)]).split(areas[2]);
    frame.render_widget(
        Paragraph::new(left).style(Style::default().add_modifier(Modifier::BOLD)),
        columns[0],
    );
    frame.render_widget(
        Paragraph::new(right)
            .style(Style::default().add_modifier(Modifier::DIM))
            .alignment(ratatui::layout::Alignment::Right),
        columns[1],
    );
}

fn cursor_position(app: &App, area: ratatui::layout::Rect) -> (u16, u16) {
    use unicode_width::UnicodeWidthChar;
    let width = area.width.max(1) as usize;
    let mut column = 2usize; // "> "
    let mut row = 0usize;
    for ch in app.input[..app.cursor].chars() {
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
    let x = area.x + column.min(width.saturating_sub(1)) as u16;
    let y = (area.y + row as u16).min(area.y + area.height.saturating_sub(1));
    (x, y)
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

/// Word wraps styled lines to an exact width, so scroll offsets are real line
/// numbers instead of an estimate.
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
                    Some(last) if last.style == *style => {
                        last.content.to_mut().push(*ch);
                    }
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
