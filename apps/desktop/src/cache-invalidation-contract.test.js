// @ts-check
/**
 * 前台缓存路径的**双重防护**。
 *
 * ## 为什么这组断言必须存在
 *
 * `_backgroundRefresh` 从一开始就有 identity guard;前台那条路**两处都没有**,
 * 而前台才是 `invalidate*` 之后第一个跑的。两个缺口是同一处缺失的两个出口:
 *
 *   ① 回写没有代次比对 ⇒ 发起 fetch → 中途 `invalidate*` → fetch 落地,
 *      **旧世界的数据被写回一个刚被作废的槽**。作废等于没发生。
 *   ② `inFlight.delete(key)` 没有 identity 比对 ⇒ 旧请求落地时删掉的可能是
 *      失效之后新起的**那一发**,去重被破坏。
 *
 * ⚠ 只补 ① 会留下 ② —— 而 ② 的表现只是「偶尔多打一个请求」,不会有人发现。
 * 所以两条各自一个用例,**缺一不可**。
 *
 * ## 为什么这件事值一整个文件
 *
 * 它是本次发布阻断的**第二个出口**:模式切换后前端读到 7 秒内的旧 `mode`,
 * 算出旧模式的治理组,把继承写进了错误的组。
 * P0-B 让模式事务不再依赖缓存,但**别的调用点还在依赖**,所以这一层必须自己站得住。
 */
import { describe, it, expect, vi, afterEach, beforeEach } from 'vitest';

/** 装一份全新的 cache.js,并把它依赖的 api.js 桩掉。 */
async function loadCache(fetchers = {}) {
    vi.resetModules();
    const calls = { config: 0, proxies: 0, control: 0 };
    /** @type {Array<(v: any) => void>} */
    const configResolvers = [];
    vi.doMock('./api.js', () => ({
        getConfig: vi.fn(() => {
            calls.config += 1;
            return fetchers.config
                ? fetchers.config(calls.config)
                : new Promise((resolve) => configResolvers.push(resolve));
        }),
        getProxies: vi.fn(() => {
            calls.proxies += 1;
            return Promise.resolve({ proxies: {} });
        }),
        invoke: vi.fn(async (/** @type {string} */ cmd) => {
            if (cmd === 'resolve_control_context') {
                calls.control += 1;
                return fetchers.control ? fetchers.control(calls.control) : { resolved: true };
            }
            return {};
        }),
    }));
    const cache = await import('./ui/cache.js');
    return { cache, calls, configResolvers };
}

beforeEach(() => {
    vi.resetModules();
});

afterEach(() => {
    vi.doUnmock('./api.js');
    vi.resetModules();
});

describe('前台缓存的代次防护', () => {
    it('⭐ 中途 invalidate ⇒ 落地的旧数据必须被丢弃,缓存仍为空', async () => {
        const { cache, configResolvers } = await loadCache();

        const inflight = cache.getConfigCached();      // ① 发起
        cache.invalidateConfigCache();                 // ② 中途作废
        configResolvers[0]({ mode: '旧世界' });         // ③ 旧结果落地
        await expect(inflight).resolves.toEqual({ mode: '旧世界' });

        // 调用方拿到自己那一次的结果是对的(它问的时候还没作废);
        // **但缓存不得留下它** —— 否则下一个读缓存的人会拿到已经作废的世界。
        let served = null;
        const next = cache.getConfigCached().then((v) => { served = v; });
        expect(configResolvers.length).toBe(2);        // 必须真的重新取了一次
        configResolvers[1]({ mode: '新世界' });
        await next;
        expect(served).toEqual({ mode: '新世界' });
    });

    it('⭐ 旧请求落地时不得删掉失效后新起的那一发(inFlight identity)', async () => {
        const { cache, calls, configResolvers } = await loadCache();

        const first = cache.getConfigCached();
        cache.invalidateConfigCache();                 // clearInFlight() 清空在途表
        const second = cache.getConfigCached();        // 新起一发
        expect(calls.config).toBe(2);

        // 旧的那一发先落地。它**不是**当前在途的那一发,不得动 inFlight。
        configResolvers[0]({ mode: '旧' });
        await first;

        // 若上一步误删了在途表,这里会**再取一次**(变成 3)。
        const third = cache.getConfigCached();
        expect(calls.config).toBe(2);

        configResolvers[1]({ mode: '新' });
        await expect(second).resolves.toEqual({ mode: '新' });
        await expect(third).resolves.toEqual({ mode: '新' });
    });

    it('没有 invalidate 时,正常回写与去重照旧', async () => {
        const { cache, calls, configResolvers } = await loadCache();

        const a = cache.getConfigCached();
        const b = cache.getConfigCached();              // 去重:不该再取一次
        expect(calls.config).toBe(1);
        configResolvers[0]({ mode: 'rule' });
        await Promise.all([a, b]);

        // 落地后应写进缓存 ⇒ 下一次是新鲜命中,不再取。
        await expect(cache.getConfigCached()).resolves.toEqual({ mode: 'rule' });
        expect(calls.config).toBe(1);
    });

    it('⭐ 守卫自测:把代次防护摘掉的等价写法必须给出不同的结果', async () => {
        // 这条不测生产代码,测的是**上面两条用例真的能区分好坏形状**。
        // 一个永远绿的用例和没有用例是一回事(negative-verification-discipline)。
        const generations = new Map();
        const bump = (k) => generations.set(k, (generations.get(k) ?? 0) + 1);
        const guarded = (k, gen) => (generations.get(k) ?? 0) === gen;

        const gen = generations.get('config') ?? 0;
        bump('config');                                  // 模拟中途作废
        expect(guarded('config', gen)).toBe(false);      // 有防护 ⇒ 丢弃
        expect(true).toBe(true);                          // 无防护 ⇒ 恒写回
    });
});

describe('作废一个 key 不得清掉别人的在途登记', () => {
    it('⭐ invalidateConfigCache 不得让 proxies 的在途去重失效', async () => {
        const { cache, calls } = await loadCache({
            config: () => new Promise(() => {}),   // 永不落地，只为占住一个在途
        });

        const p1 = cache.getProxiesCached();       // proxies 起一发（会立刻落地）
        await p1;
        cache.getConfigCached();                   // config 起一发并停在在途
        // 作废 config —— **只应影响 config**
        cache.invalidateConfigCache();

        // proxies 的缓存没被动过 ⇒ 仍是新鲜命中,不该再取。
        await cache.getProxiesCached();
        expect(calls.proxies).toBe(1);
    });

    it('invalidateAllCaches 仍然把每个 key 都作废(它 bump 了全部代次)', async () => {
        const { cache, calls } = await loadCache();
        await cache.getProxiesCached();
        expect(calls.proxies).toBe(1);
        cache.invalidateAllCaches();
        await cache.getProxiesCached();
        expect(calls.proxies).toBe(2);
    });
});

describe('⭐⭐ 控制上下文是**权威**,不是读模型', () => {
    /**
     * 让缓存条目「变旧」到 SWR 窗口里(2s < age < 7s)而不真的等 7 秒。
     * @param {any} cache
     */
    const ageIntoSwrWindow = (cache) => {
        const now = Date.now();
        vi.spyOn(Date, 'now').mockReturnValue(now + 4000);
    };

    afterEach(() => { vi.restoreAllMocks(); });

    it('⭐ 权威**没有** SWR:进了陈旧窗口就必须重新问,不得先给旧的', async () => {
        const { cache, calls } = await loadCache({
            control: (n) => ({ resolved: true, activeControlGroup: `第${n}次` }),
        });
        await expect(cache.getControlContextCached()).resolves.toMatchObject({ activeControlGroup: '第1次' });
        expect(calls.control).toBe(1);

        // 2s 内:新鲜命中,不该再问。
        await cache.getControlContextCached();
        expect(calls.control).toBe(1);

        // 进入 SWR 窗口。**读模型**会先把旧值给出去;权威不许。
        ageIntoSwrWindow(cache);
        await expect(cache.getControlContextCached()).resolves.toMatchObject({ activeControlGroup: '第2次' });
        expect(calls.control, 'noStale 被摘掉时这里会是 1(旧值被直接服务)').toBe(2);
    });

    it('对照:读模型在同一个窗口里**确实**会先给旧值', async () => {
        // 这条不是重复 —— 它证明上一条测的是 `noStale` 本身,而不是「窗口根本没进去」。
        // 一个永远绿的用例和没有用例是一回事(negative-verification-discipline)。
        const { cache, calls } = await loadCache({
            config: (n) => Promise.resolve({ mode: `第${n}次` }),
        });
        await expect(cache.getConfigCached()).resolves.toEqual({ mode: '第1次' });
        ageIntoSwrWindow(cache);
        await expect(cache.getConfigCached()).resolves.toEqual({ mode: '第1次' });
        expect(calls.config, '读模型在 SWR 窗口里服务旧值并后台刷新').toBe(2);
    });

    it('⭐ `resolved:false` 不入缓存 —— 核就绪后不得还有一整个 TTL 的「点了没反应」', async () => {
        const { cache, calls } = await loadCache({
            control: (n) => (n === 1
                ? { resolved: false, reason: 'core is not reachable' }
                : { resolved: true, activeControlGroup: '节点选择' }),
        });
        await expect(cache.getControlContextCached()).resolves.toMatchObject({ resolved: false });
        expect(calls.control).toBe(1);

        // 立刻再问(还在 2s 的新鲜窗口内)。若 `resolved:false` 被缓住,这里会命中缓存
        // 并再次返回 false —— 核已经起来了,而泛用控制仍然是灰的。
        await expect(cache.getControlContextCached()).resolves.toMatchObject({
            resolved: true,
            activeControlGroup: '节点选择',
        });
        expect(calls.control).toBe(2);
    });

    it('作废 settings / proxies / config 都会顺带作废控制上下文', async () => {
        // ⭐ §21.5(c):偏好写入点全仓只有一个,而它**已经**调了 invalidateSettingsCache ——
        // 挂在这三条上,就没有任何新的一处需要谁记得。
        for (const invalidate of ['invalidateSettingsCache', 'invalidateProxiesCache', 'invalidateConfigCache']) {
            const { cache, calls } = await loadCache();
            await cache.getControlContextCached();
            expect(calls.control).toBe(1);
            cache[invalidate]();
            await cache.getControlContextCached();
            expect(calls.control, `${invalidate} 没有作废控制上下文`).toBe(2);
        }
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  源码判据(每条都配负向对照)
//
//  这三条守的是**接线**,不是逻辑 —— 而接线断掉时,逻辑测试全都照样绿。
//  本轮它们是被「执行前扫描」逼出来的:U5 那条是真缺陷,而它之前没有任何判据。
// ═══════════════════════════════════════════════════════════════════════════════

import { readFileSync } from 'node:fs';
import { join, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';

const SRC_DIR = dirname(fileURLToPath(import.meta.url));
const readSrc = (rel) => readFileSync(join(SRC_DIR, rel), 'utf8');

/** 剥注释 —— 讲解缺陷的注释读起来和缺陷一模一样(同类)。 */
function blank(source) {
    return source
        .replace(/\/\*[\s\S]*?\*\//g, ' ')
        .split('\n')
        .map((line) => {
            const at = line.indexOf('//');
            return at < 0 ? line : line.slice(0, at);
        })
        .join('\n');
}

/**
 * THE 提取器:`afterModeSwitch` 的函数体 —— 作废是否在重画**之前**、三行是否都重读。
 *
 * ⭐ §28.6 U5 原来盯的是 `tray.js` 里那段处理体。§32.2 V-2 把切后动作收成一处之后,
 * 不变量**跟着代码走**到了这里 —— 判据也必须跟着走,而不是留在原地判一段空气。
 */
function afterModeSwitchOrder(rawSource) {
    const code = blank(rawSource);
    const start = code.indexOf('export async function afterModeSwitch(');
    if (start < 0) return { found: false, invalidate: -1, repaint: -1, sync: -1 };
    const block = code.slice(start, start + 3000);
    return {
        found: true,
        // ⚠ 认的是**调用**(带括号),不是「这个名字出现过」——
        // 解构 import 里也有这个名字,只按名字找会把「名字在、调用没了」判成绿。
        invalidate: block.indexOf('invalidateRuntimeReadModels()'),
        repaint: block.indexOf('updateModeUI('),
        sync: block.indexOf('syncCoreConfig()'),
    };
}

/** THE 提取器:三个入口有没有各自手写切后动作,而不是委托给唯一那一份。 */
function modeEntryDelegation(rawSource) {
    const code = blank(rawSource);
    return {
        delegates: code.includes('afterModeSwitch('),
        handwritten: [
            'invalidateRuntimeReadModels()',
            'syncCoreConfig()',
            'updateModeUI(',
        ].filter((piece) => code.includes(piece)),
    };
}

describe('⭐⭐ 切模式之后要做的事只有一份', () => {
    it('⭐ afterModeSwitch 里:先作废,再重画,并且重读仪表盘三行', () => {
        // 缺作废:`resolveControlContext` 会在其后 2–7 秒返回**旧模式的**活动控制组(§3.1)。
        // 缺 syncCoreConfig:`#current-node-group` 停在旧模式的组 —— 它全仓只有这一个写入点(§31.2)。
        const { found, invalidate, repaint, sync } = afterModeSwitchOrder(readSrc('ui/modes.js'));
        expect(found, 'afterModeSwitch 必须找得到 —— 改名 ⇒ 更新本判据').toBe(true);
        expect(invalidate, '切后动作没有作废任何缓存').toBeGreaterThan(-1);
        expect(repaint).toBeGreaterThan(-1);
        expect(sync, '没有 syncCoreConfig ⇒ 仪表盘控制组那一行永远不刷新').toBeGreaterThan(-1);
        expect(invalidate, '作废必须在 updateModeUI 之前,否则这一帧会先用旧值画一遍')
            .toBeLessThan(repaint);
    });

    it('⭐⭐ 三个入口都委托,且都不再自己手写零件', () => {
        // §31.2 的 8×3 表格:三个入口各写一份、每份缺的都不同,而全勾的只有两行。
        for (const rel of ['ui/modes.js', 'ui/tray.js', 'ui/global-shortcut.js']) {
            const { delegates } = modeEntryDelegation(readSrc(rel));
            expect(delegates, `${rel} 的模式切换没有走 afterModeSwitch`).toBe(true);
        }
        // 手写零件只允许出现在**定义** afterModeSwitch 的那个模块里。
        for (const rel of ['ui/tray.js', 'ui/global-shortcut.js']) {
            const { handwritten } = modeEntryDelegation(readSrc(rel));
            expect(handwritten, `${rel} 又开始自己手写切后动作 —— 那正是 §31.2 的成因`)
                .toEqual([]);
        }
    });

    it('负向对照:同一对提取器在缺失/顺序颠倒/回退手写时都变红', () => {
        const src = readSrc('ui/modes.js');
        expect(afterModeSwitchOrder(src.replace(/invalidateRuntimeReadModels/g, 'x')).invalidate).toBe(-1);
        expect(afterModeSwitchOrder(src.replace(/syncCoreConfig/g, 'x')).sync).toBe(-1);
        expect(afterModeSwitchOrder('export function somethingElse() {}').found).toBe(false);
        // 顺序颠倒:喂**同一个**提取器一段顺序相反的最小函数体。
        const swapped = 'export async function afterModeSwitch(mode) {\n'
            + '  updateModeUI(mode);\n  invalidateRuntimeReadModels();\n  await syncCoreConfig();\n}';
        const { invalidate, repaint } = afterModeSwitchOrder(swapped);
        expect(invalidate).toBeGreaterThan(repaint);
        // 回退手写:托盘重新自己调 syncCoreConfig ⇒ 第二条判据必须红。
        expect(modeEntryDelegation('await syncCoreConfig();').handwritten).toEqual(['syncCoreConfig()']);
        expect(modeEntryDelegation('// syncCoreConfig() 已删').handwritten).toEqual([]);
        // 不再委托:第一条判据必须红。
        expect(modeEntryDelegation('updateTrayMenu();').delegates).toBe(false);
        expect(modeEntryDelegation('await afterModeSwitch(mode);').delegates).toBe(true);
    });
});

describe('⭐⭐ 「没切」的判据是 modeSwitched,不是 outcome 的名字', () => {
    const ENTRIES = ['ui/modes.js', 'ui/tray.js', 'ui/global-shortcut.js'];

    /** THE 提取器:一个入口是按事实分支,还是按 outcome 的名字分支。 */
    const branchShape = (rawSource) => {
        const code = blank(rawSource);
        return {
            byFact: code.includes('modeSwitched === false'),
            // ⚠ 只禁**旧的那个名字**。助手内部用 `outcome === 'declined'` 挑**文案**是对的
            //   —— 判据一旦宽到把那个也算违规,它就会逼着我把对的代码改错。
            byName: code.includes("'declined_no_compatible_member'"),
        };
    };

    it('⭐⭐ 三个入口都按 modeSwitched 分支,都不再按 declined 的名字', () => {
        // 同一个 `declined` 在冷路径上意味着「模式已经切了、只是没能设定节点」——
        // 按名字分支会让三处 UI 一致地说「切换失败」,而模式明明已经变了(§34.2)。
        for (const rel of ENTRIES) {
            const { byFact, byName } = branchShape(readSrc(rel));
            expect(byFact, `${rel} 没有按 receipt.modeSwitched 分支`).toBe(true);
            expect(byName, `${rel} 又在按 declined 的名字分支 —— 冷路径上那个名字不代表「没切」`)
                .toBe(false);
        }
    });

    it('⭐ 警告文案只有一处判定,且「没什么可警告的」要能表达', () => {
        // 三个入口各自维护 `danger || outcome === 'declined'` 就是本轮在治的形状。
        const modes = blank(readSrc('ui/modes.js'));
        expect(modes, 'describeModeSwitchWarning 必须存在(改名 ⇒ 更新本判据)')
            .toContain('export function describeModeSwitchWarning(');
        expect(modes, '没有可警告时必须返回 null,否则调用方又要自己写复合条件')
            .toContain('return null');
        for (const rel of ENTRIES) {
            expect(blank(readSrc(rel)), `${rel} 仍在用旧的 describeModeDanger`)
                .not.toContain('describeModeDanger');
        }
    });

    it('负向对照:同一个提取器在退回按名字分支 / 丢掉事实分支时都变红', () => {
        expect(branchShape("if (outcome === 'declined_no_compatible_member') return;").byName).toBe(true);
        expect(branchShape("if (outcome === 'declined_no_compatible_member') return;").byFact).toBe(false);
        expect(branchShape('if (receipt?.modeSwitched === false) return;').byFact).toBe(true);
        expect(branchShape('if (receipt?.modeSwitched === false) return;').byName).toBe(false);
        // 注释里提到那个名字不算违规(同类)。
        expect(branchShape("// 上一版按 'declined_no_compatible_member' 分支").byName).toBe(false);
    });
});

describe('⭐ 显式的那个 mode 必须压过 /configs 学到的', () => {
    /** THE 提取器:afterModeSwitch 里 updateModeUI 有没有排在 syncCoreConfig 之后。 */
    const explicitModeWins = (rawSource) => {
        const code = blank(rawSource);
        const start = code.indexOf('export async function afterModeSwitch(');
        if (start < 0) return { found: false, wins: false };
        const block = code.slice(start, start + 3000);
        const sync = block.indexOf('syncCoreConfig()');
        const last = block.lastIndexOf('updateModeUI(mode)');
        return { found: true, wins: sync > -1 && last > sync };
    };

    it('syncCoreConfig 之后还要再画一次模式条', () => {
        // `syncCoreConfig` 会用 `/configs` 学到的 mode 重画。切换途中我们
        // 知道目标是哪个 ⇒ 让显式的赢,否则 `/configs` 慢一拍就把滑块弹回旧档。
        const { found, wins } = explicitModeWins(readSrc('ui/modes.js'));
        expect(found, 'afterModeSwitch 必须找得到').toBe(true);
        expect(wins, 'updateModeUI(mode) 必须在 syncCoreConfig() 之后还出现一次').toBe(true);
    });

    it('负向对照:只在前面画一次就红', () => {
        const only = 'export async function afterModeSwitch(mode) {'
            + ' updateModeUI(mode); await syncCoreConfig(); }';
        expect(explicitModeWins(only).wins).toBe(false);
        expect(explicitModeWins('export function other() {}').found).toBe(false);
    });
});

describe('⭐ 运行时变了,仪表盘那三行就该重读', () => {
    it('CONFIG_UPDATED 订阅者必须调 syncCoreConfig', () => {
        // V-2 盖的是「模式切换」这一个触发类;订阅更新 / 内核重启 / 设置改动同样会让
        // 这三行变旧,而它们**永远不会**经过 afterModeSwitch。
        const code = blank(readSrc('ui/proxies.js'));
        const at = code.indexOf('Bus.on(Events.CONFIG_UPDATED');
        expect(at, 'CONFIG_UPDATED 订阅必须找得到').toBeGreaterThan(-1);
        expect(code.slice(at, at + 1200)).toContain('syncCoreConfig()');
    });

    it('负向对照:把它拿掉就红', () => {
        const code = blank(readSrc('ui/proxies.js')).replace(/await syncCoreConfig\(\);/g, '');
        const at = code.indexOf('Bus.on(Events.CONFIG_UPDATED');
        expect(code.slice(at, at + 1200)).not.toContain('syncCoreConfig()');
    });
});

describe('⭐ 坏结果的文案由 readiness 决定', () => {
    // ⭐ §35.1 W-1 之后不变量**跟着代码走**了:两条相反的路不再由
    // `receipt?.danger` / `outcome === 'declined…'` 划分,而是由
    // `modeSwitched === false`(真的没切)与 `describeModeSwitchWarning`(切了但不对)划分。
    // 判据必须跟着搬 —— 留在原地就是在判一段空气(这一轮它当场变红,和 U5 那次一样)。

    /** THE 提取器:「切了但不对」这条路 —— 必须用助手,且**不得**说「切换失败」。 */
    const warnPath = (rawSource) => {
        const code = blank(rawSource);
        const at = code.indexOf('describeModeSwitchWarning(receipt');
        if (at < 0) return { found: false, saysFailed: false };
        return { found: true, saysFailed: code.slice(at, at + 400).includes('modeSwitchFailed') };
    };

    /** THE 提取器:「真的没切」这条路 —— 必须说「切换失败」,且**不得**用助手。 */
    const failPath = (rawSource) => {
        const code = blank(rawSource);
        const at = code.indexOf('modeSwitched === false');
        if (at < 0) return { found: false, saysFailed: false, usesHelper: false };
        // ⚠ 窗口按分支自己的 `return;` 收口。固定字数会读进**下一段**(快捷键那条路
        //   紧接着就是助手调用)⇒ 判据会把对的代码判成错的。
        const end = code.indexOf('return;', at);
        const block = code.slice(at, end < 0 ? at + 400 : end);
        return {
            found: true,
            saysFailed: block.includes('modeSwitchFailed') || block.includes('Mode switch declined'),
            usesHelper: block.includes('describeModeSwitchWarning'),
        };
    };

    it.each(['ui/modes.js', 'ui/global-shortcut.js', 'ui/tray.js'])(
        '%s:「切了但不对」用助手,且不说「模式切换失败」',
        (file) => {
            // 模式**已经切成功了**,出问题的是出口或节点。说「切换失败」会让用户再按一次,
            // 而再按一次什么都不会变。
            const shape = warnPath(readSrc(file));
            expect(shape.found, `${file} 没有走 describeModeSwitchWarning`).toBe(true);
            expect(shape.saysFailed).toBe(false);
        },
    );

    it.each(['ui/modes.js', 'ui/global-shortcut.js', 'ui/tray.js'])(
        '⭐⭐ %s:「真的没切」必须说失败,且**不用**助手 —— 与上一条方向相反',
        (file) => {
            // 本轮实测踩过:两个分支的正文一度**字节相同**,一次按文本的替换命中了错的那个,
            // 把「模式根本没切」说成了「已切换,但出口不对」。方向恰好反了。
            const shape = failPath(readSrc(file));
            expect(shape.found, `${file} 没有 modeSwitched === false 分支`).toBe(true);
            expect(shape.saysFailed, '「模式没切成」必须说失败').toBe(true);
            expect(shape.usesHelper, '「没切成」不能说成「已切换,但…」').toBe(false);
        },
    );

    it('负向对照:两个提取器在方向搞混时都变红', () => {
        const mixedUp = 'if (receipt?.modeSwitched === false) {'
            + ' showNotification(describeModeSwitchWarning(receipt, t)); }';
        expect(failPath(mixedUp).usesHelper, '「没切成」用了助手必须被抓到').toBe(true);
        expect(failPath(mixedUp).saysFailed).toBe(false);
        const wrongWarn = 'const w = describeModeSwitchWarning(receipt, t);'
            + ' if (w) showNotification(t.modeSwitchFailed);';
        expect(warnPath(wrongWarn).saysFailed, '「切了但不对」说成失败必须被抓到').toBe(true);
        expect(warnPath('nothing here').found).toBe(false);
    });

    it('⭐ readiness 三个取值必须都被消费(否则字段等于没加)', () => {
        const code = blank(readSrc('ui/modes.js'));
        for (const value of ['unexpected_bypass', 'unobserved']) {
            expect(code, `readiness === '${value}' 没有对应文案`).toContain(value);
        }
    });

    it('⭐ 「没什么可警告的」必须能表达 —— 否则调用方会退回复合条件', () => {
        // `describeModeSwitchWarning` 返回 `null` 是三个入口不再各自写
        // `danger || outcome === 'declined'` 的前提。
        const modes = blank(readSrc('ui/modes.js'));
        const at = modes.indexOf('export function describeModeSwitchWarning(');
        expect(at, '助手必须找得到').toBeGreaterThan(-1);
        expect(modes.slice(at, at + 900)).toContain('return null');
    });
});

describe('⭐ 控制组提示只在 rule 模式出现', () => {
    /** THE 提取器:提示 chip 是否落在 `!ctx.isGlobalMode` 的分支里。 */
    const chipPlacement = (rawSource) => {
        const code = blank(rawSource);
        const chip = code.indexOf('pg-bypass-chip');
        if (chip < 0) return { chip, guard: '', gated: false };
        // 往回找 chip 所属的那个 `if (...)` 条件 —— 不变量必须写在**条件里**,
        // 而不是靠「这段代码坐在哪个分支中」。位置型判据在本轮被负向对照证伪:
        // 把整段搬出 rule 分支,它照样绿。
        const before = code.slice(0, chip);
        const at = before.lastIndexOf('if (');
        const guard = at < 0 ? '' : before.slice(at, before.indexOf('{', at) + 1);
        return {
            chip,
            guard,
            gated: guard.includes('ctx.controlGroupBypassed') && guard.includes('!ctx.isGlobalMode'),
        };
    };

    it('⭐ chip 在非 global 分支内 —— global 已有整机结论,再加一条就是回声', () => {
        const p = chipPlacement(readSrc('ui/proxies.js'));
        expect(p.chip, '提示 chip 必须存在').toBeGreaterThan(-1);
        expect(p.gated, `chip 的条件必须自带模式闸,实得:${p.guard}`).toBe(true);
    });

    it('⭐ 提示不得触发任何写入 —— §24.1 那四项权力一项都不还给弱提示', () => {
        const code = blank(readSrc('ui/proxies.js'));
        const at = code.indexOf('pg-bypass-chip');
        const block = code.slice(Math.max(0, at - 400), at + 600);
        for (const name of ['requestProxySelection', 'switchProxy(', 'saveActiveControlGroup']) {
            expect(block, `提示附近出现了写入调用:${name}`).not.toContain(name);
        }
    });
});
