// @ts-nocheck
/**
 * ⭐ 二维码左键点击复制;结果只用外框颜色表示(成功绿 /
 * 失败红,1 秒后复原);不再冒出一行「已复制」把弹窗撑高 —— 复制前后弹窗里的元素一个不多。
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const showNotification = vi.fn();
let body;
vi.mock('./overlay/dialog.js', () => ({
    open: (opts) => {
        body = document.createElement('div');
        document.body.append(body);
        opts.body(body);
        return Promise.resolve();
    },
}));
vi.mock('./notifications.js', () => ({ showNotification: (...a) => showNotification(...a) }));
vi.mock('../api.js', () => ({ invoke: vi.fn() }));

const { showQrDialog } = await import('./qr.js');

beforeEach(() => {
    vi.useFakeTimers();
    vi.clearAllMocks();
    document.body.innerHTML = '';
});
afterEach(() => {
    vi.useRealTimers();
});

const open = (onCopy) => {
    showQrDialog({ title: 'n', svg: '<svg/>', copyHint: 'Click to copy', onCopy });
    return body.querySelector('img');
};
const settle = () => vi.advanceTimersByTimeAsync(0);

describe('QR dialog copy', () => {
    it('左键点击复制并变绿,1 秒后复原;弹窗里的元素一个不多', async () => {
        const onCopy = vi.fn(async () => 'ok');
        const img = open(onCopy);
        const before = body.childElementCount;
        img.dispatchEvent(new MouseEvent('click', { bubbles: true }));
        await settle();
        expect(onCopy).toHaveBeenCalledTimes(1);
        expect(img.classList.contains('dialog-qr-image--ok')).toBe(true);
        expect(body.childElementCount, '不得追加「已复制」之类的元素').toBe(before);
        await vi.advanceTimersByTimeAsync(1000);
        expect(img.classList.contains('dialog-qr-image--ok')).toBe(false);
    });

    it('右键不再复制', async () => {
        const onCopy = vi.fn(async () => 'ok');
        const img = open(onCopy);
        img.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true }));
        await settle();
        expect(onCopy).not.toHaveBeenCalled();
    });

    it('键盘回车同样复制', async () => {
        const onCopy = vi.fn(async () => 'ok');
        const img = open(onCopy);
        img.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
        await settle();
        expect(onCopy).toHaveBeenCalledTimes(1);
    });

    it('复制失败 ⇒ 变红,原因进运行日志', async () => {
        const img = open(vi.fn(async () => { throw new Error('clipboard busy'); }));
        img.dispatchEvent(new MouseEvent('click', { bubbles: true }));
        await settle();
        expect(img.classList.contains('dialog-qr-image--fail')).toBe(true);
        // 前缀 + 原因(调用方没给前缀时用英文兜底)
        expect(showNotification).toHaveBeenCalledWith('Copy failed: clipboard busy', 'error');
    });

    it('复制失败的前缀由调用方给(节点 / 订阅都传「复制失败」)', async () => {
        document.body.innerHTML = '';
        showQrDialog({ title: 'n', svg: '<svg/>', copyFailed: '复制失败', onCopy: vi.fn(async () => { throw new Error('clipboard busy'); }) });
        const img = /** @type {HTMLElement} */ (document.querySelector('.dialog-qr-image'));
        img.dispatchEvent(new MouseEvent('click', { bubbles: true }));
        await settle();
        expect(showNotification).toHaveBeenCalledWith('复制失败：clipboard busy', 'error');
    });
});
