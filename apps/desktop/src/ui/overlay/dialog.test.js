// @ts-nocheck
/**
 * ⭐ 弹窗组件的关闭契约与普查判据。
 *
 * 1. `open` 不写 `showClose` ⇒ 有 ×;`confirm` / `prompt` ⇒ 没有 ×。
 * 2. 普查:`dialog.js` 以外的调用点一律不得写 `showClose: false`(内容 / 表单类都要有 ×)。
 * 3. 改动保护(`trackChanges`):改了之后点外面 / Esc ⇒ 不关、脉冲;没改 ⇒ 关;× ⇒ 关(= 取消);
 *    打开后先取数再填(用户还没操作)⇒ 不算改动,点外面能关。
 * 4. 有「保存」的表单都接了改动保护(按调用点名单核对)。
 * 5. 普通确认框:Esc ⇒ 关(返回「取消」);点外面 ⇒ 不关、脉冲。危险确认:两者都不关。
 * 7. 输入框:改了输入 ⇒ 点外面 / Esc 不关;没改 ⇒ 关。
 * ⛔ 回写对照:组件默认改回不显示 ×、确认框点外面改回可关、去掉任一表单的改动保护 ⇒ 对应用例变红。
 */
import { readFileSync, readdirSync, statSync } from 'node:fs';
import { dirname, join, relative } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import * as dialog from './dialog.js';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..', '..');
const frame = () => new Promise((r) => requestAnimationFrame(() => r()));

/** 打开后等一帧(焦点陷阱在下一帧才接上 Esc)。返回结果探针。 @param {Promise<any>} p */
async function track(p) {
    const s = { done: false, value: undefined };
    p.then((v) => { s.done = true; s.value = v; });
    await frame();
    await frame();
    return s;
}
const backdrop = () => document.querySelector('.dialog-backdrop');
const surface = () => document.querySelector('.dialog-surface');
function clickBackdrop() {
    backdrop().dispatchEvent(new Event('pointerdown', { bubbles: true }));
    backdrop().dispatchEvent(new MouseEvent('click', { bubbles: true }));
}
const pressEsc = () => document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
const settle = () => new Promise((r) => setTimeout(r, 260));

describe('弹窗组件', () => {
    beforeEach(() => { document.body.innerHTML = ''; });
    afterEach(async () => {
        // 收尾:关掉还开着的(× 或底部按钮)
        document.querySelector('.dialog-close')?.click();
        document.querySelector('.dialog-footer button')?.click();
        await settle();
    });

    it('⭐ 判据 1:open 默认有 ×;confirm / prompt 没有 ×', async () => {
        const s = await track(dialog.open({ title: 'X', body: 'b' }));
        expect(document.querySelector('.dialog-close')).not.toBeNull();
        expect(document.querySelector('.dialog-close').getAttribute('aria-label')).toBeTruthy();
        document.querySelector('.dialog-close').click();
        await settle();
        expect(s.done && s.value).toBe(null);

        void dialog.confirm({ title: 'C', message: 'm' });
        await frame();
        expect(document.querySelector('.dialog-close')).toBeNull();
        document.querySelector('.dialog-footer button').click();
        await settle();
        void dialog.prompt({ title: 'P' });
        await frame();
        expect(document.querySelector('.dialog-close')).toBeNull();
    });

    it('⭐ 判据 3:trackChanges —— 没操作 / 没改 ⇒ 点外面关;改了 ⇒ 点外面、Esc 都不关并脉冲;× ⇒ 关', async () => {
        const body = (b) => {
            b.innerHTML = '<input id="f" value="a"><select id="s"><option>1</option><option>2</option></select>';
            // 先取数再填:打开后、用户操作前改值,不算改动
            b.querySelector('#f').value = 'filled';
        };
        let s = await track(dialog.open({ title: 'F', trackChanges: true, body }));
        clickBackdrop();
        await settle();
        expect(s.done).toBe(true);

        s = await track(dialog.open({ title: 'F', trackChanges: true, body }));
        const input = document.querySelector('#f');
        input.dispatchEvent(new Event('pointerdown', { bubbles: true }));
        input.value = 'changed';
        clickBackdrop();
        await settle();
        expect(s.done).toBe(false);
        expect(surface().classList.contains('dialog-attention')).toBe(true);
        pressEsc();
        await settle();
        expect(s.done).toBe(false);
        // 改回原值 ⇒ 不算改动
        input.value = 'filled';
        pressEsc();
        await settle();
        expect(s.done).toBe(true);

        s = await track(dialog.open({ title: 'F', trackChanges: true, body }));
        const select = document.querySelector('#s');
        select.dispatchEvent(new Event('pointerdown', { bubbles: true }));
        select.value = '2';
        document.querySelector('.dialog-close').click();
        await settle();
        expect(s.done && s.value).toBe(null);
    });

    it('trackChanges:ctx.markClean() 重新记基准;带 data-dirty-ignore 的(搜索框)不算', async () => {
        let ctxRef;
        const s = await track(dialog.open({
            title: 'F', trackChanges: true,
            body: (b, ctx) => {
                ctxRef = ctx;
                b.innerHTML = '<input id="f" value="a"><input id="q" data-dirty-ignore value="">';
            },
        }));
        const f = document.querySelector('#f');
        f.dispatchEvent(new Event('pointerdown', { bubbles: true }));
        f.value = 'b';
        ctxRef.markClean();
        document.querySelector('#q').value = 'search';
        clickBackdrop();
        await settle();
        expect(s.done).toBe(true);
    });

    it('⭐ 判据 5:普通确认框 Esc ⇒ 关(false);点外面 ⇒ 不关、脉冲;危险确认两者都不关', async () => {
        let s = await track(dialog.confirm({ title: 'C', message: 'm' }));
        clickBackdrop();
        await settle();
        expect(s.done).toBe(false);
        expect(surface().classList.contains('dialog-attention')).toBe(true);
        pressEsc();
        await settle();
        expect(s.done).toBe(true);
        expect(s.value).toBe(false);

        s = await track(dialog.confirm({ title: 'D', message: 'm', danger: true }));
        pressEsc();
        clickBackdrop();
        await settle();
        expect(s.done).toBe(false);
        document.querySelector('.dialog-footer button').click();   // 取消
        await settle();
        expect(s.value).toBe(false);
    });

    it('⭐ 判据 8:打开后焦点落在指定的输入框上,之后几帧也不被 × 抢走', async () => {
        // happy-dom 不排版:offsetParent 恒为 null ⇒ 焦点陷阱把所有元素当成不可见、什么都不聚焦,
        // 真机上「陷阱下一帧把焦点改到第一个可聚焦元素(×)」在这里复现不出来。按「挂在文档里 = 可见」模拟。
        const desc = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'offsetParent');
        Object.defineProperty(HTMLElement.prototype, 'offsetParent', {
            configurable: true,
            get() { return this.isConnected ? document.body : null; },
        });
        try {
            void dialog.open({
                title: 'F',
                initialFocus: 'textarea.target',
                body: (b) => { b.innerHTML = '<input class="first"><textarea class="target"></textarea>'; },
                actions: [{ label: 'OK', value: 1 }],
            });
            for (let i = 0; i < 4; i += 1) await frame();
            expect(document.querySelector('.dialog-close')).not.toBeNull();
            expect(document.activeElement?.className).toBe('target');

            // 没指定 ⇒ 第一个输入框(不是标题栏的 ×)
            document.querySelector('.dialog-close').click();
            await settle();
            void dialog.open({
                title: 'G',
                body: (b) => { b.innerHTML = '<input class="first"><textarea class="target"></textarea>'; },
                actions: [{ label: 'OK', value: 1 }],
            });
            for (let i = 0; i < 4; i += 1) await frame();
            expect(document.activeElement?.className).toBe('first');
        } finally {
            if (desc) Object.defineProperty(HTMLElement.prototype, 'offsetParent', desc);
            else delete HTMLElement.prototype.offsetParent;
        }
    });

    it('⭐ 判据 7:输入框改了输入 ⇒ 点外面 / Esc 不关;没改 ⇒ 关', async () => {
        let s = await track(dialog.prompt({ title: 'P', defaultValue: 'x' }));
        document.querySelector('.input-modal').value = 'y';
        clickBackdrop();
        pressEsc();
        await settle();
        expect(s.done).toBe(false);
        document.querySelector('.input-modal').value = 'x';
        clickBackdrop();
        await settle();
        expect(s.done).toBe(true);
        expect(s.value).toBe(null);
    });
});

/** 全部前端源码(不含测试与组件自己)。 */
function sources() {
    const out = [];
    const walk = (dir) => {
        for (const name of readdirSync(dir)) {
            const p = join(dir, name);
            if (statSync(p).isDirectory()) {
                if (name !== '_shared' && name !== 'vendor') walk(p);
            } else if (name.endsWith('.js') && !name.endsWith('.test.js') && !p.endsWith(join('overlay', 'dialog.js'))) {
                out.push(p);
            }
        }
    };
    walk(SRC);
    return out;
}

/** 一个 `dialog.open({...})` 调用的参数文本(按括号配对截取)。 @param {string} text @param {number} at */
function callText(text, at) {
    let depth = 0;
    for (let i = text.indexOf('(', at); i < text.length; i += 1) {
        if (text[i] === '(') depth += 1;
        else if (text[i] === ')') {
            depth -= 1;
            if (depth === 0) return text.slice(at, i + 1);
        }
    }
    return text.slice(at);
}

describe('调用点普查', () => {
    it('⭐ 判据 2:dialog.js 以外的 dialog.open 一律不写 showClose: false(内容 / 表单类都要有 ×)', () => {
        const offenders = [];
        for (const file of sources()) {
            const text = readFileSync(file, 'utf8');
            for (const m of text.matchAll(/dialog\.open\(/g)) {
                if (/showClose:\s*false/.test(callText(text, m.index))) offenders.push(relative(SRC, file));
            }
        }
        expect(offenders).toEqual([]);
    });

    it('⭐ 判据 4:有「保存」的表单都接了改动保护(trackChanges 或 isDirty)', () => {
        /** [文件, 认这个调用的标题片段](复核后:当场生效的「完成」类弹窗不在内)。 */
        const FORMS = [
            ['ui/settings/subscriptions.js', 'editSubscription'],
            ['ui/add-subscription-dialog.js', 'addSubscription'],
            ['ui/dns-shared.js', 'dnsConfigTitle'],
            ['ui/settings.js', 'portConfigTitle'],
            ['ui/settings.js', 'lockedKeys'],
            ['ui/settings.js', 'customArgs'],
            ['ui/sysproxy.js', 'sysProxyBypassTitle'],
            ['ui/settings/tunnels.js', 'addPortForwarding'],
            ['ui/rules/group-rules-page.js', 'grAddServiceTitle'],
            ['ui/settings/combo-editor.js', 'comboEdit'],
            ['ui/settings/config-editor.js', 'editContent'],
            ['ui/settings/nodes.js', 'importNodesTitle'],
            // IP 优选设置
            ['ui/ip-optimize.js', 'ipoptSettings'],
        ];
        const missing = [];
        for (const [rel, marker] of FORMS) {
            const text = readFileSync(join(SRC, rel), 'utf8');
            const calls = [...text.matchAll(/dialog\.open\(/g)].map((m) => callText(text, m.index));
            const call = calls.find((c) => c.slice(0, 400).includes(marker));
            if (!call) {
                missing.push(`${rel} ${marker}:找不到调用`);
                continue;
            }
            // ⚠ 别写成 `=>\s*(?!false)`:`\s*` 可以回溯成零个空格,前瞻落在空格上,`() => false` 也会被放过
            const dirtyFn = call.match(/isDirty:\s*\(\)\s*=>\s*([^,\n]+)/);
            const guarded = /trackChanges:\s*true/.test(call) || (!!dirtyFn && !/^false\b/.test(dirtyFn[1].trim()));
            if (!guarded) missing.push(`${rel} ${marker}`);
        }
        expect(missing).toEqual([]);
    });
});
