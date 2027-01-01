# Mira

Mira 是一款非官方的小米跨设备互联命令行工具，支持 Windows 和 Linux。

你可以在局域网内查找互联设备，用小米账号扫码授权，并在电脑上保持连接。剪贴板同步默认关闭，可按需开启。

## 从源码构建

使用 Rust 1.89 或更高版本和系统链接工具。Linux 还需要安装构建依赖。

- Arch / CachyOS 需要 `pkgconf`、`openssl`、`dbus` 和 `wayland`。
- Debian / Ubuntu 需要 `pkg-config`、`libssl-dev`、`libdbus-1-dev` 和 `libwayland-dev`。

在仓库根目录执行以下命令。

```sh
cargo build --release --locked
```

## 登录并自动连接

让手机、平板和电脑接入同一局域网，在终端运行以下命令并用手机扫码。Mira 会准备互联证书，启动后台并设置桌面登录时自启。默认自动连接同一小米账号下兼容 Lyra 的设备，无需设置类型，剪贴板和文件同步保持关闭。只想本次运行时使用 `login --no-autostart`。

**Windows PowerShell**

```powershell
.\target\release\mira.exe login
```

**Linux**

```sh
./target/release/mira login
```

用 `mira daemon status` 查看已连接设备的名称、类型和数量。已经登录的用户可直接运行 `mira daemon start`。CLI 会按旧配置中的 `name` 限制连接范围。使用 `mira autostart status`、`enable`、`disable` 管理 CLI 后台自启。Mira 桌面应用的自启可在桌面端设置中管理。后台剪贴板和文件共享需通过 `mira config authorize` 为当前账号授权，旧配置不会自动获得共享权限。详见[使用手册](docs/usage.md)与[桌面端说明](docs/desktop.md)。

## 许可证

Mira 采用 [MIT 许可证](LICENSE)。
