#!/usr/bin/env node
// @ts-check
/**
 * PAW · 托盘 / 窗口图标资产一致性守卫 (§3-P3)
 *
 * ## 为什么有这个脚本
 *
 * 坐实了两个**只看代码看不出来、只有量像素才发现**的缺陷：
 *
 *  1. `tray.rs` 把 `icons/icon.png`（**512×512**）交给 `set_icon`。`tray-icon` 不缩放，
 *     512 的 HICON 由 Windows 外壳在绘制时压到 16px —— 32:1 降采样。代码本身毫无异常，
 *     "icon.png" 这个名字也毫无异常，**只有解码后量一遍尺寸才拦得住**。
 *  2. `icon.ico` 的 `entries()[0]` 是 16×16，而 `tauri-codegen` 的 `new_ico` 无条件取
 *     第一条当 `default_window_icon` ⇒ 任务栏按钮和 Alt+Tab 拿到的是 16px 放大件。
 *     **条目顺序**是一个没人会想到去看的量。
 *
 * 两条都属于「资产长得对、用错了地方」。本脚本把它们变成可自动复现的断言。
 *
 * ## 检查项
 *
 *  1. 12 张托盘位图存在，且**解码后的真实尺寸等于文件名声称的尺寸**（拦第 1 类）。
 *  2. 每张托盘位图的墨迹**两个方向都** ≥ 95% —— 拦「换回带透明边距的字形」，那正是
 *     里「显小」的来源。⭐ 量的是**短边**：爪子是 452:411 的宽扁形，
 *     等比放进正方形后纵向只到 91%，只查长边会漏掉正好那一半问题。
 *  3. **描边像素占比按档归一后必须落在带内**（第二轮）。第一版把描边冻结成
 *     一个常量跨 16/20/24/32 共用，渲染宽度随尺寸线性放大 —— 24px（任务栏按钮）变成
 *     设计意图的 1.5 倍、32px 变成 2 倍，**代码、尺寸、墨迹占比全都正常**，只有真机
 *     肉眼能看出来。归一量 = 暗像素占比 × 档位；描边按档反比缩放时它近似恒定，
 *     冻结时它随档位线性上升，两者可分。
 *  4. `icon.ico` 的**首条是 48×48**，且至少覆盖 {16,20,24,32,48}（拦第 2 类）。
 *  6. Windows 安装包品牌图 4 张（NSIS 竖图 / 页头、WiX 背景 / 横幅）：24 位 BMP、尺寸是安装程序的固定画布、
 *     `tauri.conf.json` 逐项指向它们，且图里有肉垫粉 —— 拦「又换回别人的图」（上游旧竖图就在这里留了半年）。
 *  5. `tray.rs` 的三张常量表逐条指向 `icons/tray/<state>-<size>.png`，
 *     且顺序与 `TRAY_SIZES` 完全一致 —— 拦「表里塞回一张 512」和「档位错位」。
 *
 * 扫描 Rust 源前先剥注释：「只在注释里出现」既不该满足、也不该违反一致性检查。
 *
 * 资产由 `packages/scripts/gen-icons.mjs` 生成（不在 build 流程里，产物入库）。
 *
 * Exit 0 = 一致。Exit 1 = 至少一条违规。
 */

import { readFileSync, existsSync } from 'node:fs';
import { resolve, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import zlib from 'node:zlib';

import { stripComments as stripRustComments } from './rust-source.js';

const HERE = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(HERE, '../..');
const ICONS = resolve(ROOT, 'apps/desktop/src-tauri/icons');
const TRAY_RS = resolve(ROOT, 'apps/desktop/src-tauri/src/tray.rs');

const STATES = ['default', 'tun', 'sysproxy'];
const SIZES = [16, 20, 24, 32];
/** `tauri-codegen` 取 `entries()[0]` 当窗口图标；48 在 100%/150% DPI 下都不需要放大。 */
const ICO_FIRST = 48;
const ICO_REQUIRED = [16, 20, 24, 32, 48];
/** 墨迹占画布的下限，**按短边算**。旧资产纵向只有 80.3%，正是「显小」的来源。 */
const MIN_INK_RATIO = 0.95;
/**
 * 描边像素占比 × 档位 的允许带。
 * 实测（描边按档反比缩放）：16→2.50、20→2.70、24→2.88、32→2.72。
 * 若退回「描边冻结成常量」：24 档约 4.3、32 档约 5.4，超上界当场红。
 * 带留得宽松，只拦这类量级错误，不干涉 A/B/C 三档候选之间的口味调整
 * （A≈1.8、B≈2.7、C≈3.2 都在带内；D 的 stroke=0 会得 0，落在带外 —— 那本来就是
 * 「浅色主题下隐形」的对照项，不该被静默打进包里）。
 */
const STROKE_LOAD_MIN = 1.6;
const STROKE_LOAD_MAX = 3.6;

/** @type {string[]} */
const violations = [];
const fail = (msg) => violations.push(msg);

// ---------------------------------------------------------------- PNG 解码

/** 只支持 8bit RGBA 非交错 —— 生成器只产这一种，遇到别的就是资产来路不明。 */
function decodePng(buf, label) {
  if (buf.readUInt32BE(0) !== 0x89504e47) throw new Error(`${label}: 不是 PNG`);
  let off = 8;
  let w = 0;
  let h = 0;
  const idat = [];
  while (off + 8 <= buf.length) {
    const len = buf.readUInt32BE(off);
    const type = buf.toString('ascii', off + 4, off + 8);
    const data = buf.subarray(off + 8, off + 8 + len);
    if (type === 'IHDR') {
      w = data.readUInt32BE(0);
      h = data.readUInt32BE(4);
      if (data[8] !== 8 || data[9] !== 6 || data[12] !== 0) {
        throw new Error(`${label}: 需要 8bit RGBA 非交错，实际 depth=${data[8]} colorType=${data[9]}`);
      }
    } else if (type === 'IDAT') idat.push(data);
    else if (type === 'IEND') break;
    off += 12 + len;
  }
  const raw = zlib.inflateSync(Buffer.concat(idat));
  const bpp = 4;
  const stride = w * bpp;
  const px = Buffer.alloc(h * stride);
  let p = 0;
  for (let y = 0; y < h; y++) {
    const filter = raw[p++];
    const line = raw.subarray(p, p + stride);
    p += stride;
    const cur = px.subarray(y * stride, (y + 1) * stride);
    const prev = y > 0 ? px.subarray((y - 1) * stride, y * stride) : Buffer.alloc(stride);
    for (let x = 0; x < stride; x++) {
      const a = x >= bpp ? cur[x - bpp] : 0;
      const b = prev[x];
      const c = x >= bpp ? prev[x - bpp] : 0;
      let v = line[x];
      if (filter === 1) v += a;
      else if (filter === 2) v += b;
      else if (filter === 3) v += (a + b) >> 1;
      else if (filter === 4) {
        const pa = Math.abs(b - c);
        const pb = Math.abs(a - c);
        const pc = Math.abs(a + b - 2 * c);
        v += pa <= pb && pa <= pc ? a : pb <= pc ? b : c;
      } else if (filter !== 0) throw new Error(`${label}: 未知 PNG filter ${filter}`);
      cur[x] = v & 0xff;
    }
  }
  return { w, h, px };
}

/** 墨迹包围盒占画布的比例，取**两个方向里较小的那个**。 */
function inkRatio({ w, h, px }) {
  let x0 = w;
  let y0 = h;
  let x1 = -1;
  let y1 = -1;
  for (let y = 0; y < h; y++) {
    for (let x = 0; x < w; x++) {
      if (px[(y * w + x) * 4 + 3] > 8) {
        if (x < x0) x0 = x;
        if (x > x1) x1 = x;
        if (y < y0) y0 = y;
        if (y > y1) y1 = y;
      }
    }
  }
  if (x1 < 0) return 0;
  return Math.min((x1 - x0 + 1) / w, (y1 - y0 + 1) / h);
}

/**
 * 描边负载 = 暗像素占画布的比例 × 档位。
 *
 * 暗像素 ≈ 外轮廓描边（`#111111` 及其抗锯齿过渡）。描边**渲染宽度**恒定时，
 * 暗像素数 ∝ 周长 ∝ size，占比 ∝ 1/size，于是「占比 × size」近似恒定；
 * 描边被冻结成画布比例时，宽度 ∝ size，占比恒定，「占比 × size」随档位线性上升。
 * 这一个标量就把两种做法分开了。
 */
function strokeLoad({ w, h, px }) {
  let dark = 0;
  for (let i = 0; i < w * h; i++) {
    if (px[i * 4 + 3] < 128) continue;
    const lum = 0.299 * px[i * 4] + 0.587 * px[i * 4 + 1] + 0.114 * px[i * 4 + 2];
    if (lum < 96) dark++;
  }
  return (dark / (w * h)) * Math.max(w, h);
}

// ---------------------------------------------------------------- 1 + 2 托盘位图

for (const state of STATES) {
  for (const size of SIZES) {
    const rel = `tray/${state}-${size}.png`;
    const file = resolve(ICONS, rel);
    if (!existsSync(file)) {
      fail(`缺少托盘位图 icons/${rel}`);
      continue;
    }
    let img;
    try {
      img = decodePng(readFileSync(file), `icons/${rel}`);
    } catch (e) {
      fail(String(e instanceof Error ? e.message : e));
      continue;
    }
    if (img.w !== size || img.h !== size) {
      fail(`icons/${rel} 文件名声称 ${size}×${size}，实际 ${img.w}×${img.h} —— 这正是图标用错尺寸的形状`);
    }
    const ratio = inkRatio(img);
    if (ratio < MIN_INK_RATIO) {
      fail(
        `icons/${rel} 墨迹短边只占画布 ${(ratio * 100).toFixed(1)}%（下限 ${MIN_INK_RATIO * 100}%）` +
          ` —— 留白会让图标在托盘/任务栏里显得比邻居小（§1.4、§9）`,
      );
    }
    const load = strokeLoad(img);
    if (load < STROKE_LOAD_MIN || load > STROKE_LOAD_MAX) {
      fail(
        `icons/${rel} 描边负载 ${load.toFixed(2)}，超出 [${STROKE_LOAD_MIN}, ${STROKE_LOAD_MAX}]` +
          ` —— 偏高通常意味着描边被冻结成画布比例、在大档位被线性放大；` +
          `偏低意味着描边细到在小尺寸下留不住`,
      );
    }
  }
}

// ---------------------------------------------------------------- 3 icon.ico

const icoPath = resolve(ICONS, 'icon.ico');
if (!existsSync(icoPath)) {
  fail('缺少 icons/icon.ico');
} else {
  const ico = readFileSync(icoPath);
  const count = ico.readUInt16LE(4);
  if (ico.readUInt16LE(2) !== 1 || count === 0) {
    fail('icons/icon.ico 不是有效的 ICO（type 必须为 1 且至少一条）');
  } else {
    const sizes = [];
    for (let i = 0; i < count; i++) {
      const o = 6 + i * 16;
      sizes.push(ico[o] === 0 ? 256 : ico[o]);
    }
    if (sizes[0] !== ICO_FIRST) {
      fail(
        `icons/icon.ico 首条是 ${sizes[0]}×${sizes[0]}，必须是 ${ICO_FIRST}×${ICO_FIRST}：` +
          `tauri-codegen 的 new_ico 无条件取 entries()[0] 当 default_window_icon，` +
          `首条即任务栏按钮与 Alt+Tab 的实际来源`,
      );
    }
    for (const need of ICO_REQUIRED) {
      if (!sizes.includes(need)) fail(`icons/icon.ico 缺少 ${need}×${need} 条目（现有 ${sizes.join('/')}）`);
    }
  }
}

// ---------------------------------------------------------------- 4 tray.rs 常量表

if (!existsSync(TRAY_RS)) {
  fail('找不到 apps/desktop/src-tauri/src/tray.rs');
} else {
  // 剥注释：只在注释里出现既不该满足也不该违反检查
  // 走共享 Rust 词法器（以前的私有正则把字符串里的 `//` 也当注释截到行尾）。
  const src = stripRustComments(readFileSync(TRAY_RS, 'utf8'));

  const declared = src.match(/const\s+TRAY_SIZES\s*:\s*\[u32;\s*4\]\s*=\s*\[([^\]]*)\]/);
  if (!declared) {
    fail('tray.rs 里找不到 `const TRAY_SIZES: [u32; 4]`');
  } else {
    const got = declared[1]
      .split(',')
      .map((s) => Number(s.trim()))
      .filter((n) => Number.isFinite(n));
    if (got.join(',') !== SIZES.join(',')) {
      fail(`tray.rs 的 TRAY_SIZES = [${got.join(', ')}]，本脚本按 [${SIZES.join(', ')}] 校验，两边必须同步`);
    }
  }

  for (const state of STATES) {
    const name = `TRAY_${state.toUpperCase()}`;
    const block = src.match(new RegExp(`const\\s+${name}\\s*:\\s*\\[&\\[u8\\];\\s*4\\]\\s*=\\s*\\[([\\s\\S]*?)\\];`));
    if (!block) {
      fail(`tray.rs 里找不到常量表 ${name}`);
      continue;
    }
    const paths = [...block[1].matchAll(/include_bytes!\(\s*"([^"]+)"\s*\)/g)].map((m) => m[1]);
    const want = SIZES.map((s) => `../icons/tray/${state}-${s}.png`);
    if (paths.join('|') !== want.join('|')) {
      fail(
        `tray.rs 的 ${name} 与档位不匹配：\n    实际 ${paths.join(', ') || '(空)'}\n    期望 ${want.join(', ')}`,
      );
    }
  }
}

// ---------------------------------------------------------------- 6 macOS 菜单栏模板图(M-10)
//
// 这三张只被 macOS 的代码引用(`tray.rs` 里 `cfg(target_os = "macos")`)——
// Windows / Linux 的编译与测试**碰不到**它们,缺了、变彩色了都只有 Mac 构建才会发现。
// ⇒ 在这里查:在不在、36×36、**单色**(template image 只看 alpha,颜色必须全黑)、三态形状可区分、
//   tray.rs 真的指向它们。

const MAC_STATES = ['default', 'sysproxy', 'tun'];
const MAC_SIZE = 36;
/** @type {Record<string, {w:number,h:number,px:Buffer}>} */
const macImgs = {};
for (const state of MAC_STATES) {
  const rel = `tray/mac-${state}.png`;
  const file = resolve(ICONS, rel);
  if (!existsSync(file)) {
    fail(`缺少 macOS 模板图 icons/${rel}`);
    continue;
  }
  let img;
  try {
    img = decodePng(readFileSync(file), `icons/${rel}`);
  } catch (e) {
    fail(String(e instanceof Error ? e.message : e));
    continue;
  }
  if (img.w !== MAC_SIZE || img.h !== MAC_SIZE) {
    fail(`icons/${rel} 应为 ${MAC_SIZE}×${MAC_SIZE}(18pt 的 @2x),实际 ${img.w}×${img.h}`);
  }
  let colored = 0;
  let ink = 0;
  for (let i = 0; i < img.w * img.h; i++) {
    const a = img.px[i * 4 + 3];
    if (a === 0) continue;
    ink++;
    if (img.px[i * 4] > 8 || img.px[i * 4 + 1] > 8 || img.px[i * 4 + 2] > 8) colored++;
  }
  if (colored > 0) {
    fail(`icons/${rel} 有 ${colored} 个非黑像素 —— template image 只看 alpha,彩色在菜单栏上会被系统当成错误的着色基准`);
  }
  if (ink < img.w * img.h * 0.08) fail(`icons/${rel} 几乎是空的(墨迹 ${ink} 像素)`);
  macImgs[state] = img;
}
// 三态必须靠形状区分得开:两两 alpha 差异(像素级)不得过小。
for (let i = 0; i < MAC_STATES.length; i++) {
  for (let j = i + 1; j < MAC_STATES.length; j++) {
    const a = macImgs[MAC_STATES[i]];
    const b = macImgs[MAC_STATES[j]];
    if (!a || !b || a.w !== b.w || a.h !== b.h) continue;
    let diff = 0;
    for (let k = 0; k < a.w * a.h; k++) {
      if (Math.abs(a.px[k * 4 + 3] - b.px[k * 4 + 3]) > 96) diff++;
    }
    if (diff < a.w * a.h * 0.05) {
      fail(`macOS 模板图 ${MAC_STATES[i]} 与 ${MAC_STATES[j]} 形状几乎一样(差异 ${diff} 像素)—— 单色之后只剩形状能区分模式`);
    }
  }
}
if (existsSync(TRAY_RS)) {
  const src = stripRustComments(readFileSync(TRAY_RS, 'utf8'));
  const fn = src.match(/fn mac_template_icon_bytes\([\s\S]*?\n\}/);
  if (!fn) {
    fail('tray.rs 里找不到 `mac_template_icon_bytes` —— macOS 托盘又回到彩色图了?');
  } else {
    for (const state of MAC_STATES) {
      if (!fn[0].includes(`../icons/tray/mac-${state}.png`)) fail(`tray.rs 的 mac_template_icon_bytes 没有指向 mac-${state}.png`);
    }
    if (!/set_icon_with_as_template\(\s*Some\(image\),\s*true\s*\)/.test(src)) {
      fail('tray.rs 切换图标时没有「图 + 模板」一起设 —— 不设模板,单色图在深色菜单栏上是黑的');
    }
    if (!/icon_as_template\(\s*true\s*\)/.test(src)) fail('tray.rs 建托盘时初始图标没设为模板');
  }
}

// ---------------------------------------------------------------- Windows 安装包品牌图

const TAURI_CONF = resolve(ROOT, 'apps/desktop/src-tauri/tauri.conf.json');
/** 配置键 → 文件 → 安装程序的固定画布。 */
const INSTALLER_IMAGES = [
  { key: ['nsis', 'sidebarImage'], file: 'icons/installer/nsis-sidebar.bmp', w: 164, h: 314 },
  { key: ['nsis', 'headerImage'], file: 'icons/installer/nsis-header.bmp', w: 150, h: 57 },
  { key: ['wix', 'dialogImagePath'], file: 'icons/installer/wix-dialog.bmp', w: 493, h: 312 },
  { key: ['wix', 'bannerPath'], file: 'icons/installer/wix-banner.bmp', w: 493, h: 58 },
];
/** 肉垫粉 #f58db5(与 gen-icons 的 PAD_COLORS.default 同值);有它 ⇒ 图里画的是爪爪。 */
const PAD_PINK = [0xf5, 0x8d, 0xb5];

const windowsBundle = JSON.parse(readFileSync(TAURI_CONF, 'utf8')).bundle?.windows ?? {};
for (const { key, file, w, h } of INSTALLER_IMAGES) {
  const configured = windowsBundle[key[0]]?.[key[1]];
  if (configured !== file) fail(`tauri.conf.json bundle.windows.${key.join('.')} 应为 ${file},实际 ${configured ?? '(未设)'}`);
  const abs = resolve(ROOT, 'apps/desktop/src-tauri', file);
  if (!existsSync(abs)) {
    fail(`${file} 不存在`);
    continue;
  }
  const bmp = readFileSync(abs);
  if (bmp.toString('ascii', 0, 2) !== 'BM' || bmp.readUInt16LE(28) !== 24 || bmp.readUInt32LE(30) !== 0) {
    fail(`${file} 不是未压缩的 24 位 BMP`);
    continue;
  }
  const bw = bmp.readInt32LE(18);
  const bh = bmp.readInt32LE(22);
  if (bw !== w || Math.abs(bh) !== h) {
    fail(`${file} 是 ${bw}×${Math.abs(bh)},安装程序的画布是 ${w}×${h}(不对就被拉伸)`);
    continue;
  }
  const offset = bmp.readUInt32LE(10);
  const row = (w * 3 + 3) & ~3;
  let pink = 0;
  for (let y = 0; y < h; y++) {
    for (let x = 0; x < w; x++) {
      const p = offset + y * row + x * 3;
      const [b, g, r] = [bmp[p], bmp[p + 1], bmp[p + 2]];
      if (Math.abs(r - PAD_PINK[0]) <= 6 && Math.abs(g - PAD_PINK[1]) <= 6 && Math.abs(b - PAD_PINK[2]) <= 6) pink += 1;
    }
  }
  if (pink < 40) fail(`${file} 里几乎没有肉垫粉(${pink} 像素)—— 不是爪爪的图?`);
}

// ---------------------------------------------------------------- 结论

if (violations.length > 0) {
  console.error('check:icons —— 发现 %d 条违规：\n', violations.length);
  for (const v of violations) console.error(`  ✗ ${v}`);
  console.error('\n资产由 `node packages/scripts/gen-icons.mjs --resvg-dir <装了 @resvg/resvg-js 的目录>` 生成。');
  process.exit(1);
}

console.log(
  `check:icons ✓ 托盘位图 ${STATES.length}×${SIZES.length} 尺寸/墨迹短边/描边负载自洽，` +
    `icon.ico 首条 ${ICO_FIRST}×${ICO_FIRST}，tray.rs 常量表对齐;macOS 模板图 3 态单色、形状可区分;` +
    `安装包品牌图 ${INSTALLER_IMAGES.length} 张尺寸与接线正确`,
);
