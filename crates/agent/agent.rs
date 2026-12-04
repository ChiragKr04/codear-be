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

use std::fmt;

use crate::config::ProjectConfig;
use crate::mode::Mode;
use crate::provider::{ChatMessage, OpenAIProvider, ProviderError, Reply, ToolDefinition};
use crate::tools::{self, Approver, Sandbox};

/// How many model calls one task may take before the loop gives up.
pub const DEFAULT_MAX_TURNS: usize = 30;

/// Something that answers one chat turn: `OpenAIProvider` in the binary, a
/// scripted fake in tests.
pub trait Model {
    fn send(&self, messages: &[ChatMessage], tools: &[ToolDefinition]) -> Result<Reply, ProviderError>;
}

impl Model for OpenAIProvider {
    fn send(&self, messages: &[ChatMessage], tools: &[ToolDefinition]) -> Result<Reply, ProviderError> {
        OpenAIProvider::send(self, messages, tools)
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
/// refused with an `ERROR:` result. Progress (tool calls and the first line of
/// each result) goes to stderr, so stdout carries only the answer.
pub fn run_agent(
    model: &dyn Model,
    sb: &Sandbox,
    approver: &dyn Approver,
    mode: Mode,
    config: &ProjectConfig,
    task: &str,
    max_turns: usize,
) -> Result<String, AgentError> {
    let tools = tool_definitions(mode);
    let mut messages = vec![ChatMessage::system(mode.system_prompt(config)), ChatMessage::user(task)];

    for turn in 1..=max_turns {
        let reply = model.send(&messages, &tools)?;

        if reply.tool_calls.is_empty() {
            return reply.content.or(reply.refusal).ok_or(AgentError::EmptyReply);
        }

        messages.push(reply.to_message());
        if let Some(text) = reply.content.as_deref().filter(|t| !t.trim().is_empty()) {
            eprintln!("{text}");
        }

        for call in &reply.tool_calls {
            let (name, args) = (&call.function.name, &call.function.arguments);
            eprintln!("[{turn}] → {name}({args})");
            let output = tools::run(mode, sb, approver, name, args);
            eprintln!("     ← {}", output.lines().next().unwrap_or(""));
            messages.push(ChatMessage::tool_result(&call.id, output));
        }
    }

    Err(AgentError::MaxTurns(max_turns))
}

#[cfg(test)]
#[path = "tests/agent_tests.rs"]
mod tests;
