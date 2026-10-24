// @ts-check
/**
 * Window control initialization (close button, icon fallbacks).
 * Extracted from ui.js.
 *
 * @module ui/window-controls
 */

import { getCurrentWindow } from '../api.js';
import { debounce } from '../utils/debounce.js';

/**
 * Initialize window control event listeners.
 * - Pin button: toggles always-on-top (active highlight when pinned)
 * - Minimize button: minimizes the window
 * - Maximize button: toggles maximize/restore (icon swaps to match state)
 * - Close button: closes the application window
 * - Core loading icon: falls back to dark-icon.png on error
 * - App title icon: falls back to app-icon.png on error
 */
export function initWindowControls() {
    const win = getCurrentWindow();

    const closeBtn = document.getElementById('close-btn');
    if (closeBtn) {
        closeBtn.addEventListener('click', () => {
            win.close();
        });
    }

    const minBtn = document.getElementById('min-btn');
    if (minBtn) {
        minBtn.addEventListener('click', () => {
            win.minimize();
        });
    }

    // ⭐ 最大化状态同时驱动按钮图标与根节点的 `is-maximized`(最大化时窗口四角改直角,
    // 与 Windows 11 一致)。双击标题栏、Win+↑、拖到屏幕顶边都**不经过按钮** ⇒ 窗口尺寸一变就重新问一次。
    const maxBtn = document.getElementById('max-btn');
    const syncMaxState = async () => {
        let maximized;
        try {
            maximized = await win.isMaximized();
        } catch { return; /* ignore — window API unavailable */ }
        document.documentElement.classList.toggle('is-maximized', maximized);
        maxBtn?.classList.toggle('is-maximized', maximized);
    };
    if (maxBtn) {
        maxBtn.addEventListener('click', async () => {
            try {
                await win.toggleMaximize();
            } catch { /* ignore */ }
            syncMaxState();
        });
    }
    const syncSoon = debounce(() => { void syncMaxState(); }, 120);
    window.addEventListener('resize', () => syncSoon());
    void syncMaxState();

    const pinBtn = document.getElementById('pin-btn');
    if (pinBtn) {
        let pinned = false;
        pinBtn.addEventListener('click', async () => {
            pinned = !pinned;
            try {
                await win.setAlwaysOnTop(pinned);
                pinBtn.classList.toggle('active', pinned);
            } catch {
                pinned = !pinned; // revert on failure
            }
        });
    }
}
