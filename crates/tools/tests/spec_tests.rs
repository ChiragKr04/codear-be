use super::*;
use crate::mode::Mode;
use serde_json::Value;

#[test]
fn specs_cover_every_tool_in_order() {
    let names: Vec<&str> = specs().iter().map(|s| s.name).collect();
    assert_eq!(names, TOOL_NAMES);
}

/// Strict mode rejects the whole request if any schema breaks its rules, so
/// check them here: a closed object, every property required, and optional
/// fields written as `[<type>, "null"]`.
#[test]
fn every_spec_is_a_strict_mode_schema() {
    for spec in specs() {
        let p = &spec.parameters;
        assert_eq!(p["type"], "object", "{}", spec.name);
        assert_eq!(p["additionalProperties"], false, "{}", spec.name);
        assert!(!spec.description.trim().is_empty(), "{}", spec.name);

        let props = p["properties"].as_object().unwrap_or_else(|| panic!("{}: no properties", spec.name));
        let mut required: Vec<&str> = p["required"].as_array().unwrap().iter().map(|r| r.as_str().unwrap()).collect();
        let mut keys: Vec<&str> = props.keys().map(String::as_str).collect();
        required.sort();
        keys.sort();
        assert_eq!(required, keys, "{}: strict mode needs every property in required", spec.name);

        for (key, prop) in props {
            assert!(prop["description"].is_string(), "{}.{key}: no description", spec.name);
            match &prop["type"] {
                Value::String(_) => {}
                Value::Array(types) => {
                    assert_eq!(types.len(), 2, "{}.{key}: {types:?}", spec.name);
                    assert!(types[0].is_string() && types[1] == "null", "{}.{key}: {types:?}", spec.name);
                    let desc = prop["description"].as_str().unwrap();
                    assert!(desc.contains("null"), "{}.{key}: say what null means", spec.name);
                }
                other => panic!("{}.{key}: bad type {other}", spec.name),
            }
        }
    }
}

/// Nullable schema fields must be `Option`s in the args struct: a null for
/// every one of them is accepted and means "not given".
#[test]
fn null_for_every_nullable_field_means_not_given() {
    let calls = [
        ("list_dir", r#"{"path": ".", "depth": null}"#, r#"{"path": "."}"#),
        ("read_file", r#"{"path": "Cargo.toml", "start_line": null, "end_line": null}"#, r#"{"path": "Cargo.toml"}"#),
        ("search", r#"{"pattern": "fn specs_for", "path": null, "glob": null}"#, r#"{"pattern": "fn specs_for"}"#),
        ("run_command", r#"{"command": "echo hi", "timeout_secs": null}"#, r#"{"command": "echo hi"}"#),
    ];
    for (name, with_nulls, omitted) in calls {
        let a = dispatch(&sb(), &yes, name, with_nulls).unwrap_or_else(|e| panic!("{name}: {e}"));
        let b = dispatch(&sb(), &yes, name, omitted).unwrap();
        assert_eq!(a, b, "{name}");
    }
    // ...and that list covers every nullable field.
    let nullable: Vec<String> = specs()
        .iter()
        .flat_map(|s| {
            let props = s.parameters["properties"].as_object().unwrap().clone();
            props.into_iter().filter(|(_, p)| p["type"].is_array()).map(|(k, _)| format!("{}.{k}", s.name)).collect::<Vec<_>>()
        })
        .collect();
    let covered: Vec<String> = calls
        .iter()
        .flat_map(|(name, json, _)| {
            let v: Value = serde_json::from_str(json).unwrap();
            v.as_object().unwrap().iter().filter(|(_, x)| x.is_null()).map(|(k, _)| format!("{name}.{k}")).collect::<Vec<_>>()
        })
        .collect();
    assert_eq!(nullable, covered);
}

// ----- run: the loop's entry point -----

fn sb() -> Sandbox {
    Sandbox::new(&std::env::current_dir().unwrap()).unwrap()
}

fn yes(_: &str) -> Result<(), String> {
    Ok(())
}

fn no(_: &str) -> Result<(), String> {
    Err("user said no".into())
}

#[test]
fn run_returns_tool_output_on_success() {
    let out = run(Mode::Agent, &sb(), &yes, "read_file", r#"{"path": "Cargo.toml", "start_line": 1, "end_line": 1}"#);
    assert!(!out.starts_with("ERROR:"), "{out}");
    assert!(out.contains("[package]"), "{out}");
}

#[test]
fn run_turns_every_failure_into_error_text() {
    let cases = [
        ("nope", "{}", "ERROR: unknown tool: nope"),
        ("read_file", "{not json", "ERROR: invalid arguments:"),
        ("read_file", r#"{"start_line": 1}"#, "ERROR: invalid arguments:"),
        ("read_file", r#"{"path": "../outside.txt"}"#, "ERROR:"),
        ("run_command", r#"{"command": "echo hi"}"#, "ERROR:"),
    ];
    for (name, args, prefix) in cases {
        let out = run(Mode::Agent, &sb(), &no, name, args);
        assert!(out.starts_with(prefix), "{name} {args}: {out}");
    }
}

#[test]
fn run_matches_dispatch() {
    let args = r#"{"pattern": "fn specs", "glob": "tools.rs"}"#;
    assert_eq!(run(Mode::Agent, &sb(), &yes, "search", args), dispatch(&sb(), &yes, "search", args).unwrap());
}

/// Guards against the schema drifting from the args struct: the sample args
/// (which `dispatch` accepts, see the CLI tests) must use only declared
/// properties and must include every required one, which in strict mode is
/// every property; that is what the model will send.
#[test]
fn sample_args_fit_each_schema() {
    for spec in specs() {
        let sample: Value = serde_json::from_str(sample_args(spec.name).unwrap()).unwrap();
        let sample = sample.as_object().unwrap();
        let props = spec.parameters["properties"].as_object().unwrap();

        for key in sample.keys() {
            assert!(props.contains_key(key), "{}: sample uses undeclared {key}", spec.name);
        }
        for req in spec.parameters["required"].as_array().unwrap() {
            let req = req.as_str().unwrap();
            assert!(sample.contains_key(req), "{}: sample is missing required {req}", spec.name);
        }
    }
}

// ----- modes -----

#[test]
fn specs_for_follow_each_modes_tool_list() {
    for mode in Mode::ALL {
        let names: Vec<&str> = specs_for(mode).iter().map(|s| s.name).collect();
        assert_eq!(names, mode.tools(), "{mode}");
    }
    assert_eq!(specs_for(Mode::Agent), specs(), "agent mode gets the specs unchanged");
}

#[test]
fn plan_mode_tells_the_model_write_file_is_plan_md_only() {
    let write = specs_for(Mode::Plan).into_iter().find(|s| s.name == "write_file").unwrap();
    assert!(write.description.contains("PLAN.md"), "{}", write.description);
}

#[test]
fn check_allowed_refuses_tools_outside_the_mode() {
    let cases = [
        (Mode::Guarded, "write_file", r#"{"path": "a", "content": ""}"#),
        (Mode::Guarded, "edit_file", "{}"),
        (Mode::Guarded, "run_command", "{}"),
        (Mode::Plan, "edit_file", "{}"),
        (Mode::Plan, "run_command", "{}"),
    ];
    for (mode, name, args) in cases {
        let err = check_allowed(mode, name, args).unwrap_err();
        assert!(matches!(err, ToolError::NotAllowed(_)), "{mode} {name}: {err:?}");
    }
    for mode in Mode::ALL {
        assert!(matches!(check_allowed(mode, "nope", "{}"), Err(ToolError::UnknownTool(_))), "{mode}");
        assert!(check_allowed(mode, "read_file", "{}").is_ok(), "{mode}");
    }
}

#[test]
fn plan_mode_write_file_accepts_only_root_plan_md() {
    let ok = |path: &str| {
        let args = serde_json::json!({ "path": path, "content": "" }).to_string();
        check_allowed(Mode::Plan, "write_file", &args)
    };
    for path in ["PLAN.md", "./PLAN.md", "././PLAN.md"] {
        assert!(ok(path).is_ok(), "{path}");
    }
    for path in ["src/main.rs", "docs/PLAN.md", "plan.md", "PLAN.md.bak", "", ".", "PLAN.md/x"] {
        assert!(matches!(ok(path), Err(ToolError::NotAllowed(_))), "{path}");
    }
    assert!(matches!(check_allowed(Mode::Plan, "write_file", "{oops"), Err(ToolError::InvalidArgs(_))));
    // Agent mode has no path restriction.
    assert!(check_allowed(Mode::Agent, "write_file", r#"{"path": "src/x.rs", "content": ""}"#).is_ok());
}

#[test]
fn run_refuses_disallowed_tools_as_error_text() {
    let out = run(Mode::Guarded, &sb(), &yes, "run_command", r#"{"command": "echo hi"}"#);
    assert_eq!(out, "ERROR: not allowed: run_command is not available in guarded mode");
    let out = run(Mode::Plan, &sb(), &yes, "write_file", r#"{"path": "src/x.rs", "content": ""}"#);
    assert_eq!(out, "ERROR: not allowed: plan mode may only write PLAN.md, not src/x.rs");
}
