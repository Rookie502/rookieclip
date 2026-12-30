# RookieClip 发布手册

适用于 Windows x64 和 Apple 芯片 Mac。使用 [Release candidate or stable](https://github.com/Rookie502/rookieclip/actions/workflows/prerelease.yml) 的 `main` 分支。默认只演练，演练不会推送提交、标签、Release 或客户端更新清单。

## 仅 Windows 的正式补丁

在已发布的正式版上准备下一补丁的发行说明，保留当前 Cargo 版本。1.0.0 升级到 [Windows 1.0.1](releases/v1.0.1.md) 的演练命令如下。

```sh
gh workflow run prerelease.yml --ref main -f windows_only=true -f stable_version=1.0.1 -f publish=false
```

此模式只接受紧邻当前 Latest 的下一补丁。Windows 运行器使用线上完整包和新增量还原目标文件，逐项比对后用旧更新器在隔离目录应用，核对版本、历史、设置和配对。Mac 的正式客户端也从 Latest 读取更新清单，因此发行物需携带原样复制的签名 `appcast-arm64.xml`。若预览清单和现有 Latest 不一致，演练会停止。跳过 Mac 构建与回归，清单仍指向既有 Mac 发行包。

## 双平台版本选择

| 要发布的版本 | main 中的 Cargo 版本 | 最高已公开版本 | stable_version 输入 | 预期标签 |
|---|---|---|---|---|
| 首个 RC | 1.0.0-rc.1 | 0.1.0-beta.13 | 留空 | v1.0.0-rc.1 |
| 下一个 RC | 1.0.0-rc.1 | 1.0.0-rc.1 | 留空 | v1.0.0-rc.2 |
| 正式版 | 1.0.0-rc.2 | 1.0.0-rc.2 | `1.0.0` | v1.0.0 |
| 正式版后的首个测试版 | 1.0.0 | 1.0.0 | 留空 | v1.0.1-beta.1 |

本地构建和命令行使用见[开发说明](development.md)。当前正式版说明见 [1.0.0](releases/v1.0.0.md)。

1. 在 main 准备 `docs/releases/v<版本>.md`。正式版必须有非空发行说明。正式版演练前保持 Cargo 版本为已发布的同系列 RC，工作流会同步改写 Cargo.toml 和 Cargo.lock 中两个工作区包的版本。请勿手动去掉 RC 标签的预发布标记，正式包内置的更新地址会改变。
2. 保留 Windows 包 ID `RookieClip.Program`、`releases.win-preview.json` 和原 `ROOKIECLIP_MACOS_UPDATE_SEED`。Mac 的 Sparkle 公钥必须与已安装版本相同。只更新 `macos-preview` 分支的 `appcast-arm64.xml`，原 Intel 清单保留在最后一次支持的版本。
3. 在 Actions 选择表中的输入，保持 `publish` 关闭。也可以在本地用 GitHub CLI 触发演练。

```sh
# RC 演练
gh workflow run prerelease.yml --ref main -f publish=false
# 已发布对应 RC 后，单独演练正式版
gh workflow run prerelease.yml --ref main -f stable_version=1.0.0 -f publish=false
```

## 核对候选包

- 核对任务摘要里的目标标签、源提交、候选提交、Windows 基线和 Sparkle 构建号。CI 检查 Windows 构建与测试、Linux 核心库、Mac arm64 安装冒烟和隔离升级回归。下载同一次构建的已验证产物，对照 `manifest.json` 核对摘要和大小。
- Windows 应含安装器、便携 ZIP 与校验文件、更新清单、上一版完整包、本版完整包和增量包。Mac 应含 arm64 ZIP、DMG、桌面更新包、校验文件和签名 appcast。清单、安装器与更新包均由同一候选流程校验。不要上传本机数据库、设备材料、调试日志或截图。
- 在独立系统用户或虚拟机快照中验收，使用独立测试库和测试配对。分别记录模拟回归、Windows 本机、Apple 芯片真机的系统版本、包摘要、结果及未测项目。不要让日常库参与回退测试。

| 检查 | 预期结果 |
|---|---|
| 新装、旧库无设置、旧库手动关闭或混合设置 | 新库两项保护开启，旧库逐项保持原状，重启后不变 |
| Windows beta.13 → RC.2 → 1.0.0 | 版本递增，托盘、热键、历史、收藏、配对正常。另测旧 beta 缺少匹配增量时的完整包升级 |
| Apple 芯片 beta.13 → RC.2 → 1.0.0 | 更新签名通过，菜单栏、钥匙串、自动粘贴和登录项正常。另测 beta.9–11 助手迁移 |
| 新版启动失败 | 恢复上一版，历史可读，失败版本不反复安装 |
| 正式版遇到更高版本的预发布 | 继续只检查 Latest 正式版 |

[Windows 更新机制](windows-updates.md)和[Mac 回归步骤](macos-sparkle-test.md)说明了不同平台的安装布局。隔离回归使用测试更新源。公开前可验证包和版本选择，公开后还要用原版客户端验证真实下载与切换。

## 公开与复核

1. 验收通过后，在相同 main 提交上用相同版本输入重新运行，勾选 `publish`。工作流可复用 14 天内同仓库、同提交且计划完全一致的成功产物。若重建，核对新产物和摘要。仅手动调度 main 才能发布。
2. 工作流重新验证候选，原子推送主分支和标签，创建草稿并校验上传文件。RC 公开为 Pre-release。正式版先以非 Latest 状态公开，再由 [Publish update feeds](https://github.com/Rookie502/rookieclip/actions/workflows/update-feeds.yml) 复核并设为 Latest。该流程同时推进 arm64 预览清单，使 beta 和 RC 安装版可以过渡至正式版。
3. 核对 GitHub 发布类型、Windows 公开清单和 Mac 预览清单。正式版还要核对 Latest 标签及其 `releases.win-preview.json` 和 `appcast-arm64.xml`。首个正式版的 Mac 构建号应从 `40000030002` 升至 `40000040000`。用保留的 beta 安装版在「关于」检查更新，完成切换并重启，记录实际版本及数据保留情况。

## 中断恢复

- 推送前失败时，修复并重新演练。主分支或基线变化时重新核对计划。
- 标签已存在但上传中断时，核对标签 SHA、草稿、原任务清单和全部文件摘要，只补齐同一批缺失文件。不要移动标签或混用不同构建。
- Release 已公开但更新源未推进时，对已公开标签重跑 `Publish update feeds`。例如 `gh workflow run update-feeds.yml --ref main -f tag=v1.0.0`。工作流拒绝旧构建号和同号不同内容的清单。
- 已公开的包有问题时，保留诊断记录并发布更高版本修复。客户端的启动失败回退无法撤回已经成功启动的版本。
