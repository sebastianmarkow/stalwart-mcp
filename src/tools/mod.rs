//! Tool registry and dispatch.

mod collections;
mod events;
mod item;
mod tasks;

use std::sync::Arc;

use serde_json::{Map, Value};
use tokio::sync::OnceCell;

use crate::caldav::CalDav;
use crate::config::Config;
use crate::error::ToolError;

/// Shared state of all tool calls: configuration and the CalDAV client,
/// connected on first use and retried after a failed discovery.
pub struct Ctx {
    pub cfg: Arc<Config>,
    dav: OnceCell<CalDav>,
}

impl Ctx {
    pub fn new(cfg: Arc<Config>) -> Ctx {
        Ctx {
            cfg,
            dav: OnceCell::new(),
        }
    }

    pub async fn dav(&self) -> Result<&CalDav, ToolError> {
        self.dav
            .get_or_try_init(|| CalDav::connect(&self.cfg.stalwart))
            .await
    }
}

pub struct ToolSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub input_schema: Map<String, Value>,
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

pub fn specs() -> Vec<ToolSpec> {
    vec![
        collections::spec(),
        events::spec(),
        tasks::spec(),
        item::spec(),
    ]
}

pub async fn call(ctx: &Ctx, name: &str, args: Value) -> Result<Value, ToolError> {
    match name {
        "list_collections" => collections::call(ctx, args).await,
        "list_events" => events::call(ctx, args).await,
        "list_tasks" => tasks::call(ctx, args).await,
        "get_item" => item::call(ctx, args).await,
        other => Err(ToolError::InvalidArgument(format!(
            "unknown tool {other:?}"
        ))),
    }
}
