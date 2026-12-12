use anyhow::Result;
use crossterm::{
    cursor,
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    execute, terminal,
};
use std::io::{BufRead, IsTerminal, Write};

use crate::{markdown, rpc, usage};

/// A deliberately dumb frontend: a prompt, a line, an answer. Ctrl-D quits,
/// Ctrl-C clears the line, and there are no commands to remember.
pub fn run(chat: &mut rpc::Chat, markdown_on: bool) -> Result<()> {
    if !std::io::stdin().is_terminal() {
        return run_piped(chat, markdown_on);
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
        let result = if markdown_on {
            let mut buffer = String::new();
            let result = chat.ask(&prompt, |delta| {
                buffer.push_str(delta);
                Ok(())
            });
            if result.is_ok() {
                println!("{}", markdown::ansi(&buffer));
            }
            result
        } else {
            chat.ask(&prompt, rpc::print_delta)
        };
        usage.record();
        if let Err(err) = result {
            eprintln!("error: {err:#}");
        }
        println!();
    }
}

/// Piped stdin has no key events, so read whole lines and skip the editor.
fn run_piped(chat: &mut rpc::Chat, markdown_on: bool) -> Result<()> {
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
        if markdown_on {
            let mut buffer = String::new();
            let result = chat.ask(&prompt, |delta| {
                buffer.push_str(delta);
                Ok(())
            });
            if result.is_ok() {
                println!("{}", markdown::ansi(&buffer));
            }
        } else {
            chat.ask(&prompt, rpc::print_delta)?;
        }
        usage.record();
        println!();
    }
    Ok(())
}

fn read_line(prompt: &str, history: &[String]) -> Result<Option<String>> {
    terminal::enable_raw_mode()?;
    let mut buffer = String::new();
    let mut index = history.len();

    let outcome = loop {
        let mut out = std::io::stdout();
        execute!(
            out,
            cursor::MoveToColumn(0),
            terminal::Clear(terminal::ClearType::CurrentLine)
        )?;
        write!(out, "{prompt}{buffer}")?;
        out.flush()?;

        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        match key.code {
            KeyCode::Enter => break Some(buffer.clone()),
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                break Some(String::new());
            }
            KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => break None,
            KeyCode::Backspace => {
                buffer.pop();
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                buffer.clear();
            }
            KeyCode::Up => {
                if index > 0 {
                    index -= 1;
                    buffer = history[index].clone();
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
            }
            KeyCode::Char(ch) => buffer.push(ch),
            _ => {}
        }
    };

    terminal::disable_raw_mode()?;
    println!();
    Ok(outcome)
}
