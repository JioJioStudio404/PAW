// @ts-check
/**
 * IP-info data layer (doc 88) — reusable, framework-agnostic.
 *
 * Ported from CVR's `getIpInfo` (clash-verge-rev/src/services/api.ts): a list of free
 * IP-geo services, shuffled and tried in order, first success wins, each normalized to a
 * common {@link IpInfo} shape via a per-service mapping (mappings copied verbatim).
 *
 * The ONE deviation from CVR: the HTTP GET goes through our Rust `ip_info_fetch` command
 * (reqwest via the active node's proxy port) instead of CVR's `@tauri-apps/plugin-http`
 * fetch — so the result is the true EXIT IP even when the system proxy / TUN are off
 * (doc 88 §二). Correctness of "this is my exit IP" is guaranteed by the proxy transport,
 * NOT by cross-checking services (same trade-off as CVR).
 *
 * @module utils/ip-info
 */
import { GEOIP } from '@jiojiopaw/shared';
import { invoke } from '../api.js';

/**
 * @typedef {Object} IpInfo
 * @property {string} ip
 * @property {string} country_code   ISO 3166-1 alpha-2 (lowercase it before flagUrl)
 * @property {string} country
 * @property {string} region
 * @property {string} city
 * @property {string} organization       ISP / 服务商
 * @property {number} asn
 * @property {string} asn_organization   组织
 * @property {number} longitude
 * @property {number} latitude
 * @property {string} timezone
 */

/**
 * @typedef {Object} ServiceConfig
 * @property {string} url
 * @property {(data: any) => IpInfo} mapping
 */

/** @type {ServiceConfig[]} 6 services + field mappings — ported verbatim from CVR. */
const IP_CHECK_SERVICES = [
    {
        url: 'https://api.ip.sb/geoip',
        mapping: (/** @type {any} */ data) => ({
            ip: data.ip || '',
            country_code: data.country_code || '',
            country: data.country || '',
            region: data.region || '',
            city: data.city || '',
            organization: data.organization || data.isp || '',
            asn: data.asn || 0,
            asn_organization: data.asn_organization || '',
            longitude: data.longitude || 0,
            latitude: data.latitude || 0,
            timezone: data.timezone || '',
        }),
    },
    {
        url: 'https://ipapi.co/json',
        mapping: (/** @type {any} */ data) => ({
            ip: data.ip || '',
            country_code: data.country_code || '',
            country: data.country_name || '',
            region: data.region || '',
            city: data.city || '',
            organization: data.org || '',
            asn: data.asn ? parseInt(String(data.asn).replace('AS', ''), 10) : 0,
            asn_organization: data.org || '',
            longitude: data.longitude || 0,
            latitude: data.latitude || 0,
            timezone: data.timezone || '',
        }),
    },
    {
        url: 'https://api.ipapi.is/',
        mapping: (/** @type {any} */ data) => ({
            ip: data.ip || '',
            country_code: data.location?.country_code || '',
            country: data.location?.country || '',
            region: data.location?.state || '',
            city: data.location?.city || '',
            organization: data.asn?.org || data.company?.name || '',
            asn: data.asn?.asn || 0,
            asn_organization: data.asn?.org || '',
            longitude: data.location?.longitude || 0,
            latitude: data.location?.latitude || 0,
            timezone: data.location?.timezone || '',
        }),
    },
    {
        url: 'https://ipwho.is/',
        mapping: (/** @type {any} */ data) => ({
            ip: data.ip || '',
            country_code: data.country_code || '',
            country: data.country || '',
            region: data.region || '',
            city: data.city || '',
            organization: data.connection?.org || data.connection?.isp || '',
            asn: data.connection?.asn || 0,
            asn_organization: data.connection?.isp || '',
            longitude: data.longitude || 0,
            latitude: data.latitude || 0,
            timezone: data.timezone?.id || '',
        }),
    },
    {
        url: 'https://ip.api.skk.moe/cf-geoip',
        mapping: (/** @type {any} */ data) => ({
            ip: data.ip || '',
            country_code: data.country || '',
            country: data.country || '',
            region: data.region || '',
            city: data.city || '',
            organization: data.asOrg || '',
            asn: data.asn || 0,
            asn_organization: data.asOrg || '',
            longitude: data.longitude || 0,
            latitude: data.latitude || 0,
            timezone: data.timezone || '',
        }),
    },
    {
        url: 'https://get.geojs.io/v1/ip/geo.json',
        mapping: (/** @type {any} */ data) => ({
            ip: data.ip || '',
            country_code: data.country_code || '',
            country: data.country || '',
            region: data.region || '',
            city: data.city || '',
            organization: data.organization_name || '',
            asn: data.asn || 0,
            asn_organization: data.organization_name || '',
            longitude: Number(data.longitude) || 0,
            latitude: Number(data.latitude) || 0,
            timezone: data.timezone || '',
        }),
    },
];

/** @type {(IpInfo & { lastFetchTs: number }) | null} Last successful result (instant paint on re-mount). */
let _cache = null;

/** @returns {(IpInfo & { lastFetchTs: number }) | null} The last successful result, if any. */
export function getCachedIpInfo() {
    return _cache;
}

/**
 * Drop the cached result so the next read re-queries the network.
 *
 * The cache exists to paint instantly on re-mount, but it is keyed on nothing: after the egress
 * changes (node switch, mode switch, core restart) the cached value describes the PREVIOUS exit
 * and would otherwise be served for up to the full refresh window. Callers that know the egress
 * changed must invalidate it, otherwise the card reports an IP the traffic no longer uses.
 */
export function invalidateIpInfoCache() {
    _cache = null;
}

/**
 * ⭐⭐⭐ **一个只回了 IP、其余字段全空的响应,不算成功。**
 *
 * ⛔ 上一版的接受判据是 `if (data && data.ip)` —— 只看一个字段。真机实测:某个服务
 * 回了 `{"ip":"…"}` 而地理字段全空,于是这一轮**被判成成功**、写进缓存、直接返回,
 * 后面的服务**一个都不试**。用户看到的是 IP 有值、国家/服务商/位置/时区一片「未知」,
 * 右下角 `N/A, 0.00, 0.00`。
 *
 * ⇒ ⭐ **所以问题不是「没有重试机制」** —— 重试机制一直都在(多服务 + 随机顺序 + 循环)。
 * 是**判据太松,重试根本轮不到**。这与之前那一批的形状完全相同:
 * 一个判断写得比它要回答的问题更宽,于是它永远给出「是」。
 *
 * ⚠ 门槛只要**一个**地理字段:各家服务覆盖面不同(有的没有 city,有的没有 asn),
 * 要求太多会把本来可用的响应也扔掉 —— 那是从一个极端跑到另一个极端。
 *
 * @param {IpInfo} info 已映射的结果
 * @returns {boolean} 这份结果是不是「有内容」
 */
function hasGeoSubstance(info) {
    return Boolean(
        info.country_code
        || info.country
        || info.city
        || info.region
        || info.organization
        || info.asn_organization
        || info.timezone
        || info.asn,
    );
}

/**
 * Fetch current exit IP info via the first working service (order shuffled per call, like
 * CVR). Each service's raw body is fetched through the proxy by `ip_info_fetch`, parsed,
 * and mapped.
 *
 * ⭐ 返回条件是「有 IP **且**至少有一个地理字段」({@link hasGeoSubstance})——
 * 只有 IP 的空壳会被记下来、继续试下一个服务。
 *
 * ⚠ 全部服务都只回空壳时**仍然返回那个空壳**(而不是抛错):IP 本身是真的、有用的,
 * 把它一起丢掉等于用一个更差的结果替换一个不完整的结果。
 * ⛔ 但这种结果**不进缓存** —— 缓存的意义是「下次瞬间画出来」,而把一份已知不完整的
 * 数据钉在缓存里,等于让后续 300 秒都读它,刷新也没用。
 *
 * @returns {Promise<IpInfo & { lastFetchTs: number }>}
 */
export async function getIpInfo() {
    const shuffled = [...IP_CHECK_SERVICES].sort(() => Math.random() - 0.5);
    /** @type {unknown} */
    let lastError = null;
    /** @type {(IpInfo & { lastFetchTs: number }) | null} 只回了 IP 的空壳,留作兜底 */
    let thin = null;
    for (const service of shuffled) {
        try {
            const body = /** @type {string} */ (
                await invoke(GEOIP.IP_INFO_FETCH, { url: service.url })
            );
            const data = JSON.parse(body);
            if (data && data.ip) {
                const info = Object.assign(service.mapping(data), { lastFetchTs: Date.now() });
                if (hasGeoSubstance(info)) {
                    _cache = info;
                    return info;
                }
                // 空壳:记下来继续试,**不写缓存**。
                thin = thin || info;
                lastError = new Error(`geo fields missing from ${service.url}`);
                continue;
            }
            lastError = new Error(`invalid response from ${service.url}`);
        } catch (e) {
            lastError = e;
        }
    }
    // 每一家都只给得出 IP —— 那就把 IP 给出去,但别让它冒充一次完整的成功。
    if (thin) return thin;
    throw new Error(
        `all IP services failed: ${lastError ? String(lastError) : 'unknown'}`,
    );
}

/**
 * Look up a SPECIFIC node's server geo (full IP panel) via `ip_info_lookup` (Rust queries
 * ip-api.com through the proxy — ip-api resolves the node's hostname SERVER-SIDE, so a domain
 * that's GFW-poisoned locally still geolocates; it's the NODE's server location, not the current
 * exit). Mapped from ip-api.com fields, which MUST stay in sync with the Rust command's service.
 * Throws on failure.
 * @param {string} server @returns {Promise<IpInfo>}
 */
export async function getIpInfoForServer(server) {
    const body = /** @type {string} */ (await invoke(GEOIP.IP_INFO_LOOKUP, { server }));
    const data = JSON.parse(body);
    if (!data || data.status !== 'success') {
        throw new Error((data && data.message) || 'geo lookup failed');
    }
    return {
        ip: data.query || '',
        country_code: data.countryCode || '',
        country: data.country || '',
        region: data.regionName || '',
        city: data.city || '',
        organization: data.isp || '',
        asn: data.as ? (parseInt(String(data.as).replace(/^AS/i, ''), 10) || 0) : 0,
        asn_organization: data.asname || data.org || '',
        longitude: Number(data.lon) || 0,
        latitude: Number(data.lat) || 0,
        timezone: data.timezone || '',
    };
}
