// @ts-check
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { Bus, Events } from './events.js';

const invoke = vi.fn();
const listen = vi.fn(() => Promise.resolve(() => {}));
vi.mock('../api.js', () => ({
    invoke: (/** @type {any[]} */ ...a) => invoke(...a),
    listen: (/** @type {any[]} */ ...a) => listen(...a),
}));

const {
    _resetForTest, _state, accountIssue, accountWord, accountsReady, coloLabel, currentTask, errorWord, estimateText, freshFinished,
    licenseNoteKey, licenseWord, progressFraction, renderIpOptimizePage, speedText, tableRows, tunBlocksProbe, TUN_ON,
    downloadErrorText, libraryGroupOptions, pickLibraryGroup,
} = await import('./ip-optimize.js');
const { appStore } = await import('./state.js');

const settings = (/** @type {any} */ over = {}) => ({
    nodes: 5, download: true, cap_mb: 10, cap_secs: 8, junk: 'auto', ...over,
});

beforeEach(() => {
    _resetForTest();
    invoke.mockReset();
    listen.mockClear();
});
afterEach(() => {
    document.body.innerHTML = '';
});

describe('页头的预计与进度', () => {
    it('⭐ 真连、测下载都是前 N + 3 个(前两名补测)⇒ 流量 (N + 5) × 上限', () => {
        expect(estimateText('front', settings({ nodes: 5, cap_mb: 10 }))).toMatch(/≤ 100 MB/);
        expect(estimateText('front', settings({ nodes: 10, cap_mb: 10 }))).toMatch(/≤ 150 MB/);
        expect(estimateText('front', settings({ nodes: 99, cap_mb: 10 })), '超过 10 按 10 算').toMatch(/≤ 150 MB/);
    });

    it('不测下载 ⇒ 没有流量;时间随生成数量增加', () => {
        expect(estimateText('front', settings({ download: false, nodes: 5 }))).not.toMatch(/MB/);
        expect(estimateText('front', settings({ nodes: 5 }))).toMatch(/\b3\b/);
        expect(estimateText('front', settings({ nodes: 10 }))).toMatch(/\b4\b/);
    });

    it('进度线随阶段单调前进,测完下载到头', () => {
        const order = ['prepare', 'screen', 'connect', 'download'];
        let last = -1;
        for (const phase of order) {
            for (const done of [0, 5, 10]) {
                const f = progressFraction({ phase, done, total: 10 });
                expect(f).toBeGreaterThanOrEqual(last);
                last = f;
            }
        }
        expect(progressFraction({ phase: 'download', done: 10, total: 10 })).toBe(1);
        expect(progressFraction(null)).toBe(0);
    });
});

describe('结果表的显示', () => {
    it('认得出的机房给国旗与城市,认不出的照原样显示代码', () => {
        expect(coloLabel('hkg').cc).toBe('hk');
        expect(coloLabel('XYZ')).toEqual({ cc: null, text: 'XYZ' });
        expect(coloLabel(null).text).toBe('—');
    });

    it('速度按字节 / 秒换算;没有速度显示「—」', () => {
        expect(speedText(10 * 1024 * 1024)).toBe('10.0 MB/s');
        expect(speedText(null)).toBe('—');
        expect(speedText(0)).toBe('—');
    });

    it('⭐ 表格与页面给出主题文字色 —— 序号 / 节点 / 机房 / 下载不另写颜色,不给就是浏览器默认的黑字(深色主题下看不见)', async () => {
        document.body.innerHTML = '<div data-page="ipopt"></div>';
        invoke.mockImplementation(async (/** @type {string} */ cmd) => (cmd === 'ipopt_tasks' ? [] : cmd === 'ipopt_settings' ? settings() : null));
        await renderIpOptimizePage();
        const table = document.getElementById('ipopt-rows')?.closest('table');
        expect(table?.className).toContain('text-[var(--text-primary)]');
        const { readFileSync } = await import('node:fs');
        const { dirname, join } = await import('node:path');
        const { fileURLToPath } = await import('node:url');
        const html = readFileSync(join(dirname(fileURLToPath(import.meta.url)), '..', 'index.html'), 'utf8');
        expect(html).toMatch(/<div data-page="ipopt" class="[^"]*text-\[var\(--text-primary\)\]/);
    });
});

describe('结果表:「节点」列与「不可用」', () => {
    /** @param {number} rank @param {string} address */
    const row = (rank, address) => ({ rank, address, latency_ms: 10 });
    /** @param {number} number @param {string} address */
    const node = (number, address) => ({ number, name: `WARP · ${number}`, address, unusable: false });

    it('⭐⭐ 判据 4:「节点」列是订阅里的名字(按地址认,编号不连续也对);订阅里的这次没通过 ⇒ 顶上一行「不可用」', () => {
        const rows = [row(1, 'a:1'), row(2, 'b:2')];
        const nodes = [node(1, 'b:2'), node(3, 'z:9')];
        expect(tableRows(rows, nodes).map((l) => [l.address, l.row?.rank ?? null, l.name, l.unusable])).toEqual([
            ['z:9', null, 'WARP · 3', true],
            ['a:1', 1, '', false],
            ['b:2', 2, 'WARP · 1', false],
        ]);
        expect(tableRows([], nodes).every((l) => l.unusable)).toBe(true);
    });

    it('新组合(还没有订阅)⇒ 前 N 个预示「WARP · 1…N」;不预示 ⇒ 都是空', () => {
        const rows = [row(1, 'a:1'), row(2, 'b:2'), row(3, 'c:3')];
        expect(tableRows(rows, null, 2).map((l) => l.name)).toEqual(['WARP · 1', 'WARP · 2', '']);
        expect(tableRows(rows, null).map((l) => l.name)).toEqual(['', '', '']);
    });

    it('⭐ 页面:第一列序号、第二列节点名;没有「使用中 / 备用」;订阅里的这次没通过 ⇒ 多一行「不可用」', async () => {
        document.body.innerHTML = '<div data-page="ipopt"></div>';
        let nodes = [node(1, '162.159.192.3:2408')];
        invoke.mockImplementation(async (/** @type {string} */ cmd) => {
            switch (cmd) {
                case 'ipopt_tasks': return [{
                    id: 'w1', page: 'front', name: 'WARP · 香港 01', file: 'opt-x.yaml', lost: false, settings: settings(),
                    front: { origin: { kind: 'library' }, key: 'k1' },
                    rows: [row(1, '162.159.192.1:2408'), row(2, '162.159.192.3:2408')],
                    nodes,
                }];
                case 'ipopt_status': return { running: false };
                case 'ipopt_settings': return settings();
                default: return [];
            }
        });
        await renderIpOptimizePage();
        await vi.waitFor(() => expect(document.querySelectorAll('#ipopt-rows tr')).toHaveLength(2));
        const lines = () => [...document.querySelectorAll('#ipopt-rows tr')].map((tr) => [
            tr.children[0]?.textContent,
            tr.children[1]?.textContent,
            [...tr.querySelectorAll('[data-status]')].map((s) => /** @type {HTMLElement} */ (s).dataset.status),
        ]);
        expect(lines()).toEqual([['1', '—', ['ok']], ['2', 'WARP · 1', ['ok']]]);
        // 状态列是勾,悬停写明在不在订阅里(这个任务已有订阅 ⇒ 不在的写「更新订阅后加入」)
        const marks = [...document.querySelectorAll('#ipopt-rows [data-status="ok"]')].map((m) => /** @type {HTMLElement} */ (m));
        expect(marks[0].querySelector('path')?.getAttribute('d')).toBe('M20 6 9 17l-5-5');
        expect(marks[0].title).toMatch(/更新订阅后加入|Added when you update/);
        expect(marks[1].title).toMatch(/已在订阅中|In the subscription/);
        expect(document.getElementById('ipopt-rows')?.textContent).not.toMatch(/使用中|备用|In use|Backup/);

        nodes = [node(1, '162.159.192.3:2408'), node(2, '162.159.199.9:2408')];
        _resetForTest();
        await renderIpOptimizePage();
        await vi.waitFor(() => expect(document.querySelectorAll('#ipopt-rows tr')).toHaveLength(3));
        expect(lines()[0]).toEqual(['—', 'WARP · 2', ['unusable']]);
        const cross = /** @type {HTMLElement} */ (document.querySelector('#ipopt-rows [data-status="unusable"]'));
        expect(cross.querySelector('path')?.getAttribute('d')).toBe('M18 6 6 18M6 6l12 12');
        expect(cross.title).toMatch(/最近一次测试未通过|Failed the latest test/);
        expect(cross.getAttribute('aria-label')).toBe(cross.title);
    });

    it('子页签测速的机器码:找不到前置节点 ⇒「源节点失效」;占用 ⇒「测速内核正忙」;还没有使用账号 ⇒「注册中」', () => {
        expect(errorWord('front-lost')).toMatch(/源节点失效|Source node lost/);
        expect(errorWord('busy')).toMatch(/测速内核正忙|busy/);
        expect(errorWord('accounts-pending')).toMatch(/WARP 账号注册中|Registering WARP accounts/);
    });
});

describe('结果表:只显示生成数量、状态提示与「—」的原因', () => {
    /** @param {number} rank @param {string} address @param {any} [over] */
    const row = (rank, address, over = {}) => ({ rank, address, latency_ms: 10, ...over });

    it('⭐ 只显示前「生成数量」名;多测的备用不显示,但已经在订阅里的照常显示', () => {
        const rows = [1, 2, 3, 4, 5].map((n) => row(n, `e${n}:1`));
        const nodes = [{ number: 1, name: 'WARP · 1', address: 'e5:1', unusable: false }];
        expect(tableRows(rows, nodes, 0, 3).map((l) => l.address)).toEqual(['e1:1', 'e2:1', 'e3:1', 'e5:1']);
        expect(tableRows(rows, null, 3, 3).map((l) => l.name)).toEqual(['WARP · 1', 'WARP · 2', 'WARP · 3']);
        expect(tableRows(rows, nodes, 0, 3).find((l) => l.address === 'e5:1')?.inSubscription).toBe(true);
    });

    it('下载测速没完成的原因 → 专业的一句话', () => {
        expect(downloadErrorText('status:429')).toMatch(/下载测速未完成：测速服务器返回 HTTP 429|Download test incomplete: the speed test server returned HTTP 429/);
        expect(downloadErrorText('short:524288')).toMatch(/512(\.00)? KB/);
        expect(downloadErrorText('timeout')).toMatch(/请求超时|timed out/);
        expect(downloadErrorText('whatever')).toMatch(/下载中断|interrupted/);
    });

    it('⭐ 页面:新组合测完 ⇒ 只列生成数量那么多行;下载 / 机房的「—」悬停有原因;「生成订阅」可点并闪烁提醒', async () => {
        document.body.innerHTML = '<div data-page="ipopt"></div>';
        const lib = /** @type {const} */ ({ kind: 'library' });
        invoke.mockImplementation(async (/** @type {string} */ cmd) => {
            switch (cmd) {
                case 'ipopt_tasks': return [];
                case 'warp_status': return null;
                case 'combo_sources': return [{ kind: 'library', profile: null, label: '' }];
                case 'ipopt_settings': return settings({ nodes: 2 });
                case 'ipopt_candidates': return [{ key: 'k1', name: '香港 01', node_type: 'vless', server: 'a.example', port: 443, eligible: true, unusable: false }];
                case 'ipopt_status': return {
                    running: false,
                    page: 'front',
                    finished: {
                        run_id: 'r1', page: 'front', ok: true, error: null, task_id: null,
                        front: { origin: lib, key: 'k1' },
                        rows: [
                            row(1, '162.159.192.1:2408', { colo: 'HKG', speed_bps: 3e6 }),
                            row(2, '162.159.192.2:2408', { colo: null, speed_bps: null, download_error: 'status:429' }),
                            row(3, '162.159.192.3:2408', { colo: 'HKG', speed_bps: 1e6 }),
                        ],
                    },
                };
                default: return null;
            }
        });
        await renderIpOptimizePage();
        // 与上面「新组合」那条同一个做法:选中前置节点、放进这一页刚测完的结果,再画一次
        _state.pick.front = { origin: lib, key: 'k1', name: '香港 01' };
        _state.finished.front = /** @type {any} */ ((await invoke('ipopt_status')).finished);
        await renderIpOptimizePage();
        await vi.waitFor(() => expect(document.querySelectorAll('#ipopt-rows tr')).toHaveLength(2));
        const second = /** @type {HTMLTableRowElement} */ (document.querySelectorAll('#ipopt-rows tr')[1]);
        expect(/** @type {HTMLElement} */ (second.children[2]).title).toMatch(/未能识别机房|Data center not identified/);
        expect(/** @type {HTMLElement} */ (second.children[5]).title).toMatch(/HTTP 429/);
        const mark = /** @type {HTMLElement} */ (second.querySelector('[data-status="ok"]'));
        expect(mark.title).toMatch(/生成订阅后加入|Added when you create/);
        expect(mark.title).toMatch(/HTTP 429/);
        const gen = /** @type {HTMLButtonElement} */ (document.getElementById('ipopt-gen'));
        expect(gen.disabled).toBe(false);
        expect(gen.classList.contains('attn-pulse')).toBe(true);
    });
});

describe('Linux 开着 TUN:IP 优选不能开始', () => {
    it('只有 Linux 且开着 TUN 才拦;机器码换成状态词', () => {
        expect(tunBlocksProbe(true, true)).toBe(true);
        expect(tunBlocksProbe(true, false)).toBe(false);
        expect(tunBlocksProbe(false, true)).toBe(false);
        expect(TUN_ON).toBe('tun-on');
        expect(errorWord(TUN_ON)).toMatch(/开启 TUN 时不可用|Unavailable while TUN is on/);
    });

    it('⭐ 页头写明、「开始」置灰;关掉 TUN 立刻恢复;Windows 开着 TUN 照常能开始', async () => {
        const win = /** @type {any} */ (window);
        document.body.innerHTML = '<div data-page="ipopt"></div>';
        const lib = /** @type {const} */ ({ kind: 'library' });
        invoke.mockImplementation(async (/** @type {string} */ cmd) => {
            switch (cmd) {
                case 'ipopt_tasks': return [{ id: 'w1', page: 'front', name: 'WARP · 香港 01', file: 'opt-x.yaml', lost: false, settings: settings(), rows: [], front: { origin: lib, key: 'k1' } }];
                case 'warp_status': return null;
                case 'combo_sources': return [{ kind: 'library', profile: null, label: '' }];
                case 'ipopt_status': return { running: false };
                case 'ipopt_settings': return settings();
                case 'ipopt_candidates': return [{ key: 'k1', name: '香港 01', node_type: 'vless', server: 'a.example', port: 443, eligible: true, unusable: false }];
                default: return null;
            }
        });
        win.__JJP_OS__ = 'linux';
        appStore.set('isTunEnabled', true);
        try {
            await renderIpOptimizePage();
            const startBtn = /** @type {HTMLButtonElement} */ (document.getElementById('ipopt-start'));
            const badge = /** @type {HTMLElement} */ (document.getElementById('ipopt-badge'));
            await vi.waitFor(() => expect(_state.pick.front).not.toBeNull());
            expect(badge.textContent).toMatch(/开启 TUN 时不可用|Unavailable while TUN is on/);
            expect(badge.classList.contains('hidden')).toBe(false);
            expect(startBtn.disabled).toBe(true);

            appStore.set('isTunEnabled', false);
            await vi.waitFor(() => expect(startBtn.disabled).toBe(false));
            expect(badge.classList.contains('hidden')).toBe(true);

            win.__JJP_OS__ = 'windows';
            appStore.set('isTunEnabled', true);
            await vi.waitFor(() => expect(badge.classList.contains('hidden')).toBe(true));
            expect(startBtn.disabled).toBe(false);
        } finally {
            delete win.__JJP_OS__;
            appStore.set('isTunEnabled', false);
        }
    });
});

describe('WARP 账号徽标与状态词', () => {
    /** @param {string} role @param {string} state @param {any} [over] */
    const acct = (role, state, over = {}) => ({ role, state, plus: false, ...over });
    /** @param {any[]} accounts @param {any} [over] */
    const status = (accounts, over = {}) => ({
        accounts, registered: accounts.filter((a) => a.state === 'registered').length, plus: 0, total: 11,
        licenses: { valid: 0, pending: 0 }, auto: true, cooldown_secs: null, unbound: false, ...over,
    });
    /** 11 个账号都已注册(测速 + node-1…node-10)。 @param {(a: any, i: number) => any} [map] */
    const full = (map = (a) => a) => ['test', ...Array.from({ length: 10 }, (_, i) => `node-${i + 1}`)].map((r, i) => map(acct(r, 'registered'), i));

    it('⭐ 优先级:注销未完成 > 请求受限(全局)> 测速账号结果未知 > 授权码绑不上', () => {
        const all = [acct('test', 'unknown'), acct('node-2', 'delete_pending')];
        expect(accountIssue(status(all, { cooldown_secs: 60, unbound: true }))?.text).toMatch(/注销未完成|Deregistration pending/);
        expect(accountIssue(status([acct('test', 'unknown')], { cooldown_secs: 60 }))?.text).toMatch(/请求受限|Rate limited/);
        expect(accountIssue(status([acct('test', 'unknown')], { unbound: true }))?.text).toMatch(/注册状态未知|Registration status unknown/);
        expect(accountIssue(status(full(), { unbound: true }))?.text).toMatch(/部分未升级|Not all upgraded/);
    });

    it('⭐ 全局冷却:本次要用的账号没齐 ⇒ 不能开始;都齐了 ⇒ 照常开始(冷却只挡注册)', () => {
        expect(accountIssue(status([acct('test', 'unregistered')], { cooldown_secs: 60 }))?.blocksStart).toBe(true);
        expect(accountIssue(status([acct('test', 'registered')], { cooldown_secs: 60 }))?.blocksStart).toBe(true);
        expect(accountIssue(status(full(), { cooldown_secs: 60 }))?.blocksStart).toBe(false);
    });

    it('⭐⭐ 没点过「注册」⇒「WARP 账号未注册」+「注册」、不能开始;点了 ⇒ 打开自动注册', async () => {
        const none = full((a) => ({ ...a, state: 'unregistered' }));
        const issue = accountIssue(status(none, { auto: null }));
        expect(issue?.text).toMatch(/WARP 账号未注册|WARP accounts not registered/);
        expect(issue?.blocksStart).toBe(true);
        expect(issue?.actions[0][0]).toMatch(/^(注册|Register)$/);
        await issue?.actions[0][1]();
        expect(invoke).toHaveBeenCalledWith('warp_auto_enable');
        // 注销之后(auto = false)一样回到「未注册」
        expect(accountIssue(status(none, { auto: false }))?.text).toMatch(/WARP 账号未注册|WARP accounts not registered/);
    });

    it('⭐⭐ 注册中:测速账号 + 生成数量个节点账号齐之前不能开始,页头显示进度;齐了就能开始', () => {
        const some = [acct('test', 'registered'), acct('node-1', 'registered'), acct('node-2', 'registered'), acct('node-3', 'unregistered')];
        const issue = accountIssue(status(some), 5);
        expect(issue?.text).toMatch(/WARP 账号注册中 3 \/ 6|Registering WARP accounts 3 \/ 6/);
        expect(issue?.blocksStart).toBe(true);
        expect(issue?.actions).toHaveLength(0);
        expect(accountIssue(status(some), 2)).toBeNull();
        expect(accountsReady(some, 2)).toEqual({ ok: true, done: 3, total: 3 });
        expect(accountsReady([], 5).ok).toBe(true);
    });

    it('⭐⭐ 有的账号是 WARP+、有的不是(码不够用是常态)⇒ 没有徽标;只有「还有空位却绑不上」才显示 +「重试」', async () => {
        const mixed = full((a, i) => (i % 2 ? { ...a, plus: true } : a));
        expect(accountIssue(status(mixed))).toBeNull();
        expect(accountIssue(status([]))).toBeNull();
        expect(accountIssue(null)).toBeNull();
        const issue = accountIssue(status(mixed, { unbound: true }));
        expect(issue?.actions).toHaveLength(1);
        await issue?.actions[0][1]();
        expect(invoke).toHaveBeenCalledWith('warp_retry_bind');
    });

    it('设置弹窗「WARP 账号」:补齐中 ⇒「已注册 7 / 11 · WARP+ 7」;注册完 ⇒「WARP+ 7 / 11」或「免费」', () => {
        expect(accountWord(status([], { registered: 7, plus: 7 }))).toMatch(/已注册 7 \/ 11 · WARP\+ 7|Registered 7 \/ 11 · WARP\+ 7/);
        expect(accountWord(status([], { registered: 11, plus: 7 }))).toMatch(/^WARP\+ 7 \/ 11$/);
        expect(accountWord(status([], { registered: 11, plus: 0 }))).toMatch(/免费|Free/);
        expect(accountWord(null)).toBe('');
    });

    it('⭐ 授权码只显示个数(有待验证的再加一段)', () => {
        expect(licenseWord(status([], { licenses: { valid: 2, pending: 0 } }))).toMatch(/^(有效 2 个|2 valid)$/);
        expect(licenseWord(status([], { licenses: { valid: 2, pending: 1 } }))).toMatch(/有效 2 个 · 待验证 1 个|2 valid · 1 pending/);
        expect(licenseWord(null)).toMatch(/有效 0 个|0 valid/);
    });

    // ⭐ Cloudflare 接受了码、读回不是 WARP+ ⇒「不是 WARP+ 授权码」(以前说成「名额已满」)。
    // ⛔ 回写对照:'not-plus' 从表里去掉 ⇒ 落到「操作失败」,第一条变红。
    it('⭐ 录入结论各有各的提示;不是 WARP+ 单独一句', () => {
        expect(licenseNoteKey('not-plus')).toBe('ipoptLicenseNotPlus');
        expect(licenseNoteKey('license-limit')).toBe('ipoptLicenseLimit');
        expect(licenseNoteKey('invalid-license')).toBe('ipoptLicenseInvalid');
        expect(licenseNoteKey('bound')).toBe('ipoptLicenseBound');
        expect(licenseNoteKey('pending')).toBe('ipoptLicensePendingWord');
        expect(licenseNoteKey('network')).toBe('ipoptActionFailed');
    });
});

describe('当前任务(生成订阅 / 更新订阅)', () => {
    const lib = /** @type {const} */ ({ kind: 'library' });
    const sub = /** @type {const} */ ({ kind: 'profile', profile: 'a.yaml' });
    /** @param {any} over */
    const task = (over) => ({ id: 'x', page: 'front', name: 'n', file: 'f', lost: false, settings: settings(), rows: [], ...over });

    it('⭐ 按左栏选中的前置节点认:同一个 key 不同来源不算同一个', () => {
        _state.tasks = [task({ id: 'a', front: { origin: sub, key: 'k1' } })];
        _state.prefs.front = settings();
        _state.pick.front = { origin: lib, key: 'k1', name: '' };
        expect(currentTask('front')).toBeNull();
        _state.pick.front = { origin: sub, key: 'k1', name: '' };
        expect(currentTask('front')?.id).toBe('a');
    });

    it('从订阅卡片「重新绑定」过来 ⇒ 盯住那个任务(它的节点已经找不到了)', () => {
        _state.tasks = [task({ id: 'lost', page: 'front', lost: true, front: null })];
        _state.focus.front = 'lost';
        expect(currentTask('front')?.id).toBe('lost');
    });

    it('⭐⭐ 这次运行的结果只算它自己的前置节点的 —— 换了左栏的节点 ⇒ 不算(右侧不显示、生成不对它)', () => {
        _state.finished.front = { run_id: 'r1', page: 'front', ok: true, rows: [{ rank: 1, address: 'a:1', latency_ms: 9 }], front: { origin: lib, key: 'k1' } };
        _state.pick.front = { origin: lib, key: 'k1', name: '' };
        expect(freshFinished('front')?.run_id).toBe('r1');
        _state.pick.front = { origin: lib, key: 'k2', name: '' };
        expect(freshFinished('front')).toBeNull();
        _state.pick.front = { origin: sub, key: 'k1', name: '' };
        expect(freshFinished('front'), '同一个 key 不同来源也不算').toBeNull();
    });
});

describe('页面', () => {
    /** @param {Record<string, (args: any) => any>} [over] */
    function mountPage(over = {}) {
        document.body.innerHTML = '<div data-page="ipopt"></div>';
        invoke.mockImplementation(async (/** @type {string} */ cmd, /** @type {any} */ args) => {
            if (over[cmd]) return over[cmd](args);
            switch (cmd) {
                case 'ipopt_tasks': return [];
                case 'warp_status': return null;
                case 'combo_sources': return [];
                case 'ipopt_status': return { running: false };
                case 'ipopt_settings': return settings();
                default: return null;
            }
        });
    }

    it('⭐ 只有前置节点一页(删去 WARP 页):页面标题、没有子页签;左栏选前置节点,没选时开始不可点,生成订阅不可点(还没有结果)', async () => {
        mountPage();
        await renderIpOptimizePage();
        expect(document.querySelectorAll('[data-ipopt-tab]')).toHaveLength(0);
        expect(document.querySelector('[data-page="ipopt"] h2.page-title')?.textContent).toMatch(/IP 优选|IP Optimize/);
        expect(document.getElementById('ipopt-left')?.classList.contains('hidden')).toBe(false);
        expect(/** @type {HTMLButtonElement} */ (document.getElementById('ipopt-start')).disabled).toBe(true);
        expect(/** @type {HTMLButtonElement} */ (document.getElementById('ipopt-gen')).disabled).toBe(true);
        expect(document.getElementById('ipopt-rows')?.textContent).toMatch(/无结果|No results/);
    });

    it('⭐ 进 IP 优选页不注册账号:不打开自动注册', async () => {
        mountPage();
        await renderIpOptimizePage();
        expect(invoke).not.toHaveBeenCalledWith('warp_auto_enable');
    });

    it('⭐ 开始:已有任务 ⇒ 进页面就选上它的前置节点、开始可点;请求带上前置节点、设置与任务', async () => {
        document.body.innerHTML = '<div data-page="ipopt"></div>';
        const lib = /** @type {const} */ ({ kind: 'library' });
        invoke.mockImplementation(async (/** @type {string} */ cmd) => {
            switch (cmd) {
                case 'ipopt_tasks': return [{ id: 'w1', page: 'front', name: 'WARP · 香港 01', file: 'opt-x.yaml', lost: false, settings: settings({ nodes: 7 }), rows: [], front: { origin: lib, key: 'k1' } }];
                case 'warp_status': return null;
                case 'combo_sources': return [{ kind: 'library', profile: null, label: '' }];
                case 'ipopt_status': return { running: false };
                case 'ipopt_settings': return settings({ nodes: 7 });
                case 'ipopt_candidates': return [{ key: 'k1', name: '香港 01', node_type: 'vless', server: 'a.example', port: 443, eligible: true, unusable: false }];
                case 'ipopt_start': return 'run-1';
                default: return null;
            }
        });
        await renderIpOptimizePage();
        const startBtn = /** @type {HTMLButtonElement} */ (document.getElementById('ipopt-start'));
        await vi.waitFor(() => expect(startBtn.disabled).toBe(false));
        startBtn.click();
        await vi.waitFor(() => expect(invoke).toHaveBeenCalledWith('ipopt_start', expect.anything()));
        const call = invoke.mock.calls.find((c) => c[0] === 'ipopt_start');
        expect(call?.[1].request).toMatchObject({ page: 'front', task_id: 'w1', front: { origin: lib, key: 'k1' }, settings: { nodes: 7 } });
        await vi.waitFor(() => expect(document.getElementById('ipopt-stop')?.classList.contains('hidden')).toBe(false));
    });

    it('⭐⭐ 已有任务 ⇒「更新订阅」只在点了会有变化时可点(页头不再有「待更新」),点了调更新命令(用任务的最新结果)', async () => {
        const lib = /** @type {const} */ ({ kind: 'library' });
        let canUpdate = false;
        mountPage({
            ipopt_tasks: () => [{ id: 'w1', page: 'front', name: 'WARP · 香港 01', file: 'opt-x.yaml', lost: false, settings: settings(), rows: [], nodes: [], can_update: canUpdate, front: { origin: lib, key: 'k1' } }],
            ipopt_update: () => ({ name: 'WARP · 香港 01' }),
        });
        await renderIpOptimizePage();
        const gen = /** @type {HTMLButtonElement} */ (document.getElementById('ipopt-gen'));
        await vi.waitFor(() => expect(_state.tasks).toHaveLength(1));
        expect(gen.disabled).toBe(true);
        expect(document.getElementById('ipopt-outdated')).toBeNull();

        canUpdate = true;
        await renderIpOptimizePage();
        await vi.waitFor(() => expect(gen.disabled).toBe(false));
        expect(document.body.textContent).not.toMatch(/待更新|Update available/);
        gen.click();
        await vi.waitFor(() => expect(invoke).toHaveBeenCalledWith('ipopt_update', { taskId: 'w1' }));
        expect(invoke.mock.calls.some((c) => c[0] === 'ipopt_generate'), '已有任务不走生成').toBe(false);
    });

    it('新组合:这次刚测完、且是当前选中的节点 ⇒「生成订阅」带上这次运行', async () => {
        const lib = /** @type {const} */ ({ kind: 'library' });
        mountPage({ ipopt_generate: () => ({ name: 'WARP · 香港 01' }) });
        await renderIpOptimizePage();
        _state.pick.front = { origin: lib, key: 'k1', name: '香港 01' };
        _state.finished.front = { run_id: 'r9', page: 'front', ok: true, rows: [{ rank: 1, address: 'a:1', latency_ms: 9 }], front: { origin: lib, key: 'k1' } };
        await renderIpOptimizePage();
        const gen = /** @type {HTMLButtonElement} */ (document.getElementById('ipopt-gen'));
        await vi.waitFor(() => expect(gen.disabled).toBe(false));
        expect(document.querySelector('#ipopt-rows [data-node]')?.textContent, '前 N 个预示名字').toBe('WARP · 1');
        gen.click();
        await vi.waitFor(() => expect(invoke).toHaveBeenCalledWith('ipopt_generate', { runId: 'r9' }));

        _state.pick.front = { origin: lib, key: 'k2', name: '日本 01' };
        await renderIpOptimizePage();
        await vi.waitFor(() => expect(gen.disabled, '换了节点 ⇒ 不能用上一个节点的结果生成').toBe(true));
        expect(document.getElementById('ipopt-rows')?.textContent).toMatch(/无结果|No results/);
    });

    it('⭐⭐ 「生成数量」是 1–10 的数字输入(默认 5);填 7 存 7,填 99 夹到 10;授权码只写个数、不列码', async () => {
        mountPage();
        await renderIpOptimizePage();
        invoke.mockImplementation(async (/** @type {string} */ cmd, /** @type {any} */ args) => {
            if (cmd === 'ipopt_save_settings') return args.settings;
            if (cmd === 'warp_status') return { accounts: [], registered: 3, plus: 1, total: 11, licenses: { valid: 1, pending: 1 }, auto: true, cooldown_secs: null, unbound: false };
            return null;
        });
        const openAndSave = async (/** @type {string} */ value) => {
            /** @type {HTMLElement} */ (document.getElementById('ipopt-set')).click();
            await vi.waitFor(() => expect(document.querySelector('.dialog-surface')).not.toBeNull());
            const surface = /** @type {HTMLElement} */ (document.querySelector('.dialog-surface'));
            expect(surface.textContent).toMatch(/生成数量|Nodes to create/);
            expect(surface.textContent).not.toMatch(/备用入口数量|Backup entries/);
            expect(surface.querySelector('[data-ipopt-account-word]')?.textContent).toMatch(/已注册 3 \/ 11 · WARP\+ 1|Registered 3 \/ 11 · WARP\+ 1/);
            expect(surface.querySelector('[data-ipopt-license-count]')?.textContent).toMatch(/有效 1 个 · 待验证 1 个|1 valid · 1 pending/);
            expect(surface.querySelector('[data-ipopt-licenses], [data-tail], [data-forget]'), '不列授权码').toBeNull();
            const input = /** @type {HTMLInputElement} */ (surface.querySelector('input[type="number"][min="1"][max="10"]'));
            expect(input.value).toBe('5');
            input.value = value;
            input.dispatchEvent(new Event('input'));
            const save = [...surface.querySelectorAll('.dialog-footer button')].find((b) => /保存|Save/.test(b.textContent || ''));
            /** @type {HTMLElement} */ (save).click();
            await vi.waitFor(() => expect(invoke).toHaveBeenCalledWith('ipopt_save_settings', expect.anything()));
            const call = invoke.mock.calls.filter((c) => c[0] === 'ipopt_save_settings').pop();
            await vi.waitFor(() => expect(document.querySelector('.dialog-surface')).toBeNull());
            return call?.[1].settings.nodes;
        };
        expect(await openAndSave('7')).toBe(7);
        _state.prefs.front = settings();
        expect(await openAndSave('99')).toBe(10);
    });

    it('⭐ 录入授权码 ⇒ 当场验证;有效 ⇒ 清空输入框、个数跟着变;授权码输入框不算「改了设置」', async () => {
        let valid = 0;
        mountPage({
            warp_status: () => ({ accounts: [], registered: 11, plus: valid * 5, total: 11, licenses: { valid, pending: 0 }, auto: true, cooldown_secs: null, unbound: false }),
            warp_bind_license: () => { valid = 1; return { result: 'bound', licenses: { valid: 1, pending: 0 } }; },
        });
        await renderIpOptimizePage();
        /** @type {HTMLElement} */ (document.getElementById('ipopt-set')).click();
        await vi.waitFor(() => expect(document.querySelector('.dialog-surface')).not.toBeNull());
        const surface = /** @type {HTMLElement} */ (document.querySelector('.dialog-surface'));
        const input = /** @type {HTMLInputElement} */ (surface.querySelector('input[type="text"]'));
        expect(input.closest('[data-dirty-ignore]'), '授权码输入框不进改动保护').not.toBeNull();
        input.value = 'abcd-efgh-ijkl';
        const bind = [...surface.querySelectorAll('button')].find((b) => /^(绑定|Bind)$/.test(b.textContent || ''));
        /** @type {HTMLElement} */ (bind).click();
        await vi.waitFor(() => expect(invoke).toHaveBeenCalledWith('warp_bind_license', { license: 'abcd-efgh-ijkl' }));
        await vi.waitFor(() => expect(surface.querySelector('[data-ipopt-license-count]')?.textContent).toMatch(/有效 1 个|1 valid/));
        expect(input.value).toBe('');
        expect(surface.textContent).toMatch(/已绑定|Bound/);
        expect(surface.textContent).not.toContain('abcd-efgh-ijkl');
    });

    it('⭐ 当前任务有「已排除」的地址 ⇒ 页头显示个数与「恢复」;恢复后清空', async () => {
        document.body.innerHTML = '<div data-page="ipopt"></div>';
        let excluded = 2;
        invoke.mockImplementation(async (/** @type {string} */ cmd) => {
            switch (cmd) {
                case 'ipopt_tasks': return [{ id: 'w1', page: 'front', name: 'WARP · 香港 01', file: 'opt-x.yaml', lost: false, settings: settings(), rows: [], excluded, front: { origin: { kind: 'library' }, key: 'k1' } }];
                case 'warp_status': return null;
                case 'combo_sources': return [];
                case 'ipopt_status': return { running: false };
                case 'ipopt_settings': return settings();
                case 'ipopt_restore_excluded': excluded = 0; return null;
                default: return null;
            }
        });
        await renderIpOptimizePage();
        const box = /** @type {HTMLElement} */ (document.getElementById('ipopt-excluded'));
        await vi.waitFor(() => expect(box.classList.contains('hidden')).toBe(false));
        expect(document.getElementById('ipopt-excluded-text')?.textContent).toMatch(/2/);
        /** @type {HTMLElement} */ (document.getElementById('ipopt-restore')).click();
        await vi.waitFor(() => expect(invoke).toHaveBeenCalledWith('ipopt_restore_excluded', { taskId: 'w1' }));
        await vi.waitFor(() => expect(box.classList.contains('hidden')).toBe(true));
    });

    it('没有排除的地址 ⇒ 不显示', async () => {
        mountPage();
        await renderIpOptimizePage();
        expect(document.getElementById('ipopt-excluded')?.classList.contains('hidden')).toBe(true);
    });

    it('⭐ 前置节点页:不符合的不出现、「不可用」的选不中;选中前置节点即可开始,请求里只带前置节点', async () => {
        document.body.innerHTML = '<div data-page="ipopt"></div>';
        invoke.mockImplementation(async (/** @type {string} */ cmd) => {
            switch (cmd) {
                case 'ipopt_tasks': return [];
                case 'warp_status': return null;
                case 'combo_sources': return [{ kind: 'library', profile: null, label: '' }];
                case 'ipopt_status': return { running: false };
                case 'ipopt_settings': return settings();
                case 'ipopt_start': return 'run-1';
                case 'ipopt_candidates': return [
                    { key: 'k1', name: '香港 01', node_type: 'vless', server: 'a.example', port: 443, eligible: true, unusable: false },
                    { key: 'k2', name: 'HTTP 代理', node_type: 'http', server: 'b.example', port: 8080, eligible: false, unusable: false },
                    { key: 'k3', name: '日本 01', node_type: 'ss', server: 'c.example', port: 8388, eligible: true, unusable: true },
                ];
                default: return null;
            }
        });
        await renderIpOptimizePage();
        await vi.waitFor(() => expect(document.querySelector('.np-cat[data-cat="library"]')).not.toBeNull());
        /** @type {HTMLElement} */ (document.querySelector('.np-cat[data-cat="library"]')).click();
        await vi.waitFor(() => expect(document.querySelector('[data-ipopt-key="k1"]')).not.toBeNull());
        expect(document.querySelector('[data-ipopt-key="k2"]'), '静态条件不符合的不出现').toBeNull();
        expect(invoke).toHaveBeenCalledWith('ipopt_candidates', { role: 'front_warp', origin: { kind: 'library' } });
        expect(invoke.mock.calls.some((c) => c[0] === 'ipopt_verify'), '路径验证已随 Cloudflare IP 页删除').toBe(false);

        const start = /** @type {HTMLButtonElement} */ (document.getElementById('ipopt-start'));
        expect(start.disabled).toBe(true);
        /** @type {HTMLElement} */ (document.querySelector('[data-ipopt-key="k3"]')).click();
        await Promise.resolve();
        expect(_state.pick.front, '「不可用」的选不中').toBeNull();

        /** @type {HTMLElement} */ (document.querySelector('[data-ipopt-key="k1"]')).click();
        await vi.waitFor(() => expect(_state.pick.front?.key).toBe('k1'));
        await vi.waitFor(() => expect(start.disabled).toBe(false));
        start.click();
        await vi.waitFor(() => expect(invoke).toHaveBeenCalledWith('ipopt_start', expect.anything()));
        const call = invoke.mock.calls.find((c) => c[0] === 'ipopt_start');
        expect(call?.[1].request).toMatchObject({ page: 'front', front: { origin: { kind: 'library' }, key: 'k1' } });
        expect(call?.[1].request).not.toHaveProperty('node');
    });

    it('⭐⭐ 切走再回来 ⇒ 不重新取候选、左栏不重画;订阅 / 节点库变了(或订阅更新过)才重取', async () => {
        let lastUpdated = 100;
        mountPage({
            combo_sources: () => [{ kind: 'library', profile: null, label: '' }, { kind: 'profile', profile: 'a.yaml', label: 'A', last_updated: lastUpdated }],
            ipopt_candidates: () => [{ key: 'k1', name: '香港 01', node_type: 'vless', server: 'a.example', port: 443, eligible: true, unusable: false }],
        });
        await renderIpOptimizePage();
        await vi.waitFor(() => expect(document.querySelector('.np-cat[data-cat="library"]')).not.toBeNull());
        /** @type {HTMLElement} */ (document.querySelector('.np-cat[data-cat="library"]')).click();
        await vi.waitFor(() => expect(document.querySelector('[data-ipopt-key="k1"]')).not.toBeNull());
        const fetches = () => invoke.mock.calls.filter((c) => c[0] === 'ipopt_candidates').length;
        const before = fetches();
        const item = document.querySelector('[data-ipopt-key="k1"]');

        await renderIpOptimizePage();
        await renderIpOptimizePage();
        expect(fetches(), '回到页面不重取').toBe(before);
        expect(document.querySelector('[data-ipopt-key="k1"]'), '左栏不重画(同一个元素)').toBe(item);

        Bus.emit(Events.PROFILES_CHANGED);
        await renderIpOptimizePage();
        await vi.waitFor(() => expect(fetches()).toBe(before + 1));

        lastUpdated = 200;
        await renderIpOptimizePage();
        await vi.waitFor(() => expect(fetches(), '订阅更新过 ⇒ 重取').toBe(before + 2));
    });
});

describe('左栏「节点分组」按分组下拉', () => {
    /** @param {string} key @param {string|null} group */
    const cand = (key, group) => ({ key, name: `节点 ${key}`, node_type: 'vless', server: `${key}.example`, port: 443, group, eligible: true, unusable: false });

    it('⭐ 选项:最前面「全部分组」,用户的分组按出现先后,默认分组放最后;不重复', () => {
        expect(libraryGroupOptions([cand('k1', 'A'), cand('k2', null), cand('k3', 'B'), cand('k4', 'A')]))
            .toEqual(['all', 'g:A', 'g:B', 'default']);
        expect(libraryGroupOptions([cand('k1', null)])).toEqual(['all', 'default']);
        expect(libraryGroupOptions([])).toEqual(['all']);
    });

    it('⭐ 选哪个:选过的(还在)⇒ 它;复原的前置节点 ⇒ 它所在的分组;否则第一个分组(不是「全部分组」)', () => {
        const all = [cand('k1', 'A'), cand('k2', 'B'), cand('k3', null)];
        const options = libraryGroupOptions(all);
        expect(pickLibraryGroup(options, 'g:B', all, 'k3')).toBe('g:B');
        expect(pickLibraryGroup(options, 'g:Gone', all, 'k3')).toBe('default');
        expect(pickLibraryGroup(options, null, all, 'k2')).toBe('g:B');
        expect(pickLibraryGroup(options, null, all, '')).toBe('g:A');
        expect(pickLibraryGroup(['all'], null, [], '')).toBe('all');
    });

    it('⭐ 页面:默认只列第一个分组;下拉里选另一个分组 ⇒ 只列那个分组', async () => {
        document.body.innerHTML = '<div data-page="ipopt"></div>';
        invoke.mockImplementation(async (/** @type {string} */ cmd) => {
            switch (cmd) {
                case 'ipopt_tasks': return [];
                case 'warp_status': return null;
                case 'combo_sources': return [{ kind: 'library', profile: null, label: '' }];
                case 'ipopt_status': return { running: false };
                case 'ipopt_settings': return settings();
                case 'ipopt_candidates': return [cand('k1', 'A'), cand('k2', 'B'), cand('k3', null)];
                default: return null;
            }
        });
        await renderIpOptimizePage();
        await vi.waitFor(() => expect(document.querySelector('.np-cat[data-cat="library"]')).not.toBeNull());
        /** @type {HTMLElement} */ (document.querySelector('.np-cat[data-cat="library"]')).click();
        await vi.waitFor(() => expect(document.querySelector('[data-ipopt-key="k1"]')).not.toBeNull());
        expect(document.querySelector('[data-ipopt-key="k2"]'), '别的分组不列').toBeNull();
        const labels = [...document.querySelectorAll('#ipo-group-menu [data-value]')].map((b) => b.getAttribute('data-value'));
        expect(labels).toEqual(['all', 'g:A', 'g:B', 'default']);
        expect(document.getElementById('ipo-group-label')?.textContent).toBe('A');

        /** @type {HTMLElement} */ (document.querySelector('#ipo-group-menu [data-value="g:B"]')).click();
        await vi.waitFor(() => expect(document.querySelector('[data-ipopt-key="k2"]')).not.toBeNull());
        expect(document.querySelector('[data-ipopt-key="k1"]')).toBeNull();
        expect(_state.src.group).toBe('g:B');

    });

    it('⭐ 打开页面时复原任务的前置节点(在默认分组里)⇒ 下拉定位到它的分组、列出它', async () => {
        document.body.innerHTML = '<div data-page="ipopt"></div>';
        invoke.mockImplementation(async (/** @type {string} */ cmd) => {
            switch (cmd) {
                case 'ipopt_tasks': return [{ id: 'w1', page: 'front', name: 'WARP · 节点 k3', file: 'opt-x.yaml', lost: false, settings: settings(), rows: [], nodes: [], front: { origin: { kind: 'library' }, key: 'k3' } }];
                case 'warp_status': return null;
                case 'combo_sources': return [{ kind: 'library', profile: null, label: '' }];
                case 'ipopt_status': return { running: false };
                case 'ipopt_settings': return settings();
                case 'ipopt_candidates': return [cand('k1', 'A'), cand('k2', 'B'), cand('k3', null)];
                default: return null;
            }
        });
        await renderIpOptimizePage();
        await vi.waitFor(() => expect(document.querySelector('[data-ipopt-key="k3"]')).not.toBeNull());
        expect(document.querySelector('[data-ipopt-key="k1"]')).toBeNull();
        expect(document.querySelector('[data-ipopt-key="k2"]')).toBeNull();
        expect(document.getElementById('ipo-group-label')?.textContent).toMatch(/默认|Default/);
    });
});
