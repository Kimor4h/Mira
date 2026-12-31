# Mira 桌面端（Tauri v2）

Mira 桌面端位于 `apps/desktop/`，使用 **Tauri v2 + React + TypeScript + Tailwind CSS** 构建，与纯命令行版 `crates/mira` 完全解耦。

## 自动互联与剪贴板

- 已登录小米账号时，启动 Mira 桌面程序会检查后台，已运行时直接复用，已停止时自动启动。默认搜索同账号设备，「仅指定设备」显示保存的目标名称。正在扫码、凭据或控制通道状态未知时跳过自动启动。
- 从托盘重新显示窗口或再次唤起已运行的桌面程序时，保留当前连接状态。手动断开后，可在首页或托盘立即连接。
- 账号页的「扫码签发证书后自动启动后台」只决定本次扫码成功后的行为。设置页的「桌面自启」决定登录操作系统时是否直接启动互联后台，独立于桌面程序启动时的检查。
- 首页「跨设备互联」卡片显示连接状态和模式，已移除后台总开关。连接暂停时可点「立即连接」，运行时可点「重新连接」。托盘提供「开启剪贴板同步」或「关闭剪贴板同步」，下方是「断开后台连接」或「立即连接设备」。
- 首页「剪贴板内容同步」默认关闭，设备互联可独立运行。开启后双向同步短文本。开启「长文本」或「图片同步」会同时开启剪贴板，点击「文件共享」可进入设置页选择接收目录。关闭剪贴板会同时关闭这些扩展并清除共享目录配置。
- 修改同步权限会安全重载正在运行的后台，设备可能短暂离线并自动重连。已暂停的连接会保持暂停。无法确认旧后台已停止共享时，首页提供「停止后台」或「重试停止后台」。即使找不到伴生程序也可通过控制通道尝试停止。账号页可直接断开连接，再扫码或刷新证书。
- 控制通道状态未知时，可关闭或收紧已开启的共享，恢复后才能扩大授权。当前账号未授权时，开启剪贴板只授权基础短文本，开启扩展只追加本次选择的项目。修改目标设备后请先保存目标，再开启共享。

## 架构与安全设计

- **控制面与后台分离**：桌面端仅负责界面展示与控制，真实连接、待机保活与剪贴板同步继续由独立进程 `mira daemon serve` 承担。关闭桌面窗口后，手机连接与同步不会中断。
- **共享同一套状态**：桌面端与 CLI 共用同一份 `config.toml`、同一套系统凭据库与同一个本地控制通道（Named Pipe / Unix Socket + 令牌）。
- **最小权限边界**：
  - WebView 不开放通用 `fs` / `shell` 权限，仅按白名单调用 Rust 命令与系统目录选择器（`dialog:allow-open`）。
  - 扫码登录在 Rust 层直接转换为二维码矩阵，短期登录链接、会话凭据、私钥与真实剪贴板内容不会暴露给前端。
  - 共享开关和目录选择即时保存。开启共享时直接授权当前账号，收紧已授权范围时使用 `shrink_consent` 校验子集关系，关闭剪贴板使用 `save_only`。Rust 在配置锁内校验版本、保存配置并处理授权失败与隐私回滚。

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

- **Windows（NSIS / 便携版）**：NSIS 安装包采用当前用户安装（无需管理员权限），与 `mira.exe` 一并安装在应用目录中，安装/卸载程序均使用 Mira 图标与向导横幅；覆盖升级与卸载前会自动尝试执行 `mira.exe daemon stop` 释放后台进程占用，正式卸载时仅清理指向当前安装目录的自启项。便携版 `.zip` 解压即可直接运行 `mira-desktop.exe`。
- **Linux（`.deb` / `.rpm`）**：`mira-desktop` 与 `mira` 均安装至 `/usr/bin/`，桌面端自启与终端 CLI 共用同一稳定路径。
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

- **窗口关闭行为**：在未运行状态栏托盘（StatusNotifierItem / Waybar）的 Niri 环境下，建议保持「关闭窗口时最小化到系统托盘」关闭（Linux 默认关闭）。即使关闭桌面窗口，后台 `mira` 进程仍会继续保持连接。
- **WebKitGTK 渲染回退**：在部分 NVIDIA / Mesa + Wayland 组合下若遇到 WebView 窗口白屏或闪烁，可尝试以如下环境变量启动：

```sh
WEBKIT_DISABLE_DMABUF_RENDERER=1 ./mira-desktop
```
