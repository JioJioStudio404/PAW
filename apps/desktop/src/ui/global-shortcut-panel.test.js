// @ts-nocheck
/**
 * ⭐ 快捷键面板固定列出全部动作,每行「动作名 + 录键框 + 清除」(同 Clash Verge Rev)。
 * 1.19.0 装机反馈:默认不占用快捷键之后,旧面板打开就是空列表 —— 两条分隔线夹着空白。
 */
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { COMMANDS } from '@jiojiopaw/shared';

let body;
vi.mock('./overlay/dialog.js', () => ({
    open: (opts) => {
        body = document.createElement('div');
        document.body.append(body);
        opts.body(body);
        return Promise.resolve('done');
    },
}));
const invoke = vi.fn(async (cmd) => (cmd === COMMANDS.SHORTCUTS.SUPPORTED ? true : undefined));
vi.mock('../api.js', () => ({ invoke: (...a) => invoke(...a), listen: vi.fn(async () => () => {}) }));
vi.mock('./notifications.js', () => ({ showNotification: vi.fn() }));

const shortcut = await import('./global-shortcut.js');
const flush = () => new Promise((r) => setTimeout(r, 0));

function openPanel() {
    document.body.innerHTML = '<button id="open-shortcut-settings-btn"></button><p id="shortcut-unsupported-hint" class="hidden"></p>';
    shortcut.initShortcutSettings();
    document.getElementById('open-shortcut-settings-btn').click();
    return [...body.querySelectorAll('#shortcut-list > [data-action]')];
}
const keyOf = (row) => row.querySelector('input[data-shortcut-key]');
const press = (input, init) => {
    input.dispatchEvent(new Event('focus'));
    input.dispatchEvent(new KeyboardEvent('keydown', { bubbles: true, cancelable: true, ...init }));
};

beforeEach(() => {
    localStorage.clear();
    invoke.mockClear();
});

describe('global shortcut panel', () => {
    it('⭐ 全新安装:6 个动作各一行、都显示「未设置」;没有「添加快捷键」,也就没有空白的列表', () => {
        const rows = openPanel();
        expect(rows.map((r) => r.dataset.action)).toEqual(['toggle-window', 'toggle-proxy', 'toggle-tun', 'mode-rule', 'mode-global', 'mode-direct']);
        for (const row of rows) {
            expect(keyOf(row).value).toBe('');
            expect(keyOf(row).placeholder).toBeTruthy();
        }
        expect(body.querySelector('#shortcut-add-btn')).toBeNull();
        expect(body.textContent).not.toMatch(/Add Shortcut|添加快捷键/);
    });

    it('点录键框按下组合键 ⇒ 注册并保存,不需要另点「保存」', async () => {
        const rows = openPanel();
        press(keyOf(rows[2]), { ctrlKey: true, altKey: true, code: 'KeyT', key: 't' });
        await flush();
        expect(invoke).toHaveBeenCalledWith(COMMANDS.SHORTCUTS.REGISTER_SHORTCUT, { action: 'toggle-tun', accelerator: 'CmdOrCtrl+Alt+T' });
        expect(JSON.parse(localStorage.getItem('custom_shortcuts'))['toggle-tun']).toBe('CmdOrCtrl+Alt+T');
        expect(keyOf(rows[2]).value).toContain('T');
    });

    it('与别的动作撞键 ⇒ 就地说明、不注册、不保存', async () => {
        const rows = openPanel();
        press(keyOf(rows[1]), { ctrlKey: true, code: 'KeyK', key: 'k' });
        await flush();
        invoke.mockClear();
        press(keyOf(rows[3]), { ctrlKey: true, code: 'KeyK', key: 'k' });
        await flush();
        expect(invoke).not.toHaveBeenCalledWith(COMMANDS.SHORTCUTS.REGISTER_SHORTCUT, expect.objectContaining({ action: 'mode-rule' }));
        expect(JSON.parse(localStorage.getItem('custom_shortcuts'))['mode-rule']).toBe('');
        const note = rows[3].querySelector('.dialog-field-error');
        expect(note.hidden).toBe(false);
        expect(note.textContent).toBeTruthy();
    });

    it('清除 ⇒ 注销并存成空', async () => {
        localStorage.setItem('custom_shortcuts', JSON.stringify({ 'toggle-proxy': 'CmdOrCtrl+Alt+P' }));
        const rows = openPanel();
        expect(keyOf(rows[1]).value).toContain('P');
        rows[1].querySelector('button').click();
        await flush();
        expect(invoke).toHaveBeenCalledWith(COMMANDS.SHORTCUTS.UNREGISTER_SHORTCUT, { action: 'toggle-proxy' });
        expect(JSON.parse(localStorage.getItem('custom_shortcuts'))['toggle-proxy']).toBe('');
        expect(keyOf(rows[1]).value).toBe('');
    });
});
