<div align="center">

<img src="apps/desktop/src-tauri/icons/icon.png" alt="PAW" width="112" height="112">

# 爪爪 PAW

**基于 mihomo 内核的桌面代理客户端**

[![Release](https://badgen.net/github/release/JioJioStudio404/PAW?icon=github&color=cyan)](https://github.com/JioJioStudio404/PAW/releases/latest)
[![Platform](https://badgen.net/badge/platform/Windows%20%7C%20macOS%20%7C%20Linux/08C)](https://github.com/JioJioStudio404/PAW/releases/latest)
[![License](https://badgen.net/badge/license/GPL-3.0/blue)](LICENSE)

简体中文 | [English](README_en.md)

</div>

---

爪爪 PAW 是一款免费、开源的桌面代理客户端，以 mihomo（Clash Meta）为内核，支持 Windows、macOS 与 Linux。导入订阅后即可选择节点、开启系统代理或 TUN 虚拟网卡；也可以手动导入节点、把多个订阅中的节点组合成新的订阅、为常见服务设置分流分组，或经由已有节点为 Cloudflare WARP 挑选接入地址（IP 优选）。

项目始于 Zephyr：看到 Zephyr 开源项目，由于市面上的项目不太满足自己的要求，所以想自己做一个，于是有了爪爪。项目开发时间不长，测试不完整：Linux 端完全没有测试，Mac 版本测试得也不算充分。项目大部分基于 Claude 5.5 开发，特此声明！

<p align="center">
  <img src="docs/screenshots/console-dark.png" alt="控制台（深色主题）" width="49%">
  <img src="docs/screenshots/console-pink.png" alt="控制台（粉色主题，英文界面）" width="49%">
</p>

## 下载

前往 [Releases](https://github.com/JioJioStudio404/PAW/releases/latest) 下载最新版本。

| 系统 | 要求 | 推荐下载 |
|:---|:---|:---|
| **Windows** | Windows 10 1809 及以上，x64 | `jiojiopaw-windows-amd64-full.exe`（安装程序）；批量部署可用 `.msi` |
| **macOS** | macOS 11 及以上，Apple Silicon（M 系列芯片） | `jiojiopaw-darwin-arm64-full.dmg` |
| **Linux** | x86_64，glibc 2.35 及以上（如 Ubuntu 22.04+、Debian 12+），需要 WebKitGTK 4.1 | `jiojiopaw-linux-amd64-full.deb` / `.rpm` |

- 安装包内含 mihomo 内核与 GeoIP / GeoSite 数据，下载即可使用。
- 暂不支持 Intel 芯片的 Mac。
- Linux 版**未经真机实测**：能编译、打包并通过自动化检查，但没有在真实设备上验证过。遇到问题请提 Issue。

## 安装

### Windows

1. 运行 `jiojiopaw-windows-amd64-full.exe`，按提示完成安装。
2. 应用依赖 Microsoft Edge WebView2 运行时；Windows 10 / 11 通常已自带，缺少时安装程序会自动下载安装。

### macOS

1. 打开 `.dmg`，将 PAW 拖入「应用程序」文件夹。
2. 安装包未经 Apple 公证。首次打开如提示无法验证开发者，前往「系统设置 → 隐私与安全性」，点击「仍要打开」。

### Linux

- Debian / Ubuntu：`sudo apt install ./jiojiopaw-linux-amd64-full.deb`
- Fedora：`sudo dnf install ./jiojiopaw-linux-amd64-full.rpm`（openSUSE 用 `sudo zypper install`）

### TUN 虚拟网卡

首次开启 TUN 时需要管理员授权一次：Windows 与 macOS 上是安装系统组件；Linux 上是给内核网络权限并装一条 polkit 规则（可在设置里撤销）。之后开关 TUN 无需再次授权。Linux 上开着 TUN 时 IP 优选不可用。

## 快速上手

1. 在「订阅管理」点击「添加」，粘贴订阅地址，或导入订阅文件。
2. 在「代理节点」选择节点，可整组测速。
3. 在「控制台」开启系统代理；需要接管全部流量时，改为开启「TUN 虚拟网卡」。

更详细的说明见应用内「系统设置 → 使用指南」。

## 主要功能

- **控制台**：实时速率与流量图；系统代理、运行模式（规则 / 全局 / 直连）、TUN 虚拟网卡、局域网连接、IPv6、故障转移等开关。
- **代理节点**：按分组浏览与测速，延迟分档显示，可隐藏超时节点。
- **订阅管理**：订阅链接与订阅文件，自动或手动更新，拖动排序，可直接编辑订阅内容。
- **节点组合**：手动导入节点并分组管理；从多个来源挑选节点，组成新的组合订阅。
- **分组规则**：内置流媒体、AI 服务、社交媒体、开发者服务等常见服务的预设分组，为每个分组选择使用的节点。
- **链式代理**：入口节点 → 出口节点两跳转发。
- **IP 优选**：经由一个已有节点（前置节点）为 Cloudflare WARP 挑选接入地址，测试后把最好的几个生成为订阅；WARP 账号在页头点击「注册」后于后台逐个注册，可绑定 WARP+ 授权码。
- **连接详情**：实时连接列表，支持搜索与关闭连接。
- **解锁检测**：检测当前线路能否使用常见的 AI、流媒体、音乐、社交、游戏与支付服务。
- **运行日志**：按等级筛选与搜索。
- **系统集成**：托盘菜单、全局快捷键、开机自启、轻量模式、内核与 Geo 数据更新、网络优化。
- **外观**：浅色、深色、粉色三种主题；可更换皮肤（预设图片或自己的图片）；中文与英文界面。

## 支持的协议

**节点类型**（即 mihomo 内核支持的全部类型）：Shadowsocks、ShadowsocksR、VMess、VLESS、Trojan、Hysteria、Hysteria2、TUIC、WireGuard、AnyTLS、SOCKS5、HTTP(S)、Snell、SSH、Mieru、ShadowQUIC、GOST Relay、Sudoku、MASQUE、TrustTunnel、OpenVPN、Tailscale、ZeroTier、EasyTier。

- **订阅格式**：Clash / mihomo 配置（YAML）、分享链接列表（明文或 Base64），以及 Surge 配置与 Quantumult X 节点（只取其中的节点，分组与规则用 PAW 的）。机场限制客户端时，PAW 会依次换用常见客户端的标识获取订阅。
- **可直接导入的分享链接**：`vmess://`、`vless://`、`ss://`、`ssr://`、`trojan://`、`hysteria2://`（`hy2://`）、`hysteria://`（`hy://`）、`tuic://`、`anytls://`、`wireguard://`（`wg://`）、`socks5://`、`http://` / `https://`。
- **可导入的配置文件**：sing-box / Xray 的 JSON 配置、SIP008、Surge 配置与 Quantumult X 节点、WireGuard（wg-quick）与 OpenVPN（`.ovpn`）配置文件，在「节点组合 → 节点分组」中导入，可批量。
- 订阅中有内核不认识的协议时：只有部分节点如此，这些节点会被去掉，其余照常可用；全部如此，订阅卡片标出「协议不受支持」。

## 常见问题

**Windows 提示「Windows 已保护你的电脑」**
安装包暂未进行代码签名。点击「更多信息」→「仍要运行」；介意的话可以先按下面的「校验下载」确认文件没有被改动。

**macOS 提示「已损坏，无法打开」**
在终端执行下面的命令后重新打开：

```bash
xattr -dr com.apple.quarantine /Applications/PAW.app
```

**开启 TUN 时提示系统组件需要安装、更新或修复**
TUN 需要一个以系统权限运行的组件。点击「安装并开启」（或「更新并开启」「修复并开启」）并完成一次授权；也可在「系统设置 → 系统与兼容性」的「系统组件（TUN）」一行点击「修复」。

**开启系统代理后无法上网**
混合端口可能被其他程序（例如另一个代理客户端）占用。在「端口设置」中更换端口，或关闭占用该端口的程序后重试。

**订阅添加或更新失败**
提示「订阅服务器的证书校验失败」时，仅在信任该服务器时点击「忽略并重试」。更新失败时，「更新」会自动改为经代理重试，也可在右键菜单中直接选择「经代理更新」；失败原因记录在「运行日志 → 应用日志」中。

## 更新

在「系统设置」的「当前版本」一行检查并安装新版本：有新版本时显示「新版本 x.y.z」与「立即更新」，点击后自动下载并安装，订阅与设置会保留；Linux 的 deb / rpm 安装时会请求一次管理员授权。新版本同时发布在 [Releases](https://github.com/JioJioStudio404/PAW/releases) 页面，也可以下载后覆盖安装。mihomo 内核与 Geo 数据可在应用内单独更新。

## 校验下载

[Releases](https://github.com/JioJioStudio404/PAW/releases) 页面每个文件旁都列出了 SHA-256。下载后计算文件的 SHA-256 与之对照，一致即为原版文件：

- Windows：`certutil -hashfile <文件> SHA256`
- macOS：`shasum -a 256 <文件>`
- Linux：`sha256sum <文件>`

应用内更新下载的安装包带 [minisign](https://github.com/jedisct1/minisign) 签名，安装前由应用自动校验。签名公钥（key id `AC7B75EDC3AA18AA`，即本仓库的 [`minisign.pub`](minisign.pub)）为 `RWSqGKrD7XV7rNL+zlQiOFa5fLfJxUAlYeOSFQ6Q8+9Rv7Y1f3vPspZ8`。

## 反馈

- **问题与建议**：请提 [Issue](https://github.com/JioJioStudio404/PAW/issues)。
- **安全问题**：请不要公开提 Issue，通过[私密漏洞报告](https://github.com/JioJioStudio404/PAW/security/advisories/new)提交，或发邮件到 jiojio@jiojio.ai。
- **Pull Request**：暂不接受；之后会根据 Issue 与用户反馈再决定。

## 从源码构建

本仓库的每个提交对应一个发布版本的完整源码（标签与版本同名），不含开发过程中的提交历史。

需要 Rust 1.92、Node.js 24、pnpm 10.12，以及对应平台的 [Tauri 系统依赖](https://tauri.app/start/prerequisites/)。

```bash
pnpm install --frozen-lockfile
pnpm run build
```

技术栈：Tauri v2 · Rust · 原生 JavaScript · Tailwind CSS v4 · CodeMirror 6 · pnpm workspace。

## 许可

爪爪 PAW 以 [GNU 通用公共许可证第 3 版](LICENSE)（GPL-3.0-only）发布。Copyright (C) 2026 JioJioStudio。

- 应用所用第三方组件（包括 mihomo 内核）的许可证、源码地址与署名见 [NOTICE](NOTICE)，安装包中也附带这两个文件。
- 「爪爪」「PAW」名称与 PAW 图标是 JioJioStudio 的商标。GPL 授权的是代码，不包括商标：修改后的版本可以按 GPL 发布，但不能使用这些名称与图标。
- 「解锁检测」中出现的服务名称与图标归各自权利人所有，仅用于标示检测对象，不代表与这些服务存在任何关联。
- 本软件的代码与文档主要借助 AI 编写。软件按「现状」提供，不附带任何明示或暗示的担保；请在遵守所在地法律法规的前提下使用。

## 致谢

- [mihomo](https://github.com/MetaCubeX/mihomo)：代理内核
- [Tauri](https://tauri.app)：桌面应用框架
- [Zephyr](https://github.com/Juwan-Hwang/Zephyr)：本项目的起点
