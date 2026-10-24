import { describe, it, expect, beforeEach } from 'vitest';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import process from 'node:process'; // eslint 的 env 不给这个文件全局 process
import { beginSubscriptionAdd, endSubscriptionAdd } from './subscriptions.js';

/**
 * ⭐⭐ **新增订阅在界面上一声不吭,而且允许重复提交。**
 *
 * 下载订阅是三层阶梯(直连 → 代理 → Tier 3 切全局重试),服务模式下上限约 20s。
 * 而那条路径上唯一的「反馈」是 `showNotification`,安静 UI 重构之后它的实现是
 * `addAppMessage(...)` —— **只写进应用日志,界面上一个字都不显示**。
 * ⇒ 用户看到「点了没反应」,再点一次,于是并发下载同一条订阅。
 *
 * 本文件两段各管一半(**纯函数证明规则对,证明不了规则被接上了**):
 *   · 第一段驱动真正的产品原语,证明规则本身成立;
 *   · 第二段钉接线,证明点击处理器真的用了它。
 */

/** 把注释整段替换成等长空白,免得判据命中注释里的字样。
 *  ⚠ 转义处理(`\\`)是必须的:`'don\'t'` 这类字符串会让朴素扫描器把状态机带偏,
 *  记过一次「剥离器把 `&'a str` 的撇号当字符串开头」的全线假绿。 */
function blankComments(/** @type {string} */ src) {
    let out = '';
    let i = 0;
    /** @type {null|'line'|'block'|'"'|"'"|'`'} */
    let state = null;
    while (i < src.length) {
        const c = src[i];
        const n = src[i + 1];
        if (state === null) {
            if (c === '/' && n === '/') { state = 'line'; out += '  '; i += 2; continue; }
            if (c === '/' && n === '*') { state = 'block'; out += '  '; i += 2; continue; }
            if (c === '"' || c === "'" || c === '`') { state = /** @type {any} */ (c); out += c; i++; continue; }
            out += c; i++; continue;
        }
        if (state === 'line') {
            if (c === '\n') { state = null; out += c; i++; continue; }
            out += ' '; i++; continue;
        }
        if (state === 'block') {
            if (c === '*' && n === '/') { state = null; out += '  '; i += 2; continue; }
            out += c === '\n' ? c : ' '; i++; continue;
        }
        if (c === '\\') { out += src.slice(i, i + 2); i += 2; continue; }
        if (c === state) state = null;
        out += c; i++;
    }
    return out;
}

describe('新增订阅一次只准跑一个', () => {
    beforeEach(() => {
        // 模块级状态跨用例会互相污染 —— 每条用例自己开局。
        endSubscriptionAdd();
    });

    it('第二次认领必须被拒绝', () => {
        expect(beginSubscriptionAdd()).toBe(true);
        expect(beginSubscriptionAdd()).toBe(false);
        expect(beginSubscriptionAdd()).toBe(false);
    });

    it('释放之后可以再来一次 —— 闸不能是一次性的', () => {
        expect(beginSubscriptionAdd()).toBe(true);
        endSubscriptionAdd();
        expect(beginSubscriptionAdd()).toBe(true);
    });

    it('⭐ 释放是幂等的:重复释放不会让下一次认领失败', () => {
        beginSubscriptionAdd();
        endSubscriptionAdd();
        endSubscriptionAdd();
        expect(beginSubscriptionAdd()).toBe(true);
    });
});

describe('接线 —— 点击处理器真的用了那道闸', () => {
    const src = blankComments(
        readFileSync(join(process.cwd(), 'src/ui/settings/subscriptions.js'), 'utf8'),
    );

    it('守卫读的是它以为的那个文件', () => {
        // ⛔ 缺了这一条,路径写错会让下面几条**空转变绿**(两轮 7 条都栽在这里)。
        expect(src).toContain('subAddBtn.onclick');
    });

    it('点击处理器开头就认领,认领失败直接返回', () => {
        expect(src).toMatch(/subAddBtn\.onclick\s*=\s*async\s*\(\)\s*=>\s*\{\s*if\s*\(!beginSubscriptionAdd\(\)\)\s*return;/);
    });

    it('⭐ 释放必须在 `finally` 里 —— 漏一条 return 就把按钮永久锁死', () => {
        expect(src).toMatch(/\}\s*finally\s*\{\s*endSubscriptionAdd\(\);/);
    });

    it('⭐ 忙碌态要看得见:置灰 + 图标转圈', () => {
        // `aria-disabled` 是本仓既有的写法 —— `.proxy-tool-btn[aria-disabled="true"]`
        // 已经把透明度、hover、active 一起收掉了(styles.css:380)。
        expect(src).toContain("setAttribute('aria-disabled', 'true')");
        expect(src).toMatch(/querySelector\('svg'\)\?\.classList\.toggle\('animate-spin'/);
    });

    // ⭐ 证书错误的「忽略并重试」靠后端报错的固定开头识别 —— 两边对得上才有用。
    it('the certificate-error retry matches the prefix the backend actually writes', () => {
        const rust = readFileSync(join(process.cwd(), 'src-tauri/src/core/subscription.rs'), 'utf8');
        const marker = src.match(/String\(err\)\.includes\('([^']+)'\)/)?.[1];
        expect(marker).toBe('Certificate error');
        expect(rust).toContain(`format!("${marker}:`);
    });

    it('⚠ 转圈不得在模态框还开着时就起 —— 那时什么都没发生', () => {
        // 顺序判据:`setSpinning(true)` 必须排在「对话框返回、取消就早退」之后。
        // 输入框换成「添加订阅」专用对话框(自动识别 base64 / sub://),早退写成 `if (!picked) return;`。
        const dialogCall = src.indexOf('await openAddSubscriptionDialog(');
        const urlGate = src.indexOf('if (!picked) return;');
        const spin = src.indexOf('setSpinning(true)');
        expect(dialogCall).toBeGreaterThan(-1);
        expect(urlGate).toBeGreaterThan(dialogCall);
        expect(spin).toBeGreaterThan(urlGate);
    });
});
