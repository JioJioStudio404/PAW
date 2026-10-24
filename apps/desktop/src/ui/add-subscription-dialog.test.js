// @ts-check
// ⭐ 「添加订阅」自动识别:普通链接 / base64 编码的地址 / sub:// / clash:// 导入链接。
import { afterEach, describe, expect, it, vi } from 'vitest';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

vi.mock('../api.js', () => ({ invoke: vi.fn() }));

import { COMMANDS } from '@jiojiopaw/shared';
import { invoke } from '../api.js';
import { translations } from '../i18n.js';
import { MAX_ROWS, fitHeight, openAddSubscriptionDialog } from './add-subscription-dialog.js';

const zh = /** @type {any} */ (translations).zh;
const here = dirname(fileURLToPath(import.meta.url));
const URL = 'https://sub.example.com/api/v1/client/subscribe?token=secret123';
const B64 = 'aHR0cHM6Ly9zdWIuZXhhbXBsZS5jb20vYXBpL3YxL2NsaWVudC9zdWJzY3JpYmU/dG9rZW49c2VjcmV0MTIz';

/** 后端识别的替身:与 Rust `preview_subscription_input` 同形。 @param {string} text */
function fakePreview(text) {
    const t = text.trim();
    if (t === URL) return { url: URL, display: 'https://sub.example.com/***', kind: 'plain', name: null };
    if (t === B64) return { url: URL, display: 'https://sub.example.com/***', kind: 'base64', name: null };
    if (t.startsWith('sub://')) return { url: URL, display: 'https://sub.example.com/***', kind: 'shadowrocket', name: 'Air' };
    return null;
}

const field = () => /** @type {HTMLTextAreaElement} */ (document.querySelector('textarea.sub-input'));
const hint = () => /** @type {HTMLElement} */ (document.querySelector('.sub-input-hint'));
/** 「已识别:base64 编码的订阅地址」整句 —— 只比关键词不够:「认不出」的说明里也列着这几个字。 */
const recognisedBase64 = () => zh.subInputRecognized.replace('{kind}', zh.subInputKindBase64);
/** 提示行现在显示的是「已识别」(不是「认不出」)且是 base64。 */
const showsBase64 = () => hint().textContent?.includes(recognisedBase64()) && !hint().classList.contains('sub-input-hint-miss');
const okButton = () => /** @type {HTMLButtonElement} */ ([...document.querySelectorAll('.dialog-backdrop button')].find((b) => b.textContent === zh.confirm));
/** @param {string} value */
function type(value) {
    const el = field();
    el.value = value;
    el.dispatchEvent(new Event('input'));
}

afterEach(async () => {
    /** @type {HTMLButtonElement|undefined} */ ([...document.querySelectorAll('.dialog-backdrop button')].find((b) => b.textContent === zh.cancel))?.click();
    await vi.waitFor(() => expect(document.querySelector('.dialog-backdrop')).toBeNull());
    vi.clearAllMocks();
});

describe('add subscription dialog', () => {
    it('a base64-encoded address is recognised, shown masked, and the decoded URL comes back', async () => {
        vi.mocked(invoke).mockImplementation(async (cmd, args) => (cmd === COMMANDS.SUBSCRIPTION_INPUT_PREVIEW ? fakePreview(/** @type {any} */ (args).text) : null));
        const result = openAddSubscriptionDialog({ t: zh });
        await vi.waitFor(() => expect(field()).not.toBeNull());
        type(B64);
        await vi.waitFor(() => expect(showsBase64()).toBe(true));
        expect(hint().textContent).toContain('https://sub.example.com/***');
        expect(hint().textContent).not.toContain('secret123'); // token 不显示
        okButton().click();
        expect(await result).toEqual({ url: URL, name: null });
    });

    it('Shadowrocket sub:// brings its own name; Enter submits', async () => {
        vi.mocked(invoke).mockImplementation(async (cmd, args) => (cmd === COMMANDS.SUBSCRIPTION_INPUT_PREVIEW ? fakePreview(/** @type {any} */ (args).text) : null));
        const result = openAddSubscriptionDialog({ t: zh, prefill: `sub://${B64}#Air` });
        await vi.waitFor(() => expect(hint().hidden).toBe(false));
        expect(hint().textContent).toContain(zh.subInputName.replace('{name}', 'Air'));
        field().dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
        expect(await result).toEqual({ url: URL, name: 'Air' });
    });

    it('a plain link shows no extra line, as before', async () => {
        vi.mocked(invoke).mockImplementation(async (cmd, args) => (cmd === COMMANDS.SUBSCRIPTION_INPUT_PREVIEW ? fakePreview(/** @type {any} */ (args).text) : null));
        const result = openAddSubscriptionDialog({ t: zh });
        await vi.waitFor(() => expect(field()).not.toBeNull());
        type(URL);
        await new Promise((r) => setTimeout(r, 250));
        expect(hint().hidden).toBe(true);
        okButton().click();
        expect(await result).toEqual({ url: URL, name: null });
    });

    it('something that is not a subscription address is not downloaded: the dialog stays and says why — once', async () => {
        vi.mocked(invoke).mockImplementation(async (cmd, args) => (cmd === COMMANDS.SUBSCRIPTION_INPUT_PREVIEW ? fakePreview(/** @type {any} */ (args).text) : null));
        void openAddSubscriptionDialog({ t: zh });
        await vi.waitFor(() => expect(field()).not.toBeNull());
        type('hello world');
        await vi.waitFor(() => expect(hint().textContent).toBe(zh.subInputUnrecognized));
        okButton().click();
        await vi.waitFor(() => expect(document.querySelector('.dialog-field-error')?.textContent).toBe(zh.subInputUnrecognized));
        // 以前提示行与错误行同一句话并排两遍
        expect(hint().hidden).toBe(true);
        expect(document.querySelector('.dialog-backdrop')).not.toBeNull();
    });

    it('subscription content (node links, e.g. a base64 node list) is still refused, but the dialog says what it is and where to go', async () => {
        vi.mocked(invoke).mockImplementation(async (cmd, args) => {
            if (cmd === COMMANDS.SUBSCRIPTION_INPUT_PREVIEW) return fakePreview(/** @type {any} */ (args).text);
            if (cmd === COMMANDS.SUBSCRIPTION_INPUT_CONTENT_KIND) return 'links';
            return null;
        });
        const result = openAddSubscriptionDialog({ t: zh });
        await vi.waitFor(() => expect(field()).not.toBeNull());
        type('dmxlc3M6Ly9leGFtcGxl'); // 形状像整段 base64 的订阅内容;分类由后端替身给出
        await vi.waitFor(() => expect(hint().textContent).toBe(zh.subInputIsContent));
        expect(hint().textContent).toContain('节点组合');   // 页名
        expect(hint().textContent).not.toBe(zh.subInputUnrecognized);
        okButton().click();
        await vi.waitFor(() => expect(document.querySelector('.dialog-field-error')?.textContent).toBe(zh.subInputIsContent));
        expect(hint().hidden).toBe(true);
        // 不收:对话框还在,没有返回地址
        expect(document.querySelector('.dialog-backdrop')).not.toBeNull();
        let settled = false;
        void result.then(() => { settled = true; });
        await new Promise((r) => setTimeout(r, 20));
        expect(settled).toBe(false);
    });

    it('a slow answer for old text never replaces the answer for what is in the box now', async () => {
        /** @type {(v: any) => void} */
        let releaseOld = () => {};
        vi.mocked(invoke).mockImplementation(async (cmd, args) => {
            const text = /** @type {any} */ (args).text;
            if (text === 'hello world') return new Promise((r) => { releaseOld = r; });
            return fakePreview(text);
        });
        void openAddSubscriptionDialog({ t: zh });
        await vi.waitFor(() => expect(field()).not.toBeNull());
        type('hello world');
        await vi.waitFor(() => expect(invoke).toHaveBeenCalledWith(COMMANDS.SUBSCRIPTION_INPUT_PREVIEW, { text: 'hello world' }));
        type(B64);
        await vi.waitFor(() => expect(showsBase64()).toBe(true));
        releaseOld(null); // 旧的「认不出」这时才回来
        await new Promise((r) => setTimeout(r, 20));
        expect(showsBase64()).toBe(true);
    });
});

describe('the box grows with its content, smoothly', () => {
    it('caps at MAX_ROWS lines, then scrolls; keeps the CSS transition', () => {
        const el = document.createElement('textarea');
        document.body.appendChild(el);
        let content = 40;
        Object.defineProperty(el, 'scrollHeight', { get: () => content });
        fitHeight(el);
        expect(el.style.height).toBe('40px');
        expect(el.style.overflowY).toBe('hidden');
        expect(el.style.transition).toBe(''); // 过渡交还给样式表
        content = 5000;
        fitHeight(el);
        const cap = Number.parseFloat(el.style.height);
        expect(cap).toBeLessThan(5000);
        expect(cap).toBeGreaterThanOrEqual(MAX_ROWS * 10);
        expect(el.style.overflowY).toBe('auto');
        el.remove();
    });

    it('the stylesheet animates the height (and base64 can wrap anywhere)', () => {
        const css = readFileSync(join(here, '../styles.css'), 'utf8');
        const rule = css.split('.input-modal.sub-input {')[1]?.split('}')[0] ?? '';
        expect(rule).toMatch(/transition-property:[^;]*\bheight\b/);
        expect(rule).toMatch(/transition-duration:\s*[1-9]\d*ms/);
        expect(rule).toMatch(/word-break:\s*break-all/);
    });
});

describe('wiring', () => {
    it('the subscriptions page adds through this dialog, and its QR scan accepts the same forms', () => {
        const src = readFileSync(join(here, 'settings/subscriptions.js'), 'utf8');
        const add = src.split('async function runSubscriptionAdd(')[1]?.split('\n    }\n')[0] ?? '';
        expect(add).toContain('openAddSubscriptionDialog({ t, prefill: prefillUrl })');
        expect(add).not.toContain('showModal(');
        expect(add).toContain('picked.name || extractNameFromUrl(url)');
        expect(src).toMatch(/found\.kind !== 'url' && await previewSubscriptionInput\(found\.text\)/);
    });
});
