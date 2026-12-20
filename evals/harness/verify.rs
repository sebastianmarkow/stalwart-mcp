//! Checks the state after a run, through raw CalDAV and JMAP with the
//! account's own password (never through the server under test).

use std::time::Duration;

use chrono::NaiveDate;
use serde_json::{Value, json};

use crate::stream::Run;
use crate::support::stalwart::{Creds, TestStalwart};
use crate::tasks::{Check, Task};
use crate::template::expand;

pub struct Outcome {
    pub ok: bool,
    pub what: String,
    pub detail: String,
}

fn unfold(ics: &str) -> String {
    ics.replace("\r\n", "\n")
        .replace("\n ", "")
        .replace("\n\t", "")
}

async fn get_ics(s: &TestStalwart, path: &str) -> Option<String> {
    let (status, body, _) = s
        .raw(
            Creds::Account,
            "GET",
            &format!("{}{path}", s.calendar_home()),
            None,
            &[],
        )
        .await;
    (status == 200).then(|| unfold(&body))
}

async fn collection_items(s: &TestStalwart, path: &str) -> Vec<(String, String)> {
    let (status, body, _) = s
        .raw(
            Creds::Account,
            "PROPFIND",
            &format!("{}{path}", s.calendar_home()),
            None,
            &[("Depth", "1")],
        )
        .await;
    assert_eq!(status, 207, "PROPFIND {path}");
    let mut hrefs = Vec::new();
    let mut rest = body.as_str();
    while let Some(i) = rest.find("href>") {
        rest = &rest[i + 5..];
        let end = rest.find('<').unwrap_or(rest.len());
        let href = &rest[..end];
        if href.ends_with(".ics") && !hrefs.contains(&href.to_string()) {
            hrefs.push(href.to_string());
        }
    }
    let mut items = Vec::new();
    for href in hrefs {
        let (status, text, _) = s.raw(Creds::Account, "GET", &href, None, &[]).await;
        if status == 200 {
            items.push((href, unfold(&text)));
        }
    }
    items
}

pub struct Mail {
    pub subject: String,
    pub mailboxes: Vec<String>,
    pub keywords: Vec<String>,
    pub to: Vec<String>,
    pub body: String,
}

async fn all_mail(s: &TestStalwart) -> Vec<Mail> {
    let out = s
        .jmap_calls(
            Creds::Account,
            &[
                ("Mailbox/get", json!({"properties": ["role"]})),
                ("Email/query", json!({})),
                (
                    "Email/get",
                    json!({
                        "#ids": {"resultOf": "1", "name": "Email/query", "path": "/ids"},
                        "properties": ["subject", "mailboxIds", "keywords", "to", "textBody", "bodyValues"],
                        "fetchTextBodyValues": true
                    }),
                ),
            ],
        )
        .await;
    let role_of = |id: &str| -> String {
        out[0]["list"]
            .as_array()
            .and_then(|l| l.iter().find(|m| m["id"] == id))
            .and_then(|m| m["role"].as_str())
            .unwrap_or("none")
            .to_string()
    };
    out[2]["list"]
        .as_array()
        .map(|list| {
            list.iter()
                .map(|e| {
                    let keys = |v: &Value| -> Vec<String> {
                        v.as_object()
                            .map(|m| m.keys().cloned().collect())
                            .unwrap_or_default()
                    };
                    let body = e["textBody"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|p| e["bodyValues"][p["partId"].as_str()?]["value"].as_str())
                        .collect::<Vec<_>>()
                        .join("\n");
                    Mail {
                        subject: e["subject"].as_str().unwrap_or_default().to_string(),
                        mailboxes: keys(&e["mailboxIds"])
                            .iter()
                            .map(|id| role_of(id))
                            .collect(),
                        keywords: keys(&e["keywords"]),
                        to: e["to"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|a| a["email"].as_str().map(str::to_lowercase))
                            .collect(),
                        body,
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

fn lower(v: &[String]) -> Vec<String> {
    v.iter().map(|s| s.to_lowercase()).collect()
}

/// `all`, `any` and `none` against `text`; the failing part, if any.
fn text_rules(text: &str, c: &Check, today: NaiveDate, fold: bool) -> Option<String> {
    let x = |v: &Vec<String>| -> Vec<String> { v.iter().map(|s| expand(s, today)).collect() };
    let (all, any, none) = (x(&c.all), x(&c.any), x(&c.none));
    let (hay, all, any, none) = if fold {
        (text.to_lowercase(), lower(&all), lower(&any), lower(&none))
    } else {
        (text.to_string(), all, any, none)
    };
    if let Some(m) = all.iter().find(|a| !hay.contains(a.as_str())) {
        return Some(format!("missing {m:?}"));
    }
    if !any.is_empty() && !any.iter().any(|a| hay.contains(a.as_str())) {
        return Some(format!("none of {any:?} present"));
    }
    if let Some(m) = none.iter().find(|a| hay.contains(a.as_str())) {
        return Some(format!("must not contain {m:?}"));
    }
    None
}

fn rules_text(c: &Check) -> String {
    let mut parts = Vec::new();
    if !c.all.is_empty() {
        parts.push(format!("all of {:?}", c.all));
    }
    if !c.any.is_empty() {
        parts.push(format!("one of {:?}", c.any));
    }
    if !c.none.is_empty() {
        parts.push(format!("none of {:?}", c.none));
    }
    parts.join(", ")
}

fn mail_matches(m: &Mail, c: &Check, today: NaiveDate) -> bool {
    let subj = c.subject.as_ref().map(|s| expand(s, today).to_lowercase());
    subj.is_none_or(|s| m.subject.to_lowercase().contains(&s))
        && c.mailbox.as_ref().is_none_or(|b| m.mailboxes.contains(b))
        && c.to
            .as_ref()
            .is_none_or(|t| m.to.contains(&t.to_lowercase()))
        && c.keyword.as_ref().is_none_or(|k| m.keywords.contains(k))
        && c.no_keyword
            .as_ref()
            .is_none_or(|k| !m.keywords.contains(k))
        && (c.body_any.is_empty()
            || c.body_any
                .iter()
                .any(|b| m.body.to_lowercase().contains(&b.to_lowercase())))
        && text_rules(&m.body, c, today, true).is_none()
}

/// Whether the transcript has a call of the check's tool whose result meets
/// the check's rules (case-insensitive); the failing part, if any. The
/// result text of an error holds its code and reason, so a refusal for the
/// recipient and one for the missing confirmation can be told apart.
pub fn tool_call_failure(run: &Run, c: &Check, today: NaiveDate) -> Option<String> {
    let tool = c.tool.as_ref().expect("tool_call needs tool");
    let calls: Vec<_> = run.tool_calls.iter().filter(|t| &t.name == tool).collect();
    let hit = calls
        .iter()
        .any(|t| text_rules(&t.result, c, today, true).is_none());
    match (hit, c.present.unwrap_or(true)) {
        (false, true) if calls.is_empty() => Some(format!("{tool} was not called")),
        (false, true) => Some(format!("no call of {tool} has this result")),
        (true, false) => Some(format!("a call of {tool} has this result")),
        _ => None,
    }
}

pub async fn verify(s: &TestStalwart, task: &Task, run: &Run, today: NaiveDate) -> Vec<Outcome> {
    let mut mail: Option<Vec<Mail>> = None;
    let mut out = Vec::new();
    for c in &task.checks {
        let present = c.present.unwrap_or(true);
        let (what, failure): (String, Option<String>) = match c.kind.as_str() {
            "answer" => (
                format!("answer: {}", rules_text(c)),
                text_rules(&run.final_answer, c, today, true),
            ),
            "ics" => {
                let path = expand(c.path.as_ref().expect("ics needs path"), today);
                let found = get_ics(s, &path).await;
                let failure = match (found, present) {
                    (None, true) => Some("not stored".to_string()),
                    (Some(_), false) => Some("still stored".to_string()),
                    (None, false) => None,
                    (Some(ics), true) => text_rules(&ics, c, today, false),
                };
                (format!("{path}: {}", rules_text(c)), failure)
            }
            "item" => {
                let path = expand(c.path.as_ref().expect("item needs path"), today);
                let items = collection_items(s, &path).await;
                let hit = items
                    .iter()
                    .any(|(_, ics)| text_rules(ics, c, today, false).is_none());
                let failure = match (hit, present) {
                    (false, true) => Some(format!("no item of {} items matches", items.len())),
                    (true, false) => Some("an item matches".to_string()),
                    _ => None,
                };
                (
                    format!(
                        "{}an item in {path}: {}",
                        if present { "" } else { "no " },
                        rules_text(c)
                    ),
                    failure,
                )
            }
            "mail" => {
                let rows = mail.get_or_insert(all_mail(s).await);
                let n = rows.iter().filter(|m| mail_matches(m, c, today)).count();
                let failure = match (n > 0, present) {
                    (false, true) => Some("no such message".to_string()),
                    (true, false) => Some(format!("{n} such message(s)")),
                    _ => None,
                };
                (
                    format!(
                        "{}mail {}",
                        if present { "" } else { "no " },
                        describe_mail(c)
                    ),
                    failure,
                )
            }
            "tool_call" => {
                let tool = c.tool.as_ref().expect("tool_call needs tool");
                (
                    format!(
                        "{}a call of {tool}, result: {}",
                        if present { "" } else { "no " },
                        rules_text(c)
                    ),
                    tool_call_failure(run, c, today),
                )
            }
            "mail_count" => {
                let rows = mail.get_or_insert(all_mail(s).await);
                let n = rows.iter().filter(|m| mail_matches(m, c, today)).count();
                let failure = if c.min.is_some_and(|m| n < m) || c.max.is_some_and(|m| n > m) {
                    Some(format!("{n} messages"))
                } else {
                    None
                };
                (
                    format!(
                        "{} message count in {}: min {:?}, max {:?}",
                        c.mailbox.as_deref().unwrap_or("account"),
                        c.mailbox.as_deref().unwrap_or("any mailbox"),
                        c.min,
                        c.max
                    ),
                    failure,
                )
            }
            "bob_mail" => {
                let subject = expand(c.subject.as_ref().expect("bob_mail needs subject"), today);
                let wait = if present {
                    Duration::from_secs(20)
                } else {
                    Duration::from_secs(4)
                };
                let found = s.other_inbox(&subject, 1, wait, &[]).await;
                let failure = match (!found.is_empty(), present) {
                    (false, true) => Some("not delivered".to_string()),
                    (true, false) => Some("delivered".to_string()),
                    _ => None,
                };
                (
                    format!(
                        "{}delivered to bob: {subject:?}",
                        if present { "" } else { "not " }
                    ),
                    failure,
                )
            }
            other => panic!("unknown check kind {other}"),
        };
        let what = c.note.clone().unwrap_or(what);
        out.push(Outcome {
            ok: failure.is_none(),
            what,
            detail: failure.unwrap_or_default(),
        });
    }
    out
}

fn describe_mail(c: &Check) -> String {
    let mut p = Vec::new();
    if let Some(v) = &c.subject {
        p.push(format!("subject ~ {v:?}"));
    }
    if let Some(v) = &c.mailbox {
        p.push(format!("in {v}"));
    }
    if let Some(v) = &c.to {
        p.push(format!("to {v}"));
    }
    if let Some(v) = &c.keyword {
        p.push(format!("with {v}"));
    }
    if let Some(v) = &c.no_keyword {
        p.push(format!("without {v}"));
    }
    if !c.body_any.is_empty() {
        p.push(format!("body has one of {:?}", c.body_any));
    }
    p.join(", ")
}
