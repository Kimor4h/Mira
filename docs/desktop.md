# Mira 桌面端（Tauri v2）

Mira 桌面端位于 `apps/desktop/`，使用 Tauri v2、React、TypeScript 和 Tailwind CSS 构建。设备连接、保活和同步由随包安装的 `mira daemon serve` 伴生进程处理。

## 连接与退出

- 登录小米账号后，启动 Mira 会自动发现并连接同账号设备。已有连接时会复用。正在扫码、凭据或控制通道状态未知时会跳过自动连接。
- 首页「跨设备互联」显示当前状态，可按状态选择「去登录」「立即连接」或「重新连接」。设备页可扫描局域网并查看发现的设备。设置页「连接与保活」可调整空闲超时。
- 账号页「扫码登录成功后自动连接设备」只影响本次扫码。手动断开后，从托盘恢复窗口或再次打开 Mira 会保留暂停状态。可在首页点「立即连接」，或从托盘选择「立即连接设备」。
- 「关窗托盘」在 Windows 上默认开启，在 Linux 上默认关闭。开启且托盘可用时，关闭主窗口会将 Mira 收到托盘，互联和同步保持在线。关闭此选项或托盘不可用时，关窗会断开连接并退出 Mira。
- 托盘「断开连接」可暂停互联。「退出 Mira」、关窗退出和系统退出请求共用同一套关停流程。Mira 会取消排队的连接和扫码登录，最多等待扫码任务 2 秒，再请求伴生进程停止并检查服务锁。两次尝试后仍无法确认服务锁已释放时（包括权限不足），Mira 会取消退出，重新显示主窗口并提示重试。
- 如果终端正在独立运行 `mira daemon`，请在终端按 `Ctrl+C` 停止，也可点击「重试断开连接」。成功断开、重新连接、发起扫码登录或轮询核验服务锁已释放后，本次退出许可失效，警告自动消失。再次退出失败需重新确认。只有退出失败时，警告条才提供「仍要退出桌面端」。选择后还需点击「确认仅退出桌面端」，此时互联服务可能继续运行并共享剪贴板。
- Windows 结束会话等场景可能直接结束事件循环。此时 Mira 会在退出前尝试断开连接，最多等待 2 秒。

## 桌面自启

「桌面自启」在登录系统时启动 `mira-desktop --minimized`。托盘可用时静默启动，否则直接显示主窗口。普通启动或再次打开应用会显示并聚焦主窗口。已有实例且托盘可用时，再次传入 `--minimized` 会保留窗口当前的显示状态。

- Windows 使用当前用户 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` 下的 `MiraDesktop` 值。
- Linux 使用 `$XDG_CONFIG_HOME/autostart/mira-desktop.desktop`，默认路径为 `~/.config/autostart/mira-desktop.desktop`。
- 启动时，Mira 会尝试将指向同目录伴生程序的旧自启项（Windows 的 `MiraLyraDaemon` 或 Linux 的 `mira-lyra-daemon.desktop`）升级为桌面自启。升级或手动开启时，先写入并核对桌面自启项，再清理同目录旧项。升级失败后，设置页仍将同目录旧项显示为已开启。
- 设置页会检查同目录伴生程序和 `PATH` 各目录中的 `mira`，即使同目录已有伴生程序，也能识别旧自启项。手动开启、关闭自启或退出账号时，会清理匹配的旧项。切换失败时，设置页会重新读取系统自启状态并显示错误。
- 关闭自启与退出账号只移除指向当前桌面应用的 `MiraDesktop` 或 `mira-desktop.desktop`，保留其他安装目录的桌面自启和未匹配的 CLI 自启。

## 剪贴板与文件共享

- 首页「剪贴板内容同步」默认关闭。开启后双向同步短文本。开启「长文本」或「图片同步」会同时开启剪贴板，点击「文件共享」可进入设置页选择接收目录。关闭剪贴板会同时关闭这些扩展并清除共享目录配置。
- 修改同步权限会重载当前连接，设备可能短暂离线并自动重连。已暂停的连接会保持暂停。无法确认旧共享已停止时，首页提供「断开连接」或「重试断开连接」。即使找不到伴生程序也可通过控制通道尝试停止。
- 控制通道状态未知时，可关闭或收紧已开启的共享，恢复后才能扩大授权。当前账号未授权时，开启剪贴板只授权基础短文本，开启扩展只追加本次选择的项目。关闭待授权的扩展项会一并关闭剪贴板和其他待授权共享，避免重新启用历史授权。

## 配置迁移与安全

- 桌面端与 CLI 共用 `config.toml`、系统凭据库与本地控制通道。启动自动连接、手动连接、重连、托盘连接和扫码后连接都会先检查并迁移含 `name` 的旧配置。CLI 仍支持该字段。
- 迁移在配置写锁内重新核对 `name`，尝试停止旧连接并持有服务锁直至原子保存完成。原先未开启剪贴板时只清除 `name`。原先已开启时，同时关闭剪贴板、长文本和图片同步，清空文件共享目录设置。接收目录已删除或未挂载也可撤销旧共享。重新开启共享需再次授权。
- 旧共享停止失败、服务锁被占用或配置解析失败时，保留原配置并跳过连接。首页和设置页会对待迁移的旧共享显示警告。即使连接状态未知，也可以重试断开连接或关闭剪贴板。
- 伴生进程取得服务锁后、开放控制端点前会重新读取配置。若配置在启动期间发生变化，本次启动会中止，请重试连接。
- 即使磁盘显示共享已关闭且控制通道显示离线，从窗口或托盘明确撤销共享时也会请求停止旧服务并核验服务锁。核验成功后，桌面端持有服务锁直至配置、授权和必要的回滚完成，再按原运行状态决定是否重连。关闭共享时若无法确认停服，仍会保存关闭状态并提示重试断开。
- 迁移前，单独保存空闲超时不能将旧共享转为所有同账号设备共享。桌面端会核对设备范围，防止沿用历史授权。
- **权限边界**
  - WebView 不开放通用 `fs` / `shell` 权限，仅按白名单调用 Rust 命令与系统目录选择器（`dialog:allow-open`）。
  - 扫码登录在 Rust 层直接转换为二维码矩阵，短期登录链接、会话凭据、私钥与真实剪贴板内容不会暴露给前端。
  - 共享开关和目录选择即时保存。开启共享时直接授权当前账号，收紧已授权范围时使用 `shrink_consent` 校验子集关系，关闭剪贴板使用 `save_only`。窗口和托盘的配置版本绑定当前账号。取得服务锁后，Mira 会再次核验账号，收紧共享时还会复核原授权。若核验失败，请刷新后重新确认。

## 构建依赖

所有平台均需 **Rust 1.89+** 与 **Node.js 20+**。

- **Windows**：系统自带 WebView2，无需额外安装图形依赖。
- **Arch / CachyOS**：

```sh
sudo pacman -S --needed pkgconf openssl dbus wayland webkit2gtk-4.1 gtk3 libayatana-appindicator librsvg
```

- **Debian / Ubuntu**：

```sh
sudo apt-get install -y pkg-config libssl-dev libdbus-1-dev libwayland-dev \
  libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev librsvg2-dev
```

## 开发与构建

先在仓库根目录构建伴生后台程序 `mira`，再启动或打包桌面端：

```sh
# 1. 构建核心后台程序
cargo build --locked

# 2. 安装前端依赖并启动开发窗口
cd apps/desktop
npm install
npm run tauri dev
```

生产构建（自动随包打入 `mira` sidecar 安装包）：

```sh
# 1. 仓库根目录构建 release 后台程序
cargo build --release --locked

# 2. 构建带内置 mira sidecar 的桌面端安装包
#    Windows 默认产出 NSIS（currentUser）安装包；Linux 默认产出 .deb 与 .rpm
cd apps/desktop
npm ci
npm run tauri:bundle

# 3.（可选，Windows）额外生成免安装便携版 .zip（含 mira-desktop.exe 与 mira.exe）
npm run tauri:portable
```

- **Windows（NSIS / 便携版）**：NSIS 安装包采用当前用户安装（无需管理员权限），与 `mira.exe` 一并安装在应用目录中，安装/卸载程序均使用 Mira 图标与向导横幅；覆盖升级与卸载前会自动尝试执行 `mira.exe daemon stop` 释放后台进程占用，确认并完成正式卸载后才会清理命令与当前安装目录匹配的两种自启项。便携版 `.zip` 解压即可直接运行 `mira-desktop.exe`。
- **Linux（`.deb` / `.rpm`）**：`mira-desktop` 与 `mira` 均安装至 `/usr/bin/`，登录系统时通过桌面自启项启动 `mira-desktop`。
- **独立运行**：若直接运行未打包的裸二进制（`npm run tauri build`），请将 `mira`（Windows 为 `mira.exe`）与桌面端放在同一目录，或将其加入系统 `PATH`。

## 发布流程

推送 `v*` 标签（如 `v0.1.0`）会触发 `.github/workflows/release.yml`：

1. 升级版本号并同步 lockfile：

```sh
node scripts/bump-version.mjs 0.1.0
cargo check --workspace
cargo check --manifest-path apps/desktop/src-tauri/Cargo.toml
node scripts/verify-version.mjs
```

2. 提交并推送 `v0.1.0` 标签后，CI 会自动构建 Windows（NSIS 安装包、便携版 `.zip` 与 CLI `.zip`）与 Linux（`.deb`、`.rpm` 与 CLI `.tar.gz`），校验包内 sidecar，生成 `SHA256SUMS.txt` 与构建溯源证明，并创建 **Draft GitHub Release** 供人工核对后发布。也可以通过 GitHub Actions 的 `workflow_dispatch` 触发不发布 Release 的演练构建。

## Linux / Wayland / Niri 说明

- 托盘监控线程在启动时及运行期间定期通过 D-Bus 查询 `org.kde.StatusNotifierWatcher` 的 `IsStatusNotifierHostRegistered`。无法确认托盘宿主已注册或托盘创建失败时，即使带有 `--minimized` 也会显示主窗口，关窗时会断开连接并退出。托盘宿主在运行期间消失时，Mira 会恢复隐藏的主窗口并更新设置页。
- **WebKitGTK 渲染回退**：在部分 NVIDIA / Mesa + Wayland 组合下若遇到 WebView 窗口白屏或闪烁，可尝试以如下环境变量启动：

```sh
WEBKIT_DISABLE_DMABUF_RENDERER=1 ./mira-desktop
```
