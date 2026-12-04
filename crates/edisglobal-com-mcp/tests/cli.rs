//! Аргументы настоящим бинарником: удалённые флаги, справка, профиль без учётных данных.
//! Каталог настроек — временный; системное хранилище не меняется.

use std::process::{Command, Output, Stdio};

/// Бинарник с каталогом настроек `dir` и закрытым stdin.
fn run_in(dir: &std::path::Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_edisglobal-com-mcp"))
        .args(args)
        .env("EDISGLOBAL_COM_MCP_CONFIG_DIR", dir)
        .env_remove("EDISGLOBAL_COM_MCP_PROFILE")
        .env_remove("EDISGLOBAL_COM_MCP_LOG")
        .env_remove("RUST_LOG")
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn run(args: &[&str]) -> Output {
    let dir = tempfile::tempdir().unwrap();
    run_in(dir.path(), args)
}

#[test]
fn removed_options_are_explained() {
    for (args, hint) in [
        (
            &["serve", "--profile", "codex", "--allow-write"][..],
            "edisglobal-com-mcp ui",
        ),
        (
            &["serve", "--http", "--listen", "127.0.0.1:0"][..],
            "edisglobal-com-mcp ui",
        ),
        (
            &["call", "--toolsets", "power"][..],
            "edisglobal-com-mcp ui",
        ),
        (
            &["connect", "codex", "--allow-destructive"][..],
            "edisglobal-com-mcp ui",
        ),
    ] {
        let output = run(args);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {stderr}");
        assert!(stderr.contains(hint), "{args:?}: {stderr}");
        assert!(output.stdout.is_empty(), "{args:?}");
    }
}

#[test]
fn serve_takes_only_the_profile() {
    let output = run(&["serve", "--help"]);
    let help = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success());
    assert!(help.contains("--profile"), "{help}");
    for gone in ["--http", "--allow-write", "--toolsets"] {
        assert!(!help.contains(gone), "{gone}: {help}");
    }
    let output = run(&["--help"]);
    let help = String::from_utf8_lossy(&output.stdout);
    for command in ["serve", "call", "connect", "auth", "toolsets", "ui"] {
        assert!(help.contains(command), "{command}: {help}");
    }
    assert!(!help.contains("jq-worker"), "{help}");
}

#[test]
fn toolsets_are_listed() {
    let output = run(&["toolsets"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success());
    for slug in [
        "power",
        "install",
        "vps",
        "traffic",
        "dns",
        "settings",
        "order",
        "looking-glass",
    ] {
        assert!(stdout.contains(slug), "{slug}: {stdout}");
    }
}

/// `call` без учётных данных: список инструментов есть (только чтение), вызов — ошибка с
/// подсказкой про `auth login`, без обращения к сети.
#[test]
fn call_lists_tools_of_a_read_only_profile() {
    let dir = tempfile::tempdir().unwrap();
    let output = run_in(dir.path(), &["call", "--profile", "mcp-test-absent"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(stdout.contains("kvm_power_state"), "{stdout}");
    assert!(stdout.contains("api_search"), "{stdout}");
    assert!(!stdout.contains("kvm_reinstall"), "{stdout}");

    let output = run_in(
        dir.path(),
        &[
            "call",
            "--profile",
            "mcp-test-absent",
            "api_search",
            "query=reverse dns",
        ],
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    assert!(stdout.contains("ptr_get"), "{stdout}");
}

#[test]
fn a_broken_profile_file_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("profiles.toml"),
        "[profiles.work]\nunknown = 1\n",
    )
    .unwrap();
    let output = run_in(dir.path(), &["auth", "status", "--profile", "work"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("profiles.toml"), "{stderr}");
}
