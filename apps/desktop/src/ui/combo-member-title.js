// @ts-check
/**
 * ⭐ 组合订阅里一个节点的悬停提示:来源、原名、加入日期、订阅最近更新、服务器。
 *
 * 「节点组合」页的组合卡片与「代理节点」页的节点卡片共用这一份文字(一处改两处同步)。代理节点页拿到的
 * 只有运行配置里的节点名 ⇒ [`comboTitlesForActive`] 按正在用的组合把「节点名 → 提示」备好。
 * @module ui/combo-member-title
 */
import { COMMANDS } from '@jiojiopaw/shared';
import { invoke } from '../api.js';
import { t } from '../i18n.js';
import { Bus, Events } from './events.js';

/** 后端给「节点分组」里默认分组的简称(`combo_store.rs` `DEFAULT_GROUP_LABEL`;它也进节点名的重名后缀,
 *  所以后端不翻译)—— 显示时换成界面语言的「默认」。 */
const DEFAULT_GROUP_LABEL = '默认';

/** @param {number|null|undefined} secs */
export function formatComboDate(secs) {
    if (!secs) return '';
    const d = new Date(secs * 1000);
    const pad = (/** @type {number} */ n) => String(n).padStart(2, '0');
    return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`;
}

/** @param {number|null|undefined} secs */
export function formatComboDateTime(secs) {
    if (!secs) return '';
    const d = new Date(secs * 1000);
    const pad = (/** @type {number} */ n) => String(n).padStart(2, '0');
    return `${formatComboDate(secs)} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

/**
 * 一个成员的悬停提示。
 * @param {any} combo `combo_list` 里的一项
 * @param {any} m 它的一个成员
 * @returns {string}
 */
export function comboMemberTitle(combo, m) {
    const source = combo?.sources?.[m.source] || {};
    const lines = [m.name];
    if (source.kind === 'library') {
        const group = m.label === DEFAULT_GROUP_LABEL ? t('nodeGroupUngrouped') : m.label;
        lines.push(t('comboFromGroup', { name: group }));
    }
    else if (source.profile_kind === 'link') lines.push(t('comboFromLink', { name: source.label }));
    else lines.push(t('comboFromFile', { name: source.label }));
    if (m.original_name && m.original_name !== m.name) lines.push(t('comboOriginalName', { name: m.original_name }));
    lines.push(m.added ? t('comboAddedAt', { date: formatComboDate(m.added) }) : t('comboAddedUnknown'));
    if (source.kind === 'profile' && source.last_updated) {
        lines.push(t('comboSourceUpdated', { date: formatComboDateTime(source.last_updated) }));
    }
    lines.push(`${m.server}:${m.port} · ${String(m.node_type || '').toUpperCase()}`);
    return lines.join('\n');
}

/** @type {{ active: string, titles: Map<string, string> } | null} */
let cache = null;
Bus.on(Events.PROFILES_CHANGED, () => { cache = null; });
// 提示是按界面语言拼好的 —— 换语言也作废(审计 A2-P3-8)
Bus.on(Events.LANGUAGE_CHANGED, () => { cache = null; });

/**
 * 正在用的是一份组合订阅时:节点名 → 悬停提示;否则空表。按正在用的档案缓存,档案变了就作废。
 * @returns {Promise<Map<string, string>>}
 */
export async function comboTitlesForActive() {
    /** @type {string} */
    let active = '';
    try {
        active = String((/** @type {any} */ (await invoke(COMMANDS.GET_SETTINGS)))?.last_config || '');
    } catch {
        return new Map();
    }
    if (cache && cache.active === active) return cache.titles;
    /** @type {Map<string, string>} */
    const titles = new Map();
    try {
        const combos = /** @type {any} */ (await invoke(COMMANDS.NODES.COMBO_LIST));
        const combo = Array.isArray(combos) ? combos.find((c) => c?.file === active) : null;
        if (combo) for (const m of combo.members) titles.set(m.name, comboMemberTitle(combo, m));
    } catch {
        return titles;   // 读不到就不显示提示 —— 不影响代理页
    }
    cache = { active, titles };
    return titles;
}
