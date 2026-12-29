use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn run(root: &Path, args: &[&str]) -> Output {
    run_filtered(root, args, None)
}

fn run_filtered(root: &Path, args: &[&str], filter: Option<&str>) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_mira"));
    cmd.env_remove("MIRA_LOG");
    if let Some(filter) = filter {
        cmd.env("MIRA_LOG", filter);
    }
    cmd.args(args)
        .env("HOME", root)
        .env("USERPROFILE", root)
        .env("APPDATA", root)
        .env("XDG_CONFIG_HOME", root)
        .env("XDG_RUNTIME_DIR", root)
        .env("NO_COLOR", "1")
        .output()
        .unwrap()
}

#[test]
fn autostart_commands_reject_timeout() {
    let root = tempfile::tempdir().unwrap();
    assert_eq!(
        run(root.path(), &["autostart", "status", "--timeout", "1"])
            .status
            .code(),
        Some(2)
    );
    for action in ["status", "enable", "disable"] {
        assert!(
            run(root.path(), &["autostart", action, "--help"])
                .status
                .success()
        );
    }
}

#[cfg(unix)]
#[test]
fn xdg_autostart_is_idempotent_and_detects_a_moved_binary() {
    let root = tempfile::tempdir().unwrap();
    let command = |action| {
        let result = run(root.path(), &["autostart", action, "--json"]);
        assert!(result.status.success(), "{:?}", result.stderr);
        serde_json::from_slice::<serde_json::Value>(&result.stdout).unwrap()["enabled"]
            .as_bool()
            .unwrap()
    };
    assert!(!command("status"));
    assert!(command("enable") && command("status"));
    let path = root.path().join("autostart/mira-lyra-daemon.desktop");
    assert!(fs::read_to_string(&path).unwrap().contains(" daemon start"));
    fs::write(&path, "Exec=/old/mira daemon start").unwrap();
    assert!(!command("status"));
    assert!(command("enable"));
    assert!(!command("disable") && !command("disable"));
    assert!(!path.exists());
}

#[test]
fn diagnostics_are_opt_in_filtered_and_redacted() {
    let root = tempfile::tempdir().unwrap();
    let dir = root
        .path()
        .join(if cfg!(windows) { "Mira" } else { "mira" });
    fs::create_dir(&dir).unwrap();
    fs::write(
        dir.join("config.toml"),
        "name = 'mock-device'\nunknown = 'synthetic-qr-key-payload'",
    )
    .unwrap();
    for (filter, enabled) in [
        (None, false),
        (Some("connection=warn"), false),
        (Some("config=warn,config=off"), false),
        (Some("config=mock-token"), false),
        (Some("config=error"), true),
        (Some("service=error,config=warn"), true),
    ] {
        let out = run_filtered(root.path(), &["daemon", "start", "--json"], filter);
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stdout.is_empty());
        let stderr = String::from_utf8(out.stderr).unwrap();
        let prefix = stderr
            .strip_suffix("Mira 操作失败。config.toml 格式或字段错误\n")
            .unwrap();
        if enabled {
            assert_eq!(prefix.lines().count(), 1);
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(prefix).unwrap(),
                serde_json::json!({"module":"config","level":"error","fault":"config_parse"})
            );
        } else {
            assert!(prefix.is_empty());
        }
    }
}

#[test]
fn help_distinguishes_foreground_and_persisted_permissions() {
    let root = tempfile::tempdir().unwrap();
    for (args, description) in [
        (&["daemon"][..], "显式启用本地剪贴板的短文本双向同步"),
        (
            &["config", "init"][..],
            "配置后台同步短文本，需另运行 config authorize",
        ),
    ] {
        for flag in ["-h", "--help"] {
            let out = run(root.path(), &[args, &[flag]].concat());
            assert_eq!(out.status.code(), Some(0));
            assert!(out.stderr.is_empty());
            let help = String::from_utf8(out.stdout).unwrap();
            assert!(help.contains(description));
            assert!(help.contains("[default: 120]"));
            assert!(!help.contains("serve"));
            assert!(help.ends_with('\n'));
        }
    }
}

#[test]
fn parse_conflicts_and_runtime_errors_keep_separate_exit_codes() {
    let root = tempfile::tempdir().unwrap();
    for args in [
        &["config", "init", "--name", "test"][..],
        &["daemon", "status"],
    ] {
        let out = run(root.path(), &[args, &["--timeout", "1"]].concat());
        assert_eq!(out.status.code(), Some(2));
        assert!(out.stdout.is_empty());
        assert_eq!(
            String::from_utf8(out.stderr).unwrap(),
            "error: 此命令不接受 --timeout\n\nUsage: mira [OPTIONS] <COMMAND>\n\nFor more information, try '--help'.\n"
        );
    }
    let out = run(root.path(), &["config", "init", "--name", "  ", "--json"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    assert_eq!(
        String::from_utf8(out.stderr).unwrap(),
        "Mira 操作失败。请检查设备广播名和空闲超时（10–600 秒）\n"
    );
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
}

#[test]
fn relative_config_root_never_writes_to_working_directory() {
    let root = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_mira"))
        .current_dir(root.path())
        .env("HOME", root.path())
        .env("APPDATA", "relative")
        .env("XDG_CONFIG_HOME", "relative")
        .args(["config", "init", "--name", "mock"])
        .output()
        .unwrap();
    assert!(!root.path().join("relative").exists());
    #[cfg(windows)]
    assert_eq!(out.status.code(), Some(1));
    #[cfg(unix)]
    {
        assert!(out.status.success());
        assert!(root.path().join(".config/mira/config.toml").is_file());
    }
}

#[test]
fn init_json_and_default_toml_are_stable_and_exclusive() {
    let root = tempfile::tempdir().unwrap();
    let init = |name| run(root.path(), &["config", "init", "--name", name, "--json"]);
    let out = init("mock");
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(out.stdout, b"{\"created\":true}\n");
    assert!(out.stderr.is_empty());
    let path = root
        .path()
        .join(if cfg!(windows) { "Mira" } else { "mira" })
        .join("config.toml");
    let expected = "name = \"mock\"\nidle_timeout = 120\nclipboard = false\nlong_text = false\nimages = false\n";
    assert_eq!(fs::read_to_string(&path).unwrap(), expected);
    let out = init("replacement");
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    assert_eq!(
        String::from_utf8(out.stderr).unwrap(),
        format!(
            "Mira 操作失败。配置文件已存在，未覆盖：{}\n",
            path.display()
        )
    );
    assert_eq!(fs::read_to_string(path).unwrap(), expected);
}
