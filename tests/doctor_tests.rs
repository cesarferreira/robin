use robin::config::RobinConfig;
use robin::tools::{check_environment, update_tools};
use serde_json::{Value, json};
use std::collections::HashMap;

fn config_with(scripts: &[(&str, Value)]) -> RobinConfig {
    let mut map = HashMap::new();
    for (name, script) in scripts {
        map.insert((*name).to_string(), script.clone());
    }
    RobinConfig {
        schema: None,
        include: vec![],
        scripts: map,
    }
}

#[test]
fn check_environment_reports_nothing_for_toolless_config() {
    // A config that references no known tool must short-circuit to an
    // all-clear with zero checks — no shelling out, fully hermetic.
    let config = config_with(&[("hello", json!("echo hello world"))]);
    let (passed, found, missing, duration) = check_environment(&config).unwrap();

    assert!(passed);
    assert_eq!(found, 0);
    assert_eq!(missing, 0);
    assert!(duration.as_secs_f32() >= 0.0);
}

#[test]
fn check_environment_probes_detected_tools() {
    // git is detected and probed (read-only `git --version` / `git config`).
    // Whether or not git is installed, at least one check must be recorded.
    let config = config_with(&[("status", json!("git status"))]);
    let (_passed, found, missing, _duration) = check_environment(&config).unwrap();

    assert!(
        found + missing >= 1,
        "git should trigger at least one check"
    );
}

#[test]
fn update_tools_is_a_noop_without_updatable_tools() {
    // echo and git are not in the updatable set, so this must NOT execute any
    // real update command (no rustup/npm/gem/flutter/pod side effects).
    let config = config_with(&[("hello", json!("echo hi")), ("status", json!("git status"))]);
    let (success, updated) = update_tools(&config).unwrap();

    assert!(success);
    assert!(updated.is_empty(), "no updatable tools => nothing updated");
}

fn run_doctor(dir: &std::path::Path, args: &[&str]) -> std::process::Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_robin"))
        .args(args)
        .env("ROBIN_NO_UPDATE_CHECK", "1")
        .current_dir(dir)
        .output()
        .unwrap()
}

#[test]
fn doctor_runs_the_configured_task_and_uses_normal_task_flags() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(".robin.json"),
        r#"{"scripts":{"doctor":"echo project-readiness-{{profile=default}}"}}"#,
    )
    .unwrap();

    let result = run_doctor(dir.path(), &["doctor"]);
    assert!(result.status.success(), "{:?}", result);
    assert!(String::from_utf8_lossy(&result.stdout).contains("project-readiness-default"));

    let result = run_doctor(dir.path(), &["doctor", "--dry-run", "--profile=mock"]);
    assert!(result.status.success(), "{:?}", result);
    let stdout = String::from_utf8_lossy(&result.stdout);
    assert!(stdout.contains("Would run 'doctor'"));
    assert!(stdout.contains("echo project-readiness-mock"));
}

#[test]
fn doctor_keeps_the_builtin_checks_without_a_project_task() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(".robin.json"),
        r#"{"scripts":{"hello":"echo hello"}}"#,
    )
    .unwrap();

    let result = run_doctor(dir.path(), &["doctor"]);
    assert!(result.status.success(), "{:?}", result);
    assert!(String::from_utf8_lossy(&result.stdout).contains("Checking development environment"));
}

#[test]
fn make_mode_selects_the_makefile_doctor_instead_of_the_project_task() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(".robin.json"),
        r#"{"scripts":{"doctor":"echo config-doctor"}}"#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("Makefile"),
        "doctor:\n\t@echo make-doctor\n",
    )
    .unwrap();

    let result = run_doctor(dir.path(), &["--make", "--dry-run", "doctor"]);
    assert!(result.status.success(), "{:?}", result);
    let stdout = String::from_utf8_lossy(&result.stdout);
    assert!(stdout.contains("make -C"));
    assert!(stdout.trim_end().ends_with("doctor"));
    assert!(!stdout.contains("config-doctor"));
}
