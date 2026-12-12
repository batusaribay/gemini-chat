use anyhow::{Context, Result};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{
        sse::{Event, Sse},
        IntoResponse,
    },
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
use tokio_stream::{wrappers::ReceiverStream, StreamExt};

use crate::{config, models, page, rpc, usage};

/// The server is single user and single upstream: one shared blocking client,
/// refreshed in place when the web session rotates or expires.
struct Inner {
    client: reqwest::blocking::Client,
    cookie: String,
    prefix: String,
    session: page::Session,
    model: models::Model,
    usage: usage::Usage,
}

type Shared = Arc<Mutex<Inner>>;

pub fn serve(port: u16) -> Result<()> {
    let config = config::Config::load()?;
    let cookie = config.cookie_header()?;
    let prefix = config.account_prefix();
    let client = page::client()?;
    let session = page::init(&client, &cookie, &prefix).context("authenticate")?;
    if session.cookie != cookie {
        config.save_cookie(&session.cookie)?;
    }
    let available = models::discover(&client, &session, &prefix).context("list models")?;
    let model = available[0].clone();
    let names: Vec<String> = available.iter().map(|m| m.name.clone()).collect();

    let shared: Shared = Arc::new(Mutex::new(Inner {
        client,
        cookie: session.cookie.clone(),
        prefix,
        session,
        model,
        usage: usage::Usage::load(),
    }));

    let app = Router::new()
        .route("/v1beta/models", get(list_models))
        .route("/v1beta/models/{target}", post(model_action))
        .route("/healthz", get(|| async { "ok" }))
        .with_state(shared);

    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(async move {
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
        let listener = tokio::net::TcpListener::bind(addr).await?;
        println!("listening on http://{addr}");
        println!("models: {}", names.join(", "));
        println!("for agy: GOOGLE_GEMINI_BASE_URL=http://{addr}");
        axum::serve(listener, app).await?;
        Ok::<(), anyhow::Error>(())
    })
}

async fn list_models(State(shared): State<Shared>) -> impl IntoResponse {
    let guard = shared.lock().expect("state lock");
    let name = guard.model.name.clone();
    let models = json!({
        "models": [{
            "name": format!("models/{name}"),
            "displayName": name,
            "description": "Gemini web session",
            "supportedGenerationMethods": ["generateContent", "streamGenerateContent"],
        }]
    });
    Json(models)
}

async fn model_action(
    State(shared): State<Shared>,
    Path(target): Path<String>,
    Json(body): Json<Value>,
) -> axum::response::Response {
    let (model, action) = match target.split_once(':') {
        Some((model, action)) => (model, action),
        None => (target.as_str(), ""),
    };
    let _ = model;
    let prompt = prompt_from(&body);

    if shared.lock().expect("state lock").usage.spent() {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({
                "error": {
                    "code": 429,
                    "message": "local daily budget spent; run `gemini-chat budget <n>` to raise it"
                }
            })),
        )
            .into_response();
    }

    let effort = effort_from(model);

    match action {
        "generateContent" => match generate(shared, prompt, effort).await {
            Ok(answer) => Json(json!({
                "candidates": [{
                    "content": { "role": "model", "parts": [{ "text": answer }] },
                    "finishReason": "STOP",
                    "index": 0
                }],
                "usageMetadata": { "promptTokenCount": 0, "candidatesTokenCount": 0, "totalTokenCount": 0 }
            }))
            .into_response(),
            Err(err) => error_response(err),
        },
        "streamGenerateContent" => match stream(shared, prompt, effort) {
            Ok(stream) => Sse::new(stream).into_response(),
            Err(err) => error_response(err),
        },
        other => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": { "code": 404, "message": format!("unsupported method '{other}'") } })),
        )
            .into_response(),
    }
}

fn error_response(err: anyhow::Error) -> axum::response::Response {
    (
        StatusCode::BAD_GATEWAY,
        Json(json!({ "error": { "code": 502, "message": format!("{err:#}") } })),
    )
        .into_response()
}

async fn generate(shared: Shared, prompt: String, effort: rpc::Effort) -> Result<String> {
    tokio::task::spawn_blocking(move || {
        let mut answer = String::new();
        ask_once(&shared, &prompt, effort, |delta| {
            answer.push_str(delta);
            Ok(())
        })?;
        Ok(answer)
    })
    .await?
}

fn stream(
    shared: Shared,
    prompt: String,
    effort: rpc::Effort,
) -> Result<impl tokio_stream::Stream<Item = Result<Event, std::convert::Infallible>>> {
    let (tx, rx) = mpsc::channel::<String>(32);
    std::thread::spawn(move || {
        let tx_delta = tx.clone();
        let result = ask_once(&shared, &prompt, effort, |delta| {
            let payload = json!({
                "candidates": [{
                    "content": { "role": "model", "parts": [{ "text": delta }] },
                    "index": 0
                }]
            });
            let _ = tx_delta.blocking_send(payload.to_string());
            Ok(())
        });
        let last = match result {
            Ok(()) => json!({
                "candidates": [{
                    "content": { "role": "model", "parts": [{ "text": "" }] },
                    "finishReason": "STOP",
                    "index": 0
                }],
                "usageMetadata": { "promptTokenCount": 0, "candidatesTokenCount": 0, "totalTokenCount": 0 }
            }),
            Err(err) => json!({ "error": { "code": 502, "message": format!("{err:#}") } }),
        };
        let _ = tx.blocking_send(last.to_string());
    });

    Ok(ReceiverStream::new(rx).map(|data| Ok(Event::default().data(data))))
}

/// Sends one prompt upstream, refreshing the tokens once if the session rotated.
fn ask_once<F>(shared: &Shared, prompt: &str, effort: rpc::Effort, mut on_delta: F) -> Result<()>
where
    F: FnMut(&str) -> Result<()>,
{
    let mut guard = shared.lock().expect("state lock");
    let attempt = |guard: &Inner, on_delta: &mut F| -> Result<()> {
        let mut chat = rpc::Chat::new(
            guard.client.clone(),
            guard.prefix.clone(),
            clone_session(&guard.session),
            guard.model.clone(),
            effort,
        );
        chat.ask(prompt, on_delta)
    };

    let result = attempt(&guard, &mut on_delta);
    guard.usage.record();

    match result {
        Ok(()) => Ok(()),
        Err(first) => {
            // One refresh, then the original error is reported. The browser
            // usually holds a newer token than the file, so import first.
            let client = page::client()?;
            if let Ok(imported) = crate::login::import("chrome", "Default") {
                guard.cookie = imported;
            }
            let session =
                page::init(&client, &guard.cookie, &guard.prefix).context("refresh session")?;
            let available =
                models::discover(&client, &session, &guard.prefix).context("refresh models")?;
            guard.client = client;
            guard.session = session;
            guard.model = available[0].clone();
            attempt(&guard, &mut on_delta).map_err(|_| first.context("after session refresh"))
        }
    }
}

/// Antigravity names models like "Gemini 4 Hydrogen (High)"; the effort is in the
/// label even though the model itself is always the account's one model.
fn effort_from(model: &str) -> rpc::Effort {
    let name = model.to_lowercase();
    if name.contains("low") {
        rpc::Effort::Low
    } else if name.contains("high") || name.contains("xhigh") {
        rpc::Effort::High
    } else {
        rpc::Effort::Medium
    }
}

fn clone_session(session: &page::Session) -> page::Session {
    page::Session {
        at: session.at.clone(),
        bl: session.bl.clone(),
        sid: session.sid.clone(),
        language: session.language.clone(),
        cookie: session.cookie.clone(),
    }
}

/// Flattens a Gemini request into one prompt. The web app has no request/response
/// API, so the whole conversation is replayed each time and thread ids are not
/// reused across calls.
fn prompt_from(body: &Value) -> String {
    let mut blocks = Vec::new();
    if let Some(system) = body.get("systemInstruction").and_then(|s| s.get("parts")) {
        let text = parts_text(system);
        if !text.is_empty() {
            blocks.push(format!("System: {text}"));
        }
    }
    if let Some(contents) = body.get("contents").and_then(Value::as_array) {
        for content in contents {
            let role = content
                .get("role")
                .and_then(Value::as_str)
                .unwrap_or("user");
            let parts = content.get("parts").map(parts_text).unwrap_or_default();
            if parts.is_empty() {
                continue;
            }
            let label = if role == "model" { "Assistant" } else { "User" };
            blocks.push(format!("{label}: {parts}"));
        }
    }
    blocks.join("\n\n")
}

fn parts_text(parts: &Value) -> String {
    parts
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn flattens_roles_and_system() {
        let body = json!({
            "systemInstruction": { "parts": [{ "text": "be brief" }] },
            "contents": [
                { "role": "user", "parts": [{ "text": "hi" }] },
                { "role": "model", "parts": [{ "text": "hello" }] }
            ]
        });
        let prompt = prompt_from(&body);
        assert!(prompt.contains("System: be brief"));
        assert!(prompt.contains("User: hi"));
        assert!(prompt.contains("Assistant: hello"));
    }

    #[test]
    fn parts_text_joins() {
        let parts = json!([{ "text": "a" }, { "text": "b" }]);
        assert_eq!(parts_text(&parts), "ab");
    }
}
