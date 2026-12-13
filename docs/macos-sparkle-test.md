# macOS 真机验收

## 自行退出与固定入口回归

以下步骤适用于包含入口修复的构建。已发布的 1.0.0-rc.1 没有这组诊断。固定入口和桌面进程均可能以状态码 0 结束。仅凭退出先后、状态码或两个程序的 SHA-256 不同，无法断定用户点了退出。

### 确认入口版本

在 Finder 中找到实际启动的应用。以下命令适用于「应用程序」中的安装，若安装在个人目录，请改用 `$HOME/Applications/RookieClip.app`。

```sh
app="/Applications/RookieClip.app"
plutil -extract CFBundleVersion raw "$app/Contents/Info.plist"
tail -n 40 "$HOME/Library/Application Support/RookieClip/Desktop/lifecycle.log"
```

入口版本为 `2` 时，完全退出并重新打开应用后，日志中的 `worker-ready` 应显示 `launcher=2`。桌面版本在「关于」单独核对。Sparkle 安装桌面后，桌面在就绪时检查旧入口。符合条件的个人安装会更新磁盘上的入口，当前入口进程会继续运行至退出。若日志出现 `launcher-refreshed-restart-required`，请通过菜单栏退出，再重新打开一次。

若安装位置不可写、旧入口未通过校验或共享安装包含其他用户首次启动需要的桌面副本，请退出后用包含新版入口的官方 DMG 替换原位置的应用，再重新打开。请保留用户数据目录、已授权的粘贴助手和身份助手。个人目录的自动升级沿用旧版迁移时的精简入口，若手动删除整个 Desktop 目录，需要重新安装完整 DMG。

### 判读日志与验收

- 用菜单栏「退出」结束，检查入口和桌面都退出且没有重新拉起。菜单选择、桌面请求、AppKit 终止和入口收到的 `RcStop` 各有独立日志。AppKit 通知只能说明进入了终止流程，不能据此判断是哪个人或进程发起。
- 仅在隔离试验环境结束已就绪的桌面进程。若没有退出请求或更新任务，入口应保留，记录 `worker-disappeared` 和 `worker-retry-once`，并在 35 秒内收到新 PID 的 `worker-ready`。再次意外结束时记录 `worker-retry-exhausted` 并退出，避免循环重启。恢复超时记录 `worker-retry-timeout`。
- Sparkle 切换和回退使用自己的监督流程。检查 `sparkle-start`、`sparkle-rollback`、桌面就绪及助手权限，确认没有误触发普通恢复。
- 如再次自行退出，提供大致时间、系统版本及对应时段的 `lifecycle.log`。文件只含时间、固定事件、进程号和版本，约 128 KiB 时清空重记。请勿上传数据库、剪贴板内容、私钥或整个用户目录。

GitHub 托管的 Mac 回归使用已核对 SHA-256 的 beta.13 入口可执行文件，重新签入独立试验包。桌面由待测源码构建，使用本地更新源和测试密钥。测试会检查入口更新、重新启动、意外零状态退出、重试上限及正常退出。日常设备上的登录项、授权和长期稳定性仍需在真实环境核对。

## 已配对设备的钥匙串迁移

使用 Apple 芯片 Mac，从当前仓库根目录运行。需要 Xcode Command Line Tools、Python 3.11 或更高版本和 Rust stable 1.96 或更高版本。使用当前源码模拟 beta.9 → beta.13 → 1.0.0-rc.1 → 1.0.0，并用 1.0.1 故障包验证回退。使用本地签名和回环更新源。旧版预编译套件的版本序列不同，请勿混用。真实发行包还需按[发布手册](releasing.md)单独验收。

先从菜单栏退出日常版和旧试验版，释放 ⌥V 和同步端口。另一台测试设备加入同一 Tailscale 网络，并用独立测试库运行 RookieClip。Windows 测试对端可在已解压的便携版目录执行下面的命令，先退出日常版再启动。该变量仅影响这个终端。

```powershell
$env:ROOKIECLIP_DB_PATH = Join-Path $env:TEMP ("rookieclip-accept-" + [guid]::NewGuid() + ".sqlite3")
.\rookieclip-daemon.exe --ui
```

在仓库根目录打开终端，执行以下命令。只在准备完成后运行第二条，按终端提示逐项记录。如已有同名测试应用或上轮测试目录，先保留原目录和报告，再使用全新测试环境。

```sh
python3 scripts/test-macos-sparkle.py prepare --identity
python3 scripts/test-macos-sparkle.py run --identity
```

测试使用独立应用、钥匙串条目和历史库，产物在 `target/macos-identity-sparkle-trial`。

本轮使用新的 `RookieClip Identity Trial 2` 测试身份，保留上轮试验环境。每次先在 Mac 本机用 TextEdit 验证 ⌥V 回车确实插入文本，再单独测试 UU 远控。右键菜单栏点「设置」，切回 TextEdit，再点一次「设置」，检查窗口是否回到最前面。最小化后重复，检查 ⌘Tab 是否能找到主窗口，关闭后是否恢复后台状态。检查搜索、快捷键、配对码、备注和数字输入的圆角。

1. 在构建 1 配对并开启同步，试一次双向复制。该构建仍由桌面程序读取自己的钥匙串条目。
2. 在「关于」点「检查更新」，关窗后等待构建 1 升到构建 2。新版会把原粘贴助手迁移至测试数据目录，并部署固定入口，首次同步时再部署身份助手。核对「应用程序」中只留下测试入口，确认迁移后能直接自动粘贴。打开「同步」，点「授权同步」，给 **RookieClip Identity Host Trial 2** 选「始终允许」。记录迁移期间的钥匙串弹窗，并复测原配对。
3. 用「检查更新」依次升到第 3 版（`1.0.0-rc.1`）和第 4 版（`1.0.0` 正式版测试包）。核对最后一次升级的版本号已去掉 rc 后缀。每次测试双向同步及自动粘贴。脚本会核对证书、配对记录、固定入口和身份助手的摘要与 PID，并做一次静默签名自检。切换时按一次 ⌥V，检查提示是否抢焦点、升级完成后是否自动打开快捷面板。升正式版前可输入 `y` 允许脚本自动覆盖系统剪贴板。脚本只在旧桌面退出、新桌面未启动时复制唯一标记，并只读核对历史。未命中单独记录。
4. 按提示分别重启粘贴助手和身份助手，再试双向同步及自动粘贴。
5. 最后输入 `y` 启用故障回退测试。它仅向这个试验版提供签名的 `1.0.1` 故障包，预期故障进程提前退出、固定入口自动恢复 `1.0.0`。脚本等恢复后的桌面报告就绪并持续运行 20 秒，再复测 ⌥V、历史、粘贴与双向同步。测试完成后从菜单栏退出试验版，再打开日常版。

结果在 `target/macos-identity-sparkle-trial/permission-results.txt`。如需排查，请提供这个文件和终端报错，保留测试数据目录即可。

记录每次的钥匙串弹窗次数以及自动粘贴结果。正常迁移的验收标准是首次身份助手授权最多一次，两个后续子程序升级和助手重启后均为零次，原设备可以继续双向同步。

## 旧版粘贴专项测试（可选）

测试用 ad-hoc 签名构建一份固定的粘贴母程序和三份不同的桌面子程序。首次同时安装母程序与第 1 版子程序。Sparkle 只替换子程序，随后依次实测 `1 → 2`、`2 → 3`，以及单独重启母程序后的自动粘贴。

## 准备

在 Mac 上解压测试套件，在解压目录打开终端。需要 Xcode Command Line Tools 和 Python 3.11 或更新版本。旧版专项套件内附 Apple silicon 的四份预编译二进制与 Sparkle，`prepare` 会校验它们，在 Mac 上完成 ad-hoc 签名和打包。从 Git 仓库执行时，`prepare` 会使用 Rust stable 1.96 或更新版本进行编译，并下载所需依赖。

```sh
python3 scripts/test-macos-sparkle.py prepare
```

产物位于 `target/macos-hosted-sparkle-trial`。其中一份 ZIP 是母程序，另外三份 ZIP 是子程序。构建 2 和 3 的更新包及清单都经过 Sparkle 验签。测试签名私钥只在打包脚本运行期间保留在进程内存中。

## 连升两次并重启母程序

从菜单栏退出日常版及上一轮的 `RookieClip Sparkle Trial`，释放默认的 `⌥V`。然后运行：

```sh
python3 scripts/test-macos-sparkle.py run
```

脚本安装 `~/Applications/RookieClip Paste Host Trial.app` 和 `~/Applications/RookieClip Hosted Trial.app`，使用本机回环作为更新源。子程序的测试历史库在 `~/Library/Application Support/RookieClip Hosted Trial`。如果系统代理需要配置绕过地址，请让 `localhost` 继续走本机回环。

1. **第 1 版基线**。在 TextEdit 复制一段测试文本，换到另一处可编辑位置，按 `⌥V`，选中记录后按回车。首次提示权限时，只给 **RookieClip Paste Host Trial** 授权。刚授权还没生效时，在终端输入 `r` 重启同一份母程序，再试一次粘贴。确认回车后 TextEdit 里真的出现了文字，再记录基线。
2. **子程序 1 → 2**。从菜单栏退出测试子程序，再跟着终端继续。脚本重新打开第 1 版来触发检查，Sparkle 负责安装并重启第 2 版。母程序 PID 和文件摘要会被核对。用一条新文本试自动粘贴，记录是否直接成功，以及是否出现辅助功能提示。
3. **子程序 2 → 3**。同样退出子程序并继续。Sparkle 安装第 3 版后，换一条新文本继续测试。若某一跳失败，把真实结果记下来，并保留母程序的授权状态供下一跳比较。
4. **重启母程序**。两次升级测完后按终端提示继续。脚本只结束并启动同一份母程序，会核对母程序 PID 变化、签名包文件摘要一致，以及第 3 版子程序 PID 保持不变。换一条新文本直接测试，记录系统是否还要求授权。

以 TextEdit 里**实际出现测试文本**为准。需要手动按 `⌘V` 时记为自动粘贴失败，即使辅助功能列表中开关仍然显示开启。结果保存在 `target/macos-hosted-sparkle-trial/permission-results.txt`。

更新超过两分钟时，确认子程序的快捷面板、历史与设置窗口都已关闭，并查看终端是否出现 appcast 和更新 ZIP 的请求。Sparkle 详细记录可用 `log show --last 10m --predicate 'subsystem == "org.sparkle-project.Sparkle"'` 查看。 [Sparkle 测试文档](https://sparkle-project.org/documentation/)
