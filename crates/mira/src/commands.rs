use crate::{
    cli::{CertCommand, Cli, Command},
    cli_control,
    output::{self, account_result, display, print_daemon_event, show_qr},
};
use mira::{account, control};
use std::{
    io::{self, IsTerminal, Write},
    time::Duration,
};

// Called only after the new session has been saved. An explicit opt-out
// must survive any subsequent enrollment or startup failure.
fn finish_login(
    no_daemon: bool,
    no_autostart: bool,
    configure: impl Fn(bool) -> io::Result<()>,
    enroll: impl FnOnce() -> io::Result<()>,
    start: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let set_autostart = |enabled| {
        configure(enabled)
            .map_err(|e| io::Error::other(format!("登录成功，更新桌面自启设置失败。{e}")))
    };
    let enable = !no_daemon && !no_autostart;
    if !enable {
        set_autostart(false)?;
    }
    enroll().map_err(|e| io::Error::other(format!("已保存登录会话，证书申请失败。{e}")))?;
    if !no_daemon {
        start().map_err(|e| io::Error::other(format!("登录成功，后台启动失败。{e}")))?;
    }
    if enable {
        set_autostart(true)?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "commands_tests.rs"]
mod tests;

pub(super) fn execute(cli: &Cli, mut out: impl Write) -> io::Result<()> {
    use mira::service;
    let _guard = match cli.command {
        Command::Login { .. }
        | Command::Logout
        | Command::Connect { .. }
        | Command::Cert {
            action: CertCommand::Enroll,
        } => Some(service::guard()?),
        _ => None,
    };
    match cli.command {
        Command::Autostart { action } => return cli_control::run_autostart(action, cli.json, out),
        Command::Config { ref action } => return cli_control::run_config(action, cli.json, out),
        Command::Daemon {
            action: Some(action),
            ..
        } => return cli_control::run_daemon(action, cli.json, out),
        Command::Daemon {
            action: None,
            ref name,
            idle_timeout,
            clipboard,
            ref sharing,
        } => {
            if clipboard && !cli.json {
                eprintln!(
                    "本次剪贴板共享范围为{}",
                    if name.is_some() {
                        "指定名称的同账号设备"
                    } else {
                        "所有已连接的同账号设备"
                    }
                );
            }
            return service::run(
                name.as_deref(),
                cli.timeout.map(Duration::from_secs),
                Duration::from_secs(idle_timeout),
                sharing.clone().into_options(clipboard),
                |event| print_daemon_event(&mut out, event, cli.json),
            );
        }
        Command::Login {
            no_daemon,
            no_autostart,
        } => {
            if !io::stderr().is_terminal() {
                return Err(io::Error::other(
                    "请在交互式终端运行 mira login，勿重定向二维码输出",
                ));
            }
            account::login(cli.timeout.map(Duration::from_secs), show_qr)?;
            finish_login(
                no_daemon,
                no_autostart,
                control::autostart::configure,
                || account::cert::certificates(account::cert::Action::Enroll).map(|_| ()),
                || {
                    drop(_guard);
                    control::start().map(|_| ())
                },
            )?;
            return account_result(out, cli.json, true, &cli.command);
        }
        Command::Status => {
            return account_result(out, cli.json, account::has_session()?, &cli.command);
        }
        Command::Logout => {
            account::logout()?;
            control::autostart::configure(false)?;
            return account_result(out, cli.json, false, &cli.command);
        }
        Command::Connect { ref name, hold } => {
            let search = cli.timeout.unwrap_or(30);
            if !cli.json {
                eprintln!("正在查找设备（最多 {search} 秒），随后验证设备证书并建立加密连接。");
            }
            let report = mira::lyra::connect_target(
                name.as_deref().into(),
                Duration::from_secs(search),
                Duration::from_secs(hold),
            )?;
            return output::connection(out, cli.json, hold, report);
        }
        Command::Cert { action } => {
            use account::cert::{Action, certificates};
            let result = certificates(match action {
                CertCommand::Status => Action::Status,
                CertCommand::Check => Action::Check,
                CertCommand::Enroll => Action::Enroll,
            })?;
            return output::certificate(out, cli.json, result);
        }
        Command::Devices { .. } | Command::Doctor => {}
    }
    let timeout = Duration::from_secs(cli.seconds());
    if !cli.watching() {
        return display(out, cli, &mira::discover(timeout)?);
    }
    if !cli.json {
        eprintln!(
            "正在监听小米互联广播，最长 {} 秒。按 Ctrl+C 停止。",
            cli.seconds()
        );
    }
    let mut emitted = false;
    let report = mira::watch(timeout, |devices| {
        emitted = true;
        output::watch_update(&mut out, cli, devices)
    })?;
    if !emitted {
        display(out, cli, &report)?;
    }
    Ok(())
}
