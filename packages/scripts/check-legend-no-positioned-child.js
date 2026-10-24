#!/usr/bin/env node
// @ts-check
/**
 * PAW · **`<legend>` 内不得有定位元素**(台账 §十.1)
 *
 * ## 它为什么存在
 *
 * 2026-08-19 真机:macOS 上系统设置页的**整条子 TAB 不可见**,6 个面板只有第 1 个可达。
 * Safari 2×2 单变量探针实测出根因:
 *
 * > **WebKit:`<fieldset>` 带 `overflow: hidden` 时,`<legend>` 里任何 `position` 非 static
 * > 的子元素会被裁掉 —— 尺寸完全正常,但什么都不画。**
 *
 *     n1  clip + 普通子元素       w=865 h=42   可见
 *     n2  clip + relative 子元素  w=865 h=42   ⛔ 不可见   <- 应用真实形状
 *     n3  无clip + 普通           w=92  h=42   可见
 *     n4  无clip + relative       w=92  h=42   可见
 *
 * `<legend>` 骑在边框上,盒子有一部分在内容盒**之外**。Chromium 把 legend 整体排除在
 * fieldset 的溢出裁剪之外;WebKit 只对**非定位**的 legend 内容这么做。
 *
 * ⭐⭐⭐ **Windows(WebView2 = Chromium)上这个组合完全不显形** —— 所以它从写下的那天起
 * 就一直坏着,只是没有任何门看得见。
 *
 * ## ⚠ 为什么判「任何 legend 后代不得定位」,而不是判那个组合
 *
 * 判组合(fieldset 有 overflow-hidden **且** legend 后代有定位)看起来更精确,但它把判据
 * 钉在了**当前的巧合**上:哪天有人给别的 fieldset 加一句 `overflow-hidden`,缺陷就静默复活,
 * 而判据当时是绿的。⇒ 钉**不变量**:legend 里就是不该有定位元素。
 *
 * 代价是可能误伤「确实需要定位、且 fieldset 永不 clip」的写法。实测全仓这类写法**为 0**
 * (本轮修复后),所以这条现在零成本。真出现了合理需求,再连同理由一起加豁免。
 *
 * ## 三条判据
 *
 *  1. 任何 `<legend>…</legend>` 内的元素,`class` 里不得出现
 *     `relative` / `absolute` / `sticky` / `fixed`。
 *  2. `styles.css` 的 `.settings-nav` 规则里不得出现 `position:` ——
 *     ⚠ 判据 1 只看 class,有人改用 CSS 写 `position: relative` 一样会复发。
 *  3. `#settings-nav` / `#runtime-settings-nav` 必须仍然存在且仍在 `<legend>` 里 ——
 *     它们不可见时 `settings.js` 会让 6 个面板只剩第 1 个可达,**这不是观感问题**。
 *
 * ⛔ 每条判据都配变异自测;`mutate()` 若是空操作直接报错(本仓踩过「夹具改了、锚点失效、
 *    自测恒绿」)。并对**真文件**跑负向对照。
 */

import { readFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

// 去掉 HTML 注释(免得注释里写着 `relative` 把判据打红)走共享实现 —— 等长涂白,
// 报出的行号对得上原文(以前是删除,注释之后的行号全部前移)。
import { stripHtmlComments } from './text-source.js';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '../..');

const POSITION_TOKENS = ['relative', 'absolute', 'sticky', 'fixed'];

/** 扫描面:所有会产出 `<legend>` 的地方。 */
const SOURCES = [
  'apps/desktop/src/index.html',
  'apps/desktop/src/ui/settings/nodes.js',
  'apps/desktop/src/ui/settings/subscriptions.js',
  'apps/desktop/src/ui/unlock.js',
  'apps/desktop/src/ui/proxy-chain.js',
  'apps/desktop/src/ui/advanced.js',
];

/**
 * 取出每一段 `<legend …>…</legend>` 的**内容**(不含 legend 自己的开标签)。
 * ⚠ 不设长度上限:设置页那段 legend 隔着 6 个长 SVG,一加上限就整段匹配不到 ——
 *   本判据第一版正是这么报出「0 处」的假绿。
 * @param {string} source
 * @returns {Array<{ line: number, body: string }>}
 */
export function legendBodies(source) {
  /** @type {Array<{ line: number, body: string }>} */
  const out = [];
  const re = /<legend[^>]*>([\s\S]*?)<\/legend>/g;
  let m;
  while ((m = re.exec(source)) !== null) {
    out.push({ line: source.slice(0, m.index).split('\n').length, body: m[1] });
  }
  return out;
}


/**
 * @param {Array<{ path: string, source: string }>} files
 * @param {string} stylesCss
 * @returns {string[]} 失败原因
 */
export function auditLegends(files, stylesCss) {
  const failures = [];

  // 1 · legend 后代不得带定位类
  for (const { path, source } of files) {
    for (const { line, body } of legendBodies(stripHtmlComments(source))) {
      for (const cls of body.match(/class="[^"]*"/g) ?? []) {
        for (const tok of POSITION_TOKENS) {
          if (new RegExp(`\\b${tok}\\b`).test(cls)) {
            failures.push(
              `${path}:${line} — <legend> 内出现定位类 \`${tok}\` —— ` +
                `WebKit 会在 fieldset 带 overflow:hidden 时把它整块裁掉。`,
            );
          }
        }
      }
    }
  }

  // 2 · CSS 侧同样不许把 .settings-nav 变成定位元素
  const rule = /\.settings-nav\s*\{([^}]*)\}/.exec(stylesCss);
  if (!rule) {
    failures.push('styles.css: 找不到 `.settings-nav` 规则 —— 判据 2 失去锚点。');
  } else if (/position\s*:/.test(rule[1])) {
    failures.push(
      'styles.css: `.settings-nav` 里出现 `position:` —— ' +
        '判据 1 只看 class,改用 CSS 写定位一样会让 macOS 上整条 nav 消失。',
    );
  }

  // 4 · legend 里有可交互元素时,所在 fieldset 不得裁剪溢出。
  //     ⭐ 用 WebKit 17.5 源码更正了之前的机制描述:fieldset 带裁剪时,WebKit 的 fieldset
  //     `borderTop()` 把 legend 高度算进去,legend 整个落在裁剪区外 ⇒ 只走「self」判定,点击落到 legend 里的
  //     nav 容器上、到不了按钮;而 ⑤ 的修法(legend 自己定位、有自己的图层)在裁剪下会被整层裁掉。
  //     ⇒ 无论哪种修法,可交互 legend 的 fieldset 都**不得裁剪**。对**所有** fieldset 生效。
  // 5 · ⭐⭐⭐ WebKit bug 278981:fieldset 是 flex / grid 容器时,Safari 18.1 及更早、WebKitGTK 2.46 及更早
  //     判定点击直接**跳过** legend(`RenderFlexibleBox::hitTestChildren` → `shouldSkipChild` =
  //     `isExcludedFromNormalLayout`),绘制却走 `paintExcludedChildrenInBorder` ⇒ 看得见、点不动、光标是外框的箭头。
  //     macOS 14.5 真机:设置页子页图标上光标是箭头。legend **本身**带定位 ⇒ 有自己的图层 ⇒ 两条特殊路径都
  //     主动退出(`hasSelfPaintingLayer`),改由图层树绘制与判定。Windows(Chromium)按构造不显形 —— 只能靠这条判据。
  for (const { path, source } of files) {
    const clean = stripHtmlComments(source);
    const re = /<fieldset([^>]*)>\s*<legend([^>]*)>([\s\S]*?)<\/legend>/g;
    let m;
    while ((m = re.exec(clean)) !== null) {
      const attrs = m[1];
      const legendAttrs = m[2];
      const body = m[3];
      const interactive = /<(button|a|input|select|textarea)\b|role="tab"/.test(body);
      if (!interactive) continue;
      const line = clean.slice(0, m.index).split('\n').length;
      const clips = /class="[^"]*\boverflow-(hidden|auto|scroll|clip)\b/.test(attrs);
      if (clips) {
        failures.push(
          `${path}:${line} — <legend> 里有可交互元素,而 <fieldset> 带溢出裁剪 —— ` +
            'WebKit 上它们会看得见、点不动。裁剪放到 legend 之后的滚动区上。',
        );
      }
      const flexOrGrid = /class="[^"]*\b(flex|inline-flex|grid|inline-grid)\b/.test(attrs);
      const legendPositioned = /class="[^"]*\b(relative|absolute|sticky|fixed)\b/.test(legendAttrs);
      if (flexOrGrid && !legendPositioned) {
        failures.push(
          `${path}:${line} — flex / grid 的 <fieldset> 里,有可交互元素的 <legend> 本身没有定位 —— ` +
            'WebKit(macOS ≤ Safari 18.1、WebKitGTK ≤ 2.46)判定点击会跳过它:看得见、点不动。给 legend 加 `relative`。',
        );
      }
    }
  }

  // 3 · 两个 nav 必须仍在 legend 里
  const html = files.find((f) => f.path.endsWith('index.html'));
  if (!html) {
    failures.push('扫描面里没有 index.html。');
  } else {
    const bodies = legendBodies(html.source).map((b) => b.body).join('\n');
    for (const id of ['settings-nav', 'runtime-settings-nav']) {
      if (!bodies.includes(`id="${id}"`)) {
        failures.push(
          `index.html: \`#${id}\` 不在任何 <legend> 里 —— ` +
            `它不可见时 settings.js 会让 6 个面板只剩第 1 个可达,这不是观感问题。`,
        );
      }
    }
  }

  return failures;
}

// ---------------------------------------------------------------- 自测

const FIXTURE_HTML = `
<fieldset class="rounded-lg border px-4 pb-4 pt-4 relative z-10 flex flex-col">
  <legend class="px-1.5 relative">
    <!-- 注释里写 relative 不该打红 -->
    <span id="settings-nav" class="settings-nav" role="tablist">
      <button class="settings-navbtn"><svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="9"/></svg></button>
    </span>
  </legend>
  <div class="px-5">面板</div>
</fieldset>
<fieldset class="rounded-lg border px-4 pt-4 relative z-10 flex flex-col">
  <legend class="px-1.5">
    <span id="runtime-settings-nav" class="settings-nav" role="tablist"></span>
  </legend>
</fieldset>
`;

const FIXTURE_CSS = `
.settings-nav {
  display: flex;
  flex-wrap: wrap;
  gap: 0.5rem;
}
`;

const CASES = [
  { label: '干净夹具应当全绿', mutateHtml: (s) => s, mutateCss: (s) => s, expect: 0 },
  {
    label: '① 把 relative 加回 settings-nav',
    mutateHtml: (s) => s.replace('class="settings-nav" role="tablist">\n      <button', 'class="settings-nav relative z-10" role="tablist">\n      <button'),
    mutateCss: (s) => s,
    expect: 1,
  },
  {
    label: '① 换成 absolute 也要红',
    mutateHtml: (s) => s.replace('class="settings-navbtn"', 'class="settings-navbtn absolute"'),
    mutateCss: (s) => s,
    expect: 1,
  },
  {
    label: '① 换成 sticky 也要红',
    mutateHtml: (s) => s.replace('id="runtime-settings-nav" class="settings-nav"', 'id="runtime-settings-nav" class="settings-nav sticky"'),
    mutateCss: (s) => s,
    expect: 1,
  },
  {
    label: '② 绕开 class,改用 CSS 写 position',
    mutateHtml: (s) => s,
    mutateCss: (s) => s.replace('display: flex;', 'display: flex;\n  position: relative;'),
    expect: 1,
  },
  {
    label: '④ 有按钮的 legend 所在 fieldset 加回 overflow-hidden',
    mutateHtml: (s) => s.replace('relative z-10 flex flex-col">\n  <legend class="px-1.5 relative">\n    <!--', 'relative z-10 flex flex-col overflow-hidden">\n  <legend class="px-1.5 relative">\n    <!--'),
    mutateCss: (s) => s,
    expect: 1,
  },
  {
    label: '④ 没有可交互元素的 legend 所在 fieldset 裁剪不算',
    mutateHtml: (s) => s.replace('pt-4 relative z-10 flex flex-col">\n  <legend class="px-1.5">\n    <span id="runtime-settings-nav"', 'pt-4 relative z-10 flex flex-col overflow-hidden">\n  <legend class="px-1.5">\n    <span id="runtime-settings-nav"'),
    mutateCss: (s) => s,
    expect: 0,
  },
  {
    label: '⑤ flex fieldset 里有按钮的 legend 去掉自身定位(WebKit 点不动)',
    mutateHtml: (s) => s.replace('<legend class="px-1.5 relative">', '<legend class="px-1.5">'),
    mutateCss: (s) => s,
    expect: 1,
  },
  {
    label: '⑤ 同上,fieldset 换成 grid 也要红',
    mutateHtml: (s) => s
      .replace('<legend class="px-1.5 relative">', '<legend class="px-1.5">')
      .replace('pb-4 pt-4 relative z-10 flex flex-col">', 'pb-4 pt-4 relative z-10 grid">'),
    mutateCss: (s) => s,
    expect: 1,
  },
  {
    label: '⑤ 块级 fieldset 里有按钮的 legend 不定位不算(WebKit 块级 fieldset 会遍历 legend)',
    mutateHtml: (s) => s
      .replace('<legend class="px-1.5 relative">', '<legend class="px-1.5">')
      .replace('pb-4 pt-4 relative z-10 flex flex-col">', 'pb-4 pt-4 relative z-10">'),
    mutateCss: (s) => s,
    expect: 0,
  },
  {
    label: '③ 把 settings-nav 挪出 legend',
    mutateHtml: (s) => s.replace('id="settings-nav"', 'id="settings-nav-moved-out"'),
    mutateCss: (s) => s,
    expect: 1,
  },
];

function selfTest() {
  let bad = 0;
  for (const c of CASES) {
    const h = c.mutateHtml(FIXTURE_HTML);
    const css = c.mutateCss(FIXTURE_CSS);
    if (c.expect > 0 && h === FIXTURE_HTML && css === FIXTURE_CSS) {
      console.error(`✗ 自检变异是空操作(锚点失效): ${c.label}`);
      bad += 1;
      continue;
    }
    const got = auditLegends([{ path: 'apps/desktop/src/index.html', source: h }], css).length;
    const ok = c.expect === 0 ? got === 0 : got >= c.expect;
    if (!ok) {
      console.error(`✗ 自检失败: ${c.label} — 期望 ${c.expect} 条,实得 ${got} 条`);
      bad += 1;
    }
  }
  return bad;
}

function main() {
  if (selfTest() > 0) {
    console.error('✗ check:legend-no-positioned-child 自测未通过 —— 判据本身不可信,不再评估真文件。');
    process.exit(1);
  }

  const files = SOURCES.map((p) => ({ path: p, source: readFileSync(resolve(ROOT, p), 'utf8') }));
  const stylesCss = readFileSync(resolve(ROOT, 'apps/desktop/src/styles.css'), 'utf8');

  const failures = auditLegends(files, stylesCss);
  if (failures.length > 0) {
    console.error('✗ <legend> 定位守卫失败:');
    for (const f of failures) console.error(`  · ${f}`);
    process.exit(1);
  }
  console.log(
    '✓ <legend> 内无定位元素(class 与 CSS 两侧都查);可交互 legend 的 fieldset 不裁剪,' +
      'flex / grid fieldset 里的可交互 legend 本身已定位(WebKit 能点到);两个 nav 仍在 legend 里。',
  );
}

main();
