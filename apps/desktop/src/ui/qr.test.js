// @ts-check
// QR dialog + scan helper.
import { afterEach, describe, expect, it, vi } from 'vitest';

vi.mock('../api.js', () => ({ invoke: vi.fn() }));

import { COMMANDS } from '@jiojiopaw/shared';
import { invoke } from '../api.js';
import { translations } from '../i18n.js';
import { scanQrCode, showQrDialog } from './qr.js';

const zh = /** @type {any} */ (translations).zh;

afterEach(async () => {
    /** @type {HTMLButtonElement|null} */ (document.querySelector('.dialog-close'))?.click();
    await vi.waitFor(() => expect(document.querySelector('.dialog-backdrop')).toBeNull());
    vi.clearAllMocks();
});

describe('showQrDialog', () => {
    it('shows the backend SVG as an image (never as markup) and nothing but it', async () => {
        const svg = '<svg xmlns="http://www.w3.org/2000/svg"><rect width="1" height="1"/></svg>';
        void showQrDialog({ title: 'HK', svg });
        await vi.waitFor(() => expect(document.querySelector('.dialog-qr-image')).not.toBeNull());
        const img = /** @type {HTMLImageElement} */ (document.querySelector('.dialog-qr-image'));
        expect(img.getAttribute('src')).toBe(`data:image/svg+xml;charset=utf-8,${encodeURIComponent(svg)}`);
        expect(document.querySelector('.dialog-qr svg')).toBeNull();
        // 只显示名称和二维码
        expect(document.querySelector('.dialog-qr')?.children.length).toBe(1);
    });

    // ⭐ 原来是右键复制 + 码下方冒一行「已复制」(会把弹窗
    //   撑高、二维码跳动)⇒ 改为**左键**复制,结果只用外框颜色表示,不再有那一行字。详见 qr-dialog.test.js。
    it('a left click on the code copies; the result is a border colour, not a line of text', async () => {
        const onCopy = vi.fn(async () => undefined);
        void showQrDialog({ title: 'HK', svg: '<svg xmlns="http://www.w3.org/2000/svg"/>', copyHint: '点击复制', onCopy });
        await vi.waitFor(() => expect(document.querySelector('.dialog-qr-image')).not.toBeNull());
        const img = /** @type {HTMLImageElement} */ (document.querySelector('.dialog-qr-image'));
        expect(img.title).toBe('点击复制');
        expect(document.querySelector('.dialog-qr-copied')).toBeNull();
        img.dispatchEvent(new MouseEvent('click', { bubbles: true }));
        await vi.waitFor(() => expect(img.classList.contains('dialog-qr-image--ok')).toBe(true));
        expect(onCopy).toHaveBeenCalledTimes(1);
        expect(document.querySelector('.dialog-qr-copied')).toBeNull();
    });
});

describe('scanQrCode', () => {
    it('passes a decoded result through and a cancelled picker as null', async () => {
        vi.mocked(invoke).mockResolvedValueOnce({ kind: 'url', text: 'https://s.example/sub?t=1', source: 'clipboard' });
        expect(await scanQrCode(zh)).toEqual({ kind: 'url', text: 'https://s.example/sub?t=1', source: 'clipboard' });
        expect(vi.mocked(invoke).mock.calls[0]).toEqual([COMMANDS.QR_DECODE]);
        vi.mocked(invoke).mockResolvedValueOnce(null);
        expect(await scanQrCode(zh)).toBeNull();
    });

    it('says plainly when the image holds no QR code', async () => {
        vi.mocked(invoke).mockRejectedValueOnce('no-qr');
        await expect(scanQrCode(zh)).rejects.toThrow(zh.qrNoCode);
    });
});
