//! One renderer for a live run and for `agentcli replay`, so a replay looks
//! exactly like the run did.
//!
//! During a run every step goes through [`emit`]: it logs the event, then
//! renders it. Replay reads the log back and renders each line with the same
//! code. Nothing else prints a session's progress.
//!
//! Streams, as in a live run: progress (tool calls, results, approvals, text
//! the model writes alongside its calls, errors) goes to stderr; the final
//! answer and the list of changed files go to stdout.
//!
//! ```text
//! [2] → edit_file({"path":"calc.py","old_str":"a - b","new_str":"a + b"})
//!      ← edited calc.py at line 2: -1 +1 lines (now 2 lines)
//! [3] → run_command({"command":"pytest -q","timeout_secs":null})
//!      ✓ approved
//!      ← exit code: 0
//! ```

use std::fs::File;
use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;

use crate::events::{Event, EventLog, FileStatus, Outcome, Record};

/// Logs `event`, then renders it: what every live step goes through. `turn`
/// is the current model turn (any value for events outside the loop).
pub fn emit(log: &EventLog, event: Event, turn: usize) {
    log.emit(event.clone());
    render(&event, turn);
}

/// Renders `e` to the terminal (stdout and stderr).
pub fn render(e: &Event, turn: usize) {
    let _ = write_event(e, turn, &mut io::stdout().lock(), &mut io::stderr().lock());
}

/// Renders `e` to `out` (what stdout gets) and `err` (what stderr gets).
/// `turn` numbers the tool calls (`[turn] → ...`).
pub fn write_event(e: &Event, turn: usize, out: &mut dyn Write, err: &mut dyn Write) -> io::Result<()> {
    match e {
        // The user just typed the task; the `log:` line is printed by the CLI.
        Event::SessionStart { .. } => Ok(()),

        // No tool calls: this is the final answer (a refusal counts).
        Event::ModelResponse { content, refusal, tool_calls, .. } if tool_calls.is_empty() => {
            match content.as_ref().or(refusal.as_ref()) {
                Some(answer) => writeln!(out, "{answer}"),
                None => Ok(()),
            }
        }
        // Text the model wrote alongside its tool calls.
        Event::ModelResponse { content, .. } => match content.as_deref().filter(|t| !t.trim().is_empty()) {
            Some(text) => writeln!(err, "{text}"),
            None => Ok(()),
        },

        Event::ToolCall { name, arguments, .. } => writeln!(err, "[{turn}] → {name}({arguments})"),

        Event::Approval { approved: true, auto: true, .. } => writeln!(err, "     ✓ approved (--yes)"),
        Event::Approval { approved: true, auto: false, .. } => writeln!(err, "     ✓ approved"),
        // Why comes next, in the `← ERROR: ...` result line.
        Event::Approval { approved: false, .. } => writeln!(err, "     ✗ not approved"),

        Event::ToolResult { output, .. } => writeln!(err, "     ← {}", output.lines().next().unwrap_or("")),

        Event::FilesChanged { git: false, .. } => writeln!(out, "\nFiles changed: unknown (not a git repository)"),
        Event::FilesChanged { files, .. } => {
            writeln!(out, "\nFiles changed:")?;
            if files.is_empty() {
                return writeln!(out, " (none)");
            }
            for f in files {
                match (f.status, f.added, f.removed) {
                    (FileStatus::New, ..) => writeln!(out, " {} (new)", f.path)?,
                    (FileStatus::Modified, Some(a), Some(r)) => writeln!(out, " {} (+{a} -{r})", f.path)?,
                    (FileStatus::Modified, ..) => writeln!(out, " {} (binary)", f.path)?,
                }
            }
            Ok(())
        }

        Event::SessionEnd { outcome: Outcome::Finished, .. } => Ok(()),
        Event::SessionEnd { error, .. } => writeln!(err, "agent: {}", error.as_deref().unwrap_or("stopped")),
    }
}

/// `agentcli replay <file>`: renders a session log as the run showed it.
pub fn replay(path: &Path) -> Result<(), String> {
    let file = File::open(path).map_err(|e| format!("replay: {}: {e}", path.display()))?;
    replay_from(BufReader::new(file), &mut io::stdout().lock(), &mut io::stderr().lock())
        .map_err(|e| format!("replay: {}: {e}", path.display()))
}

/// Renders every record read from `log`, in order, to `out` and `err`. Stops
/// at the first line that is not a record, naming its line number.
///
/// Two things are replay's own, not the live run's: a header from
/// `session_start` (see `write_header`), and a note at the end of a log
/// without a `session_end` (the run was killed). Both go to `err`, so `out`
/// stays exactly what the live run printed there.
pub fn replay_from(log: impl BufRead, out: &mut dyn Write, err: &mut dyn Write) -> Result<(), String> {
    let mut turn = 0;
    let mut ended = false;
    for (i, line) in log.lines().enumerate() {
        let line = line.map_err(|e| e.to_string())?;
        if line.trim().is_empty() {
            continue;
        }
        let record: Record = serde_json::from_str(&line).map_err(|e| format!("line {}: {e}", i + 1))?;
        // Tool calls belong to the latest model turn, as in the live loop.
        if let Event::ModelResponse { turn: t, .. } = record.event {
            turn = t;
        }
        ended |= matches!(record.event, Event::SessionEnd { .. });
        write_header(&record, err).map_err(|e| e.to_string())?;
        write_event(&record.event, turn, out, err).map_err(|e| e.to_string())?;
    }
    if !ended {
        writeln!(err, "(the log ends here, with no session_end: the run was interrupted)").map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// For a `session_start` record, says which run this is before its steps:
///
/// ```text
/// ── session 20261204T163142Z-cd326e ──
/// started  2026-12-04T16:31:42.123Z
/// repo     /Users/me/calc
/// mode     agent · gpt-4o-mini · up to 6 turns · agentcli 0.1.0
/// task     calc.py has a bug in add. Fix it, then run the tests.
///
/// ```
///
/// A task over several lines keeps its lines, indented under the first.
/// Other records write nothing. Live runs have no header: the user just
/// typed the task.
pub fn write_header(record: &Record, err: &mut dyn Write) -> io::Result<()> {
    let Event::SessionStart { agentcli_version, model, mode, repo, task, max_turns, .. } = &record.event else {
        return Ok(());
    };
    let task = task.trim().replace('\n', "\n         ");
    writeln!(err, "── session {} ──", record.session_id)?;
    writeln!(err, "started  {}", record.ts)?;
    writeln!(err, "repo     {repo}")?;
    writeln!(err, "mode     {mode} · {model} · up to {max_turns} turns · agentcli {agentcli_version}")?;
    writeln!(err, "task     {task}")?;
    writeln!(err)
}

#[cfg(test)]
#[path = "tests/render_tests.rs"]
mod tests;
