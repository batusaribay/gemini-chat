use serde_json::{json, Value};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

const DEFAULT_LIMIT: u32 = 50;

pub struct Usage {
    pub day: u64,
    pub count: u32,
    pub limit: u32,
}

impl Usage {
    pub fn load() -> Usage {
        let today = today();
        let stored = std::fs::read_to_string(path())
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok());
        let limit = stored
            .as_ref()
            .and_then(|v| v["limit"].as_u64())
            .map(|n| n as u32)
            .unwrap_or(DEFAULT_LIMIT);
        match stored {
            Some(value) if value["day"].as_u64() == Some(today) => Usage {
                day: today,
                count: value["count"].as_u64().unwrap_or(0) as u32,
                limit,
            },
            _ => Usage {
                day: today,
                count: 0,
                limit,
            },
        }
    }

    pub fn remaining(&self) -> u32 {
        self.limit.saturating_sub(self.count)
    }

    pub fn spent(&self) -> bool {
        self.remaining() == 0
    }

    pub fn record(&mut self) {
        self.count = self.count.saturating_add(1);
        self.save();
    }

    pub fn set_limit(&mut self, limit: u32) {
        self.limit = limit;
        self.save();
    }

    pub fn save(&self) {
        let path = path();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let body = json!({
            "day": self.day,
            "count": self.count,
            "limit": self.limit,
        });
        let _ = std::fs::write(path, body.to_string());
    }
}

fn path() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("gemini-chat/usage.json")
}

/// A day counter without a date library: days since the unix epoch.
fn today() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() / 86_400)
        .unwrap_or(0)
}
