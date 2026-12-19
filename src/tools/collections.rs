use serde_json::{Value, json};

use super::{Ctx, ToolSpec, parse, schema};
use crate::caldav::Comp;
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
    }
}

pub async fn call(ctx: &Ctx, args: Value) -> Result<Value, ToolError> {
    let _: Args = parse(args)?;
    let dav = ctx.dav().await?;
    let mut out = Vec::new();
    for c in dav.collections().await? {
        let Ok(id) = ids::encode(dav.home(), &c.href) else {
            continue;
        };
        let holds: Vec<&str> = c
            .components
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
