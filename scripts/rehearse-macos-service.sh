#!/usr/bin/env bash
# macOS 常驻服务彩排 —— 在 CircleCI 的 macOS 虚拟机上**用 sudo 真装一次** launchd 服务,
# 逐条跑验收探针(`jiojiopaw-svc-selftest`),再用两种方式卸干净。
#
# 它证明的是单测证明不了的那一层(S8 的「真机门」里能自动化的部分):
#   · 安装落盘的属主 / 权限位确实是设计那张表;
#   · 三道门(socket 属主 0600 / HMAC / 对端 uid)与防重放在真 launchd 守护进程上成立;
#   · 另一个账户读不到密钥、连不上 socket;
#   · 起核 → 热切 TUN 开 / 关 → 冷路径起核(带 TUN)→ 停核,全在服务里完成;
#   · 用户目录里的 run_config 被换成符号链接 ⇒ 服务拒读;
#   · **核随服务亡**:SIGKILL 守护进程 ⇒ launchd 连同进程组把核收掉,并按 KeepAlive 拉回守护进程;
#   · 卸载器与守护进程自带的 `--uninstall` 都能清干净。
# 它**不**证明的:用户真机上的授权框、Gatekeeper、带 auto-route 的真实流量(那些要真机验)。
#
# ⚠ TUN 一律 `auto-route: false` —— 只建 utun、不改 CI 虚拟机的路由表,免得把作业自己的网络掐断。
set -euo pipefail
set -x

cd "$(dirname "$0")/.."
repo="$PWD"
label=com.jiojiopaw.service
# 守护进程文件名不再跟标签走(旧路径被系统按路径记住了「不许执行」)。
daemon=/Library/PrivilegedHelperTools/com.jiojiopaw.daemon
legacy_daemon=/Library/PrivilegedHelperTools/com.jiojiopaw.service
svc_root='/Library/Application Support/JioJioPAW/ServiceCore'
run_dir=/var/run/com.jiojiopaw.service
me="$(id -un)"

cargo build --release -p jiojiopaw-service --bins
bin="$repo/target/release"
for b in jiojiopaw-service jiojiopaw-svc-install jiojiopaw-svc-uninstall jiojiopaw-svc-selftest; do
  test -x "$bin/$b"
done

# ── 1. 与发版同一把锁里的 darwin-arm64 内核 ────────────────────────────────────────────
read -r core_repo tag asset sha < <(python3 -c '
import json
lock = json.load(open("packages/scripts/bundled-assets.lock.json", encoding="utf-8"))["core"]
p = lock["platforms"]["darwin-arm64"]
print(lock["repo"], lock["tag"], p["asset"], p["binary"]["sha256"])')
work="$(mktemp -d)"
curl -fsSL --retry 3 -o "$work/core.gz" "https://github.com/$core_repo/releases/download/$tag/$asset"
gunzip -c "$work/core.gz" > "$work/jiojiopaw-mihomo"
chmod +x "$work/jiojiopaw-mihomo"
echo "$sha  $work/jiojiopaw-mihomo" | shasum -a 256 -c -

# ── 2. 「用户」的 core 目录与配置 ─────────────────────────────────────────────────────
core_dir="$HOME/jjp-rehearsal-core"
rm -rf "$core_dir"
mkdir -p "$core_dir"
write_config() { # $1 = true | false
  cat > "$core_dir/run_config.yaml" <<EOF
mixed-port: 17890
allow-lan: false
mode: rule
log-level: info
ipv6: false
tun:
  enable: $1
  stack: gvisor
  auto-route: false
  auto-detect-interface: false
proxies: []
rules:
  - MATCH,DIRECT
EOF
}
write_config false
export JJP_SELFTEST_RUN_CONFIG="$core_dir/run_config.yaml"
st="$bin/jiojiopaw-svc-selftest"

install_service() {
  sudo "$bin/jiojiopaw-svc-install" --install-uid "$(id -u)" --core-dir "$core_dir" \
    --core-exe "$work/jiojiopaw-mihomo" --core-sha256 "$sha" --core-version "$tag" "$@"
}
mode_of() { stat -f '%Su %Lp' "$1"; }

# ── 3. 安装 + 落盘权限 ───────────────────────────────────────────────────────────────
install_service
# 独立复审 HIGH:守护进程的 umask(077) 曾让运行目录落成 0700 ⇒ 安装用户连不进目录、GUI 永远连不上服务。
test "$(mode_of "$run_dir")" = "root 755"
test "$(mode_of "$run_dir/control.sock")" = "$me 600"
test "$(mode_of "$run_dir/delay.sock")" = "$me 600"
test "$(mode_of "$run_dir/cancel.sock")" = "$me 600"
test "$(mode_of "$svc_root/ipc.key")" = "$me 400"
test "$(mode_of "$svc_root/work")" = "root 700"
test "$(mode_of "$svc_root/jiojiopaw-mihomo")" = "root 555"
test "$(mode_of "$daemon")" = "root 544"
test "$(mode_of "/Library/LaunchDaemons/$label.plist")" = "root 644"
# 已安装且未给 --reinstall ⇒ 零写入拒绝(退出码 10)
set +e
install_service
code=$?
set -e
test "$code" -eq 10

# ── 4. 三道门 + 防重放 + 别的账户 ───────────────────────────────────────────────────
"$st" status
"$st" version
"$st" badkey
"$st" replay
cp "$st" /tmp/jjp-selftest
chmod 755 /tmp/jjp-selftest
if sudo -u nobody /tmp/jjp-selftest status; then
  echo "⛔ another account read the key and talked to the service"
  exit 1
fi
sudo -u nobody /tmp/jjp-selftest key "$(cat "$svc_root/ipc.key")"

# ── 5. 起核 → 热切 TUN → 冷路径 → 停核 ────────────────────────────────────────────────
"$st" startcore
test "$(mode_of "$run_dir/core")" = "root 700"
"$st" getconfig
"$st" tunstate off
write_config true
"$st" reload tun
"$st" tunstate on
write_config false
"$st" reload
"$st" tunstate off
write_config true
"$st" stopcore
"$st" startcore tun
"$st" tunstate on
"$st" stopcore
write_config false

# ── 6. 符号链接顶替用户配置 ⇒ 服务拒读 ────────────────────────────────────────────────
mv "$core_dir/run_config.yaml" "$core_dir/real.yaml"
ln -s /etc/hosts "$core_dir/run_config.yaml"
"$st" startfails
rm "$core_dir/run_config.yaml"
mv "$core_dir/real.yaml" "$core_dir/run_config.yaml"

# ── 7. 核随服务亡 + KeepAlive ─────────────────────────────────────────────────────────
"$st" startcore
core_pid="$(pgrep -f 'ServiceCore/jiojiopaw-mihomo')"
sudo launchctl kill SIGKILL "system/$label"
for _ in $(seq 1 40); do
  kill -0 "$core_pid" 2>/dev/null || break
  sleep 0.5
done
if kill -0 "$core_pid" 2>/dev/null; then
  echo "⛔ the core survived its service"
  exit 1
fi
for _ in $(seq 1 40); do
  "$st" status && break
  sleep 0.5
done
"$st" status

# ── 8. 两种卸载都要清干净 ─────────────────────────────────────────────────────────────
assert_gone() {
  if sudo launchctl print "system/$label" >/dev/null 2>&1; then
    echo "⛔ the launchd job is still loaded"
    exit 1
  fi
  test ! -e "/Library/LaunchDaemons/$label.plist"
  test ! -e "$daemon"
  test ! -e "$legacy_daemon"
  test ! -e '/Library/Application Support/JioJioPAW'
  test ! -e "$run_dir"
  if pgrep -f 'ServiceCore/jiojiopaw-mihomo'; then
    echo "⛔ a service core survived the uninstall"
    exit 1
  fi
}
"$st" startcore
sudo "$bin/jiojiopaw-svc-uninstall"
assert_gone
# 旧版本把守护进程装在 $legacy_daemon。放一个假的旧文件(此时目录已由第 3 步建好;
#   第 3 步故意不放 —— 那一步要覆盖「全新系统上还没有这个目录」),重装后它必须被清掉。
sudo cp /usr/bin/true "$legacy_daemon"
install_service
test ! -e "$legacy_daemon"
"$st" status
sudo "$daemon" --uninstall
assert_gone

# ── 9. ⭐ 交付形态 + 隔离标记 ────────────────────────────────
# 1–8 用的是 cargo 原样产物。用户拿到的是:发版脚本对 .app 里每个可执行文件重签过的字节,
# 经微信 / 浏览器下载 ⇒ 带隔离标记;用户在「隐私与安全性」里放行过 App。
# 这一段照发版脚本同一条命令签名、打上「已放行」的隔离标记,在 CI 上复现真机的条件。
app="$work/PAW.app"
svc_dir="$app/Contents/Resources/service"
mkdir -p "$svc_dir"
for b in jiojiopaw-service jiojiopaw-svc-install jiojiopaw-svc-uninstall; do
  cp "$bin/$b" "$svc_dir/$b"
  codesign --force --options runtime --sign - "$svc_dir/$b" # 与 scripts/release-macos.sh 同一条
done
# 0x00c3 = 下载来的(0x03)+ 用户已放行(0x40)+ 0x80;放行过的 App 里的文件就是这个样子。
qtn="00c3;$(printf '%x' "$(date +%s)");WeChat;"
find "$app" -type f -exec xattr -w com.apple.quarantine "$qtn" {} \;
xattr -w com.apple.quarantine "$qtn" "$work/jiojiopaw-mihomo"
xattr -p com.apple.quarantine "$svc_dir/jiojiopaw-service"

install_from_app() { # $1 = 安装器所在的 service 目录;其余参数原样传给安装器
  local dir="$1"
  shift
  sudo "$dir/jiojiopaw-svc-install" --install-uid "$(id -u)" --core-dir "$core_dir" \
    --core-exe "$work/jiojiopaw-mihomo" --core-sha256 "$sha" --core-version "$tag" "$@"
}
no_quarantine() { # 装好的文件上不得有隔离标记
  if sudo xattr -p com.apple.quarantine "$1" >/dev/null 2>&1; then
    echo "⛔ $1 still carries com.apple.quarantine"
    exit 1
  fi
}

# 9a 装置自检:带标记的守护进程直接交给 launchd ⇒ 本机 launchd 拒不拒?两种标记各试一次:
#    00c3 = 用户已放行(放行过的 App 里的文件)· 0083 = 下载来、未放行。
#    拒 ⇒ 装置能复现真机那次,9c 才有意义;都不拒(例如 CI 镜像关了 Gatekeeper)⇒ 如实记下,
#    H1 在这个系统版本上无法证伪,仍以真机 §八 为准。
sw_vers
# Gatekeeper / SIP 的状态决定 9a 的结论能推广到多远:CI 镜像若关了 Gatekeeper,「没被拒」不代表真机也不会。
spctl --status || true
csrutil status || true
probe=com.jiojiopaw.qtn-probe
probe_bin="/Library/PrivilegedHelperTools/$probe"
probe_plist="/Library/LaunchDaemons/$probe.plist"
cat > "$work/probe.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>$probe</string>
	<key>ProgramArguments</key>
	<array>
		<string>$probe_bin</string>
		<string>--exec-check</string>
	</array>
	<key>RunAtLoad</key>
	<true/>
</dict>
</plist>
EOF
gate=not-reproduced
gate_qtn=""
for flags in 00c3 0083; do
  this_qtn="$flags;$(printf '%x' "$(date +%s)");WeChat;"
  sudo cp "$svc_dir/jiojiopaw-service" "$probe_bin"
  sudo xattr -w com.apple.quarantine "$this_qtn" "$probe_bin"
  sudo chown root:wheel "$probe_bin"
  sudo chmod 544 "$probe_bin"
  sudo cp "$work/probe.plist" "$probe_plist"
  sudo chown root:wheel "$probe_plist"
  sudo chmod 644 "$probe_plist"
  set +e
  sudo launchctl bootstrap system "$probe_plist" 2>"$work/probe-bootstrap.err"
  probe_bootstrap=$?
  set -e
  sleep 5
  probe_print="$(sudo launchctl print "system/$probe" 2>&1 || true)"
  echo "$probe_print" | grep -E 'state =|runs =|last exit (code|reason) =' || true
  cat "$work/probe-bootstrap.err" || true
  this_gate=not-reproduced
  if [ "$probe_bootstrap" -ne 0 ] || echo "$probe_print" | grep -q 'OS_REASON_EXEC'; then
    this_gate=reproduced
    if [ "$gate" != reproduced ]; then
      gate=reproduced
      gate_qtn="$this_qtn"
    fi
  fi
  echo "QUARANTINE_GATE[$flags]=$this_gate"
  sudo launchctl bootout "system/$probe" 2>/dev/null || true
  sudo rm -f "$probe_plist" "$probe_bin"
done
echo "QUARANTINE_GATE=$gate"

# 9b 经我们的安装器从带标记的「.app」安装 ⇒ 服务必须在跑,装好的文件上没有隔离标记。
install_from_app "$svc_dir"
"$st" status
for f in "$daemon" "/Library/LaunchDaemons/$label.plist" \
  "$svc_root/jiojiopaw-mihomo"; do
  sudo xattr -l "$f" || true
  no_quarantine "$f"
done

# 9c 只在 9a 能复现时:给装好的守护进程打上标记 ⇒ launchd 拉不起来;--reinstall ⇒ 安装器清标记 ⇒ 在跑。
if [ "$gate" = reproduced ]; then
  sudo xattr -w com.apple.quarantine "$gate_qtn" "$daemon"
  sudo launchctl kickstart -k "system/$label" || true
  sleep 5
  if "$st" status; then
    echo "⛔ a quarantined daemon still ran — 9a said this launchd refuses quarantined programs"
    exit 1
  fi
  install_from_app "$svc_dir" --reinstall
  "$st" status
  no_quarantine "$daemon"
else
  echo "9c skipped: this launchd runs quarantined programs (QUARANTINE_GATE=$gate)"
fi
sudo "$svc_dir/jiojiopaw-svc-uninstall"
assert_gone

# 9d 撤销路径:守护进程一启动就退出 ⇒ 安装器等不到控制 socket ⇒ 必须以 13 失败,
#    报错里带 launchd 的原因,并把安装撤销干净 —— 不能留下一个 KeepAlive 每 10 秒重拉一次的死作业。
dead="$work/Dead.app/Contents/Resources/service"
mkdir -p "$dead"
cp "$svc_dir/jiojiopaw-svc-install" "$dead/jiojiopaw-svc-install"
cp /usr/bin/false "$dead/jiojiopaw-service"
set +e
install_from_app "$dead" 2>"$work/dead-install.err"
dead_code=$?
set -e
cat "$work/dead-install.err"
test "$dead_code" -eq 13
grep -q 'did not start' "$work/dead-install.err"
grep -q 'launchd:' "$work/dead-install.err"
# ②:系统日志原话也要带回(这里的假守护进程是系统自带的 false,不会被拒 ⇒ 应是「没有 ASP 行」,
#   但 `log show` 本身必须跑得起来)。
grep -q 'system log:' "$work/dead-install.err"
if grep -q 'log show failed' "$work/dead-install.err"; then
  echo "⛔ the installer could not read the unified log"
  exit 1
fi
grep -q 'rolled back' "$work/dead-install.err"
assert_gone

echo SERVICE_REHEARSAL_OK
