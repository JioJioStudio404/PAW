#!/usr/bin/env node
/**
 * ⭐ 服务子分组 ⇄ 解锁测试 ⇄ 预设规则 是同一组服务 —— 三处各自漂移时这里红。
 *
 * 1. 解锁测试的每一项(`media_unlock.rs` 的 `CATALOG`)都在下表 {@link UNLOCK}:要么对应一个服务子分组
 *    (`preset.rs` 的 `SERVICES`),要么写明为什么不提供子分组 —— 加了解锁项却没决定它的子分组 ⇒ 红;
 * 2. 每个服务子分组要么对应一个解锁项,要么登记在 {@link NO_CHECK}(写明为什么不做检测);
 *    两边都有 ⇒ 红(登记表过期);
 * 3. 表里登记的检测域名都真的出现在解锁检测的源码里(源码换了地址、表没跟 ⇒ 红);
 * 4. ⭐ 有随包 `GeoSite.dat` 时(CI 带 `--require`,在取完随包资产之后):按预设规则的顺序给每个检测域名找第一条
 *    命中,必须落到这个服务的子分组 —— 规则库更新、规则顺序变了、检测换了地址,只要有一项对不上就红(§9.1)。
 *    唯一的例外写在表里(`lands`):Apple TV+ 的检测用苹果共用的地区服务,落在 Apple 分组(卡片上写明,M8)。
 *    {@link NO_CHECK} 的代表域名与 {@link LANDING} 的边界域名同样按规则顺序核对落点。
 *
 * 用法:`node packages/scripts/check-preset-services.js [--require] [path/to/GeoSite.dat]`
 * 每次运行先跑 {@link selfTest}:一个从未被证明会红的守卫不是守卫。
 */
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..', '..');
const PRESET = join(ROOT, 'crates', 'core', 'src', 'config', 'preset.rs');
const UNLOCK_RS = join(ROOT, 'apps', 'desktop', 'src-tauri', 'src', 'core', 'media_unlock.rs');
const UNLOCK_DIR = join(ROOT, 'apps', 'desktop', 'src-tauri', 'src', 'core', 'media_unlock');
const args = process.argv.slice(2);
const requireFile = args.includes('--require');
const datPath = args.find((a) => !a.startsWith('--')) || join(ROOT, 'apps', 'desktop', 'src-tauri', 'bundled', 'GeoSite.dat');

const DOMESTIC = '国内服务:走国内直连,不需要子分组';

/**
 * 解锁测试的每一项 → 它的服务子分组(`null` = 不提供,写原因)与检测实际访问的域名。
 * `lands` = 预期落到的分组(只给有说明的例外)。
 * @type {Record<string, { service: string|null, domains: string[], why?: string, lands?: string }>}
 */
export const UNLOCK = {
    'ChatGPT iOS': { service: 'OpenAI', domains: ['ios.chat.openai.com', 'chat.openai.com', 'api.openai.com'] },
    'ChatGPT Web': { service: 'OpenAI', domains: ['chat.openai.com', 'api.openai.com'] },
    Claude: { service: 'Claude', domains: ['claude.ai'] },
    Copilot: { service: 'Copilot', domains: ['copilot.microsoft.com'] },
    Perplexity: { service: 'Perplexity', domains: ['www.perplexity.ai'] },
    Grok: { service: 'Grok', domains: ['grok.com'] },
    Mistral: { service: 'Mistral', domains: ['chat.mistral.ai'] },
    Netflix: { service: 'Netflix', domains: ['www.netflix.com', 'api.fast.com'] },
    'Disney+': { service: 'Disney+', domains: ['www.disneyplus.com', 'disney.api.edge.bamgrid.com'] },
    'Prime Video': { service: 'Prime Video', domains: ['www.primevideo.com'] },
    'YouTube Premium': { service: 'YouTube', domains: ['www.youtube.com'] },
    'HBO Max': { service: 'HBO Max', domains: ['www.max.com', 'www.hbomax.com', 'default.any-any.prd.api.max.com'] },
    'Hulu 日本': { service: 'Hulu 日本', domains: ['id.hulu.jp'] },
    'Paramount+': { service: 'Paramount+', domains: ['www.paramountplus.com'] },
    'Apple TV+': {
        service: 'Apple TV+',
        domains: ['gspe1-ssl.ls.apple.com'],
        lands: 'Apple',
        why: '检测用苹果所有服务共用的地区服务(tv.apple.com 不随出口变化,10-07 实测);卡片上写明它反映 Apple 分组的节点(M8)',
    },
    DAZN: { service: 'DAZN', domains: ['startup.core.indazn.com'] },
    Crunchyroll: { service: 'Crunchyroll', domains: ['www.crunchyroll.com'] },
    'iQIYI 国际版': { service: 'iQIYI 国际版', domains: ['www.iq.com'] },
    Peacock: { service: 'Peacock', domains: ['www.peacocktv.com'] },
    NBC: { service: 'NBC', domains: ['www.nbc.com', 'geolocation.digitalsvc.apps.nbcuni.com'] },
    'Sling TV': { service: 'Sling TV', domains: ['p-geo.movetv.com'] },
    fuboTV: { service: 'fuboTV', domains: ['www.fubo.tv', 'api.fubo.tv'] },
    Philo: { service: 'Philo', domains: ['content-us-east-2-fastly-b.www.philo.com'] },
    Starz: { service: 'Starz', domains: ['www.starz.com', 'auth.starz.com'] },
    Tubi: { service: 'Tubi', domains: ['tubitv.com', 'gdpr.tubi.tv'] },
    'Pluto TV': { service: 'Pluto TV', domains: ['pluto.tv'] },
    Spotify: { service: 'Spotify', domains: ['www.spotify.com'] },
    'YouTube Music': { service: 'YouTube', domains: ['music.youtube.com'], why: '与 YouTube 共用域名 ⇒ 归 YouTube 子分组' },
    TikTok: { service: 'TikTok', domains: ['www.tiktok.com'] },
    Steam: { service: 'Steam', domains: ['store.steampowered.com'] },
    'Epic Games': { service: 'Epic Games', domains: ['store.epicgames.com'] },
    Ubisoft: { service: 'Ubisoft', domains: ['store.ubisoft.com'] },
    'Humble Bundle': { service: 'Humble Bundle', domains: ['www.humblebundle.com'] },
    Coinbase: { service: 'Coinbase', domains: ['www.coinbase.com'] },
    OKX: { service: 'OKX', domains: ['www.okx.com'] },
    Kraken: { service: 'Kraken', domains: ['www.kraken.com'] },
    'Crypto.com': { service: 'Crypto.com', domains: ['crypto.com'] },
    PayPal: { service: 'PayPal', domains: ['www.paypal.com'] },
    'Google Play': { service: 'Google Play', domains: ['play.google.com'] },
    'myTV SUPER': { service: 'myTV SUPER', domains: ['www.mytvsuper.com'] },
    'TVB Anywhere+': { service: 'TVB Anywhere+', domains: ['uapisfm.tvbanywhere.com.sg'] },
    ViuTV: { service: 'ViuTV', domains: ['api.viu.now.com'] },
    'HOY TV': { service: 'HOY TV', domains: ['hoytv-live-stream.hoy.tv'] },
    RTHK: { service: 'RTHK', domains: ['rthktv31-live.akamaized.net'], why: '直播走公共 CDN,规则按关键字 rthk 认' },
    哔哩哔哩大陆: { service: null, domains: [], why: DOMESTIC },
    哔哩哔哩港澳台: { service: null, domains: [], why: '与大陆哔哩哔哩共用域名,单独分会把大陆的也改走代理' },
    Reddit: { service: 'Reddit', domains: ['www.reddit.com'] },
    Wikipedia: { service: null, domains: [], why: '不是社交媒体:照旧走「节点选择」' },
    Instagram: { service: 'Instagram', domains: ['www.instagram.com'] },
    X: { service: 'X', domains: ['x.com'] },
    腾讯: { service: null, domains: [], why: DOMESTIC },
    阿里巴巴: { service: null, domains: [], why: DOMESTIC },
    网易: { service: null, domains: [], why: DOMESTIC },
    抖音: { service: null, domains: [], why: DOMESTIC },
};

const NO_UNLOCK = '没有可靠的未登录检测(地区限制在账号 / 支付环节才出现),按类别提供子分组';
const DOMESTIC_AI = '国内大模型:不做解锁检测;建了并放了节点才生成子分组,没建时规则不出、走法不变';
const BY_USE = '没有地区解锁可测:子分组用来单独选节点(下载量大或账号有地区限制)';

/**
 * ⭐ 有服务子分组、但不做解锁检测的服务 → 原因 + 代表域名(按规则顺序必须落到它自己的子分组)。
 * @type {Record<string, { domains: string[], why: string }>}
 */
export const NO_CHECK = {
    Antigravity: {
        domains: ['daily-cloudcode-pa.googleapis.com', 'antigravity.google'],
        why: '未登录看不出账号能否使用;域名混在 google-gemini 里 ⇒ 后缀规则排在 Gemini 之前',
    },
    Gemini: {
        domains: ['gemini.google.com'],
        why: '检测取消:网页上的可用标记不等于账号真能用,换节点无效;子分组保留,由用户自行验证',
    },
    'Apple Music': { domains: ['music.apple.com'], why: NO_UNLOCK },
    Xbox: { domains: ['www.xbox.com'], why: NO_UNLOCK },
    PlayStation: { domains: ['store.playstation.com'], why: NO_UNLOCK },
    Nintendo: { domains: ['www.nintendo.com'], why: NO_UNLOCK },
    EA: { domains: ['www.ea.com'], why: NO_UNLOCK },
    'Battle.net': { domains: ['battle.net'], why: NO_UNLOCK },
    'Riot Games': { domains: ['www.riotgames.com'], why: NO_UNLOCK },
    'Rockstar Games': { domains: ['www.rockstargames.com'], why: NO_UNLOCK },
    'GOG.com': { domains: ['www.gog.com'], why: NO_UNLOCK },
    Azure: { domains: ['portal.azure.com'], why: NO_UNLOCK },
    LinkedIn: { domains: ['www.linkedin.com'], why: NO_UNLOCK },
    Facebook: { domains: ['www.facebook.com', 'static.xx.fbcdn.net'], why: NO_UNLOCK },
    WhatsApp: { domains: ['web.whatsapp.com', 'mmg.whatsapp.net'], why: NO_UNLOCK },
    Discord: { domains: ['discord.com', 'cdn.discordapp.com', 'gateway.discord.gg'], why: NO_UNLOCK },
    'Hugging Face': { domains: ['huggingface.co', 'cdn-lfs.hf.co'], why: BY_USE },
    // npm 要排在 GitHub 前(github 分类含 npmjs.com / npmjs.org)
    npm: { domains: ['registry.npmjs.org', 'www.npmjs.com'], why: BY_USE },
    GitHub: { domains: ['github.com', 'raw.githubusercontent.com', 'ghcr.io'], why: BY_USE },
    GitLab: { domains: ['gitlab.com', 'registry.gitlab.com'], why: BY_USE },
    Bitbucket: { domains: ['bitbucket.org', 'bytebucket.org'], why: BY_USE },
    Docker: { domains: ['registry-1.docker.io', 'hub.docker.com', 'production.cloudflare.docker.com'], why: BY_USE },
    PyPI: { domains: ['pypi.org', 'files.pythonhosted.org'], why: BY_USE },
    JetBrains: { domains: ['download.jetbrains.com', 'plugins.jetbrains.com'], why: BY_USE },
    // 国内版、海外版各给一个(海外版要排在 category-ai-!cn 之前才落得到自己的子分组)
    DeepSeek: { domains: ['chat.deepseek.com', 'api.deepseek.com'], why: DOMESTIC_AI },
    GLM: { domains: ['chatglm.cn', 'chat.z.ai'], why: DOMESTIC_AI },
    Kimi: { domains: ['www.kimi.com', 'www.kimi.ai'], why: DOMESTIC_AI },
    MiniMax: { domains: ['www.minimaxi.com', 'www.minimax.io', 'hailuoai.video'], why: DOMESTIC_AI },
    Qwen: { domains: ['www.qianwen.com', 'chat.qwen.ai', 'dashscope-intl.aliyuncs.com'], why: DOMESTIC_AI },
    WorkBuddy: { domains: ['www.workbuddy.cn', 'www.workbuddy.ai', 'tencent.sso.codebuddy.cn'], why: DOMESTIC_AI },
};

/**
 * 规则顺序的边界:相邻服务共用一个分类时,不该被前一条接走的域名。
 * @type {Array<{ domain: string, lands: string, why: string }>}
 */
export const LANDING = [
    { domain: 'cloudcode-pa.googleapis.com', lands: 'Gemini', why: 'Antigravity 的后缀规则只认 daily-cloudcode-pa,不吞 Gemini Code Assist' },
    { domain: 'oauth2.googleapis.com', lands: 'Google', why: '登录域名是 Google 全部产品共用的,不归 Antigravity' },
    { domain: 'x.ai', lands: 'Grok', why: 'xAI 的域名(x 分类里也有)归 Grok,不归社交媒体的 X' },
    // 社交媒体、开发者服务的宽泛规则:只接住原本落到「节点选择」的流量
    { domain: 'threads.net', lands: '社交媒体', why: '社交总分类 category-social-media-!cn' },
    { domain: 'bsky.app', lands: '社交媒体', why: '社交总分类 category-social-media-!cn' },
    { domain: 'www.messenger.com', lands: '社交媒体', why: '社交总分类不含 Messenger,另列 messenger' },
    { domain: 'i.pinimg.com', lands: '社交媒体', why: '社交总分类不含 Pinterest,另列 pinterest' },
    { domain: 'www.snapchat.com', lands: '社交媒体', why: '社交总分类不含 Snapchat,另列 snap' },
    { domain: 'www.tumblr.com', lands: '社交媒体', why: '社交总分类不含 Tumblr,另列 tumblr' },
    { domain: 'line.me', lands: '社交媒体', why: '社交总分类不含 LINE,另列 line' },
    { domain: 'slack.com', lands: '节点选择', why: '不用 category-communication(含 Slack 等办公工具)' },
    { domain: 'zh.wikipedia.org', lands: '节点选择', why: 'Wikipedia 不是社交媒体' },
    { domain: 'crates.io', lands: '开发者服务', why: '开发者总分类 category-dev' },
    { domain: 'www.python.org', lands: '开发者服务', why: 'PyPI 只收 pypi.org / pythonhosted.org,官网由 category-dev 接住' },
    { domain: 'id.atlassian.com', lands: '开发者服务', why: 'Atlassian 共用的登录不归 Bitbucket,由 atlassian 接住' },
    { domain: 'golang.org', lands: 'Google', why: 'Go 在前面的 google 分类已分走,开发者宽泛规则排在它之后' },
    { domain: 'vscode.dev', lands: 'Microsoft', why: 'VS Code 在前面的 microsoft 分类已分走,开发者宽泛规则排在它之后' },
];

// ── 读 Rust 源码 ─────────────────────────────────────────────────────────

/** `pub const IDENT: &str = "名字";` → 名字表。 @param {string} src */
function constNames(src) {
    return Object.fromEntries([...src.matchAll(/pub const (\w+): &str = "([^"]+)";/g)].map((m) => [m[1], m[2]]));
}

/** 一段源码里的 `Match::Site("x")` / `Suffix` / `Keyword` / `Ip`。 @param {string} text */
function matchesIn(text) {
    return [...text.matchAll(/Match::(Site|Suffix|Keyword|Ip)\("([^"]+)"\)/g)].map((m) => ({ kind: m[1].toLowerCase(), value: m[2] }));
}

/**
 * 预设的规则顺序(不含局域网与兜底):广告、服务(按 `SERVICES`)、宽泛规则(按 `BROAD_RULES`)。
 * @param {string} src preset.rs
 * @returns {{ services: Array<{ name: string, parent: string, domestic: boolean }>, rules: Array<{ kind: string, value: string, to: string }> }}
 */
export function presetRules(src) {
    const names = constNames(src);
    const block = src.match(/pub const SERVICES: &\[Service\] = &\[([\s\S]*?)\n\];/);
    if (!block) throw new Error('preset.rs 里找不到 SERVICES —— 判据失去目标');
    const services = [];
    const rules = [];
    // ⭐ `svc_cn(` = 国内大模型(没建子分组时规则不出);以前只认 `svc(`,新写法会被整个漏掉
    const parts = block[1].split(/\b(svc(?:_cn)?)\(/);
    for (let i = 1; i + 1 < parts.length; i += 2) {
        const domestic = parts[i] === 'svc_cn';
        const chunk = parts[i + 1];
        const head = chunk.match(/^\s*"([^"]+)",\s*(\w+),/);
        if (!head) throw new Error(`读不懂的服务项:${chunk.slice(0, 60)}`);
        const parent = names[head[2]];
        if (!parent) throw new Error(`服务 ${head[1]} 的大分组 ${head[2]} 不是组名常量`);
        services.push({ name: head[1], parent, domestic });
        for (const m of matchesIn(chunk)) rules.push({ ...m, to: head[1] });
    }
    const all = src.match(/fn all_rules\(\)[\s\S]*?\n\}/);
    if (!all || !/\(Match::Site\("category-ads-all"\), To::Group\(ADS\)\)[\s\S]*for s in SERVICES/.test(all[0])) {
        throw new Error('all_rules 不再是「广告 → 服务 → 宽泛规则」的顺序 —— 判据失去目标,请更新本脚本');
    }
    const broad = src.match(/const BROAD_RULES: &\[\(Match, To\)\] = &\[([\s\S]*?)\n\];/);
    if (!broad) throw new Error('preset.rs 里找不到 BROAD_RULES —— 判据失去目标');
    const ordered = [{ kind: 'site', value: 'category-ads-all', to: names.ADS }, ...rules];
    for (const m of broad[1].matchAll(/\(Match::(Site|Ip)\("([^"]+)"\),\s*To::(?:Group\((\w+)\)|(Direct))\)/g)) {
        ordered.push({ kind: m[1].toLowerCase(), value: m[2], to: m[4] ? 'DIRECT' : names[m[3]] });
    }
    if (services.length < 30 || ordered.length < services.length + 20) {
        throw new Error(`只读到 ${services.length} 个服务、${ordered.length} 条规则 —— 判据失去目标`);
    }
    return { services, rules: ordered };
}

/** `CATALOG` 里的解锁项名字。 @param {string} src media_unlock.rs */
export function catalogNames(src) {
    const at = src.indexOf('const CATALOG');
    const body = src.slice(at, src.indexOf('];', at));
    const out = [...body.matchAll(/\(\s*"([^"]+)",\s*Category::\w+,/g)].map((m) => m[1]);
    if (out.length !== (body.match(/Category::\w+/g) ?? []).length || out.length < 40) {
        throw new Error(`CATALOG 只认出 ${out.length} 项 —— 判据失去目标`);
    }
    return out;
}

// ── GeoSite(v2fly `GeoSiteList`)───────────────────────────────────────

/** @param {Uint8Array} buf @param {{at: number}} pos */
function varint(buf, pos) {
    let result = 0;
    let mul = 1;
    for (;;) {
        if (pos.at >= buf.length) throw new Error('truncated varint');
        const byte = buf[pos.at++];
        result += (byte & 0x7f) * mul;
        if ((byte & 0x80) === 0) return result;
        mul *= 128;
    }
}

/** 逐个字段:(编号, 线类型, 值)。 @param {Uint8Array} buf */
function* fields(buf) {
    const pos = { at: 0 };
    while (pos.at < buf.length) {
        const key = varint(buf, pos);
        const field = Math.floor(key / 8);
        const wire = key % 8;
        if (wire === 0) yield [field, wire, varint(buf, pos)];
        else if (wire === 2) {
            const n = varint(buf, pos);
            yield [field, wire, buf.subarray(pos.at, pos.at + n)];
            pos.at += n;
        } else if (wire === 1) pos.at += 8;
        else if (wire === 5) pos.at += 4;
        else throw new Error(`unexpected wire type ${wire}`);
    }
}

/**
 * 分类 → 条目(类型 0 关键字 / 1 正则 / 2 根域名 / 3 完整域名,带属性)。
 * @param {Uint8Array} buf @returns {Map<string, Array<{ kind: number, value: string, attrs: string[] }>>}
 */
export function parseSites(buf) {
    const dec = new TextDecoder();
    const out = new Map();
    for (const [f, , entry] of fields(buf)) {
        if (f !== 1 || !(entry instanceof Uint8Array)) continue;
        let code = '';
        const domains = [];
        for (const [ef, , ev] of fields(entry)) {
            if (ef === 1 && ev instanceof Uint8Array) code = dec.decode(ev).toLowerCase();
            else if (ef === 2 && ev instanceof Uint8Array) {
                let kind = 0;
                let value = '';
                const attrs = [];
                for (const [df, , dv] of fields(ev)) {
                    if (df === 1 && typeof dv === 'number') kind = dv;
                    else if (df === 2 && dv instanceof Uint8Array) value = dec.decode(dv).toLowerCase();
                    else if (df === 3 && dv instanceof Uint8Array) {
                        for (const [af, , av] of fields(dv)) if (af === 1 && av instanceof Uint8Array) attrs.push(dec.decode(av).toLowerCase());
                    }
                }
                domains.push({ kind, value, attrs });
            }
        }
        if (code) out.set(code, domains);
    }
    if (out.size === 0) throw new Error('GeoSite.dat 里没有分类');
    return out;
}

/** 内核的 `GEOSITE,<分类[@属性]>` 认不认这个域名。 */
function inCategory(/** @type {Map<string, any[]>} */ sites, /** @type {string} */ cat, /** @type {string} */ domain) {
    const [base, attr] = cat.toLowerCase().split('@');
    for (const e of sites.get(base) || []) {
        if (attr && !e.attrs.includes(attr)) continue;
        if (e.kind === 3 && domain === e.value) return true;
        if (e.kind === 2 && (domain === e.value || domain.endsWith(`.${e.value}`))) return true;
        if (e.kind === 0 && domain.includes(e.value)) return true;
        if (e.kind === 1) {
            try { if (new RegExp(e.value).test(domain)) return true; } catch { /* 内核也认不了的写法 */ }
        }
    }
    return false;
}

/** 按规则顺序找第一条命中:(哪条, 去向);一条都不中 ⇒ 兜底「其他流量」。 */
export function firstHit(/** @type {Map<string, any[]>|null} */ sites, /** @type {Array<{kind: string, value: string, to: string}>} */ rules, /** @type {string} */ domain) {
    for (const r of rules) {
        const hit = r.kind === 'site' ? !!sites && inCategory(sites, r.value, domain)
            : r.kind === 'suffix' ? domain === r.value || domain.endsWith(`.${r.value}`)
                : r.kind === 'keyword' ? domain.includes(r.value)
                    : false;
        if (hit) return { rule: `${r.kind}:${r.value}`, to: r.to };
    }
    return { rule: 'MATCH', to: '其他流量' };
}

// ── 判据 ─────────────────────────────────────────────────────────────────

/**
 * @param {{ preset: string, unlockRs: string, unlockSources: string, sites: Map<string, any[]>|null, noCheck?: typeof NO_CHECK }} corpus
 * @returns {string[]}
 */
export function check({ preset, unlockRs, unlockSources, sites, noCheck = NO_CHECK }) {
    const failures = [];
    const { services, rules } = presetRules(preset);
    const serviceNames = new Set(services.map((s) => s.name));
    const catalog = catalogNames(unlockRs);
    for (const name of catalog) {
        const entry = UNLOCK[name];
        if (!entry) failures.push(`解锁项「${name}」没登记:决定它对应哪个服务子分组(或写明为什么不提供)`);
        else if (entry.service === null && !entry.why) failures.push(`解锁项「${name}」不提供子分组,但没写原因`);
        else if (entry.service !== null && !serviceNames.has(entry.service)) failures.push(`解锁项「${name}」对应的子分组「${entry.service}」不在 SERVICES 里`);
    }
    for (const name of Object.keys(UNLOCK)) {
        if (!catalog.includes(name)) failures.push(`表里的「${name}」已不在解锁测试的 CATALOG 里(删掉这一行)`);
    }
    for (const s of services) {
        const unlocked = Object.values(UNLOCK).some((e) => e.service === s.name);
        const exempt = Object.hasOwn(noCheck, s.name);
        if (!unlocked && !exempt) failures.push(`服务子分组「${s.name}」既没有对应的解锁项,也没登记在 NO_CHECK(写明为什么不做检测)`);
        if (unlocked && exempt) failures.push(`服务子分组「${s.name}」有解锁项,又登记在 NO_CHECK —— 删掉登记`);
    }
    for (const [name, e] of Object.entries(noCheck)) {
        if (!serviceNames.has(name)) failures.push(`NO_CHECK 里的「${name}」已不在 SERVICES 里(删掉这一行)`);
        if (!e.why) failures.push(`NO_CHECK 里的「${name}」没写原因`);
        if (!e.domains.length) failures.push(`NO_CHECK 里的「${name}」没给代表域名(核对不了它的规则落点)`);
        if (!sites) continue;
        for (const d of e.domains) {
            const got = firstHit(sites, rules, d);
            if (got.to !== name) failures.push(`「${name}」的 ${d} 落到「${got.to}」(${got.rule}),应为「${name}」`);
        }
    }
    if (sites) {
        for (const l of LANDING) {
            const got = firstHit(sites, rules, l.domain);
            if (got.to !== l.lands) failures.push(`边界域名 ${l.domain} 落到「${got.to}」(${got.rule}),应为「${l.lands}」(${l.why})`);
        }
    }
    for (const [name, e] of Object.entries(UNLOCK)) {
        for (const d of e.domains) {
            if (!unlockSources.includes(d)) failures.push(`「${name}」登记的检测域名 ${d} 不在解锁检测的源码里(检测换了地址?)`);
        }
        if (!sites || e.service === null) continue;
        const want = e.lands || e.service;
        for (const d of e.domains) {
            const got = firstHit(sites, rules, d);
            if (got.to !== want) failures.push(`「${name}」的 ${d} 落到「${got.to}」(${got.rule}),应为「${want}」`);
        }
    }
    return failures;
}

/** 合成一份有缺陷的输入,证明判据会红。 */
function selfTest() {
    const preset = readFileSync(PRESET, 'utf8');
    const { rules, services } = presetRules(preset);
    // ⓪ `svc_cn(` 写的国内大模型必须被读到(以前的解析只认 `svc(`,会把它们整个漏掉、核对静默放过)
    const domestic = services.filter((s) => s.domestic).map((s) => s.name);
    if (domestic.length !== 6 || !domestic.includes('WorkBuddy')) throw new Error(`selfTest:只读到国内大模型 ${domestic.join('、') || '(无)'}`);
    // ① 把一条服务规则挪到宽泛规则后面 ⇒ 那个服务的域名被宽泛规则先接走
    const moved = rules.filter((r) => r.to !== 'Copilot');
    const copilot = rules.filter((r) => r.to === 'Copilot');
    moved.push(...copilot);
    const fakeSites = new Map([['microsoft', [{ kind: 2, value: 'microsoft.com', attrs: [] }]]]);
    if (firstHit(fakeSites, moved, 'copilot.microsoft.com').to === 'Copilot') throw new Error('selfTest:顺序错了也判对 —— 判据坏了');
    if (firstHit(fakeSites, rules, 'copilot.microsoft.com').to !== 'Copilot') throw new Error('selfTest:正确的顺序判不出 Copilot');
    // ② 解锁项没登记 ⇒ 红
    const unlockRs = readFileSync(UNLOCK_RS, 'utf8').replace('const CATALOG: &[(&str, Category, &str)] = &[', 'const CATALOG: &[(&str, Category, &str)] = &[\n    ("新服务", Category::Streaming, "new"),');
    const failures = check({ preset, unlockRs, unlockSources: '', sites: null });
    if (!failures.some((f) => f.includes('新服务'))) throw new Error('selfTest:没登记的解锁项没报出来');
    // ③ 服务子分组既没解锁项、也没登记 ⇒ 红;④ 有解锁项又登记 ⇒ 红;⑤ 登记了不存在的服务 ⇒ 红
    const realRs = readFileSync(UNLOCK_RS, 'utf8');
    const { Azure: _azure, ...withoutAzure } = NO_CHECK;
    const f3 = check({ preset, unlockRs: realRs, unlockSources: '', sites: null, noCheck: withoutAzure });
    if (!f3.some((f) => f.includes('「Azure」既没有'))) throw new Error('selfTest:没登记的无检测服务没报出来');
    const f4 = check({ preset, unlockRs: realRs, unlockSources: '', sites: null, noCheck: { ...NO_CHECK, Netflix: { domains: ['www.netflix.com'], why: 'x' } } });
    if (!f4.some((f) => f.includes('「Netflix」有解锁项'))) throw new Error('selfTest:有检测又登记没报出来');
    const f5 = check({ preset, unlockRs: realRs, unlockSources: '', sites: null, noCheck: { ...NO_CHECK, 旧服务: { domains: ['old.example'], why: 'x' } } });
    if (!f5.some((f) => f.includes('「旧服务」已不在'))) throw new Error('selfTest:过期的登记没报出来');
    // ⑥ 后缀规则排在分类之后 ⇒ 被分类先接走
    const gemini = new Map([['google-gemini', [{ kind: 2, value: 'googleapis.com', attrs: [] }]]]);
    const anti = rules.filter((r) => r.to === 'Antigravity');
    const late = [...rules.filter((r) => r.to !== 'Antigravity'), ...anti];
    if (firstHit(gemini, late, 'daily-cloudcode-pa.googleapis.com').to === 'Antigravity') throw new Error('selfTest:Antigravity 排在 Gemini 之后也判对');
    if (firstHit(gemini, rules, 'daily-cloudcode-pa.googleapis.com').to !== 'Antigravity') throw new Error('selfTest:正确的顺序判不出 Antigravity');
    // ⑦ npm 排到 GitHub 后 ⇒ 被 github 分类(含 npm)先接走
    const npmSites = new Map([
        ['github', [{ kind: 2, value: 'npmjs.org', attrs: [] }]],
        ['npmjs', [{ kind: 2, value: 'npmjs.org', attrs: [] }]],
    ]);
    const npmLate = [...rules.filter((r) => r.to !== 'npm'), ...rules.filter((r) => r.to === 'npm')];
    if (firstHit(npmSites, npmLate, 'registry.npmjs.org').to === 'npm') throw new Error('selfTest:npm 排在 GitHub 之后也判对');
    if (firstHit(npmSites, rules, 'registry.npmjs.org').to !== 'npm') throw new Error('selfTest:正确的顺序判不出 npm');
    // ⑧ 社交宽泛规则挪到 geolocation-!cn 之后 ⇒ 被它先接走,落「节点选择」
    const socialSites = new Map([
        ['category-social-media-!cn', [{ kind: 2, value: 'threads.net', attrs: [] }]],
        ['geolocation-!cn', [{ kind: 2, value: 'threads.net', attrs: [] }]],
    ]);
    const social = rules.filter((r) => r.kind === 'site' && r.value === 'category-social-media-!cn');
    if (social.length !== 1) throw new Error('selfTest:读不到社交总分类那条宽泛规则');
    const socialLate = [...rules.filter((r) => !social.includes(r)), ...social];
    if (firstHit(socialSites, socialLate, 'threads.net').to === '社交媒体') throw new Error('selfTest:社交规则排在 geolocation-!cn 之后也判对');
    if (firstHit(socialSites, rules, 'threads.net').to !== '社交媒体') throw new Error('selfTest:正确的顺序判不出社交媒体');
}

function main() {
    selfTest();
    const unlockSources = [UNLOCK_RS, ...readdirSync(UNLOCK_DIR).map((f) => join(UNLOCK_DIR, f))]
        .map((f) => readFileSync(f, 'utf8'))
        .join('\n');
    let sites = null;
    if (existsSync(datPath)) sites = parseSites(readFileSync(datPath));
    else if (requireFile) {
        console.error(`✗ GeoSite.dat 不在(${datPath})—— CI 取完随包资产之后它必须在。`);
        process.exit(1);
    }
    const failures = check({ preset: readFileSync(PRESET, 'utf8'), unlockRs: readFileSync(UNLOCK_RS, 'utf8'), unlockSources, sites });
    if (failures.length) {
        console.error(`✗ 服务子分组 ⇄ 解锁测试 ⇄ 预设规则 对不上(${failures.length} 处):`);
        for (const f of failures) console.error(`  - ${f}`);
        process.exit(1);
    }
    console.log(`OK — 服务子分组、解锁测试、预设规则一致${sites ? '(含随包 GeoSite.dat 的域名核对)' : '(本地没有 GeoSite.dat,跳过域名核对;CI 带 --require 会真查)'}`);
}

if (process.argv[1]?.replace(/\\/g, '/').endsWith('/check-preset-services.js')) {
    main();
}
