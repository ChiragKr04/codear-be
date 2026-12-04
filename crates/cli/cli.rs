use std::path::Path;
use std::time::Instant;

use crate::agent::{self, AgentError};
use crate::config::ProjectConfig;
use crate::events::{Event, EventLog, FileChange, FileStatus, Outcome};
use crate::mode::Mode;
use crate::provider::OpenAIProvider;
use crate::render;
use crate::tools::{self, Approver, AutoApprover, Sandbox, TerminalApprover};

/// Run the CLI with the given arguments (excluding the program name).
///
/// `Err` carries the message to print before exiting with status 1. It is
/// empty when the failure was already shown (a failed `agent` run renders
/// its own `agent: <error>` line, so a replay shows it too).
pub fn run(args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str) {
        Some("echo") => {
            let text = args[1..].join(" ");
            println!("{}", capitalize(&text));
            Ok(())
        }
        Some("agent") => {
            let a = parse_agent_args(&args[1..])?;
            run_agent(&a)
        }
        Some("replay") => match &args[1..] {
            [path] => render::replay(Path::new(path)),
            _ => Err(format!("replay: expected one <log file>\n\n{}", usage())),
        },
        Some("tool") => {
            let (repo, name, json) = parse_tool_args(&args[1..])?;
            let sb = open_sandbox(repo)?;
            let output = tools::dispatch(&sb, &TerminalApprover, name, &json).map_err(|e| format!("tool {name}: {e}"))?;
            println!("{output}");
            Ok(())
        }
        Some(other) => Err(format!("unknown command: {other}\n\n{}", usage())),
        None => Err(usage()),
    }
}

/// Parsed arguments of the `agent` command.
#[derive(Debug, PartialEq)]
struct AgentArgs<'a> {
    dir: &'a Path,
    mode: Mode,
    prompt: String,
    max_turns: usize,
    /// `--yes`: run every shell command without asking.
    yes: bool,
}

/// Parse `[--mode <mode>] [--max-turns <n>] [--yes] <dir> <prompt...>` for the
/// `agent` command. Flags may appear anywhere after `agent`; without them the
/// mode is `agent`, the turn limit is `agent::DEFAULT_MAX_TURNS` and every
/// shell command is asked about.
fn parse_agent_args(args: &[String]) -> Result<AgentArgs<'_>, String> {
    let mut max_turns = agent::DEFAULT_MAX_TURNS;
    let mut mode = Mode::default();
    let mut yes = false;
    let mut rest = Vec::new();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--yes" || arg == "-y" {
            yes = true;
        } else if arg == "--mode" {
            let Some(m) = iter.next() else {
                return Err(format!("agent: --mode needs a <mode>\n\n{}", usage()));
            };
            mode = parse_mode(m)?;
        } else if let Some(m) = arg.strip_prefix("--mode=") {
            mode = parse_mode(m)?;
        } else if arg == "--max-turns" {
            let Some(n) = iter.next() else {
                return Err(format!("agent: --max-turns needs a <n>\n\n{}", usage()));
            };
            max_turns = parse_max_turns(n)?;
        } else if let Some(n) = arg.strip_prefix("--max-turns=") {
            max_turns = parse_max_turns(n)?;
        } else {
            rest.push(arg.as_str());
        }
    }

    let [dir, rest @ ..] = rest.as_slice() else {
        return Err(format!("agent: missing <dir>\n\n{}", usage()));
    };
    let prompt = rest.join(" ");
    if prompt.trim().is_empty() {
        return Err(format!("agent: missing <prompt>\n\n{}", usage()));
    }
    let dir = Path::new(*dir);
    if !dir.is_dir() {
        return Err(format!("agent: not a directory: {}", dir.display()));
    }
    Ok(AgentArgs { dir, mode, prompt, max_turns, yes })
}

fn parse_mode(s: &str) -> Result<Mode, String> {
    s.parse().map_err(|e| format!("agent: --mode: {e}"))
}

/// A positive turn count for `--max-turns`.
fn parse_max_turns(s: &str) -> Result<usize, String> {
    match s.parse::<usize>() {
        Ok(n) if n > 0 => Ok(n),
        _ => Err(format!("agent: --max-turns must be a positive integer, got {s:?}")),
    }
}

/// Parse `[--repo <path>] <name> [json-args]` for the `tool` command.
/// `--repo` may appear anywhere after `tool`. Without JSON args, the tool's
/// sample args are used.
fn parse_tool_args(args: &[String]) -> Result<(Option<&Path>, &str, String), String> {
    let mut repo = None;
    let mut rest = Vec::new();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--repo" {
            let Some(path) = iter.next() else {
                return Err(format!("tool: --repo needs a <path>\n\n{}", usage()));
            };
            repo = Some(Path::new(path.as_str()));
        } else if let Some(path) = arg.strip_prefix("--repo=") {
            repo = Some(Path::new(path));
        } else {
            rest.push(arg.as_str());
        }
    }

    let [name, json @ ..] = rest.as_slice() else {
        return Err(format!("tool: missing <name>\n\n{}", usage()));
    };
    let Some(sample) = tools::sample_args(name) else {
        return Err(format!(
            "tool: unknown tool: {name} (expected one of: {})",
            tools::TOOL_NAMES.join(", ")
        ));
    };
    let json = json.join(" ");
    let json = if json.trim().is_empty() { sample.to_string() } else { json };
    Ok((repo, name, json))
}

/// The sandbox tools run in: `repo`, or the current directory when not given.
fn open_sandbox(repo: Option<&Path>) -> Result<Sandbox, String> {
    let repo = match repo {
        Some(repo) => repo.to_path_buf(),
        None => std::env::current_dir().map_err(|e| format!("tool: no current directory: {e}"))?,
    };
    Sandbox::new(&repo).map_err(|e| format!("tool: --repo {}: {e}", repo.display()))
}


/// Runs the agent loop on the task in `a`. Everything it shows (progress, the
/// final answer, what changed, the error if it failed) is an event in the
/// session's log under `events::LOG_DIR`, rendered as it is logged, so
/// `agentcli replay` shows the same. This is the one place that writes the
/// last two events, so they are there whether the run finished, ran out of
/// turns or failed.
fn run_agent(a: &AgentArgs) -> Result<(), String> {
    let provider = OpenAIProvider::from_env().map_err(|e| e.to_string())?;
    let sb = Sandbox::new(a.dir).map_err(|e| format!("agent: {}: {e}", a.dir.display()))?;
    let config = ProjectConfig::load(sb.root()).map_err(|e| format!("agent: {e}"))?;
    let log = EventLog::create(sb.root()).map_err(|e| {
        format!("agent: cannot create the event log in {}: {e}", sb.root().join(crate::events::LOG_DIR).display())
    })?;
    if let Some(path) = log.path() {
        eprintln!("log: {}", path.display());
    }
    let approver: &dyn Approver = if a.yes { &AutoApprover } else { &TerminalApprover };

    let started = Instant::now();
    let result = agent::run_agent(&provider, &sb, approver, a.mode, &config, &a.prompt, a.max_turns, &log);
    let duration_ms = started.elapsed().as_millis() as u64;

    // What changed is shown even when the run failed: edits made before a
    // max-turns stop or an API error are still on disk.
    let changes = changed_files(sb.root());
    render::emit(&log, files_changed_event(changes.as_ref()), 0);
    let (outcome, error) = match &result {
        Ok(_) => (Outcome::Finished, None),
        Err(e @ AgentError::MaxTurns(_)) => (Outcome::MaxTurns, Some(e.to_string())),
        Err(e) => (Outcome::Error, Some(e.to_string())),
    };
    render::emit(&log, Event::SessionEnd { outcome, error, duration_ms }, 0);

    // The answer and the error were rendered with their events.
    result.map(|_| ()).map_err(|_| String::new())
}

/// What git says changed under `root`: changed tracked files (with line
/// counts), then untracked files, plus the `git diff` text. `None` when git is
/// missing or `root` is not in a git repository.
///
/// Compares against the last commit, so changes that were already there
/// before the run are included.
pub(crate) fn changed_files(root: &Path) -> Option<(Vec<FileChange>, String)> {
    let git = |args: &[&str]| -> Option<String> {
        let out = std::process::Command::new("git").args(args).current_dir(root).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    };

    // `git diff` skips untracked files, so list new files separately.
    let numstat = git(&["diff", "--numstat", "--relative"])?;
    let untracked = git(&["ls-files", "--others", "--exclude-standard"])?;
    let diff = git(&["diff", "--relative"])?;

    let mut files: Vec<FileChange> = numstat
        .lines()
        .filter_map(|line| {
            // `<added>\t<removed>\t<path>`; `-` counts for binary files.
            let mut parts = line.splitn(3, '\t');
            let (added, removed, path) = (parts.next()?, parts.next()?, parts.next()?);
            Some(FileChange {
                path: path.to_string(),
                status: FileStatus::Modified,
                added: added.parse().ok(),
                removed: removed.parse().ok(),
            })
        })
        .collect();
    files.extend(untracked.lines().map(|path| FileChange {
        path: path.to_string(),
        status: FileStatus::New,
        added: None,
        removed: None,
    }));
    Some((files, diff))
}

fn files_changed_event(changes: Option<&(Vec<FileChange>, String)>) -> Event {
    match changes {
        Some((files, diff)) => Event::FilesChanged { git: true, files: files.clone(), diff: diff.clone() },
        None => Event::FilesChanged { git: false, files: Vec::new(), diff: String::new() },
    }
}

fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

fn usage() -> String {
    "usage: agentcli <command> [args]\n\ncommands:\n  echo <text>            print the text with its first letter capitalized\n  agent [--mode <mode>] [--max-turns <n>] [--yes] <dir> <prompt>\n                         work on the task inside <dir> with the tools below, looping\n                         until OpenAI gives a final answer, then print it\n                         (gives up after <n> turns; default 30)\n                         modes: agent   (default) all tools; makes code changes,\n                                        following PLAN.md if it exists\n                                plan    read-only tools + write_file for PLAN.md only;\n                                        explores, then writes a plan\n                                guarded read-only tools; a tutor that gives hints,\n                                        never full solutions\n                         (progress goes to stderr; run_command asks for approval,\n                          unless --yes / -y approves every command)\n                         (the whole session is logged to <dir>/.agentcli/logs/)\n                         (needs OPENAI_API_KEY; optional OPENAI_MODEL, OPENAI_BASE_URL)\n  replay <file>          show a session log the way the run showed it\n  tool [--repo <path>] <name> [json]\n                         run a tool directly with JSON args (sample args if omitted),\n                         inside <path> (default: current directory);\n                         run_command asks for approval on the terminal first\n                         tools: list_dir, read_file, search, write_file, edit_file, run_command".to_string()
}

#[cfg(test)]
#[path = "tests/cli_tests.rs"]
mod tests;
