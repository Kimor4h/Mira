# Mira 使用手册

先按 [README](../README.md) 构建程序。下文以 `mira` 代指 Windows 下的 `.\target\release\mira.exe` 或 Linux 下的 `./target/release/mira`。使用 `mira --help` 查看命令列表。

## 首次连接

让手机、平板和电脑接入同一局域网，并在要连接的设备上开启设备互联。在自己的交互式终端运行以下命令，用手机扫码，核对请求后确认。

```sh
mira login
mira daemon status
```

登录成功后，Mira 会自动准备互联证书并启动后台。设备暂时离线也可以登录，后台会持续发现局域网内提供 Lyra 服务的设备，并发验证证书和账号。优先尝试新设备，重试时按到期顺序排队。每台设备独立保持连接，断线时单独重试。自动模式最多同时认证 4 台、保持 16 台连接。用 `mira daemon status` 查看在线设备，`--json` 中的 `connected_devices` 是已连接数量，非空时 `devices` 列出名称和类型。名称来自广播，不代表已验证的身份。后台已启动时再次执行 `mira daemon start` 只返回当前状态。

默认执行 `mira login` 会注册当前用户的 CLI 自启，在登录桌面时执行 `mira daemon start`。Windows 使用 Run 项 `MiraLyraDaemon`，Linux 使用 XDG 自启文件 `mira-lyra-daemon.desktop`。请把可执行文件放在固定位置。`mira login --no-autostart` 只启动本次后台，`mira login --no-daemon` 只准备会话和证书。两个选项都会移除 CLI 自启项。

[桌面端](desktop.md) 的「桌面自启」运行 `mira-desktop --minimized`，对应 Windows 的 `MiraDesktop` 或 Linux 的 `mira-desktop.desktop`。桌面端会尝试将指向同目录伴生程序的旧 CLI 自启项升级为桌面自启。通过 `PATH` 找到的旧 CLI 自启项也会显示为已启用。手动切换桌面自启或在桌面端退出账号时，会清理指向同目录或 `PATH` 各目录中任一 `mira` 的旧自启项。

下列命令仅管理当前用户的 CLI 自启项，当前进程的运行状态和桌面端自启由各自的入口控制。

```sh
mira autostart status
mira autostart enable
mira autostart disable
```

`status --json` 返回的 `enabled` 表示自启项是否匹配当前程序。移动程序后可再次执行 `enable` 更新路径。系统或桌面环境仍可能阻止执行。重新运行默认的 `mira login` 会再次注册自启。

会话和设备私钥保存在系统凭据库中。Linux 用户需要先解锁桌面会话中的 Secret Service。用 `mira status` 和 `mira cert status` 检查本地会话和证书，使用 `mira cert check` 联网核验。后台显示 `waiting_credentials` 时正在等待凭据库或证书服务，临时故障会自动重试。缺少登录会话或本地凭据损坏时需重新登录。后台复用有效证书，按到期时间独立续期。续期失败时原证书在有效期内仍可使用。不要分享登录二维码、账号凭据或包含私人设备名称的输出。

## 已登录的用户与后台配置

已有会话可以直接执行 `mira daemon start`，无需再次扫码。没有配置文件时默认自动连接，并关闭所有同步功能。要自定义设置，用 `mira config init` 创建配置，已有文件不会被覆盖。

- Windows 使用 `%APPDATA%\Mira\config.toml`。
- Linux 使用 `$XDG_CONFIG_HOME/mira/config.toml`，默认在 `~/.config/mira/config.toml`。

**CLI 常驻模式按 `config.toml` 中的 `name` 限制连接范围。** 如需自动连接所有同账号设备，先检查剪贴板和文件共享权限，再删除整行 `name = "..."`，运行 `mira daemon restart`。不要将名称设为空字符串。要仅连接指定设备，可用 `mira devices` 查询广播全名，在配置中填写 `name`，或首次创建时执行 `mira config init --name "设备广播全名"`。

桌面端与 CLI 共用此配置。桌面端在启动、手动连接或扫码后连接时会迁移 `name`，改用同账号自动发现。原先启用剪贴板时会一并关闭共享并清空接收目录设置，需重新授权。若无法确认旧共享已停止，会保留原配置并跳过连接。

## 前台运行与诊断

同一用户只能运行一个常驻进程。重新登录、前台运行、手动申请证书、短时测试或退出账号前，先执行 `mira daemon stop` 或按 `Ctrl+C` 停止前台进程。停止后台会保留自启设置。

```sh
mira daemon
mira daemon --name "设备广播全名"
```

以上为两种可选的前台启动方式。前台只使用命令行参数。用 `mira connect` 短时测试首台认证成功的设备，或用 `mira connect --name "设备广播全名"` 测试指定设备，测试结束自动退出。指定名称时会等待搜索窗口结束以检查同名冲突，发现多个匹配项时请先修改设备名称。按名称常驻时，进程内重连会核对首次认证的公钥，重启后重新选择。

查找设备无需登录。`mira devices --watch` 可以观察设备变化。找不到设备时，唤醒对应的手机或平板，确认两端处于同一局域网且未开启访客隔离，再运行 `mira doctor --timeout 15` 检查网络。

`mira devices` 会分别标注手机和平板。JSON 中的 `device_type` 为 `1` 时表示手机，`2` 表示平板。其他类型显示数字编号。所有提供有效局域网端点的设备都会进入连接候选列表，无需配置类型。实际连接取决于对端是否支持相同的 Lyra 握手与服务。Mira 检查广播、握手与证书声明的设备类型是否一致，并验证对端属于当前账号。

## 剪贴板同步

同步需要桌面会话，默认关闭。自动模式下，启用的同步权限适用于所有已连接的同账号设备。若只想与某一台设备共享，请指定广播名称。从手机或平板复制到电脑的文字可能继续同步给其他已连接设备。

**升级后请重新确认后台共享授权。** 旧授权不会自动扩展到更多设备。后台配置需设置 `clipboard = true`。首次创建配置可以使用 `mira config init --clipboard`。请先核对配置中的设备名称、共享类型和文件目录，再执行以下命令授权给当前账号。

```sh
mira daemon stop
mira config authorize
mira daemon start
```

授权随当前账号的设备身份保存在凭据库中。旧配置、切换账号、退出后重新登录或修改共享范围时，若没有匹配的授权，设备仍可连接，所有后台同步保持关闭。`mira daemon status --json` 会显示 `sharing_pending: true`。仅修改空闲超时无需重新授权。修改配置后请重启后台。

前台手动添加 `--clipboard` 只对本次运行生效。未指定 `--name` 时包含所有已连接的同账号设备，已有脚本也适用。

```sh
mira daemon --name "设备广播全名" --clipboard
```

连接后复制一段普通文字即可测试。断线期间复制的内容不会自动补发。**密码、验证码等敏感内容也可能被同步。** 处理敏感信息前请先停止同步。

| 内容 | 前台参数 | 后台配置 | 限制 |
| --- | --- | --- | --- |
| 短文本 | `--clipboard` | `clipboard = true` | UTF-8 文本最多 3,072 字节 |
| 长文本 | `--long-text` | `long_text = true` | 最多 60 KiB |
| 单张图片 | `--images` | `images = true` | PNG 最多 4 MiB，单边不超过 8192 像素，总像素不超过 4096 × 2160 |
| 单个文件 | `--files <目录>` | `files = 'D:\MiraShare'` | 非空普通文件，最多 4 MiB |

有些应用（如小米笔记）只发送剪贴板通知。Mira 会自动请求纯文本，收到正文后按 UTF-8 字节数检查长度。仅启用 `--clipboard` 时，超过 3,072 字节的内容会整条跳过，电脑剪贴板保持不变。

长文本、图片和文件同步均为实验性功能，需同时启用剪贴板同步。要恢复短文本模式，请关闭额外选项，后台运行时按上面的流程重新授权。

### 文件收发

启用文件同步会同时允许发送和自动接收。请先创建仅自己可写的本地专用目录，使用绝对路径，避开根目录和符号链接。目录顶层只放愿意发送的文件。

支持 TXT、PDF、ZIP、DOCX、XLSX、PPTX、JPEG、MP3 和 MP4。在文件管理器里复制一个文件即可发送。扩展名不能保证文件安全，打开前请核实来源。

接收的文件保存在专用目录内的 `Mira-` 子目录中，程序不会自动删除。此类子目录达到 32 个时会暂停接收，请移走或清理不再需要的文件夹。

## 可选诊断

默认关闭。前台运行时可设置环境变量 `MIRA_LOG=service=warn,connection=warn,config=error,clipboard=error`。按模块分别选择 `error`（仅错误）、`warn`（含可恢复警告）或 `off`。未指定的模块关闭，同一模块最后一项生效。删除该变量即可全部关闭。

每条诊断只向标准错误写一行 JSON，仅含 `module`、`level`、`fault` 三个固定枚举字段。原有 CLI 消息仍照常显示，请勿直接分享整个终端输出。后台启动的子进程会丢弃标准错误，排查重连时请使用前台常驻命令。

## 退出账号

停止常驻进程后，运行 `mira logout` 删除本机的会话、设备私钥、证书和 CLI 自启项。桌面端自启可在桌面设置中关闭。此操作不会远程撤销证书。再次使用时需要重新登录并申请证书。
