// @ts-check
/**
 * 二维码:显示(订阅 / 节点)与识别(剪贴板图片或图片文件)。
 *
 * 码在后端生成(订阅地址进界面前是打码的,节点链接也不经过前端),这里只拿到一张 SVG,用
 * `<img src="data:…">` 显示 —— 不走 innerHTML,图里也没有任何文字。
 */
import { invoke } from '../api.js';
import { COMMANDS } from '@jiojiopaw/shared';
import * as dialog from './overlay/dialog.js';
import { showNotification } from './notifications.js';
import { withDetail } from '../utils/error-text.js';

/**
 * Show a QR code: the name as the title and the code — nothing else.
 *
 * ⭐ **左键点击**二维码复制它承载的内容(回车 / 空格同样),
 * 结果只用外框颜色表示 1 秒 —— 成功绿、失败红(原因进运行日志)。以前是右键复制,复制后在码下方
 * 冒出一行「已复制」,把弹窗撑高、二维码跟着跳。外框是 `outline`,不占布局,弹窗尺寸不变。
 * `onCopy` 负责复制(节点那条路由后端写剪贴板,链接不经过网页);它的返回值不再显示。
 * `copyFailed` 是复制失败时日志里的前缀(以前只有原因,不知道是哪一步失败)。
 * @param {{ title: string, svg: string, copyHint?: string, copyFailed?: string, onCopy?: () => Promise<unknown> }} opts
 */
export function showQrDialog({ title, svg, copyHint, copyFailed, onCopy }) {
    return dialog.open({
        title,
        size: 'sm',
        showClose: true,
        body: (bodyEl) => {
            bodyEl.classList.add('dialog-qr');
            const img = document.createElement('img');
            img.className = 'dialog-qr-image';
            img.alt = title;
            img.src = `data:image/svg+xml;charset=utf-8,${encodeURIComponent(svg)}`;
            bodyEl.append(img);
            if (!onCopy) return;
            if (copyHint) img.title = copyHint;
            img.tabIndex = 0;
            img.setAttribute('role', 'button');
            img.classList.add('dialog-qr-image--copyable');
            /** @type {number|undefined} */
            let timer;
            /** @param {boolean} ok */
            const flash = (ok) => {
                img.classList.remove('dialog-qr-image--ok', 'dialog-qr-image--fail');
                img.classList.add(ok ? 'dialog-qr-image--ok' : 'dialog-qr-image--fail');
                window.clearTimeout(timer);
                timer = window.setTimeout(() => {
                    img.classList.remove('dialog-qr-image--ok', 'dialog-qr-image--fail');
                }, 1000);
            };
            const copy = async () => {
                try {
                    await onCopy();
                    flash(true);
                } catch (err) {
                    flash(false);
                    // 打包版没有开发者工具:失败原因必须进运行日志。
                    showNotification(withDetail(copyFailed || 'Copy failed', err), 'error');
                }
            };
            img.addEventListener('click', () => { void copy(); });
            img.addEventListener('keydown', (event) => {
                if (event.key === 'Enter' || event.key === ' ') {
                    event.preventDefault();
                    void copy();
                }
            });
        },
    });
}

/** @typedef {{ kind: 'url' | 'links' | 'other', text: string, source: 'clipboard' | 'file' }} QrDecoded */

/**
 * Read a QR code: the clipboard image first, else an image file the user picks.
 * Resolves `null` when the user cancelled the file picker; rejects with a message the caller can
 * show as is (`no-qr` is translated here).
 * @param {Record<string, string>} t
 * @returns {Promise<QrDecoded | null>}
 */
export async function scanQrCode(t) {
    try {
        return /** @type {QrDecoded | null} */ (await invoke(COMMANDS.QR_DECODE));
    } catch (err) {
        const raw = String(err);
        throw new Error(raw.includes('no-qr')
            ? (t.qrNoCode || 'No QR code found in the image.')
            : withDetail(t.qrScanFailed || 'Could not read the QR code', raw));
    }
}
