//! Tool registry and dispatch.

mod collections;
mod events;
pub(crate) mod item;
mod tasks;
mod write;

use std::sync::Arc;

use serde_json::{Map, Value};
use tokio::sync::OnceCell;

use crate::caldav::{AuthLatch, CalDav};
use crate::config::{Access, Config};
use crate::error::ToolError;

/// Shared state of all tool calls: configuration and the CalDAV client,
/// connected on first use and retried after a failed discovery.
pub struct Ctx {
    pub cfg: Arc<Config>,
    dav: OnceCell<CalDav>,
    latch: Arc<AuthLatch>,
}

impl Ctx {
    pub fn new(cfg: Arc<Config>) -> Ctx {
        Ctx {
            cfg,
            dav: OnceCell::new(),
            latch: Arc::new(AuthLatch::default()),
        }
    }

    pub async fn dav(&self) -> Result<&CalDav, ToolError> {
        if self.latch.tripped() {
            return Err(ToolError::UpstreamAuth);
        }
        self.dav
            .get_or_try_init(|| CalDav::connect_with(&self.cfg.stalwart, self.latch.clone()))
            .await
    }
}

pub struct ToolSpec {
    pub name: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub input_schema: Map<String, Value>,
    pub access: Access,
    pub hints: Hints,
}

/// MCP tool annotations: what a call does to the user's data.
#[derive(Clone, Copy, Debug)]
pub struct Hints {
    pub read_only: bool,
    pub destructive: bool,
    pub idempotent: bool,
}

impl Hints {
    pub const READ: Hints = Hints {
        read_only: true,
        destructive: false,
        idempotent: true,
    };
}

/// The tools a key with `access` may see and call.
pub fn visible(specs: Vec<ToolSpec>, access: Access) -> Vec<ToolSpec> {
    specs
        .into_iter()
        .filter(|s| access == Access::Write || s.access == Access::Read)
        .collect()
}

pub(crate) fn schema<T: schemars::JsonSchema>() -> Map<String, Value> {
    match serde_json::to_value(schemars::schema_for!(T)) {
        Ok(Value::Object(m)) => m,
        _ => Map::new(),
    }
}

pub(crate) fn parse<T: serde::de::DeserializeOwned>(args: Value) -> Result<T, ToolError> {
    serde_json::from_value(args).map_err(|e| ToolError::InvalidArgument(e.to_string()))
}

/// Characters a tool result may use: well under claude.ai's limit of about
/// 150,000 characters per tool result.
pub const RESULT_BUDGET_CHARS: usize = 100_000;

/// Keeps items in order while both the count and the serialised size stay
/// within bounds. The flag says whether anything was left out.
pub(crate) fn fit(items: Vec<Value>, limit: usize) -> (Vec<Value>, bool) {
    let total = items.len();
    let mut size = 0;
    let mut kept = Vec::new();
    for item in items {
        let len = item.to_string().len() + 1;
        if kept.len() == limit || size + len > RESULT_BUDGET_CHARS {
            break;
        }
        size += len;
        kept.push(item);
    }
    let truncated = kept.len() < total;
    (kept, truncated)
}

pub fn specs() -> Vec<ToolSpec> {
    vec![
        collections::spec(),
        events::spec(),
        tasks::spec(),
        item::spec(),
    ]
    .into_iter()
    .chain(write::specs())
    .collect()
}

pub async fn call(ctx: &Ctx, name: &str, args: Value) -> Result<Value, ToolError> {
    match name {
        "list_collections" => collections::call(ctx, args).await,
        "list_events" => events::call(ctx, args).await,
        "list_tasks" => tasks::call(ctx, args).await,
        "get_item" => item::call(ctx, args).await,
        "create_event" => write::create_event(ctx, args).await,
        "create_task" => write::create_task(ctx, args).await,
        "update_event" => write::update_event(ctx, args).await,
        "update_task" => write::update_task(ctx, args).await,
        "delete_item" => write::delete_item(ctx, args).await,
        other => Err(ToolError::InvalidArgument(format!(
            "unknown tool {other:?}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn spec(name: &'static str, access: Access) -> ToolSpec {
        ToolSpec {
            name,
            title: "",
            description: "",
            input_schema: Map::new(),
            access,
            hints: Hints::READ,
        }
    }

    #[test]
    fn read_access_sees_only_read_tools() {
        let specs = || vec![spec("r", Access::Read), spec("w", Access::Write)];
        let names = |v: Vec<ToolSpec>| v.into_iter().map(|s| s.name).collect::<Vec<_>>();
        assert_eq!(names(visible(specs(), Access::Read)), ["r"]);
        assert_eq!(names(visible(specs(), Access::Write)), ["r", "w"]);
    }

    #[test]
    fn fit_stops_at_character_budget() {
        let items: Vec<Value> = (0..300)
            .map(|i| json!({"n": i, "pad": "x".repeat(1000)}))
            .collect();
        let (kept, truncated) = fit(items, 500);
        let size: usize = kept.iter().map(|v| v.to_string().len()).sum();
        assert!(size <= RESULT_BUDGET_CHARS, "{size}");
        assert!(kept.len() < 300 && !kept.is_empty());
        assert!(truncated);
    }

    #[test]
    fn fit_respects_limit_and_reports_nothing_cut() {
        let items: Vec<Value> = (0..10).map(|i| json!({"n": i})).collect();
        assert_eq!(fit(items.clone(), 5).0.len(), 5);
        assert!(fit(items.clone(), 5).1);
        assert!(!fit(items, 10).1);
    }
}
