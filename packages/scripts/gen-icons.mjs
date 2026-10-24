// @ts-check
/**
 * 托盘 / 窗口图标生成器
 *
 * 唯一几何真源在本文件里（与 `icons/icon.svg`、`index.html` 的内联 SVG 同一份路径数据）。
 * 产出：
 *   - icons/paw-small.svg                       小尺寸光学变体（存档用，实际渲染走本脚本内联）
 *   - icons/tray/{default,tun,sysproxy}-{16,20,24,32}.png   托盘位图（tray.rs 按 DPI 取用）
 *   - icons/icon.ico                            8 档，**48×48 排首位**
 *   - icons/installer/*.bmp                     Windows 安装包品牌图（NSIS 2 张、WiX 2 张；`--installer` 只重画这几张）
 *
 * ⚠ 本脚本**不在 build 流程里**，与 `copy-flags` 同一范式：产物入库，工具可选。
 *   依赖 `@resvg/resvg-js`，通过 `--resvg-dir` 或 `RESVG_DIR` 外部注入，不写进 package.json，
 *   免得给三平台 CI 增加一个 napi 二进制的安装面。
 *
 * 用法：
 *   npm i @resvg/resvg-js            # 装到任意临时目录
 *   node packages/scripts/gen-icons.mjs --resvg-dir <那个目录> [--preview <sheet.png>]
 *
 * 为什么 48 排首位：`tauri-codegen` 的 `new_ico` 无条件取 `entries()[0]` 当
 * `default_window_icon`，而 tao 用同一个 HICON 同时设 ICON_SMALL/ICON_BIG。
 * 48 是唯一在 100%/150% DPI 下都不需要放大、且多数比例为整数的选择（§3-P2）。
 */

import fs from 'node:fs';
import path from 'node:path';
import zlib from 'node:zlib';
import { createRequire } from 'node:module';
import { fileURLToPath, pathToFileURL } from 'node:url';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const ICONS = path.resolve(HERE, '../../apps/desktop/src-tauri/icons');

// ---------------------------------------------------------------- 几何真源

const OUTLINE =
  'M128.3 38.9 C126.9 32.7 129.4 29.0 134.6 26.7 C150.0 20.0 170.3 22.0 185.1 32.9 ' +
  'C199.1 43.2 206.8 59.1 207.4 76.8 C221.1 76.0 233.0 86.6 237.7 102.9 ' +
  'C244.3 125.6 235.1 146.2 216.2 158.2 C212.4 181.0 199.4 201.4 177.7 213.0 ' +
  'C153.8 225.8 104.0 225.7 79.7 212.9 C58.1 201.5 45.2 181.0 41.0 158.1 ' +
  'C23.8 147.5 16.5 126.2 22.0 105.1 C26.8 86.9 40.4 76.6 54.0 77.2 ' +
  'C55.8 60.2 66.8 44.5 83.4 35.2 C99.1 26.5 118.2 27.1 128.3 38.9Z';

const MAIN_PAD =
  'M85.2 176.0 C87.9 153.4 107.1 137.2 132.7 137.0 C158.2 136.8 178.0 153.5 180.7 176.1 ' +
  'C182.1 188.0 176.5 195.8 166.6 195.7 C153.7 195.6 145.5 189.5 132.6 189.4 ' +
  'C119.2 189.3 110.7 195.5 97.7 196.3 C88.2 196.9 83.7 188.7 85.2 176.0Z';

/** `dir` = 相对画布中线的方向，`spread` 按它把趾垫向外推。 */
const TOES = [
  { cx: 106.2, cy: 84.3, rx: 17.8, ry: 22.8, rot: -7, dir: -1 },
  { cx: 160.4, cy: 83.8, rx: 17.9, ry: 23.0, rot: 7, dir: 1 },
  { cx: 69.0, cy: 127.3, rx: 15.8, ry: 18.9, rot: -18, dir: -1 },
  { cx: 202.0, cy: 127.0, rx: 15.9, ry: 18.9, rot: 18, dir: 1 },
];

/** 三态只差肉垫颜色 —— 实测自现有 icon/red-icon/yellow-icon.png 的主色直方图。 */
export const PAD_COLORS = {
  default: '#f58db5',
  tun: '#f06464',
  sysproxy: '#f2c14e',
};

/**
 * 主字形：给 48 及以上用。描边 5.2/256 = 2.0%，肉垫带黑描边 —— 与 GUI 内联 SVG 完全一致。
 */
const MASTER = { outlineStroke: 5.2, padStrokeColor: '#111111', padStrokeWidth: 5.2, spread: 0 };

/**
 * 小尺寸光学变体候选。
 * - `outlineStroke` 抬高：5.2 在 16px 下只有 0.33px，任何重采样器都留不住。
 *   ⚠ 这里的数值是**「16px 档」的参考值**，实际按档反比缩放，见 `smallGlyph`。
 * - `padStrokeColor` 改成肉垫本色：外轮廓范围不变，但那 2.2px 全是彩色而不是被黑边吃掉三成。
 *   （这是**几何补偿**，与尺寸无关 ⇒ 不随档位缩放。）
 * - `spread` 把上排两趾推开：原始间距 18.5 单位 = 16px 下 1.16px，会糊成一坨。同为几何量。
 */
const VARIANTS = {
  A: { outlineStroke: 10, padStrokeWidth: 5.2, spread: 0 },
  B: { outlineStroke: 14, padStrokeWidth: 5.2, spread: 2.5 },
  C: { outlineStroke: 18, padStrokeWidth: 5.2, spread: 4.0 },
  D: { outlineStroke: 0, padStrokeWidth: 5.2, spread: 2.5 },
};

/** 本轮落地的小字形。改这一个常量再跑一次即可换重量，不涉及任何代码。 */
const SMALL = 'B';

/**
 * ⭐ 描边**按档反比缩放**。
 *
 * 第一版把 `outlineStroke` 冻结成一个常量跨 16/20/24/32 四档共用，而渲染宽度随尺寸
 * **线性放大** —— 14 单位在 16px 下是 0.88px，到 24px（任务栏按钮）变成 1.31px、
 * 32px 变成 1.75px，是设计意图的 1.5～2 倍，真机上一眼看出「任务栏上特别明显」。
 *
 * 正确的量不是「描边占画布几个单位」，而是「描边渲染成几个物理像素」。所以变体表里的
 * 数值一律解释为 `STROKE_REF_SIZE` 档的参考值，其余档位按 `ref * REF / size` 反比缩放，
 * 每一档的渲染宽度恒等。
 *
 * 佐证：主字形的 5.2 在 48px 下正好 ≈0.98px —— **原设计本来就是「1 物理像素描边」**，
 * 本次只是把这条规律补到小档，顺带让 32 档与 48 档的过渡自然接上。
 */
const STROKE_REF_SIZE = 16;

/**
 * 小字形专用的纵向拉伸。
 *
 * 爪子墨迹是 452:411 的**宽扁形**，等比塞进正方形格子后纵向只到 ~91%，而任务栏上邻居
 * （Chrome 的圆形 G、资源管理器的文件夹）横竖都接近满格 —— 这就是「还是有点小」的
 * 可修那一半。只对小字形做 8% 纵向拉伸，纵向补到 ~98%。
 *
 * 8% 的非等比形变在爪子这种有机形上基本看不出来；主字形与 GUI 内联 SVG 不受影响。
 * 实现走「viewBox 压扁 + preserveAspectRatio=none」，`fitViewBox` 里会夹住上限防止出血。
 */
const SMALL_STRETCH_Y = 1.08;

/** 小字形覆盖的档位；48 及以上走主字形。 */
const SMALL_TIER = [16, 20, 24, 32];
/** icon.ico 的条目顺序 —— 首位必须是 48，理由见文件头。 */
const ICO_ORDER = [48, 16, 20, 24, 32, 64, 128, 256];
/** 托盘位图档位，对应 100% / 125% / 150% / 200% DPI 的 SM_CXSMICON。 */
const TRAY_TIER = [16, 20, 24, 32];

/**
 * 墨迹占画布的比例。小档一律满格（外壳格子自带留白，我们再留就是白丢尺寸）；
 * 只有 48+ 的主字形留一线余量 —— 那几档用于 Alt+Tab 与资源管理器，属应用图标语境。
 */
const FILL_TRAY = 1.0;
const FILL_ICO_SMALL = 1.0;
const FILL_ICO_MASTER = 0.96;

// ---------------------------------------------------------------- SVG 组装

const r2 = (n) => Math.round(n * 100) / 100;

/**
 * @param {{pad:string,outlineStroke:number,padStrokeColor?:string,padStrokeWidth:number,spread:number,viewBox?:number[]}} o
 */
function buildSvg(o) {
  const vb = o.viewBox ?? [0, 0, 256, 256];
  // 画布恒为正方形（边长取 viewBox 的**宽**）。当 viewBox 高 < 宽时，
  // `preserveAspectRatio="none"` 会把内容纵向拉伸填满 —— 这就是 SMALL_STRETCH_Y 的实现。
  // viewBox 为正方形时 "none" 与默认的 "xMidYMid meet" 等价，所以可以无条件写。
  const side = r2(vb[2]);
  const padStroke = o.padStrokeColor ?? o.pad;
  const toes = TOES.map((t) => {
    const cx = r2(t.cx + t.dir * o.spread);
    return `<ellipse cx="${cx}" cy="${t.cy}" rx="${t.rx}" ry="${t.ry}" transform="rotate(${t.rot} ${cx} ${t.cy})"/>`;
  }).join('');
  const outline =
    o.outlineStroke > 0
      ? `stroke="#111111" stroke-width="${r2(o.outlineStroke)}"`
      : 'stroke="none"';
  return (
    `<svg xmlns="http://www.w3.org/2000/svg" width="${side}" height="${side}" ` +
    `viewBox="${vb.map(r2).join(' ')}" preserveAspectRatio="none">` +
    `<g stroke-linecap="round" stroke-linejoin="round">` +
    `<path fill="#ffffff" ${outline} d="${OUTLINE}"/>` +
    `<g fill="${o.pad}" stroke="${padStroke}" stroke-width="${o.padStrokeWidth}">` +
    `${toes}<path d="${MAIN_PAD}"/></g>` +
    `</g></svg>`
  );
}

// ---------------------------------------------------------------- macOS 菜单栏模板图(M-10)
//
// macOS 的托盘图标应当是 template image:系统只看 alpha,按菜单栏配色着色(浅色栏黑、深色栏白)。
// 于是三态**不能再靠颜色区分,只能靠形状**:
//   default  —— 只有爪垫(最轻:没接管任何流量)
//   sysproxy —— 爪垫 + 外轮廓描边(框起来:接管了系统代理)
//   tun      —— 实心轮廓、爪垫镂空(最重:接管全部流量)
// 视觉重量随「接管了多少流量」递增。几何取自上面同一份真源(OUTLINE / MAIN_PAD / TOES)。

/** 菜单栏图标高 18pt(tray-icon 按高度 18 缩放)⇒ 36px 正好是 @2x。 */
const MAC_TEMPLATE_SIZE = 36;
/** @type {Record<string, 'pads'|'framed'|'solid'>} */
export const MAC_TEMPLATE_SHAPES = { default: 'pads', sysproxy: 'framed', tun: 'solid' };
/**
 * 取景框。带外轮廓的两态共用一个(框住轮廓 + 描边,四周留一线,切换时不「跳」);
 * 只有爪垫的那一态按爪垫自己的范围取景 —— 否则在 18pt 下它比另外两态小一圈(预览实测)。
 * @type {Record<'pads'|'framed'|'solid', number[]>}
 */
const MAC_TEMPLATE_VIEWBOX = { pads: [42, 34, 188, 188], framed: [4, 0, 248, 248], solid: [4, 0, 248, 248] };

/** @param {'pads'|'framed'|'solid'} shape */
export function buildTemplateSvg(shape) {
  const spread = 2.5;
  const toes = TOES.map((t) => {
    const cx = r2(t.cx + t.dir * spread);
    return `<ellipse cx="${cx}" cy="${t.cy}" rx="${t.rx}" ry="${t.ry}" transform="rotate(${t.rot} ${cx} ${t.cy})"/>`;
  }).join('');
  const pads = `${toes}<path d="${MAIN_PAD}"/>`;
  const vb = MAC_TEMPLATE_VIEWBOX[shape].join(' ');
  const open = `<svg xmlns="http://www.w3.org/2000/svg" width="256" height="256" viewBox="${vb}">`;
  if (shape === 'pads') return `${open}<g fill="#000">${pads}</g></svg>`;
  if (shape === 'framed') {
    return (
      `${open}<path fill="none" stroke="#000" stroke-width="16" stroke-linejoin="round" d="${OUTLINE}"/>` +
      `<g fill="#000">${pads}</g></svg>`
    );
  }
  // solid:实心轮廓里把爪垫挖掉(alpha = 0),加一圈描边让镂空在 18pt 下不糊成一片。
  return (
    `${open}<defs><mask id="m" maskUnits="userSpaceOnUse" x="0" y="0" width="256" height="256">` +
    `<path fill="#fff" d="${OUTLINE}"/>` +
    `<g fill="#000" stroke="#000" stroke-width="6">${pads}</g></mask></defs>` +
    `<rect x="0" y="0" width="256" height="256" fill="#000" mask="url(#m)"/></svg>`
  );
}

// ---------------------------------------------------------------- 渲染

/** @type {any} */
let Resvg = null;

function loadResvg() {
  const dir = argOf('--resvg-dir') ?? process.env.RESVG_DIR;
  if (!dir) {
    throw new Error(
      'gen-icons: 需要 @resvg/resvg-js。先 `npm i @resvg/resvg-js` 到任意目录，再传 --resvg-dir <目录>。',
    );
  }
  const req = createRequire(pathToFileURL(path.join(path.resolve(dir), 'package.json')));
  Resvg = req('@resvg/resvg-js').Resvg;
}

/** 渲染成 RGBA。@returns {{w:number,h:number,px:Buffer}} */
function render(svg, size) {
  const img = new Resvg(svg, { fitTo: { mode: 'width', value: size } }).render();
  return decodePng(Buffer.from(img.asPng()));
}

// ---------------------------------------------------------------- PNG 编解码

function decodePng(buf) {
  let off = 8;
  let w = 0;
  let h = 0;
  const idat = [];
  while (off < buf.length) {
    const len = buf.readUInt32BE(off);
    const type = buf.toString('ascii', off + 4, off + 8);
    const data = buf.subarray(off + 8, off + 8 + len);
    if (type === 'IHDR') {
      w = data.readUInt32BE(0);
      h = data.readUInt32BE(4);
      if (data[8] !== 8 || data[9] !== 6 || data[12] !== 0) {
        throw new Error(`gen-icons: 只支持 8bit RGBA 非交错 PNG（拿到 depth=${data[8]} ctype=${data[9]}）`);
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
      } else if (filter !== 0) throw new Error(`gen-icons: 未知 PNG filter ${filter}`);
      cur[x] = v & 0xff;
    }
  }
  return { w, h, px };
}

const CRC_TABLE = (() => {
  const t = new Uint32Array(256);
  for (let n = 0; n < 256; n++) {
    let c = n;
    for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    t[n] = c >>> 0;
  }
  return t;
})();

function crc32(buf) {
  let c = 0xffffffff;
  for (const b of buf) c = CRC_TABLE[(c ^ b) & 0xff] ^ (c >>> 8);
  return (c ^ 0xffffffff) >>> 0;
}

function chunk(type, data) {
  const len = Buffer.alloc(4);
  len.writeUInt32BE(data.length, 0);
  const body = Buffer.concat([Buffer.from(type, 'ascii'), data]);
  const crc = Buffer.alloc(4);
  crc.writeUInt32BE(crc32(body), 0);
  return Buffer.concat([len, body, crc]);
}

function encodePng(w, h, px) {
  const stride = w * 4;
  const raw = Buffer.alloc(h * (stride + 1));
  for (let y = 0; y < h; y++) {
    raw[y * (stride + 1)] = 0;
    px.copy(raw, y * (stride + 1) + 1, y * stride, (y + 1) * stride);
  }
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(w, 0);
  ihdr.writeUInt32BE(h, 4);
  ihdr[8] = 8;
  ihdr[9] = 6;
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk('IHDR', ihdr),
    chunk('IDAT', zlib.deflateSync(raw, { level: 9 })),
    chunk('IEND', Buffer.alloc(0)),
  ]);
}

// ---------------------------------------------------------------- ICO 组装

/** @param {Array<{size:number,png:Buffer}>} entries */
function buildIco(entries) {
  const header = Buffer.alloc(6);
  header.writeUInt16LE(0, 0);
  header.writeUInt16LE(1, 2);
  header.writeUInt16LE(entries.length, 4);
  const dir = Buffer.alloc(16 * entries.length);
  let offset = 6 + 16 * entries.length;
  entries.forEach((e, i) => {
    const o = i * 16;
    dir[o] = e.size >= 256 ? 0 : e.size; // 0 表示 256
    dir[o + 1] = e.size >= 256 ? 0 : e.size;
    dir.writeUInt16LE(1, o + 4); // color planes
    dir.writeUInt16LE(32, o + 6); // bpp
    dir.writeUInt32LE(e.png.length, o + 8);
    dir.writeUInt32LE(offset, o + 12);
    offset += e.png.length;
  });
  return Buffer.concat([header, dir, ...entries.map((e) => e.png)]);
}

// ---------------------------------------------------------------- 裁边重排

/** 不透明像素包围盒。 */
function inkBBox({ w, h, px }, thresh = 8) {
  let x0 = w;
  let y0 = h;
  let x1 = -1;
  let y1 = -1;
  for (let y = 0; y < h; y++) {
    for (let x = 0; x < w; x++) {
      if (px[(y * w + x) * 4 + 3] > thresh) {
        if (x < x0) x0 = x;
        if (x > x1) x1 = x;
        if (y < y0) y0 = y;
        if (y > y1) y1 = y;
      }
    }
  }
  if (x1 < 0) throw new Error('gen-icons: 渲染结果全透明');
  return { x0, y0, w: x1 - x0 + 1, h: y1 - y0 + 1 };
}

/**
 * 先在 1024 上探一次墨迹包围盒，换算回 user unit，算出目标 viewBox，
 * 使墨迹的长边正好占画布 `fill`。这样目标尺寸只渲染一次，不存在二次重采样。
 *
 * `glyph.stretchY > 1` 时把 viewBox 的**高**按比例压扁；配合 `preserveAspectRatio="none"`
 * 就得到纵向拉伸。上限夹在「墨迹刚好填满画布」——再多就出血被裁掉了。
 */
function fitViewBox(glyph, fill) {
  const PROBE = 1024;
  const bb = inkBBox(render(buildSvg({ ...glyph, viewBox: [0, 0, 256, 256] }), PROBE));
  const s = 256 / PROBE;
  const x0 = bb.x0 * s;
  const y0 = bb.y0 * s;
  const iw = bb.w * s;
  const ih = bb.h * s;
  const side = Math.max(iw, ih) / fill;
  const stretch = Math.min(glyph.stretchY ?? 1, side / ih);
  const vbH = side / stretch;
  return [x0 + iw / 2 - side / 2, y0 + ih / 2 - vbH / 2, side, vbH];
}

// ---------------------------------------------------------------- 主流程

function argOf(flag) {
  const i = process.argv.indexOf(flag);
  return i >= 0 ? process.argv[i + 1] : undefined;
}

/** 某个候选变体在**指定档位**上的实际字形：描边反比缩放 + 纵向拉伸。 */
function smallGlyph(variantKey, size, pad) {
  const v = VARIANTS[variantKey];
  return {
    ...v,
    pad,
    outlineStroke: (v.outlineStroke * STROKE_REF_SIZE) / size,
    stretchY: SMALL_STRETCH_Y,
  };
}

function glyphFor(size, pad) {
  return SMALL_TIER.includes(size) ? smallGlyph(SMALL, size, pad) : { ...MASTER, pad };
}

/** 该档在 icon.ico 里用哪个 fill —— 小档满格，48+ 留余量。 */
function icoFill(size) {
  return SMALL_TIER.includes(size) ? FILL_ICO_SMALL : FILL_ICO_MASTER;
}

/** 渲染一档，返回 {png, rgba}。 */
function renderTier(size, pad, fill) {
  const glyph = glyphFor(size, pad);
  const viewBox = fitViewBox(glyph, fill);
  const img = render(buildSvg({ ...glyph, viewBox }), size);
  if (img.w !== size || img.h !== size) {
    throw new Error(`gen-icons: ${size}px 档渲染出 ${img.w}x${img.h}`);
  }
  return { png: encodePng(img.w, img.h, img.px), img };
}

// ---------------------------------------------------------------- Windows 安装包品牌图
//
// NSIS(.exe)与 WiX(.msi)安装界面上的四张位图,都从上面同一份字形渲染:
//   nsis-sidebar.bmp  164×314  欢迎 / 完成页左侧竖图
//   nsis-header.bmp   150×57   其余各页页头小图(卸载程序沿用)
//   wix-dialog.bmp    493×312  欢迎 / 完成页背景:左侧 164px 是品牌区,右侧留白给安装程序写字
//   wix-banner.bmp    493×58   其余各页顶部横幅:左侧留白给标题,右端放爪子
// 尺寸是两种安装程序的固定画布(被拉伸就糊);格式只出 24 位 BMP —— 两者都认这一种。

/** 品牌区的竖向渐变(上深下浅),取自肉垫粉。 */
const INSTALLER_PANEL = ['#f9c6da', '#fef1f6'];

/** @type {ReadonlyArray<{file: string, w: number, h: number, panel: number, logo: {x: number, y: number, size: number}}>} */
const INSTALLER_IMAGES = Object.freeze([
  { file: 'nsis-sidebar.bmp', w: 164, h: 314, panel: 164, logo: { x: 30, y: 74, size: 104 } },
  { file: 'nsis-header.bmp', w: 150, h: 57, panel: 0, logo: { x: 52, y: 5, size: 47 } },
  { file: 'wix-dialog.bmp', w: 493, h: 312, panel: 164, logo: { x: 30, y: 72, size: 104 } },
  { file: 'wix-banner.bmp', w: 493, h: 58, panel: 0, logo: { x: 436, y: 5, size: 48 } },
]);

/** 一张品牌图的 SVG:白底;`panel` > 0 时左侧铺渐变品牌区;爪子用主字形。 */
function installerSvg(img) {
  const glyph = buildSvg({ ...MASTER, pad: PAD_COLORS.default })
    .replace(/^<svg[^>]*>/, '')
    .replace(/<\/svg>$/, '');
  const panel =
    img.panel > 0
      ? `<defs><linearGradient id="panel" x1="0" y1="0" x2="0" y2="1">` +
        `<stop offset="0" stop-color="${INSTALLER_PANEL[0]}"/><stop offset="1" stop-color="${INSTALLER_PANEL[1]}"/>` +
        `</linearGradient></defs><rect width="${img.panel}" height="${img.h}" fill="url(#panel)"/>`
      : '';
  return (
    `<svg xmlns="http://www.w3.org/2000/svg" width="${img.w}" height="${img.h}" viewBox="0 0 ${img.w} ${img.h}">` +
    `<rect width="${img.w}" height="${img.h}" fill="#ffffff"/>${panel}` +
    `<g transform="translate(${img.logo.x} ${img.logo.y}) scale(${r2(img.logo.size / 256)})">${glyph}</g></svg>`
  );
}

/** RGBA → 24 位 BMP(自下而上、BGR、每行补齐到 4 字节)。半透明处按白底合成。 */
function encodeBmp24(w, h, px) {
  const row = (w * 3 + 3) & ~3;
  const out = Buffer.alloc(54 + row * h);
  out.write('BM', 0, 'ascii');
  out.writeUInt32LE(out.length, 2);
  out.writeUInt32LE(54, 10);
  out.writeUInt32LE(40, 14);
  out.writeInt32LE(w, 18);
  out.writeInt32LE(h, 22);
  out.writeUInt16LE(1, 26);
  out.writeUInt16LE(24, 28);
  out.writeUInt32LE(row * h, 34);
  for (let y = 0; y < h; y++) {
    const dst = 54 + (h - 1 - y) * row;
    for (let x = 0; x < w; x++) {
      const s = (y * w + x) * 4;
      const a = px[s + 3] / 255;
      const over = (/** @type {number} */ c) => Math.round(c * a + 255 * (1 - a));
      out[dst + x * 3] = over(px[s + 2]);
      out[dst + x * 3 + 1] = over(px[s + 1]);
      out[dst + x * 3 + 2] = over(px[s]);
    }
  }
  return out;
}

function writeInstallerImages() {
  const dir = path.join(ICONS, 'installer');
  fs.mkdirSync(dir, { recursive: true });
  for (const img of INSTALLER_IMAGES) {
    const rendered = new Resvg(installerSvg(img), { fitTo: { mode: 'original' } }).render();
    const { w, h, px } = decodePng(Buffer.from(rendered.asPng()));
    if (w !== img.w || h !== img.h) throw new Error(`gen-icons: ${img.file} 渲染出 ${w}x${h}`);
    fs.writeFileSync(path.join(dir, img.file), encodeBmp24(w, h, px));
    console.log(`installer/${img.file}  ${w}x${h}`);
  }
}

function main() {
  loadResvg();
  writeInstallerImages();
  // 只重画安装包品牌图(不动托盘 / 窗口图标):gen-icons.mjs --resvg-dir <目录> --installer
  if (process.argv.includes('--installer')) return;

  // 1) 存档一份小字形 SVG（人可读，便于以后对照本脚本的常量）。
  //    存的是 STROKE_REF_SIZE 档的形态；其余档位的描边按 `smallGlyph` 反比缩放，
  //    纵向拉伸则由 `fitViewBox` 在渲染时施加，这里不体现。
  const smallSvg = buildSvg(smallGlyph(SMALL, STROKE_REF_SIZE, PAD_COLORS.default));
  fs.writeFileSync(
    path.join(ICONS, 'paw-small.svg'),
    `<!-- 小尺寸光学变体（变体 ${SMALL} @ ${STROKE_REF_SIZE}px 参考档）。\n` +
      `     由 packages/scripts/gen-icons.mjs 生成，勿手改。\n` +
      `     实际产物的描边按 stroke × ${STROKE_REF_SIZE}/size 反比缩放，另有 ${SMALL_STRETCH_Y}× 纵向拉伸。 -->\n` +
      `${smallSvg}\n`,
  );

  // 2) 托盘位图 3 态 × 4 档
  const trayDir = path.join(ICONS, 'tray');
  fs.mkdirSync(trayDir, { recursive: true });
  for (const [state, pad] of Object.entries(PAD_COLORS)) {
    for (const size of TRAY_TIER) {
      const { png, img } = renderTier(size, pad, FILL_TRAY);
      fs.writeFileSync(path.join(trayDir, `${state}-${size}.png`), png);
      const bb = inkBBox(img);
      const strokePx = (glyphFor(size, pad).outlineStroke * size) / 256;
      console.log(
        `tray/${state}-${size}.png  ${png.length}B  墨迹 ${bb.w}x${bb.h}/${size} ` +
          `(宽 ${Math.round((bb.w / size) * 100)}% 高 ${Math.round((bb.h / size) * 100)}%)  ` +
          `描边 ${strokePx.toFixed(2)}px`,
      );
    }
  }

  // 2b) macOS 菜单栏模板图 3 态(M-10)
  for (const [state, shape] of Object.entries(MAC_TEMPLATE_SHAPES)) {
    const img = render(buildTemplateSvg(shape), MAC_TEMPLATE_SIZE);
    const png = encodePng(img.w, img.h, img.px);
    fs.writeFileSync(path.join(trayDir, `mac-${state}.png`), png);
    const bb = inkBBox(img);
    console.log(`tray/mac-${state}.png  ${png.length}B  ${shape}  墨迹 ${bb.w}x${bb.h}/${MAC_TEMPLATE_SIZE}`);
  }
  const macPreview = argOf('--mac-preview');
  if (macPreview) {
    writeMacPreview(macPreview);
    console.log(`mac preview -> ${macPreview}`);
  }

  // 3) icon.ico —— 48 排首位
  const entries = ICO_ORDER.map((size) => ({
    size,
    png: renderTier(size, PAD_COLORS.default, icoFill(size)).png,
  }));
  const ico = buildIco(entries);
  fs.writeFileSync(path.join(ICONS, 'icon.ico'), ico);
  console.log(`icon.ico  ${ico.length}B  条目顺序 ${ICO_ORDER.join(' ')}`);

  // 4) 候选对比图（可选）
  const preview = argOf('--preview');
  if (preview) {
    writePreview(preview);
    console.log(`preview -> ${preview}`);
  }
}

// ---------------------------------------------------------------- 对比图

/** 最近邻放大，保留像素边界 —— 目视小图标必须看得到像素格。 */
function nearest({ w, h, px }, factor) {
  const W = w * factor;
  const H = h * factor;
  const out = Buffer.alloc(W * H * 4);
  for (let y = 0; y < H; y++) {
    for (let x = 0; x < W; x++) {
      const s = (Math.floor(y / factor) * w + Math.floor(x / factor)) * 4;
      px.copy(out, (y * W + x) * 4, s, s + 4);
    }
  }
  return { w: W, h: H, px: out };
}

function blit(dst, src, dx, dy) {
  for (let y = 0; y < src.h; y++) {
    for (let x = 0; x < src.w; x++) {
      const s = (y * src.w + x) * 4;
      const a = src.px[s + 3] / 255;
      if (a === 0) continue;
      const d = ((dy + y) * dst.w + (dx + x)) * 4;
      for (let k = 0; k < 3; k++) dst.px[d + k] = Math.round(src.px[s + k] * a + dst.px[d + k] * (1 - a));
      dst.px[d + 3] = 255;
    }
  }
}

/**
 * macOS 模板图预览:模拟系统着色 —— 浅色菜单栏上画成近黑,深色菜单栏上画成近白。
 * 每态两种尺寸:1×(18px,菜单栏真实大小)与 4× 放大(看细节)。
 */
function writeMacPreview(out) {
  const BARS = [
    { name: '浅色菜单栏', bg: [0xec, 0xec, 0xec], ink: [0x1d, 0x1d, 0x1f] },
    { name: '深色菜单栏', bg: [0x2b, 0x2b, 0x2e], ink: [0xf5, 0xf5, 0xf7] },
  ];
  const states = Object.entries(MAC_TEMPLATE_SHAPES);
  const cellW = 200;
  const rowH = 120;
  const W = 110 + states.length * cellW;
  const H = 40 + BARS.length * rowH;
  const canvas = { w: W, h: H, px: Buffer.alloc(W * H * 4) };
  const labels = [];
  BARS.forEach((bar, row) => {
    const y0 = 40 + row * rowH;
    for (let y = y0; y < y0 + rowH; y++) {
      for (let x = 0; x < W; x++) {
        const d = (y * W + x) * 4;
        [canvas.px[d], canvas.px[d + 1], canvas.px[d + 2]] = bar.bg;
        canvas.px[d + 3] = 255;
      }
    }
    labels.push(`<text x="8" y="${y0 + 64}" fill="#${bar.ink.map((c) => c.toString(16).padStart(2, '0')).join('')}" font-size="12">${bar.name}</text>`);
    states.forEach(([state, shape], col) => {
      const tint = (img) => {
        const px = Buffer.from(img.px);
        for (let i = 0; i < px.length; i += 4) [px[i], px[i + 1], px[i + 2]] = bar.ink;
        return { w: img.w, h: img.h, px };
      };
      const big = tint(render(buildTemplateSvg(shape), 18 * 4));
      const small = tint(render(buildTemplateSvg(shape), 18));
      const x0 = 110 + col * cellW;
      blit(canvas, small, x0, y0 + 50);
      blit(canvas, big, x0 + 40, y0 + 12);
      if (row === 0) labels.push(`<text x="${x0}" y="26" fill="#333" font-size="13">${state}(${shape})</text>`);
    });
  });
  const bgFill = Buffer.alloc(W * 40 * 4, 255);
  bgFill.copy(canvas.px, 0);
  const textSvg =
    `<svg xmlns="http://www.w3.org/2000/svg" width="${W}" height="${H}" viewBox="0 0 ${W} ${H}">` +
    `<g font-family="Segoe UI, sans-serif">${labels.join('')}</g></svg>`;
  blit(canvas, render(textSvg, W), 0, 0);
  fs.writeFileSync(out, encodePng(W, H, canvas.px));
}

function writePreview(out) {
  // `null` = 主字形（描边不随档缩放、不拉伸）；其余取候选变体在**该档**上的实际形态，
  // 所以图上看到的就是真会打进包里的东西。
  const ROWS = [['现状', null], ...Object.keys(VARIANTS).map((k) => [k, k])];
  const BGS = [
    ['深色任务栏', [0x1c, 0x1c, 0x1c]],
    ['浅色任务栏', [0xf3, 0xf3, 0xf3]],
  ];
  const ZOOM = 4;
  const GAP = 14;
  const PAD_L = 80; // 左侧行名留够宽度，否则「B ←落地」会压到 16px 那格
  const HEAD = 52; // 两行表头：底色名 / 档位名
  const ROW_H = 32 * ZOOM + GAP;
  const cellW = (s) => s + GAP + s * ZOOM + GAP * 2;
  const gridW = PAD_L + TRAY_TIER.reduce((a, s) => a + cellW(s), 0);
  const W = gridW * BGS.length;
  const H = HEAD + ROW_H * ROWS.length + 10;

  const canvas = { w: W, h: H, px: Buffer.alloc(W * H * 4) };
  BGS.forEach(([, rgb], bi) => {
    for (let y = 0; y < H; y++) {
      for (let x = bi * gridW; x < (bi + 1) * gridW; x++) {
        const d = (y * W + x) * 4;
        canvas.px[d] = rgb[0];
        canvas.px[d + 1] = rgb[1];
        canvas.px[d + 2] = rgb[2];
        canvas.px[d + 3] = 255;
      }
    }
  });

  const labels = [];
  BGS.forEach(([bgName, rgb], bi) => {
    const ink = rgb[0] > 128 ? '#111111' : '#eeeeee';
    const ox = bi * gridW;
    labels.push(
      `<text x="${ox + 8}" y="26" fill="${ink}" font-size="15">${bgName}</text>` +
        `<text x="${ox + gridW - 12}" y="26" fill="${ink}" font-size="11" opacity="0.6" ` +
        `text-anchor="end">每格左＝原尺寸，右＝4× 放大　·　A/B/C/D 描边按档反比缩放（每档渲染宽度恒等）</text>`,
    );
    let cx = ox + PAD_L;
    for (const s of TRAY_TIER) {
      labels.push(`<text x="${cx}" y="${HEAD - 4}" fill="${ink}" font-size="12" opacity="0.75">${s}px</text>`);
      cx += cellW(s);
    }
    ROWS.forEach(([name, variantKey], ri) => {
      const y = HEAD + ri * ROW_H;
      const tag = variantKey === SMALL ? `${name} ←落地` : name;
      labels.push(
        `<text x="${ox + 8}" y="${y + (32 * ZOOM) / 2}" fill="${ink}" font-size="13">${tag}</text>`,
      );
      let x = ox + PAD_L;
      for (const s of TRAY_TIER) {
        const glyph = variantKey
          ? smallGlyph(variantKey, s, PAD_COLORS.default)
          : { ...MASTER, pad: PAD_COLORS.default };
        const img = render(buildSvg({ ...glyph, viewBox: fitViewBox(glyph, FILL_TRAY) }), s);
        blit(canvas, img, x, y + Math.round((32 * ZOOM - s) / 2));
        blit(canvas, nearest(img, ZOOM), x + s + GAP, y + Math.round((32 * ZOOM - s * ZOOM) / 2));
        x += cellW(s);
      }
    });
  });

  // 底部：落地变体的三态
  const strip = [];
  let sx = 190; // 让开左侧的小节标题
  for (const [state, pad] of Object.entries(PAD_COLORS)) {
    const head = sx;
    for (const s of [16, 24]) {
      const glyph = smallGlyph(SMALL, s, pad);
      const img = render(buildSvg({ ...glyph, viewBox: fitViewBox(glyph, FILL_TRAY) }), s);
      strip.push({ img, x: sx, state: sx === head ? state : null });
      sx += s * ZOOM + GAP; // ⚠ 贴的是 4× 放大件，步进必须按放大后的宽度
    }
    sx += GAP * 3;
  }
  const stripH = 24 * ZOOM + 36;
  const full = { w: W, h: H + stripH, px: Buffer.alloc(W * (H + stripH) * 4) };
  canvas.px.copy(full.px, 0);
  for (let y = H; y < H + stripH; y++) {
    for (let x = 0; x < W; x++) {
      const d = (y * W + x) * 4;
      full.px[d] = 0x1c;
      full.px[d + 1] = 0x1c;
      full.px[d + 2] = 0x1c;
      full.px[d + 3] = 255;
    }
  }
  labels.push(`<text x="8" y="${H + 22}" fill="#eeeeee" font-size="13">变体 ${SMALL} 三态（4× 放大）</text>`);
  for (const { img, x, state } of strip) {
    blit(full, nearest(img, ZOOM), x, H + 30);
    if (state) {
      labels.push(`<text x="${x}" y="${H + 24}" fill="#eeeeee" font-size="11" opacity="0.7">${state}</text>`);
    }
  }

  // 文字层单独渲染后叠上去（resvg 会载入系统字体）
  const textSvg =
    `<svg xmlns="http://www.w3.org/2000/svg" width="${full.w}" height="${full.h}" ` +
    `viewBox="0 0 ${full.w} ${full.h}"><g font-family="Segoe UI, sans-serif">${labels.join('')}</g></svg>`;
  blit(full, render(textSvg, full.w), 0, 0);

  fs.writeFileSync(out, encodePng(full.w, full.h, full.px));
}

main();
