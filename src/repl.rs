use anyhow::Result;
use crossterm::{
    cursor,
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    execute, terminal,
};
use std::io::{BufRead, IsTerminal, Write};

use crate::{markdown, rpc, sessions, usage};

/// A deliberately dumb frontend: a prompt, a line, an answer. Ctrl-D quits,
/// Ctrl-C clears the line, and there are no commands to remember.
pub fn run(
    chat: &mut rpc::Chat,
    markdown_on: bool,
    mut saved: Option<sessions::Session>,
) -> Result<()> {
    if !std::io::stdin().is_terminal() {
        return run_piped(chat, markdown_on, saved);
    }

    let mut history: Vec<String> = Vec::new();
    let mut usage = usage::Usage::load();
    let mut overridden = false;

    loop {
        let Some(line) = read_line("> ", &history)? else {
            return Ok(());
        };
        let prompt = line.trim().to_string();
        if prompt.is_empty() {
            continue;
        }

        if usage.spent() && !overridden {
            println!(
                "daily budget spent: {}/{} upstream calls today.",
                usage.count, usage.limit
            );
            let answer = read_line("continue anyway? [y/N] ", &[])?;
            if !matches!(answer.as_deref().map(str::trim), Some("y" | "Y" | "yes")) {
                return Ok(());
            }
            overridden = true;
        }

        history.push(prompt.clone());
        let mut buffer = String::new();
        let result = chat.ask(&prompt, |delta| {
            buffer.push_str(delta);
            if markdown_on {
                Ok(())
            } else {
                rpc::print_delta(delta)
            }
        });
        if markdown_on && result.is_ok() {
            println!("{}", markdown::ansi(&buffer));
        }
        usage.record();
        if result.is_ok() {
            save_turn(&mut saved, chat, &prompt, &buffer);
        } else if let Err(err) = result {
            eprintln!("error: {err:#}");
        }
        println!();
    }
}

/// Piped stdin has no key events, so read whole lines and skip the editor.
fn run_piped(
    chat: &mut rpc::Chat,
    markdown_on: bool,
    mut saved: Option<sessions::Session>,
) -> Result<()> {
    let mut usage = usage::Usage::load();
    let overridden = false;
    for line in std::io::stdin().lock().lines() {
        let prompt = line?.trim().to_string();
        if prompt.is_empty() {
            continue;
        }
        if usage.spent() && !overridden {
            println!(
                "daily budget spent: {}/{} upstream calls today.",
                usage.count, usage.limit
            );
            return Ok(());
        }
        let mut buffer = String::new();
        let result = chat.ask(&prompt, |delta| {
            buffer.push_str(delta);
            if markdown_on {
                Ok(())
            } else {
                rpc::print_delta(delta)
            }
        });
        if markdown_on && result.is_ok() {
            println!("{}", markdown::ansi(&buffer));
        }
        result?;
        usage.record();
        save_turn(&mut saved, chat, &prompt, &buffer);
        println!();
    }
    Ok(())
}

fn read_line(prompt: &str, history: &[String]) -> Result<Option<String>> {
    use unicode_width::UnicodeWidthStr;

    terminal::enable_raw_mode()?;
    let mut buffer = String::new();
    let mut cursor = 0usize;
    let mut index = history.len();

    let outcome = loop {
        let mut out = std::io::stdout();
        execute!(
            out,
            cursor::MoveToColumn(0),
            terminal::Clear(terminal::ClearType::CurrentLine)
        )?;
        write!(out, "{prompt}{buffer}")?;
        let back = buffer[cursor..].width();
        if back > 0 {
            execute!(out, cursor::MoveLeft(back as u16))?;
        }
        out.flush()?;

        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Enter => break Some(buffer.clone()),
            KeyCode::Char('c') if ctrl => break Some(String::new()),
            KeyCode::Char('d') if ctrl => break None,
            KeyCode::Char('u') if ctrl => {
                buffer.clear();
                cursor = 0;
            }
            KeyCode::Char('a') if ctrl => cursor = 0,
            KeyCode::Char('e') if ctrl => cursor = buffer.len(),
            KeyCode::Left => cursor = previous_boundary(&buffer, cursor),
            KeyCode::Right => cursor = next_boundary(&buffer, cursor),
            KeyCode::Home => cursor = 0,
            KeyCode::End => cursor = buffer.len(),
            KeyCode::Backspace => {
                if cursor > 0 {
                    let previous = previous_boundary(&buffer, cursor);
                    buffer.replace_range(previous..cursor, "");
                    cursor = previous;
                }
            }
            KeyCode::Delete => {
                if cursor < buffer.len() {
                    let next = next_boundary(&buffer, cursor);
                    buffer.replace_range(cursor..next, "");
                }
            }
            KeyCode::Up => {
                if index > 0 {
                    index -= 1;
                    buffer = history[index].clone();
                    cursor = buffer.len();
                }
            }
            KeyCode::Down => {
                if index + 1 < history.len() {
                    index += 1;
                    buffer = history[index].clone();
                } else if index < history.len() {
                    index = history.len();
                    buffer.clear();
                }
                cursor = buffer.len();
            }
            KeyCode::Char(ch) => {
                buffer.insert(cursor, ch);
                cursor += ch.len_utf8();
            }
            _ => {}
        }
    };

    terminal::disable_raw_mode()?;
    println!();
    Ok(outcome)
}

fn save_turn(
    saved: &mut Option<sessions::Session>,
    chat: &mut rpc::Chat,
    prompt: &str,
    answer: &str,
) {
    let session =
        saved.get_or_insert_with(|| sessions::Session::new(chat.model_name(), chat.effort_label()));
    session.push("user", prompt);
    session.push("model", answer);
    session.thread = chat.thread();
    let _ = session.save();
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
