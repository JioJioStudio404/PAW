// @ts-check
// ⭐ 「当前版本」一行的在线更新状态(纯函数)。
import { describe, expect, it } from 'vitest';
import { translations } from '../i18n.js';
import { updateRowState } from './update-action-state.js';
import {
    CHECK_DELAY_MS, CHECK_INTERVAL_MS, appUpdateRowInput, appVersionParts, downloadPercent, isBusy,
} from './app-update-state.js';

const zh = /** @type {any} */ (translations).zh;
const en = /** @type {any} */ (translations).en;
const parts = (/** @type {any} */ state, supported = true, texts = zh) =>
    appVersionParts({ version: '1.24.0', supported, state }, texts);

describe('当前版本一行', () => {
    it('⭐ 判据 1:不带在线更新的平台只显示「暂不支持应用内更新」,没有版本标签', () => {
        expect(parts({ phase: 'available', latest: '1.24.1' }, false)).toEqual(['应用版本 1.24.0', '暂不支持应用内更新']);
        expect(parts({ phase: 'idle' }, false, en)).toEqual(['App version 1.24.0', 'In-app updates are not available']);
    });

    it('⭐ 判据 5:六种状态的文字', () => {
        expect(parts({ phase: 'idle' })).toEqual(['应用版本 1.24.0']);
        expect(parts({ phase: 'checking' })[1]).toBe(zh.checking);
        expect(parts({ phase: 'latest' })[1]).toBe('已最新');
        expect(parts({ phase: 'available', latest: '1.24.1' })[1]).toBe('新版本 1.24.1');
        expect(parts({ phase: 'downloading', percent: 37 })[1]).toBe('正在下载 37%');
        expect(parts({ phase: 'installing' })[1]).toBe('正在安装');
        expect(parts({ phase: 'failed' })[1]).toBe('检查失败');
        expect(parts({ phase: 'downloadFailed' })[1]).toBe('下载失败');
        expect(parts({ phase: 'available', latest: '1.24.1' }, true, en)[1]).toBe('New version 1.24.1');
    });

    it('⭐ 有新版本 ⇒ 绿色脉冲、可点;已最新 ⇒ 不可点;检查 / 下载失败 ⇒ 可点(重试);进行中 ⇒ 不可点', () => {
        const row = (/** @type {any} */ state) => updateRowState(appUpdateRowInput(state));
        expect(row({ phase: 'available', latest: '1.24.1' })).toMatchObject({ tone: 'available', pulse: true, enabled: true });
        expect(row({ phase: 'latest' })).toMatchObject({ pulse: false, enabled: false, blockedBecauseUpToDate: true });
        for (const phase of ['failed', 'downloadFailed', 'idle']) {
            expect(row({ phase }), phase).toMatchObject({ pulse: false, enabled: true });
        }
        // 出了问题(检查 / 下载失败)才用警示色;还没查过是灰点 —— 黄点会让人以为出错了
        expect(row({ phase: 'failed' }).tone).toBe('unknown');
        expect(row({ phase: 'downloadFailed' }).tone).toBe('unknown');
        expect(row({ phase: 'idle' })).toMatchObject({ tone: 'idle', blockedBecauseUpToDate: false });
        for (const phase of ['checking', 'downloading', 'installing']) {
            expect(row({ phase }), phase).toMatchObject({ pulse: false, enabled: false });
            expect(isBusy(/** @type {any} */ (phase))).toBe(true);
        }
    });

    it('进度百分比:总大小未知 ⇒ null;夹在 0–100', () => {
        expect(downloadPercent(37, 100)).toBe(37);
        expect(downloadPercent(150, 100)).toBe(100);
        expect(downloadPercent(10, null)).toBeNull();
        expect(downloadPercent(10, 0)).toBeNull();
    });

    it('检查时机:启动后 1 分钟,此后每 24 小时', () => {
        expect(CHECK_DELAY_MS).toBe(60_000);
        expect(CHECK_INTERVAL_MS).toBe(24 * 60 * 60 * 1000);
    });

    it('⭐ 不弹窗:更新流程里不调任何对话框 / 确认框', async () => {
        const { readFileSync } = await import('node:fs');
        const { fileURLToPath } = await import('node:url');
        const { dirname, join } = await import('node:path');
        const src = readFileSync(join(dirname(fileURLToPath(import.meta.url)), 'settings.js'), 'utf8');
        const start = src.indexOf('// ---- App version · ⭐ 在线更新');
        const end = src.indexOf('setInterval(() => void checkAppUpdate(), CHECK_INTERVAL_MS);', start);
        expect(start).toBeGreaterThan(0);
        expect(end).toBeGreaterThan(start);
        const block = src.slice(start, end);
        for (const forbidden of ['dialog.', 'showConfirmModal', 'showNotification', 'window.confirm', 'alert(']) {
            expect(block.includes(forbidden), forbidden).toBe(false);
        }
        expect(block).toContain("applyUpdateRow('app-update-dot', appUpdateBtn, appUpdateRowInput(appUpdate))");
    });
});
