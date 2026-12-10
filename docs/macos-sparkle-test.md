# macOS 自动粘贴授权测试

这套测试用 ad-hoc 签名生成三份不同的 RookieClip 构建。只在开始时安装构建 1，随后由 Sparkle 验签并依次升级到 2、3。每一跳都在新版自动重启后，先尝试自动粘贴，再处理系统的授权提示。

## 准备

在 Mac 上解压测试套件，在解压目录打开终端。需要 Xcode Command Line Tools、Rust stable 1.95 或更新版本，以及 Python 3.11 或更新版本。首次构建需要联网下载 Rust 依赖，套件内已附 Sparkle。

```sh
python3 scripts/test-macos-sparkle.py prepare
```

命令在 `target/macos-sparkle-trial` 生成构建 1 的安装 ZIP、构建 2 和 3 的更新 ZIP 和签名更新清单。三个版本分别编译，用同一个测试 Bundle ID 和同一个安装路径。签名私钥只在打包脚本运行期间保留在进程内存中。

## 连升两次

先从菜单栏退出日常使用的 RookieClip，释放默认的 `⌥V` 快捷键。然后运行：

```sh
python3 scripts/test-macos-sparkle.py run
```

脚本会安装 `~/Applications/RookieClip Sparkle Trial.app`，在本机回环地址启动测试更新源，并一次只提供一个目标版本。测试历史库位于 `~/Library/Application Support/RookieClip Sparkle Trial`。测试版使用自己的 Bundle ID 和辅助功能授权记录。

1. **构建 1**。打开 TextEdit，复制一条测试文本。在另一处可编辑位置按 `⌥V`，选中测试文本后按回车。若系统首次询问辅助功能授权，给 **RookieClip Sparkle Trial** 授权，再确认回车能自动粘贴。只复制到剪贴板、需要手动按 `⌘V` 都记为自动粘贴失败。
2. **构建 1 → 2**。记录基线结果，从菜单栏退出测试版，再按终端提示继续。脚本清除测试版的上次检查时间并重新打开旧版，Sparkle 会下载安装构建 2。新版自动启动后，换一条测试文本，直接做同样的自动粘贴，先记录结果再重授权限。
3. **构建 2 → 3**。如果上一跳需要重授权限，先恢复构建 2 的自动粘贴，再从菜单栏退出测试版。按终端提示继续，等待 Sparkle 装上构建 3。先做一次自动粘贴，记录是否出现授权提示以及实际是否粘贴成功。

每次升级后都以 TextEdit 里**实际出现测试文本**为准。辅助功能列表中还有旧条目或开关显示开启，也要做这一步。建议记录「直接成功」「出现授权提示，重授后成功」或「没有提示但只能手动粘贴」。结果保存在 `target/macos-sparkle-trial/permission-results.txt`。

脚本通过重新打开旧版来触发测试检查，后续下载、替换和重启仍由 Sparkle 执行。构建 2 和 3 请让 Sparkle 安装。若两分钟内没有看到新版，查看终端是否出现 appcast 和更新 ZIP 的请求，并确认测试版快捷面板、历史与设置窗口都已关闭。 [Sparkle 测试文档](https://sparkle-project.org/documentation/)
