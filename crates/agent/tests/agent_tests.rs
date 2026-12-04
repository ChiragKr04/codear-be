use super::*;
use crate::config::ProjectConfig;
use crate::provider::{FunctionCall, Role, ToolCall, ToolKind};

use std::cell::RefCell;
use std::collections::VecDeque;

/// Replays canned replies in order and records every conversation it was
/// sent, plus the names of the tools offered with it.
struct ScriptedModel {
    replies: RefCell<VecDeque<Result<Reply, ProviderError>>>,
    seen: RefCell<Vec<Vec<ChatMessage>>>,
    offered: RefCell<Vec<Vec<String>>>,
}

impl ScriptedModel {
    fn new(replies: Vec<Result<Reply, ProviderError>>) -> Self {
        Self {
            replies: RefCell::new(replies.into()),
            seen: RefCell::new(Vec::new()),
            offered: RefCell::new(Vec::new()),
        }
    }

    /// Names of the tools offered on call `i` (0-based).
    fn offered(&self, i: usize) -> Vec<String> {
        self.offered.borrow()[i].clone()
    }

    fn calls(&self) -> usize {
        self.seen.borrow().len()
    }

    /// The conversation sent on call `i` (0-based).
    fn sent(&self, i: usize) -> Vec<ChatMessage> {
        self.seen.borrow()[i].clone()
    }
}

impl Model for ScriptedModel {
    fn send(&self, messages: &[ChatMessage], tools: &[ToolDefinition]) -> Result<Reply, ProviderError> {
        self.seen.borrow_mut().push(messages.to_vec());
        self.offered.borrow_mut().push(tools.iter().map(|t| t.function.name.clone()).collect());
        self.replies.borrow_mut().pop_front().expect("model called more times than scripted")
    }
}

fn text(s: &str) -> Result<Reply, ProviderError> {
    Ok(Reply {
        content: Some(s.into()),
        refusal: None,
        tool_calls: vec![],
        finish_reason: Some("stop".into()),
        usage: None,
    })
}

fn calls(list: &[(&str, &str, &str)]) -> Result<Reply, ProviderError> {
    Ok(Reply {
        content: None,
        refusal: None,
        tool_calls: list
            .iter()
            .map(|(id, name, args)| ToolCall {
                id: id.to_string(),
                kind: ToolKind::Function,
                function: FunctionCall { name: name.to_string(), arguments: args.to_string() },
            })
            .collect(),
        finish_reason: Some("tool_calls".into()),
        usage: None,
    })
}

/// Sandbox on the cwd (the crate root under `cargo test`).
fn sb() -> Sandbox {
    Sandbox::new(&std::env::current_dir().unwrap()).unwrap()
}

fn yes(_: &str) -> Result<(), String> {
    Ok(())
}

fn no(_: &str) -> Result<(), String> {
    Err("declined by user".into())
}

fn agent(model: &ScriptedModel, approver: &dyn Approver) -> Result<String, AgentError> {
    run_agent(model, &sb(), approver, Mode::Agent, &ProjectConfig::default(), "do the task", DEFAULT_MAX_TURNS, &EventLog::disabled())
}

/// The `tool` messages at the end of a conversation, as (call id, content).
fn tool_results(msgs: &[ChatMessage]) -> Vec<(String, String)> {
    msgs.iter()
        .filter(|m| m.role == Role::Tool)
        .map(|m| (m.tool_call_id.clone().unwrap(), m.content.clone().unwrap()))
        .collect()
}

#[test]
fn plain_answer_ends_the_loop_at_once() {
    let model = ScriptedModel::new(vec![text("nothing to do")]);
    assert_eq!(agent(&model, &yes).unwrap(), "nothing to do");
    assert_eq!(model.calls(), 1);

    let first = model.sent(0);
    assert_eq!(first.len(), 2);
    assert_eq!(first[0].role, Role::System);
    assert_eq!(first[0].content.as_deref(), Some(Mode::Agent.system_prompt(&ProjectConfig::default()).as_str()));
    assert_eq!(model.offered(0), tools::TOOL_NAMES, "agent mode offers every tool");
    assert_eq!(first[1], ChatMessage::user("do the task"));
}

#[test]
fn tool_call_is_run_and_its_result_sent_back() {
    let model = ScriptedModel::new(vec![
        calls(&[("call_1", "read_file", r#"{"path": "Cargo.toml", "end_line": 1}"#)]),
        text("done"),
    ]);
    assert_eq!(agent(&model, &yes).unwrap(), "done");
    assert_eq!(model.calls(), 2);

    let second = model.sent(1);
    assert_eq!(second.len(), 4, "system, user, assistant tool call, tool result");
    let assistant = &second[2];
    assert_eq!(assistant.role, Role::Assistant);
    assert_eq!(assistant.tool_calls[0].id, "call_1");

    let results = tool_results(&second);
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].0, "call_1");
    assert!(results[0].1.contains("[package]"), "{}", results[0].1);
}

#[test]
fn every_call_in_a_turn_gets_one_result_in_order() {
    let model = ScriptedModel::new(vec![
        calls(&[
            ("a", "list_dir", r#"{"path": "crates", "depth": 1}"#),
            ("b", "search", r#"{"pattern": "fn run_agent", "glob": "agent.rs"}"#),
            ("c", "read_file", r#"{"path": "Cargo.toml", "end_line": 1}"#),
        ]),
        text("done"),
    ]);
    agent(&model, &yes).unwrap();

    let ids: Vec<String> = tool_results(&model.sent(1)).into_iter().map(|(id, _)| id).collect();
    assert_eq!(ids, ["a", "b", "c"]);
}

#[test]
fn tool_errors_and_declined_commands_are_fed_back_not_fatal() {
    let model = ScriptedModel::new(vec![
        calls(&[
            ("bad_tool", "delete_everything", "{}"),
            ("bad_json", "read_file", "{oops"),
            ("declined", "run_command", r#"{"command": "echo hi"}"#),
        ]),
        text("gave up politely"),
    ]);
    assert_eq!(agent(&model, &no).unwrap(), "gave up politely");

    let results = tool_results(&model.sent(1));
    assert_eq!(results.len(), 3);
    for (id, content) in &results {
        assert!(content.starts_with("ERROR:"), "{id}: {content}");
    }
}

#[test]
fn history_keeps_growing_across_turns() {
    let model = ScriptedModel::new(vec![
        calls(&[("t1", "list_dir", r#"{"path": ".", "depth": 1}"#)]),
        calls(&[("t2", "read_file", r#"{"path": "Cargo.toml", "end_line": 1}"#)]),
        text("done"),
    ]);
    agent(&model, &yes).unwrap();

    let last = model.sent(2);
    let ids: Vec<String> = tool_results(&last).into_iter().map(|(id, _)| id).collect();
    assert_eq!(ids, ["t1", "t2"]);
    assert_eq!(last.len(), 6);
}

#[test]
fn stops_after_max_turns() {
    let looping = || calls(&[("x", "list_dir", r#"{"path": ".", "depth": 1}"#)]);
    let model = ScriptedModel::new(vec![looping(), looping(), looping()]);
    let err = run_agent(&model, &sb(), &yes, Mode::Agent, &ProjectConfig::default(), "task", 3, &EventLog::disabled()).unwrap_err();
    assert!(matches!(err, AgentError::MaxTurns(3)), "{err:?}");
    assert_eq!(model.calls(), 3);
}

#[test]
fn provider_error_stops_the_loop() {
    let model = ScriptedModel::new(vec![Err(ProviderError::Api { status: 500, message: "boom".into() })]);
    let err = agent(&model, &yes).unwrap_err();
    assert!(matches!(err, AgentError::Provider(ProviderError::Api { status: 500, .. })), "{err:?}");
}

#[test]
fn refusal_is_returned_as_the_answer() {
    let refusal = Ok(Reply {
        content: None,
        refusal: Some("I can't help with that.".into()),
        tool_calls: vec![],
        finish_reason: Some("stop".into()),
        usage: None,
    });
    let model = ScriptedModel::new(vec![refusal]);
    assert_eq!(agent(&model, &yes).unwrap(), "I can't help with that.");
}

#[test]
fn empty_reply_is_an_error() {
    let empty = Ok(Reply { content: None, refusal: None, tool_calls: vec![], finish_reason: None, usage: None });
    let model = ScriptedModel::new(vec![empty]);
    assert!(matches!(agent(&model, &yes), Err(AgentError::EmptyReply)));
}

// ----- modes -----

/// Fresh, empty temp directory unique to `name`.
fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("codear-agent-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn each_mode_sends_its_own_instructions_and_tools() {
    for mode in Mode::ALL {
        let model = ScriptedModel::new(vec![text("ok")]);
        run_agent(&model, &sb(), &yes, mode, &ProjectConfig::default(), "task", 1, &EventLog::disabled()).unwrap();
        assert_eq!(model.sent(0)[0].content.as_deref(), Some(mode.system_prompt(&ProjectConfig::default()).as_str()), "{mode}");
        assert_eq!(model.offered(0), mode.tools(), "{mode}");
    }
}

#[test]
fn guarded_mode_refuses_tools_it_did_not_offer() {
    let dir = temp_dir("guarded");
    let sb = Sandbox::new(&dir).unwrap();
    let model = ScriptedModel::new(vec![
        calls(&[
            ("w", "write_file", r#"{"path": "x.txt", "content": "hi"}"#),
            ("e", "edit_file", r#"{"path": "x.txt", "old_str": "a", "new_str": "b"}"#),
            ("r", "run_command", r#"{"command": "touch y.txt"}"#),
            ("l", "list_dir", r#"{"path": "."}"#),
        ]),
        text("hint"),
    ]);
    // `yes` would approve run_command, so only the mode check can stop it.
    run_agent(&model, &sb, &yes, Mode::Guarded, &ProjectConfig::default(), "help me", DEFAULT_MAX_TURNS, &EventLog::disabled()).unwrap();

    let results = tool_results(&model.sent(1));
    for (id, content) in &results[..3] {
        assert!(content.starts_with("ERROR: not allowed:"), "{id}: {content}");
        assert!(content.contains("guarded mode"), "{id}: {content}");
    }
    assert!(!results[3].1.starts_with("ERROR:"), "list_dir is allowed: {}", results[3].1);
    assert!(!dir.join("x.txt").exists() && !dir.join("y.txt").exists(), "nothing was written");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn plan_mode_writes_only_plan_md() {
    let dir = temp_dir("plan");
    let sb = Sandbox::new(&dir).unwrap();
    let model = ScriptedModel::new(vec![
        calls(&[
            ("code", "write_file", r#"{"path": "src/main.rs", "content": "fn main() {}"}"#),
            ("nested", "write_file", r#"{"path": "docs/PLAN.md", "content": "x"}"#),
            ("edit", "edit_file", r#"{"path": "PLAN.md", "old_str": "a", "new_str": "b"}"#),
            ("plan", "write_file", r##"{"path": "./PLAN.md", "content": "# Plan\n"}"##),
        ]),
        text("planned"),
    ]);
    run_agent(&model, &sb, &yes, Mode::Plan, &ProjectConfig::default(), "plan it", DEFAULT_MAX_TURNS, &EventLog::disabled()).unwrap();

    let results = tool_results(&model.sent(1));
    for (id, content) in &results[..3] {
        assert!(content.starts_with("ERROR: not allowed:"), "{id}: {content}");
    }
    assert!(results[3].1.starts_with("created ./PLAN.md"), "{}", results[3].1);
    assert_eq!(std::fs::read_to_string(dir.join("PLAN.md")).unwrap(), "# Plan\n");
    assert!(!dir.join("src").exists() && !dir.join("docs").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_command_from_config_reaches_every_mode() {
    let config = ProjectConfig { test_command: Some("python -m pytest -q".into()) };
    for mode in Mode::ALL {
        let model = ScriptedModel::new(vec![text("ok")]);
        run_agent(&model, &sb(), &yes, mode, &config, "task", 1, &EventLog::disabled()).unwrap();
        let system = model.sent(0)[0].content.clone().unwrap();
        assert!(system.contains("Test command: `python -m pytest -q`"), "{mode}: {system}");
    }
}

// ----- event log -----

use crate::events::{Event, MemoryLog};

fn logged(model: &ScriptedModel, approver: &dyn Approver) -> (Result<String, AgentError>, MemoryLog) {
    let (log, mem) = MemoryLog::new("test-session");
    let result = run_agent(model, &sb(), approver, Mode::Agent, &ProjectConfig::default(), "do the task", 5, &log);
    (result, mem)
}

#[test]
fn log_records_each_step_in_order() {
    let model = ScriptedModel::new(vec![
        calls(&[
            ("call_1", "read_file", r#"{"path": "Cargo.toml", "end_line": 1}"#),
            ("call_2", "read_file", r#"{"path": "nope.txt"}"#),
        ]),
        text("done"),
    ]);
    let (result, mem) = logged(&model, &yes);
    assert_eq!(result.unwrap(), "done");
    assert_eq!(
        mem.kinds(),
        ["session_start", "model_response", "tool_call", "tool_result", "tool_call", "tool_result", "model_response"],
        "files_changed and session_end are the caller's"
    );

    let records = mem.records();
    assert_eq!(records.iter().map(|r| r.seq).collect::<Vec<_>>(), (1..=7).collect::<Vec<_>>());
    assert!(records.iter().all(|r| r.session_id == "test-session"));

    let Event::SessionStart { mode, task, max_turns, system_prompt, tools, .. } = &records[0].event else {
        panic!("{:?}", records[0])
    };
    assert_eq!((mode.as_str(), task.as_str(), *max_turns), ("agent", "do the task", 5));
    assert_eq!(system_prompt, &Mode::Agent.system_prompt(&ProjectConfig::default()));
    assert_eq!(tools, tools::TOOL_NAMES);

    let Event::ModelResponse { turn: 1, tool_calls, .. } = &records[1].event else { panic!("{:?}", records[1]) };
    let ids: Vec<&str> = tool_calls.iter().map(|c| c.call_id.as_str()).collect();
    assert_eq!(ids, ["call_1", "call_2"]);

    let Event::ToolCall { call_id, name, arguments } = &records[2].event else { panic!("{:?}", records[2]) };
    assert_eq!((call_id.as_str(), name.as_str()), ("call_1", "read_file"));
    assert_eq!(arguments, r#"{"path": "Cargo.toml", "end_line": 1}"#, "arguments are logged as the model sent them");

    let Event::ToolResult { call_id, output, is_error, .. } = &records[3].event else { panic!("{:?}", records[3]) };
    assert_eq!(call_id, "call_1");
    assert!(!is_error && output.contains("[package]"), "{output}");
    let sent = tool_results(&model.sent(1));
    assert_eq!(output, &sent[0].1, "the log holds exactly what the model got");

    let Event::ToolResult { call_id, is_error, .. } = &records[5].event else { panic!("{:?}", records[5]) };
    assert_eq!(call_id, "call_2");
    assert!(is_error);

    let Event::ModelResponse { turn: 2, content, tool_calls, .. } = &records[6].event else { panic!("{:?}", records[6]) };
    assert_eq!(content.as_deref(), Some("done"));
    assert!(tool_calls.is_empty());
}

#[test]
fn log_records_approvals_with_their_call_id() {
    let run = |approver: &dyn Approver| {
        let model = ScriptedModel::new(vec![calls(&[("cmd_1", "run_command", r#"{"command": "true"}"#)]), text("ok")]);
        let (_, mem) = logged(&model, approver);
        assert_eq!(mem.kinds()[2..5], ["tool_call", "approval", "tool_result"]);
        mem.records().remove(3).event
    };

    let Event::Approval { call_id, command, approved, auto, reason } = run(&yes) else { panic!() };
    assert_eq!((call_id.as_str(), command.as_str()), ("cmd_1", "true"));
    assert!(approved && !auto && reason.is_none());

    let Event::Approval { approved, auto, reason, .. } = run(&tools::AutoApprover) else { panic!() };
    assert!(approved && auto, "--yes is logged as auto");
    assert!(reason.is_none());

    let Event::Approval { approved, auto, reason, .. } = run(&no) else { panic!() };
    assert!(!approved && !auto);
    assert_eq!(reason.as_deref(), Some("declined by user"));
}

#[test]
fn no_approval_is_logged_for_tools_that_do_not_ask() {
    let model = ScriptedModel::new(vec![
        calls(&[
            ("a", "list_dir", r#"{"path": ".", "depth": 1}"#),
            ("b", "run_command", r#"{"command": "  "}"#),
        ]),
        text("ok"),
    ]);
    let (_, mem) = logged(&model, &yes);
    assert!(!mem.kinds().contains(&"approval".to_string()), "an empty command is refused before asking");
}

#[test]
fn log_stops_at_session_start_when_the_first_call_fails() {
    let model = ScriptedModel::new(vec![Err(ProviderError::Api { status: 500, message: "boom".into() })]);
    let (result, mem) = logged(&model, &yes);
    assert!(result.is_err());
    assert_eq!(mem.kinds(), ["session_start"]);
}
