use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Serialize, Deserialize, Clone)]
pub struct Message {
    pub role: String,
    pub text: String,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Session {
    pub id: String,
    pub title: String,
    pub created: u64,
    pub updated: u64,
    pub cwd: String,
    pub model: String,
    pub effort: String,
    pub thread: Option<[String; 3]>,
    pub messages: Vec<Message>,
}

impl Session {
    pub fn new(model: &str, effort: &str) -> Session {
        let stamp = now();
        Session {
            id: format!(
                "{stamp:x}{}",
                &uuid::Uuid::new_v4().simple().to_string()[..4]
            ),
            title: "new conversation".to_string(),
            created: stamp,
            updated: stamp,
            cwd: std::env::current_dir()
                .map(|dir| dir.display().to_string())
                .unwrap_or_default(),
            model: model.to_string(),
            effort: effort.to_string(),
            thread: None,
            messages: Vec::new(),
        }
    }

    pub fn push(&mut self, role: &str, text: &str) {
        if self.title == "new conversation" && role == "user" {
            self.title = shorten(text, 60);
        }
        self.messages.push(Message {
            role: role.to_string(),
            text: text.to_string(),
        });
        self.updated = now();
    }

    pub fn save(&self) -> Result<()> {
        let path = path(&self.id);
        std::fs::create_dir_all(path.parent().unwrap())?;
        let body = serde_json::to_string_pretty(self)?;
        let temporary = path.with_extension("json.tmp");
        std::fs::write(&temporary, body)?;
        std::fs::rename(&temporary, &path)?;
        Ok(())
    }

    pub fn load(id: &str) -> Result<Session> {
        let body = std::fs::read_to_string(path(id)).with_context(|| format!("no session {id}"))?;
        Ok(serde_json::from_str(&body)?)
    }

    pub fn latest() -> Option<Session> {
        list().into_iter().next()
    }

    pub fn delete(id: &str) -> Result<()> {
        std::fs::remove_file(path(id)).context("delete session")
    }
}

pub fn list() -> Vec<Session> {
    let mut sessions: Vec<Session> = std::fs::read_dir(dir())
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
        .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
        .filter_map(|body| serde_json::from_str::<Session>(&body).ok())
        .collect();
    sessions.sort_by_key(|session| std::cmp::Reverse(session.updated));
    sessions
}

fn dir() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("gemini-chat/sessions")
}

fn path(id: &str) -> PathBuf {
    dir().join(format!("{id}.json"))
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn shorten(text: &str, limit: usize) -> String {
    let line = text.lines().next().unwrap_or_default().trim();
    if line.chars().count() <= limit {
        line.to_string()
    } else {
        format!("{}…", line.chars().take(limit).collect::<String>())
    }
}
