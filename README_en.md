<div align="center">

<img src="apps/desktop/src-tauri/icons/icon.png" alt="PAW" width="112" height="112">

# PAW

**A desktop proxy client built on mihomo**

[![Release](https://badgen.net/github/release/JioJioStudio404/PAW?icon=github&color=cyan)](https://github.com/JioJioStudio404/PAW/releases/latest)
[![Platform](https://badgen.net/badge/platform/Windows%20%7C%20macOS%20%7C%20Linux/08C)](https://github.com/JioJioStudio404/PAW/releases/latest)
[![License](https://badgen.net/badge/license/GPL-3.0/blue)](LICENSE)

[简体中文](README.md) | English

</div>

---

PAW is a free and open-source desktop proxy client for Windows, macOS and Linux, built on the mihomo (Clash Meta) core. Import a subscription, pick a node, and turn on the system proxy or the TUN adapter. You can also import nodes by hand, combine nodes from several subscriptions into a new one, set up rule groups for common services, or pick Cloudflare WARP entry addresses through one of your existing nodes (IP Optimize).

PAW started from Zephyr: I came across the open-source Zephyr project and, since the existing clients did not quite meet my needs, decided to build my own — and that became PAW. The project is young and testing is incomplete: the Linux version has not been tested at all, and the macOS version has not been tested thoroughly either. Most of PAW was developed with Claude 5.5, and I want to state that plainly.

<p align="center">
  <img src="docs/screenshots/console-dark.png" alt="Console (dark theme, Chinese interface)" width="49%">
  <img src="docs/screenshots/console-pink.png" alt="Console (pink theme)" width="49%">
</p>

## Download

Get the latest version from [Releases](https://github.com/JioJioStudio404/PAW/releases/latest).

| System | Requirements | Recommended download |
|:---|:---|:---|
| **Windows** | Windows 10 1809 or later, x64 | `jiojiopaw-windows-amd64-full.exe` (installer); `.msi` for managed deployment |
| **macOS** | macOS 11 or later, Apple Silicon (M-series) | `jiojiopaw-darwin-arm64-full.dmg` |
| **Linux** | x86_64, glibc 2.35 or later (e.g. Ubuntu 22.04+, Debian 12+), WebKitGTK 4.1 | `jiojiopaw-linux-amd64-full.deb` / `.rpm` |

- The packages include the mihomo core and GeoIP / GeoSite data and are ready to use.
- Intel Macs are not supported yet.
- The Linux version is **not tested on real hardware**: it builds, packages and passes the automated checks, but has not been verified on a real device. Please open an issue if something goes wrong.

## Installation

### Windows

1. Run `jiojiopaw-windows-amd64-full.exe` and follow the installer.
2. PAW needs the Microsoft Edge WebView2 runtime. Windows 10 / 11 usually has it; if it is missing, the installer downloads and installs it.

### macOS

1. Open the `.dmg` and drag PAW into the Applications folder.
2. The app is not notarized by Apple. If macOS says the developer cannot be verified the first time you open it, open System Settings → Privacy & Security and click “Open Anyway”.

### Linux

- Debian / Ubuntu: `sudo apt install ./jiojiopaw-linux-amd64-full.deb`
- Fedora: `sudo dnf install ./jiojiopaw-linux-amd64-full.rpm` (openSUSE: `sudo zypper install`)

### TUN adapter

The first time you turn on TUN, PAW needs administrator approval once: on Windows and macOS it installs a system component; on Linux it gives the core the network capability and installs a polkit rule (you can revoke it in Settings). After that, TUN can be turned on and off without approving again. While TUN is on, IP Optimize is not available on Linux.

## Getting started

1. On the Subscriptions page, click “Add” and paste a subscription URL, or import a subscription file.
2. On the Proxies page, pick a node; you can test a whole group’s latency at once.
3. On the Console page, turn on the system proxy. To route all traffic through PAW, turn on the “TUN adapter” instead.

For more, see Settings → User Guide inside the app.

## Features

- **Console**: live speed and traffic chart; switches for the system proxy, mode (rule / global / direct), TUN adapter, LAN connections, IPv6, failover and more.
- **Proxies**: browse and test nodes by group, with tiered latency display and an option to hide timed-out nodes.
- **Subscriptions**: subscription links and files, automatic or manual updates, drag to reorder, and in-place editing of subscription content.
- **Nodes**: import nodes by hand and organize them into groups; pick nodes from several sources to build a combined subscription.
- **Group Rules**: preset groups for common services such as streaming, AI, social media and developer services, with a choice of nodes for each group.
- **Proxy Chain**: two-hop forwarding from an entry node to an exit node.
- **IP Optimize**: picks Cloudflare WARP entry addresses through one of your existing nodes (a front node), tests them and creates a subscription from the best ones; WARP accounts are registered in the background after you click “Register” in the page header, and WARP+ keys can be bound.
- **Connections**: live connection list with search and closing of connections.
- **Unlock Check**: checks whether the current route can reach common AI, streaming, music, social, gaming and payment services.
- **Logs**: filter by level and search.
- **System integration**: tray menu, global shortcuts, launch at startup, lightweight mode, core and Geo data updates, network optimization.
- **Appearance**: light, dark and pink themes; skins (preset pictures or your own); Chinese and English interface.

## Supported protocols

**Node types** (every type the mihomo core supports): Shadowsocks, ShadowsocksR, VMess, VLESS, Trojan, Hysteria, Hysteria2, TUIC, WireGuard, AnyTLS, SOCKS5, HTTP(S), Snell, SSH, Mieru, ShadowQUIC, GOST Relay, Sudoku, MASQUE, TrustTunnel, OpenVPN, Tailscale, ZeroTier, EasyTier.

- **Subscription formats**: Clash / mihomo configurations (YAML), lists of share links (plain or Base64), and Surge configurations and Quantumult X nodes (only the nodes are taken; groups and rules come from PAW). When a provider restricts clients, PAW tries the identifiers of common clients in turn to fetch the subscription.
- **Share links you can import directly**: `vmess://`, `vless://`, `ss://`, `ssr://`, `trojan://`, `hysteria2://` (`hy2://`), `hysteria://` (`hy://`), `tuic://`, `anytls://`, `wireguard://` (`wg://`), `socks5://`, `http://` / `https://`.
- **Configuration files you can import**: sing-box / Xray JSON, SIP008, Surge configurations and Quantumult X nodes, WireGuard (wg-quick) and OpenVPN (`.ovpn`) files, under “Nodes” → “Node groups”, several at once.
- Protocols the core does not recognise: if only some nodes of a subscription use them, those nodes are left out and the rest keep working; if all of them do, the subscription card says “Unsupported protocol”.

## FAQ

**Windows shows “Windows protected your PC”**
The installer is not code-signed yet. Click “More info”, then “Run anyway”; if you prefer, first confirm the file is unmodified as described under “Verifying a download” below.

**macOS says the app “is damaged and can’t be opened”**
Run the following in Terminal and open it again:

```bash
xattr -dr com.apple.quarantine /Applications/PAW.app
```

**Turning on TUN asks to install, update or repair the system component**
TUN needs a component that runs with system rights. Click “Install and turn on” (or “Update and turn on”, “Repair and turn on”) and approve once; you can also click “Repair” on the “System component (TUN)” line under “Settings” → “System & Compatibility”.

**No internet access after turning on the system proxy**
The mixed port may be taken by another program (for example another proxy client). Change the port in “Port settings”, or close the program using it, then try again.

**Adding or updating a subscription fails**
If it says “The subscription server certificate could not be verified”, click “Ignore and retry” only if you trust the server. If an update fails, “Update” automatically retries through the proxy, and you can also choose “Update via proxy” from the right-click menu; the reason is recorded under “Logs” → “App logs”.

## Updates

Check for and install new versions from the “Current version” row in Settings: when one is available it shows “New version x.y.z” and “Update now”, which downloads and installs it; your subscriptions and settings are kept. On Linux, the deb / rpm packages ask for administrator approval once while installing. New versions are also published on the [Releases](https://github.com/JioJioStudio404/PAW/releases) page, where you can download one and install it over the old version. The mihomo core and Geo data can be updated separately inside the app.

## Verifying a download

The [Releases](https://github.com/JioJioStudio404/PAW/releases) page lists the SHA-256 of every file. Compute the SHA-256 of your download and compare; if they match, the file is the original:

- Windows: `certutil -hashfile <file> SHA256`
- macOS: `shasum -a 256 <file>`
- Linux: `sha256sum <file>`

Packages downloaded by the in-app updater carry a [minisign](https://github.com/jedisct1/minisign) signature that the app verifies before installing. The signing key (key id `AC7B75EDC3AA18AA`, also in this repository as [`minisign.pub`](minisign.pub)) is `RWSqGKrD7XV7rNL+zlQiOFa5fLfJxUAlYeOSFQ6Q8+9Rv7Y1f3vPspZ8`.

## Feedback

- **Bugs and suggestions**: please open an [issue](https://github.com/JioJioStudio404/PAW/issues).
- **Security issues**: please do not open a public issue. Use [private vulnerability reporting](https://github.com/JioJioStudio404/PAW/security/advisories/new) or email jiojio@jiojio.ai.
- **Pull requests**: not accepted for now; this will be revisited based on issues and user feedback.

## Building from source

Each commit in this repository is the complete source of one release (the tag has the same name as the version); the development history is not included.

You need Rust 1.92, Node.js 24, pnpm 10.12, and the [Tauri prerequisites](https://tauri.app/start/prerequisites/) for your platform.

```bash
pnpm install --frozen-lockfile
pnpm run build
```

Built with Tauri v2 · Rust · vanilla JavaScript · Tailwind CSS v4 · CodeMirror 6 · pnpm workspace.

## License

PAW is released under the [GNU General Public License, version 3](LICENSE) (GPL-3.0-only). Copyright (C) 2026 JioJioStudio.

- Licenses, source locations and attributions of the third-party components PAW uses (including the mihomo core) are in [NOTICE](NOTICE); both files also ship with the installer.
- The names “爪爪” and “PAW” and the PAW logo are trademarks of JioJioStudio. The GPL licenses the code, not the marks: a modified version may be distributed under the GPL, but not under these names or with this logo.
- Service names and icons shown in Unlock Check belong to their respective owners. They are used only to identify what is being checked and do not imply any affiliation.
- PAW’s code and documentation are written largely with the help of AI. The software is provided “as is”, without warranty of any kind, express or implied. Use it in compliance with the laws and regulations that apply to you.

## Acknowledgements

- [mihomo](https://github.com/MetaCubeX/mihomo): proxy core
- [Tauri](https://tauri.app): desktop application framework
- [Zephyr](https://github.com/Juwan-Hwang/Zephyr): where this project started
