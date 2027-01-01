//! Comprehensive desensitized diagnostics (`doctor`) command.
use crate::{
    daemon_exe,
    dto::{DiscoveryReportDto, DoctorCheckItem, DoctorReportDto},
    error::{CommandError, CommandResult},
};
use mira::{
    BleScanMode,
    account::cert::{self, Action},
    control::{self, Config, Phase},
};
use std::time::Duration;

enum AccountCheckInput {
    Status {
        session_saved: bool,
        device_ready: bool,
    },
    Error(String),
}

struct DoctorInputs<'a> {
    discovery: &'a DiscoveryReportDto,
    account: AccountCheckInput,
    daemon_exe_found: bool,
    daemon_phase: Option<Phase>,
    connected_devices: usize,
    config_ok: bool,
    config_clipboard: bool,
    sharing_authorized: Result<bool, String>,
}

fn build_checks(input: &DoctorInputs<'_>) -> Vec<DoctorCheckItem> {
    let discovery = input.discovery;
    let mut network = if discovery.interfaces == 0 {
        DoctorCheckItem {
            id: "network",
            title: "局域网接口与 mDNS 组播",
            status: "error",
            summary: "未检测到可用的非回环网络接口，请检查网络连接。".into(),
        }
    } else if discovery.mdns_error {
        DoctorCheckItem {
            id: "network",
            title: "局域网接口与 mDNS 组播",
            status: "warn",
            summary: format!(
                "检测到 {} 个网络接口，但 mDNS 发现服务异常或状态查询失败（本次发现 {} 台远端设备）。",
                discovery.interfaces,
                discovery.devices.len()
            ),
        }
    } else if discovery.mdns_ipv4 == 0 && discovery.mdns_ipv6 == 0 {
        DoctorCheckItem {
            id: "network",
            title: "局域网接口与 mDNS 组播",
            status: "warn",
            summary: format!(
                "检测到 {} 个网络接口，但均未加入 mDNS 组播，请检查防火墙或路由器隔离。",
                discovery.interfaces
            ),
        }
    } else {
        DoctorCheckItem {
            id: "network",
            title: "局域网接口与 mDNS 组播",
            status: "ok",
            summary: format!(
                "{} 个网络接口就绪（mDNS IPv4: {} / IPv6: {}），本次发现 {} 台远端设备。",
                discovery.interfaces,
                discovery.mdns_ipv4,
                discovery.mdns_ipv6,
                discovery.devices.len()
            ),
        }
    };

    if discovery.ble_available || discovery.ble_observed > 0 {
        network.summary.push_str(&format!(
            " BLE 已观测 {} 台，其中 {} 台提供同网端点。",
            discovery.ble_observed, discovery.ble_endpoints
        ));
    }
    if discovery.ble_available {
        if discovery.ble_extended == Some(false) {
            network
                .summary
                .push_str(" 当前蓝牙不支持 BLE 5.0 扩展广播，可能无法收到手机扩展 BLE 广播。");
        } else if discovery.ble_scan_mode == Some(BleScanMode::Legacy) {
            network.summary.push_str(
                " 当前 BLE 扩展扫描异常，已回退传统扫描运行，可能无法收到手机扩展 BLE 广播。",
            );
        }
    } else if network.status == "ok" {
        network.summary.push_str(" BLE 扫描不可用，继续使用 mDNS。");
    } else {
        network.summary.push_str(" BLE 扫描不可用。");
    }

    let account = match &input.account {
        AccountCheckInput::Error(error) => DoctorCheckItem {
            id: "account",
            title: "小米账号与设备证书",
            status: "error",
            summary: format!("无法读取系统凭据库中的账号与证书状态：{error}"),
        },
        AccountCheckInput::Status {
            session_saved: false,
            ..
        } => DoctorCheckItem {
            id: "account",
            title: "小米账号与设备证书",
            status: "warn",
            summary: "尚未登录小米账号，请前往「账号」页扫码授权。".into(),
        },
        AccountCheckInput::Status {
            session_saved: true,
            device_ready: false,
        } => DoctorCheckItem {
            id: "account",
            title: "小米账号与设备证书",
            status: "warn",
            summary: "已保存账号会话，但设备互联证书尚未签发或已过期，请前往「账号」页刷新证书。"
                .into(),
        },
        AccountCheckInput::Status {
            session_saved: true,
            device_ready: true,
        } => DoctorCheckItem {
            id: "account",
            title: "小米账号与设备证书",
            status: "ok",
            summary: "本地账号会话与设备互联证书均有效。".into(),
        },
    };

    let binary = if input.daemon_exe_found {
        DoctorCheckItem {
            id: "daemon_exe",
            title: "Mira 后台核心程序",
            status: "ok",
            summary: "已找到伴生程序 mira，可用于连接设备。".into(),
        }
    } else {
        DoctorCheckItem {
            id: "daemon_exe",
            title: "Mira 后台核心程序",
            status: "error",
            summary: "未找到 mira 可执行文件，请确保其与桌面端位于同一目录或已加入 PATH。".into(),
        }
    };

    let daemon = match input.daemon_phase {
        Some(Phase::Connected) => DoctorCheckItem {
            id: "daemon",
            title: "本地后台控制通道",
            status: "ok",
            summary: format!(
                "后台运行正常，当前已连接 {} 台已认证设备。",
                input.connected_devices
            ),
        },
        Some(Phase::Searching) => DoctorCheckItem {
            id: "daemon",
            title: "本地后台控制通道",
            status: "ok",
            summary: "本地控制通道正常，后台正在搜索局域网内的同账号设备。".into(),
        },
        Some(Phase::Connecting) => DoctorCheckItem {
            id: "daemon",
            title: "本地后台控制通道",
            status: "ok",
            summary: "本地控制通道正常，后台正在认证并建立设备连接。".into(),
        },
        Some(Phase::Starting) => DoctorCheckItem {
            id: "daemon",
            title: "本地后台控制通道",
            status: "ok",
            summary: "本地控制通道正常，后台服务正在启动。".into(),
        },
        Some(Phase::WaitingCredentials) => DoctorCheckItem {
            id: "daemon",
            title: "本地后台控制通道",
            status: "warn",
            summary: "后台正在等待账号会话或设备证书就绪，请前往「账号」页检查登录与证书状态。"
                .into(),
        },
        Some(Phase::Retry) => DoctorCheckItem {
            id: "daemon",
            title: "本地后台控制通道",
            status: "warn",
            summary: "后台连接暂时受阻，正在等待自动重试，请检查网络或前往「设备」页扫描确认。"
                .into(),
        },
        Some(Phase::Stopping) => DoctorCheckItem {
            id: "daemon",
            title: "本地后台控制通道",
            status: "warn",
            summary: "后台服务正在停止。".into(),
        },
        Some(Phase::Stopped) => DoctorCheckItem {
            id: "daemon",
            title: "本地后台控制通道",
            status: "warn",
            summary: "后台服务当前未运行，可在「首页」一键启动。".into(),
        },
        None => DoctorCheckItem {
            id: "daemon",
            title: "本地后台控制通道",
            status: "error",
            summary: "无法访问本地控制通道，请检查运行目录权限。".into(),
        },
    };

    let sharing = if !input.config_ok {
        DoctorCheckItem {
            id: "sharing",
            title: "配置与共享授权边界",
            status: "error",
            summary: "config.toml 校验未通过，请在「设置」页检查并重新保存。".into(),
        }
    } else if !input.config_clipboard {
        DoctorCheckItem {
            id: "sharing",
            title: "配置与共享授权边界",
            status: "ok",
            summary: "配置有效；当前保持隐私默认（剪贴板与文件共享关闭）。".into(),
        }
    } else {
        match &input.sharing_authorized {
            Ok(true) => DoctorCheckItem {
                id: "sharing",
                title: "配置与共享授权边界",
                status: "ok",
                summary: "共享范围已与当前账号授权完全匹配。".into(),
            },
            Ok(false) => DoctorCheckItem {
                id: "sharing",
                title: "配置与共享授权边界",
                status: "warn",
                summary:
                    "配置已启用剪贴板共享，但尚未完成账号共享授权，请前往「设置」页确认授权，后台将继续保持同步关闭。"
                        .into(),
            },
            Err(error) => DoctorCheckItem {
                id: "sharing",
                title: "配置与共享授权边界",
                status: "error",
                summary: format!("无法核验账号共享授权状态：{error}"),
            },
        }
    };

    vec![network, account, binary, daemon, sharing]
}

#[tauri::command]
pub async fn doctor_run(timeout_secs: Option<u64>) -> CommandResult<DoctorReportDto> {
    let clamped = timeout_secs.unwrap_or(5).clamp(1, 30);
    tauri::async_runtime::spawn_blocking(move || {
        let report = mira::discover(Duration::from_secs(clamped)).map_err(CommandError::from)?;
        let discovery = DiscoveryReportDto::from(report);
        let account = match cert::certificates(Action::Status) {
            Ok(status) => AccountCheckInput::Status {
                session_saved: status.session_saved,
                device_ready: status.device_ready,
            },
            Err(error) => AccountCheckInput::Error(error.to_string()),
        };
        let daemon_exe_found = daemon_exe::resolve().is_ok();
        let daemon_status = control::status().ok();
        let config = Config::load_default().ok();
        let sharing_authorized = match config.as_ref() {
            Some(cfg) => control::is_config_authorized(cfg).map_err(|error| error.to_string()),
            None => Ok(false),
        };

        let checks = build_checks(&DoctorInputs {
            discovery: &discovery,
            account,
            daemon_exe_found,
            daemon_phase: daemon_status.as_ref().map(|s| s.state),
            connected_devices: daemon_status.as_ref().map_or(0, |s| s.connected_devices),
            config_ok: config.is_some(),
            config_clipboard: config.as_ref().is_some_and(|cfg| cfg.clipboard),
            sharing_authorized,
        });

        Ok(DoctorReportDto { discovery, checks })
    })
    .await
    .map_err(|_| CommandError::new("internal", "诊断体检任务中断"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_discovery() -> DiscoveryReportDto {
        DiscoveryReportDto {
            devices: vec![],
            interfaces: 2,
            local: 1,
            unresolved: 0,
            mdns_ipv4: 2,
            mdns_ipv6: 1,
            mdns_error: false,
            ble_available: true,
            ble_extended: Some(true),
            ble_scan_mode: Some(BleScanMode::Extended),
            ble_observed: 3,
            ble_endpoints: 1,
            invalid: 0,
            missing_endpoint: 0,
            hint: String::new(),
        }
    }

    #[test]
    fn doctor_checks_distinguish_healthy_and_pending_states() {
        let discovery = sample_discovery();
        let checks = build_checks(&DoctorInputs {
            discovery: &discovery,
            account: AccountCheckInput::Status {
                session_saved: true,
                device_ready: true,
            },
            daemon_exe_found: true,
            daemon_phase: Some(Phase::Connected),
            connected_devices: 1,
            config_ok: true,
            config_clipboard: true,
            sharing_authorized: Ok(false),
        });
        assert_eq!(checks.len(), 5);
        assert_eq!(checks[0].status, "ok");
        assert!(
            checks[0]
                .summary
                .contains("BLE 已观测 3 台，其中 1 台提供同网端点")
        );
        assert!(!checks[0].summary.contains("不支持 BLE 5.0 扩展广播"));
        let mut legacy_ble = sample_discovery();
        legacy_ble.ble_extended = Some(false);
        let legacy_checks = build_checks(&DoctorInputs {
            discovery: &legacy_ble,
            account: AccountCheckInput::Status {
                session_saved: true,
                device_ready: true,
            },
            daemon_exe_found: true,
            daemon_phase: Some(Phase::Connected),
            connected_devices: 1,
            config_ok: true,
            config_clipboard: false,
            sharing_authorized: Ok(false),
        });
        assert!(legacy_checks[0].summary.contains("不支持 BLE 5.0 扩展广播"));

        // Supported hardware running in legacy fallback mode must not claim hardware limitation.
        let mut fallback_ble = sample_discovery();
        fallback_ble.ble_extended = Some(true);
        fallback_ble.ble_scan_mode = Some(BleScanMode::Legacy);
        let fallback_checks = build_checks(&DoctorInputs {
            discovery: &fallback_ble,
            account: AccountCheckInput::Status {
                session_saved: true,
                device_ready: true,
            },
            daemon_exe_found: true,
            daemon_phase: Some(Phase::Connected),
            connected_devices: 1,
            config_ok: true,
            config_clipboard: false,
            sharing_authorized: Ok(false),
        });
        assert!(fallback_checks[0].summary.contains("已回退传统扫描运行"));
        assert!(!fallback_checks[0].summary.contains("当前蓝牙不支持"));

        // mDNS error with BLE healthy surfaces warn status and preserves BLE summary.
        let mut mdns_failed = sample_discovery();
        mdns_failed.mdns_ipv4 = 0;
        mdns_failed.mdns_ipv6 = 0;
        mdns_failed.mdns_error = true;
        let mdns_failed_checks = build_checks(&DoctorInputs {
            discovery: &mdns_failed,
            account: AccountCheckInput::Status {
                session_saved: true,
                device_ready: true,
            },
            daemon_exe_found: true,
            daemon_phase: Some(Phase::Connected),
            connected_devices: 1,
            config_ok: true,
            config_clipboard: false,
            sharing_authorized: Ok(false),
        });
        assert_eq!(mdns_failed_checks[0].status, "warn");
        assert!(mdns_failed_checks[0].summary.contains("mDNS 发现服务异常"));
        assert!(mdns_failed_checks[0].summary.contains("BLE 已观测 3 台"));

        assert_eq!(checks[1].status, "ok");
        assert_eq!(checks[2].status, "ok");
        assert!(!checks[2].summary.contains("自启"));
        assert_eq!(checks[3].status, "ok");
        assert_eq!(checks[4].status, "warn");
    }

    #[test]
    fn unavailable_ble_keeps_observations_without_claiming_broken_mdns_is_active() {
        for (interfaces, mdns_error, observed, status) in [
            (0, false, 0, "error"),
            (2, true, 3, "warn"),
            (2, false, 3, "warn"),
        ] {
            let mut discovery = sample_discovery();
            discovery.interfaces = interfaces;
            discovery.mdns_error = mdns_error;
            discovery.mdns_ipv4 = 0;
            discovery.mdns_ipv6 = 0;
            discovery.ble_available = false;
            discovery.ble_scan_mode = None;
            discovery.ble_observed = observed;
            discovery.ble_endpoints = usize::from(observed > 0);
            let checks = build_checks(&DoctorInputs {
                discovery: &discovery,
                account: AccountCheckInput::Status {
                    session_saved: true,
                    device_ready: true,
                },
                daemon_exe_found: true,
                daemon_phase: Some(Phase::Connected),
                connected_devices: 1,
                config_ok: true,
                config_clipboard: false,
                sharing_authorized: Ok(false),
            });
            let network = &checks[0];
            assert_eq!(network.status, status);
            assert!(network.summary.contains("BLE 扫描不可用"));
            assert!(!network.summary.contains("继续使用 mDNS"));
            assert_eq!(
                network
                    .summary
                    .contains("BLE 已观测 3 台，其中 1 台提供同网端点"),
                observed > 0
            );
        }
    }

    #[test]
    fn doctor_checks_report_keyring_errors_and_localized_daemon_phases() {
        let mut discovery = sample_discovery();
        discovery.ble_available = false;
        let checks = build_checks(&DoctorInputs {
            discovery: &discovery,
            account: AccountCheckInput::Error("凭据库未解锁".into()),
            daemon_exe_found: true,
            daemon_phase: Some(Phase::WaitingCredentials),
            connected_devices: 0,
            config_ok: true,
            config_clipboard: true,
            sharing_authorized: Err("凭据库未解锁".into()),
        });
        assert_eq!(checks[0].status, "ok");
        assert!(checks[0].summary.contains("继续使用 mDNS"));
        assert_eq!(checks[1].status, "error");
        assert!(checks[1].summary.contains("凭据库未解锁"));
        assert_eq!(checks[3].status, "warn");
        assert!(!checks[3].summary.contains("WaitingCredentials"));
        assert!(checks[3].summary.contains("账号"));
        assert_eq!(checks[4].status, "error");
        assert!(checks[4].summary.contains("凭据库未解锁"));

        let retry_checks = build_checks(&DoctorInputs {
            discovery: &discovery,
            account: AccountCheckInput::Status {
                session_saved: true,
                device_ready: true,
            },
            daemon_exe_found: true,
            daemon_phase: Some(Phase::Retry),
            connected_devices: 0,
            config_ok: true,
            config_clipboard: false,
            sharing_authorized: Ok(false),
        });
        assert_eq!(retry_checks[3].status, "warn");
        assert!(!retry_checks[3].summary.contains("Retry"));
        assert!(retry_checks[3].summary.contains("重试"));
    }
}
