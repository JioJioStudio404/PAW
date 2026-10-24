/**
 * 连接页每次进入都初始化一次 —— 语言 / 主题的监听不能越积越多。
 * ⛔ 回写对照:去掉初始化开头的退订 ⇒ 进入三次后各有 3 个监听 ⇒ 红。
 */
import { describe, expect, it, vi } from 'vitest';

vi.mock('../api.js', () => ({
    getConnections: vi.fn(async () => ({ connections: [], downloadTotal: 0, uploadTotal: 0 })),
    closeConnectionById: vi.fn(),
    closeAllConnections: vi.fn(),
    isCoreReachable: () => false,
    invoke: vi.fn(async () => null),
}));

const { Bus, Events } = await import('../ui/events.js');
const { initConnectionsPage, destroyConnectionsPage } = await import('./connections.js');

describe('connections page init', () => {
    it('entering the page repeatedly keeps one i18n and one theme listener', () => {
        document.body.innerHTML = '<div data-page="connections"></div>';
        const i18n = Bus.listenerCount(Events.I18N_APPLIED);
        const theme = Bus.listenerCount(Events.THEME_MODE_CHANGED);
        for (let i = 0; i < 3; i += 1) initConnectionsPage();
        expect(Bus.listenerCount(Events.I18N_APPLIED)).toBe(i18n + 1);
        expect(Bus.listenerCount(Events.THEME_MODE_CHANGED)).toBe(theme + 1);
        destroyConnectionsPage();
        expect(Bus.listenerCount(Events.I18N_APPLIED)).toBe(i18n);
    });
});
