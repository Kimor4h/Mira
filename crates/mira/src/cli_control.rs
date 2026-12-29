//! CLI subcommands and output formatting backed by `mira::control`.
use clap::Subcommand;
use mira::control::{self, Config, Phase, autostart, config_path};
use std::io::{self, Write};

#[derive(Subcommand, Clone, Copy)]
pub enum AutostartAction {
    /// 注册当前可执行文件
    Enable,
    /// 移除 Mira 桌面自启项
    Disable,
    /// 检查自启项是否指向当前可执行文件
    Status,
}

#[derive(Subcommand)]
pub enum ConfigAction {
    /// 为当前账号授权配置中的共享范围（请先停止后台）
    Authorize,
    /// 创建 config.toml，之后可直接编辑
    Init {
        #[arg(long)]
        name: Option<String>,
        #[arg(long, default_value_t = crate::options::DEFAULT_IDLE, value_parser = crate::options::idle_parser())]
        idle_timeout: u64,
        /// 配置后台同步短文本，需另运行 config authorize
        #[arg(long)]
        clipboard: bool,
        #[command(flatten)]
        sharing: crate::options::Sharing,
    },
}

#[derive(Subcommand, Copy, Clone)]
pub enum DaemonAction {
    /// 启动后台连接，无配置时自动发现同账号设备
    Start,
    /// 查询后台连接阶段
    Status,
    /// 请求后台进程退出
    Stop,
    /// 重新读取配置并重启后台进程
    Restart,
    #[command(hide = true)]
    Serve,
}

pub fn run_autostart(action: AutostartAction, json: bool, mut out: impl Write) -> io::Result<()> {
    if !matches!(action, AutostartAction::Status) {
        autostart::configure(matches!(action, AutostartAction::Enable))?;
    }
    let enabled = autostart::status()?;
    if json {
        writeln!(out, "{}", serde_json::json!({"enabled": enabled}))
    } else {
        writeln!(
            out,
            "当前程序的桌面登录自启{}",
            if enabled { "已注册" } else { "未注册" }
        )
    }
}

pub fn run_config(action: &ConfigAction, json: bool, mut out: impl Write) -> io::Result<()> {
    let ConfigAction::Init {
        name,
        idle_timeout,
        clipboard,
        sharing,
    } = action
    else {
        control::authorize_current_config()?;
        return if json {
            writeln!(out, "{{\"authorized\":true}}")
        } else {
            writeln!(out, "已为当前账号授权本次配置的共享范围。")
        };
    };
    let path = config_path()?;
    Config {
        name: name.clone(),
        idle_timeout: *idle_timeout,
        clipboard: *clipboard,
        long_text: sharing.long_text,
        images: sharing.images,
        files: sharing.files.clone(),
    }
    .create(&path)?;
    if json {
        writeln!(out, "{{\"created\":true}}")
    } else {
        writeln!(out, "已创建 {}", path.display())?;
        if *clipboard {
            writeln!(out, "核对共享范围后，请运行 mira config authorize。")?;
        }
        Ok(())
    }
}

pub fn run_daemon(action: DaemonAction, json: bool, mut out: impl Write) -> io::Result<()> {
    let mut status = match action {
        DaemonAction::Serve => return control::serve(),
        DaemonAction::Status => control::status()?,
        DaemonAction::Stop => control::stop()?,
        DaemonAction::Start => control::start()?,
        DaemonAction::Restart => control::restart()?,
    };
    if !matches!(action, DaemonAction::Status) {
        status.devices.clear();
    }
    if json {
        serde_json::to_writer(&mut out, &status)?;
        writeln!(out)
    } else {
        let phase = match status.state {
            Phase::Starting => "正在准备凭据",
            Phase::WaitingCredentials => "等待凭据库或证书服务恢复",
            Phase::Searching => "搜索设备",
            Phase::Connecting => "正在认证",
            Phase::Connected => "已连接",
            Phase::Retry => "等待重试",
            Phase::Stopping => "正在停止",
            Phase::Stopped => "未运行",
        };
        writeln!(
            out,
            "后台：{phase}；已连接 {} 台；剪贴板同步：{}{}",
            status.connected_devices,
            if status.sharing_pending {
                "关闭（请核对配置，停止后台后运行 mira config authorize）"
            } else if status.images && status.long_text {
                "启用（含实验性长文本和图片）"
            } else if status.images {
                "启用（含实验性图片）"
            } else if status.long_text {
                "启用（含实验性长文本）"
            } else if status.clipboard {
                "启用"
            } else {
                "关闭"
            },
            if status.files {
                "，含实验性文件收发"
            } else {
                ""
            }
        )?;
        for device in &status.devices {
            writeln!(
                out,
                "  {} · {} · 已连接",
                device.name.as_deref().unwrap_or("未公开名称"),
                crate::output::device_label(device.device_type)
            )?;
        }
        Ok(())
    }
}
