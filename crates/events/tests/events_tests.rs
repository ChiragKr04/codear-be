use super::*;

/// Fresh, empty temp directory unique to `name`.
fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("codear-events-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn tool_call() -> Event {
    Event::ToolCall { call_id: "call_abc".into(), name: "read_file".into(), arguments: r#"{"path":"a.rs"}"#.into() }
}

#[test]
fn a_line_is_the_envelope_with_the_event_flattened_in() {
    let (log, mem) = MemoryLog::new("s1");
    log.emit(tool_call());
    let line = mem.text();
    assert!(line.ends_with("}\n") && line.lines().count() == 1, "{line}");

    let v: serde_json::Value = serde_json::from_str(&line).unwrap();
    let keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
    let mut expected = ["seq", "ts", "session_id", "kind", "call_id", "name", "arguments"];
    expected.sort();
    let mut keys = keys;
    keys.sort();
    assert_eq!(keys, expected);
    assert_eq!(v["kind"], "tool_call");
    assert_eq!(v["seq"], 1);
    assert_eq!(v["session_id"], "s1");
    assert_eq!(v["arguments"], r#"{"path":"a.rs"}"#);
    assert!(line.starts_with(r#"{"seq":1,"ts":""#), "envelope comes first: {line}");
}

#[test]
fn kinds_are_snake_case() {
    let (log, mem) = MemoryLog::new("s");
    log.emit(Event::SessionStart {
        agentcli_version: "0".into(),
        model: "m".into(),
        mode: "agent".into(),
        repo: "/r".into(),
        task: "t".into(),
        max_turns: 1,
        system_prompt: "p".into(),
        tools: vec![],
    });
    log.emit(Event::ModelResponse {
        turn: 1,
        content: None,
        refusal: None,
        tool_calls: vec![],
        finish_reason: None,
        usage: None,
    });
    log.emit(tool_call());
    log.emit(Event::Approval { call_id: "c".into(), command: "ls".into(), approved: true, auto: false, reason: None });
    log.emit(Event::ToolResult {
        call_id: "c".into(),
        name: "n".into(),
        output: "o".into(),
        is_error: false,
        duration_ms: 1,
    });
    log.emit(Event::FilesChanged { git: false, files: vec![], diff: String::new() });
    log.emit(Event::SessionEnd { outcome: Outcome::MaxTurns, error: Some("e".into()), duration_ms: 2 });
    assert_eq!(
        mem.kinds(),
        ["session_start", "model_response", "tool_call", "approval", "tool_result", "files_changed", "session_end"]
    );
    assert!(mem.text().contains(r#""outcome":"max_turns""#));
}

#[test]
fn records_round_trip_and_seq_counts_up() {
    let (log, mem) = MemoryLog::new("s");
    let events = vec![
        tool_call(),
        Event::FilesChanged {
            git: true,
            files: vec![
                FileChange { path: "a.rs".into(), status: FileStatus::Modified, added: Some(3), removed: Some(1) },
                FileChange { path: "b.rs".into(), status: FileStatus::New, added: None, removed: None },
            ],
            diff: "diff --git ...\n".into(),
        },
        Event::SessionEnd { outcome: Outcome::Finished, error: None, duration_ms: 42 },
    ];
    for e in &events {
        log.emit(e.clone());
    }
    let records = mem.records();
    assert_eq!(records.iter().map(|r| r.seq).collect::<Vec<_>>(), [1, 2, 3]);
    assert_eq!(records.into_iter().map(|r| r.event).collect::<Vec<_>>(), events);
}

#[test]
fn disabled_log_writes_nothing_and_does_not_count() {
    let log = EventLog::disabled();
    log.emit(tool_call());
    assert_eq!(log.seq.get(), 0);
}

#[test]
fn a_failing_writer_does_not_panic() {
    struct Broken;
    impl Write for Broken {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("disk full"))
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let log = EventLog::to_writer("s", Broken);
    log.emit(tool_call());
    log.emit(tool_call());
    assert!(log.warned.get());
}

#[test]
fn create_writes_a_new_file_under_the_log_dir() {
    let dir = temp_dir("create");
    let log = EventLog::create(&dir).unwrap();
    let path = log.path().unwrap().to_path_buf();
    assert_eq!(path.parent().unwrap(), dir.join(LOG_DIR));
    assert_eq!(path.file_name().unwrap().to_str().unwrap(), format!("{}.jsonl", log.session_id()));

    log.emit(tool_call());
    log.emit(tool_call());
    let records = read_log_file(&path).unwrap();
    assert_eq!(records.len(), 2, "each event is flushed as it is written");
    assert!(records.iter().all(|r| r.session_id == log.session_id()));

    // The folder ignores itself, so logs never count as changed files.
    assert_eq!(fs::read_to_string(dir.join(LOG_DIR).join(".gitignore")).unwrap().lines().last(), Some("*"));

    // A second session gets its own file.
    let other = EventLog::create(&dir).unwrap();
    assert_ne!(other.path(), log.path());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn create_keeps_an_existing_gitignore() {
    let dir = temp_dir("keep-ignore");
    fs::create_dir_all(dir.join(LOG_DIR)).unwrap();
    fs::write(dir.join(LOG_DIR).join(".gitignore"), "mine\n").unwrap();
    EventLog::create(&dir).unwrap();
    assert_eq!(fs::read_to_string(dir.join(LOG_DIR).join(".gitignore")).unwrap(), "mine\n");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn session_ids_are_unique_sortable_file_names() {
    let a = new_session_id();
    let b = new_session_id();
    assert_ne!(a, b);
    // `20261204T214301Z-3fa9c2`
    assert_eq!(a.len(), 23, "{a}");
    assert!(a.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'), "{a}");
    assert_eq!(&a[8..9], "T");
    assert_eq!(&a[15..17], "Z-");
}

#[test]
fn rfc3339_formats_utc_with_millis() {
    assert_eq!(rfc3339(0, 0), "1970-01-01T00:00:00.000Z");
    assert_eq!(rfc3339(1_733_348_581, 7), "2024-12-04T21:43:01.007Z");
    assert_eq!(rfc3339(951_782_400, 999), "2000-02-29T00:00:00.999Z", "leap day");
    assert_eq!(rfc3339(4_107_542_399, 0), "2100-02-28T23:59:59.000Z", "2100 is not a leap year");
    assert_eq!(rfc3339(4_107_542_400, 0), "2100-03-01T00:00:00.000Z");
}

#[test]
fn read_log_names_the_bad_line() {
    let (log, mem) = MemoryLog::new("s");
    log.emit(tool_call());
    let text = format!("{}\n{{oops\n", mem.text());
    assert!(read_log(&text).unwrap_err().starts_with("line 3:"));
    assert_eq!(read_log(&mem.text()).unwrap().len(), 1);
}
