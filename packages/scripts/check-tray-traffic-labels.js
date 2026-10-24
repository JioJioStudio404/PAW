#!/usr/bin/env node
// @ts-check
/**
 * PAW · **托盘悬停速率标签的接线与等宽前提**(2026-08-18 真机 E-3)
 *
 * ## 它为什么存在
 *
 * Windows 托盘悬停提示是 `NOTIFYICONDATAW.szTip` —— 一个 `[u16; 128]` 的**纯文本**,
 * 由 shell 用系统 UI 字体(默认 Segoe UI 9pt,**比例字体**)渲染。没有标记语言、
 * 没有图片通道、没有字体控制。⇒ 想让两行对齐,**只有一条路:让两个标签本身等宽。**
 *
 * ### ⭐⭐⭐ 上一版为什么歪(补空格补不出来)
 *
 * GDI 实测(Segoe UI 9pt @96DPI,NoPadding):`Download` 54 px、`Upload` 38 px,
 * 缺口 **16 px**;而补位用的 U+2007 FIGURE SPACE **只有 6 px**,补两个 = 12 px
 * ⇒ **剩 4 px 对不齐**。真机截图里两行歪掉的全部原因就是这个:
 * **补齐按「字符数」,排版按「像素」。**
 *
 * ⇒ 修法:标签随界面语言走。中文 `下载`/`上传` 各 26 px(CJK 表意字全角等宽)
 * ⇒ 错位 **0 px**。英文保留不等长,只做逼近。
 *
 * ## 七条判据
 *
 *  1. **Rust 侧存在这两个标签**:`TrayLabels` 有 `traffic_down` / `traffic_up`;
 *  2. **前端能把它们推下来**:`TrayMenuParams` 有 `traffic_down_text` /
 *     `traffic_up_text`,且 `update_tray_full_menu` 真的把 params 赋给了 labels;
 *  3. **消费端用的是运行时值,不是默认常量** —— `format_tooltip` 必须收标签参数,
 *     且 `tray.rs` 的调用**不得**直接把 `TOOLTIP_LABEL_*_DEFAULT` 传进去
 *     (那会变成「接线齐全但永远显示英文」,而没有任何东西报错);
 *  4. **前端真的发了**:`ui/tray.js` 的 params 里有 `trafficDownText` / `trafficUpText`;
 *  5. ⭐⭐⭐ **等宽前提**:i18n 的 zh 侧两个词**字符数必须相等** —— 这是中文能对齐的
 *     全部依据。en 侧允许不等(已知、已决、已记),但**必须显式在这里豁免**,
 *     所以将来加第三种语言时会被这条判据逼着做一次决定;
 *  6. ⭐⭐ **单位全称**:`format_tooltip` 必须走 `UnitStyle::Full`。
 *     2026-08-18 真机:托盘写 `821B/s`,而**同一台机器上**控制台写 `20.78 KB/s`
 *     (`utils/format.js` 的 `['B/s','KB/s','MB/s','GB/s']`)。两者进制**相同**(都 1024),
 *     只是拼写不同 ⇒ 同一份流量两种读法,正是「同一个量两种读数」那个形状;
 *  7. ⛔ **mac/Linux 不得再往托盘写速率文字** ——
 *     `set_speed_text` 的非 Windows 分支不得出现 `set_title(Some(..))`；
 *     `format_title` 不得回来；`traffic::set_enabled` 的非 Windows 闸不得撤掉。
 *     ⭐ 本条由旧判据「菜单栏 title 必须留在缩写」**迁移**而来：2026-08-19
 *     把那个常驻读数整个下线（顶栏被长期占着，观感不好）。
 *
 * ## ⚠ 判据守不了什么
 *
 * 字符数不等于像素宽度。判据只能守「同字符数」,守不住「同像素」——
 * 后者只在 CJK 表意字这类**全角等宽**的脚本里才由前者推出。
 * 换成别的脚本(比如西里尔、阿拉伯)时,这条判据会**继续绿,而界面会歪**。
 * ⇒ 加语言时请用 GDI 实测宽度,别只看这里绿。
 *
 * Exit 0 = 七条都成立。
 */

import { readFileSync, existsSync } from 'node:fs';
import { resolve, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';

import { stripJsComments } from './js-source.js';
import { stripComments as stripRustComments } from './rust-source.js';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '../..');
const TRAY_RS = 'apps/desktop/src-tauri/src/tray.rs';
const TRAFFIC_RS = 'apps/desktop/src-tauri/src/core/traffic.rs';
const TRAY_JS = 'apps/desktop/src/ui/tray.js';
const I18N = 'apps/desktop/src/i18n.js';

/** 两个 i18n 键。zh 侧必须等长;en 侧在下面显式豁免。 */
const KEY_DOWN = 'trayTrafficDown';
const KEY_UP = 'trayTrafficUp';
/**
 * 允许「两个标签不等长」的语言下标(0 = en,1 = zh —— 与仓里其它 i18n 判据同一约定)。
 *
 * ⚠ 这个豁免是**知情决定**,不是遗漏:2026-08-18 定「英文保持之前的
 * download/up 不变」。英文残余错位约 4 px。
 */
const UNEQUAL_ALLOWED = new Set([0]);
const SIDE_NAME = ['en', 'zh'];


/**
 * 审计。**纯函数** —— 自检喂给同一段代码。
 *
 * @param {string} trayRs @param {string} trafficRs @param {string} trayJs @param {string} i18n
 * @returns {string[]}
 */
export function auditTrayTrafficLabels(trayRs, trafficRs, trayJs, i18n) {
    /** @type {string[]} */
    const failures = [];
    // 剥掉注释 —— 否则本文件的说明文字会把判据自己判红(本仓踩过三次)。
    // Rust 与 JS 各走共享实现。以前是一份私有正则:只剥整行 `//`(行尾注释照样算数),
    // 块注释是删除而不是涂白。
    const tray = stripRustComments(trayRs);
    const traffic = stripRustComments(trafficRs);
    const js = stripJsComments(trayJs);

    // ── 判据 1:TrayLabels 有这两个字段 ────────────────────────────
    for (const field of ['traffic_down', 'traffic_up']) {
        if (!new RegExp(`pub\\s+${field}\\s*:\\s*String`).test(tray)) {
            failures.push(`\`TrayLabels\` 缺字段 \`${field}\` —— 语言信息没有落脚点。`);
        }
    }

    // ── 判据 2:params 能带进来,而且真的被赋值 ────────────────────
    for (const field of ['traffic_down_text', 'traffic_up_text']) {
        if (!new RegExp(`pub\\s+${field}\\s*:\\s*String`).test(tray)) {
            failures.push(`\`TrayMenuParams\` 缺字段 \`${field}\` —— 前端推不下来。`);
        }
    }
    for (const [dst, src] of [['traffic_down', 'traffic_down_text'], ['traffic_up', 'traffic_up_text']]) {
        if (!new RegExp(`${dst}\\s*:\\s*params\\.${src}`).test(tray)) {
            failures.push(
                `\`update_tray_full_menu\` 没有把 \`params.${src}\` 赋给 \`${dst}\`。\n`
                + '      ⇒ 「算出来了」与「有人用」是两件事:字段都在、命令也成功,\n'
                + '        托盘却永远显示默认英文,而且没有任何东西报错。',
            );
        }
    }

    // ── 判据 3:消费端收的是运行时值 ───────────────────────────────
    const sig = traffic.match(/pub fn format_tooltip\(([^)]*)\)/);
    if (!sig) {
        failures.push('找不到 `format_tooltip` —— 结构变了就更新本守卫,别让它扫空气。');
    } else if (!/down_label\s*:\s*&str/.test(sig[1]) || !/up_label\s*:\s*&str/.test(sig[1])) {
        failures.push(
            '`format_tooltip` 不再接收标签参数 —— 标签又被写死在函数里了。\n'
            + `      当前签名:(${sig[1].trim()})`,
        );
    }
    // ⭐ 单位必须是**全称**(`KB/s`),与控制台的 `utils/format.js` 对齐。
    //   2026-08-18 真机:托盘写 `821B/s`,同机控制台写 `20.78 KB/s` —— 进制相同(都 1024),
    //   只是拼写不同 ⇒ 同一份流量两种读法,正是「同一个量两种读数」那个形状。
    //   ⚠ 判的是 tooltip 用了 `UnitStyle::Full`,**不**要求 mac/Linux 的 title 也换 ——
    //     菜单栏是常驻占位,全称每行 +2 字符(决定只改 Windows)。
    // ⚠ 函数体必须**只取到自己的收尾大括号**。首版用 `[\s\S]*?format_rate\(` 直接在全文件上
    //   懒匹配,于是它跑出函数体、匹配到测试区里的 `format_rate(`,两条判据双双假绿
    //   (2026-08-18 对真文件跑负向对照当场抓到)。⇒ 一律先切出函数体再判。
    /** @param {string} name @returns {string|null} */
    const fnBody = (name) => {
        const m = traffic.match(new RegExp(`pub fn ${name}\\([\\s\\S]*?\\)\\s*->\\s*String\\s*\\{`));
        if (!m || m.index === undefined) return null;
        const from = m.index + m[0].length;
        const end = traffic.indexOf('\n}', from);
        return end === -1 ? null : traffic.slice(from, end);
    };

    /**
     * 同上,但切的是 `tray.rs` 里返回 `()` 的函数(新增判据要看 `set_speed_text`)。
     * ⚠ 同样必须只取到自己的收尾大括号 —— 上面那条注释记的假绿就是这么来的。
     * @param {string} name @returns {string|null}
     */
    const trayFnBody = (name) => {
        const m = tray.match(new RegExp(`pub fn ${name}\\([\\s\\S]*?\\)\\s*\\{`));
        if (!m || m.index === undefined) return null;
        const from = m.index + m[0].length;
        const end = tray.indexOf('\n}', from);
        return end === -1 ? null : tray.slice(from, end);
    };

    const tipBody = fnBody('format_tooltip');
    if (tipBody === null) {
        failures.push('抓不到 `format_tooltip` 的函数体 —— 结构变了就更新本守卫。');
    } else {
        // ⚠ 判「有没有 Full」不够:真文件有**两处**速率调用,只改回一处仍然留着 Full。
        //   ⇒ 正面要求「一个裸的 `format_rate(` 都不许有」。
        const bare = tipBody.match(/\bformat_rate\(/g);
        if (bare || !/UnitStyle::Full/.test(tipBody)) {
            failures.push(
                '`format_tooltip` 里有速率没走 `UnitStyle::Full`'
                + `${bare ? `(${bare.length} 处裸 \`format_rate(\`)` : ''}。\n`
                + '      ⛔ 托盘会退回缩写单位(`2.6K/s`),而控制台写的是 `2.60 KB/s` ——\n'
                + '        同一份流量两种读法,而且没有任何东西会报错。',
            );
        }
    }

    // ⭐⭐⭐ 判据迁移(**不是删除**)。
    //
    // 这里原来判的是「`format_title`(mac/Linux 菜单栏)不得改成全称单位」——
    // 防的是「顺手统一一下」把 Windows tooltip 的长文案塞进常驻菜单栏。
    //
    // 决定把 mac/Linux 的常驻读数**整个下线**(只留图标),
    // `format_title` / `pad_left` 随之删除。原判据的锚点没了,但它守的东西没消失,
    // 只是变了形状:**那两端不该再往托盘写任何速率文字**。
    // ⇒ 判据跟着搬到 `tray.rs` 的非 Windows 分支上。
    // ⛔ 锚点没了就把判据一起删掉,是本仓明令禁止的动作。
    if (/\bfn\s+format_title\s*\(/.test(traffic)) {
        failures.push(
            '`format_title` 又回来了。\n'
            + '      ⚠ mac/Linux 的常驻菜单栏读数已下线(顶栏被长期占着,观感不好)。\n'
            + '        要恢复请先改那条决定,并同时撤掉 `traffic::set_enabled` 里的非 Windows 闸 ——\n'
            + '        否则采集器不跑,写进去的永远是同一个数。',
        );
    }
    const speedFn = trayFnBody('set_speed_text');
    if (speedFn === null) {
        failures.push('抓不到 `set_speed_text` 的函数体 —— 结构变了就更新本守卫。');
    } else {
        const nonWin = speedFn.slice(speedFn.indexOf('#[cfg(not(windows))]'));
        if (speedFn.includes('#[cfg(not(windows))]') && /set_title\s*\(\s*Some/.test(nonWin)) {
            failures.push(
                '`set_speed_text` 的非 Windows 分支又在写托盘 title。\n'
                + '      ⚠ 那是**常驻**菜单栏文字(不是 Windows 的悬停 tooltip),已下线。\n'
                + '        ⛔ 只改这里没用:真正的闸在 `traffic::set_enabled`(非 Windows 恒关),\n'
                + '          两处必须一起动,否则会出现「写得进去但永远是同一个数」。',
            );
        }
    }
    if (!/#\[cfg\(not\(windows\)\)\]\s*\n\s*let enabled = \{/.test(traffic)) {
        failures.push(
            '`traffic::set_enabled` 里的非 Windows 闸不见了。\n'
            + '      ⚠ 没有它,采集器仍会每秒轮询流量、算速率、再把结果丢掉(纯烧电),\n'
            + '        而且设置项若在别处已是 true,那串文字会变成**关不掉的**。',
        );
    }

    const call = tray.match(/format_tooltip\(([^;]*?)\)\)/);
    if (!call) {
        failures.push('`tray.rs` 里找不到 `format_tooltip(` 的调用 —— 消费端不见了。');
    } else if (/TOOLTIP_LABEL_(DOWN|UP)_DEFAULT/.test(call[1])) {
        failures.push(
            '`set_speed_text` 把**默认常量**直接传给了 `format_tooltip`。\n'
            + '      ⛔ 这是「接线齐全但永远英文」的形状:编译过、命令成功、判据 1/2/4 全绿,\n'
            + '        而中文界面下托盘一辈子显示 Download/Upload。默认值只该在\n'
            + '        `traffic_labels()` 取不到状态时兜底。',
        );
    }

    // ── 判据 4:前端真的发了 ───────────────────────────────────────
    for (const field of ['trafficDownText', 'trafficUpText']) {
        if (!new RegExp(`${field}\\s*:`).test(js)) {
            failures.push(
                `\`ui/tray.js\` 的 params 里没有 \`${field}\`。\n`
                + '      ⇒ Rust 侧这两个字段没有 serde default,漏传会让整条命令报错 ——\n'
                + '        但那是运行时才知道,所以在这里拦一道。',
            );
        }
    }

    // ── 判据 5:等宽前提 ───────────────────────────────────────────
    const valuesOf = (key) =>
        [...i18n.matchAll(new RegExp(`\\b${key}\\s*:\\s*"([^"]*)"`, 'g'))].map((m) => m[1]);
    const down = valuesOf(KEY_DOWN);
    const up = valuesOf(KEY_UP);
    if (down.length !== 2 || up.length !== 2) {
        failures.push(
            `i18n 键期望 en/zh 各一处共 2 个取值,实得 ${KEY_DOWN}=${down.length} / ${KEY_UP}=${up.length}。`,
        );
    } else {
        for (let side = 0; side < 2; side += 1) {
            const d = [...down[side]].length;
            const u = [...up[side]].length;
            if (d === u) continue;
            if (UNEQUAL_ALLOWED.has(side)) continue;
            failures.push(
                `${SIDE_NAME[side]} 侧两个标签字符数不等:"${down[side]}"(${d}) vs "${up[side]}"(${u})。\n`
                + '      ⛔ 托盘 tooltip 是比例字体,**只有等长标签才真对齐** ——\n'
                + '        补空格补不出来(U+2007 只有 6 px,而 Download/Upload 差 16 px)。\n'
                + '      ⇒ 要么改成等长,要么把这一侧加进 `UNEQUAL_ALLOWED` 并写明为什么。',
            );
        }
    }
    return failures;
}

/** 自检:缺陷喂进**同一个**函数必须变红。 @returns {string[]} */
function selfTest() {
    /** @type {string[]} */
    const bad = [];
    const okTray = [
        'pub struct TrayLabels {',
        '    pub traffic_down: String,',
        '    pub traffic_up: String,',
        '}',
        'pub struct TrayMenuParams {',
        '    pub traffic_down_text: String,',
        '    pub traffic_up_text: String,',
        '}',
        'let candidate = TrayLabels {',
        '    traffic_down: params.traffic_down_text,',
        '    traffic_up: params.traffic_up_text,',
        '};',
        // 非 Windows 分支不得再写托盘 title,夹具必须长成真文件的样子,
        // 否则「又把 set_title 加回去」这个变异在夹具上根本触发不到(判据的覆盖面 = 夹具的覆盖面)。
        'pub fn set_speed_text(app: &AppHandle, rate: TrafficRate) {',
        '    #[cfg(windows)]',
        '    {',
        '        let (down, up) = traffic_labels(app);',
        '        let text = tf::clamp_tooltip(&tf::format_tooltip(rate, &down, &up));',
        '    }',
        '    #[cfg(not(windows))]',
        '    {',
        '        let _ = (app, rate);',
        '    }',
        '}',
    ].join('\n');
    // ⚠ 夹具必须与真文件**同形**:两处速率调用,而不是一处。
    //   2026-08-18 首版夹具只写了一处 ⇒ 「只改回其中一处」这个变异在夹具上会变红、
    //   在真文件上却是绿的(另一处还留着 Full)。判据的覆盖面 = 夹具的覆盖面。
    //   ⚠ 后面还得有别的函数体,才能暴露「正则跑出函数体」那个假绿。
    const okTraffic = [
        'pub fn format_tooltip(rate: TrafficRate, down_label: &str, up_label: &str) -> String {',
        '    format!(',
        '        "{} {}/s",',
        '        format_rate_styled(rate.down, UnitStyle::Full),',
        '        format_rate_styled(rate.up, UnitStyle::Full)',
        '    )',
        '}',
        'pub fn set_enabled(app: &AppHandle, enabled: bool) {',
        '    #[cfg(not(windows))]',
        '    let enabled = {',
        '        let _ = enabled;',
        '        false',
        '    };',
        '}',
        'fn unrelated_tail() { let _ = format_rate(0); }',
    ].join('\n');
    const okJs = 'trafficDownText: t.trayTrafficDown || "Download",\ntrafficUpText: t.trayTrafficUp || "Upload",';
    const okI18n = [
        '        trayTrafficDown: "Download",',
        '        trayTrafficUp: "Upload",',
        '        trayTrafficDown: "下载",',
        '        trayTrafficUp: "上传",',
    ].join('\n');

    /**
     * @param {string} label @param {boolean} expectFail
     * @param {[string,string,string,string]} args
     */
    const probe = (label, expectFail, args) => {
        const red = auditTrayTrafficLabels(...args).length > 0;
        if (red !== expectFail) bad.push(`自检「${label}」期望${expectFail ? '红' : '绿'},实得相反`);
    };
    /** 变异必须真的改动文本 —— 否则「负向对照」其实是拿原文在跑。 */
    const mut = (src, from, to) => {
        const out = src.replace(from, to);
        if (out === src) bad.push(`自检变异是空操作:${String(from)}`);
        return out;
    };

    probe('干净的现状', false, [okTray, okTraffic, okJs, okI18n]);
    // ⭐ 判据迁移后的三条变异 —— 证明新判据真的会红。
    probe('⑧a 非 Windows 分支又把 set_title 加回去', true,
        [okTray.replace("        let _ = (app, rate);", "        tray.set_title(Some(text))"),
            okTraffic, okJs, okI18n]);
    probe('⑧b format_title 又回来了', true,
        [okTray, okTraffic + '\npub fn format_title(rate: TrafficRate) -> String { String::new() }',
            okJs, okI18n]);
    probe('⑧c traffic::set_enabled 的非 Windows 闸被撤掉', true,
        [okTray, okTraffic.replace('    #[cfg(not(windows))]\n    let enabled = {', '    let enabled = {'),
            okJs, okI18n]);
    probe('⭐ TrayLabels 少字段', true,
        [mut(okTray, '    pub traffic_up: String,\n', ''), okTraffic, okJs, okI18n]);
    probe('⭐ params 少字段', true,
        [mut(okTray, '    pub traffic_down_text: String,\n', ''), okTraffic, okJs, okI18n]);
    probe('⭐⭐ 字段都在但没赋值(算出来了没人用)', true,
        [mut(okTray, '    traffic_down: params.traffic_down_text,', '    traffic_down: String::new(),'),
            okTraffic, okJs, okI18n]);
    probe('⭐ format_tooltip 退回零标签', true,
        [okTray, okTraffic.replace(', down_label: &str, up_label: &str', ''), okJs, okI18n]);
    // ⭐⭐ 单位拼写回到缩写 —— 与控制台读法分叉,且没有任何东西会报错。
    probe('⭐⭐ tooltip 两处都退回缩写单位(同一个量两种读数)', true,
        [okTray, okTraffic.replaceAll('format_rate_styled(rate.down, UnitStyle::Full)', 'format_rate(rate.down)')
            .replaceAll('format_rate_styled(rate.up, UnitStyle::Full)', 'format_rate(rate.up)'), okJs, okI18n]);
    // ⭐⭐⭐ 真机负向对照抓到的那个假绿:**只改回其中一处**,另一处仍留着 Full。
    probe('⭐⭐⭐ tooltip 只改回一处(首版判据在此假绿)', true,
        [okTray, okTraffic.replace('format_rate_styled(rate.down, UnitStyle::Full)', 'format_rate(rate.down)'),
            okJs, okI18n]);
    // ⛔ 这里原本是「⭐⭐ mac/Linux title 被『顺手统一』成全称」——
    // 它变异的是 `format_title` 里的 `pad_left(&format_rate(..))`。后来把 mac/Linux
    // 的常驻读数整个下线后，那个锚点不存在了，变异会变成空操作 ⇒ 自检恒绿。
    // ⭐ 它守的东西（不要把 Windows 的长文案塞进常驻菜单栏）没消失，只是变成了更强的
    //   形式：**那两端根本不该再写任何速率文字**。⇒ 已迁移到 ⑧a / ⑧b / ⑧c，**不是删掉**。
    // ⭐⭐ 假阳性防线:函数体之后**别处**出现 `format_rate(` 不得把 tooltip 判红
    //    —— 首版正则正是跑出函数体去匹配了文件尾部的调用(双双假绿的根因)。
    probe('⭐⭐ 文件尾部的无关 format_rate( 不得误报', false,
        [okTray, `${okTraffic}\nfn another() { let _ = format_rate(1); }`, okJs, okI18n]);
    probe('⭐⭐⭐ 调用处直接传默认常量(接线齐全但永远英文)', true,
        [mut(okTray, 'format_tooltip(rate, &down, &up)',
            'format_tooltip(rate, tf::TOOLTIP_LABEL_DOWN_DEFAULT, tf::TOOLTIP_LABEL_UP_DEFAULT)'),
            okTraffic, okJs, okI18n]);
    probe('⭐ 前端漏发', true,
        [okTray, okTraffic, mut(okJs, 'trafficUpText: t.trayTrafficUp || "Upload",', ''), okI18n]);
    probe('⭐⭐⭐ zh 两个标签不等长(对齐静默失效)', true,
        [okTray, okTraffic, okJs, mut(okI18n, 'trayTrafficUp: "上传",', 'trayTrafficUp: "上行速率",')]);
    probe('⭐⭐ en 不等长是**允许**的(已知决定,不得误报)', false,
        [okTray, okTraffic, okJs, okI18n]);
    probe('⭐ i18n 键整个不见了', true,
        [okTray, okTraffic, okJs, mut(okI18n, 'trayTrafficDown: "下载",', '')]);
    // ⚠ 假阳性防线:注释里写着反例不得被判红。
    probe('⭐⭐ 注释里提到默认常量不得误报', false,
        [`${okTray}\n// 注意:这里不能传 TOOLTIP_LABEL_DOWN_DEFAULT`, okTraffic, okJs, okI18n]);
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
    for (const rel of [TRAY_RS, TRAFFIC_RS, TRAY_JS, I18N]) {
        if (!existsSync(resolve(ROOT, rel))) {
            console.error(`✗ 目标不存在,守卫钉错了位置:${rel}`);
            process.exitCode = 1;
            return;
        }
    }
    const failures = auditTrayTrafficLabels(
        readFileSync(resolve(ROOT, TRAY_RS), 'utf8'),
        readFileSync(resolve(ROOT, TRAFFIC_RS), 'utf8'),
        readFileSync(resolve(ROOT, TRAY_JS), 'utf8'),
        readFileSync(resolve(ROOT, I18N), 'utf8'),
    );

    console.log('========================================');
    console.log('  Tray Traffic Labels Guard (2026-08-18 真机 E-3)');
    console.log('  Self-test: PASS(14 条用例,已证明本守卫会变红)');
    console.log('  ⚠ 守的是「同字符数」,守不住「同像素」—— 加语言时请实测');
    console.log('========================================\n');

    if (failures.length > 0) {
        console.error('✗ 违规:\n');
        for (const f of failures) console.error(`  - ${f}\n`);
        process.exitCode = 1;
        return;
    }
    console.log('OK —— 标签接线完整(Rust 字段 / params 赋值 / 运行时消费 / 前端推送),zh 侧等长。\n');
}

main();
