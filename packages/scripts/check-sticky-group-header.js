#!/usr/bin/env node
// @ts-check
/**
 * PAW · **代理节点页分组头粘性接线守卫**(2026-08-18 N-1;同日真机 A-2 加固)
 *
 * ## 它为什么存在
 *
 * 代理节点页的分组头原本随内容一起滚走,组内节点一多就看不见自己在哪个组里。
 * 修法是 `position: sticky`。这条修复有两个**极其安静的失效模式**:
 *
 * ### ① 祖先链上的 overflow
 *
 * ⭐⭐⭐ 祖先链上任何一层 `overflow: hidden/auto/scroll` 都会让 `position: sticky`
 * 静默失效 —— 不报错、不抛异常、不影响布局、没有任何测试会红。
 * 界面上的表现只有一个:**头又开始跟着滚了**,而 CSS 里那行 `position: sticky` 还好端端写着。
 *
 * 而 `.pg-section` **原本就有** `overflow: hidden`(配合 `border-radius` 裁掉溢出圆角的
 * 子元素)。⇒ 这次修复把它去掉,改由子元素自己圆角。
 *
 * ### ② ⭐⭐⭐ 背景 token 自己是半透明的(2026-08-18 真机 A-2 报红)
 *
 * 首版给 `.pg-header` 写的是 `background: var(--jiojiopaw-bg-subtle)`,
 * 判据当时只问了一句「是不是字面量 transparent」—— 不是,于是**判据绿了**。
 * 但那个 token 的取值是 `rgb(255 255 255 / calc(0.03 * var(--app-surface-opacity)))`,
 * **3% 白,肉眼全透**。真机上卡片直接从头底下透出来,两层内容叠在一起。
 *
 * ⇒ **「写了背景」与「背景盖得住」是两件事。** 判据必须**解析 token 的取值**,
 * 而不是只看声明在不在。
 *
 * ⚠ 本仓的不透明契约(styles.css 里 `--app-surface-opacity` 那段)写得很清楚:
 * 页内中性表面都跟随 `--app-surface-opacity` 变淡,**只有 `--jiojiopaw-bg-elevated`
 * 恒不透明**,专供弹窗 / 下拉 / 右键菜单这类「浮在内容上、必须读得清」的面。
 * 粘性分组头正是这一类。
 *
 * ⚠ hover 态是**独立的回归面**:`--jiojiopaw-bg-muted` 在浅色主题是 5% 黑,
 * 在三套主题里都跟着 `--app-surface-opacity` 走 ⇒ 只改静息态的话,
 * 头会**只在鼠标放上去的时候变透**,而那恰恰是用户正盯着它的时候。
 *
 * ## 七条判据
 *
 *  1. `.pg-section` 规则块内**不得**出现 `overflow: hidden/auto/scroll`;
 *  2. `.pg-header` 必须有 `position: sticky` 与 `top`;
 *  3. z-index 必须用**既有**的 `--z-sticky` 变量,不得写裸数字
 *     (仓里已定分层:sticky 200 < dropdown 500 < popover 700 < modal 1000);
 *  4. `.pg-section` 必须有 `scroll-margin-top` —— 否则右侧分组快速跳转
 *     (`proxies.js` 的 `scrollIntoView({block:'start'})`)的落点会被粘性头盖住;
 *  5. ⭐ `.pg-header` **静息态与 hover 态**的底色层都必须是 `var(--token)`,
 *     且该 token 的**每一处定义**都不透明。
 *  6. ⭐⭐⭐ 滚动容器 `#proxies-list` **不得有 `pt-*`(padding-top)**。
 *     Chromium 的 `position: sticky; top: 0` 钉在滚动容器的**内容盒**顶边,
 *     不是内边距盒 ⇒ padding-top 有多少,分组头上方就漏多少,内容从那条带子里
 *     滑过去看得一清二楚。2026-08-18 实测因果:0/8/24/40px ⇒ 漏光带 0/8/24/40px,严格 1:1。
 *  7. ⭐⭐⭐ `.pg-section` 必须有 `overflow: clip`,且 `.pg-header` 自身规则**不得**带圆角。
 *     带圆角的粘性头 = 两个透明缺口(命中测试实证:角上命中 `pg-leaves` 而非 `pg-header`),
 *     圆角改由 section 的 clip 从外面兜。⛔ 只加 clip 修不了缺口 —— 裁剪填不上一个洞。
 *  8. ⭐⭐ **皮肤模式**下分组头与节点卡片**同一种磨砂材质**(护眼皮肤下
 *     分组头比卡片亮一大截)。「盖得住」在这里不靠不透明,而靠「与卡片同一 alpha + 模糊」:
 *     `html.skin .pg-header` 与 `:hover` 的底色层都必须是 `html.skin .glass-card` 那一份
 *     (`--skin-card-alpha`,已含对比度保底),静息态必须带 `backdrop-filter` 与
 *     `-webkit-backdrop-filter` 的 `blur(≥12px)` —— 半透明而不模糊,卡片就会清清楚楚地从头底下穿过去。
 *     不用皮肤时仍按判据 ⑤(恒不透明)。
 *
 * ## ⚠ 判据守不了什么
 *
 * 守的是**接线**,不是**观感**。圆角是否还完整、头有没有真的停住、高亮跟不跟手 ——
 * **只有肉眼能判**。⇒ 本判据全绿 ≠ 效果正确,只等于「没被静默拆掉」。
 *
 * ## ⭐ 关于 `overflow: clip`(2026-08-18 实测更正)
 *
 * 本守卫首版写着「clip 依赖各端 WebView 版本 ⇒ 不用,留作退路」。
 * **那个判断当时没有实测支撑,现在改了**:在 Chromium 151 上量过 ——
 * 加 `overflow: clip` 前后分组头都稳定钉在同一位置(`clip` 不创建滚动容器,
 * 因而不阻断 sticky);而同一段代码里把 `overflow: hidden` 加回去,头当场掉到 -391px。
 *
 * ⇒ `clip` 现在是**必需项**(判据 ⑦),它是圆角缺口的唯一无 JS 修法。
 * ⚠ 老 WebKit(macOS 11/12 的 Safari 14/15)不认 `clip` ⇒ 声明作废、回落 `visible`,
 * 后果只是静止时头的方角戳出 section 的圆角一点点 —— 降级,不是断裂。
 *
 * Exit 0 = 七条都成立。
 */

import { readFileSync, existsSync } from 'node:fs';
import { resolve, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';

import { stripCssComments } from './text-source.js';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '../..');
const CSS = 'apps/desktop/src/styles.css';
/** token 还有一份定义在设计令牌产物里 —— 只看 styles.css 会漏掉深/浅两套基线值。 */
const TOKENS = 'packages/tokens/build/css/variables.css';
/** 滚动容器的 class 写在 HTML 里 —— 判据 ⑥ 要读它。 */
const HTML = 'apps/desktop/src/index.html';

// 剥注释。⚠ 注释里正写着「这里不能有 overflow: hidden」,不剥就会被自己的说明判红。
// 走共享 `stripCssComments`(等长涂白、认引号;以前是删除,偏移会漂)。

/**
 * 抽出某个选择器的所有规则块正文(传入的 css 应已剥注释)。
 * @param {string} css @param {string} selectorRe 已转义的选择器正则片段
 * @returns {string[]}
 */
export function ruleBodies(css, selectorRe) {
    const re = new RegExp('(?:^|[\\n};])\\s*' + selectorRe + '\\s*\\{([^}]*)\\}', 'g');
    return [...css.matchAll(re)].map((m) => m[1]);
}

/**
 * 一个 CSS 颜色取值是否**不透明**。
 *
 * ⚠ 判「不是 transparent」远远不够 —— 本轮真机报红的正是一个 3% alpha 的实色。
 * 保守起见:**认不出来就算透明**(宁可误红,不可假绿)。
 *
 * @param {string} value
 * @returns {boolean}
 */
export function isOpaqueColor(value) {
    const v = String(value).trim().toLowerCase();
    if (!v) return false;
    if (v.includes('transparent') || v.includes('currentcolor')) return false;
    // 跟随窗口不透明度曲线的一律算透明 —— 用户把窗口调淡时它就淡了。
    if (v.includes('--app-surface-opacity') || v.includes('--app-opacity')) return false;
    // #rgba / #rrggbbaa:带 alpha 分量。
    const hex = v.match(/^#([0-9a-f]+)$/);
    if (hex) {
        const h = hex[1];
        if (h.length === 4) return h[3] === 'f';
        if (h.length === 8) return h.slice(6) === 'ff';
        return h.length === 3 || h.length === 6;
    }
    // rgba()/hsla() 的第 4 个分量,或 rgb()/hsl() 斜杠语法的 alpha。
    const fn = v.match(/^(?:rgba?|hsla?)\(([^)]*)\)$/);
    if (fn) {
        const inner = fn[1];
        let alpha = null;
        if (inner.includes('/')) alpha = inner.split('/')[1];
        else if (inner.split(',').length === 4) alpha = inner.split(',')[3];
        if (alpha === null) return true;
        const a = alpha.trim();
        return a === '1' || a === '1.0' || a === '100%';
    }
    // color-mix 掺了 transparent 已被上面拦掉;其余无法静态判定的形式一律保守判透明。
    if (v.startsWith('color-mix(')) return false;
    if (v.startsWith('var(')) return false; // 交给调用方逐层解析,不在这里放行
    return true; // 具名颜色 / 实色关键字
}

/**
 * 取 `background` 声明**最后一层**的取值(多层背景里最终那层才是底色)。
 * @param {string} body @returns {string|null}
 */
export function finalBackgroundLayer(body) {
    const decls = [...body.matchAll(/(?:^|;)\s*background(?:-color)?\s*:([^;]*)/g)];
    if (decls.length === 0) return null;
    const value = decls[decls.length - 1][1];
    // 按顶层逗号切层,忽略括号内的逗号。
    const layers = [];
    let depth = 0;
    let cur = '';
    for (const ch of value) {
        if (ch === '(') depth += 1;
        if (ch === ')') depth -= 1;
        if (ch === ',' && depth === 0) {
            layers.push(cur);
            cur = '';
            continue;
        }
        cur += ch;
    }
    layers.push(cur);
    return layers[layers.length - 1].trim();
}

/**
 * 收集某个 token 的所有定义值。
 * @param {string} tokenCss @param {string} name 形如 `--jiojiopaw-bg-elevated`
 * @returns {string[]}
 */
export function tokenValues(tokenCss, name) {
    const re = new RegExp('(?:^|[\\n;{])\\s*' + name + '\\s*:([^;}]*)', 'g');
    return [...tokenCss.matchAll(re)].map((m) => m[1].trim());
}

/**
 * 检查一个底色层:必须是 `var(--token)`,且该 token 每一处定义都不透明。
 * @param {string} label @param {string|null} layer @param {string} tokenCss
 * @returns {string[]}
 */
function auditOpaqueLayer(label, layer, tokenCss) {
    if (layer === null) {
        return [`\`${label}\` 没有 background 声明 —— 粘性头必须有不透明底色,否则卡片会从它底下穿过去。`];
    }
    const m = layer.match(/^var\(\s*(--[\w-]+)\s*(?:,[\s\S]*)?\)$/);
    if (!m) {
        if (isOpaqueColor(layer)) {
            return [
                `\`${label}\` 的底色写成了裸值 \`${layer}\`。\n`
                + '      ⇒ 本仓的配色是单源的:同语义只留一个 token,不许在规则里落裸 hex。',
            ];
        }
        return [`\`${label}\` 的底色层 \`${layer}\` 既不是不透明实色,也不是 token 引用。`];
    }
    const name = m[1];
    const values = tokenValues(tokenCss, name);
    if (values.length === 0) {
        return [
            `\`${label}\` 用了 \`var(${name})\`,但**全仓找不到它的定义**。\n`
            + '      ⇒ 未定义的 token 会让整条声明作废,背景直接变透明(本仓踩过)。',
        ];
    }
    const translucent = values.filter((v) => !isOpaqueColor(v));
    if (translucent.length > 0) {
        return [
            `\`${label}\` 的底色 \`var(${name})\` 有 ${translucent.length}/${values.length} 处定义是**半透明**的:\n`
            + translucent.map((v) => `        · ${v}`).join('\n') + '\n'
            + '      ⛔ 「写了背景」≠「背景盖得住」 —— 2026-08-18 真机 A-2 报红的正是\n'
            + '        `--jiojiopaw-bg-subtle`(3% 白),它不是字面量 transparent,所以旧判据是绿的。\n'
            + '      ⇒ 浮在内容上的面请用 `--jiojiopaw-bg-elevated`(本仓不透明契约里唯一恒不透明的),\n'
            + '        需要叠色时把半透明色作为**上层**、把 elevated 作为**最后一层**。',
        ];
    }
    return [];
}

/**
 * 审计。**纯函数** —— 自检喂给同一段代码。
 * @param {string} css @param {string} tokenCss @param {string} html
 * @returns {string[]}
 */
export function auditStickyGroupHeader(css, tokenCss, html) {
    /** @type {string[]} */
    const failures = [];
    const c = stripCssComments(css);
    const tc = stripCssComments(tokenCss);

    const sectionBlocks = ruleBodies(c, '\\.pg-section');
    if (sectionBlocks.length === 0) {
        failures.push('找不到 `.pg-section` 规则块 —— 结构变了就更新本守卫,别让它扫空气。');
    } else {
        for (const body of sectionBlocks) {
            const bad = body.match(/overflow\s*:\s*(hidden|auto|scroll)/);
            if (bad) {
                failures.push(
                    `\`.pg-section\` 里出现 \`overflow: ${bad[1]}\`。\n`
                    + '      ⛔ 它会让 `.pg-header` 的 `position: sticky` **静默失效** ——\n'
                    + '        不报错、不影响布局、没有任何测试会红,界面上只表现为「分组头又跟着滚了」。\n'
                    + '      ⇒ 圆角请由子元素自己负责(头圆上两角、`.pg-body` 圆下两角),\n'
                    + '        或改用 `overflow: clip`(⚠ 依赖各端 WebView 版本,会破坏三端一致)。',
                );
            }
        }
        if (!sectionBlocks.some((b) => /overflow\s*:\s*clip/.test(b))) {
            failures.push(
                '`.pg-section` 没有 `overflow: clip`。\n'
                + '      ⛔ 粘性头的两个圆角是**透明缺口**,底下的卡片会从缺口里透出来\n'
                + '        (命中测试实证:角上命中的是 `pg-leaves` 而不是 `pg-header`)。\n'
                + '      ⇒ 圆角必须由 section 从**外面**兜:头方角 + section `overflow: clip`。\n'
                + '      ⚠ `clip` 不创建滚动容器,**不阻断 sticky**(Chromium 151 实测);\n'
                + '        它与上面「不得有 hidden/auto/scroll」那条不矛盾。',
            );
        }
        if (!sectionBlocks.some((b) => /scroll-margin-top\s*:/.test(b))) {
            failures.push(
                '`.pg-section` 没有 `scroll-margin-top`。\n'
                + '      ⇒ 右侧分组快速跳转用 `scrollIntoView({block:\'start\'})`,\n'
                + '        没有它,跳过去之后目标组的标题会**被粘性头盖住**。',
            );
        }
    }

    const headers = ruleBodies(c, '\\.pg-header');
    if (headers.length === 0) {
        failures.push('找不到 `.pg-header` 规则块 —— 结构变了就更新本守卫。');
    } else {
        const header = headers[0];
        if (!/position\s*:\s*sticky/.test(header)) {
            failures.push(
                '`.pg-header` 不再是 `position: sticky` —— 分组头会跟着内容滚走(2026-08-18 N-1 的原状)。',
            );
        }
        if (!/\btop\s*:/.test(header)) {
            failures.push('`.pg-header` 缺 `top` —— `position: sticky` 没有 `top` 时不会吸附任何位置。');
        }
        if (!/z-index\s*:\s*var\(--z-sticky\)/.test(header)) {
            failures.push(
                '`.pg-header` 的 z-index 不是 `var(--z-sticky)`。\n'
                + '      ⇒ 仓里已定分层(sticky 200 < dropdown 500 < popover 700 < modal 1000)。\n'
                + '        写裸数字迟早会压过下拉或被弹窗压住,而那是只有肉眼能发现的缺陷。',
            );
        }
        const radius = header.match(/border-radius\s*:([^;}]*)/);
        if (radius && !/^\s*0\s*$/.test(radius[1])) {
            failures.push(
                `\`.pg-header\` 自身带圆角(\`border-radius:${radius[1].trim()}\`)。\n`
                + '      ⛔ 粘住时那两个角就是两个**透明缺口**,卡片从缺口里透出来。\n'
                + '      ⇒ 展开态的头必须是**方角**,圆角交给 `.pg-section { overflow: clip }` 从外面兜。\n'
                + '      ⚠ 收起态是例外(`.pg-section:not(.is-open) > .pg-header` 圆四角)——\n'
                + '        收起时没有 body,不存在「有东西从缺口透出来」的可能。',
            );
        }
        failures.push(...auditOpaqueLayer('.pg-header', finalBackgroundLayer(header), tc));
    }

    // ── 判据 ⑥:滚动容器不得有纵向内边距 ──────────────────────────
    const listTag = html.match(/<div[^>]*id="proxies-list"[^>]*>/);
    if (!listTag) {
        failures.push('`index.html` 里找不到 `#proxies-list` —— 结构变了就更新本守卫,别让它扫空气。');
    } else {
        const cls = (listTag[0].match(/class="([^"]*)"/) || [, ''])[1];
        const pad = cls.split(/\s+/).filter((c) => /^-?p[ty]-/.test(c));
        if (pad.length > 0) {
            failures.push(
                `\`#proxies-list\` 带纵向内边距 class:\`${pad.join(' ')}\`。\n`
                + '      ⛔ Chromium 的 `position: sticky; top: 0` 钉在滚动容器的**内容盒**顶边,\n'
                + '        不是内边距盒 ⇒ padding-top 有多少,分组头上方就漏多少,\n'
                + '        内容从那条带子里滑过去看得一清二楚(2026-08-18 真机报红)。\n'
                + '        实测因果:padding-top 0/8/24/40px ⇒ 漏光带 0/8/24/40px,严格 1:1。\n'
                + '      ⚠ 别用 `top: -0.5rem` 抵消 —— 那依赖「Chromium 钉在内容盒」这一条,\n'
                + '        而 mac 的 WKWebView / Linux 的 WebKitGTK 未实测。去掉 padding 才是引擎无关的。',
            );
        }
    }

    const hovers = ruleBodies(c, '\\.pg-header:hover');
    if (hovers.length === 0) {
        failures.push('找不到 `.pg-header:hover` 规则块 —— 结构变了就更新本守卫。');
    } else {
        failures.push(...auditOpaqueLayer('.pg-header:hover', finalBackgroundLayer(hovers[0]), tc));
    }
    failures.push(...auditSkinFrosted(c));
    return failures;
}

/** 模糊半径下限:低于它,滑过分组头底下的卡片文字仍然辨认得出。 */
const MIN_FROST_BLUR_PX = 12;

/**
 * 判据 ⑧:皮肤模式下分组头 = 磨砂卡片同款材质。
 * @param {string} c 已剥注释的 styles.css
 * @returns {string[]}
 */
export function auditSkinFrosted(c) {
    /** @type {string[]} */
    const failures = [];
    const card = c.match(/html\.skin \.glass-card[^{]*\{([^}]*)\}/);
    const cardLayer = card ? finalBackgroundLayer(card[1]) : null;
    if (!cardLayer || !/var\(--skin-card-alpha/.test(cardLayer)) {
        failures.push('找不到 `html.skin .glass-card` 的磨砂底色(`--skin-card-alpha`)—— 结构变了就更新本守卫。');
        return failures;
    }
    const rest = ruleBodies(c, 'html\\.skin\\s+\\.pg-header');
    const hover = ruleBodies(c, 'html\\.skin\\s+\\.pg-header:hover');
    if (rest.length === 0 || hover.length === 0) {
        failures.push(
            '皮肤模式缺 `html.skin .pg-header` / `:hover` 规则 —— 分组头会回到恒不透明的浮层色,\n'
            + '      在图片上比磨砂卡片亮 / 暗一大截(报的原状)。',
        );
        return failures;
    }
    const norm = (/** @type {string|null} */ v) => String(v ?? '').replace(/\s+/g, ' ').trim();
    for (const [label, body] of [['html.skin .pg-header', rest[0]], ['html.skin .pg-header:hover', hover[0]]]) {
        const layer = finalBackgroundLayer(body);
        if (norm(layer) !== norm(cardLayer)) {
            failures.push(
                `\`${label}\` 的底色层 \`${norm(layer)}\` 与磨砂卡片 \`${norm(cardLayer)}\` 不是同一种材质。\n`
                + '      ⇒ 皮肤模式下分组头必须与节点卡片同一 alpha(它已含对比度保底),否则一眼就能看出两种面。',
            );
        }
    }
    for (const prop of ['backdrop-filter', '-webkit-backdrop-filter']) {
        const m = rest[0].match(new RegExp(`(?:^|;)\\s*${prop.replace(/-/g, '\\-')}\\s*:[^;]*blur\\(\\s*(\\d+(?:\\.\\d+)?)px`));
        if (!m || Number(m[1]) < MIN_FROST_BLUR_PX) {
            failures.push(
                `\`html.skin .pg-header\` 缺 \`${prop}: blur(≥${MIN_FROST_BLUR_PX}px)\`。\n`
                + '      ⛔ 半透明而不模糊 = 吸住时卡片清清楚楚地从头底下穿过去(2026-08-18 真机 A-2 的形状)。',
            );
        }
    }
    return failures;
}

/** 自检:缺陷喂进**同一个**函数必须变红。 @returns {string[]} */
function selfTest() {
    /** @type {string[]} */
    const bad = [];
    const ok = [
        '',
        '.pg-section {',
        '  border-radius: 0.75rem;',
        '  overflow: clip;',
        '  flex-shrink: 0;',
        '}',
        '.pg-header {',
        '  position: sticky;',
        '  top: 0;',
        '  z-index: var(--z-sticky);',
        '  background: var(--jiojiopaw-bg-elevated);',
        '  border-radius: 0;',
        '}',
        '.pg-section {',
        '  scroll-margin-top: 3rem;',
        '}',
        '.pg-header:hover {',
        '  background:',
        '    linear-gradient(var(--jiojiopaw-bg-muted), var(--jiojiopaw-bg-muted)),',
        '    var(--jiojiopaw-bg-elevated);',
        '}',
        'html.skin .glass-card,',
        'html.skin .glass-card:hover {',
        '  background: rgb(var(--skin-tint) / var(--skin-card-alpha, 0.7));',
        '  backdrop-filter: blur(20px) saturate(1.2);',
        '}',
        'html.skin .pg-header {',
        '  background: rgb(var(--skin-tint) / var(--skin-card-alpha, 0.7));',
        '  backdrop-filter: blur(20px) saturate(1.2);',
        '  -webkit-backdrop-filter: blur(20px) saturate(1.2);',
        '}',
        'html.skin .pg-header:hover {',
        '  background:',
        '    linear-gradient(var(--jiojiopaw-bg-muted), var(--jiojiopaw-bg-muted)),',
        '    rgb(var(--skin-tint) / var(--skin-card-alpha, 0.7));',
        '}',
        '',
    ].join('\n');
    const tokens = [
        'html.dark { --jiojiopaw-bg-elevated: #1c1c1e;',
        '  --jiojiopaw-bg-subtle: rgb(255 255 255 / calc(0.03 * var(--app-surface-opacity))); }',
        'html:not(.dark) { --jiojiopaw-bg-elevated: #ffffff; --jiojiopaw-bg-subtle: rgba(0, 0, 0, 0.03); }',
        'html.theme-pink { --jiojiopaw-bg-elevated: #fff5fa; --jiojiopaw-bg-muted: #f2d4e2; }',
    ].join('\n');

    /** 干净的滚动容器:**没有**任何 `pt-*` / `py-*`。 */
    const okHtml = '<div id="proxies-list" role="listbox" class="flex flex-col gap-2 overflow-y-auto pr-2 -mb-8 relative z-10">';

    /**
     * @param {string} label @param {string} css @param {boolean} expectFail
     * @param {string} [tk] @param {string} [ht]
     */
    const probe = (label, css, expectFail, tk, ht) => {
        const red = auditStickyGroupHeader(
            css,
            tk === undefined ? tokens : tk,
            ht === undefined ? okHtml : ht,
        ).length > 0;
        if (red !== expectFail) bad.push(`自检「${label}」期望${expectFail ? '红' : '绿'},实得相反`);
    };
    /** 变异必须真的改动了文本 —— 否则「负向对照」其实是拿原文在跑。 */
    const mutate = (from, to) => {
        const out = ok.replace(from, to);
        if (out === ok) bad.push(`自检变异是空操作:${String(from)}`);
        return out;
    };

    probe('干净的现状', ok, false);
    probe('⭐⭐⭐ overflow:hidden 被加回 .pg-section(判据 ① 的存在理由)',
        mutate('  flex-shrink: 0;', '  overflow: hidden;\n  flex-shrink: 0;'), true);
    probe('⭐ overflow:auto 同样阻断', mutate('  flex-shrink: 0;', '  overflow: auto;'), true);
    probe('⭐ sticky 被去掉', mutate('position: sticky;', 'position: relative;'), true);
    probe('⭐ 缺 top', mutate('  top: 0;\n', ''), true);
    probe('⭐ z-index 写成裸数字', mutate('var(--z-sticky)', '200'), true);
    probe('⭐ 背景写成字面量 transparent',
        mutate('  background: var(--jiojiopaw-bg-elevated);\n  border', '  background: transparent;\n  border'), true);
    // ⭐⭐⭐ 本轮真机 A-2 的原形:不是 transparent,却是 3% alpha。
    probe('⭐⭐⭐ 静息态回到半透明 token(A-2 的原形,旧判据在此假绿)',
        mutate('  background: var(--jiojiopaw-bg-elevated);\n  border', '  background: var(--jiojiopaw-bg-subtle);\n  border'), true);
    probe('⭐⭐ hover 态回到半透明 token(只改静息态的半吊子修复)',
        mutate('    var(--jiojiopaw-bg-elevated);\n}', '    var(--jiojiopaw-bg-subtle);\n}'), true);
    probe('⭐⭐ 底色 token 全仓没有定义(未定义 token 整条声明作废)',
        mutate('  background: var(--jiojiopaw-bg-elevated);\n  border', '  background: var(--jiojiopaw-bg-nope);\n  border'), true);
    probe('⭐ 底色写成裸 hex(破坏配色单源)',
        mutate('  background: var(--jiojiopaw-bg-elevated);\n  border', '  background: #1c1c1e;\n  border'), true);
    probe('⭐⭐ token 只有一处定义变半透明也要红', ok, true,
        tokens.replace('--jiojiopaw-bg-elevated: #ffffff;', '--jiojiopaw-bg-elevated: rgba(255,255,255,0.5);'));
    probe('⭐ 缺 scroll-margin-top(跳转落点被盖)',
        mutate('.pg-section {\n  scroll-margin-top: 3rem;\n}\n', ''), true);
    probe('⭐ 规则块整个不见了', '.other { color: red; }', true);
    // ⚠ 假阳性防线:**注释里写着「不能有 overflow: hidden」不得被判红**。
    probe('⭐⭐ 注释里提到 overflow:hidden 不得误报',
        mutate('  flex-shrink: 0;', '  /* 这里不能有 overflow: hidden,会杀死 sticky */\n  flex-shrink: 0;'), false);
    // `.pg-body` 上的 overflow:hidden 是**允许**的(它是子元素,不是祖先)。
    probe('⭐ .pg-body 的 overflow:hidden 是允许的',
        `${ok}\n.pg-section.is-open > .pg-body { overflow: hidden; }`, false);

    // ── 判据 ⑥:滚动容器的纵向内边距 ──────────────────────────────
    probe('⭐⭐⭐ #proxies-list 把 pt-2 加回来(真机报红的原形:8px 漏光带)', ok, true, undefined,
        okHtml.replace('overflow-y-auto pr-2', 'overflow-y-auto pr-2 pt-2 -mt-2'));
    probe('⭐ py-* 同样会开出漏光带', ok, true, undefined,
        okHtml.replace('overflow-y-auto pr-2', 'overflow-y-auto pr-2 py-2'));
    probe('⭐⭐ pr-2(横向)是**允许**的 —— 不得误伤', ok, false, undefined, okHtml);
    probe('⭐ #proxies-list 整个不见了', ok, true, undefined, '<div id="something-else"></div>');

    // ── 判据 ⑦:圆角缺口 ─────────────────────────────────────────
    probe('⭐⭐⭐ .pg-header 又带上圆角(缺口漏光的原形)',
        mutate('  border-radius: 0;\n}', '  border-radius: calc(0.75rem - 1px) calc(0.75rem - 1px) 0 0;\n}'), true);
    probe('⭐⭐⭐ .pg-section 的 overflow: clip 被删(圆角没人兜)',
        mutate('  overflow: clip;\n', ''), true);
    // ⚠ 收起态那条圆四角是**允许**的 —— 它不是 `.pg-header` 自身规则。
    probe('⭐⭐ 收起态 `:not(.is-open) > .pg-header` 圆四角不得误报',
        `${ok}\n.pg-section:not(.is-open) > .pg-header { border-radius: calc(0.75rem - 1px); }`, false);

    // ── 判据 ⑧:皮肤模式下的磨砂分组头 ───────────────────
    probe('⭐⭐ 皮肤模式分组头规则被删(回到恒不透明浮层色,报上来的原状)',
        mutate('html.skin .pg-header {\n  background: rgb(var(--skin-tint) / var(--skin-card-alpha, 0.7));\n  backdrop-filter: blur(20px) saturate(1.2);\n  -webkit-backdrop-filter: blur(20px) saturate(1.2);\n}\n', ''), true);
    probe('⭐⭐ 皮肤模式分组头改回不透明浮层色(与卡片两种材质)',
        mutate('html.skin .pg-header {\n  background: rgb(var(--skin-tint) / var(--skin-card-alpha, 0.7));',
            'html.skin .pg-header {\n  background: var(--jiojiopaw-bg-elevated);'), true);
    probe('⭐⭐⭐ 皮肤模式分组头半透明却不模糊(卡片从头底下穿过去)',
        mutate('  backdrop-filter: blur(20px) saturate(1.2);\n  -webkit-backdrop-filter: blur(20px) saturate(1.2);\n}\nhtml.skin .pg-header:hover',
            '}\nhtml.skin .pg-header:hover'), true);
    probe('⭐ 只写了标准属性,漏了 WebKit 前缀(mac 上不模糊)',
        mutate('  -webkit-backdrop-filter: blur(20px) saturate(1.2);\n}\nhtml.skin .pg-header:hover', '}\nhtml.skin .pg-header:hover'), true);
    probe('⭐ 模糊半径太小(4px 糊不住字)',
        mutate('  backdrop-filter: blur(20px) saturate(1.2);\n  -webkit-backdrop-filter: blur(20px) saturate(1.2);\n}\nhtml.skin .pg-header:hover',
            '  backdrop-filter: blur(4px);\n  -webkit-backdrop-filter: blur(4px);\n}\nhtml.skin .pg-header:hover'), true);
    probe('⭐⭐ hover 态换了另一个 alpha(悬停时变成第二种面)',
        mutate('    rgb(var(--skin-tint) / var(--skin-card-alpha, 0.7));\n}\n', '    rgb(var(--skin-tint) / 0.4);\n}\n'), true);

    // 单元:颜色判定本身 —— 判据 ⑤ 的全部重量都压在它上面。
    /** @type {Array<[string, boolean]>} */
    const colorCases = [
        ['#1c1c1e', true],
        ['#fff', true],
        ['#ffffffff', true],
        ['#ffffff80', false],
        ['rgb(28 28 30)', true],
        ['rgba(0, 0, 0, 0.03)', false],
        ['rgba(0,0,0,1)', true],
        ['rgb(255 255 255 / calc(0.03 * var(--app-surface-opacity)))', false],
        ['rgb(44 44 46 / var(--app-surface-opacity))', false],
        ['transparent', false],
        ['color-mix(in srgb, #fff 92%, transparent)', false],
    ];
    for (const [v, want] of colorCases) {
        if (isOpaqueColor(v) !== want) bad.push(`isOpaqueColor("${v}") 期望 ${want},实得相反`);
    }
    return bad;
}

function main() {
    const selfFailures = selfTest();
    if (selfFailures.length > 0) {
        console.error('SELF-TEST FAILED —— 守卫自己坏了,它的结论不可信:\n');
        for (const f of selfFailures) console.error(`  - ${f}`);
        process.exitCode = 1;
        return;
    }
    for (const rel of [CSS, TOKENS, HTML]) {
        if (!existsSync(resolve(ROOT, rel))) {
            console.error(`✗ 目标不存在,守卫钉错了位置:${rel}`);
            process.exitCode = 1;
            return;
        }
    }
    const css = readFileSync(resolve(ROOT, CSS), 'utf8');
    const tokenCss = `${css}\n${readFileSync(resolve(ROOT, TOKENS), 'utf8')}`;
    const html = readFileSync(resolve(ROOT, HTML), 'utf8');
    const failures = auditStickyGroupHeader(css, tokenCss, html);

    console.log('========================================');
    console.log('  Sticky Group Header Guard (2026-08-18 N-1 / 真机 A-2 / A-2 二轮)');
    console.log('  Self-test: PASS(29 条用例 + 11 条颜色单元,已证明本守卫会变红)');
    console.log('  ⚠ 守的是接线,不是观感 —— 吸附效果与圆角观感仍需目视');
    console.log('========================================\n');

    if (failures.length > 0) {
        console.error('✗ 违规:\n');
        for (const f of failures) console.error(`  - ${f}\n`);
        process.exitCode = 1;
        return;
    }
    console.log('OK —— 分组头 sticky 接线完整(滚动容器无纵向内边距、无阻断 overflow、'
        + '有 clip/top/z-index/scroll-margin-top、头无圆角、底色 token 全主题不透明、皮肤模式与卡片同一磨砂)。\n');
}

main();
