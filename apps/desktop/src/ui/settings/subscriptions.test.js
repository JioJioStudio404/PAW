import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
    applySubscriptionUpdateFeedback,
    isSubscriptionUpdating,
    setSubscriptionUpdating,
    showSubscriptionUpdateFeedback,
} from './subscriptions.js';

const SUCCESS_CLASS = 'subscription-update-success';
const ERROR_CLASS = 'subscription-update-error';

/** @param {string} name @param {string} [extraClass] */
function makeCard(name, extraClass = '') {
    const card = document.createElement('div');
    card.dataset.configName = name;
    card.className = extraClass;
    document.body.appendChild(card);
    return card;
}

/** 造一张带更新按钮的卡片（转圈挂在 `[data-sub-update]` 上）。
 *  @param {string} name @returns {{card: HTMLElement, icon: HTMLElement}} */
function makeCardWithUpdateBtn(name) {
    const card = makeCard(name, 'glass-card');
    const icon = document.createElement('button');
    icon.setAttribute('data-sub-update', '');
    card.appendChild(icon);
    return { card, icon };
}

describe('subscription update card feedback', () => {
    beforeEach(() => {
        vi.useFakeTimers();
        document.body.innerHTML = '';
    });

    afterEach(() => {
        vi.runOnlyPendingTimers();
        vi.useRealTimers();
        document.body.innerHTML = '';
    });

    it('shows success for two seconds and preserves the selected style', () => {
        const card = makeCard('active.yaml', 'glass-card card-selected');

        showSubscriptionUpdateFeedback('active.yaml', 'success');
        expect(card.classList.contains(SUCCESS_CLASS)).toBe(true);
        expect(card.classList.contains('card-selected')).toBe(true);

        vi.advanceTimersByTime(1999);
        expect(card.classList.contains(SUCCESS_CLASS)).toBe(true);

        vi.advanceTimersByTime(1);
        expect(card.classList.contains(SUCCESS_CLASS)).toBe(false);
        expect(card.classList.contains('card-selected')).toBe(true);
    });

    it('reapplies pending feedback after renderConfigs replaces the card DOM', () => {
        const oldCard = makeCard('linked.yaml');
        showSubscriptionUpdateFeedback('linked.yaml', 'error');
        expect(oldCard.classList.contains(ERROR_CLASS)).toBe(true);

        oldCard.remove();
        const replacement = makeCard('linked.yaml', 'glass-card card-selected');
        applySubscriptionUpdateFeedback(replacement, 'linked.yaml');

        expect(replacement.classList.contains(ERROR_CLASS)).toBe(true);
        expect(replacement.classList.contains('card-selected')).toBe(true);

        vi.advanceTimersByTime(2000);
        expect(replacement.classList.contains(ERROR_CLASS)).toBe(false);
        expect(replacement.classList.contains('card-selected')).toBe(true);
    });

    it('replaces an earlier result and restarts the full two-second duration', () => {
        const card = makeCard('retry.yaml');
        showSubscriptionUpdateFeedback('retry.yaml', 'success');

        vi.advanceTimersByTime(1000);
        showSubscriptionUpdateFeedback('retry.yaml', 'error');
        expect(card.classList.contains(SUCCESS_CLASS)).toBe(false);
        expect(card.classList.contains(ERROR_CLASS)).toBe(true);

        vi.advanceTimersByTime(1000);
        expect(card.classList.contains(ERROR_CLASS)).toBe(true);

        vi.advanceTimersByTime(1000);
        expect(card.classList.contains(ERROR_CLASS)).toBe(false);
    });
});

// ───────────────────────────────────────────────────────────────────────────────
// per-订阅在途状态
//
// 旧实现的转圈只活在**那个被点的按钮**上：`renderConfigs()` 一重建列表就没了（而下载还在跑），
// `finally` 里那句 `classList.remove` 甚至作用在一个已脱离文档的节点上。就算放开并发，那样的 UI
// 也表达不出「多条同时在更新」。这一组用例钉住的就是「状态在模块级、渲染时派生」。
// ───────────────────────────────────────────────────────────────────────────────

describe('subscription in-flight state', () => {
    beforeEach(() => {
        document.body.innerHTML = '';
    });

    afterEach(() => {
        setSubscriptionUpdating('a.yaml', false);
        setSubscriptionUpdating('b.yaml', false);
        setSubscriptionUpdating('linked.yaml', false);
        document.body.innerHTML = '';
    });

    it('置位后立刻反映到已渲染的卡片上（不必等一次整表重渲染）', () => {
        const { icon } = makeCardWithUpdateBtn('a.yaml');
        expect(icon.classList.contains('animate-spin')).toBe(false);

        setSubscriptionUpdating('a.yaml', true);
        expect(icon.classList.contains('animate-spin')).toBe(true);
        expect(isSubscriptionUpdating('a.yaml')).toBe(true);

        setSubscriptionUpdating('a.yaml', false);
        expect(icon.classList.contains('animate-spin')).toBe(false);
    });

    it('**转圈必须跨 renderConfigs() 存活** —— 这是这条改动的全部理由', () => {
        const first = makeCardWithUpdateBtn('linked.yaml');
        setSubscriptionUpdating('linked.yaml', true);
        expect(first.icon.classList.contains('animate-spin')).toBe(true);

        // 模拟 renderConfigs()：整张卡片被换成新节点。
        first.card.remove();
        const replacement = makeCardWithUpdateBtn('linked.yaml');
        expect(replacement.icon.classList.contains('animate-spin')).toBe(false); // 新节点是干净的
        applySubscriptionUpdateFeedback(replacement.card, 'linked.yaml');

        expect(
            replacement.icon.classList.contains('animate-spin'),
            '重渲染后转圈丢了 —— 状态又退回 DOM 里了',
        ).toBe(true);
    });

    it('多条订阅可以同时处于在途（并发的 UI 前置条件）', () => {
        const a = makeCardWithUpdateBtn('a.yaml');
        const b = makeCardWithUpdateBtn('b.yaml');

        setSubscriptionUpdating('a.yaml', true);
        setSubscriptionUpdating('b.yaml', true);
        expect(a.icon.classList.contains('animate-spin')).toBe(true);
        expect(b.icon.classList.contains('animate-spin')).toBe(true);

        // 一条结束不影响另一条。
        setSubscriptionUpdating('a.yaml', false);
        expect(a.icon.classList.contains('animate-spin')).toBe(false);
        expect(b.icon.classList.contains('animate-spin')).toBe(true);
    });

    it('key 与结果反馈同一套归一化（大小写 / 空白 / .yaml 后缀差异不得分裂状态）', () => {
        const { icon } = makeCardWithUpdateBtn('a.yaml');
        setSubscriptionUpdating('  A.YAML  ', true);
        expect(icon.classList.contains('animate-spin')).toBe(true);
        expect(isSubscriptionUpdating('a.yaml')).toBe(true);
        setSubscriptionUpdating('a.yaml', false);
    });

    it('在途与 2 秒结果反馈互不干扰（两套寿命规则）', () => {
        vi.useFakeTimers();
        try {
            const { card, icon } = makeCardWithUpdateBtn('a.yaml');
            setSubscriptionUpdating('a.yaml', true);
            showSubscriptionUpdateFeedback('a.yaml', 'success');

            // 结果反馈 2 秒后自己消失，**在途不受影响**（它的寿命是「直到更新结束」）。
            vi.advanceTimersByTime(2000);
            expect(card.classList.contains(SUCCESS_CLASS)).toBe(false);
            expect(icon.classList.contains('animate-spin')).toBe(true);

            setSubscriptionUpdating('a.yaml', false);
            expect(icon.classList.contains('animate-spin')).toBe(false);
        } finally {
            vi.runOnlyPendingTimers();
            vi.useRealTimers();
        }
    });
});
