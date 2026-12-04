use super::*;

/// Fresh, empty temp directory unique to `name`.
fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("codear-config-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn missing_file_is_an_empty_config() {
    let dir = temp_dir("missing");
    assert_eq!(ProjectConfig::load(&dir), Ok(ProjectConfig::default()));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn reads_test_command_from_the_repo() {
    let dir = temp_dir("load");
    fs::create_dir_all(dir.join(".agentcli")).unwrap();
    fs::write(dir.join(CONFIG_PATH), "# comment\ntest_command = \"python -m pytest -q\"\n").unwrap();
    let config = ProjectConfig::load(&dir).unwrap();
    assert_eq!(config.test_command.as_deref(), Some("python -m pytest -q"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn blank_test_command_counts_as_none() {
    for text in ["", "test_command = \"\"", "test_command = \"   \""] {
        assert_eq!(ProjectConfig::parse(text), Ok(ProjectConfig::default()), "{text:?}");
    }
    let config = ProjectConfig::parse("test_command = \"  cargo test \"").unwrap();
    assert_eq!(config.test_command.as_deref(), Some("cargo test"));
}

#[test]
fn bad_files_are_errors_naming_the_file() {
    let dir = temp_dir("bad");
    fs::create_dir_all(dir.join(".agentcli")).unwrap();
    for (text, expect) in [
        ("test_cmd = \"cargo test\"", "unknown field `test_cmd`"),
        ("test_command = 42", "invalid type"),
        ("test_command = ", "line 1"),
    ] {
        fs::write(dir.join(CONFIG_PATH), text).unwrap();
        let err = ProjectConfig::load(&dir).unwrap_err();
        assert!(err.contains(CONFIG_PATH) && err.contains(expect), "{text:?}: {err}");
    }
    let _ = fs::remove_dir_all(&dir);
}
