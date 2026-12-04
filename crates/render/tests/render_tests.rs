use super::*;
use crate::agent::{Model, run_agent};
use crate::config::ProjectConfig;
use crate::events::{FileChange, LoggedCall, MemoryLog};
use crate::mode::Mode;
use crate::provider::{ChatMessage, FunctionCall, ProviderError, Reply, ToolCall, ToolDefinition, ToolKind};
use crate::tools::Sandbox;

use std::cell::RefCell;
use std::collections::VecDeque;

/// `(stdout, stderr)` for one event.
fn shown(e: &Event, turn: usize) -> (String, String) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    write_event(e, turn, &mut out, &mut err).unwrap();
    (String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

/// `(stdout, stderr)` for replaying `log`.
fn replayed(log: &str) -> Result<(String, String), String> {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    replay_from(log.as_bytes(), &mut out, &mut err)?;
    Ok((String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap()))
}

fn response(turn: usize, content: Option<&str>, calls: &[&str]) -> Event {
    Event::ModelResponse {
        turn,
        content: content.map(Into::into),
        refusal: None,
        tool_calls: calls
            .iter()
            .map(|id| LoggedCall { call_id: id.to_string(), name: "list_dir".into(), arguments: "{}".into() })
            .collect(),
        finish_reason: None,
        usage: None,
    }
}

fn approval(approved: bool, auto: bool) -> Event {
    Event::Approval { call_id: "c".into(), command: "ls".into(), approved, auto, reason: None }
}

#[test]
fn progress_goes_to_stderr_in_the_live_format() {
    let call = Event::ToolCall { call_id: "c".into(), name: "read_file".into(), arguments: r#"{"path":"a"}"#.into() };
    assert_eq!(shown(&call, 2), (String::new(), "[2] → read_file({\"path\":\"a\"})\n".into()));

    let result = Event::ToolResult {
        call_id: "c".into(),
        name: "read_file".into(),
        output: "first line\nsecond line".into(),
        is_error: false,
        duration_ms: 3,
    };
    assert_eq!(shown(&result, 2), (String::new(), "     ← first line\n".into()));

    assert_eq!(shown(&response(1, Some("Let me look."), &["c"]), 1).1, "Let me look.\n");
    assert_eq!(shown(&response(1, Some("  "), &["c"]), 1), (String::new(), String::new()), "blank text is skipped");
    assert_eq!(shown(&approval(true, true), 1).1, "     ✓ approved (--yes)\n");
    assert_eq!(shown(&approval(true, false), 1).1, "     ✓ approved\n");
    assert_eq!(shown(&approval(false, false), 1).1, "     ✗ not approved\n");
}

#[test]
fn final_answer_and_changes_go_to_stdout() {
    assert_eq!(shown(&response(5, Some("All done."), &[]), 5), ("All done.\n".into(), String::new()));

    let refusal = Event::ModelResponse {
        turn: 1,
        content: None,
        refusal: Some("I can't.".into()),
        tool_calls: vec![],
        finish_reason: None,
        usage: None,
    };
    assert_eq!(shown(&refusal, 1).0, "I can't.\n");

    let changes = Event::FilesChanged {
        git: true,
        files: vec![
            FileChange { path: "a.rs".into(), status: FileStatus::Modified, added: Some(2), removed: Some(1) },
            FileChange { path: "logo.png".into(), status: FileStatus::Modified, added: None, removed: None },
            FileChange { path: "b.rs".into(), status: FileStatus::New, added: None, removed: None },
        ],
        diff: String::new(),
    };
    assert_eq!(shown(&changes, 0).0, "\nFiles changed:\n a.rs (+2 -1)\n logo.png (binary)\n b.rs (new)\n");

    let none = Event::FilesChanged { git: true, files: vec![], diff: String::new() };
    assert_eq!(shown(&none, 0).0, "\nFiles changed:\n (none)\n");
    let no_git = Event::FilesChanged { git: false, files: vec![], diff: String::new() };
    assert_eq!(shown(&no_git, 0).0, "\nFiles changed: unknown (not a git repository)\n");
}

#[test]
fn session_end_shows_only_failures() {
    let end = |outcome, error: Option<&str>| Event::SessionEnd { outcome, error: error.map(Into::into), duration_ms: 0 };
    assert_eq!(shown(&end(Outcome::Finished, None), 0), (String::new(), String::new()));
    assert_eq!(shown(&end(Outcome::MaxTurns, Some("stopped after 3 turns")), 0).1, "agent: stopped after 3 turns\n");
    assert_eq!(shown(&end(Outcome::Error, Some("boom")), 0).1, "agent: boom\n");
}

// ----- replay -----

/// Replays canned replies in order.
struct ScriptedModel(RefCell<VecDeque<Reply>>);

impl Model for ScriptedModel {
    fn send(&self, _: &[ChatMessage], _: &[ToolDefinition]) -> Result<Reply, ProviderError> {
        Ok(self.0.borrow_mut().pop_front().expect("model called more times than scripted"))
    }
}

fn reply(content: Option<&str>, calls: &[(&str, &str, &str)]) -> Reply {
    Reply {
        content: content.map(Into::into),
        refusal: None,
        tool_calls: calls
            .iter()
            .map(|(id, name, args)| ToolCall {
                id: id.to_string(),
                kind: ToolKind::Function,
                function: FunctionCall { name: name.to_string(), arguments: args.to_string() },
            })
            .collect(),
        finish_reason: None,
        usage: None,
    }
}

#[test]
fn replay_of_a_real_run_numbers_calls_by_turn() {
    let model = ScriptedModel(RefCell::new(VecDeque::from([
        reply(Some("Looking around."), &[("a", "list_dir", r#"{"path": "crates", "depth": 1}"#)]),
        reply(
            None,
            &[
                ("b", "read_file", r#"{"path": "Cargo.toml", "end_line": 1}"#),
                ("c", "run_command", r#"{"command": "true"}"#),
            ],
        ),
        reply(Some("Done."), &[]),
    ])));
    let sb = Sandbox::new(&std::env::current_dir().unwrap()).unwrap();
    let (log, mem) = MemoryLog::new("s");
    let yes = |_: &str| Ok(());
    run_agent(&model, &sb, &yes, Mode::Agent, &ProjectConfig::default(), "task", 5, &log).unwrap();
    log.emit(Event::SessionEnd { outcome: Outcome::Finished, error: None, duration_ms: 1 });

    let (out, err) = replayed(&mem.text()).unwrap();
    assert_eq!(out, "Done.\n", "the header does not touch stdout");

    let (header, steps) = err.split_once("\n\n").expect("a blank line ends the header");
    assert!(header.starts_with("── session s ──\nstarted  20"), "{header}");
    assert!(header.contains(&format!("\nrepo     {}\n", sb.root().display())), "{header}");
    assert!(header.contains("\nmode     agent · unknown · up to 5 turns · agentcli "), "{header}");
    assert!(header.ends_with("\ntask     task"), "{header}");
    assert_eq!(
        steps,
        "Looking around.\n\
         [1] → list_dir({\"path\": \"crates\", \"depth\": 1})\n\
         \x20    ← crates/\n\
         [2] → read_file({\"path\": \"Cargo.toml\", \"end_line\": 1})\n\
         \x20    ←      1\t[package]\n\
         [2] → run_command({\"command\": \"true\"})\n\
         \x20    ✓ approved\n\
         \x20    ← exit code: 0\n"
    );
}

#[test]
fn replay_renders_each_record_exactly_as_the_live_run_did() {
    // Live: the loop passes its own turn counter. Replay: the turn comes from
    // the last model_response. Both must give the same text for every event.
    let (log, mem) = MemoryLog::new("s");
    let (mut live_out, mut live_err) = (Vec::new(), Vec::new());
    let mut emit = |e: Event, turn: usize| {
        write_event(&e, turn, &mut live_out, &mut live_err).unwrap();
        log.emit(e);
    };
    for turn in 1..=3 {
        emit(response(turn, Some("hm"), &["x"]), turn);
        emit(Event::ToolCall { call_id: "x".into(), name: "list_dir".into(), arguments: "{}".into() }, turn);
        emit(approval(true, true), turn);
        let output = "./".into();
        emit(Event::ToolResult { call_id: "x".into(), name: "list_dir".into(), output, is_error: false, duration_ms: 0 }, turn);
    }
    emit(Event::SessionEnd { outcome: Outcome::MaxTurns, error: Some("stopped after 3 turns".into()), duration_ms: 0 }, 0);

    let (out, err) = replayed(&mem.text()).unwrap();
    assert_eq!(out, String::from_utf8(live_out).unwrap());
    assert_eq!(err, String::from_utf8(live_err).unwrap());
}

#[test]
fn replay_notes_a_log_cut_short() {
    let (log, mem) = MemoryLog::new("s");
    log.emit(Event::ToolCall { call_id: "x".into(), name: "list_dir".into(), arguments: "{}".into() });
    let (_, err) = replayed(&mem.text()).unwrap();
    assert!(err.ends_with("(the log ends here, with no session_end: the run was interrupted)\n"), "{err}");
}

#[test]
fn replay_names_the_first_bad_line() {
    let (log, mem) = MemoryLog::new("s");
    log.emit(Event::SessionEnd { outcome: Outcome::Finished, error: None, duration_ms: 0 });
    let text = format!("{}\n{{not json\n", mem.text());
    assert!(replayed(&text).unwrap_err().starts_with("line 3:"));
}

#[test]
fn replay_of_a_missing_file_is_an_error() {
    let err = replay(Path::new("/definitely/not/here.jsonl")).unwrap_err();
    assert!(err.starts_with("replay: /definitely/not/here.jsonl:"), "{err}");
}

#[test]
fn header_says_which_run_this_is() {
    let record = Record {
        seq: 1,
        ts: "2026-12-04T16:31:42.123Z".into(),
        session_id: "20261204T163142Z-cd326e".into(),
        event: Event::SessionStart {
            agentcli_version: "0.1.0".into(),
            model: "gpt-4o-mini".into(),
            mode: "plan".into(),
            repo: "/work/calc".into(),
            task: "Fix add.\nThen run the tests.\n".into(),
            max_turns: 6,
            system_prompt: "long prompt, not shown".into(),
            tools: vec!["read_file".into()],
        },
    };
    let mut err = Vec::new();
    write_header(&record, &mut err).unwrap();
    assert_eq!(
        String::from_utf8(err).unwrap(),
        "── session 20261204T163142Z-cd326e ──\n\
         started  2026-12-04T16:31:42.123Z\n\
         repo     /work/calc\n\
         mode     plan · gpt-4o-mini · up to 6 turns · agentcli 0.1.0\n\
         task     Fix add.\n\
         \x20        Then run the tests.\n\
         \n"
    );

    let mut err = Vec::new();
    let other = Record { event: Event::SessionEnd { outcome: Outcome::Finished, error: None, duration_ms: 0 }, ..record };
    write_header(&other, &mut err).unwrap();
    assert!(err.is_empty(), "only session_start has a header");
}
