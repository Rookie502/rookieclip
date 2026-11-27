# ADR-0002：传输层 —— Tailscale 优先，手动 LAN 兜底

- **状态**：已接受（修订自初版"mDNS 双通道"方案）
- **日期**：2026-11-27

## 背景

RookieClip 需要把剪贴板内容送到其他设备。用户环境是：

- 多台 Windows 设备，都已加入同一个 Tailscale tailnet
- 同一设备会切换 Wi-Fi / 有线网络，**物理 IP 会变**
- 部分场景下对端可能没装 Tailscale

初版设计是「Tailscale + LAN 双通道，mDNS 自动发现，多候选并行竞速」。评审时发现这是过度设计。

## 决策

1. **主路径只走 Tailscale**。通过 `tailscale status --json` 获取 Peer 的 `100.x` 地址，直接建 TCP 连接。
2. **兜底为手动固定地址**：用户可在设置页为某个 Peer 手填 `IP:port`，仅在 Tailscale 不可用时启用。
3. **不做**：mDNS / zeroconf 自动发现、多候选并行竞速、网卡枚举与虚拟网卡过滤。
4. **身份与地址分离**：Peer 的身份是公钥指纹（DeviceId），地址只是 Route。换网不改变配对关系。

## 理由

### 为什么只走 Tailscale

- Tailscale 已经实现了 NAT 穿透、最短路径选择、DERP 中继兜底。**我们自己再做一遍只会引入它已经解决的问题。**
- `100.x` 地址绑定节点身份，**不随物理网卡变化**。这直接消除了"Wi-Fi 换网线导致 IP 变化"的痛点。
- 安全边界天然收窄：不需要把服务暴露给整个局域网。

### 为什么砍掉 mDNS

- 跨 tailnet 不可靠；在 Tailscale 已覆盖的场景下毫无价值。
- 需要额外的防火墙多播规则，安装体验变差。
- 现有开源实现（如 ClipSync）为了正确枚举网卡，维护了一张几十项的虚拟网卡关键字黑名单（含 `tailscale`、`wireguard`、`clash`、`wsl`、`docker` 等）。这正是"LAN 自动发现"复杂度的直接证据——**我们选择不进入这个泥潭**。
- 附带收益：`tailscale` 出现在该类黑名单里，说明这类工具默认把 Tailscale 当作要排除的对象，因此它们无法满足本项目的第一需求。

### 为什么保留手动地址

- 对端没装 Tailscale 时，用户仍能用（退化为传统局域网工具）。
- 手动配置是**确定性**的：没有发现、没有竞速、没有魔法，出问题一眼能定位。

## 后果

### 正面

- 相比初版方案减少约 1.5–2 天工作量
- 少三类故障源：多播被防火墙拦截、网卡枚举误判、多候选竞速抖动
- 路由表简单，日志可读性高

### 负面

- 无 Tailscale 时体验明显下降（必须手填 IP，且 IP 变化后要手改）
- 依赖外部 `tailscale` CLI 存在（Windows 默认安装路径 `C:\Program Files\Tailscale\tailscale.exe`）
- Tailscale 未运行/未登录时，必须给出明确提示而非静默失败

## 实现要点

- CLI 查找顺序：`PATH` 中的 `tailscale` → Windows 默认安装路径
- 只用 `TailscaleIPs` 中的 IPv4，**不用 MagicDNS**（少一层 DNS 依赖，避免解析失败误判离线）
- 解析失败、CLI 缺失、未登录三种情况分别给出不同错误类型与 UI 提示
- 固定监听端口 47820，只绑定 `100.x`（手动模式绑定用户指定地址）

## 相关

- `docs/architecture.md` §7
- `crates/core/src/discovery/tailscale.rs`
