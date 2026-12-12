use anyhow::{Context, Result};
use reqwest::blocking::Client;
use std::io::IsTerminal;
use std::path::PathBuf;

use crate::{config, instructions, login, models, page, rpc};

pub struct Connection {
    pub chat: rpc::Chat,
    pub config: config::Config,
}

pub fn connect(
    model: &str,
    effort: Option<String>,
    instructions_path: Option<PathBuf>,
    project_instructions: bool,
    timing: bool,
) -> Result<Connection> {
    let config = config::Config::load()?;
    let effort = resolve_effort(&config, effort)?;
    let prefix = config.account_prefix();
    let client = page::client()?;
    let session = open(&config, &client)?;
    let available = models::discover(&client, &session, &prefix).context("list models")?;
    let chosen = if model == rpc::DEFAULT_MODEL {
        available.first().cloned()
    } else {
        available.iter().find(|m| m.name == model).cloned()
    }
    .with_context(|| {
        format!(
            "no model '{}'; available: {}",
            model,
            available
                .iter()
                .map(|m| m.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )
    })?;

    let mut chat = rpc::Chat::new(client, prefix, session, chosen, effort);
    chat.timing = timing;
    let path = instructions_path.or_else(|| config.instructions.clone());
    let loaded = instructions::load(path.as_ref(), project_instructions);
    chat.set_instructions(instructions::preamble(&loaded));
    Ok(Connection { chat, config })
}

/// Opens the web session, re-importing from the browser when the stored cookie
/// file is behind a rotation. Chrome always holds the current token.
pub fn open(config: &config::Config, client: &Client) -> Result<page::Session> {
    let cookie = config.cookie_header()?;
    let prefix = config.account_prefix();
    match page::init(client, &cookie, &prefix) {
        Ok(session) => {
            if session.cookie != cookie {
                let _ = config.save_cookie(&session.cookie);
            }
            Ok(session)
        }
        Err(first) => {
            let imported = login::import(&config.browser, &config.profile)
                .context("stored cookies are stale and the browser import failed")?;
            config.save_cookie(&imported)?;
            page::init(client, &imported, &prefix)
                .context("authenticate after refreshing cookies from the browser")
                .map_err(|err| err.context(first))
        }
    }
}

/// Flag beats config, config beats medium.
fn resolve_effort(config: &config::Config, flag: Option<String>) -> Result<rpc::Effort> {
    if let Some(value) = flag {
        return rpc::Effort::parse(&value)
            .with_context(|| format!("unknown effort '{value}', use low, medium or high"));
    }
    Ok(config
        .effort
        .as_deref()
        .and_then(rpc::Effort::parse)
        .unwrap_or(rpc::Effort::Medium))
}

/// Markdown is on for terminals and off for pipes, unless a flag or the config
/// says otherwise.
pub fn markdown_default(config: &config::Config, on: bool, off: bool) -> bool {
    if off {
        false
    } else if on {
        true
    } else {
        config
            .markdown
            .unwrap_or_else(|| std::io::stdout().is_terminal())
    }
}
