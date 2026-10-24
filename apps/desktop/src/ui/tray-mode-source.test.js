/**
 * 守卫 —— 托盘的模式来源必须是本地 store，不是 HTTP。
 *
 * 旧实现在 `updateTrayMenu()` 里 `await getConfig()`（HTTP `/configs`），而它挂在三条 store
 * 订阅上（`main.js:120-122`），启动窗口内就会触发 —— 那时 API secret 还没赋值（只在
 * `start_core` 返回后设一次），于是必然 401，`catch` 里把 `currentMode` 回落成 `'rule'`：
 * **用户实际是 global/direct 时，托盘把「规则」显示成选中**。之前花了一整轮把 `●/○`
 * 冒充勾选改成原生勾选就是为了勾选可信，这个回落把它还了回去。
 *
 * CVR 的做法是同一个：托盘模式来自本地 `Config::clash()`，真需要 API 的部分带 1s 超时 +
 * 失败降级为 `None`（`core/tray/mod.rs:214`、`:602-620`）。
 *
 * 这三条是**源码级**的，因为要守的是「数据从哪来」这件事本身 —— 改回去以后编译过、
 * 其它测试全绿，缺陷静默复活。
 */
import { describe, it, expect } from 'vitest';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const TRAY = path.join(HERE, 'tray.js');
const PROXIES = path.join(HERE, 'proxies.js');
const STATE = path.join(HERE, 'state.js');
const MAIN = path.join(HERE, '..', 'main.js');

/** 剥掉整行/块注释（行尾注释不剥 —— 见 latency-signal-discipline.test.js 里同一取舍的说明）。 */
function stripComments(src) {
    return src
        .replace(/\/\*[\s\S]*?\*\//g, (m) => m.replace(/[^\n]/g, ''))
        .split('\n')
        .filter((line) => !/^\s*(?:\/\/|\*)/.test(line))
        .join('\n');
}

/** @param {string} p */
function code(p) {
    const raw = fs.readFileSync(p, 'utf8');
    expect(raw.length).toBeGreaterThan(500); // 自检：路径错了要红，不能"恰好干净"
    return stripComments(raw);
}

describe('tray mode source', () => {
    it('托盘不得为了取模式而调用 getConfig() —— 那是启动窗口内的 401 来源', () => {
        const src = code(TRAY);
        expect(
            src.includes('getConfig('),
            '托盘又开始打 HTTP 取模式了；启动窗口内 secret 还没设，必然 401 并回落成可能错的模式',
        ).toBe(false);
        // 必须改读本地 store。
        expect(src).toMatch(/appStore\.get\('currentOutboundMode'\)/);
    });

    it('模式未知时必须传空串（Rust 侧三条 mode== 比较全不成立 → 三个都不勾）', () => {
        const src = code(TRAY);
        // 不得回落成任何一个具体模式名。
        expect(
            /currentOutboundMode'\)\s*\|\|\s*'(rule|global|direct)'/.test(src),
            "未知模式回落成了具体值 —— 宁可不勾，也不显示可能错的勾选",
        ).toBe(false);
        expect(src).toMatch(/currentOutboundMode'\)\s*\|\|\s*''/);
    });

    it('初始状态里 currentOutboundMode 必须是 null（= 还不知道），不能预设 rule', () => {
        expect(code(STATE)).toMatch(/currentOutboundMode:\s*null/);
    });

    it('syncCoreConfig 必须把学到的真实 mode 写进 store —— 它是唯一学习点', () => {
        expect(code(PROXIES)).toMatch(/appStore\.set\('currentOutboundMode',\s*syncedMode\)/);
    });

    it('启动顺序：syncCoreConfig 必须早于 updateTrayMenu（否则托盘先渲染未知态再重建）', () => {
        const src = code(MAIN);
        const sync = src.indexOf('await syncCoreConfig()');
        const tray = src.indexOf('updateTrayMenu()]');
        expect(sync).toBeGreaterThan(-1);
        expect(tray).toBeGreaterThan(-1);
        expect(sync).toBeLessThan(tray);
        // 且不得再把两者塞进同一个 Promise.all。
        expect(src).not.toMatch(/Promise\.all\(\[\s*syncCoreConfig\(\)/);
    });
});
