//! Writes the files under `evals/seed/` into a fresh Stalwart.

use std::path::{Path, PathBuf};

use chrono::NaiveDate;

use crate::support::stalwart::{Creds, TestStalwart};
use crate::template::expand;

pub fn seed_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("evals/seed")
}

fn files(dir: &Path, ext: &str) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut v: Vec<PathBuf> = rd
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == ext))
        .collect();
    v.sort();
    v
}

fn subdirs(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut v: Vec<PathBuf> = rd
        .map(|e| e.unwrap().path())
        .filter(|p| p.is_dir())
        .collect();
    v.sort();
    v
}

fn crlf(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\n', "\r\n")
}

async fn put(s: &TestStalwart, path: &str, text: &str) {
    let (status, body, _) = s
        .raw(
            Creds::Account,
            "PUT",
            path,
            Some(&crlf(text)),
            &[
                ("Content-Type", "text/calendar; charset=utf-8"),
                ("If-None-Match", "*"),
            ],
        )
        .await;
    assert!(
        status == 201 || status == 204,
        "PUT {path}: {status} {body}"
    );
}

pub async fn seed(s: &TestStalwart, groups: &[String], today: NaiveDate) {
    seed_named(s, groups, today, &|file| file.to_string()).await
}

/// As `seed`, with each event and task stored under `name(file)` in place
/// of its file name: for measuring with the names other clients give.
pub async fn seed_named(
    s: &TestStalwart,
    groups: &[String],
    today: NaiveDate,
    name: &dyn Fn(&str) -> String,
) {
    for g in groups {
        match g.as_str() {
            "calendar" => seed_calendar(s, today, name).await,
            "tasks" => seed_tasks(s, today, name).await,
            "mail" | "mail-trash" => seed_mail(s, g, today).await,
            other => panic!("unknown seed group {other}"),
        }
    }
}

async fn seed_calendar(s: &TestStalwart, today: NaiveDate, rename: &dyn Fn(&str) -> String) {
    for dir in subdirs(&seed_dir().join("calendar")) {
        let name = dir.file_name().unwrap().to_str().unwrap().to_string();
        for f in files(&dir, "ics") {
            let text = expand(&std::fs::read_to_string(&f).unwrap(), today);
            let file = rename(f.file_name().unwrap().to_str().unwrap());
            put(s, &format!("{}{name}/{file}", s.calendar_home()), &text).await;
        }
    }
}

async fn seed_tasks(s: &TestStalwart, today: NaiveDate, rename: &dyn Fn(&str) -> String) {
    for dir in subdirs(&seed_dir().join("tasks")) {
        let name = dir.file_name().unwrap().to_str().unwrap().to_string();
        let mut display = name.clone();
        display[..1].make_ascii_uppercase();
        let body = format!(
            r#"<?xml version="1.0"?><C:mkcalendar xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><D:set><D:prop><D:displayname>{display}</D:displayname><C:supported-calendar-component-set><C:comp name="VTODO"/></C:supported-calendar-component-set></D:prop></D:set></C:mkcalendar>"#
        );
        let (status, resp, _) = s
            .raw(
                Creds::Account,
                "MKCALENDAR",
                &format!("{}{name}/", s.calendar_home()),
                Some(&body),
                &[],
            )
            .await;
        assert_eq!(status, 201, "MKCALENDAR {name}: {resp}");
        for f in files(&dir, "ics") {
            let text = expand(&std::fs::read_to_string(&f).unwrap(), today);
            let file = rename(f.file_name().unwrap().to_str().unwrap());
            put(s, &format!("{}{name}/{file}", s.calendar_home()), &text).await;
        }
    }
}

/// `01-name.seen.flagged.eml`: the dots between the name and `eml` are
/// keywords. Mail in `drafts` is a draft.
async fn seed_mail(s: &TestStalwart, group: &str, today: NaiveDate) {
    let mut last: Option<(String, String)> = None;
    for dir in subdirs(&seed_dir().join(group)) {
        let role = dir.file_name().unwrap().to_str().unwrap().to_string();
        for f in files(&dir, "eml") {
            let stem = f.file_stem().unwrap().to_str().unwrap().to_string();
            let mut keywords: Vec<&str> = Vec::new();
            for flag in stem.split('.').skip(1) {
                keywords.push(match flag {
                    "seen" => "$seen",
                    "flagged" => "$flagged",
                    other => panic!("unknown mail flag {other} in {stem}"),
                });
            }
            if role == "drafts" {
                keywords.push("$draft");
                keywords.push("$seen");
            }
            let text = expand(&std::fs::read_to_string(&f).unwrap(), today);
            let date = text
                .lines()
                .find_map(|l| l.strip_prefix("Date: "))
                .expect("Date header");
            let received = chrono::DateTime::parse_from_rfc2822(date.trim())
                .unwrap_or_else(|e| panic!("{stem}: {date}: {e}"))
                .with_timezone(&chrono::Utc)
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
            let subject = text
                .lines()
                .find_map(|l| l.strip_prefix("Subject: "))
                .unwrap_or_default()
                .to_string();
            let imported = s
                .import_email(crlf(&text).as_bytes(), &role, &keywords, &received)
                .await;
            if role == "inbox" || role == "trash" {
                last = Some((subject, imported.id));
            }
        }
    }
    // Search indexing runs in the background: wait for the last message.
    if let Some((subject, id)) = last
        && let Some(word) = subject
            .split(|c: char| !c.is_alphabetic())
            .find(|w| w.len() > 3)
    {
        s.wait_until_searchable(word, &id).await;
    }
}
