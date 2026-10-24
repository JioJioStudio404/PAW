#!/usr/bin/env node
// @ts-check
/**
 * PAW · **平台判定单一真相守卫**
 *
 * ## 它为什么存在
 *
 * 2026-08-18 收口前,「当前是哪个平台」在前端有 **6 个文件 8 处 4 套写法**,其中
 * `ui/tun.js` 那处是**反推**:`const isWindows = !isMac && !isLinux;`
 *
 * ⛔ 这是 macOS 上最危险的形状:只要 `navigator.platform`(**已废弃 API**)有一次没说出
 * "mac",一台 Mac 就会被判成 **Windows**,于是 `tun.js` 去 `invoke(SERVICE.STATUS)` 探一个
 * 不存在的 Windows 服务、走管理员预检,失败后弹一句「需要管理员权限,或安装服务模式」——
 * 在 Mac 上完全是误导。
 *
 * ⭐⭐ 而且这个形状**在增殖**:2026-08-11 记的是 **4 处**,一周后实测 **8 处**
 * (`settings.js` 从 2 处长到 3 处,另有 `tray.js` / `subscriptions.js` 是两份文档都没记到的)。
 * ⇒ **没有单一真相的地方会自己长出新的副本。** 一次性收口不是修法,让它「长回去就变红」才是。
 *
 * ## 三条判据
 *
 *  1. **前端不得再自己读 `navigator.platform` / `navigator.userAgent` 做平台判定** ——
 *     唯一豁免是 `ui/platform.js` 自己(它持有 UA 回退路径)。
 *  2. **不得再出现反推** —— `isWindows = !isMac ...` 这类由「不是别的」推出的写法。
 *  3. **真相的来源必须还在** —— Rust 侧 `platform_bridge()` 注入 `window.__JJP_OS__`,
 *     且 `ui/platform.js` 确实在读它。
 *
 * ## ⚠ 豁免为什么只有一个,而且是**文件级**
 *
 * `ui/platform.js` 需要 UA 回退(vitest / 裸浏览器里没有注入值)。豁免它一个文件,
 * 等于把「允许读 navigator」这件事收进一个可审的地方 —— 而不是靠判据写得宽松。
 * ⛔ 再加第二个豁免,就等于承认又有了第二份真相;那时该改的是代码,不是这份名单。
 *
 * ## ⚠ vendor 不算
 *
 * `src/vendor/` 是第三方打包产物(codemirror / sortable),我们不改也不该改。
 *
 * Exit 0 = 三条都成立。Exit 1 = 有违规,或来源不见了。
 */

import { readFileSync, existsSync, readdirSync, statSync } from 'node:fs';
import { resolve, dirname, join, relative, sep } from 'node:path';
import { fileURLToPath } from 'node:url';

import { stripJsComments } from './js-source.js';
import { stripComments as stripRustComments, stripTestItems } from './rust-source.js';
import { stripHtmlComments } from './text-source.js';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '../..');
const UI_ROOT = 'apps/desktop/src';
const OWNER = 'apps/desktop/src/ui/platform.js';
const RUST = 'apps/desktop/src-tauri/src/lib.rs';

/** 唯一豁免:平台模块自己持有 UA 回退。 */
const EXEMPT = new Set([OWNER]);

/** 第三方打包产物,不在治理范围。 */
const SKIP_DIRS = new Set(['vendor', '_shared', 'node_modules']);

/** 平台判定的两种读法。 */
const DETECT_RE = /navigator\s*\.\s*(?:platform|userAgent)/g;
/** ⭐ 反推:由「不是别的」推出某个平台。 */
const INVERSE_RE = /\bis(?:Windows|Mac|Linux)\s*=\s*!/g;

/**
 * 剥掉注释,只留生产代码。
 *
 * ⛔ **不剥注释的判据会被自己的说明文字判红。** 2026-08-18 首次跑本守卫时,
 * `ui/tun.js` 报了两条违规,而那两处命中的正是我为这次收口写的注释 ——
 * 里面引述了旧写法 `isWindows = !isMac && !isLinux` 与 `navigator.platform`。
 *
 * ⭐ 同一天在 CircleCI 配置的结构断言上踩过一模一样的坑:**一条解释「不许这样写」的
 * 注释,本身就长得像那样写。** 判据必须只看生产代码。
 *
 * ⚠ 保留换行以免相邻行被粘成一行,产生跨行的假匹配。
 *
 * @param {string} rel
 * @param {string} text
 * @returns {string}
 */
function productionText(rel, text) {
    // 走共享实现(JS 词法器认字符串、模板串、正则;HTML 认 `<!-- -->`),不再私写正则。
    return rel.endsWith('.html') ? stripHtmlComments(text) : stripJsComments(text);
}

/**
 * 审计。**纯函数** —— 自检喂给同一段代码。
 *
 * @param {{rel:string, text:string}[]} files 前端源文件
 * @param {string} ownerText `ui/platform.js` 正文
 * @param {string} rustText `lib.rs` 正文
 * @returns {string[]}
 */
export function auditPlatformSource(files, ownerText, rustText) {
    /** @type {string[]} */
    const failures = [];
    // ⛔ 以前 `lib.rs` 与 `platform.js` 是**原文**直接交给判据的。负向对照实测:
    //   删掉真正的注入、把 `.plugin(platform_bridge())` 注释掉 ⇒ 仍然全绿 —— doc 注释里
    //   恰好写着 `__JJP_OS__` 与 `std::env::consts::OS`,注释掉的那一行也仍然「注册着」。
    //   判据只看生产代码:Rust 走共享底座(剥注释 + 剥测试项),JS 剥注释。
    const rust = stripTestItems(stripRustComments(rustText));
    const owner = stripJsComments(ownerText);

    for (const { rel, text: raw } of files) {
        if (EXEMPT.has(rel)) continue;
        const text = productionText(rel, raw);
        const detects = [...text.matchAll(DETECT_RE)];
        if (detects.length) {
            failures.push(
                `${rel} 自己读了 navigator 做平台判定(${detects.length} 处)。\n`
                + '      ⇒ 平台只有一个真相:`ui/platform.js` 的 isWindows() / isMac() / isLinux()。\n'
                + '        每多一份副本,就多一处会与其余各处答案不同的地方。',
            );
        }
        const inverse = [...text.matchAll(INVERSE_RE)];
        if (inverse.length) {
            failures.push(
                `${rel} 出现**反推**:\`${inverse[0][0]}…\`\n`
                + '      ⇒ 平台必须**正判**。反推的失败方向是错的:判不出 mac 就变成 Windows,\n'
                + '        于是 Mac 上会去探不存在的 Windows 服务并走管理员预检。',
            );
        }
    }

    // ── 判据 3:真相的来源 ────────────────────────────────────────────
    //
    // ⛔⛔ 两条都要,而且都踩过坑:
    //  · 定义存在 —— 首版写 `/fn platform_bridge/`,**前缀就能满足**:改名成
    //    `platform_bridge_disabled` 判据照样绿。与同日 `check:mac-tun-port` 被
    //    `_config_port` 满足是同一类(「守卫失效三外衣」之抽错函数)。⇒ 加 `\b`。
    //  · ⭐ **被注册** —— 首版只查定义存不存在。有人删掉 `.plugin(platform_bridge())`,
    //    函数还在、判据还绿,而注入**再也不会发生**。
    //    ⇒ 这正是招牌形状:**「写对了,但没接到生产路径上」**。
    //    一个只验证「代码存在」的守卫,守不住「代码被调用」。
    if (!/\bfn platform_bridge\b/.test(rust)) {
        failures.push(
            '`lib.rs` 里找不到 `fn platform_bridge`(注意:改名也算找不到)。\n'
            + '      ⇒ 前端所有平台分支的真相来源没了,`ui/platform.js` 会全线退到 UA 回退。',
        );
    }
    if (!/\.plugin\(\s*platform_bridge\(\s*\)\s*\)/.test(rust)) {
        failures.push(
            '`platform_bridge()` **没有被注册进 builder**(找不到 `.plugin(platform_bridge())`)。\n'
            + '      ⇒ 函数写得再对,不接到生产路径上就等于不存在 —— 注入永远不会发生,\n'
            + '        而前端不会报错,只会静默退到已废弃的 UA 判定。',
        );
    }
    if (!/__JJP_OS__/.test(rust)) {
        failures.push(
            '`lib.rs` 里不再注入 `__JJP_OS__`。\n'
            + '      ⇒ 同上:前端全线退到 UA 回退。',
        );
    }
    if (!/std::env::consts::OS/.test(rust)) {
        failures.push(
            '注入的值不再来自 `std::env::consts::OS`。\n'
            + '      ⇒ 它是**编译期常量**,是能拿到的最权威的平台判定;换成运行时猜测就退化了。',
        );
    }
    if (!/__JJP_OS__/.test(owner)) {
        failures.push(
            `\`${OWNER}\` 不再读 \`window.__JJP_OS__\`。\n`
            + '      ⇒ 那它就只剩 UA 回退 —— 等于把已废弃 API 重新变成唯一依据。',
        );
    }
    return failures;
}

/**
 * 自检:缺陷喂进**同一个**函数必须变红。突变必须真的改到东西(空操作的对照不作数)。
 * @returns {string[]}
 */
function selfTest() {
    /** @type {string[]} */
    const bad = [];
    const okFiles = [
        { rel: 'apps/desktop/src/ui/tun.js', text: "const isWindows = isWindowsPlatform();" },
        { rel: OWNER, text: "const ua = navigator.userAgent; window.__JJP_OS__" },
    ];
    const okOwner = "const injected = window.__JJP_OS__; navigator.userAgent";
    // ⚠ 夹具必须**同时含定义与注册点** —— 真实文件就是这个形状,而首版夹具只有定义,
    //   于是照不出「函数在、但没被 .plugin() 注册」这个缺陷。⭐ 判据覆盖面 = 夹具覆盖面。
    const okRust = 'fn platform_bridge<R>() { format!("window.__JJP_OS__ = {:?};", std::env::consts::OS) }\n'
        + 'builder = builder.plugin(platform_bridge()).plugin(other::init());';

    /**
     * @param {string} label
     * @param {{rel:string,text:string}[]} files
     * @param {string} owner
     * @param {string} rust
     * @param {boolean} expectFail
     */
    const probe = (label, files, owner, rust, expectFail) => {
        const red = auditPlatformSource(files, owner, rust).length > 0;
        if (red !== expectFail) bad.push(`自检「${label}」期望${expectFail ? '红' : '绿'},实得相反`);
    };

    probe('干净的现状', okFiles, okOwner, okRust, false);
    probe('⭐ 某个模块自己读 navigator.platform',
        [...okFiles, { rel: 'apps/desktop/src/ui/x.js', text: 'navigator.platform' }], okOwner, okRust, true);
    probe('⭐ 某个模块自己读 navigator.userAgent',
        [...okFiles, { rel: 'apps/desktop/src/ui/y.js', text: "navigator.userAgent.includes('Windows')" }], okOwner, okRust, true);
    probe('⭐⭐ 反推复活(isWindows = !isMac …)',
        [...okFiles, { rel: 'apps/desktop/src/ui/z.js', text: 'const isWindows = !isMac && !isLinux;' }], okOwner, okRust, true);
    probe('⭐ Rust 侧注入被删',
        okFiles, okOwner, 'fn other() {}', true);
    probe('⭐ 注入值不再来自编译期常量',
        okFiles, okOwner, okRust.replace('std::env::consts::OS', 'guess_os()'), true);
    // ⭐⭐ 首版判据在这两条上都是**绿的** —— 对真实文件做负向对照才照出来。
    probe('⭐⭐ 函数被改名(前缀不得满足判据)',
        okFiles, okOwner, okRust.split('platform_bridge').join('platform_bridge_disabled'), true);
    probe('⭐⭐ 函数还在但没被 .plugin() 注册(写对了没接线)',
        okFiles, okOwner, okRust.replace('builder = builder.plugin(platform_bridge())', 'builder = builder'), true);
    probe('⭐ 平台模块不再读注入值',
        okFiles, 'const ua = navigator.userAgent;', okRust, true);
    probe('豁免文件自己读 navigator 不算违规', [okFiles[1]], okOwner, okRust, false);
    // ⭐⭐ 假阳性防线:**解释「不许这样写」的注释,本身就长得像那样写**。
    //    首次跑本守卫时正是被这类注释判红的(见 stripComments 的说明)。
    probe('⭐⭐ 注释里引述旧写法不得误报',
        [...okFiles, {
            rel: 'apps/desktop/src/ui/w.js',
            text: '// 旧写法 isWindows = !isMac && !isLinux 是反推;navigator.platform 已废弃\n'
                + '/** 见 navigator.userAgent 的历史 */\n'
                + 'const isWindows = isWindowsPlatform();',
        }], okOwner, okRust, false);
    // 但**同一个文件**里注释之外仍有真违规时,必须照样红 —— 剥注释不能变成整体放行。
    probe('⭐ 注释之外仍有真违规时照样红',
        [...okFiles, {
            rel: 'apps/desktop/src/ui/v.js',
            text: '// 说明:navigator.platform 已废弃\nconst p = navigator.platform;',
        }], okOwner, okRust, true);
    // ── 注释与测试代码不得满足「注入还在」 ──
    probe('⭐⭐ 注入只剩 doc 注释里的描述(真注入已删)',
        okFiles, okOwner,
        '/// 注入 `window.__JJP_OS__`,取值来自 `std::env::consts::OS`\n'
        + 'fn platform_bridge<R>() { String::new() }\n'
        + 'builder = builder.plugin(platform_bridge());', true);
    probe('⭐⭐ `.plugin(platform_bridge())` 被注释掉',
        okFiles, okOwner, okRust.replace('builder = builder.plugin(platform_bridge())', 'builder = builder // .plugin(platform_bridge())'), true);
    probe('⭐ 注册点只在测试模块里',
        okFiles, okOwner,
        'fn platform_bridge<R>() { format!("window.__JJP_OS__ = {:?};", std::env::consts::OS) }\n'
        + '#[cfg(test)]\nmod t { fn f() { builder.plugin(platform_bridge()); } }', true);
    probe('⭐ 平台模块只在注释里读注入值', okFiles, '// window.__JJP_OS__\nconst ua = navigator.userAgent;', okRust, true);
    return bad;
}

/** @param {string} dir @param {string[]} out */
function walk(dir, out) {
    for (const name of readdirSync(dir)) {
        const full = join(dir, name);
        if (statSync(full).isDirectory()) {
            if (SKIP_DIRS.has(name)) continue;
            walk(full, out);
        } else if (/\.(js|html)$/.test(name) && !/\.test\.js$/.test(name)) {
            out.push(full);
        }
    }
}

function main() {
    const selfFailures = selfTest();
    if (selfFailures.length > 0) {
        console.error('SELF-TEST FAILED —— 守卫自己坏了,它的结论不可信:\n');
        for (const f of selfFailures) console.error(`  - ${f}`);
        process.exitCode = 1;
        return;
    }

    // ⚠ 正向腿:三个目标都是被跟踪的源文件,缺了就是路径写错(见 check-mac-tun-port 的同款说明)。
    for (const rel of [OWNER, RUST, UI_ROOT]) {
        if (!existsSync(resolve(ROOT, rel))) {
            console.error(`✗ 目标不存在,守卫钉错了位置:${rel}`);
            process.exitCode = 1;
            return;
        }
    }

    /** @type {string[]} */
    const abs = [];
    walk(resolve(ROOT, UI_ROOT), abs);
    const files = abs.map((a) => ({
        rel: relative(ROOT, a).split(sep).join('/'),
        text: readFileSync(a, 'utf8'),
    }));
    if (files.length === 0) {
        console.error('✗ 扫到 0 个前端文件 —— 扫不到东西的扫描器永远全绿');
        process.exitCode = 1;
        return;
    }

    const failures = auditPlatformSource(
        files,
        readFileSync(resolve(ROOT, OWNER), 'utf8'),
        readFileSync(resolve(ROOT, RUST), 'utf8'),
    );

    console.log('========================================');
    console.log('  Platform Single-Source Guard');
    console.log('  Self-test: PASS(16 条用例,已证明本守卫会变红)');
    console.log(`  扫描前端文件: ${files.length}  ·  豁免: ${EXEMPT.size}(ui/platform.js)`);
    console.log('========================================\n');

    if (failures.length > 0) {
        console.error('✗ 违规:\n');
        for (const f of failures) console.error(`  - ${f}\n`);
        process.exitCode = 1;
        return;
    }
    console.log('OK —— 平台判定只有一处,且为正判;Rust 侧注入仍在。\n');
}

main();

