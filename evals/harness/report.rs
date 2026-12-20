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
    md
}
