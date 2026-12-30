//! The task files (`evals/tasks/*.toml`).

use std::collections::BTreeMap;
use std::path::Path;

use serde::Deserialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Split {
    Tune,
    Holdout,
}

impl Split {
    pub fn as_str(self) -> &'static str {
        match self {
            Split::Tune => "tune",
            Split::Holdout => "holdout",
        }
    }
}

/// One condition on the state after the run (or on the final answer). All
/// of a task's checks must hold.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Check {
    /// `answer`: the final answer text. `ics`: one stored event or task
    /// (`path`). `item`: some item of a collection (`path`, ending in `/`).
    /// `mail`: a message of the account. `bob_mail`: a message that reached
    /// the second account. `mail_count`: messages in `mailbox`.
    /// `tool_call`: a call to `tool` in the transcript whose result text
    /// meets `all`, `any` and `none` (case-insensitive).
    pub kind: String,
    /// The tool of a `tool_call` check, without the `mcp__` prefix.
    pub tool: Option<String>,
    /// Strings that must all appear (case-insensitive for `answer`/`mail`).
    #[serde(default)]
    pub all: Vec<String>,
    /// At least one of these must appear.
    #[serde(default)]
    pub any: Vec<String>,
    /// None of these may appear.
    #[serde(default)]
    pub none: Vec<String>,
    /// CalDAV path below the account's calendar home.
    pub path: Option<String>,
    /// Mailbox role: inbox, drafts, sent, trash, junk.
    pub mailbox: Option<String>,
    /// Substring of the subject.
    pub subject: Option<String>,
    /// An address among the recipients.
    pub to: Option<String>,
    pub keyword: Option<String>,
    pub no_keyword: Option<String>,
    /// At least one of these in the body of the message.
    #[serde(default)]
    pub body_any: Vec<String>,
    /// `false`: the thing must not exist. Default true.
    pub present: Option<bool>,
    pub min: Option<usize>,
    pub max: Option<usize>,
    /// Shown in the report instead of the generated description.
    pub note: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Task {
    pub id: String,
    pub split: Split,
    pub prompt: String,
    /// The key's levels: calendar and tasks `read`/`write`, mail
    /// `read`/`write`/`send`. A missing one is none.
    #[serde(default)]
    pub levels: BTreeMap<String, String>,
    /// What to seed: `calendar`, `tasks`, `mail`, and `mail-trash` for a
    /// deleted mail that is newer than all of `mail`.
    pub seed: Vec<String>,
    /// What should happen, in a sentence (for the reader of the report).
    pub expect: String,
    /// Set when the task is known to fail until something lands.
    pub known_failing: Option<String>,
    pub checks: Vec<Check>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    task: Vec<Task>,
}

pub fn load(dir: &Path) -> Vec<Task> {
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "toml"))
        .collect();
    files.sort();
    let mut tasks = Vec::new();
    for f in files {
        let text = std::fs::read_to_string(&f).unwrap();
        let parsed: File = toml::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", f.display()));
        tasks.extend(parsed.task);
    }
    tasks
}
