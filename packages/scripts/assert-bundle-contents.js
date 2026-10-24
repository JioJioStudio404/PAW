#!/usr/bin/env node
// @ts-check

import { createHash } from 'node:crypto';
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  statSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { basename, dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '../..');
const MANAGED = new Set([
  'jiojiopaw-mihomo',
  'jiojiopaw-mihomo.exe',
  'geoip.metadb',
  'GeoSite.dat',
]);
const GEO_NAMES = Object.freeze(['geoip.metadb', 'GeoSite.dat']);
// Windows 包里的服务三件套。以前整个文件里没有一个服务 exe 的名字 ——
// `tauri.windows.conf.json` 丢了 `service/*`,16 道门照样全绿,而 Windows 上非管理员用 TUN
// 只能走服务模式(`service_ipc.rs` 的 `resolve_service_dir` 找不到就报 service-bins-missing)。
const SERVICE_BINARIES = Object.freeze([
  'jiojiopaw-service.exe',
  'jiojiopaw-svc-install.exe',
  'jiojiopaw-svc-uninstall.exe',
]);
// 验收探针不是产品,正式包不得带它(它从 CI artifacts 单独取)。
const ACCEPTANCE_PROBE = 'jiojiopaw-svc-selftest.exe';
// macOS .app 里的 launchd 服务三件套(无扩展名;`Contents/Resources/service/`)。
// 缺了 ⇒ 设置页「安装服务」报 service-bins-missing,开关 TUN 永远要输密码 —— 而其余门照样全绿。
const MAC_SERVICE_BINARIES = Object.freeze([
  'jiojiopaw-service',
  'jiojiopaw-svc-install',
  'jiojiopaw-svc-uninstall',
]);
const MAC_ACCEPTANCE_PROBE = 'jiojiopaw-svc-selftest';
// ⭐ 安装包随附 PAW 自己的许可证与第三方声明(含 mihomo GPL-3.0 的源码地址、
// Zephyr 的 MIT 原文)。[文件名, 文件里必须有的标记] —— 标记防止装进去的是别的同名文件(例如旧的 MIT LICENSE)。
// PAW 以 GPL-3.0-only 发布:LICENSE 是 GNU 官方原文。标记取原文开头两行 —— LGPL / AGPL 的标题不同,
// GPL 第二版的版本行不同,10-13 那份自写的许可声明两行都没有,所以这三种装错都会被拒。
const GPL_V3_MARKER = 'GNU GENERAL PUBLIC LICENSE\n                       Version 3, 29 June 2007';
// https://www.gnu.org/licenses/gpl-3.0.txt 原文的 SHA-256:仓库根目录的 LICENSE 必须逐字节就是它。
const GPL_V3_SHA256 = '3972dc9744f6499f0f9b2dbf76696f2ae7ad8af9b23dde66d6af86c9dfb36986';
const LEGAL_FILES = Object.freeze([
  ['LICENSE', GPL_V3_MARKER],
  ['NOTICE', 'Third Party Notices'],
]);

/** @param {string} path */
function sha256File(path) {
  return createHash('sha256').update(readFileSync(path)).digest('hex');
}

/** @param {string} directory */
function listFiles(directory) {
  const files = [];
  for (const entry of readdirSync(directory, { withFileTypes: true })) {
    const path = resolve(directory, entry.name);
    if (entry.isDirectory()) files.push(...listFiles(path));
    else if (entry.isFile()) files.push(path);
  }
  return files;
}

/**
 * Byte-level pins for the managed assets (07 §14.4). Name-level presence alone would
 * accept any non-empty same-named file; full/portable artifacts must carry the exact
 * bytes resolved by the checked-in core lock and the one release Geo snapshot.
 * @typedef {{sha256: string, bytes: number}} BytePin
 * @typedef {{core: BytePin, geo: Map<string, BytePin>}} AssetPins
 */

/**
 * @param {string} lockPath
 * @param {string} snapshotDirectory
 * @param {string} platform
 * @returns {AssetPins}
 */
function loadPins(lockPath, snapshotDirectory, platform) {
  const lock = JSON.parse(readFileSync(lockPath, 'utf8'));
  const core = lock?.core?.platforms?.[platform]?.binary;
  if (!core || typeof core.sha256 !== 'string' || !Number.isInteger(core.bytes)) {
    throw new Error(`lock ${lockPath} does not pin a core binary for ${platform}`);
  }
  const manifest = JSON.parse(
    readFileSync(resolve(snapshotDirectory, 'assets.snapshot.json'), 'utf8'),
  );
  /** @type {Map<string, BytePin>} */
  const geo = new Map();
  for (const asset of manifest?.assets ?? []) {
    if (typeof asset?.localName === 'string' && typeof asset?.sha256 === 'string') {
      geo.set(asset.localName, { sha256: asset.sha256.toLowerCase(), bytes: asset.bytes });
    }
  }
  for (const name of GEO_NAMES) {
    if (!geo.has(name)) throw new Error(`snapshot manifest does not pin ${name}`);
  }
  return { core: { sha256: core.sha256.toLowerCase(), bytes: core.bytes }, geo };
}

/** @param {string} path @param {BytePin} pin @param {string} label */
function assertPinnedBytes(path, pin, label) {
  const size = statSync(path).size;
  if (Number.isInteger(pin.bytes) && size !== pin.bytes) {
    throw new Error(`${label}: size ${size} B does not match pinned ${pin.bytes} B`);
  }
  const actual = sha256File(path);
  if (actual !== pin.sha256) {
    throw new Error(`${label}: sha256 ${actual} does not match pinned ${pin.sha256}`);
  }
}

/**
 * @param {string} root @param {string} flavor @param {string} platform
 * @param {AssetPins|null} pins
 */
function assertContents(root, flavor, platform, pins) {
  if (!existsSync(root) || !statSync(root).isDirectory()) {
    throw new Error(`artifact extraction root is not a directory: ${root}`);
  }
  if (!['full', 'lite', 'portable'].includes(flavor)) {
    throw new Error(`unsupported flavor: ${flavor}`);
  }
  if (!/^(windows|darwin|linux)-(?:amd64|arm64)$/.test(platform)) {
    throw new Error(`unsupported platform: ${platform}`);
  }

  const files = listFiles(root);
  const byName = new Map();
  for (const path of files) {
    const name = basename(path);
    const existing = byName.get(name) ?? [];
    existing.push(path);
    byName.set(name, existing);
  }
  const presentManaged = [...MANAGED].filter((name) => byName.has(name));

  if (flavor === 'lite') {
    if (presentManaged.length > 0) {
      throw new Error(`Lite artifact contains forbidden core/Geo assets: ${presentManaged.join(', ')}`);
    }
  } else {
    if (!pins) {
      throw new Error(`${flavor} verification requires --lock and --snapshot byte pins (07 §14.4)`);
    }
    const coreName = platform.startsWith('windows-') ? 'jiojiopaw-mihomo.exe' : 'jiojiopaw-mihomo';
    const required = [coreName, ...GEO_NAMES];
    const missing = required.filter((name) => !byName.has(name));
    if (missing.length > 0) {
      throw new Error(`${flavor} artifact is missing: ${missing.join(', ')}`);
    }
    for (const name of required) {
      const matches = byName.get(name) ?? [];
      if (matches.length !== 1) {
        throw new Error(`${flavor} artifact contains ${matches.length} copies of ${name}`);
      }
      if (statSync(matches[0]).size === 0) {
        throw new Error(`${flavor} artifact contains an empty ${name}`);
      }
    }
    const wrongCore = coreName.endsWith('.exe') ? 'jiojiopaw-mihomo' : 'jiojiopaw-mihomo.exe';
    if (byName.has(wrongCore)) {
      throw new Error(`${flavor} artifact contains a core for the wrong platform: ${wrongCore}`);
    }
    // 07 §14.4: byte-level reconciliation against the checked-in lock and the one
    // release snapshot — "a non-empty same-named file" is diagnostics, not proof.
    assertPinnedBytes(byName.get(coreName)[0], pins.core, `${flavor} ${coreName}`);
    for (const name of GEO_NAMES) {
      const pin = pins.geo.get(name);
      if (!pin) throw new Error(`snapshot manifest does not pin ${name}`);
      assertPinnedBytes(byName.get(name)[0], pin, `${flavor} ${name}`);
    }
  }

  // 安装包(完整版 / 精简版)带 LICENSE 与 NOTICE;便携版不再发布,不要求。
  if (flavor !== 'portable') {
    for (const [name, marker] of LEGAL_FILES) {
      const matches = byName.get(name) ?? [];
      if (matches.length !== 1 || statSync(matches[0]).size === 0) {
        throw new Error(`${flavor} artifact must contain exactly one non-empty ${name} (found ${matches.length})`);
      }
      if (!readFileSync(matches[0], 'utf8').replace(/\r\n/g, '\n').includes(marker)) {
        throw new Error(`${flavor} ${name} is not PAW's own file (no "${marker.split('\n')[0]}")`);
      }
    }
  }

  if (platform.startsWith('windows-')) {
    const loopback = byName.get('enableLoopback.exe') ?? [];
    if (loopback.length !== 1 || statSync(loopback[0]).size === 0) {
      throw new Error('Windows artifact must contain one non-empty enableLoopback.exe');
    }
    for (const name of SERVICE_BINARIES) {
      const matches = byName.get(name) ?? [];
      if (matches.length !== 1 || statSync(matches[0]).size === 0) {
        throw new Error(
          `Windows ${flavor} artifact must contain exactly one non-empty ${name} (found ${matches.length})`,
        );
      }
      // 便携版没有 Tauri 资源目录,`resolve_service_dir` 只能靠「exe 所在目录」那个候选找到它们。
      if (flavor === 'portable' && dirname(matches[0]) !== root) {
        throw new Error(`Windows portable: ${name} must sit next to jiojiopaw.exe, found ${matches[0]}`);
      }
    }
    if (byName.has(ACCEPTANCE_PROBE)) {
      throw new Error(`Windows ${flavor} artifact ships the acceptance probe ${ACCEPTANCE_PROBE}`);
    }
  }

  if (platform.startsWith('darwin-')) {
    for (const name of MAC_SERVICE_BINARIES) {
      const matches = byName.get(name) ?? [];
      if (matches.length !== 1 || statSync(matches[0]).size === 0) {
        throw new Error(
          `macOS ${flavor} artifact must contain exactly one non-empty ${name} (found ${matches.length})`,
        );
      }
    }
    if (byName.has(MAC_ACCEPTANCE_PROBE)) {
      throw new Error(`macOS ${flavor} artifact ships the acceptance probe ${MAC_ACCEPTANCE_PROBE}`);
    }
  }
}

/**
 * 仓库根目录的 LICENSE 必须逐字节是 GPL-3.0 官方原文(随安装包装进去的正是这个文件)。
 * @param {Buffer} bytes
 */
function assertRepoLicense(bytes) {
  const digest = createHash('sha256').update(bytes).digest('hex');
  if (digest !== GPL_V3_SHA256) {
    throw new Error(`LICENSE is not the verbatim GPL-3.0 text (sha256 ${digest}, expected ${GPL_V3_SHA256})`);
  }
}

function selfTest() {
  const directory = mkdtempSync(resolve(tmpdir(), 'jiojiopaw-artifact-policy-'));
  try {
    const write = (/** @type {string} */ name, /** @type {string} */ content) => {
      const path = resolve(directory, name);
      mkdirSync(dirname(path), { recursive: true });
      writeFileSync(path, content);
    };
    /** @param {string} content @returns {BytePin} */
    const pinOf = (content) => ({
      sha256: createHash('sha256').update(content).digest('hex'),
      bytes: content.length,
    });
    write('app/resources/jiojiopaw-mihomo.exe', 'core-bytes-1234');
    write('app/resources/geoip.metadb', 'geoip-bytes-1234');
    write('app/resources/GeoSite.dat', 'geosite-bytes-1234');
    write('app/resources/enableLoopback.exe', 'loopback');
    write('app/resources/LICENSE', GPL_V3_MARKER);
    write('app/resources/NOTICE', '# Third Party Notices');
    // 服务三件套放在根目录:安装包(递归找)与便携版(必须在 exe 旁)两种判据都满足。
    for (const name of SERVICE_BINARIES) write(name, name);
    /** @type {AssetPins} */
    const pins = {
      core: pinOf('core-bytes-1234'),
      geo: new Map([
        ['geoip.metadb', pinOf('geoip-bytes-1234')],
        ['GeoSite.dat', pinOf('geosite-bytes-1234')],
      ]),
    };
    assertContents(directory, 'full', 'windows-amd64', pins);
    assertContents(directory, 'portable', 'windows-amd64', pins);

    // The load-bearing negative (07 §14.4): same length, different bytes. A verifier
    // degraded to name/size checks passes every other case here and fails only this one.
    write('app/resources/geoip.metadb', 'geoip-bytes-1233');
    let tamperRejected = false;
    try {
      assertContents(directory, 'full', 'windows-amd64', pins);
    } catch (error) {
      tamperRejected = /sha256/.test(String(error));
    }
    if (!tamperRejected) {
      throw new Error('same-length byte tamper was not rejected as a hash mismatch');
    }
    write('app/resources/geoip.metadb', 'geoip-bytes-1234');

    // ⭐ 负例:每个服务 exe 缺失都要红;验收探针混进来要红;
    //    便携版里服务 exe 不在 exe 旁要红。
    /** @param {string} label @param {() => void} run @param {string} reason */
    const mustReject = (label, run, reason) => {
      let rejected = false;
      try {
        run();
      } catch (error) {
        rejected = String(error).includes(reason);
      }
      if (!rejected) throw new Error(`service binary negative test failed: ${label}`);
    };
    for (const name of SERVICE_BINARIES) {
      rmSync(resolve(directory, name));
      for (const flavor of ['full', 'portable']) {
        mustReject(`${flavor} without ${name}`, () => assertContents(directory, flavor, 'windows-amd64', pins), name);
      }
      write(name, name);
    }
    write(ACCEPTANCE_PROBE, 'probe');
    mustReject('acceptance probe shipped', () => assertContents(directory, 'full', 'windows-amd64', pins), "acceptance probe");
    rmSync(resolve(directory, ACCEPTANCE_PROBE));
    rmSync(resolve(directory, SERVICE_BINARIES[0]));
    write(`app/resources/${SERVICE_BINARIES[0]}`, SERVICE_BINARIES[0]);
    assertContents(directory, 'full', 'windows-amd64', pins); // 安装包:放在资源目录里是对的
    mustReject('portable service exe nested', () => assertContents(directory, 'portable', 'windows-amd64', pins), "next to jiojiopaw.exe");
    rmSync(resolve(directory, `app/resources/${SERVICE_BINARIES[0]}`));
    write(SERVICE_BINARIES[0], SERVICE_BINARIES[0]);

    // ⭐ 负例:缺 LICENSE / NOTICE 要红;LICENSE 是别的(例如旧的 MIT 文本)也要红。
    for (const [name] of LEGAL_FILES) {
      rmSync(resolve(directory, `app/resources/${name}`));
      mustReject(`full without ${name}`, () => assertContents(directory, 'full', 'windows-amd64', pins), name);
      write(`app/resources/${name}`, name === 'LICENSE' ? GPL_V3_MARKER : '# Third Party Notices');
    }
    // 装错许可证的四种样子都要拒:MIT、10-13 那份自写声明、LGPL 第三版、GPL 第二版。
    for (const [label, wrong] of [
      ['an MIT LICENSE', 'MIT License'],
      ['the old self-written PAW License', '爪爪 PAW 许可声明 / PAW License'],
      ['the LGPL-3.0 text', 'GNU LESSER GENERAL PUBLIC LICENSE\n                       Version 3, 29 June 2007'],
      ['the GPL-2.0 text', 'GNU GENERAL PUBLIC LICENSE\n                       Version 2, June 1991'],
    ]) {
      write('app/resources/LICENSE', wrong);
      mustReject(`${label} instead of GPL-3.0`, () => assertContents(directory, 'full', 'windows-amd64', pins), "is not PAW's own file");
    }
    // Windows 上检出的文件可能是 CRLF:同一份原文换成 CRLF 仍然要认。
    write('app/resources/LICENSE', GPL_V3_MARKER.replace(/\n/g, '\r\n'));
    assertContents(directory, 'full', 'windows-amd64', pins);
    write('app/resources/LICENSE', GPL_V3_MARKER);

    let pinsRequired = false;
    try {
      assertContents(directory, 'full', 'windows-amd64', null);
    } catch {
      pinsRequired = true;
    }
    if (!pinsRequired) throw new Error('full verification without byte pins was accepted');

    rmSync(resolve(directory, 'app/resources/jiojiopaw-mihomo.exe'));
    rmSync(resolve(directory, 'app/resources/geoip.metadb'));
    rmSync(resolve(directory, 'app/resources/GeoSite.dat'));
    assertContents(directory, 'lite', 'windows-amd64', null);
    // 精简版同样要带 LICENSE / NOTICE
    for (const [name, marker] of LEGAL_FILES) {
      rmSync(resolve(directory, `app/resources/${name}`));
      mustReject(`lite without ${name}`, () => assertContents(directory, 'lite', 'windows-amd64', null), name);
      write(`app/resources/${name}`, marker);
    }
    // Lite 同样经 `service/*` 带服务三件套,缺了同样要红。
    rmSync(resolve(directory, SERVICE_BINARIES[1]));
    mustReject('lite without a service binary', () => assertContents(directory, 'lite', 'windows-amd64', null), SERVICE_BINARIES[1]);
    write(SERVICE_BINARIES[1], SERVICE_BINARIES[1]);

    write('app/resources/GeoSite.dat', 'geosite-bytes-1234');
    let liteRejected = false;
    try {
      assertContents(directory, 'lite', 'windows-amd64', null);
    } catch {
      liteRejected = true;
    }
    if (!liteRejected) throw new Error('Lite negative test failed');

    let fullRejected = false;
    try {
      assertContents(directory, 'full', 'windows-amd64', pins);
    } catch {
      fullRejected = true;
    }
    if (!fullRejected) throw new Error('Full missing-assets negative test failed');

    // ── darwin 夹具───────────────────────────────────────────
    //
    // ⛔ 到 2026-08-18 为止,上面每一条自测都只传 `windows-amd64`。判据本身支持 darwin
    //    (`:104` 的正则、下面的 `coreName` 分支),发版脚本也确实用真实平台名调用它 ——
    //    但 **darwin 分支从未被自测覆盖**:核名无 `.exe`、无 `enableLoopback.exe` 这两条差异,
    //    没有任何一条用例走到过。
    //
    // ⭐ 这是「**判据的覆盖面 = 夹具的覆盖面**」的 Mac 方向:
    //    判据没坏,但**它的自测不会告诉你它坏了**。
    //
    // ⚠ 光加一条「darwin 能过」的正向用例不够 —— 那只证明它不炸。必须同时证明
    //    它**分得清平台**:把 Windows 的核名喂给 darwin 必须被拒,反之亦然。
    rmSync(resolve(directory, 'app/resources/GeoSite.dat'));
    for (const darwinPlatform of ['darwin-amd64', 'darwin-arm64']) {
      write('app/resources/jiojiopaw-mihomo', 'core-bytes-1234');
      write('app/resources/geoip.metadb', 'geoip-bytes-1234');
      write('app/resources/GeoSite.dat', 'geosite-bytes-1234');
      for (const name of MAC_SERVICE_BINARIES) write(`app/resources/service/${name}`, `${name}-bytes`);
      assertContents(directory, 'full', darwinPlatform, pins);
      assertContents(directory, 'portable', darwinPlatform, pins);

      // ⭐ 负向 a:.app 里少了一件服务程序 ⇒ 必须拒(否则「安装服务」在用户机上才发现缺件)。
      rmSync(resolve(directory, 'app/resources/service/jiojiopaw-svc-install'));
      let missingServiceRejected = false;
      try {
        assertContents(directory, 'full', darwinPlatform, pins);
      } catch (error) {
        missingServiceRejected = /jiojiopaw-svc-install/.test(String(error));
      }
      if (!missingServiceRejected) {
        throw new Error(`${darwinPlatform}: an app without the launchd service installer was accepted`);
      }
      write('app/resources/service/jiojiopaw-svc-install', 'jiojiopaw-svc-install-bytes');
      // ⭐ 负向 b:验收探针混进正式包 ⇒ 必须拒。
      write('app/resources/service/jiojiopaw-svc-selftest', 'probe');
      let probeRejected = false;
      try {
        assertContents(directory, 'full', darwinPlatform, pins);
      } catch (error) {
        probeRejected = /jiojiopaw-svc-selftest/.test(String(error));
      }
      if (!probeRejected) {
        throw new Error(`${darwinPlatform}: the acceptance probe was accepted inside a release app`);
      }
      rmSync(resolve(directory, 'app/resources/service/jiojiopaw-svc-selftest'));

      // ⭐ 负向 1:darwin 产物里放的是 Windows 的核名 ⇒ 必须报缺 `jiojiopaw-mihomo`。
      rmSync(resolve(directory, 'app/resources/jiojiopaw-mihomo'));
      write('app/resources/jiojiopaw-mihomo.exe', 'core-bytes-1234');
      let wrongCoreRejected = false;
      try {
        assertContents(directory, 'full', darwinPlatform, pins);
      } catch (error) {
        wrongCoreRejected = /jiojiopaw-mihomo/.test(String(error));
      }
      if (!wrongCoreRejected) {
        throw new Error(`${darwinPlatform}: Windows core name was accepted for a darwin artifact`);
      }

      // ⭐ 负向 2:反方向 —— Windows 产物里只有无扩展名的核 ⇒ 必须报缺 `.exe`。
      rmSync(resolve(directory, 'app/resources/jiojiopaw-mihomo.exe'));
      write('app/resources/jiojiopaw-mihomo', 'core-bytes-1234');
      let wrongCoreRejectedWin = false;
      try {
        assertContents(directory, 'full', 'windows-amd64', pins);
      } catch (error) {
        wrongCoreRejectedWin = /jiojiopaw-mihomo\.exe/.test(String(error));
      }
      if (!wrongCoreRejectedWin) {
        throw new Error(`${darwinPlatform}: darwin core name was accepted for a windows artifact`);
      }

      // lite:darwin 上同样不得携带受管资产。
      rmSync(resolve(directory, 'app/resources/jiojiopaw-mihomo'));
      rmSync(resolve(directory, 'app/resources/geoip.metadb'));
      rmSync(resolve(directory, 'app/resources/GeoSite.dat'));
      assertContents(directory, 'lite', darwinPlatform, null);
    }
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
}

function main() {
  selfTest();
  const argv = process.argv.slice(2);
  if (argv.includes('--check')) {
    const license = readFileSync(resolve(ROOT, 'LICENSE'));
    assertRepoLicense(license);
    // 负向对照:改动一个字节必须被拒,证明上面那一行真的在比对。
    const tampered = Buffer.from(license);
    tampered[tampered.length - 2] ^= 1;
    let tamperedRejected = false;
    try {
      assertRepoLicense(tampered);
    } catch (error) {
      tamperedRejected = String(error).includes('not the verbatim GPL-3.0 text');
    }
    if (!tamperedRejected) throw new Error('a one-byte change to LICENSE was not rejected');
    console.log('OK — extracted artifact content policy self-test passed (incl. byte pins); LICENSE is the verbatim GPL-3.0 text.');
    return;
  }
  const value = (/** @type {string} */ name) => {
    const index = argv.indexOf(name);
    return index >= 0 ? argv[index + 1] : undefined;
  };
  const root = value('--root');
  const flavor = value('--flavor');
  const platform = value('--platform');
  if (!root || !flavor || !platform) {
    throw new Error('--root, --flavor, and --platform are required');
  }
  const lockPath = value('--lock');
  const snapshotDirectory = value('--snapshot');
  let pins = null;
  if (flavor !== 'lite') {
    if (!lockPath || !snapshotDirectory) {
      throw new Error('--lock and --snapshot are required for full/portable verification (07 §14.4)');
    }
    pins = loadPins(resolve(ROOT, lockPath), resolve(ROOT, snapshotDirectory), platform);
  }
  assertContents(resolve(ROOT, root), flavor, platform, pins);
  console.log(`OK — ${platform} ${flavor} artifact contents and pinned bytes verified.`);
}

main();
