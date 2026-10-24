/**
 * ⭐⭐⭐ **一个只回了 IP、其余字段全空的响应,不算成功。**
 *
 * ⛔ 真机症状(2026-08-09 截图):IP 信息弹窗里 IP 有值,而
 * 国家 / 自治域 / 服务商 / 组织 / 位置 / 时区 **全是「未知」**,右下角 `N/A, 0.00, 0.00`。
 *
 * 根因是一行判断:`if (data && data.ip)` —— **接受判据只看一个字段**。
 * 于是某个服务只回了 `{"ip":"…"}` 就被判成成功、写进缓存、直接返回,
 * **后面的服务一个都不试**。
 *
 * ⇒ ⭐ 所以问题**不是**「没有重试机制」——重试机制一直都在(多服务 + 随机顺序 + 循环)。
 * 是**判据太松,重试根本轮不到**。与之前那一批的形状完全相同:
 * 一个判断写得比它要回答的问题更宽,于是它永远给出「是」。
 *
 * ⚠ 同一个文件里 `getIpInfoForServer` 用的是 `data.status !== 'success'` ——
 * **两个函数对「成功」的判据宽严不同**。又一次「同一判断两份不同源」。
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const api = vi.hoisted(() => ({
    /** @type {Map<string, any>} url → 该服务返回的 JSON(或抛错) */
    responses: new Map(),
    /** @type {string[]} 实际被打过的 url,顺序即调用顺序 */
    called: [],
}));

vi.mock('../api.js', () => ({
    invoke: vi.fn(async (/** @type {string} */ _cmd, /** @type {any} */ args) => {
        const url = args?.url;
        api.called.push(url);
        const body = api.responses.get(url);
        if (body === undefined) throw new Error(`no stub for ${url}`);
        if (body instanceof Error) throw body;
        return JSON.stringify(body);
    }),
}));
vi.mock('@jiojiopaw/shared', () => ({ GEOIP: { IP_INFO_FETCH: 'ip_info_fetch' } }));

import { getIpInfo, getCachedIpInfo, invalidateIpInfoCache } from './ip-info.js';

/** 一份**有内容**的响应,用 ipwho.is 的字段形状。 */
const FULL = {
    ip: '203.0.113.7',
    country_code: 'JP',
    country: 'Japan',
    region: 'Tokyo',
    city: 'Tokyo',
    connection: { org: 'Example ISP', isp: 'Example ISP', asn: 1234 },
    longitude: 139.69,
    latitude: 35.68,
    timezone: { id: 'Asia/Tokyo' },
};

/** ⛔ 空壳:只有 IP。这正是真机上那一份。 */
const THIN = { ip: '192.0.2.220' };

/** 让**每一家**都回同一份 body。 */
function stubAll(body) {
    api.responses.clear();
    for (const url of [
        'https://api.ip.sb/geoip',
        'https://ipapi.co/json',
        'https://api.ipapi.is/',
        'https://ipwho.is/',
        'https://ip.api.skk.moe/cf-geoip',
        'https://get.geojs.io/v1/ip/geo.json',
    ]) api.responses.set(url, body);
}

beforeEach(() => {
    api.responses.clear();
    api.called = [];
    invalidateIpInfoCache();
});
afterEach(() => { invalidateIpInfoCache(); });

describe('getIpInfo —— 空壳不算成功', () => {
    it('⭐⭐⭐ 每一家都只回 IP ⇒ 六家全部试过,而不是第一家就收工', async () => {
        stubAll(THIN);
        const info = await getIpInfo();
        // 兜底:IP 本身是真的,仍然给出去 —— 把它一起丢掉是用更差的结果换不完整的结果。
        expect(info.ip).toBe('192.0.2.220');
        // ⭐ 这一条才是本判据的核心:重试必须真的发生过。
        expect(api.called.length).toBe(6);
        expect(new Set(api.called).size).toBe(6);
    });

    it('⭐⭐ 空壳**不许进缓存** —— 否则接下来 300 秒都读它,刷新也没用', async () => {
        stubAll(THIN);
        await getIpInfo();
        expect(getCachedIpInfo()).toBeNull();
    });

    it('⭐ 有内容的那一家一出现就收工,并写进缓存', async () => {
        stubAll(THIN);
        api.responses.set('https://ipwho.is/', FULL);
        const info = await getIpInfo();
        expect(info.country_code).toBe('JP');
        expect(info.organization).toBe('Example ISP');
        // 顺序是随机的,所以只断言「它没有把六家都跑完」不成立(命中可能就在最后一家)。
        // 真正承重的是:返回的是**有内容**的那一份,而且它进了缓存。
        expect(getCachedIpInfo()?.ip).toBe('203.0.113.7');
    });

    it('⛔ 一个地理字段就够 —— 门槛不许抬到「字段必须齐全」', async () => {
        // 各家覆盖面不同(有的没 city,有的没 asn)。要求太多会把本来可用的响应也扔掉,
        // 那是从一个极端跑到另一个极端。
        stubAll(THIN);
        api.responses.set('https://ipwho.is/', { ip: '198.51.100.9', timezone: { id: 'Europe/Paris' } });
        const info = await getIpInfo();
        expect(info.ip).toBe('198.51.100.9');
        expect(info.timezone).toBe('Europe/Paris');
    });

    it('每一家都抛错 ⇒ 照旧抛错(不是回一个空壳冒充成功)', async () => {
        stubAll(new Error('offline'));
        await expect(getIpInfo()).rejects.toThrow(/all IP services failed/);
        expect(getCachedIpInfo()).toBeNull();
    });
});
