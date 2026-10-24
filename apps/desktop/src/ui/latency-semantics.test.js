/**
 * 「延迟」这个量必须只有一个定义。
 *
 * 背景：同一张列表里的数字曾经来自 6 条互不相同的测量路径，其中批量路径打两个不同目的地
 * 再取中位 —— 而 2 个样本时 `median` 走偶数分支 = **算术平均**，于是 cloudflare 80ms /
 * gstatic 400ms 的节点显示 240ms：既不是任一次真实测量，也与只测到一条的节点不可比。
 * 列表的用途是**排序挑最快**，可比性一旦破掉，排序结果就不成立 —— 这比单个数字不准严重。
 *
 * 这里锁三件事：
 *   ① `probeSet:'display'` 恰好一条探针、一个采样 ⇒ 返回值就是那次实测值（不是平均）；
 *   ② 诊断口径（默认全集）不受影响 —— 单卡 ping 仍要能区分「节点死了」和「地址不通」；
 *   ③ 源码守卫：展示路径不得退回多探针 / 不得再出现按「有没有 url」分叉的语义分支。
 */
import { describe, it, expect, vi, beforeEach } from 'vitest';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import process from 'node:process'; // eslint 的 env 不给这个文件全局 process

vi.mock('@jiojiopaw/shared', async (importOriginal) => await importOriginal());

import { diagnoseProxy, clearDiagnosticCache } from '../api.js';

/** 造一个按探针 id 给固定 RTT 的 runner，并记录它被问过哪些 (target, probeId, url)。 */
function makeRunner(byId) {
    const seen = [];
    const runner = vi.fn(async (target, probe) => {
        seen.push({ target, probeId: probe.id, url: probe.url });
        const ms = byId[probe.id];
        return {
            probeId: probe.id,
            outcome: ms == null ? 'probe_failed' : 'success',
            phase: 'unknown',
            elapsedMs: ms ?? null,
            startedAt: 1,
            completedAt: 2,
        };
    });
    return { runner, seen };
}

beforeEach(() => {
    clearDiagnosticCache();
});

describe('① 展示口径 probeSet:"display" —— 一条探针，返回实测值本身', () => {
    it('只问一条探针，且返回的就是那一次的 RTT（不是两地址平均）', async () => {
        const { runner, seen } = makeRunner({ cloudflare_204: 80, gstatic_204: 400 });
        const r = await diagnoseProxy('n1', {
            force: true, includeBaseline: false, samplesPerProbe: 1, probeSet: 'display',
        }, runner);
        expect(seen.map((s) => s.probeId)).toEqual(['cloudflare_204']);
        expect(r.sampleCount).toBe(1);
        // 旧行为会是 median([80,400]) = 240 —— 那个数不对应任何一次真实测量。
        expect(r.medianMs).toBe(80);
    });

    it('单样本 ⇒ 抖动为 0（一个点没有抖动可言，不该编一个出来）', async () => {
        const { runner } = makeRunner({ cloudflare_204: 80, gstatic_204: 400 });
        const r = await diagnoseProxy('n2', {
            force: true, includeBaseline: false, samplesPerProbe: 1, probeSet: 'display',
        }, runner);
        expect(r.jitterMs).toBe(0);
    });

    it('展示口径**不**打 DIRECT 基线 —— 那是整条链路里唯一真会被墙的部分', async () => {
        const { runner, seen } = makeRunner({ cloudflare_204: 80 });
        await diagnoseProxy('n3', {
            force: true, includeBaseline: false, samplesPerProbe: 1, probeSet: 'display',
        }, runner);
        expect(seen.some((s) => s.target === 'DIRECT')).toBe(false);
    });

    it('那一条不通 ⇒ 失败（-1 语义），不会被另一条救回来', async () => {
        const { runner } = makeRunner({ gstatic_204: 90 }); // 只有备用地址通
        const r = await diagnoseProxy('n4', {
            force: true, includeBaseline: false, samplesPerProbe: 1, probeSet: 'display',
        }, runner);
        // 这是**有意的取舍**：可比性 > 兜底。救回这种节点的正解是改测速地址（设置项），
        // 或者点单卡 ping 走诊断口径 —— 而不是让每次测速都多打一条。
        expect(r.medianMs).toBeNull();
        expect(r.successCount).toBe(0);
    });

    // ⭐ 地址覆写**已删除**。曾经这两条验的是"覆写生效"与"换地址不共用缓存槽";
    // 现在验的是相反的一面 —— **传什么都必须被忽略**,能力已经不在了。
    it('调用方传的 url 一律被忽略 —— 地址是产品常量(H-1)', async () => {
        const { runner, seen } = makeRunner({ cloudflare_204: 50 });
        await diagnoseProxy('n5', /** @type {any} */ ({
            force: true, includeBaseline: false, samplesPerProbe: 1,
            probeSet: 'display', url: 'https://example.test/generate_204',
        }), runner);
        expect(seen[0].url).toBe('http://cp.cloudflare.com/generate_204');
    });
});

describe('② 诊断口径不受影响（单卡 ping 仍能区分「节点死了」和「地址不通」）', () => {
    it('默认打全集：一条通一条不通 ⇒ 仍出数，且成功率如实是 1/2', async () => {
        const { runner, seen } = makeRunner({ cloudflare_204: null, gstatic_204: 120 });
        const r = await diagnoseProxy('d1', {
            force: true, includeBaseline: false, samplesPerProbe: 1,
        }, runner);
        expect(seen.map((s) => s.probeId).sort()).toEqual(['cloudflare_204', 'gstatic_204']);
        expect(r.successCount).toBe(1);
        expect(r.sampleCount).toBe(2);
        expect(r.medianMs).toBe(120);   // 这正是「节点活着，只是主地址出不去」
    });

    it('未知 probeSet 落回全集，绝不落成零条探针', async () => {
        const { runner, seen } = makeRunner({ cloudflare_204: 10, gstatic_204: 20 });
        await diagnoseProxy('d2', {
            force: true, includeBaseline: false, samplesPerProbe: 1,
            probeSet: /** @type {any} */ ('nonsense'),
        }, runner);
        // 零条探针会让每个节点都被静默报成不可达 —— 比任何一种口径都糟。
        expect(seen.length).toBe(2);
    });
});

// ── 源码守卫 ────────────────────────────────────────────────────────────────
// 这些是**判断**缺陷：退回去照样编译、照样过 lint、行为测试也可能全绿（因为退回的那条
// 路径未必被这个文件覆盖）。只有扫源码能拦。

/** 长度保持、识别字符串的注释消隐器（同族：注释里引用旧代码会骗过朴素扫描）。 @param {string} s */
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

describe('③ 源码守卫', () => {
    const read = (/** @type {string[]} */ ...p) => readFileSync(join(process.cwd(), 'src', ...p), 'utf8');
    const rawProxies = read('ui', 'proxies.js');
    const proxies = blankComments(rawProxies);
    const rawApi = read('api.js');
    const api = blankComments(rawApi);

    it('守卫读的是它以为的那个文件，且消隐器在工作（否则下面全是空转）', () => {
        expect(rawProxies).toContain('function measureNodeDelay');
        expect(proxies).toContain('function measureNodeDelay');
        expect(rawProxies).toContain('展示用的一次测量');       // 只出现在注释里
        expect(proxies).not.toContain('展示用的一次测量');      // …已被消隐
        expect(proxies.length).toBe(rawProxies.length);
        expect(api).toContain('export async function diagnoseProxy');
    });

    // ═════════════════════════════════════════════════════════════════════════
    //  ⭐⭐⭐ 服务模式下少了一个测速源,界面必须说
    // ═════════════════════════════════════════════════════════════════════════

    it('⭐⭐⭐ F7:「有没有内核组测」这个事实只判一次', () => {
        // sidecar 双源(工作池 + 内核一把测全组);服务模式只剩池 —— 服务 IPC 的能力
        // 白名单里没有组测 op。⛔ 两处各写一遍 `getApiMode() === 'sidecar'` 就是
        // 「同一事实两份表述」的形状,而本轮踩了四次。
        expect(proxies).toContain("const groupTestUnavailable = Boolean(opts.group) && getApiMode() !== 'sidecar';");
        expect(proxies).toContain('const groupSource = !groupTestUnavailable && opts.group');
        // 剥完注释后,整份文件里这个判断只剩那**一处**。
        expect((proxies.match(/getApiMode\(\)\s*[!=]==\s*'sidecar'/g) || []).length).toBe(1);
    });

    it('⭐⭐ F7:说明落在 title/aria 上 —— 不是 console,也不是 toast', () => {
        // ⛔ `proxyLogger` 是 ConsoleLogger,而打包版本没有 devtools ⇒
        //    只写进控制台的诊断在真机上等于不存在。
        // ⛔ toast 违反「安静 UI」——这不是事件,是一个稳定的事实。
        expect(proxies).toMatch(/groupTestUnavailable\s*\?\s*`\$\{base\}\s*·\s*\$\{_t\.latencyServiceModeSlower\}`/);
        expect(proxies).toContain("btn.setAttribute('aria-label', label)");
        // 这条说明不许改走日志器。
        expect(proxies).not.toMatch(/proxyLogger\.[a-z]+\([^)]*latencyServiceModeSlower/);
    });

    it('⭐ F7:两种语言都有译文 —— 否则 t() 会把键名本身渲染出来', () => {
        const i18n = read('i18n.js');
        expect((i18n.match(/latencyServiceModeSlower:/g) || []).length).toBe(2);
    });

    it('展示路径只有一个入口，且它是 display 口径', () => {
        // `measureNodeDelay`(批量)与 `diagnoseNodeDelay` 的**阶段一**(单卡)都必须显式
        // 声明展示口径 —— ⭐ I-1 之后正好**两处**,而且它们要一模一样:
        // 单卡的展示值只能来自那个与批量逐字段相同的阶段一。
        expect(proxies).toMatch(/function measureNodeDelay[\s\S]{0,600}probeSet: 'display'/);
        expect((proxies.match(/probeSet: 'display'/g) || []).length).toBe(2);
    });

    it('展示路径不打基线、只取一个采样', () => {
        const body = /function measureNodeDelay[\s\S]{0,600}?\n}/.exec(proxies)?.[0] || '';
        expect(body).toContain('includeBaseline: false');
        expect(body).toContain('samplesPerProbe: 1');
    });

    it('单卡 ping 的诊断口径同样不打 DIRECT 基线（它是唯一真会被墙的一段）', () => {
        const body = /function diagnoseNodeDelay[\s\S]{0,1600}?\n}/.exec(proxies)?.[0] || '';
        expect(body).toContain('includeBaseline: false');
    });

    it('⭐⭐ I-1:单卡 ping 必须是**两阶段** —— 阶段一与批量逐字段相同', () => {
        // H-2 只统一了"显示哪个数",没统一"那个数怎么来的":上一版一次性发
        // cloudflare×2 + gstatic×2 四发并发,再挑第一个成功的 cloudflare ⇒
        // ①代理页有两次机会导入页只有一次 ②四发并发互相影响
        // ③第一发失败第二发成功时,两页结论相反(§33.1)。
        const body = /function diagnoseNodeDelay[\s\S]{0,2600}?\n}/.exec(proxies)?.[0] || '';
        expect(body).toContain('return { delay, failure };');   // 切片没切中的话下面全是空转
        // 阶段一:与 `measureNodeDelay` 逐字段相同。
        expect(body).toMatch(/samplesPerProbe: 1[\s\S]*probeSet: 'display'/);
        // 阶段二:必须在阶段一**结算之后**(await 过阶段一才发第二发)。
        expect(body).toMatch(/const standard = await diagnoseProxy/);
        expect(body).toMatch(/const delay = standardDelayOf\(standard\)[\s\S]*_diagnosticReports\.set/);
        // 展示值来自阶段一,不是诊断那一份。
        expect(body).toMatch(/return \{ delay, failure \};/);
    });

    it('⭐⭐ J-1:阶段二必须**脱钩** —— 拿到标准值就返回,不等诊断', () => {
        // I-1 把「四发并发」改成「阶段一→阶段二」修好了口径,却**同时**把单卡 ping 的最坏
        // 墙上时间从 1 个 timeout 变成 2 个 —— 因为它 await 了阶段二才 return(§36.1)。
        // ⚠ §35 的用例只盯"顺序对",没有任何一条盯"不阻塞" —— 判据只覆盖了要求的一半。
        const body = /function diagnoseNodeDelay[\s\S]{0,2600}?\n}/.exec(proxies)?.[0] || '';
        expect(body).toContain('return { delay, failure };');
        // 阶段二发射即走:`void diagnoseProxy(...)`,而不是 `await`。
        expect(body).toMatch(/void diagnoseProxy\(/);
        expect(body).not.toMatch(/_diagnosticReports\.set\(name, await /);
        // 脱钩之后必须防陈旧:回来时要证明自己还是最新的那一发。
        expect(body).toMatch(/_diagnosticRuns\.get\(name\) !== token/);
        // 回来只能刷 tooltip —— 这段时间里批量完全可能已经把数字改了。
        expect(body).toContain('paintDiagnosticTooltip(name)');
        expect(body).not.toContain('paintLatencyValue(');
    });

    it('⭐ J-1:令牌必须全局单调 —— 按名各数各的会撞上在飞的旧号', () => {
        // `measureNodeDelay` 会把某个节点的条目删掉;按名计数时下一次 ping 又从 1 开始,
        // 正好撞上那时还在飞的旧 1 号 ⇒ 旧报告被当成新的写回去。
        expect(proxies).toMatch(/let _diagnosticRunSeq = 0;/);
        expect(proxies).toMatch(/_diagnosticRunSeq \+= 1;\s*\n\s*const token = _diagnosticRunSeq;/);
        expect(proxies).not.toMatch(/_diagnosticRuns\.get\(name\) \?\? 0\) \+ 1/);
        // 批量重测这个节点时,在飞的那一发要连号一起作废(光删报告不够)。
        const bulk = /function measureNodeDelay[\s\S]{0,900}?\n}/.exec(proxies)?.[0] || '';
        expect(bulk).toContain('_diagnosticReports.delete(name)');
        expect(bulk).toContain('_diagnosticRuns.delete(name)');
    });

    it('不再有「有没有 url 就换一套测量语义」的分叉', () => {
        // 旧形状：`if (!url) { diagnoseProxy(...) } return testProxy(...)`。
        // 它让「订阅带不带 cfw-latency-url」决定了用户看到的是哪个量。
        expect(proxies).not.toContain('testProxyWithRetry');
        expect(proxies).not.toMatch(/if\s*\(\s*!url\s*\)/);
    });

    it('smart 后台循环不再把测速地址写死成 undefined', () => {
        // 旧形状：`testProxyWithRetry(name, undefined, undefined)` ——
        // 于是 smart 排序依据的量和列表显示的量不是同一个。
        expect(proxies).not.toMatch(/measureNodeDelay\(\s*name\s*,\s*undefined\s*\)/);
    });

    it('⭐ H-1:代理页不得再出现任何测速地址解析 —— 全仓只有一个常量', () => {
        // 旧形状:`getApiMode() === 'sidecar' ? resolveSessionTestUrl(...) : undefined`,
        // 以及三级回退 `resolveSessionProbeUrl`。地址一旦可配,两页就会打不同的站,
        // 而服务模式下用户改的那个还**根本不生效**(半个假开关)。
        expect(proxies).not.toContain('resolveSessionProbeUrl');
        expect(proxies).not.toContain('resolveSessionTestUrl');
        expect(proxies).not.toContain('cfw-latency-url');
        expect(proxies).not.toContain('getLatencyTestUrl');
    });

    it('⭐ H-2:列表那一格只能来自 cloudflare 的采样,不能是聚合值', () => {
        // 旧形状:`return typeof report.medianMs === 'number' ? report.medianMs : -1;`
        // —— 单卡 ping 把 cloudflare×2 + gstatic×2 的中位数写回列表,于是同一列两把尺子,
        // 而 gstatic 更慢会把中位数抬上去 ⇒「点一下 ping 节点就变慢了」。
        expect(proxies).toMatch(/probeId === 'cloudflare_204'/);
        expect(proxies).toContain('standardDelayOf(');
        // 旧写法必须绝迹:任何把聚合中位数当展示值的 return。
        expect(proxies).not.toMatch(/return typeof report\.medianMs/);
    });

    it('探针 id 不外泄成导出 —— 部分 mock 的测试会因为缺导出整片报错', () => {
        expect(api).not.toMatch(/export\s+const\s+DISPLAY_PROBE_IDS/);
        expect(api).toContain('const DISPLAY_PROBE_IDS');
    });

    it('并发上限与抖动是具名常量，且并发与 CVR 对齐（10）', () => {
        expect(proxies).toContain('const LATENCY_CONCURRENCY = 10');
        expect(proxies).toContain('const LATENCY_JITTER_MAX_MS = 200');
        // 不得再有裸的 Math.min(12, …)
        expect(proxies).not.toMatch(/Math\.min\(\s*12\s*,/);
    });

    it('第一个 worker 不抖动', () => {
        expect(proxies).toMatch(/workerIndex > 0/);
    });

    // ── 导入节点页与代理页的测速**能力**对齐 ────────────────────
    describe('K 批 · 导入节点页', () => {
        const rawNodes = read('ui', 'settings', 'nodes.js');
        const nodes = blankComments(rawNodes);

        it('守卫读的是它以为的那个文件（否则下面全是空转）', () => {
            expect(rawNodes).toContain('async function pingNode');
            expect(rawNodes).toContain('探测会话');   // 只在注释里
            expect(nodes).not.toContain('探测会话');  // …已被消隐
            expect(nodes.length).toBe(rawNodes.length);
        });

        it('⭐⭐ K-2:批量必须有**第二源**（核侧组测），且与逐点池并发跑', () => {
            // 代理页早就有;导入页此前没有 —— 探测核里 `proxy-groups: []`,
            // 组测在结构上不可能。这是两页批量速度差的主因(§39.5)。
            expect(nodes).toContain('testGroupDelay(');
            // 并发:两者一起进同一个 Promise.all,而不是串在池子后面。
            expect(nodes).toMatch(/await Promise\.all\(\[[\s\S]{0,200}groupSource,?\s*\]\)/);
            // 打的是**探测核**,不是主核。
            expect(nodes).toMatch(/testGroupDelay\([\s\S]{0,160}origin: probeOrigin/);
        });

        it('⭐ K-2:组名由后端交出来，前端不许自己拼', () => {
            expect(nodes).toContain('res.group');
            // 硬编码那个私有名 = 第二个权威,后端改名时它不会红。
            expect(rawNodes).not.toContain('__jjp_probe_all__');
        });

        it('⭐ K-2:两个源之间必须有认领，否则同一个节点会被测两次', () => {
            expect(nodes).toMatch(/const claimed = new Set\(\)/);
            expect(nodes).toMatch(/if \(claimed\.has\(n\.fingerprint\)\) continue;/);
            expect(nodes).toMatch(/if \(!fp \|\| claimed\.has\(fp\)\) continue;/);
        });

        it('⭐⭐ K-3:单卡 ping 必须带**候选集**，不能只交自己那一个 fp', () => {
            // 只交一个 ⇒ `ensureSession` 每换一张卡就重开探测核(杀核+重起+canary,
            // 实测 ~150–450ms),开销按点击张数线性叠加(§39.4)。
            expect(nodes).toContain('ensureSession(pingCandidates(fp), generation)');
            expect(nodes).not.toMatch(/ensureSession\(\[fp\]/);
            // 承重:候选集里**必须**有它自己,否则 ping 的那个节点反而不在探测核里。
            const body = /function pingCandidates[\s\S]{0,700}?\n}/.exec(nodes)?.[0] || '';
            expect(body).toContain('return [fp];');
            expect(body).toMatch(/window\.includes\(fp\)/);
        });

        it('⭐ K-4:并发上限与代理页/CVR 对齐（10）', () => {
            expect(nodes).toMatch(/const POOL = 10;/);
            expect(nodes).not.toMatch(/const POOL = 8;/);
        });

        it('⭐ K-1:测速路径不得再提顶层 global-client-fingerprint', () => {
            expect(nodes).not.toContain('global-client-fingerprint');
        });
    });
});
