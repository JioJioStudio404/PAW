/**
 * 链在跑时,界面上那几处**不许说谎**。
 *
 * 两条缺陷、一个共同形状:**「不知道」被渲染成了一个具体的、错误的答案。**
 *
 * · **CHAIN-9** —— 控制组的 `now` 被 `stripInternalProxies` 置空(它原本是内部名),
 *   而调用方写的是 `now || 'Direct'` ⇒ 链正承载流量,控制台却说「直连」。
 * · **CHAIN-10** —— `/connections` 从来没有过内部名收口 ⇒ 连接详情把
 *   `__jjp_chain__::… → __jjp_chain_group__::… → JMS` 原样渲染出来。
 *
 * ⭐ 每条判据都配了**反向对照**:修「不许编造 Direct」时,最容易顺手把**真的** Direct
 * 也一起干掉;修「剔除内部名」时,最容易连**非链连接**一起改坏。
 *
 * ⭐⭐ 行为判据(纯函数)与**接线**判据分开写。教训:
 * 「纯函数测试证明的是规则对不对,证明不了规则被接上了」—— 两条腿缺一条,
 * 把生产代码里那一次调用删掉,测试照样全绿。
 */
import { describe, it, expect } from 'vitest';
import { readFileSync } from 'node:fs';
import { join, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';

import { resolveControlGroupMember, classifyNodeLine } from './ui/proxy-groups.js';
import { visibleNames, isInternalName } from './utils/internal-names.js';

const __dir = dirname(fileURLToPath(import.meta.url));
const read = (/** @type {string} */ rel) => readFileSync(join(__dir, rel), 'utf8');

/**
 * 剥掉 `//` 行注释与 `/* *\/` 块注释。
 *
 * ⛔⛔ **不是可选步骤。** 下面的守卫要断言「代码里没有 `now || 'Direct'`」,
 * 而 `ui/proxies.js` 与 `ui/proxy-groups.js` 的注释里**逐字写着那个串**
 * (它们在解释这条缺陷)。本仓被「判据读了散文」绊倒过四次 —— 这是第五次的预防。
 *
 * 行内 `//` 前要求有空白或行首,免得吃掉 `https://`。
 * @param {string} source
 */
function stripComments(source) {
    return source
        .replace(/\/\*[\s\S]*?\*\//g, ' ')
        // ⛔⛔ 必须 `/\r?\n/`,不能 `'\n'`:JS 里 `.` **不匹配 `\r`**(行终止符)——
        // 按 '\n' 切之后每行尾挂着 `\r`,`//.*$` 在每一行都匹配失败 = 剥注释器**整个不起作用**。
        // 本仓大多数文件是 LF,这个写法一直侥幸活着(后来被一个 CRLF 文件当场暴露)。
        .split(/\r?\n/)
        .map((line) => line.replace(/(^|\s)\/\/.*$/, '$1'))
        .join('\n');
}

describe('CHAIN-9 · 空的 now 不许被说成「直连」', () => {
    it('切片是真的 —— 剥注释器本身不能把代码也吃掉', () => {
        // 反空命题:剥过头会让下面每条守卫都变成恒真。
        const stripped = stripComments(read('ui/proxies.js'));
        expect(stripped).toContain('resolveControlGroupMember');
        expect(stripped.length).toBeGreaterThan(read('ui/proxies.js').length * 0.4);
        // 而注释确实被剥掉了(那句解释缺陷的话里有目标串)。
        expect(stripComments("const a = 1; // now || 'Direct'\n")).not.toContain("'Direct'");
        // ⭐ 自检必须**拿 CRLF 去试** —— 只用 `\n` 正是它以前测不出 CRLF 失效的原因。
        expect(stripComments("const a = 1; // now || 'Direct'\r\n")).not.toContain("'Direct'");
    });

    it('an_empty_now_is_never_rendered_as_direct —— 成员不可知时退成组名,不是 Direct', () => {
        const map = { JMS: { now: '', all: ['A'] } };   // 内部名被收口置空之后就长这样
        const r = resolveControlGroupMember('JMS', map, null);
        expect(r.member).toBe('JMS');
        expect(r.member).not.toBe('Direct');
        expect(r.member).not.toBe('DIRECT');
        // ⭐ 而且必须说出「我不知道成员」—— 否则调用方会拿组名去污染「谁是活动节点」。
        expect(r.memberKnown).toBe(false);
    });

    it('a_real_direct_selection_still_says_direct —— 反向对照:真的 DIRECT 必须还说得出来', () => {
        const r = resolveControlGroupMember('JMS', { JMS: { now: 'DIRECT' } }, null);
        expect(r.member).toBe('DIRECT');
        expect(r.memberKnown).toBe(true);
    });

    it('正常选中一个节点时,行为与本轮之前完全一致', () => {
        const r = resolveControlGroupMember('JMS', { JMS: { now: '香港 01' } }, null);
        expect(r).toEqual({ member: '香港 01', memberKnown: true });
    });

    it('表里没有这个组时用兜底;兜底也空则退成组名,仍然不是 Direct', () => {
        expect(resolveControlGroupMember('JMS', {}, '日本 02'))
            .toEqual({ member: '日本 02', memberKnown: true });
        expect(resolveControlGroupMember('JMS', {}, ''))
            .toEqual({ member: 'JMS', memberKnown: false });
    });

    it('⭐ 接线:proxies.js 真的调了它,而不是自己再算一遍', () => {
        const code = stripComments(read('ui/proxies.js'));
        expect(code).toMatch(/resolveControlGroupMember\s*\(/);
        // 单一推导必须跟着「成员可不可知」走 —— 不然「知道组」会被当成「知道节点」。
        // 两态换成四态之后,这个条件从 `memberIsKnown` 变成了状态名;
        // ⭐ 这条判据当场把改动抓出来了(它红了),说明它是承重的。
        expect(code).toMatch(/_activeNodeName\s*=\s*line\.state\s*===\s*'member-known'\s*\?/);
    });

    it('⭐⭐ 守卫:全前端没有任何地方把 `.now` 兜底成 Direct 字面量', () => {
        // 防的是「换个消费者复发」—— CHAIN-9 就是 13 个 `.now` 消费者里唯一编造的那一个。
        const files = ['ui/proxies.js', 'ui/proxy-groups.js',
            'ui/proxy-coordinator.js', 'ui/settings/nodes.js', 'api.js'];
        for (const f of files) {
            const code = stripComments(read(f));
            expect(code, `${f} 把空的 now 兜底成了 Direct`)
                .not.toMatch(/\.now\s*(\|\||\?\?)\s*['"]direct['"]/i);
        }
    });
});

// ─────────────────────────────────────────────────────────────────────────────
//  直连模式下节点行永远停在「加载中…」(**本轮 M0-a 的回归**)
//
//  M0-a 拿掉 `|| 'Direct'` 兜底是对的,但「空」从此有了两种含义,而下游
//  `formatNodeDisplayName` 只认识「还没加载」那一种 ⇒ 占位符变成了稳态。
//
//  ⛔⛔ **修这条最容易的错法就是把 `|| 'Direct'` 加回去 —— 那等于把 M0-a 整个撤销。**
//  所以下面每一条正向判据旁边都钉了反向对照:**链驱动时仍然不许说「直连」**。
// ─────────────────────────────────────────────────────────────────────────────
describe('节点行是四态,不是两态', () => {
    it('直连模式 ⇒ 说得出「直连」,而不是一个永不结束的「加载中」', () => {
        const r = classifyNodeLine('direct', null);
        expect(r.state).toBe('no-control-group');
        expect(r.member).toBe('DIRECT');
        // 大小写不敏感 —— 同概念只留一个判法(结论 J)。
        expect(classifyNodeLine('Direct', null).state).toBe('no-control-group');
    });

    it('⭐⭐ 反向对照:链驱动(成员不可知)**仍然不许**被说成直连', () => {
        // 这正是 M0-a 治的那一条。修 C 时最容易顺手把它一起撤销。
        const chain = classifyNodeLine('rule', { member: '链式代理', memberKnown: false });
        expect(chain.state).toBe('member-unknown');
        expect(chain.member).toBe('链式代理');
        expect(chain.member).not.toBe('DIRECT');
        expect(chain.member).not.toBe('Direct');
    });

    it('⭐ 反向对照:普通选中的节点一个字都不许变', () => {
        expect(classifyNodeLine('rule', { member: '香港 01', memberKnown: true }))
            .toEqual({ state: 'member-known', member: '香港 01' });
        // 全局模式同理 —— 只有 direct 这一档是新增的。
        expect(classifyNodeLine('global', { member: '香港 01', memberKnown: true }).state)
            .toBe('member-known');
    });

    it('连代理组都没解析出来 ⇒ unresolved(核挂了),不是「直连」也不是「加载中」', () => {
        expect(classifyNodeLine('rule', null)).toEqual({ state: 'unresolved', member: '' });
        expect(classifyNodeLine(null, null).state).toBe('unresolved');
    });

    it('⭐ 直连**优先于** unresolved —— 模式是内核自己报的事实,与拉不拉得到代理组无关', () => {
        // 模式是 direct 时流量就是直连,哪怕 `/proxies` 整个失败。
        expect(classifyNodeLine('direct', null).state).toBe('no-control-group');
    });

    it('⭐⭐ 接线:proxies.js 真的把四态接上了,而不是留着旧的两态分支', () => {
        const code = stripComments(read('ui/proxies.js'));
        expect(code).toMatch(/classifyNodeLine\s*\(\s*syncedMode\s*,\s*resolved\s*\)/);
        // 直连那一支必须存在,且必须把「谁是活动节点」置空(知道直连 ≠ 知道节点)。
        const at = code.indexOf("line.state === 'no-control-group'");
        expect(at, '直连分支不在').toBeGreaterThan(-1);
        expect(code.slice(at, at + 400)).toMatch(/_activeNodeName\s*=\s*null/);
        // 旧的两态变量必须已经消失 —— 留着就会有第二条路径。
        expect(code).not.toMatch(/\bmemberIsKnown\b/);
    });

    it('⭐ 直连时控制组那一行要收起 —— 否则会指着一个不承担路由的组说「控制组」', () => {
        const code = stripComments(read('ui/proxies.js'));
        expect(code).toMatch(/line\.state\s*!==\s*'no-control-group'\s*&&\s*uiGroupName/);
    });
});

describe('CHAIN-9 结论 J · 同一个概念只留一个判法', () => {
    it('the_direct_gate_is_case_insensitive —— 大小写不匹配的那个闸已经不在了', () => {
        const code = stripComments(read('ui/proxies.js'));
        // 旧写法:`activeName === 'DIRECT' || activeName === 'REJECT'`(区分大小写),
        // 而同概念的 `isSpecialNode()` 走 toUpperCase ⇒ 对 'Direct' 两个闸判断相反。
        expect(code).not.toMatch(/activeName\s*===\s*['"]DIRECT['"]/);
        expect(code).toMatch(/if\s*\(!activeName\s*\|\|\s*isSpecialNode\(activeName\)\)/);
    });
});

describe('CHAIN-10 · 连接详情不许显示内部名', () => {
    it('a_connection_never_shows_an_internal_name —— 内部名被剔除', () => {
        const raw = ['__jjp_chain__::abc::1', '__jjp_chain_group__::abc', 'JMS'];
        expect(visibleNames(raw)).toEqual(['JMS']);
        for (const name of visibleNames(raw)) expect(isInternalName(name)).toBe(false);
    });

    it('⭐ 反向对照:非链连接是恒等变换,普通场景零回归', () => {
        expect(visibleNames(['香港 01', 'JMS'])).toEqual(['香港 01', 'JMS']);
        expect(visibleNames(['DIRECT'])).toEqual(['DIRECT']);
    });

    it('坏输入不炸', () => {
        expect(visibleNames(undefined)).toEqual([]);
        expect(visibleNames(null)).toEqual([]);
        expect(visibleNames([1, null, 'JMS'])).toEqual(['JMS']);
    });

    it('⭐⭐ 守卫:四个显示面都过收口,一个都不许直读 conn.chains', () => {
        const code = stripComments(read('modules/connections.js'));
        // 反空命题:这一页确实还在显示 chains(否则下面的断言无意义)。
        expect(code).toMatch(/visibleChain\s*\(/);
        expect((code.match(/visibleChain\s*\(/g) || []).length).toBeGreaterThanOrEqual(3);
        // ⛔ 只修「看得见的那一个面」是本条守卫要挡的:节点列 / 整条路径 / 国旗 / 搜索。
        expect(code, '还有地方在直读 conn.chains 做显示').not.toMatch(/\bconn\.chains\b/);
        expect(code, '搜索面还在直读 c.chains').not.toMatch(/\bc\.chains\b/);
    });

    it('⭐⭐ 守卫:收口**不许**下沉到 api.js —— 那会打死链的承载证据', () => {
        // `/connections` 有 5 个消费者,其中两个必须看见内部名:
        // chain-evidence 按 `__jjp_chain_group__::<id>` 精确匹配数「已承载 N 条连接」,
        // proxy-coordinator 的连接预快照要按真实名字决定关哪些。
        // ⇒ 「不给用户看」与「程序不需要」是两件事。
        const api = stripComments(read('api.js'));
        const getConn = /export async function getConnections\(\)[\s\S]*?\n}/.exec(api)?.[0] || '';
        expect(getConn, 'getConnections 的函数体没切到').toContain('/connections');
        expect(getConn, '收口下沉到 API 层会让链的承载证据永远是 0')
            .not.toMatch(/visibleNames|isInternalName|stripInternal/);
        // 正面:证据侧确实还在按内部名匹配。
        expect(stripComments(read('utils/chain-evidence.js'))).toMatch(/chainGroup/);
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  链自己那个组不能显示成一个「空组」
// ═══════════════════════════════════════════════════════════════════════════════
//
// 链的可见组只有一个成员,而那个成员是内部名 ⇒ `stripInternalProxies` 剥完之后
// 它的 `all` 与 `now` **双双为空**。代理页上就是一个既没有节点、也没有选中项的组 ——
// 而它恰恰是 `MATCH` 指着的、正在承载全部流量的那一个。
//
// ⛔ 这个信息**只有剥的那一刻知道**:剥完就再也推不出来了(空组也可能是订阅里一个真的空组)。
// 所以判据钉两件事:剥的时候打了标 · 界面真的读了这个标。

describe('链驱动的组要有说明', () => {
    const __dir = dirname(fileURLToPath(import.meta.url));

    it('stripInternalProxies 在剥掉内部成员之前打标', () => {
        const api = readFileSync(join(__dir, 'api.js'), 'utf8');
        // 结构判据:`hadInternal` 必须在 `filter` **之前**算出来 —— 之后算永远是 false。
        const strip = api.slice(api.indexOf('function stripInternalProxies'), api.indexOf('export async function getProxies'));
        const markAt = strip.indexOf('hadInternal');
        const filterAt = strip.indexOf('group.all = group.all.filter');
        expect(markAt).toBeGreaterThan(-1);
        expect(filterAt).toBeGreaterThan(-1);
        expect(markAt, '打标必须在 filter 之前 —— 之后算恒为 false').toBeLessThan(filterAt);
        expect(strip).toMatch(/chainDriven\s*=\s*true/);
    });

    it('代理页读这个标并给出说明', () => {
        const page = readFileSync(join(__dir, 'ui', 'proxies.js'), 'utf8');
        expect(page).toMatch(/\.chainDriven/);
        expect(page).toMatch(/groupChainDriven/);
    });
});
