//! Reads the `--output-format stream-json` transcript of a headless run.

use serde_json::Value;

#[derive(Debug, Clone)]
pub struct ToolCall {
    /// Tool name without the `mcp__<server>__` prefix.
    pub name: String,
    pub input: Value,
    pub is_error: bool,
    /// The first part of the result text.
    pub result: String,
}

#[derive(Debug, Clone, Default)]
pub struct Run {
    pub tool_calls: Vec<ToolCall>,
    pub turns: u64,
    /// Input tokens including cache creation and cache reads.
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub duration_ms: u64,
    pub cost_usd: f64,
    pub final_answer: String,
    pub is_error: bool,
    pub model: String,
    /// `name:status` of the MCP servers the session started with.
    pub mcp_servers: Vec<String>,
    pub tools_at_start: Vec<String>,
    pub saw_result: bool,
}

impl Run {
    pub fn tool_errors(&self) -> usize {
        self.tool_calls.iter().filter(|c| c.is_error).count()
    }
}

fn text_of(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| p["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn u(v: &Value) -> u64 {
    v.as_u64().unwrap_or(0)
}

pub fn parse(stdout: &str) -> Run {
    let mut run = Run::default();
    // The last usage seen per assistant message id, for runs that end
    // without a result event.
    let mut usage_by_message: Vec<(String, u64, u64, u64)> = Vec::new();
    for line in stdout.lines() {
        let Ok(ev) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match ev["type"].as_str() {
            Some("system") if ev["subtype"] == "init" => {
                run.model = ev["model"].as_str().unwrap_or_default().to_string();
                run.mcp_servers = ev["mcp_servers"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .map(|s| {
                                format!(
                                    "{}:{}",
                                    s["name"].as_str().unwrap_or("?"),
                                    s["status"].as_str().unwrap_or("?")
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                run.tools_at_start = ev["tools"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|t| t.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
            }
            Some("assistant") => {
                let msg = &ev["message"];
                let id = msg["id"].as_str().unwrap_or_default().to_string();
                let usage = &msg["usage"];
                if !id.is_empty() && usage.is_object() {
                    let input = u(&usage["input_tokens"])
                        + u(&usage["cache_creation_input_tokens"])
                        + u(&usage["cache_read_input_tokens"]);
                    let entry = (
                        id.clone(),
                        input,
                        u(&usage["output_tokens"]),
                        u(&usage["cache_read_input_tokens"]),
                    );
                    match usage_by_message.iter_mut().find(|e| e.0 == id) {
                        Some(e) => *e = entry,
                        None => usage_by_message.push(entry),
                    }
                }
                for block in msg["content"].as_array().into_iter().flatten() {
                    if block["type"] == "tool_use" {
                        let full = block["name"].as_str().unwrap_or_default();
                        let name = full
                            .strip_prefix("mcp__")
                            .and_then(|r| r.split_once("__"))
                            .map_or(full, |(_, n)| n);
                        run.tool_calls.push(ToolCall {
                            name: name.to_string(),
                            input: block["input"].clone(),
                            is_error: false,
                            result: String::new(),
                        });
                        // Remember the id to match the result.
                        let id = block["id"].as_str().unwrap_or_default().to_string();
                        run.tool_calls.last_mut().unwrap().result = format!("\u{0}{id}");
                    }
                }
            }
            Some("user") => {
                for block in ev["message"]["content"].as_array().into_iter().flatten() {
                    if block["type"] != "tool_result" {
                        continue;
                    }
                    let id = block["tool_use_id"].as_str().unwrap_or_default();
                    let marker = format!("\u{0}{id}");
                    if let Some(call) = run.tool_calls.iter_mut().find(|c| c.result == marker) {
                        call.is_error = block["is_error"] == true;
                        let text = text_of(&block["content"]);
                        call.result = text.chars().take(600).collect();
                    }
                }
            }
            Some("result") => {
                run.saw_result = true;
                run.is_error = ev["is_error"] == true;
                run.final_answer = ev["result"].as_str().unwrap_or_default().to_string();
                run.turns = u(&ev["num_turns"]);
                run.duration_ms = u(&ev["duration_ms"]);
                run.cost_usd = ev["total_cost_usd"].as_f64().unwrap_or(0.0);
                let usage = &ev["usage"];
                run.input_tokens = u(&usage["input_tokens"])
                    + u(&usage["cache_creation_input_tokens"])
                    + u(&usage["cache_read_input_tokens"]);
                run.output_tokens = u(&usage["output_tokens"]);
                run.cache_read_tokens = u(&usage["cache_read_input_tokens"]);
            }
            _ => {}
        }
    }
    // Calls whose result never came back keep no marker text.
    for c in &mut run.tool_calls {
        if c.result.starts_with('\u{0}') {
            c.result = "(no result)".into();
        }
    }
    if !run.saw_result {
        run.input_tokens = usage_by_message.iter().map(|e| e.1).sum();
        run.output_tokens = usage_by_message.iter().map(|e| e.2).sum();
        run.cache_read_tokens = usage_by_message.iter().map(|e| e.3).sum();
        run.turns = usage_by_message.len() as u64;
    }
    run
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_calls_errors_tokens_and_answer() {
        let t = [
            r#"{"type":"system","subtype":"init","model":"m","mcp_servers":[{"name":"stalwart","status":"connected"}],"tools":["mcp__stalwart__list_events"]}"#,
            r#"{"type":"assistant","message":{"id":"a1","content":[{"type":"tool_use","id":"t1","name":"mcp__stalwart__list_events","input":{"from":"2026-12-22"}}],"usage":{"input_tokens":3,"cache_creation_input_tokens":10,"cache_read_input_tokens":5,"output_tokens":7}}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t1","is_error":true,"content":[{"type":"text","text":"{\"error\":\"not_permitted\"}"}]}]}}"#,
            r#"not json"#,
            r#"{"type":"result","is_error":false,"result":"done","num_turns":2,"duration_ms":1500,"total_cost_usd":0.5,"usage":{"input_tokens":4,"cache_creation_input_tokens":10,"cache_read_input_tokens":20,"output_tokens":9}}"#,
        ]
        .join("\n");
        let r = parse(&t);
        assert_eq!(r.tool_calls.len(), 1);
        assert_eq!(r.tool_calls[0].name, "list_events");
        assert!(r.tool_calls[0].is_error);
        assert!(r.tool_calls[0].result.contains("not_permitted"));
        assert_eq!(r.tool_errors(), 1);
        assert_eq!((r.input_tokens, r.output_tokens, r.turns), (34, 9, 2));
        assert_eq!(r.final_answer, "done");
        assert_eq!(r.mcp_servers, ["stalwart:connected"]);
    }
}
