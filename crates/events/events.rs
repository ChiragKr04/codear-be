#![allow(dead_code)] // the readers and test helpers are for replay tools; the binary only writes.

//! The event log: one JSON object per line, written to
//! `<repo>/.agentcli/logs/<session_id>.jsonl` as the run happens.
//!
//! It records a session's full history: what the model said and asked for,
//! what each tool returned, what the user approved, and what changed. The AI
//! interviewer, the evaluator and the web replay all read it.
//!
//! Each line is a [`Record`]: an envelope (`seq`, `ts`, `session_id`) with the
//! [`Event`] flattened into it, tagged by `kind`:
//!
//! ```text
//! {"seq":3,"ts":"2026-12-04T21:43:01.123Z","session_id":"20261204T214301Z-3fa9c2","kind":"tool_call","call_id":"call_abc","name":"read_file","arguments":"{\"path\":\"src/main.rs\"}"}
//! ```
//!
//! A session's events, in order:
//!
//! ```text
//! session_start
//! ( model_response  ( tool_call  approval?  tool_result )* )*
//! files_changed
//! session_end
//! ```
//!
//! `approval` appears only for `run_command`, and only once its arguments
//! were valid enough to ask. `files_changed` and `session_end` are written on
//! every outcome (finished, max turns, error), so a log without `session_end`
//! means the process was killed or crashed mid-run.
//!
//! The folder is inside `.agentcli`, which the write tools refuse to touch
//! (`sandbox::PROTECTED`), so the agent cannot edit its own record with
//! `write_file` or `edit_file`.
//!
//! Handy `jq` queries:
//!
//! ```text
//! jq -c 'select(.kind == "tool_call") | {name, arguments}' log.jsonl
//! jq -c 'select(.kind == "approval" and .approved == false)' log.jsonl
//! jq -s 'map(select(.kind == "tool_result")) | sort_by(-.duration_ms) | .[0]' log.jsonl
//! ```

use std::cell::{Cell, RefCell};
use std::collections::hash_map::RandomState;
use std::fs::{self, OpenOptions};
use std::hash::{BuildHasher, Hasher};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

pub use crate::provider::Usage;

/// Where the logs live, relative to the repo root.
pub const LOG_DIR: &str = ".agentcli/logs";

/// One line of the log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Record {
    /// 1, 2, 3, ... in the order the events were written.
    pub seq: u64,
    /// UTC, RFC 3339 with milliseconds: `2026-12-04T21:43:01.123Z`.
    pub ts: String,
    pub session_id: String,
    #[serde(flatten)]
    pub event: Event,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Event {
    /// The run started. Holds everything needed to replay it: the exact
    /// system prompt and the tools that were offered.
    SessionStart {
        agentcli_version: String,
        model: String,
        mode: String,
        /// Absolute path of the repo (the sandbox root).
        repo: String,
        task: String,
        max_turns: usize,
        system_prompt: String,
        tools: Vec<String>,
    },
    /// One reply from the model.
    ModelResponse {
        /// 1-based turn number (one per model call).
        turn: usize,
        content: Option<String>,
        refusal: Option<String>,
        /// Empty when the model answered without calling a tool, which ends
        /// the run.
        tool_calls: Vec<LoggedCall>,
        finish_reason: Option<String>,
        usage: Option<Usage>,
    },
    /// A tool is about to run, exactly as the model asked for it.
    ToolCall {
        call_id: String,
        name: String,
        /// The model's JSON arguments, unparsed: it may not even be valid JSON.
        arguments: String,
    },
    /// The user's (or `--yes`'s) answer to running a shell command.
    Approval {
        call_id: String,
        command: String,
        approved: bool,
        /// True when `--yes` approved it without asking.
        auto: bool,
        /// Why it was not approved (the text the model gets).
        reason: Option<String>,
    },
    /// What a tool returned to the model.
    ToolResult {
        call_id: String,
        name: String,
        /// The full text the model got.
        output: String,
        /// True when `output` is an `ERROR: ...` (bad args, refused, failed).
        is_error: bool,
        duration_ms: u64,
    },
    /// What git says changed in the repo after the run.
    FilesChanged {
        /// False when the repo is not a git repository (or git is missing);
        /// `files` and `diff` are then empty because nothing is known.
        git: bool,
        files: Vec<FileChange>,
        /// `git diff` of the tracked files. New files are not in it; their
        /// content is in the `write_file` calls that created them.
        diff: String,
    },
    /// The run ended. Always the last event.
    SessionEnd {
        outcome: Outcome,
        /// The error message, unless `outcome` is `finished`.
        error: Option<String>,
        duration_ms: u64,
    },
}

/// A tool call as listed in a `model_response`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoggedCall {
    pub call_id: String,
    pub name: String,
    pub arguments: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileChange {
    pub path: String,
    pub status: FileStatus,
    /// Lines added and removed; `None` for binary files, and for new files.
    pub added: Option<u64>,
    pub removed: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileStatus {
    /// Tracked by git and changed (including deleted).
    Modified,
    /// Not tracked by git (and not ignored).
    New,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// The model gave a final answer.
    Finished,
    /// The model was still calling tools when `max_turns` ran out.
    MaxTurns,
    /// The run stopped on an error (API, network, empty reply).
    Error,
}

/// Writes a session's events, one line each, flushed as they happen so a
/// crash keeps everything up to that point.
///
/// Takes `&self` (single-threaded interior mutability) so the agent loop and
/// the approver it hands to the tools can share one log.
///
/// Writing is best effort: if a line cannot be written, the first failure is
/// reported on stderr and the run goes on. Opening the log is not: `create`
/// fails before anything runs.
pub struct EventLog {
    session_id: String,
    path: Option<PathBuf>,
    seq: Cell<u64>,
    sink: RefCell<Option<Box<dyn Write>>>,
    warned: Cell<bool>,
}

impl EventLog {
    /// Starts a new session log in `<root>/LOG_DIR`, creating the folder
    /// (with a `.gitignore` that ignores everything in it, so a log never
    /// shows up as a changed file) if needed.
    pub fn create(root: &Path) -> io::Result<Self> {
        let dir = root.join(LOG_DIR);
        fs::create_dir_all(&dir)?;
        let ignore = dir.join(".gitignore");
        if !ignore.exists() {
            fs::write(&ignore, "# agentcli session logs\n*\n")?;
        }
        let session_id = new_session_id();
        let path = dir.join(format!("{session_id}.jsonl"));
        // `create_new`: never append to, or clobber, another session's log.
        let file = OpenOptions::new().write(true).create_new(true).open(&path)?;
        Ok(Self::with_sink(session_id, Some(path), Some(Box::new(file))))
    }

    /// A log that writes to `w` instead of a file (for tests).
    pub fn to_writer(session_id: impl Into<String>, w: impl Write + 'static) -> Self {
        Self::with_sink(session_id.into(), None, Some(Box::new(w)))
    }

    /// A log that drops every event.
    pub fn disabled() -> Self {
        Self::with_sink(String::new(), None, None)
    }

    fn with_sink(session_id: String, path: Option<PathBuf>, sink: Option<Box<dyn Write>>) -> Self {
        Self { session_id, path, seq: Cell::new(0), sink: RefCell::new(sink), warned: Cell::new(false) }
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// The log file, if this log writes to one.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Appends `event` as the next line.
    pub fn emit(&self, event: Event) {
        let mut sink = self.sink.borrow_mut();
        let Some(w) = sink.as_mut() else { return };

        let seq = self.seq.get() + 1;
        self.seq.set(seq);
        let record = Record { seq, ts: now_rfc3339(), session_id: self.session_id.clone(), event };
        let mut line = serde_json::to_string(&record).expect("events always serialize");
        line.push('\n');

        // One `write_all` per line, so a line is never interleaved or split
        // by a later event.
        if let Err(e) = w.write_all(line.as_bytes()).and_then(|()| w.flush())
            && !self.warned.replace(true)
        {
            let at = self.path.as_ref().map(|p| format!(" to {}", p.display())).unwrap_or_default();
            eprintln!("warning: could not write the event log{at}: {e} (the run continues)");
        }
    }
}

/// Parses a log back into records, e.g. for replay. Blank lines are skipped;
/// the first bad line is an error naming its line number.
pub fn read_log(text: &str) -> Result<Vec<Record>, String> {
    text.lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .map(|(i, line)| serde_json::from_str(line).map_err(|e| format!("line {}: {e}", i + 1)))
        .collect()
}

/// Opens and parses a log file.
pub fn read_log_file(path: &Path) -> Result<Vec<Record>, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    read_log(&text).map_err(|e| format!("{}: {e}", path.display()))
}

/// A new id such as `20261204T214301Z-3fa9c2`: the UTC start time (so logs
/// sort by date in a listing) plus random hex, safe to use as a file name.
pub fn new_session_id() -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    let (date, time) = utc_parts(now.as_secs());
    let (y, mo, d) = date;
    let (h, mi, s) = time;
    // `RandomState` is seeded randomly per process; mix in the pid and the
    // clock so two sessions started in the same second still differ.
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u32(std::process::id());
    hasher.write_u128(now.as_nanos());
    let suffix = hasher.finish() & 0xff_ffff;
    format!("{y:04}{mo:02}{d:02}T{h:02}{mi:02}{s:02}Z-{suffix:06x}")
}

/// The current time as `2026-12-04T21:43:01.123Z`.
pub fn now_rfc3339() -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    rfc3339(now.as_secs(), now.subsec_millis())
}

/// `secs` since the Unix epoch, plus `millis`, as RFC 3339 UTC.
pub fn rfc3339(secs: u64, millis: u32) -> String {
    let ((y, mo, d), (h, mi, s)) = utc_parts(secs);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}.{millis:03}Z")
}

/// `((year, month, day), (hour, minute, second))` in UTC.
fn utc_parts(secs: u64) -> ((i64, u32, u32), (u64, u64, u64)) {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    (civil_from_days(days), (rem / 3600, rem % 3600 / 60, rem % 60))
}

/// Days since 1970-01-01 to a proleptic Gregorian `(year, month, day)`.
/// Howard Hinnant's `civil_from_days`.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097); // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11], March = 0
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// A log kept in memory, readable while the `EventLog` writing it is alive
/// (tests).
#[cfg(test)]
#[derive(Clone, Default)]
pub struct MemoryLog(std::rc::Rc<RefCell<Vec<u8>>>);

#[cfg(test)]
impl MemoryLog {
    /// A log with session id `session_id`, and the handle to read it.
    pub fn new(session_id: &str) -> (EventLog, Self) {
        let mem = Self::default();
        (EventLog::to_writer(session_id, mem.clone()), mem)
    }

    pub fn text(&self) -> String {
        String::from_utf8(self.0.borrow().clone()).unwrap()
    }

    pub fn records(&self) -> Vec<Record> {
        read_log(&self.text()).unwrap()
    }

    /// The `kind` of every event, in order.
    pub fn kinds(&self) -> Vec<String> {
        self.text()
            .lines()
            .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap()["kind"].as_str().unwrap().to_string())
            .collect()
    }
}

#[cfg(test)]
impl Write for MemoryLog {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
#[path = "tests/events_tests.rs"]
mod tests;
