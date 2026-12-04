//! A mode is a tool list plus a set of instructions. The agent loop is the
//! same in every mode; the mode decides which tools the model is offered
//! (and allowed to run) and which system prompt it gets.
//!
//! | mode      | tools                                         | produces              |
//! |-----------|-----------------------------------------------|-----------------------|
//! | `plan`    | list_dir, read_file, search, write_file*      | PLAN.md, no code      |
//! | `agent`   | all six                                       | code changes          |
//! | `guarded` | list_dir, read_file, search                   | text only (tutoring)  |
//!
//! *In plan mode `write_file` may only write [`PLAN_FILE`]; the registry
//! enforces that (see `tools::run`).

use std::fmt;
use std::str::FromStr;

use crate::config::{CONFIG_PATH, ProjectConfig};

/// The one file plan mode may write, and the file agent mode follows.
pub const PLAN_FILE: &str = "PLAN.md";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    /// Explore, then write a plan to `PLAN.md`. No code changes.
    Plan,
    /// Make code changes, following `PLAN.md` if it exists.
    #[default]
    Agent,
    /// Tutor: read the code, give hints, never full solutions.
    Guarded,
}

impl Mode {
    pub const ALL: [Mode; 3] = [Mode::Plan, Mode::Agent, Mode::Guarded];

    pub fn name(self) -> &'static str {
        match self {
            Mode::Plan => "plan",
            Mode::Agent => "agent",
            Mode::Guarded => "guarded",
        }
    }

    /// Names of the tools this mode offers the model and lets it run.
    pub fn tools(self) -> &'static [&'static str] {
        match self {
            Mode::Plan => &["list_dir", "read_file", "search", "write_file"],
            Mode::Agent => &["list_dir", "read_file", "search", "write_file", "edit_file", "run_command"],
            Mode::Guarded => &["list_dir", "read_file", "search"],
        }
    }

    /// Whether `tool` is in this mode's list.
    pub fn allows(self, tool: &str) -> bool {
        self.tools().contains(&tool)
    }

    /// This mode's fixed instructions (its `prompts/*.md` file). The model
    /// gets `system_prompt`, which adds the project facts.
    pub fn instructions(self) -> &'static str {
        match self {
            Mode::Plan => PLAN_INSTRUCTIONS,
            Mode::Agent => AGENT_INSTRUCTIONS,
            Mode::Guarded => GUARDED_INSTRUCTIONS,
        }
    }

    /// The system prompt the model gets in this mode: the mode's
    /// instructions, then a "Project facts" section built from `config`.
    /// Every mode goes through here, so a fact added once reaches all of them.
    /// With no facts the section is left out.
    pub fn system_prompt(self, config: &ProjectConfig) -> String {
        let mut prompt = self.instructions().trim_end().to_string();
        let facts = project_facts(config);
        if !facts.is_empty() {
            prompt.push_str("\n\nProject facts:\n");
            for fact in facts {
                prompt.push_str(&format!("- {fact}\n"));
            }
        }
        prompt
    }
}

/// One line per fact the project config states.
fn project_facts(config: &ProjectConfig) -> Vec<String> {
    let mut facts = Vec::new();
    if let Some(cmd) = &config.test_command {
        facts.push(format!("Test command: `{cmd}` (from {CONFIG_PATH})"));
    }
    facts
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for Mode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Mode::ALL.into_iter().find(|m| m.name() == s).ok_or_else(|| {
            let names: Vec<&str> = Mode::ALL.iter().map(|m| m.name()).collect();
            format!("unknown mode: {s} (expected one of: {})", names.join(", "))
        })
    }
}

pub const PLAN_INSTRUCTIONS: &str = include_str!("../../prompts/plan.md");
pub const GUARDED_INSTRUCTIONS: &str = include_str!("../../prompts/guarded.md");

pub const AGENT_INSTRUCTIONS: &str = include_str!("../../prompts/agent.md");

#[cfg(test)]
#[path = "tests/mode_tests.rs"]
mod tests;
