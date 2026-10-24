// @ts-nocheck
/**
 * ⭐ 第 10、11 条 · 日志设置弹窗的保存。
 *
 * ⛔ 回写对照:保存失败只写日志(不提示、开关停在改过的样子);超出范围存成默认值、输入框不改 ⇒ 各自变红。
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const invoke = vi.fn(async () => null);
const showNotification = vi.fn();
vi.mock('../../api.js', () => ({ invoke: (...a) => invoke(...a) }));
vi.mock('../notifications.js', () => ({ showNotification: (...a) => showNotification(...a) }));
vi.mock('../overlay/dialog.js', () => ({
    open: (opts) => {
        const body = document.createElement('div');
        body.dataset.dialog = '';
        document.body.appendChild(body);
        opts.body(body, { close: () => body.remove() });
        return new Promise(() => {});
    },
    confirm: async () => false,
}));

const { appStore } = await import('../state.js');
const { setLanguage } = await import('../../i18n.js');
const { initLogSettingsModal, clampLogNumber } = await import('./log-settings.js');

const q = (sel) => document.querySelector(sel);
/** @param {HTMLInputElement} el @param {string} v */
const type = (el, v) => { el.value = v; el.dispatchEvent(new Event('input')); };
const patches = () => invoke.mock.calls.filter(([cmd]) => cmd === 'patch_settings').map(([, a]) => a.patch);

describe('日志设置', () => {
    beforeEach(() => {
        vi.useFakeTimers();
        setLanguage('zh');
        appStore.set('currentLang', 'zh');
        invoke.mockReset();
        invoke.mockResolvedValue(null);
        showNotification.mockReset();
        appStore.set('logAppEnabled', false);
        appStore.set('logCoreEnabled', false);
        appStore.set('logRetentionDays', 7);
        appStore.set('logMaxFileMb', 50);
        document.body.innerHTML = '<button id="gear"></button><button id="export"></button>';
        initLogSettingsModal(q('#gear'), q('#export'));
        q('#gear').click();
    });
    afterEach(() => {
        vi.useRealTimers();
        document.body.innerHTML = '';
    });

    it('取值:超出范围取最近的边界,不是数字用上一次存下的值', () => {
        expect(clampLogNumber('0', 1, 30, 7)).toBe(1);
        expect(clampLogNumber('-5', 1, 30, 7)).toBe(1);
        expect(clampLogNumber('45', 1, 30, 7)).toBe(30);
        expect(clampLogNumber('12', 1, 30, 7)).toBe(12);
        expect(clampLogNumber('abc', 1, 30, 7)).toBe(7);
    });

    it('⭐ 超出范围:存下最近的边界,输入框里显示的就是存下的数', async () => {
        type(q('#log-retention-days'), '0');
        type(q('#log-max-file-mb'), '900');
        await vi.advanceTimersByTimeAsync(600);
        expect(patches().at(-1)).toMatchObject({ log_retention_days: 1, log_max_file_mb: 500 });
        expect(q('#log-retention-days').value).toBe('1');
        expect(q('#log-max-file-mb').value).toBe('500');
        expect(appStore.get('logRetentionDays')).toBe(1);
    });

    it('输入框清空(还在输):不保存、不改写;离开输入框才补回上一次存下的值', async () => {
        type(q('#log-retention-days'), '');
        await vi.advanceTimersByTimeAsync(600);
        expect(patches()).toEqual([]);
        expect(q('#log-retention-days').value).toBe('');
        q('#log-retention-days').dispatchEvent(new Event('change'));
        expect(q('#log-retention-days').value).toBe('7');
    });

    it('⭐ 保存失败:弹出错误,开关与输入框退回上一次存下的值', async () => {
        invoke.mockRejectedValue(new Error('disk full'));
        const toggle = q('#log-persist-toggle');
        toggle.checked = true;
        toggle.dispatchEvent(new Event('change'));
        type(q('#log-retention-days'), '20');
        await vi.advanceTimersByTimeAsync(600);
        expect(showNotification).toHaveBeenCalledTimes(1);
        const [msg, kind] = showNotification.mock.calls[0];
        expect(kind).toBe('error');
        expect(msg).toContain('日志设置未保存');
        expect(msg).toContain('disk full');
        expect(toggle.checked).toBe(false);
        expect(appStore.get('logAppEnabled')).toBe(false);
        expect(q('#log-retention-days').value).toBe('7');
        expect(appStore.get('logRetentionDays')).toBe(7);
    });

    it('保存成功后再失败:退回的是成功那次的值', async () => {
        type(q('#log-retention-days'), '12');
        await vi.advanceTimersByTimeAsync(600);
        invoke.mockRejectedValue(new Error('disk full'));
        type(q('#log-retention-days'), '25');
        await vi.advanceTimersByTimeAsync(600);
        expect(q('#log-retention-days').value).toBe('12');
        expect(appStore.get('logRetentionDays')).toBe(12);
    });
});
