// @ts-check
/**
 * 订阅「伪装客户端」的辅助函数。
 *
 * ⭐ 全局的「订阅客户端伪装」(系统设置里的下拉框 + 开关,早期就有
 * settings.json)已取消 —— 开关关掉与「自动」效果相同。伪装只在各订阅的编辑面板里设;不设 = 「自动」
 * (后端先用默认的 Clash Verge,被机场拒绝时自动换一家并记到这条订阅上)。
 * 以前全局选过的非默认客户端,启动时由后端一次性迁到各订阅上(`adopt_subscription_ua_for_unset`)。
 * ⛔ 前端不再自带默认 UA:默认值只在 Rust `DEFAULT_SUBSCRIPTION_UA` 一处(check:subscription-ua)。
 */

/** 名字(第一个 `/` 之前,小写)→ 家族。 */
const FAMILY_BY_NAME = new Map(/** @type {Array<[string, 'clash-verge' | 'clash-party' | 'flclash' | 'clash-meta-android' | 'shadowrocket' | 'quantumult-x' | 'surge']>} */ ([
    ['clash-verge', 'clash-verge'],
    ['mihomo.party', 'clash-party'],
    ['mihomo-party', 'clash-party'],
    ['flclash', 'flclash'],
    ['shadowrocket', 'shadowrocket'],
    // 自动探测伪装可能把它记成订阅自己的标识(有的机场只认 Android 客户端)。
    ['clashmetaforandroid', 'clash-meta-android'],
    // 只放行 iOS 客户端的机场:自动探测可能记成这两家(回的是它们的专有写法,后端只取节点)。
    ['quantumult%20x', 'quantumult-x'],
    ['quantumult x', 'quantumult-x'],
    ['quantumult-x', 'quantumult-x'],
    ['surge', 'surge'],
    ['surge ios', 'surge'],
    ['surge mac', 'surge'],
]));

/**
 * Which client a stored UA poses as. Knows both the real formats and the legacy
 * ones PAW used to store (`mihomo-party/…`, `Flclash/…`); the backend corrects those on the
 * way out, so they only need to be *recognised* here.
 *
 * ⭐ 按**第一个 `/` 之前的名字**(不分大小写)精确认 —— 与 Rust `fake_client_family` 同一条规则,
 * 两边都对着 `packages/shared/fixtures/fake-client-families.json` 测(以前两边规则不同)。
 * @param {string | null | undefined} ua
 * @returns {'clash-verge' | 'clash-party' | 'flclash' | 'clash-meta-android' | 'shadowrocket' | 'quantumult-x' | 'surge' | null}
 */
export function fakeClientFamily(ua) {
    const name = String(ua || '').trim().toLowerCase().split('/')[0].trim();
    return FAMILY_BY_NAME.get(name) ?? null;
}

/**
 * ⭐ 订阅编辑面板里,这条订阅当前算哪一项:没设 =「自动」(`''`);认得出是哪家 = 那一家;
 * 认不出(含以前全局「自定义」迁过来的)=「自定义」(`'custom'`,原样显示在输入框里)。
 * 返回值必须是 `settings/subscriptions.js` 里 `UA_OPTIONS` 的某个 value(测试核对)。
 * @param {string | null | undefined} ua
 * @returns {'' | 'custom' | NonNullable<ReturnType<typeof fakeClientFamily>>}
 */
export function uaChoiceOf(ua) {
    const s = String(ua || '').trim();
    if (!s) return '';
    return fakeClientFamily(s) || 'custom';
}
