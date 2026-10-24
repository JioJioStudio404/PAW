/**
 * IP 信息卡 —— 本轮两件事的行为回归：
 *
 *   ① **国旗缺陷的闭环**：卡片经代理实测到的落地国，此前只画在弹窗里就丢掉了。它是全应用
 *      最权威的地理答案，必须广播出去（`EXIT_GEO_MEASURED`），由 proxies.js 归属到活动节点、
 *      落盘、纠正控制台那面猜出来的旗。卡片**不得**自己判定「谁是活动节点」——第二处推导
 *      正是之前「谁是活动节点」的缺陷。
 *   ② IP 行的复制按钮：复制的必须是 `info.ip`（数据），不是渲染出来的 DOM 文本
 *      （并发重绘会让 DOM 与数据不同步）。
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const ipInfo = vi.hoisted(() => ({
    /** @type {any} */
    next: null,
    /** @type {Error|null} */
    fail: null,
}));

vi.mock('../utils/ip-info.js', () => ({
    getIpInfo: vi.fn(async () => {
        if (ipInfo.fail) throw ipInfo.fail;
        return { ...ipInfo.next, lastFetchTs: Date.now() };
    }),
    getCachedIpInfo: vi.fn(() => null),
    invalidateIpInfoCache: vi.fn(),
}));
vi.mock('../utils/clipboard.js', () => ({ copyToClipboard: vi.fn(async () => {}) }));
vi.mock('../utils/region.js', () => ({ flagUrl: (/** @type {string} */ c) => `/flags/${c}.svg` }));
vi.mock('../i18n.js', () => ({ t: (/** @type {string} */ k) => k }));

import { copyToClipboard } from '../utils/clipboard.js';
import { Bus, Events } from './events.js';
import { mountIpInfoCard } from './ip-info-card.js';

const READING = {
    ip: '203.0.113.4',
    country_code: 'JP',
    country: 'Japan',
    region: 'Tokyo',
    city: 'Tokyo',
    organization: 'Example ISP',
    asn: 1234,
    asn_organization: 'Example Org',
    longitude: 139.69,
    latitude: 35.68,
    timezone: 'Asia/Tokyo',
};

/** @type {{ destroy: () => void } | null} */
let card = null;
/** @type {HTMLElement} */
let host;

/** 挂卡片并等它画出 ready 态（IP 行出现）。 */
async function mountReady() {
    document.body.innerHTML = '<div id="host"></div>';
    host = /** @type {HTMLElement} */ (document.getElementById('host'));
    card = mountIpInfoCard(host);
    await vi.waitFor(() => {
        expect(host.querySelector('.ipc-copy')).toBeTruthy();
    });
}

beforeEach(() => {
    ipInfo.next = { ...READING };
    ipInfo.fail = null;
    vi.mocked(copyToClipboard).mockClear();
});

afterEach(() => {
    card?.destroy();
    card = null;
    document.body.innerHTML = '';
});

describe('① 实测出口向外广播（闭环）', () => {
    it('取到读数后广播 EXIT_GEO_MEASURED，带 code 与 ip', async () => {
        const seen = vi.fn();
        const off = Bus.on(Events.EXIT_GEO_MEASURED, seen);
        try {
            await mountReady();
            await vi.waitFor(() => expect(seen).toHaveBeenCalled());
            expect(seen).toHaveBeenCalledWith({ code: 'JP', ip: '203.0.113.4' });
        } finally {
            off();
        }
    });

    it('取数失败时不广播 —— 没有测到就没有事实可采纳', async () => {
        ipInfo.fail = new Error('all IP services failed');
        const seen = vi.fn();
        const off = Bus.on(Events.EXIT_GEO_MEASURED, seen);
        try {
            document.body.innerHTML = '<div id="host"></div>';
            host = /** @type {HTMLElement} */ (document.getElementById('host'));
            card = mountIpInfoCard(host);
            await vi.waitFor(() => {
                expect(host.querySelector('.ipc-retry')).toBeTruthy();
            });
            expect(seen).not.toHaveBeenCalled();
        } finally {
            off();
        }
    });

    it('刷新拿到新的落地国 → 再广播一次（换节点后控制台才跟得上）', async () => {
        const seen = vi.fn();
        const off = Bus.on(Events.EXIT_GEO_MEASURED, seen);
        try {
            await mountReady();
            await vi.waitFor(() => expect(seen).toHaveBeenCalledTimes(1));
            ipInfo.next = { ...READING, ip: '198.51.100.48', country_code: 'US', country: 'United States' };
            /** @type {HTMLElement} */ (host.querySelector('.ipc-refresh')).dispatchEvent(new MouseEvent('click'));
            await vi.waitFor(() => expect(seen).toHaveBeenCalledTimes(2));
            expect(seen).toHaveBeenLastCalledWith({ code: 'US', ip: '198.51.100.48' });
        } finally {
            off();
        }
    });
});

describe('② IP 行复制', () => {
    it('IP 行渲染出复制按钮，且按钮没有被 truncate 裁掉', async () => {
        await mountReady();
        const btn = /** @type {HTMLElement} */ (host.querySelector('.ipc-copy'));
        expect(btn).toBeTruthy();
        // 值列若还是默认的 truncate（overflow:hidden），长地址会把按钮挤出可视区。
        // IP 行必须换成 flex 容器，由内层文本自己 truncate。
        const valueCell = /** @type {HTMLElement} */ (btn.parentElement);
        expect(valueCell.className).toContain('flex');
        expect(valueCell.className).not.toContain('truncate');
        expect(/** @type {HTMLElement} */ (valueCell.querySelector('.font-mono')).className).toContain('truncate');
    });

    it('按钮靠右对齐（ml-auto），不是跟在地址后面随宽度浮动', async () => {
        await mountReady();
        expect(/** @type {HTMLElement} */ (host.querySelector('.ipc-copy')).className).toContain('ml-auto');
    });

    it('「已复制」态仍是同一个剪贴板轮廓，只多一个勾 —— 按钮不该看起来换了个控件', async () => {
        await mountReady();
        const outline = 'M16 4h2a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2h2';
        const btn = /** @type {HTMLElement} */ (host.querySelector('.ipc-copy'));
        expect(btn.innerHTML).toContain(outline);
        btn.dispatchEvent(new MouseEvent('click'));
        await vi.waitFor(() => {
            const live = /** @type {HTMLElement} */ (host.querySelector('.ipc-copy'));
            expect(live.getAttribute('title')).toBe('ipInfoCopied');
            expect(live.innerHTML).toContain(outline);          // 轮廓没变
            expect(live.innerHTML).toContain('m9 14 2 2 4-4');  // 多了勾
        });
    });

    it('点一下把 IP 写进剪贴板', async () => {
        await mountReady();
        /** @type {HTMLElement} */ (host.querySelector('.ipc-copy')).dispatchEvent(new MouseEvent('click'));
        await vi.waitFor(() => expect(copyToClipboard).toHaveBeenCalledWith('203.0.113.4'));
    });

    it('复制的是数据不是 DOM 文本 —— 把渲染出来的文本改掉，复制的仍是真实 IP', async () => {
        await mountReady();
        const textSpan = /** @type {HTMLElement} */ (host.querySelector('.ipc-copy')?.parentElement?.querySelector('.font-mono'));
        textSpan.textContent = 'tampered';
        /** @type {HTMLElement} */ (host.querySelector('.ipc-copy')).dispatchEvent(new MouseEvent('click'));
        await vi.waitFor(() => expect(copyToClipboard).toHaveBeenCalledWith('203.0.113.4'));
    });

    it('⭐ 剪贴板写失败 ⇒ 不进入「已复制」态', async () => {
        vi.mocked(copyToClipboard).mockRejectedValueOnce(new Error('denied'));
        await mountReady();
        /** @type {HTMLElement} */ (host.querySelector('.ipc-copy')).dispatchEvent(new MouseEvent('click'));
        await vi.waitFor(() => expect(copyToClipboard).toHaveBeenCalled());
        await Promise.resolve();
        expect(/** @type {HTMLElement} */ (host.querySelector('.ipc-copy')).getAttribute('title')).toBe('ipInfoCopy');
    });

    it('复制后按钮进入「已复制」态，并在超时后自行恢复', async () => {
        vi.useFakeTimers({ shouldAdvanceTime: true });
        try {
            await mountReady();
            const btn = /** @type {HTMLElement} */ (host.querySelector('.ipc-copy'));
            btn.dispatchEvent(new MouseEvent('click'));
            await vi.waitFor(() => {
                expect(/** @type {HTMLElement} */ (host.querySelector('.ipc-copy')).getAttribute('title')).toBe('ipInfoCopied');
            });
            await vi.advanceTimersByTimeAsync(2_000);
            expect(/** @type {HTMLElement} */ (host.querySelector('.ipc-copy')).getAttribute('title')).toBe('ipInfoCopy');
        } finally {
            vi.useRealTimers();
        }
    });

    it('destroy() 之后「已复制」的恢复定时器不再动 DOM（泄漏防线）', async () => {
        vi.useFakeTimers({ shouldAdvanceTime: true });
        try {
            await mountReady();
            /** @type {HTMLElement} */ (host.querySelector('.ipc-copy')).dispatchEvent(new MouseEvent('click'));
            await vi.waitFor(() => {
                expect(/** @type {HTMLElement} */ (host.querySelector('.ipc-copy')).getAttribute('title')).toBe('ipInfoCopied');
            });
            card?.destroy();
            card = null;
            await vi.advanceTimersByTimeAsync(2_000);
            // 卡片已销毁：恢复回调必须整段跳过，DOM 停在销毁那一刻的样子。
            expect(/** @type {HTMLElement} */ (host.querySelector('.ipc-copy')).getAttribute('title')).toBe('ipInfoCopied');
        } finally {
            vi.useRealTimers();
        }
    });
});
