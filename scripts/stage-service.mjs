import { spawnSync } from 'node:child_process';
import { copyFileSync, mkdirSync, rmSync, statSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

// Windows:SYSTEM 服务三件套(.exe);macOS:launchd 服务三件套(无扩展名)。其它平台没有服务模式。
if (process.platform !== 'win32' && process.platform !== 'darwin') {
  console.log(`stage-service: ${process.platform} has no service mode, skip`);
  process.exit(0);
}
const exe = process.platform === 'win32' ? '.exe' : '';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const profile = process.argv[2] === 'debug' ? 'debug' : 'release';
const cargoArgs = ['build', '-p', 'jiojiopaw-service', '--bins'];
if (profile === 'release') cargoArgs.push('--release');

const built = spawnSync('cargo', cargoArgs, { cwd: root, stdio: 'inherit', shell: false });
if (built.status !== 0) process.exit(built.status ?? 1);

const configuredTarget = process.env.CARGO_TARGET_DIR;
const targetRoot = configuredTarget
  ? path.resolve(root, configuredTarget)
  : path.join(root, 'target');
const sourceDir = path.join(targetRoot, profile);
const destination = path.join(root, 'apps', 'desktop', 'src-tauri', 'service');
mkdirSync(destination, { recursive: true });

// selftest 是真机验收探针,不是产品 —— 正式包(release 档)不带它;
// debug 档保留,供本机开发自测。验收时从 CircleCI 发版任务的 artifacts 取。
// ⚠ 目标目录会跨次保留:release 档必须把上一次 debug 档留下的 selftest 删掉,
//   否则它照样经平台配置的 `service/*` 进包(Windows / macOS 同理)。
const SELFTEST = `jiojiopaw-svc-selftest${exe}`;
const binaries = [
  `jiojiopaw-service${exe}`,
  `jiojiopaw-svc-install${exe}`,
  `jiojiopaw-svc-uninstall${exe}`,
  ...(profile === 'debug' ? [SELFTEST] : []),
];
if (profile === 'release') {
  rmSync(path.join(destination, SELFTEST), { force: true });
}
for (const binary of binaries) {
  const source = path.join(sourceDir, binary);
  const target = path.join(destination, binary);
  if (statSync(source).size === 0) throw new Error(`stage-service: empty binary ${source}`);
  copyFileSync(source, target);
  console.log(`stage-service: ${source} -> ${target}`);
}
