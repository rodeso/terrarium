//! Server-only: cloud models. Streams replies from any OpenAI-compatible
//! chat completions API and from Anthropic's Messages API, turning both into
//! the same text, reasoning and tool calls the Ollama path produces.
//!
//! Tool calls are kept in one shape everywhere (Ollama's, plus an id):
//! `{"id": "...", "function": {"name": "...", "arguments": {...}}}`, so a
//! conversation can move between models.

use crate::models::Provider;
use crate::server::{AppState, ModelChoice, ModelMessage, Round, Sink, Stop, wait_for_model};
use futures::StreamExt;
use serde_json::{Map, Value, json};
use std::collections::VecDeque;
use std::net::{IpAddr, SocketAddr};

/// Anthropic's Messages API.
const ANTHROPIC_URL: &str = "https://api.anthropic.com/v1/messages";
const ANTHROPIC_VERSION: &str = "2026-10-21";

/// Most tokens per Anthropic response. Claude's thinking counts towards it,
/// so it's far above Ollama's cap; it's a ceiling, not a target.
const ANTHROPIC_MAX_TOKENS: u32 = 16000;
const ANTHROPIC_THINKING_MAX_TOKENS: u32 = 64000;

/// How a cloud model is reached.
#[derive(Clone)]
pub enum Cloud {
    /// `url` is the API's base, e.g. https://api.openai.com/v1. `public_only`
    /// is set for addresses people type in themselves, which must not reach
    /// the server's own network.
    OpenAi { url: String, key: String, public_only: bool },
    Anthropic { key: String },
}

impl Cloud {
    pub fn provider(&self) -> Provider {
        match self {
            Cloud::OpenAi { .. } => Provider::OpenAi,
            Cloud::Anthropic { .. } => Provider::Anthropic,
        }
    }

    /// A short name for who runs the model, e.g. "openrouter.ai" or "Anthropic".
    pub fn label(&self) -> String {
        match self {
            Cloud::OpenAi { url, .. } => reqwest::Url::parse(url)
                .ok()
                .and_then(|u| u.host_str().map(|h| h.trim_start_matches("api.").to_string()))
                .unwrap_or_else(|| "OpenAI-compatible".into()),
            Cloud::Anthropic { .. } => "Anthropic".into(),
        }
    }

    /// Whether the Think toggle applies. OpenAI-compatible APIs have no
    /// common way to ask for it (their reasoning still shows if they send it).
    pub fn can_think(&self) -> bool {
        matches!(self, Cloud::Anthropic { .. })
    }
}

/// Streams one cloud response. With `last_round`, the model may not call
/// tools, which forces a written answer; the tools are still sent, since
/// changing them mid-reply would discard Claude's earlier reasoning.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn stream_round(
    state: &AppState,
    choice: &ModelChoice,
    cloud: &Cloud,
    messages: &[ModelMessage],
    tools: Option<&Value>,
    last_round: bool,
    think: bool,
    sink: &mut Sink<'_>,
) -> Result<Round, Stop> {
    match cloud {
        Cloud::OpenAi { url, key, public_only } => {
            let client = if *public_only {
                public_client(url).await.map_err(Stop::Failed)?
            } else {
                state.client().clone()
            };
            stream_openai(state, choice, &client, url, key, messages, tools, last_round, sink).await
        }
        Cloud::Anthropic { key } => stream_anthropic(state, choice, key, messages, tools, last_round, think, sink).await,
    }
}

// ======================================================================
// OpenAI-compatible
// ======================================================================

#[allow(clippy::too_many_arguments)]
async fn stream_openai(
    state: &AppState,
    choice: &ModelChoice,
    client: &reqwest::Client,
    base: &str,
    key: &str,
    messages: &[ModelMessage],
    tools: Option<&Value>,
    last_round: bool,
    sink: &mut Sink<'_>,
) -> Result<Round, Stop> {
    let mut body = json!({
        "model": choice.model,
        "messages": openai_messages(messages),
        "stream": true,
    });
    if let Some(tools) = tools {
        body["tools"] = tools.clone();
        body["tool_choice"] = json!(if last_round { "none" } else { "auto" });
    }
    let request = client.post(format!("{base}/chat/completions")).bearer_auth(key).json(&body).send();
    let response = wait_for_model(state, choice, request, sink.send)
        .await?
        .map_err(|e| Stop::Failed(format!("Could not reach {}: {e}", choice.label)))?;
    let response = check_status(response, &choice.label).await?;

    // Tool calls arrive in pieces, keyed by their index.
    let mut calls: Vec<(String, String, String)> = Vec::new(); // id, name, arguments
    let mut finished = false;
    let mut chunks = response.bytes_stream();
    let mut buffer: Vec<u8> = Vec::new();
    'read: while let Some(chunk) = wait_for_model(state, choice, chunks.next(), sink.send).await? {
        buffer.extend_from_slice(&chunk.map_err(|e| Stop::Failed(format!("Lost connection to {}: {e}", choice.label)))?);
        for data in take_events(&mut buffer) {
            if data == "[DONE]" {
                finished = true;
                break 'read;
            }
            let event: Value = serde_json::from_str(&data)
                .map_err(|e| Stop::Failed(format!("Unexpected response from {}: {e}", choice.label)))?;
            if let Some(error) = event.get("error") {
                return Err(Stop::Failed(format!("{} error: {}", choice.label, error_message(error))));
            }
            let Some(item) = event["choices"].get(0) else { continue };
            let delta = &item["delta"];
            // DeepSeek calls it reasoning_content; OpenRouter, reasoning.
            for field in ["reasoning_content", "reasoning"] {
                if let Some(text) = delta[field].as_str().filter(|t| !t.is_empty()) {
                    sink.thinking(text.to_string())?;
                }
            }
            if let Some(text) = delta["content"].as_str().filter(|t| !t.is_empty()) {
                sink.text(text.to_string())?;
            }
            for (position, call) in delta["tool_calls"].as_array().into_iter().flatten().enumerate() {
                let index = call["index"].as_u64().map(|i| i as usize).unwrap_or(position);
                if calls.len() <= index {
                    calls.resize(index + 1, Default::default());
                }
                let entry = &mut calls[index];
                if let Some(id) = call["id"].as_str() {
                    entry.0 = id.to_string();
                }
                if let Some(name) = call["function"]["name"].as_str() {
                    entry.1.push_str(name);
                }
                if let Some(arguments) = call["function"]["arguments"].as_str() {
                    entry.2.push_str(arguments);
                }
            }
            if let Some(reason) = item["finish_reason"].as_str() {
                finished = true;
                if reason == "length" && sink.content.trim().is_empty() && calls.is_empty() {
                    return Err(Stop::Failed("The model's reply was too long and was cut off.".into()));
                }
            }
        }
    }
    if !finished {
        return Err(Stop::Failed(format!("{} closed the connection before finishing the reply.", choice.label)));
    }
    let calls = calls
        .into_iter()
        .filter(|(_, name, _)| !name.is_empty())
        .enumerate()
        .map(|(i, (id, name, arguments))| {
            // Kept as text if it isn't valid JSON; the tool then reports the error.
            let arguments = if arguments.trim().is_empty() {
                json!({})
            } else {
                serde_json::from_str(&arguments).unwrap_or(Value::String(arguments))
            };
            let id = if id.is_empty() { format!("call_{i}") } else { id };
            json!({ "id": id, "function": { "name": name, "arguments": arguments } })
        })
        .collect();
    Ok(Round { content: std::mem::take(&mut sink.content), calls, raw: None })
}

/// The conversation in OpenAI's format. Tool results are matched to the
/// calls before them in order, so older history without ids works too.
fn openai_messages(messages: &[ModelMessage]) -> Vec<Value> {
    let mut out = Vec::new();
    let mut pending: VecDeque<String> = VecDeque::new();
    let mut made = 0;
    for m in messages {
        match m.role.as_str() {
            "assistant" => {
                let mut message = json!({ "role": "assistant", "content": m.content });
                let calls: Vec<Value> = m
                    .tool_calls
                    .iter()
                    .flatten()
                    .map(|call| {
                        let id = call_id(call, &mut made);
                        pending.push_back(id.clone());
                        let arguments = match &call["function"]["arguments"] {
                            Value::String(s) => s.clone(),
                            other => other.to_string(),
                        };
                        json!({
                            "id": id,
                            "type": "function",
                            "function": { "name": call["function"]["name"], "arguments": arguments },
                        })
                    })
                    .collect();
                if !calls.is_empty() {
                    message["tool_calls"] = Value::Array(calls);
                }
                out.push(message);
            }
            "tool" => {
                let queued = pending.pop_front();
                let id = m.tool_call_id.clone().or(queued).unwrap_or_default();
                out.push(json!({ "role": "tool", "tool_call_id": id, "content": m.content }));
            }
            role => out.push(json!({ "role": role, "content": m.content })),
        }
    }
    out
}

// ======================================================================
// Anthropic
// ======================================================================

#[allow(clippy::too_many_arguments)]
async fn stream_anthropic(
    state: &AppState,
    choice: &ModelChoice,
    key: &str,
    messages: &[ModelMessage],
    tools: Option<&Value>,
    last_round: bool,
    think: bool,
    sink: &mut Sink<'_>,
) -> Result<Round, Stop> {
    let (system, messages) = anthropic_messages(messages);
    let mut body = json!({
        "model": choice.model,
        "max_tokens": if think { ANTHROPIC_THINKING_MAX_TOKENS } else { ANTHROPIC_MAX_TOKENS },
        "stream": true,
        "system": system,
        "messages": messages,
        // Chat answers well at low effort; Think asks for more.
        "output_config": { "effort": if think { "high" } else { "low" } },
        // Caches the tools, system prompt and history for the next round.
        "cache_control": { "type": "ephemeral" },
    });
    if think {
        // "summarized" shows a readable summary in the Think panel; the
        // default shows nothing.
        body["thinking"] = json!({ "type": "adaptive", "display": "summarized" });
    }
    if let Some(tools) = tools {
        body["tools"] = anthropic_tools(tools);
        body["tool_choice"] = json!({ "type": if last_round { "none" } else { "auto" } });
    }
    let mut request = state
        .client()
        .post(ANTHROPIC_URL)
        .header("x-api-key", key)
        .header("anthropic-version", ANTHROPIC_VERSION);
    if has_fallbacks(&choice.model) {
        // If the model's safety checks decline, the API retries on a
        // suitable model instead of stopping.
        body["fallbacks"] = json!("default");
        request = request.header("anthropic-beta", "server-side-fallback-2026-07-01");
    }
    let request = request.json(&body).send();
    let response = wait_for_model(state, choice, request, sink.send)
        .await?
        .map_err(|e| Stop::Failed(format!("Could not reach Anthropic: {e}")))?;
    let response = check_status(response, "Anthropic").await?;

    // The reply's content blocks, rebuilt as they stream, so they can be sent
    // back unchanged (thinking included) while the tools run.
    let mut blocks: Vec<Value> = Vec::new();
    let mut tool_json: Vec<String> = Vec::new();
    let mut stop_reason = String::new();
    let mut finished = false;
    let mut chunks = response.bytes_stream();
    let mut buffer: Vec<u8> = Vec::new();
    'read: while let Some(chunk) = wait_for_model(state, choice, chunks.next(), sink.send).await? {
        buffer.extend_from_slice(&chunk.map_err(|e| Stop::Failed(format!("Lost connection to Anthropic: {e}")))?);
        for data in take_events(&mut buffer) {
            let event: Value =
                serde_json::from_str(&data).map_err(|e| Stop::Failed(format!("Unexpected response from Anthropic: {e}")))?;
            let index = event["index"].as_u64().unwrap_or(0) as usize;
            match event["type"].as_str().unwrap_or_default() {
                "content_block_start" => {
                    if blocks.len() <= index {
                        blocks.resize(index + 1, Value::Null);
                        tool_json.resize(index + 1, String::new());
                    }
                    blocks[index] = event["content_block"].clone();
                }
                "content_block_delta" => {
                    let delta = &event["delta"];
                    let Some(block) = blocks.get_mut(index) else { continue };
                    match delta["type"].as_str().unwrap_or_default() {
                        "text_delta" => {
                            let text = delta["text"].as_str().unwrap_or_default();
                            append(block, "text", text);
                            if !text.is_empty() {
                                sink.text(text.to_string())?;
                            }
                        }
                        "thinking_delta" => {
                            let text = delta["thinking"].as_str().unwrap_or_default();
                            append(block, "thinking", text);
                            if !text.is_empty() {
                                sink.thinking(text.to_string())?;
                            }
                        }
                        "signature_delta" => block["signature"] = delta["signature"].clone(),
                        "input_json_delta" => tool_json[index].push_str(delta["partial_json"].as_str().unwrap_or_default()),
                        _ => {}
                    }
                }
                "content_block_stop" => {
                    if let Some(block) = blocks.get_mut(index).filter(|b| b["type"] == "tool_use") {
                        let text = std::mem::take(&mut tool_json[index]);
                        block["input"] = if text.trim().is_empty() {
                            json!({})
                        } else {
                            // Streamed input isn't checked by the API; bad JSON
                            // goes to the tool as text, which reports the error.
                            serde_json::from_str(&text).unwrap_or_else(|_| json!({ "invalid_input": text }))
                        };
                    }
                }
                "message_delta" => {
                    if let Some(reason) = event["delta"]["stop_reason"].as_str() {
                        stop_reason = reason.to_string();
                    }
                }
                "message_stop" => {
                    finished = true;
                    break 'read;
                }
                "error" => return Err(Stop::Failed(format!("Anthropic error: {}", error_message(&event["error"])))),
                _ => {}
            }
        }
    }
    if !finished {
        return Err(Stop::Failed("Anthropic closed the connection before finishing the reply.".into()));
    }
    match stop_reason.as_str() {
        "refusal" => return Err(Stop::Failed("The model declined to answer this. Try rephrasing it.".into())),
        // A tool call cut off here may be incomplete, so it isn't run.
        "max_tokens" => return Err(Stop::Failed("The model's reply was too long and was cut off.".into())),
        _ => {}
    }

    let calls = blocks
        .iter()
        .filter(|b| b["type"] == "tool_use")
        .map(|b| {
            let arguments = match b["input"].get("invalid_input") {
                Some(text) => text.clone(),
                None => b["input"].clone(),
            };
            json!({ "id": b["id"], "function": { "name": b["name"], "arguments": arguments } })
        })
        .collect();
    // Bad input becomes {} in what's sent back, which the API accepts.
    for block in blocks.iter_mut().filter(|b| b["type"] == "tool_use" && b["input"].get("invalid_input").is_some()) {
        block["input"] = json!({});
    }
    let raw = Value::Array(blocks.into_iter().filter(|b| !b.is_null()).collect());
    Ok(Round { content: std::mem::take(&mut sink.content), calls, raw: Some(raw) })
}

/// The conversation in Anthropic's format: the system prompt apart, tool
/// results inside user messages, and turns of the same role merged.
///
/// Earlier replies are rebuilt from their text and tool calls, so their
/// thinking isn't sent back (allowed, as long as it's every earlier block).
/// Replies from this turn carry `raw`, the blocks exactly as they came,
/// which Claude needs to carry on after a tool call.
fn anthropic_messages(messages: &[ModelMessage]) -> (String, Vec<Value>) {
    let mut system = String::new();
    let mut out: Vec<Value> = Vec::new();
    let mut pending: VecDeque<String> = VecDeque::new();
    let mut made = 0;
    let push = |out: &mut Vec<Value>, role: &str, blocks: Vec<Value>| {
        if blocks.is_empty() {
            return;
        }
        match out.last_mut() {
            Some(last) if last["role"] == role => {
                last["content"].as_array_mut().expect("content is always an array").extend(blocks);
            }
            _ => out.push(json!({ "role": role, "content": blocks })),
        }
    };
    for m in messages {
        match m.role.as_str() {
            "system" => {
                if !system.is_empty() {
                    system.push_str("\n\n");
                }
                system.push_str(&m.content);
            }
            "assistant" => {
                let blocks = match &m.raw {
                    Some(Value::Array(raw)) => {
                        for b in raw.iter().filter(|b| b["type"] == "tool_use") {
                            pending.push_back(b["id"].as_str().unwrap_or_default().to_string());
                        }
                        raw.clone()
                    }
                    _ => {
                        let mut blocks = Vec::new();
                        if !m.content.trim().is_empty() {
                            blocks.push(json!({ "type": "text", "text": m.content }));
                        }
                        for call in m.tool_calls.iter().flatten() {
                            let id = call_id(call, &mut made);
                            pending.push_back(id.clone());
                            let input = match &call["function"]["arguments"] {
                                Value::Object(o) => Value::Object(o.clone()),
                                Value::String(s) => serde_json::from_str::<Map<String, Value>>(s).map(Value::Object).unwrap_or(json!({})),
                                _ => json!({}),
                            };
                            blocks.push(json!({ "type": "tool_use", "id": id, "name": call["function"]["name"], "input": input }));
                        }
                        blocks
                    }
                };
                push(&mut out, "assistant", blocks);
            }
            "tool" => {
                let queued = pending.pop_front();
                let id = m.tool_call_id.clone().or(queued).unwrap_or_default();
                push(&mut out, "user", vec![json!({ "type": "tool_result", "tool_use_id": id, "content": m.content })]);
            }
            _ => {
                if !m.content.is_empty() {
                    push(&mut out, "user", vec![json!({ "type": "text", "text": m.content })]);
                }
            }
        }
    }
    (system, out)
}

/// The tool definitions (OpenAI's shape) in Anthropic's.
fn anthropic_tools(tools: &Value) -> Value {
    tools
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| {
            let f = &t["function"];
            json!({
                "name": f["name"],
                "description": f["description"],
                "input_schema": f["parameters"],
                // Streams the input as it's written rather than in one piece.
                "eager_input_streaming": true,
            })
        })
        .collect()
}

/// Models that accept server-side fallbacks when their safety checks decline.
fn has_fallbacks(model: &str) -> bool {
    ["claude-fable-5-2", "claude-fable-5-1", "claude-mythos-5-2", "claude-mythos-5-1", "claude-opus-5-5", "claude-sonnet-5-5"]
        .contains(&model)
        || model == "claude-opus-5"
}

// ======================================================================
// Shared
// ======================================================================

/// A tool call's id, or a made-up one for older history that has none.
fn call_id(call: &Value, made: &mut usize) -> String {
    match call["id"].as_str().filter(|id| !id.is_empty()) {
        Some(id) => id.to_string(),
        None => {
            *made += 1;
            format!("call_t{made}")
        }
    }
}

fn append(block: &mut Value, field: &str, text: &str) {
    let mut current = block[field].as_str().unwrap_or_default().to_string();
    current.push_str(text);
    block[field] = Value::String(current);
}

/// The `data:` payloads of the complete server-sent events in `buffer`.
fn take_events(buffer: &mut Vec<u8>) -> Vec<String> {
    let mut out = Vec::new();
    while let Some(pos) = buffer.iter().position(|&b| b == b'\n') {
        let line: Vec<u8> = buffer.drain(..=pos).collect();
        let line = String::from_utf8_lossy(&line);
        if let Some(data) = line.trim_end_matches(['\r', '\n']).strip_prefix("data:") {
            out.push(data.trim_start().to_string());
        }
    }
    out
}

/// Turns an error status into a readable message.
async fn check_status(response: reqwest::Response, label: &str) -> Result<reqwest::Response, Stop> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let text = response.text().await.unwrap_or_default();
    let detail = serde_json::from_str::<Value>(&text).map(|v| error_message(&v["error"])).unwrap_or(text);
    let hint = match status.as_u16() {
        401 | 403 => " Check the API key on the Account page.",
        404 => " Check the model name and API address on the Account page.",
        429 => " The provider's rate or spending limit was reached.",
        _ => "",
    };
    Err(Stop::Failed(format!("{label} returned {status}: {detail}{hint}")))
}

fn error_message(error: &Value) -> String {
    error["message"].as_str().map(str::to_string).unwrap_or_else(|| error.to_string())
}

// ======================================================================
// Addresses people type in
// ======================================================================

/// Checks that `url` is https and points only at public addresses, so an
/// API address can't be used to reach the server's own network.
pub async fn check_public_url(url: &str) -> Result<(), String> {
    public_addresses(url).await.map(|_| ())
}

/// A client that connects only to the public addresses `url`'s host had
/// when checked, and doesn't follow redirects, so the check can't be dodged.
pub async fn public_client(url: &str) -> Result<reqwest::Client, String> {
    let (host, addresses) = public_addresses(url).await?;
    let mut builder = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(60))
        .redirect(reqwest::redirect::Policy::none());
    if host.parse::<IpAddr>().is_err() {
        builder = builder.resolve_to_addrs(&host, &addresses);
    }
    builder.build().map_err(|e| format!("Couldn't set up the connection: {e}"))
}

async fn public_addresses(url: &str) -> Result<(String, Vec<SocketAddr>), String> {
    let parsed = reqwest::Url::parse(url).map_err(|_| format!("“{url}” isn't a valid address."))?;
    if parsed.scheme() != "https" {
        return Err("The API address must start with https://.".into());
    }
    let host = parsed.host_str().ok_or("The API address has no host name.")?.trim_matches(['[', ']']).to_string();
    let port = parsed.port_or_known_default().unwrap_or(443);
    let addresses: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), port))
        .await
        .map_err(|_| format!("Couldn't find {host}."))?
        .collect();
    if addresses.is_empty() {
        return Err(format!("Couldn't find {host}."));
    }
    if addresses.iter().any(|a| !is_public(a.ip())) {
        return Err(format!("{host} is a private or local address. Only public API addresses can be used here."));
    }
    Ok((host, addresses))
}

fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, c, _] = v4.octets();
            !(v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || v4.is_documentation()
                || a == 0
                || (a == 100 && (64..128).contains(&b)) // shared address space
                || (a == 192 && b == 0 && c == 0)
                || (a == 198 && (18..20).contains(&b)) // benchmarking
                || a >= 240)
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_public(IpAddr::V4(v4));
            }
            let first = v6.segments()[0];
            !(v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (first & 0xfe00) == 0xfc00 // unique local
                || (first & 0xffc0) == 0xfe80 // link-local
                || first == 0x2001 && v6.segments()[1] == 0x0db8) // documentation
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(role: &str, content: &str) -> ModelMessage {
        ModelMessage::new(role, content)
    }

    #[test]
    fn private_addresses_are_refused() {
        for ip in ["127.0.0.1", "10.1.2.3", "192.168.1.77", "172.16.0.1", "169.254.169.254", "100.64.0.1", "::1", "fd00::1", "fe80::1", "::ffff:127.0.0.1"] {
            assert!(!is_public(ip.parse().unwrap()), "{ip} should be refused");
        }
        for ip in ["1.1.1.1", "160.79.104.10", "2606:4700::1111"] {
            assert!(is_public(ip.parse().unwrap()), "{ip} should be allowed");
        }
    }

    #[test]
    fn old_history_gets_matching_tool_ids() {
        let call = json!({ "function": { "name": "calculate", "arguments": { "expression": "1+1" } } });
        let history = vec![
            message("system", "Be brief."),
            message("user", "1+1?"),
            ModelMessage { tool_calls: Some(vec![call]), ..message("assistant", "") },
            ModelMessage { tool_name: Some("calculate".into()), ..message("tool", "2") },
            message("assistant", "2"),
        ];

        let openai = openai_messages(&history);
        assert_eq!(openai[2]["tool_calls"][0]["id"], openai[3]["tool_call_id"]);
        assert_eq!(openai[2]["tool_calls"][0]["function"]["arguments"], "{\"expression\":\"1+1\"}");

        let (system, anthropic) = anthropic_messages(&history);
        assert_eq!(system, "Be brief.");
        // user, assistant (tool_use), user (tool_result), assistant
        assert_eq!(anthropic.len(), 4);
        assert_eq!(anthropic[1]["content"][0]["type"], "tool_use");
        assert_eq!(anthropic[1]["content"][0]["id"], anthropic[2]["content"][0]["tool_use_id"]);
        assert_eq!(anthropic[1]["content"][0]["input"]["expression"], "1+1");
    }

    #[test]
    fn this_turns_replies_are_sent_back_unchanged() {
        let raw = json!([
            { "type": "thinking", "thinking": "Add them.", "signature": "sig" },
            { "type": "tool_use", "id": "toolu_1", "name": "calculate", "input": { "expression": "1+1" } }
        ]);
        let history = vec![
            message("user", "1+1?"),
            ModelMessage { raw: Some(raw.clone()), ..message("assistant", "") },
            ModelMessage { tool_call_id: Some("toolu_1".into()), ..message("tool", "2") },
        ];
        let (_, anthropic) = anthropic_messages(&history);
        assert_eq!(anthropic[1]["content"], raw);
        assert_eq!(anthropic[2]["content"][0]["tool_use_id"], "toolu_1");
    }

    #[test]
    fn events_are_read_line_by_line() {
        let mut buffer = b"event: ping\ndata: {\"a\":1}\r\n\ndata: [DO".to_vec();
        assert_eq!(take_events(&mut buffer), vec!["{\"a\":1}".to_string()]);
        buffer.extend_from_slice(b"NE]\n");
        assert_eq!(take_events(&mut buffer), vec!["[DONE]".to_string()]);
    }
}
