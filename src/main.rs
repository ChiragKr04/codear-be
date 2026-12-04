#[path = "../crates/agent/agent.rs"]
mod agent;
#[path = "../crates/cli/cli.rs"]
mod cli;
#[path = "../crates/config/config.rs"]
mod config;
#[path = "../crates/mode/mode.rs"]
mod mode;
#[path = "../crates/provider/OpenAIProvider.rs"]
mod provider;
#[path = "../crates/tools/tools.rs"]
mod tools;

/// The project's `.env` as it was at build time (empty if there was none);
/// see `build.rs`.
const BUNDLED_ENV: &str = include_str!(concat!(env!("OUT_DIR"), "/bundled.env"));

fn main() {
    // Config precedence, highest first; neither load overrides a variable
    // that is already set:
    // 1. variables set in the shell,
    // 2. a .env in the current dir or its parents (a missing file is fine),
    // 3. the .env bundled at build time.
    let _ = dotenvy::dotenv();
    let _ = dotenvy::from_read(BUNDLED_ENV.as_bytes());

    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(msg) = cli::run(&args) {
        eprintln!("{msg}");
        std::process::exit(1);
    }
}
