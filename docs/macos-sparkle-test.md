# macOS 固定母程序与 Sparkle 连升测试

测试用 ad-hoc 签名构建一份固定的粘贴母程序和三份不同的桌面子程序。首次同时安装母程序与第 1 版子程序。Sparkle 只替换子程序，随后依次实测 `1 → 2`、`2 → 3`，以及单独重启母程序后的自动粘贴。

## 准备

在 Mac 上解压测试套件，在解压目录打开终端。需要 Xcode Command Line Tools 和 Python 3.11 或更新版本。套件内附 Apple silicon 的四份预编译二进制与 Sparkle，`prepare` 会校验它们，在 Mac 上完成 ad-hoc 签名和打包。从 Git 仓库执行或在 Intel Mac 上测试时，`prepare` 会使用 Rust stable 1.96 或更新版本进行编译，并下载所需依赖。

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
