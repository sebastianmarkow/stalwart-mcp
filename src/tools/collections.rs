use serde_json::{Value, json};

use super::{Caller, Ctx, ToolSpec, parse, schema};
use crate::caldav::{Comp, RawCollection};
use crate::config::Level;
use crate::error::ToolError;
use crate::ids;

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Args {}

pub fn spec() -> ToolSpec {
    ToolSpec {
        name: "list_collections",
        title: "List calendars and task lists",
        description: "List the account's calendars and task lists. Each has an id (pass it as \
            collection_ids to the list tools), a name, a colour, and what it holds: \"events\", \
            \"tasks\" or both.",
        input_schema: schema::<Args>(),
        scope: super::Scope::Either(crate::config::Level::Read),
        mail: crate::config::MailAccess::None,
        send_key: false,
        hints: super::Hints::READ,
        budget: None,
    }
}

/// What of a collection `caller` may read: events with a calendar level,
/// tasks with a tasks level.
pub(crate) fn readable(caller: Caller<'_>, c: &RawCollection) -> Vec<Comp> {
    c.components
        .iter()
        .copied()
        .filter(|comp| match comp {
            Comp::Event => caller.calendar >= Level::Read,
            Comp::Task => caller.tasks >= Level::Read,
        })
        .collect()
}

/// Whether `caller` gets to see the collection at all: it holds something
/// the key may read. A key with both sides sees every collection.
pub(crate) fn shown(caller: Caller<'_>, c: &RawCollection) -> bool {
    let both = caller.calendar >= Level::Read && caller.tasks >= Level::Read;
    both || !readable(caller, c).is_empty()
}

pub async fn call(ctx: &Ctx, caller: Caller<'_>, args: Value) -> Result<Value, ToolError> {
    let _: Args = parse(args)?;
    let dav = ctx.dav().await?;
    let mut out = Vec::new();
    for c in dav.collections().await? {
        if !shown(caller, &c) {
            continue;
        }
        let Ok(id) = ids::encode(dav.home(), &c.href) else {
            continue;
        };
        let holds: Vec<&str> = readable(caller, &c)
            .iter()
            .map(|comp| match comp {
                Comp::Event => "events",
                Comp::Task => "tasks",
            })
            .collect();
        out.push(json!({"id": id, "name": c.name, "color": c.color, "holds": holds}));
    }
    Ok(json!({"collections": out}))
}
