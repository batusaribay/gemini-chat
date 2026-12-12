use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use std::path::PathBuf;

mod budget;
mod config;
mod instructions;
mod login;
mod markdown;
mod models;
mod page;
mod repl;
mod rpc;
mod server;
mod session;
mod sessions;
mod tui;
mod usage;

#[derive(Parser)]
#[command(
    name = "gemini-chat",
    version,
    about = "A Rust CLI to chat with the Gemini web app"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Ask one question and print the answer
    Ask {
        /// Question text
        prompt: Vec<String>,
        /// Model slug, default is the account's first model
        #[arg(long, default_value = rpc::DEFAULT_MODEL)]
        model: String,
        /// Render the answer as markdown
        #[arg(long)]
        markdown: bool,
        /// Print the answer as plain text
        #[arg(long = "no-markdown")]
        no_markdown: bool,
        /// Thinking level: low, medium (default) or high
        #[arg(long)]
        effort: Option<String>,
        /// Print request timings to stderr
        #[arg(long)]
        timing: bool,
        /// Extra instruction file
        #[arg(long)]
        instructions: Option<PathBuf>,
        /// Continue the most recent session
        #[arg(long = "continue", short = 'c')]
        continue_session: bool,
        /// Resume a session by id
        #[arg(long)]
        resume: Option<String>,
    },
    /// Line by line REPL, no commands
    Repl {
        /// Model slug, default is the account's first model
        #[arg(long, default_value = rpc::DEFAULT_MODEL)]
        model: String,
        /// Render answers as markdown
        #[arg(long)]
        markdown: bool,
        /// Print answers as plain text
        #[arg(long = "no-markdown")]
        no_markdown: bool,
        /// Thinking level: low, medium (default) or high
        #[arg(long)]
        effort: Option<String>,
        /// Print request timings to stderr
        #[arg(long)]
        timing: bool,
        /// Extra instruction file
        #[arg(long)]
        instructions: Option<PathBuf>,
        /// Continue the most recent session
        #[arg(long = "continue", short = 'c')]
        continue_session: bool,
        /// Resume a session by id
        #[arg(long)]
        resume: Option<String>,
    },
    /// Full screen terminal UI
    Tui {
        /// Model slug, default is the account's first model
        #[arg(long, default_value = rpc::DEFAULT_MODEL)]
        model: String,
        /// Render answers as markdown
        #[arg(long)]
        markdown: bool,
        /// Print answers as plain text
        #[arg(long = "no-markdown")]
        no_markdown: bool,
        /// Thinking level: low, medium (default) or high
        #[arg(long)]
        effort: Option<String>,
        /// Print request timings to stderr
        #[arg(long)]
        timing: bool,
        /// Extra instruction file
        #[arg(long)]
        instructions: Option<PathBuf>,
        /// Continue the most recent session
        #[arg(long = "continue", short = 'c')]
        continue_session: bool,
        /// Resume a session by id
        #[arg(long)]
        resume: Option<String>,
    },
    /// List, resume or delete saved sessions
    Sessions {
        /// Delete a session by id
        #[arg(long)]
        delete: Option<String>,
        /// Print a session transcript
        #[arg(long)]
        show: Option<String>,
    },
    /// Edit or list the global instruction file
    Instructions {
        /// List the files that would be loaded instead of editing
        #[arg(long)]
        show: bool,
    },
    /// Import cookies from a Chromium browser and store them for later runs
    Login {
        /// Browser to read: chrome, chromium, brave
        #[arg(long, default_value = "chrome")]
        browser: String,
        /// Browser profile directory name
        #[arg(long, default_value = "Default")]
        profile: String,
    },
    /// List the models the account exposes
    Models,
    /// Serve the Gemini API on localhost so other clients can use it
    Serve {
        /// Port for 127.0.0.1
        #[arg(long, default_value_t = 8787)]
        port: u16,
    },
    /// Show or set the daily request budget
    Budget {
        /// New daily limit; omit to just print today's usage
        limit: Option<u32>,
    },
    /// Run Antigravity CLI against the local server, without touching its login
    Agy {
        /// Arguments passed straight through to agy
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
}

fn main() -> Result<()> {
    let _ = ctrlc::set_handler(|| {
        println!();
        std::process::exit(130);
    });

    let Some(command) = Cli::parse().command else {
        return default_command();
    };

    match command {
        Command::Ask {
            prompt,
            model,
            markdown,
            no_markdown,
            instructions,
            effort,
            timing,
            continue_session,
            resume,
        } => {
            let prompt = prompt.join(" ");
            if prompt.trim().is_empty() {
                eprintln!("usage: gemini-chat ask <question>");
                std::process::exit(2);
            }
            ask(
                &prompt,
                &model,
                markdown,
                no_markdown,
                instructions,
                effort,
                timing,
                continue_session,
                resume,
            )
        }
        Command::Repl {
            model,
            markdown,
            no_markdown,
            instructions,
            effort,
            timing,
            continue_session,
            resume,
        } => {
            let connection = session::connect(&model, effort, instructions, true, timing)?;
            let render = session::markdown_default(&connection.config, markdown, no_markdown);
            let mut chat = connection.chat;
            let saved = attach_session(&mut chat, continue_session, resume)?;
            repl::run(&mut chat, render, saved)
        }
        Command::Tui {
            model,
            markdown,
            no_markdown,
            instructions,
            effort,
            timing,
            continue_session,
            resume,
        } => run_tui(
            model,
            markdown,
            no_markdown,
            instructions,
            effort,
            timing,
            continue_session,
            resume,
        ),
        Command::Sessions { delete, show } => sessions_command(delete, show),
        Command::Instructions { show } => edit_instructions(show),
        Command::Login { browser, profile } => {
            let config = config::Config::load()?;
            let cookie = login::import(&browser, &profile)?;
            config.save_cookie(&cookie)?;
            config.remember_browser(&browser, &profile);
            println!(
                "stored {} cookies in {}",
                count(&cookie),
                config.cookie_file.display()
            );
            let client = page::client()?;
            match page::init(&client, &cookie, &config.account_prefix()) {
                Ok(session) => {
                    if session.cookie != cookie {
                        let _ = config.save_cookie(&session.cookie);
                    }
                    println!("session ok, {browser}/{profile} is signed in");
                    Ok(())
                }
                Err(err) => bail!("imported cookies, but they do not authenticate: {err:#}"),
            }
        }
        Command::Models => {
            let config = config::Config::load()?;
            let prefix = config.account_prefix();
            let client = page::client()?;
            let session = session::open(&config, &client)?;
            for model in models::discover(&client, &session, &prefix)? {
                println!("{}", model.name);
            }
            Ok(())
        }
        Command::Serve { port } => server::serve(port),
        Command::Budget { limit } => {
            let mut usage = usage::Usage::load();
            if let Some(limit) = limit {
                usage.set_limit(limit);
            }
            println!(
                "{}/{} used today, {} left",
                usage.count,
                usage.limit,
                usage.remaining()
            );
            Ok(())
        }
        Command::Agy { args } => run_agy(args),
    }
}

/// Bare `gemini-chat` is the TUI on a terminal; anywhere else it is a usage error
/// rather than a surprise piped session.
fn default_command() -> Result<()> {
    use std::io::IsTerminal;
    if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
        run_tui(
            rpc::DEFAULT_MODEL.to_string(),
            false,
            false,
            None,
            None,
            false,
            false,
            None,
        )
    } else {
        eprintln!("usage: gemini-chat <ask|repl|tui|serve|agy|...>");
        std::process::exit(2);
    }
}

#[allow(clippy::too_many_arguments)]
fn run_tui(
    model: String,
    markdown: bool,
    no_markdown: bool,
    instructions: Option<PathBuf>,
    effort: Option<String>,
    timing: bool,
    continue_session: bool,
    resume: Option<String>,
) -> Result<()> {
    let connection = session::connect(&model, effort, instructions, true, timing)?;
    let render = session::markdown_default(&connection.config, markdown, no_markdown);
    let files = instructions::load(None, true)
        .into_iter()
        .map(|item| format!("{} · {} bytes", item.path.display(), item.text.len()))
        .collect();
    let model_name = connection.chat.model_name().to_string();
    let effort = connection.chat.effort_label().to_string();
    let mut chat = connection.chat;
    let saved = attach_session(&mut chat, continue_session, resume)?;
    tui::run(chat, model_name, effort, render, files, saved)
}

fn attach_session(
    chat: &mut rpc::Chat,
    continue_session: bool,
    resume: Option<String>,
) -> Result<Option<sessions::Session>> {
    let saved = match resume {
        Some(id) => Some(sessions::Session::load(&id)?),
        None if continue_session => sessions::Session::latest(),
        None => None,
    };
    if let Some(session) = &saved {
        chat.set_thread(session.thread.clone());
    }
    Ok(saved)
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

#[allow(clippy::too_many_arguments)]
fn ask(
    prompt: &str,
    model: &str,
    markdown: bool,
    no_markdown: bool,
    instructions: Option<PathBuf>,
    effort: Option<String>,
    timing: bool,
    continue_session: bool,
    resume: Option<String>,
) -> Result<()> {
    let connection = session::connect(model, effort, instructions, true, timing)?;
    let render = session::markdown_default(&connection.config, markdown, no_markdown);
    let mut chat = connection.chat;
    let mut saved = attach_session(&mut chat, continue_session, resume)?;

    let mut usage = usage::Usage::load();
    let mut overridden = false;
    if !budget::allow(&mut usage, &mut overridden)? {
        return Ok(());
    }

    let mut buffer = String::new();
    let result = chat.ask(prompt, |delta| {
        buffer.push_str(delta);
        if render {
            Ok(())
        } else {
            rpc::print_delta(delta)
        }
    });
    if render && result.is_ok() {
        println!("{}", markdown::ansi(&buffer));
    }
    usage.record();
    result?;
    save_turn(&mut saved, &mut chat, prompt, &buffer);
    println!();
    Ok(())
}

fn sessions_command(delete: Option<String>, show: Option<String>) -> Result<()> {
    if let Some(id) = delete {
        sessions::Session::delete(&id)?;
        println!("deleted {id}");
        return Ok(());
    }
    if let Some(id) = show {
        let session = sessions::Session::load(&id)?;
        println!("{} · {} messages", session.title, session.messages.len());
        for message in &session.messages {
            println!("\n[{}]\n{}", message.role, message.text);
        }
        return Ok(());
    }
    let sessions = sessions::list();
    if sessions.is_empty() {
        println!("no saved sessions");
    }
    for session in sessions {
        println!(
            "{}  {:>3} msgs  {}",
            session.id,
            session.messages.len(),
            session.title
        );
    }
    Ok(())
}

fn edit_instructions(show: bool) -> Result<()> {
    let path = instructions::global_path();
    if show {
        let loaded = instructions::load(None, true);
        if loaded.is_empty() {
            println!("no instruction files found");
        }
        for item in loaded {
            println!("{} · {} bytes", item.path.display(), item.text.len());
        }
        return Ok(());
    }

    if !path.exists() {
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(
            &path,
            "# Instructions\n\nWritten here is prepended to every new conversation.\n",
        )?;
    }
    let editor = std::env::var("EDITOR")
        .or_else(|_| std::env::var("VISUAL"))
        .unwrap_or_else(|_| "vi".to_string());
    let status = std::process::Command::new(editor)
        .arg(&path)
        .status()
        .context("open editor")?;
    if !status.success() {
        bail!("editor exited with {status}");
    }
    println!("saved {}", path.display());
    Ok(())
}

/// Starts the local server when it is not already listening, then replaces this
/// process with agy so signals and the TTY belong to it.
fn run_agy(args: Vec<String>) -> Result<()> {
    const PORT: u16 = 8787;
    const MODEL: &str = "Gemini 4 Hydrogen (High)";

    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], PORT));
    if std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_millis(300)).is_err() {
        let log = dirs::state_dir()
            .or_else(dirs::data_dir)
            .unwrap_or_else(std::env::temp_dir)
            .join("gemini-chat-serve.log");
        let log = std::fs::File::create(&log).context("open serve log")?;
        std::process::Command::new(std::env::current_exe()?)
            .args(["serve", "--port", &PORT.to_string()])
            .stdout(log.try_clone()?)
            .stderr(log)
            .spawn()
            .context("start gemini-chat serve")?;
        for _ in 0..40 {
            if std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_millis(300))
                .is_ok()
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
    }

    // Separate HOME keeps agy's own settings, login and conversations untouched.
    let home = dirs::data_dir()
        .context("no data dir")?
        .join("gemini-chat/agy");
    let settings = home.join(".gemini/antigravity-cli/settings.json");
    if !settings.exists() {
        std::fs::create_dir_all(settings.parent().unwrap())?;
        std::fs::write(&settings, "{\n  \"modelProvider\": \"gemini\"\n}\n")?;
    }

    let mut args = args;
    if !args.iter().any(|arg| arg == "--model") {
        args.push("--model".to_string());
        args.push(MODEL.to_string());
    }

    let mut command = std::process::Command::new("agy");
    command
        .args(&args)
        .env("HOME", &home)
        .env("GEMINI_API_KEY", "dummy")
        .env("GOOGLE_GEMINI_BASE_URL", format!("http://127.0.0.1:{PORT}"));

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let error = command.exec();
        bail!("could not run agy: {error}");
    }
    #[cfg(not(unix))]
    {
        let status = command.status().context("run agy")?;
        std::process::exit(status.code().unwrap_or(1));
    }
}

fn count(cookie: &str) -> usize {
    cookie.split(';').filter(|pair| pair.contains('=')).count()
}
