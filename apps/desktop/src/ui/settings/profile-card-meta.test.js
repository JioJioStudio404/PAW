import { describe, expect, it, vi } from 'vitest';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

import { buildCardMetaRows, isoDate, protocolLabel, protocolMix } from './profile-card-meta.js';

// 定案:订阅文件 / 节点订阅卡 —— 第二行协议分布,第三行节点数 + 右下日期。
const T = {
    subNodeCount: '{n} 个节点',
    subImportedOn: '导入日期',
    subGroupCreatedOn: '分组建立日期',
    subRemoteSourcesHint: '另有 {n} 个远程节点源',
};
const PROTOCOLS = [
    { type: 'vless', count: 239 },
    { type: 'vmess', count: 196 },
    { type: 'ss', count: 155 },
    { type: 'hysteria2', count: 50 },
    { type: 'trojan', count: 30 },
];
// 2026-09-26 12:00 本地时间
const SEP_26 = Math.floor(new Date(2026, 8, 26, 12).getTime() / 1000);

describe('协议分布与日期的写法', () => {
    it('前 3 种上卡片,其余「+N」;悬停列全', () => {
        expect(protocolMix(PROTOCOLS)).toEqual({
            short: 'VLESS 239 · VMess 196 · SS 155  +2',
            full: 'VLESS 239 · VMess 196 · SS 155 · HY2 50 · Trojan 30',
        });
        expect(protocolMix(PROTOCOLS.slice(0, 2))?.short).toBe('VLESS 239 · VMess 196');
        expect(protocolMix([])).toBeNull();
        expect(protocolMix(undefined)).toBeNull();
    });

    it('协议名按约定写法,没列到的类型大写', () => {
        expect(['vless', 'hysteria2', 'wireguard', 'anytls', 'snell'].map(protocolLabel))
            .toEqual(['VLESS', 'HY2', 'WG', 'AnyTLS', 'SNELL']);
    });

    it('日期 YYYY-MM-DD;没有记录就是空串', () => {
        expect(isoDate(SEP_26)).toBe('2026-09-26');
        expect(isoDate(null)).toBe('');
        expect(isoDate(undefined)).toBe('');
    });
});

describe('buildCardMetaRows', () => {
    /** @param {any} configInfo @param {Partial<{kind:'file'|'node', isCurrent:boolean, remoteNodeCount:any}>} [o] */
    const build = (configInfo, o = {}) => buildCardMetaRows({
        kind: o.kind || 'file',
        configInfo,
        isCurrent: o.isCurrent || false,
        t: T,
        remoteNodeCount: o.remoteNodeCount,
    });
    /** @param {HTMLElement|null} row @param {string} attr */
    const part = (row, attr) => /** @type {HTMLElement|null} */ (row?.querySelector(`[${attr}]`) ?? null);

    it('订阅文件:第二行协议分布(悬停全文),第三行左节点数、右导入日期', () => {
        const { row2, row3 } = build({ node_count: 670, protocols: PROTOCOLS, last_updated: SEP_26 });
        expect(part(row2, 'data-protocol-mix')?.textContent).toBe('VLESS 239 · VMess 196 · SS 155  +2');
        expect(part(row2, 'data-protocol-mix')?.title).toContain('Trojan 30');
        expect(part(row3, 'data-node-count')?.textContent).toBe('670 个节点');
        const date = part(row3, 'data-card-date');
        expect(date?.textContent).toBe('2026-09-26');
        expect(date?.title).toBe('导入日期');
        // 日期在右:它是第三行的最后一个元素,且推到右侧
        expect(row3?.lastElementChild).toBe(date);
        expect(date?.className).toContain('ml-auto');
    });

    it('节点订阅:日期是分组建立日期', () => {
        const { row3 } = build({ node_count: 8, protocols: PROTOCOLS.slice(0, 3), last_updated: SEP_26 }, { kind: 'node' });
        expect(part(row3, 'data-card-date')?.title).toBe('分组建立日期');
    });

    it('⭐ 没有记录的日期留空 —— 不画日期,也不拿别的时间冒充', () => {
        const { row3 } = build({ node_count: 58, protocols: PROTOCOLS.slice(0, 1) });
        expect(part(row3, 'data-node-count')?.textContent).toBe('58 个节点');
        expect(part(row3, 'data-card-date')).toBeNull();
    });

    it('没有节点信息也没有日期 ⇒ 第二、三行都不画', () => {
        expect(build({})).toEqual({ row2: null, row3: null });
    });

    it('远程节点源 · 未启用:本地有节点 ⇒「N+」并悬停说明;本地没有 ⇒ 留空', () => {
        const withLocal = build({ node_count: 58, proxy_providers: 2, protocols: PROTOCOLS.slice(0, 1) });
        const cnt = part(withLocal.row3, 'data-node-count');
        expect(cnt?.textContent).toBe('58+ 个节点');
        expect(cnt?.title).toBe('另有 2 个远程节点源');
        expect(build({ node_count: 0, proxy_providers: 2 }).row3).toBeNull();
    });

    it('远程节点源 · 正在使用 ⇒ 显示本地 + 远程的总数', async () => {
        const remoteNodeCount = vi.fn(async () => 120);
        const { row3 } = build({ node_count: 0, proxy_providers: 2 }, { isCurrent: true, remoteNodeCount });
        await vi.waitFor(() => expect(part(row3, 'data-node-count')?.textContent).toBe('120 个节点'));
        expect(part(row3, 'data-node-count')?.hasAttribute('title')).toBe(false);
    });

    it('远程节点源 · 正在使用但读不到 ⇒ 保持「N+」,不写成 0', async () => {
        const remoteNodeCount = vi.fn(async () => null);
        const { row3 } = build({ node_count: 58, proxy_providers: 1 }, { isCurrent: true, remoteNodeCount });
        await Promise.resolve();
        await Promise.resolve();
        expect(remoteNodeCount).toHaveBeenCalledOnce();
        expect(part(row3, 'data-node-count')?.textContent).toBe('58+ 个节点');
    });

    it('没有远程节点源 ⇒ 不去问内核', () => {
        const remoteNodeCount = vi.fn(async () => 1);
        build({ node_count: 3, protocols: PROTOCOLS.slice(0, 1) }, { isCurrent: true, remoteNodeCount });
        expect(remoteNodeCount).not.toHaveBeenCalled();
    });
});

// 接线判据:订阅页真的用上了这两行(订阅页没有渲染装置,这里核源码)。
// ⛔ 回写对照:把第二行改回写死的「本地文件 / 节点订阅」,或不再调用 buildCardMetaRows ⇒ 红。
describe('订阅页接上了新的第二、三行', () => {
    const src = readFileSync(join(dirname(fileURLToPath(import.meta.url)), 'subscriptions.js'), 'utf8');

    it('文件卡与节点分组 / 组合订阅卡都经 buildCardMetaRows 出第二、三行', () => {
        // 组合订阅单列一区(kind 'combo'),卡片内容仍按节点类出
        expect(src).toMatch(/const isNode = kind === 'node' \|\| kind === 'combo';/);
        expect(src).toMatch(/kind === 'file' \|\| isNode(?: \|\| isOpt)?\s*\?\s*buildCardMetaRows\(/);
        expect(src).toMatch(/item\.appendChild\(fileOrNode\.row2\)/);
        expect(src).toMatch(/item\.appendChild\(fileOrNode\.row3\)/);
    });

    it('不再写死与分区标题重复的「本地文件」', () => {
        expect(src).not.toMatch(/subLocalFile/);
    });
});
