use super::*;
use crate::config::ProjectConfig;
use crate::tools::TOOL_NAMES;

#[test]
fn names_round_trip() {
    for mode in Mode::ALL {
        assert_eq!(mode.name().parse::<Mode>(), Ok(mode));
        assert_eq!(mode.to_string(), mode.name());
    }
    let err = "yolo".parse::<Mode>().unwrap_err();
    assert_eq!(err, "unknown mode: yolo (expected one of: plan, agent, guarded)");
}

#[test]
fn default_is_agent() {
    assert_eq!(Mode::default(), Mode::Agent);
}

#[test]
fn tool_lists_match_the_mode_table() {
    assert_eq!(Mode::Agent.tools(), TOOL_NAMES, "agent mode has every tool");
    assert_eq!(Mode::Plan.tools(), ["list_dir", "read_file", "search", "write_file"]);
    assert_eq!(Mode::Guarded.tools(), ["list_dir", "read_file", "search"]);
}

#[test]
fn every_mode_tool_is_a_real_tool() {
    for mode in Mode::ALL {
        for tool in mode.tools() {
            assert!(TOOL_NAMES.contains(tool), "{mode}: {tool}");
        }
    }
}

#[test]
fn instructions_are_distinct_and_mention_their_job() {
    assert!(Mode::Agent.instructions().contains("PLAN.md"), "agent follows PLAN.md");
    assert!(Mode::Plan.instructions().contains("PLAN.md"));
    assert!(Mode::Guarded.instructions().contains("Never give a full solution"));
    let all: std::collections::HashSet<_> = Mode::ALL.iter().map(|m| m.instructions()).collect();
    assert_eq!(all.len(), 3);
}

// ----- system_prompt: instructions + project facts -----

fn with_tests(cmd: &str) -> ProjectConfig {
    ProjectConfig { test_command: Some(cmd.into()) }
}

#[test]
fn every_mode_gets_the_test_command() {
    for mode in Mode::ALL {
        let prompt = mode.system_prompt(&with_tests("python -m pytest -q"));
        assert!(prompt.starts_with(mode.instructions().trim_end()), "{mode}");
        assert!(
            prompt.ends_with("\n\nProject facts:\n- Test command: `python -m pytest -q` (from .agentcli/config.toml)\n"),
            "{mode}: {prompt}"
        );
    }
}

#[test]
fn no_facts_means_no_section() {
    for mode in Mode::ALL {
        let prompt = mode.system_prompt(&ProjectConfig::default());
        assert_eq!(prompt, mode.instructions().trim_end(), "{mode}");
        assert!(!prompt.contains("Project facts:"), "{mode}");
    }
}

/// The facts section is only useful if each prompt tells the model to use it.
#[test]
fn every_prompt_points_at_project_facts() {
    for mode in Mode::ALL {
        assert!(mode.instructions().contains("\"Project facts\" below gives a test command"), "{mode}");
    }
}
