use super::*;

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}

#[test]
fn agent_args_join_prompt_words() {
    let args = s(&[".", "Hello", "there"]);
    let a = parse_agent_args(&args).unwrap();
    assert_eq!(a.dir, Path::new("."));
    assert_eq!(a.prompt, "Hello there");
    assert_eq!(a.max_turns, agent::DEFAULT_MAX_TURNS);
    assert_eq!(a.mode, Mode::Agent);
}

#[test]
fn agent_args_accept_max_turns_anywhere() {
    for args in [
        s(&["--max-turns", "2", ".", "Hello", "there"]),
        s(&["--max-turns=2", ".", "Hello", "there"]),
        s(&[".", "Hello", "--max-turns", "2", "there"]),
    ] {
        let a = parse_agent_args(&args).unwrap();
        assert_eq!(a.dir, Path::new("."));
        assert_eq!(a.prompt, "Hello there");
        assert_eq!(a.max_turns, 2);
    }
}

#[test]
fn agent_args_reject_bad_max_turns() {
    assert!(parse_agent_args(&s(&[".", "hi", "--max-turns"])).unwrap_err().contains("needs a <n>"));
    for bad in ["0", "-1", "two"] {
        let err = parse_agent_args(&s(&["--max-turns", bad, ".", "hi"])).unwrap_err();
        assert!(err.contains("positive integer"), "{bad}: {err}");
    }
}

#[test]
fn agent_args_accept_mode_anywhere() {
    for (args, mode) in [
        (s(&["--mode", "plan", ".", "Hello", "there"]), Mode::Plan),
        (s(&["--mode=guarded", ".", "Hello", "there"]), Mode::Guarded),
        (s(&[".", "Hello", "--mode", "agent", "there", "--max-turns=3"]), Mode::Agent),
    ] {
        let a = parse_agent_args(&args).unwrap();
        assert_eq!(a.mode, mode);
        assert_eq!(a.prompt, "Hello there");
    }
}

#[test]
fn agent_args_reject_bad_mode() {
    assert!(parse_agent_args(&s(&[".", "hi", "--mode"])).unwrap_err().contains("--mode needs a <mode>"));
    let err = parse_agent_args(&s(&["--mode", "yolo", ".", "hi"])).unwrap_err();
    assert!(err.contains("unknown mode: yolo"), "{err}");
    assert!(err.contains("plan, agent, guarded"), "{err}");
}

#[test]
fn agent_args_require_dir_and_prompt() {
    assert!(parse_agent_args(&s(&[])).unwrap_err().contains("missing <dir>"));
    assert!(parse_agent_args(&s(&["."])).unwrap_err().contains("missing <prompt>"));
    assert!(parse_agent_args(&s(&[".", "  "])).unwrap_err().contains("missing <prompt>"));
}

#[test]
fn agent_args_reject_missing_directory() {
    let err = parse_agent_args(&s(&["/definitely/not/here", "hi"])).unwrap_err();
    assert!(err.contains("not a directory"));
}

#[test]
fn tool_args_use_sample_when_json_omitted() {
    let args = s(&["list_dir"]);
    let (repo, name, json) = parse_tool_args(&args).unwrap();
    assert_eq!(repo, None);
    assert_eq!(name, "list_dir");
    assert_eq!(json, tools::sample_args("list_dir").unwrap());
}

#[test]
fn tool_args_join_json_words() {
    let args = s(&["read_file", r#"{"path":"#, r#""a.rs"}"#]);
    let (_, _, json) = parse_tool_args(&args).unwrap();
    assert_eq!(json, r#"{"path": "a.rs"}"#);
}

#[test]
fn tool_args_reject_missing_or_unknown_name() {
    assert!(parse_tool_args(&s(&[])).unwrap_err().contains("missing <name>"));
    assert!(parse_tool_args(&s(&["nope"])).unwrap_err().contains("unknown tool: nope"));
}

#[test]
fn every_tool_runs_with_its_sample_args() {
    // Sample args assume the crate root (e.g. `src/main.rs`), the cwd under `cargo test`.
    let sb = open_sandbox(None).unwrap();
    let yes = |_: &str| Ok(());
    for name in tools::TOOL_NAMES {
        let json = tools::sample_args(name).unwrap();
        let out = tools::dispatch(&sb, &yes, name, json);
        assert!(out.is_ok(), "{name}: {out:?}");
    }
}

#[test]
fn tool_args_take_repo_anywhere() {
    let args = s(&["--repo", "/tmp/x", "list_dir"]);
    let (repo, name, json) = parse_tool_args(&args).unwrap();
    assert_eq!((repo, name), (Some(Path::new("/tmp/x")), "list_dir"));
    assert_eq!(json, tools::sample_args("list_dir").unwrap());

    let args = s(&["read_file", r#"{"path":"a"}"#, "--repo=/tmp/y"]);
    let (repo, name, json) = parse_tool_args(&args).unwrap();
    assert_eq!((repo, name), (Some(Path::new("/tmp/y")), "read_file"));
    assert_eq!(json, r#"{"path":"a"}"#);
}

#[test]
fn tool_args_reject_repo_without_path() {
    assert!(parse_tool_args(&s(&["list_dir", "--repo"])).unwrap_err().contains("--repo needs"));
}

#[test]
fn open_sandbox_rejects_missing_directory() {
    let err = open_sandbox(Some(Path::new("/definitely/not/here"))).unwrap_err();
    assert!(err.contains("--repo /definitely/not/here"), "{err}");
}

#[test]
fn tools_resolve_paths_against_repo_not_cwd() {
    // `src/main.rs` exists in the cwd under `cargo test`, but not under `crates/`.
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("crates");
    let sb = open_sandbox(Some(&repo)).unwrap();
    let yes = |_: &str| Ok(());
    assert!(tools::dispatch(&sb, &yes, "read_file", r#"{"path": "src/main.rs"}"#).is_err());
    assert!(tools::dispatch(&sb, &yes, "read_file", r#"{"path": "cli/cli.rs"}"#).is_ok());
}
