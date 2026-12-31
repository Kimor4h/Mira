use super::*;

#[test]
fn timeout_has_limits_and_options_work_on_both_sides() {
    for invalid in ["0", "601", "-1", "abc"] {
        assert!(Cli::try_parse_from(["mira", "devices", "--timeout", invalid]).is_err());
    }
    let cli = Cli::try_parse_from(["mira", "--json", "doctor", "--timeout", "60"]).unwrap();
    assert!(cli.json);
    assert_eq!(cli.seconds(), 60);
}

#[test]
fn watch_is_only_for_devices_and_has_a_bounded_default() {
    assert!(Cli::try_parse_from(["mira", "doctor", "--watch"]).is_err());
    let once = Cli::try_parse_from(["mira", "devices"]).unwrap();
    let stream = Cli::try_parse_from(["mira", "devices", "--watch"]).unwrap();
    assert_eq!(once.seconds(), 5);
    assert_eq!(stream.seconds(), 600);
    let connect = Cli::try_parse_from(["mira", "connect", "--name", "test"]).unwrap();
    assert!(matches!(connect.command, Command::Connect { hold: 5, .. }));
    for invalid in ["0", "301"] {
        assert!(
            Cli::try_parse_from(["mira", "connect", "--name", "test", "--hold", invalid]).is_err()
        );
    }
}

#[test]
fn daemon_accepts_optional_target_and_bounds_idle_timeout() {
    assert!(Cli::try_parse_from(["mira", "daemon"]).is_ok());
    assert!(Cli::try_parse_from(["mira", "connect"]).is_ok());
    assert!(Cli::try_parse_from(["mira", "config", "init"]).is_ok());
    let cli = Cli::try_parse_from(["mira", "daemon", "--name", "test"]).unwrap();
    assert_eq!(cli.timeout, None);
    assert!(matches!(
        cli.command,
        Command::Daemon {
            idle_timeout: 120,
            clipboard: false,
            ..
        }
    ));
    let with_clipboard =
        Cli::try_parse_from(["mira", "daemon", "--name", "test", "--clipboard"]).unwrap();
    assert!(matches!(
        with_clipboard.command,
        Command::Daemon {
            clipboard: true,
            ..
        }
    ));
    for value in ["9", "601"] {
        assert!(
            Cli::try_parse_from(["mira", "daemon", "--name", "test", "--idle-timeout", value])
                .is_err()
        );
    }
}

#[test]
fn account_output_contains_only_local_state() {
    for command in ["login", "status", "logout"] {
        let cli = Cli::try_parse_from(["mira", command, "--json"]).unwrap();
        let mut out = Vec::new();
        account_result(&mut out, cli.json, true, &cli.command).unwrap();
        assert_eq!(out, b"{\"session_saved\":true}\n");
    }
}

#[test]
fn qr_renders_as_blocks_without_plaintext_url() {
    let image = qr_image("https://account.xiaomi.com/test?mock=1").unwrap();
    assert!(image.lines().count() > 10);
    assert!(
        image
            .chars()
            .all(|c| matches!(c, ' ' | '█' | '▀' | '▄' | '\n'))
    );
}

#[test]
fn empty_json_results_are_machine_readable() {
    for command in ["devices", "doctor"] {
        let cli = Cli::try_parse_from(["mira", command, "--json"]).unwrap();
        let mut output = Vec::new();
        display(&mut output, &cli, &Report::default()).unwrap();
        let json: serde_json::Value = serde_json::from_slice(&output).unwrap();
        if command == "devices" {
            assert_eq!(json, serde_json::json!([]));
        } else {
            assert_eq!(json["interfaces"], 0);
            assert_eq!(json["ble_available"], false);
            assert_eq!(json["ble_observed"], 0);
            assert_eq!(json["ble_endpoints"], 0);
            assert_eq!(json["mdns_error"], false);
            assert_eq!(json["devices"], serde_json::json!([]));
        }
    }
}

#[test]
fn doctor_display_distinguishes_ble_fallback_hardware_limit_and_mdns_error() {
    let cli = Cli::try_parse_from(["mira", "doctor"]).unwrap();

    let mut fallback_out = Vec::new();
    let fallback = Report {
        interfaces: 1,
        mdns_ipv4: 1,
        ble_available: true,
        ble_extended: Some(true),
        ble_scan_mode: Some(mira::BleScanMode::Legacy),
        ..Report::default()
    };
    display(&mut fallback_out, &cli, &fallback).unwrap();
    let fallback_text = String::from_utf8(fallback_out).unwrap();
    assert!(fallback_text.contains("当前回退传统扫描"));
    assert!(!fallback_text.contains("不支持 BLE 5.0 扩展广播"));

    let mut unsupported_out = Vec::new();
    let unsupported = Report {
        interfaces: 1,
        mdns_ipv4: 1,
        ble_available: true,
        ble_extended: Some(false),
        ble_scan_mode: Some(mira::BleScanMode::Legacy),
        ..Report::default()
    };
    display(&mut unsupported_out, &cli, &unsupported).unwrap();
    let unsupported_text = String::from_utf8(unsupported_out).unwrap();
    assert!(unsupported_text.contains("不支持 BLE 5.0 扩展广播"));

    let mut mdns_err_out = Vec::new();
    let mdns_err = Report {
        interfaces: 1,
        mdns_error: true,
        ble_available: true,
        ..Report::default()
    };
    display(&mut mdns_err_out, &cli, &mdns_err).unwrap();
    let mdns_err_text = String::from_utf8(mdns_err_out).unwrap();
    assert!(mdns_err_text.contains("mDNS 发现服务异常"));
}

#[test]
fn long_text_images_and_files_require_explicit_clipboard_flag() {
    let root = tempfile::tempdir().unwrap();
    for mut args in [vec!["mira", "daemon"], vec!["mira", "config", "init"]] {
        args.extend(["--name", "test", "--long-text"]);
        assert!(Cli::try_parse_from(&args).is_err());
        args.push("--clipboard");
        Cli::try_parse_from(args).unwrap();
    }
    for mut args in [vec!["mira", "daemon"], vec!["mira", "config", "init"]] {
        args.extend(["--name", "test", "--images"]);
        assert!(Cli::try_parse_from(&args).is_err());
        args.push("--clipboard");
        Cli::try_parse_from(args).unwrap();
    }
    for mut args in [vec!["mira", "daemon"], vec!["mira", "config", "init"]] {
        args.extend(["--name", "test", "--files", root.path().to_str().unwrap()]);
        assert!(Cli::try_parse_from(&args).is_err());
        args.extend(["--clipboard", "--images", "--long-text"]);
        Cli::try_parse_from(args).unwrap();
    }
}

#[test]
fn background_commands_do_not_accept_foreground_options() {
    for cmd in ["status", "stop", "start", "restart"] {
        Cli::try_parse_from(["mira", "daemon", cmd, "--json"]).unwrap();
        assert!(Cli::try_parse_from(["mira", "daemon", "--clipboard", cmd]).is_err());
    }
    for (seconds, accepted) in [(9, false), (10, true), (600, true), (601, false)] {
        let value = seconds.to_string();
        for mut args in [vec!["mira", "daemon"], vec!["mira", "config", "init"]] {
            args.extend(["--name", "mock", "--idle-timeout", &value]);
            assert_eq!(Cli::try_parse_from(&args).is_ok(), accepted, "{args:?}");
        }
    }
}
