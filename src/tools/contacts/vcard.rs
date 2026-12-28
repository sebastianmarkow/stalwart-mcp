//! A vCard as Stalwart stores it, for edits in place (RFC 6350). An edit
//! replaces, removes or adds whole lines; every other line keeps its bytes.
//!
//! Lines belong together by their group. Apple's address books write a
//! label of the user's own as a line next to the one it names:
//! `item1.TEL:…` and `item1.X-ABLabel:Boat`.

use std::collections::HashSet;

use calcard::vcard::VCard;

use crate::content_lines::{self, Line, escape};
use crate::error::ToolError;

/// Lines that only say something about another line of their group.
const ABOUT_ANOTHER: [&str; 2] = [LABEL, "X-ABADR"];
const LABEL: &str = "X-ABLABEL";

/// One line: `group.NAME;PARAM=a,b:value`.
#[derive(Clone)]
pub(super) struct Prop {
    /// Group and name as they are written.
    head: String,
    /// The name in upper case.
    pub(super) name: String,
    params: Vec<Param>,
    /// The value as it is written, escapes and all.
    pub(super) value: String,
}

#[derive(Clone)]
struct Param {
    /// In upper case; a parameter without a name is a type.
    name: String,
    written: String,
    values: Vec<String>,
}

impl Param {
    fn new(name: &str, values: Vec<String>) -> Param {
        let quoted = |v: &String| {
            if v.contains([',', ';', ':']) {
                format!("\"{v}\"")
            } else {
                v.clone()
            }
        };
        let all: Vec<String> = values.iter().map(quoted).collect();
        Param {
            name: name.to_string(),
            written: format!("{name}={}", all.join(",")),
            values,
        }
    }

    fn parse(written: &str) -> Param {
        let (name, values) = written.split_once('=').unwrap_or(("TYPE", written));
        let values = split(values, ',', true).into_iter();
        Param {
            name: name.to_ascii_uppercase(),
            written: written.to_string(),
            values: values.map(|v| decode(v.trim_matches('"'))).collect(),
        }
    }
}

/// A parameter value with its escapes undone (RFC 6868).
fn decode(value: &str) -> String {
    let mut parts = value
        .split("^^")
        .map(|p| p.replace("^n", "\n").replace("^'", "\""));
    let first = parts.next().unwrap_or_default();
    parts.fold(first, |out, part| out + "^" + &part)
}

/// `text` at every `sep` that does not stand in quotes, or, for a value,
/// after a backslash.
fn split(text: &str, sep: char, quotes: bool) -> Vec<&str> {
    let (mut out, mut from, mut inside, mut escaped) = (Vec::new(), 0, false, false);
    for (at, c) in text.char_indices() {
        match c {
            '"' if quotes => inside = !inside,
            '\\' if !quotes && !escaped => {
                escaped = true;
                continue;
            }
            _ if c == sep && !inside && !escaped => {
                out.push(&text[from..at]);
                from = at + c.len_utf8();
            }
            _ => {}
        }
        escaped = false;
    }
    out.push(&text[from..]);
    out
}

/// The values of a list, as text.
pub(super) fn values(list: &str) -> impl Iterator<Item = String> {
    split(list, ',', false).into_iter().map(unescape)
}

/// A value with its escapes undone.
pub(super) fn unescape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        match (c, if c == '\\' { chars.next() } else { None }) {
            ('\\', Some('n' | 'N')) => out.push('\n'),
            // Stalwart's own, for the line break of an old card.
            ('\\', Some('r')) => {}
            ('\\', Some(c @ (',' | ';' | ':' | '\\'))) => out.push(c),
            ('\\', Some(other)) => out.extend(['\\', other]),
            _ => out.push(c),
        }
    }
    out
}

impl Prop {
    /// A new line of its own. `value` is written as it is.
    pub(super) fn new(name: &str, value: String) -> Prop {
        Prop {
            head: name.to_string(),
            name: name.to_string(),
            params: Vec::new(),
            value,
        }
    }

    fn parse(line: &str) -> Prop {
        let colon = split(line, ':', true)[0].len();
        let (head, value) = line.split_at(colon);
        let mut parts = split(head, ';', true).into_iter();
        let head = parts.next().unwrap_or_default();
        let name = head.split_once('.').map_or(head, |(_, name)| name);
        Prop {
            head: head.to_string(),
            name: name.to_ascii_uppercase(),
            params: parts.map(Param::parse).collect(),
            value: value.strip_prefix(':').unwrap_or_default().to_string(),
        }
    }

    fn line(&self) -> String {
        let mut out = self.head.clone();
        for p in &self.params {
            out.push(';');
            out.push_str(&p.written);
        }
        out.push(':');
        out.push_str(&self.value);
        out
    }

    fn group(&self) -> &str {
        self.head.split_once('.').map_or("", |(group, _)| group)
    }

    fn in_group(&self, group: &str) -> bool {
        !group.is_empty() && self.group().eq_ignore_ascii_case(group)
    }

    fn about_another(&self) -> bool {
        ABOUT_ANOTHER.contains(&self.name.as_str())
    }

    fn set_group(&mut self, group: &str) {
        let name = self.head.rsplit('.').next().unwrap_or_default();
        self.head = if group.is_empty() {
            name.to_string()
        } else {
            format!("{group}.{name}")
        };
    }

    /// The value as text.
    pub(super) fn text(&self) -> String {
        unescape(&self.value)
    }

    /// The parts of a structured value, as they are written.
    pub(super) fn parts(&self) -> Vec<&str> {
        split(&self.value, ';', false)
    }

    /// The first value of a parameter.
    pub(super) fn param(&self, name: &str) -> Option<&str> {
        let found = self.params.iter().find(|p| p.name == name)?;
        found.values.first().map(String::as_str)
    }

    pub(super) fn remove_param(&mut self, name: &str) {
        self.params.retain(|p| p.name != name);
    }

    pub(super) fn add_param(&mut self, name: &str, value: &str) {
        self.params.push(Param::new(name, vec![value.to_string()]));
    }

    pub(super) fn types(&self) -> impl Iterator<Item = &str> {
        let of_type = self.params.iter().filter(|p| p.name == "TYPE");
        of_type.flat_map(|p| p.values.iter().map(String::as_str))
    }

    /// Takes the types `without` away and adds `with`. The others stay.
    pub(super) fn change_types(&mut self, without: &[&str], with: &[&str]) {
        let is = |list: &[&str], t: &str| list.iter().any(|o| o.eq_ignore_ascii_case(t));
        let stay = self.types().filter(|t| !is(without, t) && !is(with, t));
        let types: Vec<&str> = stay.chain(with.iter().copied()).collect();
        if types.iter().copied().eq(self.types()) {
            return;
        }
        let types: Vec<String> = types.into_iter().map(str::to_string).collect();
        let at = self.params.iter().position(|p| p.name == "TYPE");
        self.remove_param("TYPE");
        if !types.is_empty() {
            let at = at.unwrap_or(0).min(self.params.len());
            self.params.insert(at, Param::new("TYPE", types));
        }
    }
}

struct Entry {
    prop: Prop,
    /// The line as it is to be stored; none once it is removed.
    line: Option<Line>,
}

pub(super) struct Card {
    entries: Vec<Entry>,
    added: Vec<Prop>,
    /// The text of every stored line an edit replaced or removed.
    removed: Vec<String>,
}

impl Card {
    pub(super) fn parse(stored: &str) -> Card {
        let entry = |line: Line| Entry {
            prop: Prop::parse(&line.text),
            line: Some(line),
        };
        Card {
            entries: content_lines::lines(stored)
                .into_iter()
                .map(entry)
                .collect(),
            added: Vec::new(),
            removed: Vec::new(),
        }
    }

    /// The stored lines, each with its place.
    fn props(&self) -> impl Iterator<Item = (usize, &Prop)> {
        let here = self.entries.iter().enumerate();
        here.filter(|(_, e)| e.line.is_some())
            .map(|(at, e)| (at, &e.prop))
    }

    /// The stored lines of this name (in upper case), each with its place.
    pub(super) fn all(&self, name: &str) -> impl Iterator<Item = (usize, &Prop)> {
        self.props().filter(move |(_, p)| p.name == name)
    }

    pub(super) fn first(&self, name: &str) -> Option<(usize, &Prop)> {
        self.all(name).next()
    }

    /// The first line of this name to edit and `put` back, or a new one.
    pub(super) fn own(&self, name: &str) -> (Option<usize>, Prop) {
        match self.first(name) {
            Some((at, prop)) => (Some(at), prop.clone()),
            None => (None, Prop::new(name, String::new())),
        }
    }

    pub(super) fn names(&self) -> impl Iterator<Item = &str> {
        self.props().map(|(_, p)| p.name.as_str())
    }

    pub(super) fn set(&mut self, at: usize, prop: Prop) {
        let entry = &mut self.entries[at];
        let Some(old) = entry.line.take_if(|old| old.text != prop.line()) else {
            return;
        };
        self.removed.push(old.text);
        entry.line = Some(Line::new(prop.line()));
        entry.prop = prop;
    }

    /// Replaces the line at `at`, or adds one. One that is left without a
    /// value is removed.
    pub(super) fn put(&mut self, at: Option<usize>, prop: Prop) {
        match at {
            Some(at) if prop.value.is_empty() => self.remove(at),
            Some(at) => self.set(at, prop),
            None => self.added.push(prop),
        }
    }

    /// Removes a line, and what only said something about it.
    pub(super) fn remove(&mut self, at: usize) {
        let group = self.entries[at].prop.group().to_string();
        self.take(at);
        if group.is_empty() {
            return;
        }
        let left = || self.props().filter(|(_, p)| p.in_group(&group));
        if left().any(|(_, p)| !p.about_another()) {
            return;
        }
        let about_it: Vec<usize> = left().map(|(at, _)| at).collect();
        about_it.into_iter().for_each(|at| self.take(at));
    }

    fn take(&mut self, at: usize) {
        if let Some(line) = self.entries[at].line.take() {
            self.removed.push(line.text);
        }
    }

    /// The label a line of its own gives to `prop`.
    pub(super) fn own_label(&self, prop: &Prop) -> Option<(usize, String)> {
        let mut labels = self.all(LABEL).filter(|(_, l)| l.in_group(prop.group()));
        labels.next().map(|(at, l)| (at, l.text()))
    }

    /// Gives `prop`, the line at `at` or a new one, a label of the user's
    /// own, or takes the one it has away.
    pub(super) fn set_own_label(
        &mut self,
        at: Option<usize>,
        prop: &mut Prop,
        label: Option<&str>,
    ) {
        // A label two lines share is not changed for one of them.
        let shared = self
            .props()
            .any(|(other, p)| Some(other) != at && p.in_group(prop.group()) && !p.about_another());
        let old = self.own_label(prop);
        let old = match old {
            Some(_) if shared => {
                prop.set_group("");
                None
            }
            other => other,
        };
        match (old, label) {
            (Some((at, _)), Some(label)) => {
                let mut line = self.entries[at].prop.clone();
                line.value = escape(label);
                self.set(at, line);
            }
            (Some((at, _)), None) => self.take(at),
            (None, Some(label)) => {
                if prop.group().is_empty() || shared {
                    prop.set_group(&self.free_group());
                }
                let mut line = Prop::new("X-ABLabel", escape(label));
                line.set_group(prop.group());
                self.added.push(line);
            }
            (None, None) => {}
        }
    }

    /// A group no line has, or had.
    fn free_group(&self) -> String {
        let props = self.entries.iter().map(|e| &e.prop).chain(&self.added);
        let taken: HashSet<String> = props.map(|p| p.group().to_ascii_lowercase()).collect();
        let mut names = (1..).map(|n| format!("item{n}"));
        names.find(|n| !taken.contains(n)).unwrap_or_default()
    }

    pub(super) fn changed(&self) -> bool {
        !self.removed.is_empty() || !self.added.is_empty()
    }

    /// The edited text of `stored`, after two checks: every stored line no
    /// edit named is still there byte for byte, and `calcard`, with which
    /// Stalwart reads what it is sent, reads each line there is.
    pub(super) fn finish(self, stored: &str) -> Result<String, ToolError> {
        let mut lines: Vec<Line> = self.entries.into_iter().filter_map(|e| e.line).collect();
        let is_end = |l: &Line| l.text.trim_end().eq_ignore_ascii_case("END:VCARD");
        let end = lines.iter().rposition(is_end).ok_or(ToolError::Upstream)?;
        let added = self.added.iter().map(|p| Line::new(p.line()));
        lines.splice(end..end, added);
        let text = content_lines::render(&lines);
        let unread = |text: &str, lines: usize| {
            let card = VCard::parse(text).ok()?;
            Some(lines as i64 - card.entries.len() as i64)
        };
        let before = unread(stored, content_lines::lines(stored).len());
        let intact = content_lines::preserved(stored, &lines, &self.removed)
            && before.is_some()
            && before == unread(&text, lines.len());
        if !intact {
            tracing::error!("preservation check failed; write refused");
            return Err(ToolError::Upstream);
        }
        Ok(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STORED: &str = "BEGIN:VCARD\r\nVERSION:4.0\r\nitem1.TEL;TYPE=pref:+49 30 1\r\nitem1.X-ABLabel:Boat\r\nitem2.EMAIL:a@x\r\nITEM2.TEL:2\r\nitem2.X-ABLabel:Both\r\nX-LONG:0123456789012345678901234567890123456789012345678901234567890\r\n 123\r\nEND:VCARD\r\n";

    fn at(card: &Card, name: &str, nth: usize) -> (usize, Prop) {
        let (at, prop) = card.all(name).nth(nth).unwrap();
        (at, prop.clone())
    }

    #[test]
    fn a_line_is_read_and_written_as_it_is() {
        for line in [
            r#"item1.TEL;TYPE=CELL,VOICE;PREF:0170 1"#,
            r#"ADR;LABEL="Lane 1;^nBonn: ^'x^'";TYPE=HOME:;;a\;b;c\,d;;1;"#,
            "NOTE:a:b;c",
            "X-ODD",
            r#"X-OPEN;A="b:c"#,
        ] {
            let expected = if line.contains(':') && !line.starts_with("X-OPEN") {
                line.to_string()
            } else {
                format!("{line}:")
            };
            assert_eq!(Prop::parse(line).line(), expected);
        }
        let p = Prop::parse(r#"item1.TEL;TYPE=CELL,VOICE;PREF:0170 1"#);
        assert_eq!((p.group(), p.name.as_str()), ("item1", "TEL"));
        assert_eq!(p.types().collect::<Vec<_>>(), ["CELL", "VOICE", "PREF"]);
        let p = Prop::parse(r#"ADR;LABEL="Lane 1;^nBonn: ^'x^'";TYPE=HOME:;;a\;b;c\,d;;1;"#);
        assert_eq!(p.param("LABEL"), Some("Lane 1;\nBonn: \"x\""));
        assert_eq!(p.parts(), ["", "", r"a\;b", r"c\,d", "", "1", ""]);
        assert_eq!(unescape(r"a\;b\,c\\n\nd\N\x\"), "a;b,c\\n\nd\n\\x\\");
        // Stalwart writes the carriage return of an old card like this.
        assert_eq!(unescape(r"one\r\ntwo"), "one\ntwo");
    }

    #[test]
    fn an_edit_changes_only_the_lines_it_names() {
        let mut card = Card::parse(STORED);
        let (line, mut tel) = at(&card, "TEL", 0);
        tel.change_types(&["CELL"], &["WORK"]);
        card.set(line, tel);
        card.put(None, Prop::new("NOTE", "x".repeat(80)));
        let text = card.finish(STORED).unwrap();
        let expected = STORED.replace("TYPE=pref:", "TYPE=pref,WORK:").replace(
            "END:",
            &format!("NOTE:{}\r\n {}\r\nEND:", "x".repeat(70), "x".repeat(10)),
        );
        assert_eq!(text, expected);
        // Nothing to change is no change.
        let mut card = Card::parse(STORED);
        let (line, mut tel) = at(&card, "TEL", 0);
        tel.change_types(&["CELL"], &["PREF"]);
        tel.change_types(&["CELL"], &["pref"]);
        card.set(line, at(&card, "TEL", 0).1);
        assert!(!card.changed());
    }

    /// A label goes with its line, unless another line has it too.
    #[test]
    fn a_label_of_ones_own_belongs_to_its_line() {
        let mut card = Card::parse(STORED);
        card.remove(at(&card, "TEL", 0).0);
        card.remove(at(&card, "TEL", 0).0);
        let text = card.finish(STORED).unwrap();
        assert!(!text.contains("Boat") && !text.contains("TEL"), "{text}");
        assert!(text.contains("item2.EMAIL:a@x\r\nitem2.X-ABLabel:Both\r\n"));

        for (nth, label, expected) in [
            (0, Some("Yacht, big"), vec!["item1.X-ABLabel:Yacht\\, big"]),
            (0, None, vec![]),
            (
                1,
                Some("Mine"),
                vec![
                    "item2.X-ABLabel:Both",
                    "item3.TEL:2",
                    "item3.X-ABLabel:Mine",
                ],
            ),
            (1, None, vec!["item2.X-ABLabel:Both", "TEL:2"]),
        ] {
            let mut card = Card::parse(STORED);
            let (line, mut tel) = at(&card, "TEL", nth);
            card.set_own_label(Some(line), &mut tel, label);
            card.set(line, tel);
            let text = card.finish(STORED).unwrap();
            for line in &expected {
                assert!(text.contains(&format!("\r\n{line}\r\n")), "{line}\n{text}");
            }
            assert_eq!(text.contains("X-ABLabel:Boat"), nth == 1, "{text}");
            assert!(text.contains("item2.EMAIL:a@x"));
        }
    }

    /// The checks before a write: a line lost, one changed, and one
    /// Stalwart would not read.
    #[test]
    fn a_write_that_would_lose_a_line_is_refused() {
        let break_it: [fn(&mut Card); 3] = [
            |card| card.entries[7].line = None,
            |card| card.entries[7].line = Some(Line::new("X-LONG:other".into())),
            |card| card.added.push(Prop::new("", String::new())),
        ];
        for (i, break_it) in break_it.into_iter().enumerate() {
            let mut card = Card::parse(STORED);
            break_it(&mut card);
            assert_eq!(card.finish(STORED), Err(ToolError::Upstream), "{i}");
        }
    }
}
