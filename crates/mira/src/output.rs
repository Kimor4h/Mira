use crate::cli::{Cli, Command};
use mira::Report;
use qrcode::{QrCode, render::unicode::Dense1x2};
use std::{
    io::{self, Write},
    time::Duration,
};

pub(super) fn device_label(code: u8) -> String {
    match code {
        1 => "手机".into(),
        2 => "平板".into(),
        n => format!("类型 {n}"),
    }
}

pub(super) fn display(mut out: impl Write, cli: &Cli, report: &Report) -> io::Result<()> {
    if cli.json {
        match cli.command {
            Command::Devices { .. } => serde_json::to_writer(&mut out, &report.devices)?,
            Command::Doctor => serde_json::to_writer(&mut out, report)?,
            _ => unreachable!("discovery commands only"),
        }
        return writeln!(out);
    }
    if matches!(cli.command, Command::Doctor) {
        writeln!(out, "局域网发现诊断 · {} 秒", cli.seconds())?;
        writeln!(
            out,
            "非回环网络接口 {}  |  本机服务 {}  |  未解析 {}",
            report.interfaces, report.local, report.unresolved
        )?;
        if report.mdns_error {
            writeln!(
                out,
                "mDNS 发现服务异常或状态查询失败（IPv4 {}  |  IPv6 {}）",
                report.mdns_ipv4, report.mdns_ipv6
            )?;
        } else {
            writeln!(
                out,
                "已加入 mDNS 组播的接口数  IPv4 {}  |  IPv6 {}",
                report.mdns_ipv4, report.mdns_ipv6
            )?;
        }
        let ble_state = if !report.ble_available {
            "不可用"
        } else if report.ble_extended == Some(false) {
            "可用（不支持 BLE 5.0 扩展广播）"
        } else if report.ble_scan_mode == Some(mira::BleScanMode::Legacy) {
            "可用（当前回退传统扫描）"
        } else {
            "可用"
        };
        writeln!(
            out,
            "BLE 扫描 {ble_state}  |  观测设备 {}  |  同网端点 {}",
            report.ble_observed, report.ble_endpoints
        )?;
        writeln!(
            out,
            "广播格式异常 {}  |  缺少地址或端口 {}",
            report.invalid, report.missing_endpoint
        )?;
    }
    if report.devices.is_empty() {
        writeln!(out, "未发现可用的远端设备。{}", report.hint())?;
    } else {
        writeln!(
            out,
            "发现 {} 台设备（未验证登录或连接状态）",
            report.devices.len()
        )?;
        for (i, device) in report.devices.iter().enumerate() {
            let name = device.name.as_deref().unwrap_or("未公开名称");
            let kind = device_label(device.device_type);
            writeln!(out, "  {}. {} · {}", i + 1, name, kind)?;
        }
    }
    Ok(())
}

pub(super) fn qr_image(url: &str) -> io::Result<String> {
    let code = QrCode::new(url).map_err(|_| io::Error::other("无法生成登录二维码"))?;
    Ok(code
        .render::<Dense1x2>()
        .module_dimensions(1, 1)
        .dark_color(Dense1x2::Light)
        .light_color(Dense1x2::Dark)
        .build())
}

pub(super) fn show_qr(url: &str, lifetime: Duration) -> io::Result<()> {
    let image = qr_image(url)?;
    let mut out = io::stderr().lock();
    writeln!(
        out,
        "请用小米手机扫一扫并确认登录，等待约 {} 秒。按 Ctrl+C 取消。",
        lifetime.as_secs()
    )?;
    writeln!(
        out,
        "请勿分享二维码。若换行，请将终端加宽到至少 {} 列。",
        image.lines().next().unwrap_or_default().chars().count() + 1
    )?;
    for row in image.lines() {
        writeln!(out, "\x1b[97;40m{row}\x1b[0m")?;
    }
    out.flush()
}

pub(super) fn account_result(
    mut out: impl Write,
    json: bool,
    present: bool,
    action: &Command,
) -> io::Result<()> {
    if json {
        return writeln!(out, "{}", serde_json::json!({"session_saved": present}));
    }
    let message = match action {
        Command::Login {
            no_daemon: true, ..
        } => "小米账号授权成功，互联证书已就绪。",
        Command::Login { .. } => "小米账号授权成功，互联证书已就绪，后台已启动。",
        Command::Logout => "Mira 本地会话、设备密钥和证书已清除。",
        _ if present => "Mira 已保存本地会话，尚未联网验证有效性。",
        _ => "Mira 暂无本地会话。运行 mira login 扫码登录。",
    };
    writeln!(out, "{message}")
}

pub(super) fn print_daemon_event(
    mut out: impl Write,
    event: mira::service::Event,
    json: bool,
) -> io::Result<()> {
    use mira::service::{Event, Reason};
    if json {
        serde_json::to_writer(&mut out, &event)?;
        writeln!(out)?;
    } else {
        match event {
            Event::Online { devices } => {
                for device in devices {
                    writeln!(
                        out,
                        "  {} · {} · 已连接",
                        device.name.as_deref().unwrap_or("未公开名称"),
                        device_label(device.device_type)
                    )?;
                }
            }
            Event::PreparingCredentials => writeln!(out, "等待凭据库或证书服务就绪。")?,
            Event::Sharing { enabled } => {
                writeln!(out, "后台共享{}", if enabled { "已授权" } else { "未授权" })?
            }
            Event::Searching => writeln!(out, "正在查找设备，按 Ctrl+C 停止。")?,
            Event::Connecting => writeln!(out, "已发现设备，正在验证身份。")?,
            Event::Connected => writeln!(out, "双向认证成功，正在保持连接。")?,
            Event::ClipboardInboxFull => {
                writeln!(out, "文件接收目录已满，请先移走或清理 Mira- 子目录。")?
            }
            Event::ClipboardFileOffered => writeln!(out, "已通知设备有剪贴板文件，等待请求。")?,
            Event::ClipboardFileFetching => writeln!(out, "正在向设备请求剪贴板文件。")?,
            Event::ClipboardFileSent { bytes } => {
                writeln!(out, "设备已确认收到剪贴板文件（{bytes} 字节）。")?
            }
            Event::ClipboardFileReceived { bytes } => {
                writeln!(out, "已保存文件并更新剪贴板（{bytes} 字节）。")?
            }
            Event::ClipboardImageOffered => writeln!(out, "已通知设备有剪贴板图片，等待请求。")?,
            Event::ClipboardImageFetching => writeln!(out, "正在向设备请求剪贴板图片。")?,
            Event::ClipboardImageSent { bytes } => {
                writeln!(out, "已发送剪贴板图片（{bytes} 字节）。")?
            }
            Event::ClipboardImageReceived { bytes } => {
                writeln!(out, "已接收剪贴板图片（{bytes} 字节）。")?
            }
            Event::ClipboardOffered { bytes } => {
                writeln!(out, "已通知设备有长文本（{bytes} 字节），等待设备请求。")?
            }
            Event::ClipboardFetching => writeln!(out, "正在向设备请求剪贴板纯文本。")?,
            Event::ClipboardExpired => {
                writeln!(out, "设备未在 60 秒内请求剪贴板内容，本次通知已过期。")?
            }
            Event::ClipboardSent { bytes } => writeln!(out, "已发送剪贴板文本（{bytes} 字节）。")?,
            Event::ClipboardReceived { bytes } => {
                writeln!(out, "已接收剪贴板文本并更新本机剪贴板（{bytes} 字节）。")?
            }
            Event::ClipboardUnsupported => writeln!(out, "剪贴板格式或长度不受支持，已跳过。")?,
            Event::ClipboardRequestRejected { issue } => writeln!(
                out,
                "已拒绝未通过验证的剪贴板请求（{}），仍在原通知期限内等待有效请求。",
                issue.reason
            )?,
            Event::ClipboardFailed { issue } => writeln!(
                out,
                "剪贴板同步失败：{} / {} / {}。",
                issue.direction, issue.stage, issue.reason
            )?,
            Event::ClipboardCancelled { issue } => writeln!(
                out,
                "剪贴板任务取消：{} / {} / {}。",
                issue.direction, issue.stage, issue.reason
            )?,
            Event::Connections { count } => writeln!(out, "当前已连接 {count} 台设备。")?,
            Event::Stopped => writeln!(out, "已达到运行时限，连接已关闭。")?,
            Event::Retry { reason, delay_secs } => {
                let cause = match reason {
                    Reason::NotFound => "未发现指定设备",
                    Reason::Discovery => "设备发现失败",
                    Reason::Handshake => "无法连接或认证失败",
                    Reason::Disconnected => "连接中断",
                    Reason::IdleTimeout => "连接空闲超时",
                    Reason::Credentials => "无法读取账号凭据",
                };
                writeln!(out, "{cause}，{delay_secs} 秒后重试。")?;
            }
        }
    }
    out.flush()
}

pub(super) fn connection(
    mut out: impl Write,
    json: bool,
    hold: u64,
    report: mira::lyra::ConnectionReport,
) -> io::Result<()> {
    if json {
        serde_json::to_writer(&mut out, &report)?;
        return writeln!(out);
    }
    writeln!(
        out,
        "设备双向认证通过，已确认加密连接。观察 {hold} 秒，响应 {} 次心跳，测试连接已关闭。",
        report.heartbeats
    )
}

pub(super) fn certificate(
    mut out: impl Write,
    json: bool,
    result: mira::account::cert::Status,
) -> io::Result<()> {
    if json {
        serde_json::to_writer(&mut out, &result)?;
        return writeln!(out);
    }
    if !result.session_saved {
        return writeln!(out, "请先运行 mira login。");
    }
    if result.account_checked {
        writeln!(
            out,
            "已通过当前会话获取小米账号证书，公钥及有效期检查通过。"
        )?;
    }
    if result.device_ready {
        let source = if result.enrolled_now {
            "已签发并保存"
        } else {
            "已从本地读取"
        };
        writeln!(out, "设备证书{source}，签名与密钥匹配。尚未验证设备连接。")?;
    } else {
        writeln!(
            out,
            "尚无有效的本地设备证书，可运行 mira cert enroll 申请。"
        )?;
    }
    Ok(())
}

pub(super) fn watch_update(
    mut out: impl Write,
    cli: &Cli,
    devices: &[mira::Device],
) -> io::Result<()> {
    if devices.is_empty() && !cli.json {
        writeln!(out, "当前设备列表已清空。")?;
    } else {
        display(
            &mut out,
            cli,
            &Report {
                devices: devices.to_vec(),
                ..Report::default()
            },
        )?;
    }
    out.flush()
}
