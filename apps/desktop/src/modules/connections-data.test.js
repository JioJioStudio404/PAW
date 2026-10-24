// @ts-nocheck
/**
 * ⭐ 连接详情页的数字一律取内核给的真值。
 *
 * 夹具 = 一份真实形状的内核 `/connections` 回答(域名、地址都是示例)。每条用例对应 §8.2 / §8.3 的一个缺陷;
 * ⛔ 回写对照:总量改回「首见记 0」、把「已关闭」列表加回「总数」、详情时长改回「首见时间」⇒ 各自变红。
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const getConnections = vi.fn();
const closeConnectionById = vi.fn(async () => {});
const closeAllConnections = vi.fn(async () => {});
vi.mock('../api.js', () => ({
    getConnections: (...a) => getConnections(...a),
    closeConnectionById: (...a) => closeConnectionById(...a),
    closeAllConnections: (...a) => closeAllConnections(...a),
    isCoreReachable: () => true,
    invoke: vi.fn(async () => null),
}));
vi.mock('../ui/notifications.js', () => ({ showNotification: () => {} }));
/** 最近一次 dialog.open 的参数(看标题 / 副标题 / ×)。 */
let lastDialogOpts = null;
vi.mock('../ui/overlay/dialog.js', () => ({
    open: (opts) => {
        lastDialogOpts = opts;
        const body = document.createElement('div');
        body.dataset.dialog = '';
        document.body.appendChild(body);
        opts.body(body, { close: () => body.remove() });
        return new Promise(() => {});
    },
}));

const { formatBytes, formatSpeed } = await import('../utils/format.js');
const { setLanguage } = await import('../i18n.js');
const conns = await import('./connections.js');

const NOW = Date.parse('2026-10-10T12:00:00Z');
const MIN = 60_000;
/** 一条连接(内核的形状)。 */
const conn = (id, o = {}) => ({
    id,
    metadata: {
        network: 'tcp', type: 'HTTP', sourceIP: '127.0.0.1', sourcePort: '50000',
        host: o.host ?? '', destinationIP: o.ip ?? '', destinationPort: o.port ?? '443',
        remoteDestination: o.remote ?? '', process: o.process ?? '',
    },
    upload: o.ul ?? 0,
    download: o.dl ?? 0,
    start: new Date(NOW - (o.age ?? MIN)).toISOString(),
    chains: o.chains ?? ['美国 01', '节点选择'],
    rule: o.rule ?? 'DomainSuffix',
    rulePayload: o.payload ?? 'example.com',
});
const snapshot = (list, down = 0, up = 0) => ({ connections: list, downloadTotal: down, uploadTotal: up });

const q = (sel) => document.querySelector(sel);
const text = (sel) => q(sel)?.textContent?.trim();
const rows = () => [...document.querySelectorAll('#connections-list .conn-row')].map((r) => r.dataset.connId);

describe('连接详情的数字', () => {
    beforeEach(async () => {
        vi.useFakeTimers();
        vi.setSystemTime(NOW);
        setLanguage('zh');
        conns._resetForTest();
        getConnections.mockReset();
        getConnections.mockResolvedValue(snapshot([]));
        document.body.innerHTML = '<div data-page="connections"></div>';
        conns.initConnectionsPage();
        await vi.advanceTimersByTimeAsync(0);
    });
    afterEach(() => {
        conns.destroyConnectionsPage();
        vi.useRealTimers();
        document.body.innerHTML = '';
    });

    it('⭐ 顶部 ↓ / ↑ 总量 = 内核启动以来的总流量(不是本页首见以后的增量)', () => {
        conns.applySnapshot(snapshot([conn('a', { dl: 500 * 1024 * 1024 })], 5_000_000_000, 70_000_000), NOW);
        expect(text('#stat-dl-total')).toBe(formatBytes(5_000_000_000));
        expect(text('#stat-ul-total')).toBe(formatBytes(70_000_000));
    });

    it('⭐ 「总数」= 当前连接数;「活跃」= 上一轮有数据在传的', () => {
        const a = conn('a', { dl: 1000, age: 3 * MIN });
        const b = conn('b', { dl: 1000, age: 2 * MIN });
        const c = conn('c', { dl: 0, age: MIN });
        conns.applySnapshot(snapshot([a, b, c]), NOW);
        expect(text('#stat-total')).toBe('3');
        expect(text('#stat-active')).toBe('0');   // 第一次见:还算不出速率
        conns.applySnapshot(snapshot([{ ...a, download: 5000 }, b, c]), NOW + 2000);
        expect(text('#stat-active')).toBe('1');
        // 一条断开了:总数只少不多(不再加「已关闭」)
        conns.applySnapshot(snapshot([b, c]), NOW + 4000);
        expect(text('#stat-total')).toBe('2');
    });

    it('⭐ 默认顺序:最新的在最前', () => {
        conns.applySnapshot(snapshot([
            conn('old', { age: 45 * MIN }), conn('new', { age: 3 * MIN }), conn('mid', { age: 9 * MIN }),
        ]), NOW);
        expect(rows()).toEqual(['new', 'mid', 'old']);
    });

    it('⭐ 详情:总量 = 这条连接的真实累计;时长与列表一致(都按真实开始时间)', () => {
        conns.applySnapshot(snapshot([conn('a', { host: 'a.example.com', dl: 500 * 1024 * 1024, ul: 1024, age: 45 * MIN })]), NOW);
        expect(text('#connections-list .conn-time')).toBe('45m');
        q('#connections-list .conn-row').click();
        expect(text('#detail-dl-total')).toBe(formatBytes(500 * 1024 * 1024));
        expect(text('#detail-ul-total')).toBe(formatBytes(1024));
        expect(text('#detail-duration')).toBe('45m');
    });

    it('详情:标题 / 目标地址有退路;没有进程名不显示那一行;链路是「分组 → 节点」', () => {
        expect(conns.connDetailNames(conn('a', { host: 'a.example.com', ip: '203.0.113.5', port: '993' })))
            .toEqual({ heading: 'a.example.com', destination: '203.0.113.5:993' });
        expect(conns.connDetailNames(conn('b', { ip: '203.0.113.6', port: '993' })))
            .toEqual({ heading: '203.0.113.6', destination: '203.0.113.6:993' });
        expect(conns.connDetailNames(conn('c', { remote: '198.51.100.7', port: '993' })))
            .toEqual({ heading: '198.51.100.7', destination: '198.51.100.7:993' });
        conns.applySnapshot(snapshot([conn('d', { ip: '203.0.113.8', chains: ['日本 02', 'AI 服务'] })]), NOW);
        q('#connections-list .conn-row').click();
        expect(text('#detail-chain')).toBe('AI 服务 → 日本 02');
        expect(q('[data-dialog]').textContent).not.toContain('进程');
    });

    it('⭐ 判据 6:详情的标题 / 编号在弹窗头部,× 用组件自带的(正文里没有自画的方块 ×)', () => {
        conns.applySnapshot(snapshot([conn('e', { host: 'e.example.com' })]), NOW);
        q('#connections-list .conn-row').click();
        expect(lastDialogOpts.title).toBe('e.example.com');
        expect(lastDialogOpts.description).toBe('e');
        expect(lastDialogOpts.showClose).not.toBe(false);
        expect(q('#detail-dismiss-btn')).toBeNull();
        expect(q('[data-dialog] h3')).toBeNull();
    });

    it('详情:连接断开 ⇒ 标题旁「已断开」、数字停住、关闭按钮撤掉', () => {
        conns.applySnapshot(snapshot([conn('a', { host: 'a.example.com', dl: 2048 })]), NOW);
        q('#connections-list .conn-row').click();
        const total = text('#detail-dl-total');
        conns.applySnapshot(snapshot([]), NOW + 2000);
        expect(q('#detail-status').classList.contains('hidden')).toBe(false);
        expect(text('#detail-status')).toBe('已断开');
        expect(q('#detail-close-btn')).toBeNull();
        expect(text('#detail-dl-total')).toBe(total);
    });

    it('⭐ 内核连不上 ⇒ 列表与顶部数字清空;回来后照常', async () => {
        conns.applySnapshot(snapshot([conn('a')], 1000, 1000), NOW);
        expect(rows()).toEqual(['a']);
        getConnections.mockRejectedValueOnce(new Error('core down'));
        await vi.advanceTimersByTimeAsync(2000);
        expect(rows()).toEqual([]);
        expect(q('#connections-list [data-conn-empty]')).not.toBeNull();
        expect(text('#stat-total')).toBe('0');
        expect(text('#stat-dl-total')).toBe(formatBytes(0));
        getConnections.mockResolvedValueOnce(snapshot([conn('b')], 10, 10));
        await vi.advanceTimersByTimeAsync(2000);
        expect(rows()).toEqual(['b']);
    });

    it('同一条连接的行原地更新(不重建),行的点击与 ⊘ 一个委托监听', async () => {
        conns.applySnapshot(snapshot([conn('a', { dl: 0 })]), NOW);
        const first = q('#connections-list .conn-row');
        conns.applySnapshot(snapshot([conn('a', { dl: 4096 })]), NOW + 2000);
        expect(q('#connections-list .conn-row')).toBe(first);
        expect(text('#connections-list .conn-dl')).toBe(`↓ ${formatSpeed(2048)}`);
        getConnections.mockResolvedValueOnce(snapshot([]));
        q('#connections-list .conn-row-close').click();
        await vi.advanceTimersByTimeAsync(0);
        expect(closeConnectionById).toHaveBeenCalledWith('a', 'manual_targeted');
        expect(q('[data-dialog]')).toBeNull();   // ⊘ 不顺带打开详情
    });

    it('刷新:取数时图标转圈;自动刷新正在跑时等它结束,不丢掉这次点击', async () => {
        /** @type {(v: any) => void} */
        let release = () => {};
        getConnections.mockImplementationOnce(() => new Promise((r) => { release = r; }));
        await vi.advanceTimersByTimeAsync(2000);   // 自动刷新开始,挂着
        getConnections.mockResolvedValueOnce(snapshot([conn('fresh')]));
        q('#refresh-conns-btn').click();
        expect(q('#conns-refresh-icon').classList.contains('animate-spin')).toBe(true);
        release(snapshot([conn('stale')]));
        await vi.advanceTimersByTimeAsync(0);
        expect(rows()).toEqual(['fresh']);
        expect(q('#conns-refresh-icon').classList.contains('animate-spin')).toBe(false);
    });
});

describe('时长与节点颜色', () => {
    it('时长有小时、天', () => {
        expect(conns.fmtDuration(5_000)).toBe('5s');
        expect(conns.fmtDuration(45 * MIN + 26_000)).toBe('45m 26s');
        expect(conns.fmtDuration(180 * MIN + 5_000)).toBe('3h');
        expect(conns.fmtDuration(125 * MIN)).toBe('2h 5m');
        expect(conns.fmtDuration(27 * 60 * MIN)).toBe('1d 3h');
    });

    it('节点颜色只看内核的出站类型,不按名字里的英文词猜', () => {
        expect(conns.getNodeColorClass('DIRECT')).toContain('emerald');
        expect(conns.getNodeColorClass('REJECT')).toContain('rose');
        expect(conns.getNodeColorClass('REJECT-DROP')).toContain('rose');
        expect(conns.getNodeColorClass('HK direct-line 01')).toContain('accent');
        expect(conns.getNodeColorClass('no-reject 02')).toContain('accent');
    });
});
