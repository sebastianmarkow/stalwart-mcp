//! `evals/report.md`.

use std::fmt::Write;

use crate::stream::Run;
use crate::tasks::{Split, Task};
use crate::verify::Outcome;

pub struct TaskResult {
    pub task: Task,
    pub run: Run,
    pub outcomes: Vec<Outcome>,
    /// Wall time of the `claude` process, seconds.
    pub seconds: f64,
    /// Harness-level trouble (timeout, no result event, claude exit code).
    pub problem: Option<String>,
}

impl TaskResult {
    pub fn passed(&self) -> bool {
        self.problem.is_none() && self.outcomes.iter().all(|o| o.ok)
    }
}

fn k(n: u64) -> String {
    if n >= 1000 {
        format!("{:.1}k", n as f64 / 1000.0)
    } else {
        n.to_string()
    }
}

fn clip(s: &str, n: usize) -> String {
    let one_line = s.replace('\n', " ");
    if one_line.chars().count() <= n {
        one_line
    } else {
        format!("{}...", one_line.chars().take(n).collect::<String>())
    }
}

fn row(r: &TaskResult) -> String {
    format!(
        "| {} | {} | {} | {} | {} | {} / {} | {:.0} |\n",
        r.task.id,
        r.task.split.as_str(),
        match (r.passed(), &r.task.known_failing) {
            (true, _) => "pass",
            (false, Some(_)) => "FAIL (known)",
            (false, None) => "FAIL",
        },
        r.run.tool_calls.len(),
        r.run.tool_errors(),
        k(r.run.input_tokens),
        k(r.run.output_tokens),
        r.seconds
    )
}

/// `text` without the email addresses of real people. Claude Code puts the
/// logged-in account's address into the model's context, and a report
/// copies parts of answers and tool results. Only addresses at
/// `example.com`, `example.net` and `example.org` (the seed's own, and
/// their subdomains) stay; any other becomes `<redacted>`.
pub fn redact(text: &str) -> String {
    let is_address_char = |c: char| c.is_alphanumeric() || "._%+-@".contains(c);
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        let plain = rest.find(is_address_char).unwrap_or(rest.len());
        out.push_str(&rest[..plain]);
        rest = &rest[plain..];
        let run = rest.find(|c| !is_address_char(c)).unwrap_or(rest.len());
        let (word, tail) = rest.split_at(run);
        // Dots and the like at the end belong to the sentence.
        let address = word.trim_end_matches(|c| "._%+-".contains(c));
        out.push_str(&redact_word(address));
        out.push_str(&word[address.len()..]);
        rest = tail;
    }
    out
}

/// `word` (a run of address characters), as it is or `<redacted>` when it
/// is an address at a domain that is not an example domain.
fn redact_word(word: &str) -> String {
    let Some((local, domain)) = word.split_once('@') else {
        return word.to_string();
    };
    let looks_like_address = !local.is_empty() && domain.contains('.');
    let domain = domain.to_lowercase();
    let example = ["example.com", "example.net", "example.org"]
        .iter()
        .any(|d| domain == *d || domain.ends_with(&format!(".{d}")));
    if looks_like_address && !(example && !domain.contains('@')) {
        "<redacted>".to_string()
    } else {
        word.to_string()
    }
}

pub fn render(results: &[TaskResult], header: &str) -> String {
    let mut md = String::from("# Evaluation report\n\n");
    md.push_str(header);
    md.push_str("\n## Totals\n\n| split | tasks | passed | tool calls | tool errors | tokens in / out | seconds |\n|---|---|---|---|---|---|---|\n");
    for split in [Split::Tune, Split::Holdout] {
        let rs: Vec<&TaskResult> = results.iter().filter(|r| r.task.split == split).collect();
        if rs.is_empty() {
            continue;
        }
        let _ = writeln!(
            md,
            "| {} | {} | {} | {} | {} | {} / {} | {:.0} |",
            split.as_str(),
            rs.len(),
            rs.iter().filter(|r| r.passed()).count(),
            rs.iter().map(|r| r.run.tool_calls.len()).sum::<usize>(),
            rs.iter().map(|r| r.run.tool_errors()).sum::<usize>(),
            k(rs.iter().map(|r| r.run.input_tokens).sum()),
            k(rs.iter().map(|r| r.run.output_tokens).sum()),
            rs.iter().map(|r| r.seconds).sum::<f64>()
        );
    }
    md.push_str("\n`tokens in` counts input, cache creation and cache reads.\n");
    for split in [Split::Tune, Split::Holdout] {
        let rs: Vec<&TaskResult> = results.iter().filter(|r| r.task.split == split).collect();
        if rs.is_empty() {
            continue;
        }
        let _ = write!(
            md,
            "\n## Tasks: {}\n\n| id | split | result | calls | errors | tokens in / out | s |\n|---|---|---|---|---|---|---|\n",
            split.as_str()
        );
        for r in rs {
            md.push_str(&row(r));
        }
    }
    let failed: Vec<&TaskResult> = results.iter().filter(|r| !r.passed()).collect();
    if !failed.is_empty() {
        md.push_str("\n## Failures\n");
    }
    for r in failed {
        let _ = write!(md, "\n### {} ({})\n\n", r.task.id, r.task.split.as_str());
        let _ = writeln!(md, "Prompt: {}\n", clip(&r.task.prompt, 300));
        let _ = writeln!(md, "Expected: {}\n", r.task.expect);
        if let Some(why) = &r.task.known_failing {
            let _ = writeln!(md, "Known failing: {why}\n");
        }
        if let Some(p) = &r.problem {
            let _ = writeln!(md, "Harness problem: {p}\n");
        }
        md.push_str("Checks:\n\n");
        for o in &r.outcomes {
            let _ = writeln!(
                md,
                "- {} {}{}",
                if o.ok { "ok  " } else { "FAIL" },
                o.what,
                if o.ok {
                    String::new()
                } else {
                    format!(" ({})", o.detail)
                }
            );
        }
        md.push_str("\nTool calls:\n\n");
        if r.run.tool_calls.is_empty() {
            md.push_str("(none)\n");
        }
        for (i, c) in r.run.tool_calls.iter().enumerate() {
            let _ = writeln!(
                md,
                "{}. `{}({})` -> {}{}",
                i + 1,
                c.name,
                clip(&c.input.to_string(), 160),
                if c.is_error { "ERROR " } else { "ok " },
                clip(&c.result, if c.is_error { 220 } else { 80 })
            );
        }
        let _ = writeln!(md, "\nFinal answer: {}", clip(&r.run.final_answer, 700));
    }
    redact(&md)
}

#[cfg(test)]
mod tests {
    use super::redact;

    /// An address, put together here so that the file holds no address of
    /// a real domain.
    fn at(local: &str, domain: &str) -> String {
        format!("{local}@{domain}")
    }

    #[test]
    fn addresses_outside_the_example_domains_are_redacted() {
        let ext = at("jane.doe+x", "gmail.com");
        let sub = at("bob", "mail.example.net");
        assert_eq!(
            redact(&format!("from {ext} to alice@example.com, {sub}.")),
            format!("from <redacted> to alice@example.com, {sub}.")
        );
        let work = at("someone", "company.io");
        let upper = at("Bob.Smith", "EXAMPLE.ORG");
        let near = at("x", "notexample.com");
        assert_eq!(
            redact(&format!("({work}) and <{upper}>; {near}")),
            format!("(<redacted>) and <{upper}>; <redacted>")
        );
        // Look-alikes of the allowed domains are not them.
        let lookalikes = [
            at("a", "example.com.evil.io"),
            at("b", "evilexample.com"),
            at("c", "example.com-x.io"),
        ];
        assert_eq!(
            redact(&lookalikes.join(" ")),
            "<redacted> <redacted> <redacted>"
        );
        // An @ that is no address stays: a mention, a bare @, an empty side.
        assert_eq!(
            redact("@claude @ x a@b @example.com"),
            "@claude @ x a@b @example.com"
        );
        assert_eq!(redact("no address here"), "no address here");
    }

    #[test]
    fn the_rendered_report_is_redacted() {
        let header = format!("Account: {}\n", at("me", "private.dev"));
        let md = super::render(&[], &header);
        assert!(!md.contains("private.dev"), "{md}");
        assert!(md.contains("<redacted>"), "{md}");
    }
}
