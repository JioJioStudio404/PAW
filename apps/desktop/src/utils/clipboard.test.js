import { afterEach, describe, expect, it, vi } from 'vitest';

import { copyToClipboard } from './clipboard.js';

// 回退路径写失败时,旧实现照样 resolve —— 每个调用方都显示「已复制」。
describe('copyToClipboard 的回退路径', () => {
    const realClipboard = Object.getOwnPropertyDescriptor(navigator, 'clipboard');

    afterEach(() => {
        if (realClipboard) Object.defineProperty(navigator, 'clipboard', realClipboard);
        else delete (/** @type {any} */ (navigator)).clipboard;
        vi.restoreAllMocks();
    });

    /** 没有异步剪贴板 API(非安全上下文)⇒ 走 execCommand 回退。 */
    function withoutAsyncClipboard() {
        Object.defineProperty(navigator, 'clipboard', { value: undefined, configurable: true });
    }

    it('execCommand 写失败 ⇒ reject,不能再假装成功', async () => {
        withoutAsyncClipboard();
        document.execCommand = vi.fn(() => false);
        await expect(copyToClipboard('x')).rejects.toThrow();
        // 临时 textarea 不留在页面上
        expect(document.querySelector('textarea')).toBeNull();
    });

    it('execCommand 写成功 ⇒ resolve', async () => {
        withoutAsyncClipboard();
        document.execCommand = vi.fn(() => true);
        await expect(copyToClipboard('x')).resolves.toBeUndefined();
        expect(document.querySelector('textarea')).toBeNull();
    });
});
