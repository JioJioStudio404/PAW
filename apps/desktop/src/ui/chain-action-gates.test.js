// ===========================================================================
// chain-action-gates.test.js — 三个动作按钮的启用表
// ===========================================================================
//
// ⛔⛔ 这一组判据里**最重要的不是「该禁用的禁用了」,是「不该禁用的没被禁用」**。
// 页面里原本写着一条明确的旧约:
//
//   > 停止/清除 are NEVER gated: needs_reconcile / runtime_unknown are exactly the
//   > states a user has to be able to escape from.
//
// 把逃生口关掉,用户就被困死在一个说不清的状态里 —— 那比「按钮全程可点」严重得多。
// 所以每一条「禁用」判据旁边都钉了对应的「必须可用」反向对照。
// ===========================================================================
import { describe, it, expect } from 'vitest';
import { readFileSync } from 'node:fs';
import { join, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';

import { chainActionGates, REPORTED_OFF, UNCERTAIN } from './chain-action-gates.js';

const __dir = dirname(fileURLToPath(import.meta.url));

/** 默认是「一条链都没配过」的干净状态。 */
const base = {
    connected: false, reported: REPORTED_OFF, desired: 'disabled',
    blocked: true, hasAnyEndpoint: false, failed: false,
};
/** @param {Partial<typeof base>} patch */
const gates = (patch) => chainActionGates({ ...base, ...patch });

describe('启用矩阵', () => {
    it('空白(没选端点、链没跑)⇒ 三个全禁用', () => {
        expect(gates({})).toEqual({ start: false, stop: false, clear: false, stopIsPrimary: false, clearWillStop: false, clearBlockedByRunning: false });
    });

    it('半选(只选了一端)⇒ 还不能启动、没东西可停,但**可以清**', () => {
        expect(gates({ hasAnyEndpoint: true }))
            .toEqual({ start: false, stop: false, clear: true, stopIsPrimary: false, clearWillStop: false, clearBlockedByRunning: false });
    });

    it('配好未启动 ⇒ 可启动、不可停、可清', () => {
        expect(gates({ blocked: false, hasAnyEndpoint: true }))
            .toEqual({ start: true, stop: false, clear: true, stopIsPrimary: false, clearWillStop: false, clearBlockedByRunning: false });
    });

    // ⚠ 这一格 2026-08-11 改过一次:原本断言「停止/清除**都**可用」。
    // 定案后,「确定在跑」时清除要灰 —— 理由不是安全,是**一个按钮不该有两种语义**
    // (跑着=停止+丢弃,停了=丢弃;那次「链已停却说会先停止链」的文案缺陷就是它的产物)。
    // ⭐ 逃生口没有被动:被灰的只有「确定在跑」这一档,说不准那一整档照常可清(见下面的反向对照)。
    it('⭐ 运行中 ⇒ **启动禁用**、清除也禁用(先停止),只留停止这一个前进动作', () => {
        expect(gates({ connected: true, reported: 'applied', desired: 'enabled', blocked: false, hasAnyEndpoint: true }))
            .toEqual({
                start: false, stop: true, clear: false, stopIsPrimary: true,
                clearWillStop: true, clearBlockedByRunning: true,
            });
    });
});

// ===========================================================================
// 2026-08-11 · ⭐⭐ 停止按钮的**主次**(「链启动以后停止要蓝底白字」)
// ===========================================================================
//
// ⛔ 这不是启用位,是视觉主次位。它跟着**闸**走,不另立一个 `connected` 判据 ——
//    另立就是第二份真相,两处迟早分家(本仓最贵的一类缺陷)。
// ⭐ 教训 30:布尔出参**两个取值都要出现在用例里**,否则「恒真/恒假」看不见。
describe('停止按钮的主次', () => {
    it('⭐ 链跑起来 ⇒ 停止是主动作(启动已禁用,它是唯一的前进动作)', () => {
        expect(gates({
            connected: true, reported: 'applied', desired: 'enabled',
            blocked: false, hasAnyEndpoint: true,
        }).stopIsPrimary).toBe(true);
    });

    it('⭐ 反向:启动还可用时 ⇒ 停止**不**抢主位', () => {
        // 配好未启动:主动作是「启动」。
        expect(gates({ blocked: false, hasAnyEndpoint: true }).stopIsPrimary).toBe(false);
        // 上一次报错:三个都留着,而「启动」是重试路径 ⇒ 它才是主动作。
        expect(gates({ failed: true, blocked: false }).stopIsPrimary).toBe(false);
    });

    it('⛔ 「说不准」的三个状态里,启动是重试路径 ⇒ 停止不得抢主位', () => {
        // ⭐ 这一格是上面那条「跟着闸走」的红利:不用为逃生口单独写一条规则,它自动成立。
        for (const reported of UNCERTAIN) {
            const g = gates({ connected: false, reported, desired: 'disabled', blocked: false, hasAnyEndpoint: true });
            expect(g.start, `${reported} 下不能重试了`).toBe(true);
            expect(g.stopIsPrimary, `${reported} 下停止抢了主位`).toBe(false);
        }
    });

    it('停止本身禁用时,永远不是主动作', () => {
        expect(gates({}).stop).toBe(false);
        expect(gates({}).stopIsPrimary).toBe(false);
    });
});

// ===========================================================================
// ⭐⭐⭐ 闸曾经挂在 `status` 上,而 `status` 记的是**上一次的结局**
// ===========================================================================
describe('权威字段是 desired,不是 status', () => {
    it('⭐⭐⭐ 真机实测的那一格:status=needs_retarget 但盘上 chains=0 ⇒ **停止必须禁用**', () => {
        // 真机 `proxy-chains.json` 实测:
        //   Juliett.yaml  status=needs_retarget  chains=0  enabled=0
        // 盘上一条链都没有 ⇒ 没有任何东西可停。旧判据只看 status ⇒ 停止一直亮着,
        // 而 status **永不被清**(settle_idempotent_disable 明写 Preserve …recovery state)
        // ⇒ 这个订阅上的停止键会永远亮着且永远没用。
        const g = gates({
            connected: false, reported: 'needs_retarget', desired: 'disabled',
            blocked: false, hasAnyEndpoint: true,
        });
        expect(g.stop, 'needs_retarget + 盘上没链 ⇒ 没东西可停').toBe(false);
    });

    it('⭐ 同一个 status,盘上**有**链 ⇒ 停止必须可用(正向对照)', () => {
        // ⛔ 没有这一格,上面那条判据可以靠「把 needs_retarget 一律判死」通过 ——
        // 那会把一条真的装着的链关在里面。
        const g = gates({
            connected: false, reported: 'needs_retarget', desired: 'enabled',
            blocked: false, hasAnyEndpoint: true,
        });
        expect(g.stop, '盘上有链却停不了').toBe(true);
    });

    it('⛔ 判据不许退化成「只看 desired」—— UNCERTAIN 三个状态压过 desired', () => {
        for (const reported of UNCERTAIN) {
            const g = gates({ connected: false, reported, desired: 'disabled', blocked: false });
            expect(g.stop, `${reported} 下把逃生口关了`).toBe(true);
        }
    });

    it('desired 缺失(后端没有这个档案的条目)⇒ 按「没有链」处理', () => {
        expect(gates({ reported: REPORTED_OFF, desired: undefined, hasAnyEndpoint: true }).stop).toBe(false);
    });
});

describe('⛔ 逃生口不许关(反向对照,比上面那组更重要)', () => {
    // ⭐ 这一组从「五个 status」收成了**两类**,判据本身没变松 ——
    //   ① UNCERTAIN 三个状态:说不准,逃生口无条件留着(与 desired 无关);
    //   ② 其余状态:只要盘上**有链**(desired=enabled),就必须能停。
    // ⛔ `needs_retarget + desired=disabled` 被移出「说不准」——理由与正向对照见上一组。
    for (const reported of UNCERTAIN) {
        it(`reported=${reported}(说不准)⇒ 停止与清除**必须**可用,与 desired 无关`, () => {
            const g = gates({ connected: false, reported, desired: 'disabled', blocked: false, hasAnyEndpoint: true });
            expect(g.stop, '把逃生口关了').toBe(true);
            expect(g.clear, '把逃生口关了').toBe(true);
            // ⭐ 而且这些状态下「启动」是重试路径,同样必须留着。
            expect(g.start, `${reported} 下不能重试了`).toBe(true);
        });
    }

    for (const reported of ['applied', 'needs_retarget', 'restored_with_fallback']) {
        it(`reported=${reported} 且盘上有链 ⇒ 停止与清除**必须**可用`, () => {
            const g = gates({ connected: false, reported, desired: 'enabled', blocked: false, hasAnyEndpoint: true });
            expect(g.stop, '把逃生口关了').toBe(true);
            expect(g.clear, '把逃生口关了').toBe(true);
            expect(g.start, `${reported} 下不能重试了`).toBe(true);
        });
    }

    it('⭐ 上一次动作报错 ⇒ 三个都留着(用户必须能重试或退出)', () => {
        const g = gates({ failed: true, blocked: false });
        // ⭐ `clearWillStop` 为假:上一次动作失败**不**代表现在有东西在跑 ——
        // 三个按钮留着是为了让用户能重试/退出,而文案说的是「有没有东西要停」,两件事。
        expect(g).toEqual({
            start: true, stop: true, clear: true, stopIsPrimary: false,
            clearWillStop: false, clearBlockedByRunning: false,
        });
    });

    it('⭐⭐⭐ 链**确定在跑**时不许清除,而「说不准」那一档照常可清', () => {
        const running = {
            connected: true, reported: 'applied', desired: 'enabled',
            blocked: false, hasAnyEndpoint: true, failed: false,
        };
        // ① 确定在跑 ⇒ 灰,且必须说得出**为什么**灰。
        const on = gates(running);
        expect(on.clear, '链在跑时清除仍然可点').toBe(false);
        expect(on.clearBlockedByRunning, '灰了却说不出理由 = 把人关在门外').toBe(true);
        expect(on.stop, '停止必须留着 —— 它是这一格唯一的前进动作').toBe(true);

        // ② ⭐ **中间那一档是本条判据的全部要害**:说不准时**必须**可清
        //    (那正是用户停不掉、却要能清掉的处境)。四个条件各去掉一个,逐一验。
        for (const [label, over] of [
            ['reported=pending', { reported: 'pending' }],
            ['reported=needs_reconcile', { reported: 'needs_reconcile' }],
            ['reported=runtime_unknown', { reported: 'runtime_unknown' }],
            ['上一次动作失败', { failed: true }],
            ['盘上没有 enabled 的链', { desired: '' }],
            ['前端未判定生效', { connected: false }],
        ]) {
            const g = gates({ ...running, ...over });
            expect(g.clear, `${label} 时清除被误伤 —— 逃生口关掉了`).toBe(true);
            expect(g.clearBlockedByRunning, `${label} 不该被判成「确定在跑」`).toBe(false);
        }
    });

    it('⭐ 「确定关着」要三个条件同时成立,少任何一个都不算', () => {
        // ① 前端连着 ⇒ 不算
        expect(gates({ connected: true, reported: REPORTED_OFF, hasAnyEndpoint: true }).stop).toBe(true);
        // ② 后端处于说不准 ⇒ 不算
        expect(gates({ connected: false, reported: 'pending', hasAnyEndpoint: true }).stop).toBe(true);
        // ③ 盘上有链 ⇒ 不算
        expect(gates({ connected: false, reported: REPORTED_OFF, desired: 'enabled', hasAnyEndpoint: true }).stop).toBe(true);
    });

    it('坏输入不炸,且**默认偏向可用**(宁可多给一个可点的按钮,也不要把人关起来)', () => {
        // @ts-expect-error 故意传坏值
        expect(() => chainActionGates(null)).not.toThrow();
        // @ts-expect-error 故意传坏值
        expect(chainActionGates(undefined)).toEqual({
            start: true, stop: false, clear: false, stopIsPrimary: false,
            // ⭐ 坏输入下 `clearBlockedByRunning` 必须为假 —— 否则会挂出一条
            //   「链正在运行」的提示,而我们其实什么都不知道。说不出来就别说。
            clearWillStop: false, clearBlockedByRunning: false,
        });
    });
});

describe('「确定在跑」看运行,不看草稿(N-2)', () => {
    const base = { hasAnyEndpoint: true, blocked: false, desired: 'enabled', reported: 'applied' };

    it('⭐⭐⭐ 链在跑时改了一格端点:清除仍禁用(先停止),启动可用(重新启动应用新端点)', () => {
        const g = chainActionGates({ ...base, connected: false, running: true });
        expect(g.clear, '改一格端点就能清除 —— 那正是 C-H1 最常见的触发').toBe(false);
        expect(g.clearBlockedByRunning).toBe(true);
        expect(g.start, '改了端点必须能重新启动').toBe(true);
        expect(g.stop).toBe(true);
    });

    it('对照:没传 running 时按 connected(老调用方不变)', () => {
        expect(chainActionGates({ ...base, connected: true }).clear).toBe(false);
        expect(chainActionGates({ ...base, connected: false, reported: 'disabled', desired: '' }).clear).toBe(true);
    });

    it('逃生口不变:说不准那一档即使在跑也可清(清除本身会先离开链档案)', () => {
        for (const reported of ['pending', 'needs_reconcile', 'runtime_unknown']) {
            expect(chainActionGates({ ...base, reported, connected: false, running: true }).clear, reported).toBe(true);
        }
    });
});

describe('接线', () => {
    /**
     * ⛔⛔ 剥注释,**不是可选步骤**。下面要断言「旧的单点写法已经消失」,
     * 而删除处的注释**逐字引用了那句旧代码**(留着后人才认得出改了什么)——
     * 该改的是判据,不是注释。本仓被这同一个坑绊倒过五次以上。
     * @param {string} source
     */
    const strip = (source) => source
        .replace(/\/\*[\s\S]*?\*\//g, ' ')
        // ⛔⛔ `/\r?\n/` 而不是 `'\n'`:JS 里 `.` 不匹配 `\r` ⇒ CRLF 文件上整个剥不掉。
        .split(/\r?\n/)
        .map((line) => line.replace(/(^|\s)\/\/.*$/, '$1'))
        .join('\n');
    const raw = readFileSync(join(__dir, 'proxy-chain.js'), 'utf8');
    const page = strip(raw);

    it('切片自检:剥注释器没把代码也吃掉', () => {
        expect(page).toContain('chainActionGates');
        expect(page.length).toBeGreaterThan(raw.length * 0.4);
        expect(strip("const a = 1; // execute.disabled = blockers.items.length\n"))
            .not.toContain('execute.disabled');
    });

    it('⭐⭐ 首帧与刷新路径读的是**同一个**判定源', () => {
        // 「必须同时改两处才生效」是本仓反复付过学费的形状 —— 两处都必须调纯函数。
        // ⭐ 入参也收成了**一处**(`gateInput`)—— 每个调用点都必须经它,
        //   不许再手写一份对象字面量(那正是「读失败被当成确定关着」能漏进来的形状)。
        const calls = page.match(/chainActionGates\(/g) || [];
        const viaInput = page.match(/chainActionGates\(gateInput\(/g) || [];
        expect(viaInput.length, '首帧或刷新路径漏了一处').toBeGreaterThanOrEqual(2);
        expect(viaInput.length, '有调用点绕过了 gateInput,自己拼了入参').toBe(calls.length);
    });

    it('⭐ 三个按钮**都**接上了闸,不是只接了「启动」', () => {
        // 三处都叠上「进行中一律禁用」。
        expect(page).toMatch(/gate\('#pc-execute',\s*gates\.start && !actionInFlight\)/);
        expect(page).toMatch(/gate\('#pc-stop',\s*gates\.stop && !actionInFlight\)/);
        expect(page).toMatch(/gate\('#pc-clear-all',\s*gates\.clear && !actionInFlight\)/);
        // 首帧那三个 attr(...) 同理。
        expect((page.match(/\$\{attr\(gates\.\w+\)\}/g) || []).length).toBe(3);
    });

    it('⭐ 旧的单点写法必须已经消失 —— 留着就是第二条路径', () => {
        expect(page).not.toMatch(/execute\.disabled\s*=\s*blockers\.items\.length/);
        expect(page).not.toMatch(/const\s+executeGate\s*=/);
    });

    it('⭐⭐ 主次也必须**两处**都接 —— 只接首帧的话「启动→停止变蓝」永远等不到', () => {
        // 启动不重建外壳,只走刷新路径 ⇒ 漏了刷新那处,按钮永远停在首帧那个样子,
        // 而单元判据照样全绿(又一次「必须同时改两处才生效」)。
        expect(page, '首帧没接主次').toMatch(/gates\.stopIsPrimary\s*\?\s*' is-primary'/);
        expect(page, '刷新路径没接主次')
            .toMatch(/classList\.toggle\('is-primary',\s*gates\.stopIsPrimary\)/);
        // ⛔ 反向:主次**不许**在页面里自己重算一遍(第二份真相)。
        expect(page, '页面自己判了主次,没走纯函数')
            .not.toMatch(/is-primary[\s\S]{0,80}chainConnected/);
    });

    it('⭐⭐⭐ **每一个**调用点都必须把权威字段 `desired` 喂进去', () => {
        // 纯函数改对了、调用点漏传 ⇒ `desired` 恒为 undefined ⇒ 判据退回旧行为,
        // 而**上面那一整组单元判据照样全绿**。这正是「必须同时改两处才生效」的形状。
        //
        // ⚠ 判据从「必须是 2 处」改成「**必须等于调用点个数**」——
        //   2026-08-11 加「清除」确认文案时出现了第三个调用点,而写死 2 的判据
        //   只会逼下一个人把它改成 3(改判据 = 绕过判据的入口)。
        //   数调用点则**自维护**:再加一处若漏传,它照样红。
        // ⭐ 调用点都经 `gateInput`(上一条钉住),于是「每一处都喂了 desired」
        //   等价于「`gateInput` 喂了 desired」—— 判据跟着结构收成一处,而不是被删掉。
        const callSites = page.match(/chainActionGates\(/g) || [];
        expect(callSites.length, '一个 chainActionGates 调用点都没找到,判据失去目标').toBeGreaterThan(1);
        const start = page.indexOf('function gateInput(');
        expect(start, 'gateInput 不见了 —— 先改这条判据').toBeGreaterThan(0);
        const body = page.slice(start, page.indexOf('\n}\n', start));
        expect(body, 'gateInput 没把权威字段 desired 喂进去').toMatch(/desired:\s*String\([\s\S]{0,80}?\.desired\?\.state/);
        expect(page.match(/desired:\s*String\([\s\S]{0,80}?\.desired\?\.state/g) || [],
            '入参又在别处手写了一份').toHaveLength(1);
    });

    it('⭐⭐ 「清除」的确认文案必须跟着闸走,不许自己重算', () => {
        // 真机:链已停(徽标「未应用」、「停止」是灰的),
        // 弹窗却说「会先停止链」。⇒ 文案必须由 `clearWillStop` 决定。
        // ⭐⭐⭐ **钉的是表达式本身,不是「出现过某个词」。**
        //
        // ⛔ 第一版写的是反向断言「`ClearConfirmBody` 后面 200 字符内不许出现
        //    `chainConnected ?`」—— 而负向对照当场证伪:把 `willStop` 换成 `chainConnected`
        //    时,条件排在文案**前面**,那条正则根本匹配不到 ⇒ 注入了却全绿。
        // ⭐ 这是「判据与注入错开」的又一例,而**正向钉表达式**没有这个洞:
        //    任何替换(`chainConnected` / `true` / 别的判据)都会让它红。
        expect(page, '「清除」文案不是由 `willStop`(=那道闸)分流的').toMatch(
            /message:\s*willStop\s*\?\s*t\('proxyChainClearConfirmBody'\)\s*:\s*t\('proxyChainClearConfirmBodyIdle'\)/,
        );
        expect(page, '文案没接 clearWillStop').toMatch(/chainActionGates\(gateInput\([^)]*\)\)\.clearWillStop;/);
    });

    it('⭐⭐ 灰掉的「清除」必须挂出理由,而且理由要跟着闸走', () => {
        // 只灰不解释 = 把人关在门外。理由位由纯函数给(`clearBlockedByRunning`),
        // ⛔ 不许在页面里自己重算「是不是在跑」(第二份真相)。
        expect(page, 'tooltip 没接 clearBlockedByRunning')
            .toMatch(/gates\.clearBlockedByRunning/);
        expect(page, 'tooltip 文案键没接上')
            .toMatch(/t\('proxyChainClearBlockedByRunning'\)/);
        // ⭐ 不挂的时候必须**清掉**,否则链停下来之后会留一条骗人的悬停提示。
        expect(page, '没有在解除时移除 title').toMatch(/removeAttribute\('title'\)/);
    });
});
