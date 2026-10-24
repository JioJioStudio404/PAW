// 订阅管理页空白的真因:进入订阅页不触发渲染(导航只切 hidden),节点写操作也不发
// 任何事件 —— 只作废缓存,而缓存本来最多陈旧 7 秒。这组测试钉住重画链的每一环:
//   ① 导航进入订阅页 ⇒ onSubscriptions;
//   ② PROFILES_CHANGED / CONFIG_UPDATED ⇒ 订阅列表以 forceFresh 重画;
//   ③ 重画失败 ⇒ 报出来(通知),而不是一条无人处理的 rejection。
// (④ nodeWrite 发 PROFILES_CHANGED 由 check:node-write-invalidates 看住。)
import { describe, it, expect, vi, beforeEach } from 'vitest';

const notify = vi.hoisted(() => ({ showNotification: vi.fn(), showModal: vi.fn(), showConfirmModal: vi.fn() }));
vi.mock('../notifications.js', () => notify);

import { Bus, Events } from '../events.js';
import { refreshSubscriptionList, setSubscriptionListRenderer } from './subscriptions.js';
import { initNavigation } from '../navigation.js';

describe('subscriptions page re-render chain', () => {
    beforeEach(() => {
        notify.showNotification.mockClear();
    });

    it('PROFILES_CHANGED re-renders the list with forceFresh', async () => {
        const render = vi.fn(async () => {});
        setSubscriptionListRenderer(render);
        Bus.emit(Events.PROFILES_CHANGED);
        await Promise.resolve();
        expect(render).toHaveBeenCalledWith(true);
    });

    it('CONFIG_UPDATED still re-renders (the existing path keeps working)', async () => {
        const render = vi.fn(async () => {});
        setSubscriptionListRenderer(render);
        Bus.emit(Events.CONFIG_UPDATED);
        await Promise.resolve();
        expect(render).toHaveBeenCalledWith(true);
    });

    it('a failing re-render is reported, never an unhandled rejection', async () => {
        setSubscriptionListRenderer(vi.fn(async () => { throw new Error('boom'); }));
        await expect(refreshSubscriptionList(true)).resolves.toBeUndefined();
        expect(notify.showNotification).toHaveBeenCalledWith(expect.stringContaining('boom'), 'error');
    });

    it('navigating to the subscriptions page fires onSubscriptions', () => {
        document.body.innerHTML = `
            <button data-nav="home"></button><button data-nav="subscriptions"></button>
            <div data-page="home"></div><div data-page="subscriptions" class="hidden"></div>`;
        const onSubscriptions = vi.fn();
        initNavigation({ onSubscriptions });
        /** @type {HTMLElement} */ (document.querySelector('[data-nav="subscriptions"]')).click();
        expect(onSubscriptions).toHaveBeenCalledTimes(1);
    });
});
