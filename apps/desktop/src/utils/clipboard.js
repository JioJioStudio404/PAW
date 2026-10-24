// @ts-check
/**
 * Clipboard write with a fallback for contexts where the async Clipboard API is missing.
 *
 * Why a fallback at all: `navigator.clipboard` only exists in a *secure context*. The Tauri
 * WebView normally qualifies, but the dev server over plain `http://` on a non-localhost host
 * does not — there the property is `undefined` and a bare `navigator.clipboard.writeText(...)`
 * throws a TypeError rather than rejecting. The `try` covers both shapes.
 *
 * Lives in `utils/` (not `ui/tray.js`, where it used to) so a view can copy without importing
 * the whole tray module and its side effects. `ui/tray.js` re-exports it for its existing callers.
 *
 * @module utils/clipboard
 */
import { invoke } from '../api.js';
import { COMMANDS } from '@jiojiopaw/shared';

/**
 * Copy `text` to the clipboard. Resolves whether the fast path or the fallback was used, and
 * **rejects when neither wrote anything**.
 *
 * ⚠ The fallback used to ignore `execCommand`'s return value, so a failed write
 * still resolved and every caller showed "copied". A caller that shows success must now catch.
 * @param {string} text
 * @returns {Promise<void>}
 */
export async function copyToClipboard(text) {
    // ⭐ 先让后端写。WebKit(macOS / Linux)只允许在用户点击的处理之中写剪贴板 ——
    //   调用方往往先 `await` 了别的(取端口、取设置……),到这里已经不算点击,网页这条路会被拒。
    try {
        await invoke(COMMANDS.WRITE_CLIPBOARD_TEXT, { text });
        return;
    } catch (_) {
        // 后端不可用(开发服务器、测试环境)⇒ 退回网页的两条路
    }
    try {
        await navigator.clipboard.writeText(text);
    } catch (_) {
        // Fallback for environments without the async Clipboard API
        const textarea = document.createElement('textarea');
        textarea.value = text;
        textarea.style.position = 'fixed';
        textarea.style.opacity = '0';
        document.body.appendChild(textarea);
        textarea.select();
        let copied = false;
        try {
            copied = document.execCommand('copy');
        } finally {
            document.body.removeChild(textarea);
        }
        if (!copied) throw new Error('Clipboard write failed');
    }
}
