//! The agent loop: send the conversation plus the tool list, run every tool
//! call the model makes, feed the results back, and repeat until the model
//! answers without calling a tool.
//!
//! Three rules keep the conversation valid:
//! - The assistant turn that made the calls is appended before their results
//!   (`Reply::to_message`), with its text and tool calls unchanged.
//! - Every tool call gets exactly one `tool` message with the same id, even
//!   when the tool failed or the command was declined.
//! - A tool error never stops the loop: `tools::run` turns it into `ERROR: ...`
//!   text the model reads and reacts to.
//!
//! Every step is also written to the event log (`events`): `session_start`,
//! then per turn `model_response` and, per tool call, `tool_call`,
//! `approval` (shell commands only) and `tool_result`. The caller writes
//! `files_changed` and `session_end`, so they are there however the run ends.
//! Each event is shown on the terminal by `render::emit` as it is logged, the
//! same way `agentcli replay` shows it later.

use std::fmt;
use std::time::Instant;

use crate::config::ProjectConfig;
use crate::events::{Event, EventLog, LoggedCall};
use crate::mode::Mode;
use crate::render;
use crate::provider::{ChatMessage, OpenAIProvider, ProviderError, Reply, ToolDefinition};
use crate::tools::{self, Approver, Sandbox};

/// How many model calls one task may take before the loop gives up.
pub const DEFAULT_MAX_TURNS: usize = 30;

/// Something that answers one chat turn: `OpenAIProvider` in the binary, a
/// scripted fake in tests.
pub trait Model {
    fn send(&self, messages: &[ChatMessage], tools: &[ToolDefinition]) -> Result<Reply, ProviderError>;

    /// The model's name, for the event log.
    fn name(&self) -> &str {
        "unknown"
    }
}

impl Model for OpenAIProvider {
    fn send(&self, messages: &[ChatMessage], tools: &[ToolDefinition]) -> Result<Reply, ProviderError> {
        OpenAIProvider::send(self, messages, tools)
    }

    fn name(&self) -> &str {
        self.model()
    }
}

#[derive(Debug)]
pub enum AgentError {
    /// The request itself failed (network, API error, bad response).
    Provider(ProviderError),
    /// The model was still calling tools after this many turns.
    MaxTurns(usize),
    /// The model answered with no text, no refusal and no tool calls.
    EmptyReply,
}

impl fmt::Display for AgentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Provider(e) => write!(f, "{e}"),
            Self::MaxTurns(n) => write!(f, "stopped after {n} turns without finishing"),
            Self::EmptyReply => write!(f, "the model returned an empty reply"),
        }
    }
}

impl std::error::Error for AgentError {}

impl From<ProviderError> for AgentError {
    fn from(e: ProviderError) -> Self {
        Self::Provider(e)
    }
}

/// The tools `mode` offers (`tools::specs_for`), in the provider's wire format.
pub fn tool_definitions(mode: Mode) -> Vec<ToolDefinition> {
    tools::specs_for(mode)
        .into_iter()
        .map(|s| ToolDefinition::function(s.name, s.description, s.parameters))
        .collect()
}

/// Works on `task` inside `sb` until the model gives a final answer, which is
/// returned. `mode` picks the system prompt (`Mode::system_prompt`, with the
/// facts from `config`) and the tools offered; a call to any other tool is
/// refused with an `ERROR:` result. Every step is written to `log` and
/// rendered (`render::emit`): progress to stderr, the final answer to stdout.
/// `files_changed` and `session_end` are the caller's (see the module docs).
#[allow(clippy::too_many_arguments)]
pub fn run_agent(
    model: &dyn Model,
    sb: &Sandbox,
    approver: &dyn Approver,
    mode: Mode,
    config: &ProjectConfig,
    task: &str,
    max_turns: usize,
    log: &EventLog,
) -> Result<String, AgentError> {
    let tools = tool_definitions(mode);
    let system_prompt = mode.system_prompt(config);
    render::emit(log, Event::SessionStart {
        agentcli_version: env!("CARGO_PKG_VERSION").to_string(),
        model: model.name().to_string(),
        mode: mode.name().to_string(),
        repo: sb.root().display().to_string(),
        task: task.to_string(),
        max_turns,
        system_prompt: system_prompt.clone(),
        tools: tools.iter().map(|t| t.function.name.clone()).collect(),
    }, 0);
    let mut messages = vec![ChatMessage::system(system_prompt), ChatMessage::user(task)];

    for turn in 1..=max_turns {
        let reply = model.send(&messages, &tools)?;
        render::emit(log, Event::ModelResponse {
            turn,
            content: reply.content.clone(),
            refusal: reply.refusal.clone(),
            tool_calls: reply
                .tool_calls
                .iter()
                .map(|c| LoggedCall {
                    call_id: c.id.clone(),
                    name: c.function.name.clone(),
                    arguments: c.function.arguments.clone(),
                })
                .collect(),
            finish_reason: reply.finish_reason.clone(),
            usage: reply.usage,
        }, turn);

        if reply.tool_calls.is_empty() {
            return reply.content.or(reply.refusal).ok_or(AgentError::EmptyReply);
        }

        messages.push(reply.to_message());

        for call in &reply.tool_calls {
            let (name, args) = (&call.function.name, &call.function.arguments);
            let event = Event::ToolCall { call_id: call.id.clone(), name: name.clone(), arguments: args.clone() };
            render::emit(log, event, turn);

            let approver = LoggedApprover { inner: approver, log, call_id: &call.id, turn };
            let started = Instant::now();
            let output = tools::run(mode, sb, &approver, name, args);
            let duration_ms = started.elapsed().as_millis() as u64;

            render::emit(log, Event::ToolResult {
                call_id: call.id.clone(),
                name: name.clone(),
                output: output.clone(),
                is_error: output.starts_with("ERROR:"),
                duration_ms,
            }, turn);
            messages.push(ChatMessage::tool_result(&call.id, output));
        }
    }

    Err(AgentError::MaxTurns(max_turns))
}

/// Passes the question to `inner`, then logs and renders its answer as an
/// `approval` event for tool call `call_id`. Built per call, because
/// `Approver` only sees the command.
struct LoggedApprover<'a> {
    inner: &'a dyn Approver,
    log: &'a EventLog,
    call_id: &'a str,
    turn: usize,
}

impl Approver for LoggedApprover<'_> {
    fn approve(&self, command: &str) -> Result<(), String> {
        let answer = self.inner.approve(command);
        let event = Event::Approval {
            call_id: self.call_id.to_string(),
            command: command.to_string(),
            approved: answer.is_ok(),
            auto: self.inner.auto(),
            reason: answer.as_ref().err().cloned(),
        };
        render::emit(self.log, event, self.turn);
        answer
    }

    fn auto(&self) -> bool {
        self.inner.auto()
    }
}

#[cfg(test)]
#[path = "tests/agent_tests.rs"]
mod tests;
