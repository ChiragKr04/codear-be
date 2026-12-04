#![allow(dead_code)] // not every tool is wired into the agent loop yet.

//! Tools the model can call. Each tool lives in its own file with its args
//! struct, limits and logic; this file only registers them and dispatches.
//!
//! Adding a tool: create `<name>.rs` with its args struct and a `spec()`, add
//! `pub mod <name>;` + `pub use <name>::<name>;` below, then add it to
//! `TOOL_NAMES`, `specs`, `sample_args` and `dispatch`.

mod error;

pub mod approval;
pub mod edit_file;
pub mod list_dir;
pub mod read_file;
pub mod run_command;
pub mod sandbox;
pub mod search;
pub mod write_file;

pub use approval::{Approver, AutoApprover, TerminalApprover};
pub use edit_file::edit_file;
pub use error::{ToolError, ToolResult};
pub use list_dir::list_dir;
pub use read_file::read_file;
pub use run_command::run_command;
pub use sandbox::Sandbox;
pub use search::search;
pub use write_file::write_file;

use std::path::{Component, Path};

use serde::Deserialize;

use crate::mode::{Mode, PLAN_FILE};

/// Names of every tool `dispatch` accepts.
pub const TOOL_NAMES: &[&str] =
    &["list_dir", "read_file", "search", "write_file", "edit_file", "run_command"];

/// What the model is told about a tool: its name, what it does, and a JSON
/// Schema for its arguments (which must match the tool's args struct).
/// Provider-agnostic; the provider turns it into its own wire format.
///
/// Tools are sent in strict mode, so every schema must follow its rules:
/// every property is listed in `required`, `additionalProperties` is false,
/// and an optional field is nullable (`"type": ["integer", "null"]`). A null
/// arrives as `None` in the args struct, the same as "not given".
#[derive(Debug, Clone, PartialEq)]
pub struct ToolSpec {
    pub name: &'static str,
    pub description: String,
    pub parameters: serde_json::Value,
}

/// Specs for every tool, in `TOOL_NAMES` order.
pub fn specs() -> Vec<ToolSpec> {
    vec![
        list_dir::spec(),
        read_file::spec(),
        search::spec(),
        write_file::spec(),
        edit_file::spec(),
        run_command::spec(),
    ]
}

/// Specs for the tools `mode` offers, in `TOOL_NAMES` order. This is the list
/// sent to the model; `run` refuses anything outside it.
pub fn specs_for(mode: Mode) -> Vec<ToolSpec> {
    specs()
        .into_iter()
        .filter(|s| mode.allows(s.name))
        .map(|mut s| {
            if mode == Mode::Plan && s.name == "write_file" {
                s.description = format!(
                    "Write the plan. In plan mode the only path allowed is {PLAN_FILE}; any other \
                     path is refused. Replaces the whole file, so always send the complete plan."
                );
            }
            s
        })
        .collect()
}

/// Checks that `mode` may run tool `name` with `args`: the tool must be in the
/// mode's list, and in plan mode `write_file` may only target `PLAN_FILE`.
/// The model can name any tool regardless of what it was offered, so this is
/// the check that actually holds.
pub fn check_allowed(mode: Mode, tool_name: &str, args: &str) -> Result<(), ToolError> {
    if !mode.allows(tool_name) {
        return Err(if TOOL_NAMES.contains(&tool_name) {
            ToolError::NotAllowed(format!("{tool_name} is not available in {mode} mode"))
        } else {
            ToolError::UnknownTool(tool_name.to_string())
        });
    }
    if mode == Mode::Plan && tool_name == "write_file" {
        let args: write_file::WriteFileArgs = parse(args)?;
        if !is_plan_file(&args.path) {
            return Err(ToolError::NotAllowed(format!(
                "plan mode may only write {PLAN_FILE}, not {}",
                args.path
            )));
        }
    }
    Ok(())
}

/// True when `path` names `PLAN_FILE` at the repo root (`PLAN.md`, `./PLAN.md`).
fn is_plan_file(path: &str) -> bool {
    let mut parts = Path::new(path).components().filter(|c| !matches!(c, Component::CurDir));
    matches!(
        (parts.next(), parts.next()),
        (Some(Component::Normal(name)), None) if name == PLAN_FILE
    )
}

/// Example JSON arguments for each tool, used when none are given (e.g. from the CLI).
pub fn sample_args(name: &str) -> Option<&'static str> {
    Some(match name {
        "list_dir" => r#"{"path": ".", "depth": null}"#,
        "read_file" => r#"{"path": "src/main.rs", "start_line": 1, "end_line": 5}"#,
        "search" => r#"{"pattern": "fn main", "path": null, "glob": "*.rs"}"#,
        "write_file" => r#"{"path": "tmp/hello.txt", "content": "hello\nworld\n"}"#,
        "edit_file" => r#"{"path": "tmp/hello.txt", "old_str": "world", "new_str": "there"}"#,
        "run_command" => r#"{"command": "echo hi", "timeout_secs": null}"#,
        _ => return None,
    })
}

/// Runs the tool called `name` with its JSON-encoded `args` (as sent by the model).
/// Every path the model gives is resolved inside `sb`; shell commands run only
/// once `approver` agrees.
pub fn dispatch(sb: &Sandbox, approver: &dyn Approver, name: &str, args: &str) -> ToolResult {
    match name {
        "list_dir" => list_dir(sb, parse(args)?),
        "read_file" => read_file(sb, parse(args)?),
        "search" => search(sb, parse(args)?),
        "write_file" => write_file(sb, parse(args)?),
        "edit_file" => edit_file(sb, parse(args)?),
        "run_command" => run_command(sb, approver, parse(args)?),
        other => Err(ToolError::UnknownTool(other.to_string())),
    }
}

/// Entry point for the agent loop: runs one tool call from the model, if
/// `mode` allows it (see `check_allowed`), and always returns text for the
/// `tool` result message. Failures (unknown or disallowed tool, bad JSON, I/O
/// errors, a refused command) come back as `ERROR: <reason>` so the model can
/// see what went wrong and try again, instead of the loop aborting.
pub fn run(mode: Mode, sb: &Sandbox, approver: &dyn Approver, tool_name: &str, args: &str) -> String {
    match check_allowed(mode, tool_name, args).and_then(|()| dispatch(sb, approver, tool_name, args)) {
        Ok(output) => output,
        Err(e) => format!("ERROR: {e}"),
    }
}

fn parse<'a, T: Deserialize<'a>>(args: &'a str) -> Result<T, ToolError> {
    serde_json::from_str(args).map_err(|e| ToolError::InvalidArgs(e.to_string()))
}

#[cfg(test)]
#[path = "tests/spec_tests.rs"]
mod spec_tests;

#[cfg(test)]
#[path = "tests/approval_tests.rs"]
mod approval_tests;

#[cfg(test)]
#[path = "tests/sandbox_tests.rs"]
mod sandbox_tests;

#[cfg(test)]
#[path = "tests/list_dir_tests.rs"]
mod list_dir_tests;

#[cfg(test)]
#[path = "tests/read_file_tests.rs"]
mod read_file_tests;

#[cfg(test)]
#[path = "tests/search_tests.rs"]
mod search_tests;

#[cfg(test)]
#[path = "tests/write_file_tests.rs"]
mod write_file_tests;

#[cfg(test)]
#[path = "tests/edit_file_tests.rs"]
mod edit_file_tests;

#[cfg(test)]
#[path = "tests/run_command_tests.rs"]
mod run_command_tests;
