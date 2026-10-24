// @ts-check
/**
 * ⭐ 第二部分三期 §22.6 · 连接详情:命中规则的显示(`rule` + `rulePayload`)。
 *
 * 规则不让改 —— 右键「这个网站以后直连 / 走代理 / 拦截」的快捷规则已删除,只留显示。
 * @module modules/connection-rule-text
 */

/** 行里的命中规则最多显示这么多字(完整的在悬停提示与详情里)。 */
const RULE_BADGE_MAX = 48;

/**
 * 命中的规则:类型 + 内容(`GeoSite openai`、`RuleSet adguard-dns`);没有内容的(`Match`)只写类型。
 * @param {any} conn
 */
export function connRuleText(conn) {
    const rule = String(conn?.rule || 'Match');
    const payload = String(conn?.rulePayload || '').trim();
    return payload ? `${rule} ${payload}` : rule;
}

/** 行里显示的那一截。 @param {any} conn */
export function connRuleBadgeText(conn) {
    const full = connRuleText(conn);
    const chars = [...full];
    return chars.length > RULE_BADGE_MAX ? `${chars.slice(0, RULE_BADGE_MAX - 1).join('')}…` : full;
}
