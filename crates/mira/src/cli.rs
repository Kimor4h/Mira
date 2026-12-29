use crate::cli_control;
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(version, about = "Mira · 小米跨设备互联工具")]
pub(super) struct Cli {
    #[command(subcommand)]
    pub(super) command: Command,
    /// 秒数（1–600）。搜索默认 5，监听 600，connect 搜索 30，扫码最多 300，daemon 默认不限时
    #[arg(long, global = true, value_parser = clap::value_parser!(u64).range(1..=600))]
    pub(super) timeout: Option<u64>,
    /// 输出 JSON，便于脚本处理
    #[arg(long, global = true)]
    pub(super) json: bool,
}

#[derive(Subcommand)]
pub(super) enum Command {
    /// 列出本次发现的其他小米互联设备
    Devices {
        /// 设备列表变化时立即输出，可按 Ctrl+C 停止
        #[arg(long)]
        watch: bool,
    },
    /// 检查网卡与 mDNS 广播解析结果
    Doctor,
    /// 扫码授权，自动申请证书、启动后台并设置桌面登录时自启
    Login {
        /// 仅授权并准备证书，关闭桌面自启且不启动后台
        #[arg(long)]
        no_daemon: bool,
        /// 仅启动本次后台，不在桌面登录时自启
        #[arg(long, conflicts_with = "no_daemon")]
        no_autostart: bool,
    },
    /// 管理当前用户的桌面登录自启，不改变正在运行的服务
    Autostart {
        #[command(subcommand)]
        action: cli_control::AutostartAction,
    },
    /// 检查 Mira 本地会话，不联网验证
    Status,
    /// 清除 Mira 的本地会话、设备密钥和证书
    Logout,
    /// 验证首台通过认证的同账号设备，建立短时加密连接，不同步数据
    Connect {
        /// 可选，仅测试指定广播全名的设备
        #[arg(long, value_parser = clap::builder::NonEmptyStringValueParser::new())]
        name: Option<String>,
        /// 确认连接后继续响应心跳的秒数
        #[arg(long,default_value_t=5,value_parser=clap::value_parser!(u64).range(1..=300))]
        hold: u64,
    },
    /// 创建后台配置或授权当前账号的共享范围
    Config {
        #[command(subcommand)]
        action: cli_control::ConfigAction,
    },
    /// 前台自动连接同账号设备，或管理当前用户的后台进程
    #[command(args_conflicts_with_subcommands = true, subcommand_negates_reqs = true)]
    Daemon {
        #[command(subcommand)]
        action: Option<cli_control::DaemonAction>,
        /// 可选，仅连接指定广播全名的设备
        #[arg(long, value_parser = clap::builder::NonEmptyStringValueParser::new())]
        name: Option<String>,
        /// 连续多少秒未收到设备消息时重连
        #[arg(long, default_value_t = crate::options::DEFAULT_IDLE, value_parser = crate::options::idle_parser())]
        idle_timeout: u64,
        /// 显式启用本地剪贴板的短文本双向同步（3072 字节以内）
        #[arg(long)]
        clipboard: bool,
        #[command(flatten)]
        sharing: crate::options::Sharing,
    },
    /// 检查或申请 Mira 的互联证书
    Cert {
        #[command(subcommand)]
        action: CertCommand,
    },
}

#[derive(Subcommand, Clone, Copy)]
pub(super) enum CertCommand {
    /// 离线检查设备证书和密钥
    Status,
    /// 联网获取账号证书，不登记设备
    Check,
    /// 为当前账号申请设备证书，有效时直接复用
    Enroll,
}

impl Cli {
    pub(super) fn watching(&self) -> bool {
        matches!(self.command, Command::Devices { watch: true })
    }

    pub(super) fn seconds(&self) -> u64 {
        self.timeout
            .unwrap_or(if self.watching() { 600 } else { 5 })
    }
}

pub fn parse() -> Cli {
    let cli = Cli::parse();
    if cli.timeout.is_some()
        && matches!(
            cli.command,
            Command::Status
                | Command::Autostart { .. }
                | Command::Logout
                | Command::Cert { .. }
                | Command::Config { .. }
                | Command::Daemon {
                    action: Some(_),
                    ..
                }
        )
    {
        use clap::CommandFactory;
        Cli::command()
            .error(
                clap::error::ErrorKind::ArgumentConflict,
                "此命令不接受 --timeout",
            )
            .exit();
    }
    cli
}
