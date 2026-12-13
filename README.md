# RookieClip

**Your clipboard, everywhere.** Private, local-first, multi-device clipboard sync.

RookieClip 是 Windows 和 macOS 上的跨设备剪贴板工具。在一台电脑复制纯文本、图片或文件，可以通过 Tailscale 在另一台电脑粘贴。HTML 会保存到本机历史。设备之间使用加密连接，RookieClip 无需另注册账号。

> 双击 `RookieClip.exe` 打开快捷面板。面板右上角的齿轮进入设置，「全部历史」打开主窗口。主窗口提供历史记录、同步、常规、储存、隐私、关于六个入口。

## 设计原则

1. **Local-first**：历史和缓存保存在设备上。RookieClip 自身无需注册账号，无云端存储和遥测。
2. **网络是私有的**：双机同步只监听本机的 Tailscale IPv4 地址，并验证配对设备的公钥。固定局域网 IP 兜底在规划中。
3. **后台处理**：剪贴板、网络和存储各有工作线程，通过有界队列通信，窗口负责呈现与键盘交互。
4. **传输有超时**：TCP 连接、同步读取和传输分块使用超时预算，剪贴板锁竞争采用限时重试。
5. **不复制第三方代码**：本项目为原创实现，详见 [许可证卫生说明](docs/adr/0003-license-hygiene.md)。

## 功能进度

| 模块 | 能力 | 状态 |
|---|---|---|
| Clipboard | 剪贴板格式 | 纯文本、图片和文件双向同步，HTML 保存在本机历史 |
| File Transfer | 在 A 复制文件或文件夹，在 B 直接粘贴 | 文件剪贴板已接入 |
| History | SQLite 持久化、FTS5 搜索、自动清理 | 文本、HTML 和图片已接入 |
| Quick Panel | 全局热键唤出悬浮面板，方向键选择，回车粘贴 | 共享 Slint 面板与 Win32、AppKit 系统集成 |
| Transport | Tailscale、端到端加密、固定局域网 IP 兜底 | Tailscale 与加密已接入 |

## 仓库结构

```
rookieclip/
├─ crates/
│  ├─ core/       # 纯库：剪贴板、传输、存储、发现。不依赖任何 GUI
│  └─ daemon/     # 剪贴板后台进程和 Windows、macOS Slint 桌面
├─ docs/
│  ├─ architecture.md
│  └─ adr/        # 架构决策记录
└─ .github/workflows/
```

`crates/core` 独立于 GUI。Windows 和 macOS 宿主把业务状态绑定到 `crates/daemon/ui` 的共享 Slint 组件。Win32 和 AppKit 分别处理平台的状态栏、快捷键、焦点、自动粘贴和窗口定位。

## 安装与升级

从 [GitHub Releases](https://github.com/Rookie502/rookieclip/releases) 选择版本。Windows x64 下载 `RookieClip.Program-win-preview-Setup.exe`，macOS 13 及以上的 Apple 芯片 Mac 下载 `arm64.dmg`。从 1.0.0-rc.1 起，因缺少 Intel Mac 真机验证，停止提供 Intel Mac 安装包、便携包和更新。旧版仍可在历史发行页下载，Intel Mac 请勿安装 arm64 包。

| 当前版本 | 升级方式 |
|---|---|
| Windows x64 beta 安装版 | 保留原安装和数据目录，在「关于」检查更新或等待后台检查。旧版遇到目录占用时，先从托盘退出再重新打开 |
| Apple 芯片 Mac beta.9–beta.13 的自动更新安装版 | 保留原入口与助手，检查更新后关闭主窗口和快捷面板，等待后台切换。beta.9–beta.11 首次迁移需要安装目录可写 |
| 更早的 Mac 版本或未配置更新源的安装包 | 先退出旧程序，再按下文安装 DMG |
| 任一平台的便携 ZIP | 退出程序，下载对应平台的新 ZIP 并解压到新目录，使用原系统用户启动 |

RC 是候选版。预发行安装版可以接收 RC 和正式版。进入正式版后只检查 GitHub Latest 正式版。升级完成后在「关于」核对版本。升级前可退出程序并备份[本机数据目录](#本机数据与隐私)，请勿把备份上传至公开问题区。

### Windows x64 便携版

解压 [GitHub Releases](https://github.com/Rookie502/rookieclip/releases) 的便携 ZIP，双击 `RookieClip.exe` 打开快捷面板。也可以从 PowerShell 直接打开历史管理窗口。

```powershell
.\rookieclip-daemon.exe --ui
```

双机同步需要两台设备已登录同一 Tailscale 网络，并完成 RookieClip 配对。具体命令见下文。便携版手动启动，本机历史和文件缓存使用用户数据目录。

### 安装和运行 macOS 版

**首次打开可能需要手动允许。** RookieClip 由个人维护，目前没有购买 Apple 开发者计划会员资格。Mac 应用使用本地 ad-hoc 签名，没有 Developer ID 签名，也未经 Apple 公证。Sparkle 更新签名用于校验更新来源，不能替代 Apple 公证。

1. 请从官方发行页下载 DMG 和同名 `.sha256`，在下载目录运行 `shasum -a 256 -c 文件名.dmg.sha256`，将文件名换成实际名称。
2. 将 `RookieClip.app` 拖入「应用程序」或当前用户的 `~/Applications`，尝试打开一次。
3. 若系统提示无法验证开发者，确认下载来源和校验值后，打开「系统设置 → 隐私与安全性」，在「安全性」区域找到 RookieClip，点击「仍要打开」并确认。无需关闭系统安全检查。若提示文件已损坏或含恶意软件，请停止安装。[Apple 操作说明](https://support.apple.com/zh-cn/102445)

首次启动会将桌面子程序和粘贴助手部署到用户数据目录。菜单栏和全局快捷键由固定入口持有。

从 beta.9、beta.10 或 beta.11 升级时，程序会将已授权的粘贴助手原样迁入用户数据目录。

打开后可从菜单栏图标进入快捷面板和设置。默认按 `⌥ Option+V` 唤出面板。面板有焦点时按键会收起面板，焦点在别处时按键会将面板带回前台。快捷键冲突时尝试 `⌥ Option+⇧ Shift+V`。用方向键选择后按 `Enter` 粘回原应用，或按 `⌘+Enter` 只复制。粘贴成功后默认收起面板，可在「常规」关闭「粘贴后收起快捷面板」。安装版第一次使用自动粘贴时，macOS 会请求为 **RookieClip Paste Host** 授予辅助功能权限。选择手动粘贴时可直接按 `⌘+V`。

单应用安装版授权后会检测权限并在需要时重启内置粘贴助手。等待几秒后，用快捷面板再试一次自动粘贴。

安装版会在首次使用同步时，把助手安装到 RookieClip 的用户数据目录。保留原来的粘贴母程序。在「同步」出现「授权同步」后，点击它，并在系统钥匙串窗口中为 **RookieClip Identity Host** 选「始终允许」。它会使用原来的设备私钥，现有配对可以继续同步。

Mac 快捷面板使用系统圆角。新配置的外观默认跟随 macOS；在「常规 → 主题」可选「跟随系统」「浅色」或「深色」。

历史主窗口与 Windows 版使用相同的历史、同步和设置界面。登录启动使用 macOS 的登录项，需 macOS 13 或更新版本。使用便携 ZIP 时，在解压目录运行 `./rookieclip-daemon --ui` 打开主窗口，或使用 `--popup` 打开快捷面板和 `--panel` 从菜单栏启动。

命令行仍可用于查询和同步。使用拖拽版时，首次启动后，在终端进入 `~/Library/Application Support/RookieClip/Desktop/RookieClip.app/Contents/MacOS`，再运行 `./rookieclip-daemon --history` 或下文的配对和同步命令。历史默认位于 `~/Library/Application Support/RookieClip/history.sqlite3`，TLS 私钥存放在登录钥匙串。Mac 的来源识别会参考剪贴板的来源信息或采集时的前台应用。

## 本机数据与隐私

**新建历史库默认开启「忽略密码管理器」和「敏感文本仅限本机」。** 从旧版升级会保留原设置，包括从未保存过设置的用户。可在每台设备的「隐私」中单独调整。

- **存在哪里**　Windows 默认使用 `%LOCALAPPDATA%\RookieClip`，Mac 使用 `~/Library/Application Support/RookieClip`。`history.sqlite3` 保存文本、HTML、文件路径、来源、设置和配对信息，旁边可能有 WAL 日志。图片以 PNG 保存在 `history.sqlite3.images`，收到的文件在 `history.sqlite3.files`。本机复制的文件只记录路径。RookieClip 没有为历史和缓存额外加密，能读取这些文件的人可能看到内容。
- **保留多久**　历史默认保留 30 天，最多 200 条、512 MiB，达到任一限制会清理未置顶记录。置顶记录不参与自动删除。接收文件缓存单独管理，最多 4 GiB 或 128 批。
- **清空哪些内容**　「储存 → 清空历史」删除本机所有历史，包括置顶和收藏，并清理不再使用的图片。它不会清空系统剪贴板、其他设备的历史、原文件、接收文件缓存、设置或配对。若还要清理接收缓存，请先把需要保留的文件复制到别处，退出程序后清理 `history.sqlite3.files`。清理后相应文件将无法再从缓存粘贴。「压缩数据库」可以回收空间，无法保证彻底擦除磁盘或备份中的数据。
- **哪些内容可能漏掉**　应用排除依赖可识别的来源名称。浏览器扩展、改名的应用或来源未知的复制可能漏过。敏感文本规则只匹配部分密钥、带标签的密码和卡号，可能误判，也可能漏掉裸密码、验证码或自定义格式。不会检查图片中文字或文件内容。
- **仅限本机仍会留下历史**　命中的文本不会发往其他设备，但仍可能在本机保存。「在历史中遮掩敏感文本」只改变显示。复制敏感内容前可先开启隐身模式，结束前先用普通内容替换系统剪贴板。

## 构建

需要 Rust stable 1.96 或更新版本。Windows x64 推荐 MSVC 工具链及 Windows SDK。

```powershell
cargo build --workspace --locked
cargo test --workspace --locked
cargo run -p rookieclip-daemon --locked -- --popup
```

GitHub CI 运行格式检查、Windows Clippy 和测试，以及 Linux 核心库测试。Windows x64 和 macOS arm64 各生成便携 ZIP 和 SHA-256 校验文件。Mac 构建还会生成 `.dmg` 并执行挂载和安装测试。

```powershell
cargo build --workspace --release --locked --target x86_64-pc-windows-msvc
./scripts/package-windows.ps1 -Executable target/x86_64-pc-windows-msvc/release/rookieclip-daemon.exe -OutputDirectory target/dist
```

Windows 安装包和增量更新的构建步骤见 [Windows 安装和更新](docs/windows-updates.md)。

在 Apple 芯片 Mac 上安装 Xcode Command Line Tools、Rust 和 Python 3.11 或更新版本后，可以本地构建当前架构的便携包和安装包。

```sh
target="$(rustc -vV | sed -n 's/^host: //p')"
cargo build --locked --release --target "$target" -p rookieclip-daemon
python3 scripts/package-macos.py --target "$target" --installer
```

macOS 自动更新预览包可以在打包时提供 Sparkle 2.9.6 或更新的 2.x 稳定版框架、该架构的 HTTPS appcast 地址、Sparkle Ed25519 公钥和递增构建号。解压 Sparkle 官方发布包后，将许可证留在框架旁边。

```sh
python3 scripts/package-macos.py --target "$target" --installer \
  --sparkle-framework /path/to/Sparkle.framework \
  --update-feed-url https://updates.example.com/mac/arm64/appcast.xml \
  --update-public-key "$ROOKIECLIP_SPARKLE_PUBLIC_KEY" --build-number 9
```

用 Sparkle 工具签署生成的 `.app.zip` 和 appcast，然后将二者放在配置的发布地址。使用 `appcast-arm64.xml`。桌面子程序默认每六小时检查更新。在「关于」可以立即检查，也能选择 1、3、6 或 24 小时，或输入 60–10080 分钟作为自动检查间隔。下载完成后会在窗口关闭、剪贴板空闲时静默切换。Sparkle 替换桌面应用，已经部署的身份助手和粘贴母程序保留原文件。在接入公开发布前，用正式打包产物连续升级两个版本，确认辅助功能、登录项和配对钥匙串。

### 发布 RC 与正式版

在 [Release candidate or stable](https://github.com/Rookie502/rookieclip/actions/workflows/prerelease.yml) 选择 `main`。默认只演练。发布 RC 时留空 `stable_version`。已发布对应 RC 并准备好正式版发行说明后，填写 `1.0.0` 演练正式版。核对产物和真机结果后再用相同输入勾选 `publish`。

[发布手册](docs/releasing.md) 包含版本选择、升级验收、正式版切换与失败恢复步骤。另见 [Windows 安装和更新](docs/windows-updates.md) 与 [Mac 真机升级验收](docs/macos-sparkle-test.md)。

### 本地调试

脚本从 Cargo 读取版本和构建目录，默认把包放在该目录的 `dist` 下。可用 `--executable`、`--output-directory` 和 `--bundle-id` 指定程序、输出目录和应用标识。

Slint Viewer 可直接打开源码、热重载或输出实际渲染的 PNG。预览脚本、MCP 交互验证与 Windows 基准命令见 [Slint 开发说明](docs/slint-ui.md)。

在已登录的 Windows 会话中启动 daemon，复制一段文本后可在另一个终端查看历史。停止并重新启动 daemon 后，同一条历史仍可查询。

```powershell
cargo run -p rookieclip-daemon -- --history
cargo run -p rookieclip-daemon -- --entries
cargo run -p rookieclip-daemon -- --search '关键字'
```

数据库默认位于 `%LOCALAPPDATA%\RookieClip\history.sqlite3`。可在监听和查询时设置相同的 `ROOKIECLIP_DB_PATH` 使用独立测试库。启动采集时会自动升级旧数据库。`--history` 和 `--search` 每行输出一个纯文本字符串，`--entries` 还会列出图片 ID 和尺寸。图片以 PNG 文件存放在数据库旁的 `history.sqlite3.images` 目录。查询结果按最新复制时间排序，最多 200 条。

在运行采集的终端输入 `pause` 或 `resume` 可以暂停或恢复采集。恢复后从下一次复制开始记录。用 `--entries` 查询历史 ID，再在采集终端输入 `writeback <id>` 将该条写回系统剪贴板。写回会带上本地来源标记，监听器识别后跳过入库。

去重时统一纯文本的换行并忽略末尾空白，HTML 片段也参与内容比较。同一内容再次复制会更新原条目的时间。搜索按纯文本子串匹配，支持单字、双字和更长的中文关键词。历史在启动时、采集后和空闲时自动清理。默认保留 30 天，最多 200 条、512 MiB 剪贴板内容，置顶条目在自动清理时保留。

## Windows 历史窗口与快捷面板

```powershell
cargo run -p rookieclip-daemon -- --ui
```

`--popup` 打开快捷面板，`--ui` 直接打开历史窗口，`--panel` 从托盘启动。关闭历史窗口会收回托盘，后台采集和同步继续运行。托盘左键打开或收起快捷面板，右键菜单从上到下为「设置」「开机自启动」「退出」。开机自启动的勾选与「常规」页同步。同一历史库已经运行时，再次打开会唤出原来的窗口。

拖动快捷面板的边缘或角可以调整尺寸。下次唤出时会恢复上次拖出的尺寸，并按当前屏幕工作区调整。

在「常规」开启「单击条目后复制并收起」，即可用鼠标单击把历史条目复制到本机剪贴板。复制成功后面板收起，失败时面板保留并提示原因。此选项默认关闭。

历史窗口默认置顶，可在「常规」里调整。历史和快捷面板支持中文搜索、文本／图片／文件／链接／收藏筛选和图片缩略图。停留顶部时会跟随新记录，浏览旧记录时保留滚动位置。点击「最新」回到顶部。宽窗口会显示选中记录的预览，「操作」菜单提供记录置顶、收藏和删除。

历史中的本机记录会显示能识别的来源应用和图标。新版收到的记录显示发送设备的名称或备注。旧版本未记录设备身份的条目会显示「设备未记录」。应用和备注信息保存在本机。

默认全局快捷键是 `Alt+V`，被占用时自动尝试 `Alt+Shift+V`。面板有焦点时按快捷键会收起面板，焦点在别处时按键会唤出面板并使其获得焦点。实际快捷键显示在历史窗口底部，也可在启动前用 `ROOKIECLIP_HOTKEY` 指定。面板在鼠标所在屏幕的右下角打开，支持滚轮和触控板连续滚动。输入搜索词后用方向键或 Page Up／Page Down 选择，`Enter` 恢复原窗口焦点并粘贴，`Ctrl+Enter` 只复制，`Esc` 关闭。Windows 拒绝恢复焦点或注入键盘时，面板会提示手动粘贴。

Windows 和 macOS 均可在「常规」开启「可见时按快捷键收起」。开启后，面板只要可见，再按快捷键就会收起。此选项默认关闭。

快捷面板从隐藏状态打开时会短暂淡入，按钮、开关和历史条目的选中反馈带有过渡。关闭 Windows 的「动画效果」或打开 macOS 的「减少动态效果」后，界面会立即切换到目标状态。

在「常规 → 状态栏图标单击动作」可选择打开快捷面板、打开主窗口、切换隐身模式或只复制最新一条。「只复制最新一条」在后台将最近的历史条目写入剪贴板。菜单栏或托盘图标的右键菜单也提供隐身开关。隐身时图标变更，悬停提示会显示「隐身模式」。

## Tailscale 双机剪贴板同步

两台 Windows 或 Mac 登录同一 Tailscale 网络后，打开 RookieClip 的「同步」：

1. 两端都点「配对新设备」，在列表中选中对方。地址由 Tailscale 自动发现。
2. 一端点「生成配对码」，可点击「复制配对码」发送给对方。另一端点「输入配对码」，输入或粘贴六位数字后点「加入配对」。复制配对码不会进入 RookieClip 历史或同步到已配对设备。
3. 比对两端显示的校验串，一致后双方点「确认一致」。配对成功后返回已配对设备列表并开启同步。已配对的设备可以直接点「开启同步」。
4. 选中已配对设备，可以保存本机备注或解除配对。备注会更新该设备在历史中的名称。用 `--ui` 重新启动时，会沿用上次保存的同步开关。两台设备须互相允许访问 Tailscale 上的 TCP 47820。

「同步 → 设置同步」支持从选中的已配对设备拉取设置，也可一键将本机设置发送给所有已配对设备。主题、强调色、缩放、面板与状态栏图标操作会同步；热键、登录启动、隐身状态、数据保留和隐私策略由各设备管理。接收方须运行支持此功能的版本并开启同步。设备离线时，批量同步结果会列出失败项。

如果设置页提示当前进程无法读取 Tailscale，请先退出 RookieClip，再从当前 Windows 账户的管理员 PowerShell 运行 `.\rookieclip-daemon.exe --ui`。这项操作只在设置页报告访问被拒绝时需要。

需要使用命令行时：

1. 两台设备登录同一 tailnet，在各自的用户会话运行 `./rookieclip-daemon --devices`，确认能看到对方的 Tailscale IPv4 地址。Windows PowerShell 使用 `.\rookieclip-daemon.exe`。
2. 在 A 运行 `./rookieclip-daemon --pair-host <B 的 IPv4>`。在 B 运行 `./rookieclip-daemon --pair-join <A 的 IPv4>`，输入 A 显示的六位配对码。比较两端随后显示的短校验串，一致时在两端输入 `yes`。
3. 两台设备各自运行 `./rookieclip-daemon --sync`。复制文本、图片或文件后，在对端粘贴。两端需要允许对方通过 Tailscale 访问同步端口，默认为 TCP 47820。同步单条文本上限为 1 MiB。

可在启动前设置 `ROOKIECLIP_SYNC_PORT`，参与配对和同步的设备须使用同一个端口。Tailscale CLI 可通过 `ROOKIECLIP_TAILSCALE_CLI` 指定完整路径，适用于 macOS 上通过应用程序安装且 CLI 未加入 `PATH` 的情况。

现有 RookieClip 配对可继续使用。复制同时包含 HTML 和纯文本时，本机保存两种格式，对端收到纯文本。图片以无损 PNG 传输，再向 Windows 提供 PNG、DIBV5 和 DIB。PNG 和 DIBV5 保留透明度。单图上限为 20 MiB PNG 和约 1678 万像素。

配对关系和历史一起存放在本机数据库。同步只监听本机 Tailscale IPv4，传输使用 TLS 1.3，并双向验证配对时固定的公钥指纹。收到的文本和图片先写入历史，再写回系统剪贴板。刚采集到本机复制时，远端写回会等待最多约 3 秒。等待期间剪贴板再次变化时，守护进程保留本机剪贴板，收到的内容仍可在历史或文件缓存中找到。写回时会带来源标记，避免被当作本机新复制再次发送。

文件同步要求两端都升级到 M4。可以从资源管理器复制多个普通文件和文件夹。接收端完成分块及整文件 SHA-256 校验后，会把已落盘的路径写入剪贴板。文件写回使用复制语义。单批上限为 2 GiB，包含最多 2048 个文件或目录。接收文件保存在数据库旁的 `.files` 缓存，首版保留已接收批次以供粘贴，缓存上限为 4 GiB 或 128 批。

资源管理器复制或剪切的文件引用会保留在 Windows 剪贴板，包括映射 SMB 共享盘的文件。同步收到的新内容会按历史设置保留，供手动复制。直接选中的文件超过任一已启用的保存或同步大小上限时，RookieClip 会跳过该次文件采集。

历史的「文件」分类记录本机复制和远端接收的文件路径。选中记录后可重新复制，再到资源管理器粘贴。本机文件保留对原路径的引用，远端文件使用接收缓存。文件或文件夹移动、删除，或缓存被清理后，界面会提示该条记录无法再次复制。

## 常规、储存与隐私

- 「常规」可配置登录启动、启动到托盘、窗口置顶、快捷键、界面缩放、明暗主题和强调色。界面缩放默认 90%，可调为 80%、90%、100%、110% 或 125%，随所在屏幕的 Windows 缩放一起生效。「从托盘打开时复制最新记录」默认关闭。开启后，单击托盘图标打开快捷面板时，最新一条历史会进入本机剪贴板，可到目标窗口按 Ctrl+V 粘贴。
- 「储存」用进度条显示历史内容占用和记录条数，另列 SQLite 数据库与 WAL 的文件大小。保留天数、条数和历史空间上限用于自动清理。可压缩数据库回收空闲空间，并设置图片、文件保存与同步上限。
- 「隐私」支持隐身、应用排除、密码管理器排除、连续重复与短文本过滤，以及常见密钥、带标签密码和卡号的文本规则。可选择遮掩列表中的命中项或阻止向设备发送命中文本。

## 文档

- [开发交接文档](docs/HANDOVER.md) ← 新接手请先读这份
- [架构设计](docs/architecture.md)
- [ADR-0001 进程与线程模型](docs/adr/0001-architecture.md)
- [ADR-0002 传输层：Tailscale 优先](docs/adr/0002-transport.md)
- [ADR-0003 许可证卫生](docs/adr/0003-license-hygiene.md)
- [ADR-0004 悬浮剪贴板面板](docs/adr/0004-quick-panel.md)

## 许可证

[MIT](LICENSE)。本仓库不包含任何第三方专有代码；参考资料与边界见 [NOTES.md](NOTES.md)。

桌面界面使用 Slint，按其桌面版免版税许可发行。「关于」显示 Slint 官方署名。发行包的 `THIRD-PARTY-NOTICES.txt` 包含依赖许可证。 [Slint 许可正文](https://github.com/slint-ui/slint/blob/v1.19.1/LICENSES/LicenseRef-Slint-Royalty-free-2.0.md)
