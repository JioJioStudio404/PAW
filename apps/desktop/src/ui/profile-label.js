// @ts-check
/**
 * Shared active-profile display label — the SINGLE source used by BOTH the
 * dashboard "current selection" card (ui/current-selection.js) and the
 * subscriptions page (ui/settings/subscriptions.js), so the two can never drift.
 *
 * Resolution order:
 *   1. display_name (named subscriptions / groups)
 *   2. node-default bucket → localized 「未分组」 (never the raw internal name)
 *   3. else strip the .yaml/.yml extension off the raw name
 *   4. else 「—」
 *
 * Pure, read-only string formatting on config metadata — no backend touch.
 *
 * ⭐ 不同种类的配置**同名**时(不分大小写),两边都在显示时加类型后缀
 * 「(订阅)」「(分组)」「(组合)」—— 只改显示,不改真实名字(名字背后挂着文件名、记住的选择等)。
 * 传入 `all`(全部配置)才会判断重名;不传时与以前完全一样。
 *
 * @param {any} cfg  Active profile/config object ({ name, display_name, kind })
 * @param {any} t    Current-language translation table (for the default-bucket label)
 * @param {any[]} [all]  All configs, to detect a same-name profile of another kind
 * @returns {string}
 */
export function profileDisplayLabel(cfg, t, all) {
    const base = baseLabel(cfg, t);
    const tag = profileKindTag(cfg);
    if (!tag || !Array.isArray(all)) return base;
    const key = base.trim().toLowerCase();
    const clash = all.some((/** @type {any} */ other) => {
        const otherTag = profileKindTag(other);
        return otherTag !== null && otherTag !== tag && baseLabel(other, t).trim().toLowerCase() === key;
    });
    if (!clash) return base;
    return `${base}${(t && t[SUFFIX_KEY[tag]]) || SUFFIX_FALLBACK[tag]}`;
}

/** 后缀文案的 i18n 键(写成字面量,孤儿键检查认得出)。 */
const SUFFIX_KEY = { sub: 'profileSuffixSub', group: 'profileSuffixGroup', combo: 'profileSuffixCombo', opt: 'profileSuffixOpt' };
const SUFFIX_FALLBACK = { sub: '（订阅）', group: '（分组）', combo: '（组合）', opt: '（优选）' };

/**
 * ⭐ 是不是优选订阅:元数据 kind,或生成的文件名(`opt-<12 位十六进制>.yaml`)——
 * 与后端 `ip_optimize::commands::is_optimized` 同一规则(用户自己叫 `opt-hk.yaml` 的订阅不算)。
 * @param {any} cfg
 * @returns {boolean}
 */
export function isOptimizedProfile(cfg) {
    if (!cfg) return false;
    return cfg.kind === 'ip-optimized' || /^opt-[0-9a-f]{12}\.yaml$/i.test(String(cfg.name || ''));
}

/**
 * 同名判断按哪一类:订阅链接 / 订阅文件都算「订阅」;链式代理不参与(它的名字按界面语言显示,不会与用户起的名字混淆)。
 * @param {any} cfg
 * @returns {'sub'|'group'|'combo'|'opt'|null}
 */
export function profileKindTag(cfg) {
    if (!cfg || cfg.kind === 'proxy-chain') return null;
    if (isOptimizedProfile(cfg)) return 'opt';
    if (cfg.kind === 'combined') return 'combo';
    if (cfg.kind === 'node-group' || cfg.kind === 'node-default') return 'group';
    return 'sub';
}

/** @param {any} cfg @param {any} t @returns {string} */
function baseLabel(cfg, t) {
    if (!cfg) return '—';
    // 链 profile 的 `display_name` 是后端写死的中文 ⇒ 按 kind 取当前语言的叫法。
    if (cfg.kind === 'proxy-chain') return (t && t.proxyChain) || 'Proxy Chain';
    if (cfg.display_name) return cfg.display_name;
    // ⚠ 兜底字面量必须与 i18n 的 `subNodeDefault` 同步 —— i18n 缺键时它就是用户看到的那个词。
    // 2026-08-18 全局把「未分组」改为「默认」时,这里差点被漏掉(判据 check:default-bucket-name 在守)。
    if (cfg.kind === 'node-default') return (t && t.subNodeDefault) || '默认';
    const name = typeof cfg.name === 'string' ? cfg.name : '';
    return name.replace(/\.(yaml|yml)$/i, '') || '—';
}
