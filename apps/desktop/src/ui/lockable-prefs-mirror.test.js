import { describe, it, expect } from 'vitest';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import process from 'node:process'; // eslint 的 env 不给这个文件全局 process

// ═══════════════════════════════════════════════════════════════════════════════
//  LOCKABLE_PREF_KEYS 的跨语言镜像守卫
//
//  「可锁定的偏好键」在两处各写了一份:
//
//    Rust   core_process.rs   pub const LOCKABLE_PREF_KEYS: [&str; 9]
//    JS     settings.js       const LOCKABLE_PREFS = [{ key: '…' }, …]
//
//  JS 那份的注释白纸黑字写着「MUST match `core_process::LOCKABLE_PREF_KEYS` exactly」,
//  但在本文件出现之前**没有任何东西检查它**。两侧分家的后果是静默的:后端按自己那份
//  重新压回被锁的键,前端按自己那份显示「哪些被锁了」—— 用户看到的和实际生效的不是一回事。
//
//  ⚠ 本会话刚被同一形状咬过一次:改了镜像文件 `_shared/index.js` 而非源文件
//  `packages/shared/src/index.js`,**是三条既有 IPC 契约守卫把它拦下的**。
//  有守卫的地方拦住了,没守卫的地方就没有第二次机会。
//
//  判定强度分两档:
//    · 集合一致 = 硬约束,不等即红;
//    · 顺序一致 = 软约束,只在两侧都把「UI 展示顺序」当契约时才有意义 → 仅 warn。
//
//  ⚠ 注意这是 **CI/测试守卫,不是编译期守卫** —— Rust 与 JS 之间没有共同的编译期,
//  这条约束只能在 `pnpm test` 里成立。
// ═══════════════════════════════════════════════════════════════════════════════

/**
 * 把注释整段涂成空格,**保持长度与换行**,好让后续的下标/正则仍对得上原文。
 *
 * 必须在同一趟里认字符串:两份源码里都有带 `//` 的内容(URL、路径),
 * 而 Rust 侧还有 `'` 生命周期标注 —— 朴素的引号扫描会在 `&'static str` 上失同步。
 * 这正是朴素扫描器的老毛病,已经在 Rust 侧栽过两次、JS 侧两次。
 *
 * @param {string} src
 * @param {{ rust?: boolean }} [opts] Rust 源码需要跳过 `'a` 生命周期,不能当字符串起始
 * @returns {string}
 */
function blankComments(src, opts = {}) {
    const out = Array.from(src);
    const rust = !!opts.rust;
    let i = 0;
    while (i < src.length) {
        const ch = src[i];

        // Rust 生命周期 `'static` / `'a`:单引号后跟标识符且不闭合 → 不是字符串。
        // 字符字面量 `'x'` 才是。判据:引号后第二个字符是不是闭合引号(含转义)。
        if (rust && ch === "'") {
            const isCharLiteral = src[i + 1] === '\\' ? src[i + 3] === "'" : src[i + 2] === "'";
            if (!isCharLiteral) { i++; continue; }
        }

        if (ch === '"' || ch === "'" || ch === '`') {
            const quote = ch;
            i++;
            while (i < src.length) {
                if (src[i] === '\\') { i += 2; continue; }
                if (src[i] === quote) { i++; break; }
                i++;
            }
            continue;
        }
        if (ch === '/' && src[i + 1] === '/') {
            while (i < src.length && src[i] !== '\n') { out[i] = ' '; i++; }
            continue;
        }
        if (ch === '/' && src[i + 1] === '*') {
            const close = src.indexOf('*/', i + 2);
            const end = close < 0 ? src.length : close + 2;
            for (; i < end; i++) if (src[i] !== '\n') out[i] = ' ';
            continue;
        }
        i++;
    }
    return out.join('');
}

/** @param {string} name @returns {string} */
const readSrc = (...name) => readFileSync(join(process.cwd(), ...name), 'utf8');

/**
 * Rust: `pub const LOCKABLE_PREF_KEYS: [&str; 9] = [ "mode", … ];`
 * @returns {string[]}
 */
function rustKeys() {
    const src = blankComments(readSrc('src-tauri', 'src', 'core', 'core_process.rs'), { rust: true });
    const start = src.indexOf('pub const LOCKABLE_PREF_KEYS');
    expect(start, 'Rust 侧 LOCKABLE_PREF_KEYS 必须存在').toBeGreaterThan(-1);
    const open = src.indexOf('[', src.indexOf('=', start));
    const close = src.indexOf('];', open);
    expect(close, 'Rust 侧数组必须闭合').toBeGreaterThan(open);
    return [...src.slice(open, close).matchAll(/"([^"]+)"/g)].map(m => m[1]);
}

/**
 * JS: `const LOCKABLE_PREFS = [ { key: 'mode', i18n: 'mode' }, … ];`
 * @returns {string[]}
 */
function jsKeys() {
    const src = blankComments(readSrc('src', 'ui', 'settings.js'));
    const start = src.indexOf('const LOCKABLE_PREFS');
    expect(start, 'JS 侧 LOCKABLE_PREFS 必须存在').toBeGreaterThan(-1);
    const open = src.indexOf('[', start);
    const close = src.indexOf('];', open);
    expect(close, 'JS 侧数组必须闭合').toBeGreaterThan(open);
    return [...src.slice(open, close).matchAll(/key:\s*'([^']+)'/g)].map(m => m[1]);
}

describe('blankComments 自检 —— 守卫的地基', () => {
    it('保持长度与换行', () => {
        const s = 'a\n// x\nb\n/* y\nz */\nc';
        const got = blankComments(s);
        expect(got.length).toBe(s.length);
        expect(got.split('\n').length).toBe(s.split('\n').length);
    });

    it('剥掉注释,留下代码', () => {
        const got = blankComments('let a = 1; // let b = 2;\nlet c = 3;');
        expect(got).toContain('let a = 1;');
        expect(got).toContain('let c = 3;');
        expect(got).not.toContain('let b = 2;');
    });

    it('不把字符串里的 // 当注释(URL 是常客)', () => {
        const got = blankComments('const u = "https://x.example/y"; const v = 1;');
        expect(got).toContain('https://x.example/y');
        expect(got).toContain('const v = 1;');
    });

    it('不被 Rust 生命周期标注带偏 —— &\'static str 后面的代码必须还在', () => {
        const src = "const A: [&'static str; 1] = [\"mode\"]; // gone\nconst B: u8 = 1;";
        const got = blankComments(src, { rust: true });
        expect(got).toContain('"mode"');
        expect(got).toContain('const B: u8 = 1;');
        expect(got).not.toContain('gone');
    });
});

describe('LOCKABLE_PREF_KEYS 跨语言镜像', () => {
    it('两侧都能被解析出来,且非空 —— 解析不到时守卫必须失败而不是静默通过', () => {
        expect(rustKeys().length).toBeGreaterThan(0);
        expect(jsKeys().length).toBeGreaterThan(0);
    });

    it('集合必须完全一致【硬约束】', () => {
        const rust = rustKeys();
        const js = jsKeys();
        const onlyRust = rust.filter(k => !js.includes(k));
        const onlyJs = js.filter(k => !rust.includes(k));
        expect(
            { onlyRust, onlyJs },
            'Rust 与 JS 的可锁定键分家了:后端按自己那份压回,前端按自己那份显示 —— ' +
            '用户看到的「哪些被锁」将与实际生效的不一致',
        ).toEqual({ onlyRust: [], onlyJs: [] });
    });

    it('Rust 侧声明的数组长度必须与实际条目数相符', () => {
        const src = blankComments(readSrc('src-tauri', 'src', 'core', 'core_process.rs'), { rust: true });
        const m = /pub const LOCKABLE_PREF_KEYS:\s*\[&str;\s*(\d+)\]/.exec(src);
        expect(m, '声明形状变了,解析器要跟着改').not.toBeNull();
        expect(Number(m[1])).toBe(rustKeys().length);
    });

    it('顺序一致【软约束 —— 只 warn,刻意不阻断】', () => {
        const rust = rustKeys();
        const js = jsKeys();
        const sameOrder = rust.join('|') === js.join('|');
        if (!sameOrder) {
            // 顺序只在「UI 展示顺序也是契约」时才有意义,而两侧目前都没有这样声明。
            // 所以这里只提示不判红 —— 集合一致性由上面那条硬约束负责。
            console.warn(`[LOCKABLE_PREFS] 顺序不一致(不阻断)\n  rust: ${rust.join(', ')}\n  js:   ${js.join(', ')}`);
        }
        // 断言的是「这条测试确实看过两边」,不是顺序本身 —— 否则软约束就名不副实了。
        expect(typeof sameOrder).toBe('boolean');
    });
});
