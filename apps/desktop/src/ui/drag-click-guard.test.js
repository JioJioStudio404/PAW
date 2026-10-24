// @ts-check
/**
 * 拖拽 / 点击 消歧状态机的验收。
 *
 * 时间由测试注入：`schedule` 收集成一个队列，`flush()` 显式跑「下一事件循环」。
 * 这样每条断言都是确定性的 —— 用真实 `setTimeout` 会把「兜底有没有跑」变成竞态，而这个
 * 状态机的全部意义正在于兜底一定会跑。
 */
import { describe, it, expect, vi } from 'vitest';
import { createDragClickGuard } from './drag-click-guard.js';

/** 建一个受控时钟的守卫。 */
function makeGuard() {
    /** @type {Map<number, () => void>} */
    const pending = new Map();
    let nextHandle = 1;
    const logs = [];
    const guard = createDragClickGuard({
        schedule: (fn) => {
            const handle = nextHandle++;
            pending.set(handle, fn);
            return handle;
        },
        cancel: (handle) => { pending.delete(handle); },
        log: (message) => logs.push(message),
    });
    /** 跑完当前排到的所有兜底 —— 即「下一个事件循环」。 */
    const flush = () => {
        const due = [...pending.values()];
        pending.clear();
        for (const fn of due) fn();
    };
    return { guard, flush, logs, pendingCount: () => pending.size };
}

describe('正常点击', () => {
    it('没有拖拽时点击直接放行', () => {
        const { guard } = makeGuard();
        expect(guard.shouldSwallowClick()).toBe(false);
    });

    it('放行时不写日志 —— 日志只用于解释「为什么没反应」', () => {
        const { guard, logs } = makeGuard();
        guard.shouldSwallowClick();
        expect(logs).toEqual([]);
    });
});

describe('拖拽与合成点击', () => {
    it('拖拽进行中的点击一律不放行', () => {
        const { guard } = makeGuard();
        guard.onDragStart();
        expect(guard.shouldSwallowClick()).toBe(true);
    });

    it('短拖拽结束后的合成 click 被吞', () => {
        const { guard } = makeGuard();
        guard.onDragStart();
        guard.onDragEnd();
        expect(guard.shouldSwallowClick()).toBe(true);
    });

    it('⭐ 长于 300ms 的拖拽同样被吞 —— 这正是「300ms 时间戳」方案会漏掉的情形', () => {
        const { guard } = makeGuard();
        guard.onDragStart();
        // 拖了很久（本状态机不看时长，只看「有没有欠一次抑制」）
        guard.onDragEnd();
        expect(guard.shouldSwallowClick()).toBe(true);
    });

    it('只吞一次 —— 紧接着的第二次点击必须能切换', () => {
        const { guard } = makeGuard();
        guard.onDragStart();
        guard.onDragEnd();
        expect(guard.shouldSwallowClick()).toBe(true);
        expect(guard.shouldSwallowClick()).toBe(false);
    });

    it('拖拽结束后若没有合成 click，下一事件循环之后的真实点击不被吞', () => {
        const { guard, flush } = makeGuard();
        guard.onDragStart();
        guard.onDragEnd();
        flush();
        expect(guard.shouldSwallowClick()).toBe(false);
    });

    it('吞掉一次后不留悬挂的兜底定时器', () => {
        const { guard, pendingCount } = makeGuard();
        guard.onDragStart();
        guard.onDragEnd();
        guard.shouldSwallowClick();
        expect(pendingCount()).toBe(0);
    });
});

describe('拖拽中被 destroy —— 旧实现在这里永久锁死', () => {
    it('destroy 之后不会永久吞点击', () => {
        const { guard, flush } = makeGuard();
        guard.onDragStart();
        guard.onTeardown();            // renderConfigs() → destroySubSortables()，无 onEnd
        expect(guard.peek().dragInProgress).toBe(false);
        flush();
        expect(guard.shouldSwallowClick()).toBe(false);
    });

    it('destroy 仍然吞掉紧随其后的那一次合成 click', () => {
        const { guard } = makeGuard();
        guard.onDragStart();
        guard.onTeardown();
        expect(guard.shouldSwallowClick()).toBe(true);
    });

    it('⛔ 非拖拽期的 destroy 不得武装抑制 —— 否则每次重渲染都吃掉一次真实点击', () => {
        const { guard } = makeGuard();
        // renderConfigs() 每次都会 destroy，绝大多数时候并没有人在拖。
        guard.onTeardown();
        expect(guard.peek().suppressNextClick).toBe(false);
        expect(guard.shouldSwallowClick()).toBe(false);
    });

    it('反复 destroy 不会累积状态', () => {
        const { guard, flush } = makeGuard();
        for (let i = 0; i < 5; i++) guard.onTeardown();
        flush();
        expect(guard.shouldSwallowClick()).toBe(false);
    });
});

describe('窗口失焦 / 页面隐藏', () => {
    it('失焦会清掉拖拽中状态，回来后的真实点击能切换', () => {
        const { guard } = makeGuard();
        guard.onDragStart();
        guard.onWindowInactive();      // 窗口外松手 / Alt-Tab / 最小化
        expect(guard.shouldSwallowClick()).toBe(false);
    });

    it('失焦也会清掉待抑制 —— 回来后的点击是真实意图，不是合成 click', () => {
        const { guard } = makeGuard();
        guard.onDragStart();
        guard.onDragEnd();
        guard.onWindowInactive();
        expect(guard.shouldSwallowClick()).toBe(false);
    });

    it('失焦后不留悬挂兜底', () => {
        const { guard, pendingCount } = makeGuard();
        guard.onDragStart();
        guard.onDragEnd();
        guard.onWindowInactive();
        expect(pendingCount()).toBe(0);
    });
});

describe('重新初始化不继承旧状态', () => {
    it('新一轮 onDragStart 作废上一轮欠下的抑制', () => {
        const { guard, flush } = makeGuard();
        guard.onDragStart();
        guard.onDragEnd();             // 欠一次抑制
        guard.onDragStart();           // 新一轮拖拽开始
        guard.onDragEnd();
        // 上一轮的兜底若还挂着，会在这里把本轮的抑制提前清掉。
        expect(guard.shouldSwallowClick()).toBe(true);
        flush();
        expect(guard.shouldSwallowClick()).toBe(false);
    });

    it('两个守卫实例彼此独立 —— 状态不是模块级的', () => {
        const a = makeGuard();
        const b = makeGuard();
        a.guard.onDragStart();
        expect(a.guard.shouldSwallowClick()).toBe(true);
        expect(b.guard.shouldSwallowClick()).toBe(false);
    });
});

describe('诊断日志（拒绝点击必须留痕）', () => {
    it('拖拽中拒绝有日志', () => {
        const { guard, logs } = makeGuard();
        guard.onDragStart();
        guard.shouldSwallowClick();
        expect(logs).toHaveLength(1);
        expect(logs[0]).toMatch(/drag in progress/);
    });

    it('吞掉合成 click 有日志', () => {
        const { guard, logs } = makeGuard();
        guard.onDragStart();
        guard.onDragEnd();
        guard.shouldSwallowClick();
        expect(logs).toHaveLength(1);
        expect(logs[0]).toMatch(/synthesized/);
    });

    it('⭐ 已知失效方向：延迟到兜底之后的合成 click 会漏过 —— 明确登记，不靠扩大窗口掩盖', () => {
        const { guard, flush } = makeGuard();
        guard.onDragStart();
        guard.onDragEnd();
        flush();                       // 兜底先跑了（WebView 调度异常）
        // 合成 click 迟到 → 漏吞一次。这是**有意选择的失效方向**：
        // 宁可极低概率误切换一次，也不允许状态无限存活、永久吞掉此后所有真实点击。
        expect(guard.shouldSwallowClick()).toBe(false);
    });
});

describe('默认依赖（不注入时用真实定时器）', () => {
    it('默认 schedule/cancel 可用，且默认不打日志', async () => {
        vi.useFakeTimers();
        try {
            const guard = createDragClickGuard();
            guard.onDragStart();
            guard.onDragEnd();
            expect(guard.peek().suppressNextClick).toBe(true);
            vi.advanceTimersByTime(1);
            expect(guard.peek().suppressNextClick).toBe(false);
        } finally {
            vi.useRealTimers();
        }
    });
});
