//! iCalendar and vCard text as content lines, for edits in place: every line
//! an edit does not name keeps its stored bytes, folding included.

/// A content line: as it is stored, and with its folds undone.
#[derive(Clone)]
pub(crate) struct Line {
    pub(crate) raw: String,
    pub(crate) text: String,
}

impl Line {
    /// A new line, folded as needed.
    pub(crate) fn new(text: String) -> Line {
        Line {
            raw: fold(&text),
            text,
        }
    }
}

/// The content lines of a stored object.
pub(crate) fn lines(stored: &str) -> Vec<Line> {
    let mut lines: Vec<Line> = Vec::new();
    for phys in stored
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
    {
        if phys.is_empty() {
            continue;
        }
        match (phys.starts_with([' ', '\t']), lines.last_mut()) {
            (true, Some(last)) => {
                last.raw.push_str("\r\n");
                last.raw.push_str(phys);
                last.text.push_str(&phys[1..]);
            }
            _ => lines.push(Line {
                raw: phys.to_string(),
                text: phys.to_string(),
            }),
        }
    }
    lines
}

/// The object these lines make.
pub(crate) fn render(lines: &[Line]) -> String {
    let mut out = String::new();
    for l in lines {
        out.push_str(&l.raw);
        out.push_str("\r\n");
    }
    out
}

/// Whether every line of `stored` is among `lines` byte for byte, but for
/// those whose text is in `removed`.
pub(crate) fn preserved(stored: &str, lines: &[Line], removed: &[String]) -> bool {
    let mut kept: Vec<&str> = lines.iter().map(|l| l.raw.as_str()).collect();
    let mut removed = removed.to_vec();
    self::lines(stored).iter().all(|line| {
        if let Some(i) = removed.iter().position(|r| *r == line.text) {
            removed.swap_remove(i);
        } else if let Some(i) = kept.iter().position(|k| *k == line.raw) {
            kept.swap_remove(i);
        } else {
            return false;
        }
        true
    })
}

/// Folds a content line at 75 octets (RFC 5545, 3.1; RFC 6350, 3.2).
fn fold(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    let mut width = 0;
    for ch in text.chars() {
        let len = ch.len_utf8();
        if width + len > 75 {
            out.push_str("\r\n ");
            width = 1;
        }
        out.push(ch);
        width += len;
    }
    out
}

/// TEXT value escaping (RFC 5545, 3.3.11; RFC 6350, 3.4).
pub(crate) fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            ';' => out.push_str("\\;"),
            ',' => out.push_str("\\,"),
            '\n' => out.push_str("\\n"),
            '\r' => {}
            c => out.push(c),
        }
    }
    out
}
