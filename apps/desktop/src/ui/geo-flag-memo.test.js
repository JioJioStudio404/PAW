import { describe, it, expect, beforeEach } from 'vitest';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import process from 'node:process'; // eslint 的 env 不给这个文件全局 process
import { geoMemoGet, geoMemoSet, _resetGeoMemoForTests, GEO_MEMO_TTL_MS } from './geo-flag-memo.js';

// ═══════════════════════════════════════════════════════════════════════════════
//  控制台国旗 ≠ IP 弹窗国旗（收尾 / Docs/客户端/32 流水账）
//
//  症状：控制台节点行挂 🇺🇸，同一时刻点开 IP 信息弹窗显示日本。改过三轮（给
//  控制台补上 server geo 级联、统一「谁是活动节点」+ 探测新鲜度）都没修掉，
//  因为三轮改的都是**级联顺序**，而缺陷在**记忆什么时候作废**：
//
//    1. 启动首次渲染时还没人实测过出口 → 后端只能用**入口地址** geo → us
//    2. 前端把 us 记进一个没有 TTL、全仓没有任何 .clear/.delete 的 Map ← 永久
//    3. 之后 IP 卡/代理页测到真实落地 jp，后端写进 node_exit.json（后端从此答对）
//    4. 控制台每次重渲染都命中第 2 步 ⇒ 永远不再问后端
//
//  两条不变式，缺一条症状就原样复发：
//    ① 猜测档会过期（否则第一个答案永久赢）
//    ② 猜测不能覆盖实测（否则实测之后随便一次渲染又把入口国写回去）
// ═══════════════════════════════════════════════════════════════════════════════

const SERVER = '203.0.113.166';
const T0 = 1_700_000_000_000;

beforeEach(() => {
    _resetGeoMemoForTests();
});

describe('geoMemoGet / geoMemoSet — 未命中与基本读写', () => {
    it('从没写过 → undefined（= 去问后端），不是 null', () => {
        // 这个区分是真的有用：null 表示「问过，没有国家」,不该再问；
        // undefined 表示「没问过」。混成一个会让断网时的一次失败永久锁死不挂旗。
        expect(geoMemoGet(SERVER, T0)).toBeUndefined();
    });

    it('空 server 一律不命中、也写不进去', () => {
        geoMemoSet('', 'jp', true, T0);
        expect(geoMemoGet('', T0)).toBeUndefined();
    });

    it('写猜测 → 读回同一个 code', () => {
        geoMemoSet(SERVER, 'us', false, T0);
        expect(geoMemoGet(SERVER, T0)).toBe('us');
    });

    it('空串 code 归一化成 null（记住「查过，没有国家」）', () => {
        geoMemoSet(SERVER, '', false, T0);
        expect(geoMemoGet(SERVER, T0)).toBeNull();
    });
});

describe('不变式 ① 猜测档会过期 —— 缺了它国旗缺陷原样复发', () => {
    it('TTL 之内命中', () => {
        geoMemoSet(SERVER, 'us', false, T0);
        expect(geoMemoGet(SERVER, T0 + GEO_MEMO_TTL_MS - 1)).toBe('us');
    });

    it('过了 TTL 视为未命中 → 调用方会重新去问后端', () => {
        geoMemoSet(SERVER, 'us', false, T0);
        expect(geoMemoGet(SERVER, T0 + GEO_MEMO_TTL_MS + 1)).toBeUndefined();
    });

    it('null（断网那次）同样会过期，不会把「不挂旗」钉死一辈子', () => {
        geoMemoSet(SERVER, null, false, T0);
        expect(geoMemoGet(SERVER, T0 + 1)).toBeNull();
        expect(geoMemoGet(SERVER, T0 + GEO_MEMO_TTL_MS + 1)).toBeUndefined();
    });

    it('过期条目会被清掉，而不是每次读都重算一遍', () => {
        geoMemoSet(SERVER, 'us', false, T0);
        expect(geoMemoGet(SERVER, T0 + GEO_MEMO_TTL_MS + 1)).toBeUndefined();
        // 已被删除 ⇒ 再读（哪怕把时间调回去）仍然是未命中
        expect(geoMemoGet(SERVER, T0)).toBeUndefined();
    });

    it('实测档不过期 —— 它跟后端 node_exit.json 是同一个事实，30 天才失效', () => {
        geoMemoSet(SERVER, 'jp', true, T0);
        expect(geoMemoGet(SERVER, T0 + GEO_MEMO_TTL_MS * 1000)).toBe('jp');
    });
});

describe('不变式 ② 猜测不能覆盖实测 —— 国旗缺陷的另一半', () => {
    it('实测 jp 之后，一次普通渲染的猜测 us 写不进去', () => {
        geoMemoSet(SERVER, 'jp', true, T0);
        geoMemoSet(SERVER, 'us', false, T0 + 1);
        expect(geoMemoGet(SERVER, T0 + 2)).toBe('jp');
    });

    it('猜测也不能把实测降级成 null（断网的一次查询不该抹掉已知落地国）', () => {
        geoMemoSet(SERVER, 'jp', true, T0);
        geoMemoSet(SERVER, null, false, T0 + 1);
        expect(geoMemoGet(SERVER, T0 + 2)).toBe('jp');
    });

    it('实测可以覆盖猜测 —— 这正是弹窗测到之后控制台该改口的那一步', () => {
        geoMemoSet(SERVER, 'us', false, T0);
        expect(geoMemoGet(SERVER, T0)).toBe('us');
        geoMemoSet(SERVER, 'jp', true, T0 + 1);
        expect(geoMemoGet(SERVER, T0 + 2)).toBe('jp');
    });

    it('实测可以覆盖实测（节点换了落地机房，后一次测量说了算）', () => {
        geoMemoSet(SERVER, 'jp', true, T0);
        geoMemoSet(SERVER, 'sg', true, T0 + 1);
        expect(geoMemoGet(SERVER, T0 + 2)).toBe('sg');
    });

    it('优先级按 server 独立，不会互相串档', () => {
        geoMemoSet(SERVER, 'jp', true, T0);
        geoMemoSet('198.51.100.87', 'us', false, T0);
        expect(geoMemoGet(SERVER, T0)).toBe('jp');
        expect(geoMemoGet('198.51.100.87', T0)).toBe('us');
    });
});

describe('国旗缺陷完整时序回放', () => {
    it('启动猜 us → 弹窗实测 jp → 之后每次渲染都是 jp（旧实现在这里永远是 us）', () => {
        // 1. 首次渲染：没人测过出口，后端只能拿入口地址 geo
        expect(geoMemoGet(SERVER, T0)).toBeUndefined();
        geoMemoSet(SERVER, 'us', false, T0);

        // 2. 用户点开 IP 信息弹窗，经代理实测到真实落地
        geoMemoSet(SERVER, 'jp', true, T0 + 5_000);

        // 3. 之后的每一次重渲染 —— 包括很久以后 —— 都读到实测值
        expect(geoMemoGet(SERVER, T0 + 5_001)).toBe('jp');
        expect(geoMemoGet(SERVER, T0 + GEO_MEMO_TTL_MS * 10)).toBe('jp');

        // 4. 期间任何一次「按入口地址又猜了一遍」都改不动它
        geoMemoSet(SERVER, 'us', false, T0 + GEO_MEMO_TTL_MS * 10);
        expect(geoMemoGet(SERVER, T0 + GEO_MEMO_TTL_MS * 10)).toBe('jp');
    });
});

// ── 源码级守卫 ──────────────────────────────────────────────────────────────
// 这是一个**判断**缺陷：把裸 Map 加回去照样编译、照样过 lint、行为测试也全绿。
// 只有扫源码能拦。整文件断言（不切片）—— 切片的边界会悄悄漂移，让守卫变成空转。

/**
 * 长度保持、识别字符串的注释消隐器。
 * 必需而非可选：本仓订正缺陷的正确写法就是在注释里**引用旧代码**，朴素子串扫描会被它骗过
 * （同一形状已在本仓出现四次）。
 * @param {string} s
 */
function blankComments(s) {
    let out = '';
    let i = 0;
    /** @type {null|'line'|'block'|'"'|"'"|'`'} */
    let state = null;
    while (i < s.length) {
        const c = s[i];
        const c2 = s[i + 1];
        if (state === null) {
            if (c === '/' && c2 === '/') { state = 'line'; out += '  '; i += 2; continue; }
            if (c === '/' && c2 === '*') { state = 'block'; out += '  '; i += 2; continue; }
            if (c === '"' || c === "'" || c === '`') { state = /** @type {any} */ (c); out += c; i++; continue; }
            out += c; i++; continue;
        }
        if (state === 'line') {
            if (c === '\n') { state = null; out += c; i++; continue; }
            out += ' '; i++; continue;
        }
        if (state === 'block') {
            if (c === '*' && c2 === '/') { state = null; out += '  '; i += 2; continue; }
            out += (c === '\n' ? c : ' '); i++; continue;
        }
        if (c === '\\') { out += s.slice(i, i + 2); i += 2; continue; }
        if (c === state) state = null;
        out += c; i++;
    }
    return out;
}

describe('源码守卫：国旗记忆只有一处，且不可绕过', () => {
    const read = (/** @type {string[]} */ ...p) => readFileSync(join(process.cwd(), 'src', ...p), 'utf8');
    const rawProxies = read('ui', 'proxies.js');
    const proxies = blankComments(rawProxies);
    const rawMemo = read('ui', 'geo-flag-memo.js');
    const memo = blankComments(rawMemo);

    it('守卫读的是它以为的那个文件，且消隐器真的在工作', () => {
        // 缺了这一条，路径写错或消隐器坏掉都会让下面每一条**空转变绿**
        // （[[negative-verification-discipline]]：全绿有两种可能，另一种是根本没在验）。
        expect(rawProxies).toContain('function resolveNodeLineFlag');
        expect(proxies).toContain('function resolveNodeLineFlag');
        expect(rawProxies).toContain('永不失效');          // 只出现在注释里
        expect(proxies).not.toContain('永不失效');         // …已被消隐
        expect(proxies.length).toBe(rawProxies.length);   // 长度保持
        expect(memo).toContain('export function geoMemoSet');
    });

    it('proxies.js 不再自己持有那个 Map', () => {
        expect(proxies).not.toContain('_geoFlagCache');
    });

    it('记忆模块不导出 Map 本身 —— 外部拿不到就写不出「直接 .set 一个不该赢的值」', () => {
        expect(memo).not.toMatch(/export\s+(const|let)\s+_memo/);
        const exported = [...memo.matchAll(/export\s+(?:function|const|let)\s+(\w+)/g)].map((m) => m[1]);
        expect(exported.sort()).toEqual(['GEO_MEMO_TTL_MS', '_resetGeoMemoForTests', 'geoMemoGet', 'geoMemoSet']);
    });

    it('proxies.js 只经 geoMemoGet/geoMemoSet 访问记忆', () => {
        // `_memo` 是模块私有名；它出现在 proxies.js 里就说明有人把实现抄了过去。
        expect(proxies).not.toContain('_memo');
        expect(proxies).toContain('geoMemoGet(');
        expect(proxies).toContain('geoMemoSet(');
    });

    it('TTL 常量只有一处定义，proxies.js 里没有第二份 TTL 算术', () => {
        expect(proxies).not.toContain('GEO_MEMO_TTL_MS');
        // 消隐注释后只剩两处代码引用：`export const` 声明 + geoMemoGet 里那次比较。
        // 出现第三处 = 有人又内联了一遍 TTL 算术（就是这个形状：规则分了两份）。
        expect((memo.match(/GEO_MEMO_TTL_MS/g) || []).length).toBe(2);
    });

    it('IP 信息卡广播实测结果，而不是自己判定活动节点', () => {
        const card = blankComments(read('ui', 'ip-info-card.js'));
        expect(card).toContain('Events.EXIT_GEO_MEASURED');
        // 第二处「谁是活动节点」的推导正是之前的缺陷；卡片里不该出现任何这类字样。
        expect(card).not.toContain('_activeNodeName');
    });
});
