// @ts-check
/**
 * ⭐ 第一部分 · 预设分组在界面上的样子:按界面语言显示的名字、图标、一句说明。
 *
 * - **只改显示**(D-1a):组名是内核配置里的键,也是记住选择的依据 —— 这里绝不改名。
 *   名单与 `crates/core/src/config/preset.rs` 的 `GROUP_NAMES` + `SERVICES`(服务子分组)一致
 *   (守卫:preset-groups.test.js)。
 * - 品牌分组(Telegram / Google / Microsoft / Apple)名字就是品牌名,不翻译;图标用随包的品牌图标。
 * - 不在名单里的分组(机场订阅自带的)名字原样、用通用「分组」图标(D-4)。
 * - 功能图标是本项目自绘的线条图标(跟随文字颜色),不涉及第三方许可证。
 * - ⭐ 服务子分组的图标就是解锁测试的图标(同一份文件,`assets/unlock-logos/`);名字是品牌名,不翻译。
 *   没有解锁检测的服务用分组图标表里的同名图标(`icon` = 表里的 id)。
 * - ⭐ 不在名单里的分组(机场订阅自带的)按组名关键字配知名网站的图标(`group-icon-table.js`,
 *   随包、离线),开头是国旗的用国旗,再按类别关键字用上面的线条图标。不能手动选图标。
 *   显示名去掉开头的 emoji(图标已经替它表达了,Q14);**组名本身不变**。
 * @module ui/preset-groups
 */
import { t } from '../i18n.js';
import { CATEGORY_KEYWORDS, GROUP_ICONS, ICON_THEME } from './group-icon-table.js';

/** @param {string} body */
const line = (body) =>
    `<svg class="w-4 h-4" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${body}</svg>`;

/** 匹配不到预设的分组用的通用图标(D-4:不出现空白)。 */
export const GENERIC_GROUP_ICON = line('<path d="m12 3 9 5-9 5-9-5z"/><path d="m3 13 9 5 9-5"/>');

/**
 * @typedef {{ label?: string, desc?: string, svg?: string, logo?: string, icon?: string }} PresetGroupView
 * `label` / `desc` = i18n 键(没有 `label` ⇒ 显示组名本身,品牌名不翻译);`logo` = assets/unlock-logos 下的文件名;
 * `icon` = `group-icon-table.js` 里的 id(没有解锁检测的服务子分组用)。
 */

/** @type {Readonly<Record<string, PresetGroupView>>} */
export const PRESET_GROUPS = Object.freeze({
    节点选择: { label: 'presetGroupMain', desc: 'presetGroupMainDesc', svg: line('<circle cx="12" cy="12" r="9"/><path d="m15.5 8.5-2 5-5 2 2-5z"/>') },
    自动选择: { label: 'presetGroupAuto', desc: 'presetGroupAutoDesc', svg: line('<path d="M13 2 4 14h7l-1 8 9-12h-7z"/>') },
    'AI 服务': { label: 'presetGroupAi', desc: 'presetGroupAiDesc', svg: line('<path d="M12 3l1.8 4.7 4.7 1.8-4.7 1.8L12 16l-1.8-4.7L5.5 9.5l4.7-1.8z"/><path d="M19 15l.8 2.2 2.2.8-2.2.8L19 21l-.8-2.2-2.2-.8 2.2-.8z"/>') },
    流媒体: { label: 'presetGroupMedia', desc: 'presetGroupMediaDesc', svg: line('<rect x="3" y="5" width="18" height="14" rx="2"/><path d="m10 9 5 3-5 3z"/>') },
    社交媒体: { label: 'presetGroupSocial', desc: 'presetGroupSocialDesc', svg: line('<path d="M14 9a2 2 0 0 1-2 2H6l-4 4V4a2 2 0 0 1 2-2h8a2 2 0 0 1 2 2z"/><path d="M18 9h2a2 2 0 0 1 2 2v11l-4-4h-6a2 2 0 0 1-2-2v-1"/>') },
    Telegram: { desc: 'presetGroupTelegramDesc', logo: 'telegram.svg' },
    支付金融: { label: 'presetGroupFinance', desc: 'presetGroupFinanceDesc', svg: line('<rect x="3" y="5" width="18" height="14" rx="2"/><path d="M3 10h18M7 15h4"/>') },
    Google: { desc: 'presetGroupGoogleDesc', logo: 'google.svg' },
    Microsoft: { desc: 'presetGroupMicrosoftDesc', logo: 'microsoft.svg' },
    Apple: { desc: 'presetGroupAppleDesc', logo: 'apple.svg' },
    开发者服务: { label: 'presetGroupDev', desc: 'presetGroupDevDesc', svg: line('<path d="m16 18 6-6-6-6"/><path d="m8 6-6 6 6 6"/>') },
    游戏平台: { label: 'presetGroupGames', desc: 'presetGroupGamesDesc', svg: line('<rect x="2" y="7" width="20" height="10" rx="5"/><path d="M7 10v4M5 12h4"/><path d="M16 11h.01M18 13h.01"/>') },
    国内直连: { label: 'presetGroupDomestic', desc: 'presetGroupDomesticDesc', svg: line('<path d="M3 11 12 4l9 7"/><path d="M5 10v10h14V10"/>') },
    其他流量: { label: 'presetGroupOthers', desc: 'presetGroupOthersDesc', svg: line('<circle cx="12" cy="12" r="9"/><path d="M8 12h.01M12 12h.01M16 12h.01"/>') },
    广告拦截: { label: 'presetGroupAds', desc: 'presetGroupAdsDesc', svg: line('<path d="M12 3 4 6v6c0 5 3.5 8 8 9 4.5-1 8-4 8-9V6z"/><path d="m9 9 6 6"/>') },
    // ⭐ 服务子分组(组名与顺序同 `preset.rs` 的 `SERVICES`;图标 = 解锁测试的图标,M9)
    OpenAI: { logo: 'chatgpt.svg' },
    Claude: { logo: 'claude.svg' },
    Antigravity: { icon: 'antigravity' },
    Gemini: { logo: 'gemini.svg' },
    Grok: { logo: 'grok.svg' },
    Copilot: { logo: 'copilot.svg' },
    Perplexity: { logo: 'perplexity.svg' },
    Mistral: { logo: 'mistral.svg' },
    'Hugging Face': { icon: 'huggingface' },
    // 国内大模型(没有解锁检测 ⇒ 用图标表里的品牌图标;WorkBuddy 用 theSVG 的应用图标)
    DeepSeek: { icon: 'deepseek' },
    GLM: { icon: 'zhipu' },
    Kimi: { icon: 'kimi' },
    MiniMax: { icon: 'minimax' },
    Qwen: { icon: 'qwen' },
    WorkBuddy: { icon: 'workbuddy' },
    Netflix: { logo: 'netflix.svg' },
    'Hulu 日本': { logo: 'hulu.svg' },
    'Disney+': { logo: 'disney-plus.svg' },
    YouTube: { logo: 'youtube.svg' },
    'Prime Video': { logo: 'prime-video.svg' },
    'HBO Max': { logo: 'hbo-max.svg' },
    'Paramount+': { logo: 'paramount-plus.svg' },
    'Apple TV+': { logo: 'apple-tv.svg' },
    'Apple Music': { icon: 'apple-music' },
    DAZN: { logo: 'dazn.svg' },
    Crunchyroll: { logo: 'crunchyroll.svg' },
    'iQIYI 国际版': { logo: 'iqiyi.svg' },
    Peacock: { logo: 'peacock.svg' },
    NBC: { logo: 'nbc.svg' },
    'Sling TV': { logo: 'sling-tv.svg' },
    fuboTV: { logo: 'fubo-tv.svg' },
    Philo: { logo: 'philo.svg' },
    Starz: { logo: 'starz.svg' },
    Tubi: { logo: 'tubi.svg' },
    'Pluto TV': { logo: 'pluto-tv.svg' },
    Spotify: { logo: 'spotify.svg' },
    'myTV SUPER': { logo: 'mytv-super.svg' },
    'TVB Anywhere+': { logo: 'tvb.svg' },
    ViuTV: { logo: 'viutv.svg' },
    'HOY TV': { logo: 'hoy-tv.svg' },
    RTHK: { logo: 'rthk.svg' },
    // 社交媒体(X / Instagram / Reddit / TikTok 有解锁检测,用它的图标)
    X: { logo: 'x.svg' },
    Instagram: { logo: 'instagram.svg' },
    WhatsApp: { icon: 'whatsapp' },
    Facebook: { icon: 'facebook' },
    Discord: { icon: 'discord' },
    Reddit: { logo: 'reddit.svg' },
    TikTok: { logo: 'tiktok.svg' },
    LinkedIn: { icon: 'linkedin' },
    // 开发者服务
    npm: { icon: 'npm' },
    GitHub: { icon: 'github' },
    GitLab: { icon: 'gitlab' },
    Bitbucket: { icon: 'bitbucket' },
    Docker: { icon: 'docker' },
    PyPI: { icon: 'pypi' },
    JetBrains: { icon: 'jetbrains' },
    Steam: { logo: 'steam.svg' },
    'Epic Games': { logo: 'epic-games.svg' },
    Ubisoft: { logo: 'ubisoft.svg' },
    'Humble Bundle': { logo: 'humble-bundle.svg' },
    Xbox: { icon: 'xbox' },
    PlayStation: { icon: 'playstation' },
    Nintendo: { icon: 'nintendo' },
    EA: { icon: 'ea' },
    'Battle.net': { icon: 'battlenet' },
    'Riot Games': { icon: 'riot' },
    'Rockstar Games': { icon: 'rockstar' },
    'GOG.com': { icon: 'gog' },
    PayPal: { logo: 'paypal.svg' },
    OKX: { logo: 'okx.svg' },
    Kraken: { logo: 'kraken.svg' },
    Coinbase: { logo: 'coinbase.svg' },
    'Crypto.com': { logo: 'crypto-com.svg' },
    'Google Play': { logo: 'google-play.svg' },
    Azure: { icon: 'azure' },
});

/** 开头的 emoji(含国旗、变体选择符、连接符)与空白。 */
const LEADING_EMOJI = /^(?:[\p{Extended_Pictographic}\p{Regional_Indicator}\u{FE0F}\u{200D}\u{20E3}\u{1F3FB}-\u{1F3FF}]|\s)+/u;

/** 去掉组名开头的 emoji(Q14);去完是空的 ⇒ 原样。 @param {string} name */
export function stripLeadingEmoji(name) {
    const rest = String(name || '').replace(LEADING_EMOJI, '');
    return rest.trim() ? rest : String(name || '');
}

/** 界面上显示的组名:预设通用组按界面语言;其余(品牌、机场自带的)去掉开头的 emoji,其余原样。 @param {string} name */
export function presetGroupLabel(name) {
    const view = Object.hasOwn(PRESET_GROUPS, name) ? PRESET_GROUPS[name] : null;
    return view?.label ? t(view.label) : stripLeadingEmoji(name);
}

/** 关键字在名字里吗:英文按整词(前后不是字母数字),中文按包含。 @param {string} lower @param {string} keyword */
function hasKeyword(lower, keyword) {
    if (!/[a-z0-9]/.test(keyword)) return lower.includes(keyword);
    let at = lower.indexOf(keyword);
    while (at >= 0) {
        const before = at === 0 ? '' : lower[at - 1];
        const after = lower[at + keyword.length] || '';
        if (!/[a-z0-9]/.test(before) && !/[a-z0-9]/.test(after)) return true;
        at = lower.indexOf(keyword, at + 1);
    }
    return false;
}

/**
 * 按组名关键字找图标:先知名网站,再类别;同一层命中多条 ⇒ 关键字最长的赢(同长取表里靠前的)。
 * @param {string} name
 * @returns {{ kind: 'brand', entry: import('./group-icon-table.js').GroupIconEntry } | { kind: 'category', preset: string } | null}
 */
export function matchGroupIcon(name) {
    const lower = stripLeadingEmoji(name).toLowerCase();
    let best = /** @type {import('./group-icon-table.js').GroupIconEntry|null} */ (null);
    let bestLen = 0;
    for (const entry of GROUP_ICONS) {
        for (const k of entry.keywords) {
            if (k.length > bestLen && hasKeyword(lower, k)) { best = entry; bestLen = k.length; }
        }
    }
    if (best) return { kind: 'brand', entry: best };
    let preset = '';
    bestLen = 0;
    for (const cat of CATEGORY_KEYWORDS) {
        for (const k of cat.keywords) {
            if (k.length > bestLen && hasKeyword(lower, k)) { preset = cat.preset; bestLen = k.length; }
        }
    }
    return preset ? { kind: 'category', preset } : null;
}

/** 组名开头的国旗 ⇒ 两位地区码(小写)。 @param {string} name */
function leadingFlag(name) {
    const m = String(name || '').trimStart().match(/^([\u{1F1E6}-\u{1F1FF}])([\u{1F1E6}-\u{1F1FF}])/u);
    if (!m) return '';
    const a = /** @type {number} */ (m[1].codePointAt(0)) - 0x1f1e6;
    const b = /** @type {number} */ (m[2].codePointAt(0)) - 0x1f1e6;
    return String.fromCharCode(97 + a, 97 + b);
}

/**
 * ⭐ 一个随包图标文件(相对 `assets/`)的 HTML,按 `ICON_THEME` 处理深 / 浅主题下看不清的:
 * 单色黑标按文字颜色着色;单色标上官方色;多色带深色部分的在深色主题换官方浅色版;浅色主题太淡的在浅色主题按文字颜色。
 * 两张图按主题切换时都输出,由样式表按 `html.dark` 只显示一张。只用常量文件名。
 * @param {string} file
 */
export function assetIconHtml(file) {
    const src = `assets/${file}`;
    const theme = Object.hasOwn(ICON_THEME, file) ? ICON_THEME[file] : null;
    const img = (/** @type {string} */ path, /** @type {string} */ extra) => `<img src="${path}" alt="" class="w-4 h-4 object-contain${extra}" draggable="false">`;
    const mask = (/** @type {string} */ extra, /** @type {string} */ color) => `<span class="grp-mono-icon${extra}" style="--grp-icon:url('${src}')${color ? `;color:${color}` : ''}" aria-hidden="true"></span>`;
    switch (theme?.mode) {
        case 'mono': return mask('', '');
        case 'tint': return mask('', theme.color || '');
        case 'mono-light': return img(src, ' grp-on-dark') + mask(' grp-on-light', '');
        case 'swap': return theme.dark ? img(src, ' grp-on-light') + img(`assets/${theme.dark}`, ' grp-on-dark') : img(src, '');
        default: return img(src, '');
    }
}

/** 一个知名网站图标的 HTML:彩色原图用 `<img>`(深浅主题看不清的按 `ICON_THEME`);单色的按文字颜色着色(CSS 遮罩)。只用表里的文件名。 @param {import('./group-icon-table.js').GroupIconEntry} entry */
export function iconEntryHtml(entry) {
    if (entry.mono) return `<span class="grp-mono-icon" style="--grp-icon:url('assets/${entry.file}')" aria-hidden="true"></span>`;
    return assetIconHtml(entry.file);
}

/** 预设分组的一句说明;不是预设分组 ⇒ 空串。 @param {string} name */
export function presetGroupDescription(name) {
    const view = Object.hasOwn(PRESET_GROUPS, name) ? PRESET_GROUPS[name] : null;
    return view?.desc ? t(view.desc) : '';
}

/**
 * 分组图标的 HTML。只用常量与白名单文件名,不含任何外部输入。
 * 顺序:预设分组(大分组的线条 / 品牌图标、服务子分组的解锁测试图标或分组图标表里的图标)> 知名网站关键字 >
 * 开头的国旗 > 类别关键字 > 通用图标。
 * @param {string} name
 */
export function groupIconHtml(name) {
    const view = Object.hasOwn(PRESET_GROUPS, name) ? PRESET_GROUPS[name] : null;
    if (view?.logo) return assetIconHtml(`unlock-logos/${view.logo}`);
    if (view?.icon) {
        const entry = GROUP_ICONS.find((e) => e.id === view.icon);
        if (entry) return iconEntryHtml(entry);
    }
    if (view?.svg) return view.svg;
    const hit = matchGroupIcon(name);
    if (hit?.kind === 'brand') return iconEntryHtml(hit.entry);
    const flag = leadingFlag(name);
    if (flag) return `<img src="assets/flags/${flag}.svg" alt="" class="w-4 h-3 object-cover rounded-[1px]" draggable="false">`;
    if (hit?.kind === 'category') return PRESET_GROUPS[hit.preset]?.svg || GENERIC_GROUP_ICON;
    return GENERIC_GROUP_ICON;
}
