use serde_json::{Value, json};

use super::{Caller, Ctx, ToolSpec, parse};
use crate::caldav::{Comp, RawCollection};
use crate::config::Level;
use crate::error::ToolError;
use crate::ids;

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Args {}

pub fn spec() -> ToolSpec {
    ToolSpec::new::<Args>(
        "list_collections",
        "List calendars and task lists",
        "List the account's calendars and task lists. Each has an id (pass it as \
            collection_ids to the list tools), a name, a colour, and what it holds: \"events\", \
            \"tasks\" or both.",
        super::Scope::Either(crate::config::Level::Read),
        super::Hints::READ,
    )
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

/// Collections to search: the chosen ones, or every one holding `comp`.
/// A chosen collection the caller's key is not shown in list_collections
/// is not there for it.
pub(super) async fn selected_collections(
    ctx: &Ctx,
    caller: Caller<'_>,
    ids_arg: Option<Vec<String>>,
    comp: Comp,
) -> Result<Vec<(String, RawCollection)>, ToolError> {
    let dav = ctx.dav().await?;
    let all = dav.collections().await?;
    let mut out = Vec::new();
    match ids_arg {
        Some(wanted) => {
            for id in wanted {
                let href = ids::decode(dav.home(), &id)?;
                if !href.ends_with('/') {
                    return Err(ToolError::InvalidId);
                }
                let c = all
                    .iter()
                    .find(|c| c.href == href && shown(caller, c))
                    .ok_or(ToolError::NotFound)?;
                out.push((id, c.clone()));
            }
        }
        None => {
            for c in all.into_iter().filter(|c| c.components.contains(&comp)) {
                if let Ok(id) = ids::encode(dav.home(), &c.href) {
                    out.push((id, c));
                }
            }
        }
    }
    Ok(out)
}

/// Entries a list call returns when it names no limit, and at most.
const DEFAULT_LIMIT: u32 = 100;
const MAX_LIMIT: u32 = 500;

/// The limit asked for, or the default; one out of range is refused.
pub(super) fn limit(arg: Option<u32>) -> Result<usize, ToolError> {
    let limit = arg.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(ToolError::invalid(format!(
            "limit must be between 1 and {MAX_LIMIT}"
        )));
    }
    Ok(limit as usize)
}

/// Whether one of `fields` holds `needle` (in lower case); every entry
/// does when there is none.
pub(super) fn mentions(needle: Option<&str>, fields: [&Option<String>; 2]) -> bool {
    needle.is_none_or(|n| {
        fields
            .iter()
            .any(|f| f.as_ref().is_some_and(|t| t.to_lowercase().contains(n)))
    })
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A limit out of range is refused, as the mail tools refuse theirs,
    /// not quietly replaced by another.
    #[test]
    fn limit_out_of_range_is_invalid_argument() {
        assert_eq!(limit(None), Ok(DEFAULT_LIMIT as usize));
        assert_eq!(limit(Some(1)), Ok(1));
        assert_eq!(limit(Some(MAX_LIMIT)), Ok(MAX_LIMIT as usize));
        for out_of_range in [0, MAX_LIMIT + 1, u32::MAX] {
            assert!(
                matches!(limit(Some(out_of_range)), Err(ToolError::InvalidArgument(m)) if m.contains("between 1 and 500")),
                "{out_of_range}"
            );
        }
    }
}
