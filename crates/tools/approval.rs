//! Asking the user before a shell command runs.

use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};

/// What the model reads when the user says no. "Any other command that does
/// the same thing" is there because "don't repeat it" alone let the model
/// retry a declined `python -m pytest -q` as `pytest -q`. "For the rest of this
/// task, even after you change code" is there because the model otherwise
/// reran the same declined test command once it had edited the code.
pub const DECLINED: &str = "The user declined this command. Do not run it again for the rest of this \
     task, even after you change code, and do not run any other command that does the same thing. \
     Continue without it, and say in your final reply what you could not verify.";

/// Decides whether a shell command may run. `Err` carries the reason it may not,
/// which is passed back to the model as-is (after `ERROR: `).
pub trait Approver {
    fn approve(&self, command: &str) -> Result<(), String>;

    /// True when this approver says yes without asking anyone (`--yes`), so
    /// the event log can tell an auto-approval from a user's yes.
    fn auto(&self) -> bool {
        false
    }
}

/// Approves every command without asking: `agent --yes`.
pub struct AutoApprover;

impl Approver for AutoApprover {
    fn approve(&self, _command: &str) -> Result<(), String> {
        Ok(())
    }

    fn auto(&self) -> bool {
        true
    }
}

/// Any `Fn(&str) -> Result<(), String>` is an approver (handy in tests).
impl<F: Fn(&str) -> Result<(), String>> Approver for F {
    fn approve(&self, command: &str) -> Result<(), String> {
        self(command)
    }
}

/// Shows the command on the terminal and asks `[y/N]`. Only `y` / `yes` approve.
///
/// Talks to `/dev/tty`, not stdin/stdout, so piped input can't answer for the
/// user and the prompt isn't mixed into tool output. Without a terminal
/// (e.g. under CI) every command is refused.
pub struct TerminalApprover;

impl Approver for TerminalApprover {
    fn approve(&self, command: &str) -> Result<(), String> {
        let mut tty = OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/tty")
            .map_err(|e| format!("command not run: no terminal to ask the user for approval ({e})"))?;
        let ask = |tty: &mut std::fs::File| -> std::io::Result<String> {
            write!(tty, "\nThe agent wants to run:\n\n{}\n\nRun it? [y/N] ", display_command(command))?;
            tty.flush()?;
            let mut answer = String::new();
            BufReader::new(tty).read_line(&mut answer)?;
            Ok(answer)
        };
        let answer = ask(&mut tty).map_err(|e| format!("command not run: could not ask for approval ({e})"))?;
        match answer.trim().to_ascii_lowercase().as_str() {
            "y" | "yes" => Ok(()),
            _ => Err(DECLINED.into()),
        }
    }
}

/// `command` as shown in the prompt: each line indented, and control
/// characters escaped, so a `\r` or an ANSI escape code can't hide part of
/// the command from the user (e.g. `cat .env\recho hi` showing as `echo hi`).
pub fn display_command(command: &str) -> String {
    command
        .split('\n')
        .map(|line| {
            let safe: String = line
                .chars()
                .map(|c| if c.is_control() && c != '\t' { c.escape_default().to_string() } else { c.to_string() })
                .collect();
            format!("    {safe}")
        })
        .collect::<Vec<_>>()
        .join("\n")
}
