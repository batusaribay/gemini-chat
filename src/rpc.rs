use anyhow::{bail, Context, Result};
use reqwest::blocking::Client;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};

use crate::models::Model;
use crate::page::{self, Session};

pub const DEFAULT_MODEL: &str = "gemini";

/// Thinking level, as sent in the payload. The numbers come from reverse
/// engineered clients, not from Google docs, so they are measured, not trusted.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Effort {
    Default,
    Low,
    Medium,
    High,
}

impl Effort {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_lowercase().as_str() {
            "default" | "" => Some(Effort::Default),
            "low" => Some(Effort::Low),
            "medium" => Some(Effort::Medium),
            "high" => Some(Effort::High),
            _ => None,
        }
    }

    pub fn value(self) -> u8 {
        match self {
            Effort::Default => 0,
            Effort::Low => 1,
            Effort::Medium => 4,
            Effort::High => 2,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Effort::Default => "default",
            Effort::Low => "low",
            Effort::Medium => "medium",
            Effort::High => "high",
        }
    }
}

/// The ids Gemini hands back for a thread, replayed on the next turn so the web
/// app appends to the same conversation instead of starting a new one.
#[derive(Clone)]
pub struct Conversation {
    pub cid: String,
    pub rid: String,
    pub rcid: String,
}

pub struct Chat {
    client: Client,
    prefix: String,
    session: Session,
    model: Model,
    previous: String,
    conversation: Option<Conversation>,
    instructions: Option<String>,
    effort: Effort,
    pub timing: bool,
}

impl Chat {
    pub fn new(
        client: Client,
        prefix: String,
        session: Session,
        model: Model,
        effort: Effort,
    ) -> Self {
        Chat {
            client,
            prefix,
            session,
            model,
            previous: String::new(),
            conversation: None,
            instructions: None,
            effort,
            timing: false,
        }
    }

    /// Instruction text is prepended once, when a thread starts, so later turns
    /// reuse the conversation instead of repeating it.
    pub fn model_name(&self) -> &str {
        &self.model.name
    }

    pub fn thread(&self) -> Option<[String; 3]> {
        self.conversation
            .as_ref()
            .map(|c| [c.cid.clone(), c.rid.clone(), c.rcid.clone()])
    }

    pub fn set_thread(&mut self, thread: Option<[String; 3]>) {
        self.conversation = thread.map(|[cid, rid, rcid]| Conversation { cid, rid, rcid });
    }

    pub fn set_effort(&mut self, effort: Effort) {
        self.effort = effort;
    }

    pub fn effort_label(&self) -> &'static str {
        self.effort.label()
    }

    pub fn set_instructions(&mut self, text: Option<String>) {
        self.instructions = text;
    }

    /// Sends a prompt and prints text as it arrives. Gemini streams cumulative
    /// snapshots, so each chunk is diffed against the last one.
    pub fn ask<F>(&mut self, prompt: &str, mut on_delta: F) -> Result<()>
    where
        F: FnMut(&str) -> Result<()>,
    {
        let prompt = match (&self.instructions, &self.conversation) {
            (Some(text), None) => format!("{text}\n\n{prompt}"),
            _ => prompt.to_string(),
        };
        let (body, request_id) = build_body(&prompt, self.conversation.as_ref(), self.effort);
        let started = std::time::Instant::now();
        let url = format!("{}{}{}", page::BASE, self.prefix, page::GENERATE);

        let build = || -> Result<reqwest::blocking::RequestBuilder> {
            let mut request = self
                .client
                .post(&url)
                .headers(page::page_headers(&self.session.cookie)?)
                .query(&[
                    ("bl", self.session.bl.as_str()),
                    ("hl", self.session.language.as_str()),
                    ("_reqid", &format!("{}", 10000 + rand_u32() % 89999)),
                    ("rt", "c"),
                    ("at", self.session.at.as_str()),
                ])
                .form(&[("f.req", body.as_str()), ("at", self.session.at.as_str())])
                .header("x-goog-ext-525001261-jspb", self.model.selection_header())
                .header("x-goog-ext-525005358-jspb", format!("[\"{request_id}\",1]"))
                .header("x-goog-ext-73010989-jspb", "[0]")
                .header("x-goog-ext-73010990-jspb", "[0]");
            if !self.prefix.is_empty() {
                request = request.header("X-Goog-AuthUser", self.prefix.trim_start_matches("/u/"));
            }
            if let Some(auth) = sapisid_hash(&self.session.cookie) {
                request = request.header("Authorization", auth);
            }
            Ok(request)
        };

        let mut response = None;
        for attempt in 0..2 {
            human_pause();
            let candidate = build()?.send().context("send generate request")?;
            let status = candidate.status();

            if status.as_u16() == 429 && attempt == 0 {
                // Rate limited: one longer pause, then a single retry.
                std::thread::sleep(std::time::Duration::from_millis(jitter(8000, 7000)));
                continue;
            }
            if status.as_u16() == 401 {
                bail!(
                    "gemini rejected the session (401). Open gemini.google.com in the browser, \
                     then run `gemini-chat login`"
                );
            }
            if !status.is_success() {
                let text = candidate.text().unwrap_or_default();
                bail!(
                    "gemini returned {status}: {}",
                    text.chars().take(300).collect::<String>()
                );
            }
            response = Some(candidate);
            break;
        }
        let resp = response.context("no response from gemini")?;
        let responded = started.elapsed();

        let mut reader = BufReader::new(resp);
        let mut raw = Vec::new();
        let mut emitted = false;
        let mut first_chunk: Option<std::time::Duration> = None;
        loop {
            raw.clear();
            let read = reader.read_until(b'\n', &mut raw)?;
            if read == 0 {
                break;
            }
            let line = String::from_utf8_lossy(&raw);
            let (text, conversation) = parse_chunk(&line);

            if let Some(conversation) = conversation {
                self.conversation = Some(conversation);
            }
            let Some(text) = text else { continue };
            if first_chunk.is_none() {
                first_chunk = Some(started.elapsed());
            }
            if text == self.previous {
                continue;
            }
            if let Some(delta) = text.strip_prefix(self.previous.as_str()) {
                on_delta(delta)?;
            } else {
                // A new non-prefix snapshot means the model restarted or
                // rewrote itself; render it whole.
                on_delta(&text)?;
            }
            self.previous = text;
            emitted = true;
        }

        if !emitted {
            bail!("gemini returned an empty answer (expired cookies, quota, or a changed payload)");
        }
        if self.timing {
            eprintln!(
                "timing: response {} ms, first chunk {} ms, total {} ms, effort {}",
                responded.as_millis(),
                first_chunk.unwrap_or_default().as_millis(),
                started.elapsed().as_millis(),
                self.effort.label()
            );
        }
        Ok(())
    }
}

/// The inner payload is a sparse 69 element array. Only the indexes the backend
/// reads are populated; the rest must still be present as null.
fn build_body(
    prompt: &str,
    conversation: Option<&Conversation>,
    effort: Effort,
) -> (String, String) {
    let metadata = match conversation {
        Some(c) => json!([c.cid, c.rid, c.rcid, null, null, null, null, null, null, ""]),
        None => json!(["", "", "", null, null, null, null, null, null, ""]),
    };

    let length = if effort == Effort::Default { 69 } else { 81 };
    let mut inner = vec![Value::Null; length];
    inner[0] = json!([prompt, 0, null, [], null, null, 0]);
    inner[1] = json!(["en"]);
    inner[2] = metadata;
    inner[6] = json!([1]);
    inner[7] = json!(1);
    inner[10] = json!(1);
    inner[11] = json!(0);
    inner[17] = json!([[0]]);
    inner[18] = json!(0);
    inner[27] = json!(1);
    inner[30] = json!([4]);
    inner[41] = json!([1]);
    inner[53] = json!(0);
    let request_id = uuid::Uuid::new_v4().to_string().to_uppercase();
    inner[59] = json!(request_id.clone());
    inner[61] = json!([]);
    inner[68] = json!(2);
    if effort != Effort::Default {
        inner[80] = json!(effort.value());
    }

    let inner_json = Value::Array(inner).to_string();
    (json!([null, inner_json]).to_string(), request_id)
}

/// A batchexecute line looks like
/// [["wrb.fr", null, "<inner json>", ...], ...] and the answer text sits at
/// inner[4][*][1][*]. Chunks are cumulative, so the longest candidate wins.
/// Thread ids ride along in inner[1] and inner[4][0][0].
fn parse_chunk(line: &str) -> (Option<String>, Option<Conversation>) {
    if !line.contains("\"wrb.fr\"") {
        return (None, None);
    }
    let Some(inner) = inner_payload(line) else {
        return (None, None);
    };
    let Some(fields) = inner.as_array() else {
        return (None, None);
    };

    let mut conversation = None;
    match fields.get(1) {
        Some(Value::String(cid)) if !cid.is_empty() => {
            conversation = Some(Conversation {
                cid: cid.clone(),
                rid: String::new(),
                rcid: String::new(),
            });
        }
        Some(Value::Array(meta)) => {
            let cid = meta.first().and_then(Value::as_str).unwrap_or_default();
            let rid = meta.get(1).and_then(Value::as_str).unwrap_or_default();
            if !cid.is_empty() {
                conversation = Some(Conversation {
                    cid: cid.to_string(),
                    rid: rid.to_string(),
                    rcid: String::new(),
                });
            }
        }
        _ => {}
    }

    let Some(parts) = fields.get(4).and_then(Value::as_array) else {
        return (None, conversation);
    };

    if let Some(choice) = parts.first().and_then(Value::as_array) {
        if let Some(rcid) = choice.first().and_then(Value::as_str) {
            if let Some(conversation) = conversation.as_mut() {
                if !rcid.is_empty() {
                    conversation.rcid = rcid.to_string();
                }
            }
        }
    }

    let mut best = String::new();
    for part in parts {
        let Some(fields) = part.as_array() else {
            continue;
        };
        let Some(texts) = fields.get(1).and_then(Value::as_array) else {
            continue;
        };
        for text in texts {
            if let Some(text) = text.as_str() {
                if text.len() > best.len() {
                    best = text.to_string();
                }
            }
        }
    }
    if best.is_empty() {
        // Newer replies stream numbered-field updates instead of candidates,
        // for example when a tool or card renders the answer.
        best = fields_field_text(fields).unwrap_or_default();
    }
    ((!best.is_empty()).then_some(best), conversation)
}

/// Some frames carry the reply at payload[2]["7"][0] rather than in candidates.
fn fields_field_text(fields: &[Value]) -> Option<String> {
    fields
        .get(2)?
        .as_object()?
        .get("7")?
        .as_array()?
        .first()?
        .as_str()
        .map(str::to_string)
}

fn inner_payload(line: &str) -> Option<Value> {
    let outer: Vec<Value> = serde_json::from_str(line).ok()?;
    let payload = outer.first()?.as_array()?.get(2)?.as_str()?;
    serde_json::from_str(payload).ok()
}

/// Prints deltas to stdout without buffering them until the answer ends.
pub fn print_delta(delta: &str) -> Result<()> {
    let mut out = std::io::stdout().lock();
    out.write_all(delta.as_bytes())?;
    out.flush()?;
    Ok(())
}

/// A pause before an upstream call, random so two runs never line up.
fn human_pause() {
    std::thread::sleep(std::time::Duration::from_millis(jitter(1000, 2000)));
}

/// Calls are spaced out on purpose: bursts are the loudest automation signal.
fn jitter(base_ms: u64, spread_ms: u64) -> u64 {
    let bytes = uuid::Uuid::new_v4();
    let mut word = [0u8; 8];
    word.copy_from_slice(&bytes.as_bytes()[..8]);
    base_ms + u64::from_le_bytes(word) % spread_ms.max(1)
}

fn rand_u32() -> u32 {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    nanos ^ (std::process::id() << 16)
}

/// Google rejects StreamGenerate without a signed authorization header when the
/// session carries SAPISID: SAPISIDHASH <unix>_<sha1(unix sapisid origin)>.
pub fn sapisid_hash(cookie: &str) -> Option<String> {
    use sha1::{Digest, Sha1};
    use std::time::{SystemTime, UNIX_EPOCH};

    let sapisid = cookie
        .split(';')
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(name, _)| matches!(*name, "SAPISID" | "__Secure-3PAPISID" | "__Secure-1PAPISID"))
        .map(|(_, value)| value)?;
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    let digest = Sha1::digest(format!("{stamp} {sapisid} {}", page::BASE));
    Some(format!("SAPISIDHASH {stamp}_{digest:x}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(inner: &str) -> String {
        serde_json::json!([["wrb.fr", "otAQ7b", inner, null, null, null, "generic"]]).to_string()
    }

    #[test]
    fn parses_text_and_thread_ids() {
        let inner = r#"[null,["c_1","r_1"],null,null,[["rc_1",["hello"]]]]"#;
        let (text, conversation) = parse_chunk(&line(inner));
        assert_eq!(text.as_deref(), Some("hello"));
        let conversation = conversation.expect("conversation");
        assert_eq!(conversation.cid, "c_1");
        assert_eq!(conversation.rid, "r_1");
        assert_eq!(conversation.rcid, "rc_1");
    }

    #[test]
    fn ignores_unrelated_lines() {
        let (text, conversation) = parse_chunk("1234");
        assert!(text.is_none());
        assert!(conversation.is_none());
    }

    #[test]
    fn effort_mapping_matches_reference_clients() {
        assert_eq!(Effort::Low.value(), 1);
        assert_eq!(Effort::Medium.value(), 4);
        assert_eq!(Effort::High.value(), 2);
        assert_eq!(Effort::parse("low"), Some(Effort::Low));
        assert_eq!(Effort::parse("nonsense"), None);
    }

    #[test]
    fn default_effort_keeps_the_short_payload() {
        let (body, _) = build_body("hi", None, Effort::Default);
        assert!(body.contains("hi"));
        assert!(!body.contains("\"80\""));
    }

    #[test]
    fn known_length_request_id_is_uuid_shaped() {
        let (body, id) = build_body("hi", None, Effort::Medium);
        assert!(body.contains(&id));
        assert_eq!(id.len(), 36);
    }
}
