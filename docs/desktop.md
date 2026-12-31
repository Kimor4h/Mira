# Mira 桌面端（Tauri v2）

Mira 桌面端位于 `apps/desktop/`，使用 **Tauri v2 + React + TypeScript + Tailwind CSS** 构建，与纯命令行版 `crates/mira` 完全解耦。

## 架构与安全设计

- **控制面与后台分离**：桌面端仅负责界面展示与控制，真实连接、待机保活与剪贴板同步继续由独立进程 `mira daemon serve` 承担。关闭桌面窗口后，手机连接与同步不会中断。
- **共享同一套状态**：桌面端与 CLI 共用同一份 `config.toml`、同一套系统凭据库与同一个本地控制通道（Named Pipe / Unix Socket + 令牌）。
- **最小权限边界**：
  - WebView 不开放通用 `fs` / `shell` 权限，仅按白名单调用 Rust 命令与系统目录选择器（`dialog:allow-open`）。
  - 扫码登录在 Rust 层直接转换为二维码矩阵，短期登录链接、会话凭据、私钥与真实剪贴板内容不会暴露给前端。
  - 在首页或设置页切换剪贴板、长文本、图片开关及选择/清除文件共享目录时，会直接写入当前账号共享授权并重启后台即时生效，无需额外弹窗二次确认或再点底部保存按钮；收紧已授权范围时，经服务端校验版本与子集关系后通过 `shrink_consent` 直接更新。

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
