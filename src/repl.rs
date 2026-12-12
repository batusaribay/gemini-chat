use anyhow::{bail, Result};
use crossterm::{
    cursor,
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    execute, terminal,
};
use std::io::{BufRead, IsTerminal, Write};

use crate::{instructions, markdown, rpc, sessions, usage};

/// Line based frontend: a prompt, a line, an answer, plus slash commands for
/// sessions, settings and the screen. Ctrl-D quits, Ctrl-C clears the line.
pub fn run(
    chat: &mut rpc::Chat,
    mut markdown_on: bool,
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

        if prompt.starts_with('/') {
            match parse_command(&prompt) {
                ReplCommand::Quit => return Ok(()),
                command => {
                    if let Err(err) = execute(command, chat, &mut markdown_on, &mut saved, &usage) {
                        eprintln!("error: {err:#}");
                    }
                }
            }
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
            KeyCode::Char('j') if ctrl => break Some(buffer.clone()),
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

#[derive(Debug, PartialEq, Eq)]
enum ReplCommand {
    New,
    Sessions,
    Resume(String),
    Delete(String),
    Clear,
    Markdown(Option<bool>),
    Effort(rpc::Effort),
    Model,
    Budget,
    Instructions,
    Help,
    Quit,
    Usage(&'static str),
    Unknown(String),
}

fn parse_command(line: &str) -> ReplCommand {
    let mut parts = line.split_whitespace();
    let name = parts.next().unwrap_or_default();
    let arg = parts.next();
    match name {
        "/new" => ReplCommand::New,
        "/sessions" => ReplCommand::Sessions,
        "/resume" => match arg {
            Some(id) => ReplCommand::Resume(id.to_string()),
            None => ReplCommand::Usage("usage: /resume <id>"),
        },
        "/delete" => match arg {
            Some(id) => ReplCommand::Delete(id.to_string()),
            None => ReplCommand::Usage("usage: /delete <id>"),
        },
        "/clear" => ReplCommand::Clear,
        "/markdown" => match arg {
            None => ReplCommand::Markdown(None),
            Some("on") => ReplCommand::Markdown(Some(true)),
            Some("off") => ReplCommand::Markdown(Some(false)),
            Some(_) => ReplCommand::Usage("usage: /markdown [on|off]"),
        },
        "/effort" => match arg.and_then(rpc::Effort::parse) {
            Some(level) => ReplCommand::Effort(level),
            None => ReplCommand::Usage("usage: /effort low|medium|high"),
        },
        "/model" => ReplCommand::Model,
        "/budget" => ReplCommand::Budget,
        "/instructions" => ReplCommand::Instructions,
        "/help" => ReplCommand::Help,
        "/quit" | "/exit" => ReplCommand::Quit,
        _ => ReplCommand::Unknown(name.to_string()),
    }
}

fn execute(
    command: ReplCommand,
    chat: &mut rpc::Chat,
    markdown_on: &mut bool,
    saved: &mut Option<sessions::Session>,
    usage: &usage::Usage,
) -> Result<()> {
    match command {
        ReplCommand::New => {
            chat.set_thread(None);
            *saved = None;
            println!("new conversation");
        }
        ReplCommand::Sessions => list_sessions(saved.as_ref()),
        ReplCommand::Resume(id) => {
            let session = find_session(&id)?;
            chat.set_thread(session.thread.clone());
            println!(
                "resumed {} · {} ({} messages)",
                session.id,
                session.title,
                session.messages.len()
            );
            *saved = Some(session);
        }
        ReplCommand::Delete(id) => {
            let session = find_session(&id)?;
            let answer = read_line(&format!("delete {}? [y/N] ", session.id), &[])?;
            if matches!(answer.as_deref().map(str::trim), Some("y" | "Y" | "yes")) {
                sessions::Session::delete(&session.id)?;
                if saved
                    .as_ref()
                    .is_some_and(|current| current.id == session.id)
                {
                    chat.set_thread(None);
                    *saved = None;
                }
                println!("deleted {}", session.id);
            }
        }
        ReplCommand::Clear => {
            print!("\x1b[2J\x1b[H");
            std::io::stdout().flush()?;
        }
        ReplCommand::Markdown(on) => {
            *markdown_on = on.unwrap_or(!*markdown_on);
            println!("markdown {}", if *markdown_on { "on" } else { "off" });
        }
        ReplCommand::Effort(level) => {
            chat.set_effort(level);
            chat.set_thread(None);
            *saved = None;
            println!("effort {}, new conversation", level.label());
        }
        ReplCommand::Model => println!("{} · {}", chat.model_name(), chat.effort_label()),
        ReplCommand::Budget => println!(
            "{}/{} used today, {} left",
            usage.count,
            usage.limit,
            usage.remaining()
        ),
        ReplCommand::Instructions => {
            let loaded = instructions::load(None, true);
            if loaded.is_empty() {
                println!("no instruction files");
            }
            for item in loaded {
                println!("{} · {} bytes", item.path.display(), item.text.len());
            }
        }
        ReplCommand::Help => print_help(),
        ReplCommand::Usage(line) => println!("{line}"),
        ReplCommand::Unknown(name) => println!("unknown command {name}, /help lists them"),
        ReplCommand::Quit => {}
    }
    Ok(())
}

fn find_session(prefix: &str) -> Result<sessions::Session> {
    let matches: Vec<sessions::Session> = sessions::list()
        .into_iter()
        .filter(|session| session.id.starts_with(prefix))
        .collect();
    match matches.len() {
        0 => bail!("no session matches {prefix}"),
        1 => Ok(matches.into_iter().next().unwrap()),
        count => bail!("{prefix} matches {count} sessions, use more characters"),
    }
}

fn list_sessions(current: Option<&sessions::Session>) {
    let list = sessions::list();
    if list.is_empty() {
        println!("no sessions");
        return;
    }
    for session in list {
        let mark = if current.is_some_and(|saved| saved.id == session.id) {
            "*"
        } else {
            " "
        };
        println!(
            "{mark} {}  {:>3} msgs  {}",
            session.id,
            session.messages.len(),
            session.title
        );
    }
}

fn print_help() {
    const COMMANDS: [(&str, &str); 12] = [
        ("/new", "start a new conversation"),
        ("/sessions", "list saved sessions"),
        ("/resume <id>", "continue a saved session"),
        ("/delete <id>", "delete a saved session"),
        ("/clear", "clear the screen"),
        ("/markdown [on|off]", "show or set markdown"),
        ("/effort <level>", "low, medium or high; new thread"),
        ("/model", "show the model and effort"),
        ("/budget", "show today's usage"),
        ("/instructions", "list instruction files"),
        ("/help", "list commands"),
        ("/quit", "leave"),
    ];
    println!("commands:");
    for (name, what) in COMMANDS {
        println!("  {name:<20} {what}");
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_session_commands() {
        assert_eq!(parse_command("/new"), ReplCommand::New);
        assert_eq!(
            parse_command("/resume abc"),
            ReplCommand::Resume("abc".into())
        );
        assert_eq!(
            parse_command("/delete abc"),
            ReplCommand::Delete("abc".into())
        );
        assert_eq!(
            parse_command("/resume"),
            ReplCommand::Usage("usage: /resume <id>")
        );
    }

    #[test]
    fn parses_settings_commands() {
        assert_eq!(parse_command("/markdown"), ReplCommand::Markdown(None));
        assert_eq!(
            parse_command("/markdown off"),
            ReplCommand::Markdown(Some(false))
        );
        assert_eq!(
            parse_command("/markdown maybe"),
            ReplCommand::Usage("usage: /markdown [on|off]")
        );
        assert_eq!(
            parse_command("/effort high"),
            ReplCommand::Effort(rpc::Effort::High)
        );
        assert_eq!(
            parse_command("/effort nope"),
            ReplCommand::Usage("usage: /effort low|medium|high")
        );
    }

    #[test]
    fn parses_quit_and_unknown() {
        assert_eq!(parse_command("/quit"), ReplCommand::Quit);
        assert_eq!(parse_command("/exit"), ReplCommand::Quit);
        assert_eq!(parse_command("/nope"), ReplCommand::Unknown("/nope".into()));
    }
}
