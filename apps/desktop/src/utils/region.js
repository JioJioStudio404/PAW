// @ts-check
/**
 * Best-effort region detection for proxy nodes, plus local flag image paths.
 *
 * Clash/Mihomo proxies carry no country field, so the country is inferred from
 * the node's display name — the same approach v2rayN / Clash Verge use. Detection
 * is intentionally conservative (emoji and explicit names first; bare 2-letter
 * codes only when UPPERCASE and token-bounded) to avoid false positives like
 * "do" → Dominican Republic or "gr-reality" → Greece.
 *
 * Flags are rendered as local SVG images vendored from `flag-icons` (public domain,
 * served same-origin) — works offline, and works on Windows unlike emoji flags
 * which Windows does not render. See `flagUrl` and doc 31 §10.
 *
 * @module utils/region
 */

/**
 * ISO 3166-1 alpha-2 (lowercase) → name aliases.
 * `zh`: matched as plain substring (CJK is unambiguous).
 * `en`: matched as lowercase substring (kept specific to avoid false hits).
 * The map key doubles as the UPPERCASE 2-letter code recognized in names.
 * @type {Record<string, { zh: string[], en: string[] }>}
 */
const REGION_TABLE = {
    hk: { zh: ['香港', '深港', '沪港', '港岛'], en: ['hong kong', 'hongkong'] },
    mo: { zh: ['澳门', '澳門'], en: ['macau', 'macao'] },
    tw: { zh: ['台湾', '臺灣', '台北', '新北', '彰化', '台中', '高雄'], en: ['taiwan', 'taipei'] },
    jp: { zh: ['日本', '东京', '大阪', '埼玉', '名古屋', '横滨', '京都', '神户', '福冈'], en: ['japan', 'tokyo', 'osaka', 'nagoya', 'yokohama', 'saitama'] },
    kr: { zh: ['韩国', '韓國', '首尔', '首爾', '釜山'], en: ['korea', 'seoul', 'busan'] },
    sg: { zh: ['新加坡', '狮城', '獅城'], en: ['singapore'] },
    us: { zh: ['美国', '美國', '洛杉矶', '硅谷', '圣何塞', '西雅图', '纽约', '芝加哥', '达拉斯', '迈阿密', '凤凰城', '亚特兰大', '拉斯维加斯', '弗里蒙特', '波特兰', '俄勒冈'], en: ['united states', 'america', 'los angeles', 'silicon valley', 'seattle', 'new york', 'san jose', 'dallas', 'chicago', 'miami', 'atlanta', 'ashburn', 'fremont', 'phoenix'] },
    my: { zh: ['马来西亚', '吉隆坡'], en: ['malaysia', 'kuala lumpur'] },
    gb: { zh: ['英国', '英國', '伦敦', '曼彻斯特'], en: ['united kingdom', 'britain', 'london', 'england', 'manchester'] },
    de: { zh: ['德国', '德國', '法兰克福', '柏林', '慕尼黑'], en: ['germany', 'frankfurt', 'berlin', 'munich'] },
    fr: { zh: ['法国', '法國', '巴黎', '马赛'], en: ['france', 'paris', 'marseille'] },
    ru: { zh: ['俄罗斯', '俄羅斯', '莫斯科', '圣彼得堡'], en: ['russia', 'moscow'] },
    in: { zh: ['印度', '孟买', '班加罗尔'], en: ['india', 'mumbai'] },
    vn: { zh: ['越南', '胡志明', '河内'], en: ['vietnam', 'hanoi'] },
    th: { zh: ['泰国', '泰國', '曼谷'], en: ['thailand', 'bangkok'] },
    ph: { zh: ['菲律宾', '菲律賓', '马尼拉'], en: ['philippines', 'manila'] },
    id: { zh: ['印尼', '印度尼西亚', '雅加达'], en: ['indonesia', 'jakarta'] },
    kh: { zh: ['柬埔寨', '金边'], en: ['cambodia', 'phnom penh'] },
    mm: { zh: ['缅甸'], en: ['myanmar'] },
    np: { zh: ['尼泊尔'], en: ['nepal'] },
    lk: { zh: ['斯里兰卡'], en: ['sri lanka'] },
    bd: { zh: ['孟加拉'], en: ['bangladesh'] },
    pk: { zh: ['巴基斯坦'], en: ['pakistan'] },
    kz: { zh: ['哈萨克'], en: ['kazakh'] },
    tr: { zh: ['土耳其', '伊斯坦布尔'], en: ['turkey', 'istanbul'] },
    il: { zh: ['以色列'], en: ['israel'] },
    sa: { zh: ['沙特'], en: ['saudi'] },
    qa: { zh: ['卡塔尔'], en: ['qatar', 'doha'] },
    ca: { zh: ['加拿大', '多伦多', '温哥华', '蒙特利尔'], en: ['canada', 'toronto', 'vancouver', 'montreal'] },
    au: { zh: ['澳大利亚', '澳洲', '悉尼', '墨尔本', '布里斯班'], en: ['australia', 'sydney', 'brisbane', 'perth'] },
    nz: { zh: ['新西兰', '奥克兰'], en: ['new zealand', 'auckland'] },
    ar: { zh: ['阿根廷'], en: ['argentina'] },
    br: { zh: ['巴西', '圣保罗'], en: ['brazil', 'sao paulo'] },
    cl: { zh: ['智利'], en: ['chile'] },
    co: { zh: ['哥伦比亚'], en: ['colombia'] },
    pe: { zh: ['秘鲁'], en: ['peru'] },
    mx: { zh: ['墨西哥'], en: ['mexico'] },
    nl: { zh: ['荷兰', '荷蘭', '阿姆斯特丹'], en: ['netherlands', 'amsterdam'] },
    it: { zh: ['意大利', '米兰', '罗马'], en: ['italy', 'milan'] },
    es: { zh: ['西班牙', '马德里'], en: ['spain', 'madrid'] },
    pt: { zh: ['葡萄牙', '里斯本'], en: ['portugal', 'lisbon'] },
    ch: { zh: ['瑞士', '苏黎世'], en: ['switzerland', 'zurich'] },
    se: { zh: ['瑞典'], en: ['sweden'] },
    no: { zh: ['挪威'], en: ['norway'] },
    dk: { zh: ['丹麦'], en: ['denmark'] },
    fi: { zh: ['芬兰'], en: ['finland'] },
    pl: { zh: ['波兰'], en: ['poland'] },
    cz: { zh: ['捷克'], en: ['czech'] },
    ro: { zh: ['罗马尼亚'], en: ['romania'] },
    hu: { zh: ['匈牙利'], en: ['hungary'] },
    at: { zh: ['奥地利'], en: ['austria', 'vienna'] },
    be: { zh: ['比利时'], en: ['belgium'] },
    ie: { zh: ['爱尔兰'], en: ['ireland', 'dublin'] },
    ua: { zh: ['乌克兰'], en: ['ukraine'] },
    ae: { zh: ['迪拜', '阿联酋', '阿拉伯'], en: ['dubai', 'emirates'] },
    eg: { zh: ['埃及'], en: ['egypt'] },
    za: { zh: ['南非'], en: ['south africa'] },
    ng: { zh: ['尼日利亚'], en: ['nigeria'] },
};

/** UPPERCASE tokens accepted as region codes, plus a couple of aliases.
 * @type {Record<string, string>} */
const CODE_ALIASES = { UK: 'gb', USA: 'us', UAE: 'ae' };
const VALID_CODES = new Set(Object.keys(REGION_TABLE));
/** 2-letter codes that collide with common English words / abbreviations → matched
 *  ONLY via zh/en keywords, never via a bare UPPERCASE token (avoids false positives
 *  like "NO."→Norway, "US-IL"→Israel, "CO."→Colombia). */
const TOKEN_BLOCKLIST = new Set(['no', 'be', 'at', 'co', 'pe', 'il', 'in', 'id', 'it']);

/**
 * Extract a country code from a regional-indicator flag emoji in the string.
 * @param {string} str
 * @returns {string|null} lowercase ISO code, or null
 */
function codeFromFlagEmoji(str) {
    const points = [...str];
    for (let i = 0; i < points.length - 1; i++) {
        const a = points[i].codePointAt(0);
        const b = points[i + 1].codePointAt(0);
        if (a != null && b != null && a >= 0x1f1e6 && a <= 0x1f1ff && b >= 0x1f1e6 && b <= 0x1f1ff) {
            return (
                String.fromCharCode(97 + (a - 0x1f1e6)) + String.fromCharCode(97 + (b - 0x1f1e6))
            );
        }
    }
    return null;
}

/**
 * Infer an ISO 3166-1 alpha-2 (lowercase) country code from a node name.
 * Best-effort: returns null when no confident match.
 * @param {string} name
 * @returns {string|null}
 */
export function countryCodeFromName(name) {
    if (!name || typeof name !== 'string') return null;

    // 1. Embedded flag emoji (most reliable).
    const emoji = codeFromFlagEmoji(name);
    if (emoji) return emoji;

    // 2. Explicit Chinese / English names.
    const lower = name.toLowerCase();
    for (const code of Object.keys(REGION_TABLE)) {
        const { zh, en } = REGION_TABLE[code];
        if (zh.some((k) => name.includes(k))) return code;
        if (en.some((k) => lower.includes(k))) return code;
    }

    // 3. UPPERCASE 2–3 letter region token, bounded by non-letters.
    //    Blocklisted 2-letter codes (English-word collisions) are keyword-only.
    const tokens = name.match(/(?:^|[^A-Za-z])([A-Z]{2,3})(?=[^A-Za-z]|$)/g);
    if (tokens) {
        for (const raw of tokens) {
            const tok = raw.replace(/[^A-Za-z]/g, '');
            if (CODE_ALIASES[tok]) return CODE_ALIASES[tok];
            const lc = tok.toLowerCase();
            if (tok.length === 2 && VALID_CODES.has(lc) && !TOKEN_BLOCKLIST.has(lc)) return lc;
        }
    }

    return null;
}

/**
 * Local SVG asset path for a lowercase ISO country code (doc 31 §10).
 * Flags are vendored from `flag-icons` (4x3, public domain) into `src/assets/flags/`
 * and served same-origin by Tauri (`frontendDist=../src`) — works **offline**, no
 * external CDN, no CSP entry. Unknown codes resolve to a non-existent file → each
 * call site's `img.onerror` falls back to the globe marker.
 * @param {string} code
 * @returns {string}
 */
export function flagUrl(code) {
    return `assets/flags/${code}.svg`;
}
