// @ts-check
/**
 * ⭐ 第二部分三期 §22.7 · 分组图标表:知名网站的图标(文件、来源、许可证、匹配关键字)与常见分组名的类别关键字。
 *
 * - **纯数据**,不 import 任何东西:页面(`ui/preset-groups.js`)与取图标的脚本(`packages/scripts/fetch-group-icons.js`)共用。
 * - 图标文件都随包(`assets/group-icons/`,或复用 `assets/unlock-logos/` 里已登记许可证的),离线可用、不发网络请求。
 * - `mono` = 单色图标(simple-icons):按文字颜色着色(CSS 遮罩),深浅主题都看得见;其余是彩色原图。
 * - 关键字一律小写;英文关键字按「整词」匹配(`x` 不会命中 `xbox`),中文按包含匹配。同一个组名命中多条 ⇒ 关键字最长的赢。
 * - 改这张表后跑 `node packages/scripts/fetch-group-icons.js` 取新文件并更新 NOTICE;`--check` 离线核对(CI 也跑)。
 * @module ui/group-icon-table
 */

/** 图标库与固定的版本(取文件用;页面不联网)。 */
export const ICON_SETS = Object.freeze({
    'simple-icons': { license: 'CC0-1.0', version: '16.34.0', home: 'https://github.com/simple-icons/simple-icons' },
    'lobe-icons': { license: 'MIT', version: '1.95.1', home: 'https://github.com/lobehub/lobe-icons' },
    'dashboard-icons': { license: 'Apache-2.0', version: 'adca944175c9a3eb0471f78a4da87f237476d585', home: 'https://github.com/homarr-labs/dashboard-icons' },
    // WorkBuddy 只有这一套开源图标集收了(lobe-icons / simple-icons 都没有);npm 包里是 JS 模块 ⇒ 按仓库提交钉住原始 SVG。
    'thesvg': { license: 'MIT', version: '8d07be9f43d70ea6d66b7a10ab02f27d1f9bacd6', home: 'https://github.com/glincker/thesvg' },
    // 解锁检测页已经随包、已在 assets/unlock-logos/NOTICE.md 登记来源与许可证的图标(这里只复用,不另取)。
    'unlock-logos': { license: 'see assets/unlock-logos/NOTICE.md', version: '', home: '' },
});

/**
 * 知名网站的图标。`file` 相对 `assets/`;`set` + `name` = 来源库里的文件名(unlock-logos 复用的没有 `name`);
 * `license` 冗余写一份,判据逐个核对。
 * @typedef {{ id: string, file: string, set: keyof typeof ICON_SETS, name?: string, license: string, mono?: boolean, label: string, keywords: string[] }} GroupIconEntry
 */

/** @param {string} id @param {string} name @param {string} label @param {string[]} keywords @returns {GroupIconEntry} */
const dash = (id, name, label, keywords) => ({ id, file: `group-icons/${id}.svg`, set: 'dashboard-icons', name, license: 'Apache-2.0', label, keywords });
/** @param {string} id @param {string} name @param {string} label @param {string[]} keywords @returns {GroupIconEntry} */
const lobe = (id, name, label, keywords) => ({ id, file: `group-icons/${id}.svg`, set: 'lobe-icons', name, license: 'MIT', label, keywords });
/** @param {string} id @param {string} name @param {string} label @param {string[]} keywords @returns {GroupIconEntry} */
const simple = (id, name, label, keywords) => ({ id, file: `group-icons/${id}.svg`, set: 'simple-icons', name, license: 'CC0-1.0', mono: true, label, keywords });
/** @param {string} id @param {string} name @param {string} label @param {string[]} keywords @returns {GroupIconEntry} */
const thesvg = (id, name, label, keywords) => ({ id, file: `group-icons/${id}.svg`, set: 'thesvg', name, license: 'MIT', label, keywords });
/** @param {string} id @param {string} file @param {string} license @param {string} label @param {string[]} keywords @returns {GroupIconEntry} */
const reuse =(id, file, license, label, keywords) => ({ id, file: `unlock-logos/${file}`, set: 'unlock-logos', license, label, keywords });

/** @type {ReadonlyArray<GroupIconEntry>} */
export const GROUP_ICONS = Object.freeze([
    // AI
    reuse('openai', 'chatgpt.svg', 'Apache-2.0', 'OpenAI', ['openai', 'chatgpt', 'gpt']),
    reuse('claude', 'claude.svg', 'Apache-2.0', 'Claude', ['claude', 'anthropic']),
    dash('gemini', 'google-gemini', 'Gemini', ['gemini', 'bard']),
    lobe('antigravity', 'antigravity-color', 'Antigravity', ['antigravity']),
    reuse('grok', 'grok.svg', 'Apache-2.0', 'Grok', ['grok', 'xai']),
    reuse('copilot', 'copilot.svg', 'Apache-2.0', 'Copilot', ['copilot']),
    reuse('perplexity', 'perplexity.svg', 'Apache-2.0', 'Perplexity', ['perplexity']),
    reuse('mistral', 'mistral.svg', 'Apache-2.0', 'Mistral', ['mistral']),
    lobe('deepseek', 'deepseek-color', 'DeepSeek', ['deepseek', '深度求索']),
    lobe('kimi', 'kimi-color', 'Kimi', ['kimi', 'moonshot', '月之暗面']),
    lobe('doubao', 'doubao-color', '豆包', ['doubao', '豆包']),
    lobe('qwen', 'qwen-color', '通义千问', ['qwen', '通义', '千问']),
    lobe('zhipu', 'zhipu-color', '智谱', ['zhipu', '智谱', 'chatglm', 'glm']),
    lobe('hunyuan', 'hunyuan-color', '混元', ['hunyuan', '混元']),
    lobe('wenxin', 'wenxin-color', '文心', ['wenxin', '文心', 'ernie']),
    lobe('yuanbao', 'yuanbao-color', '元宝', ['yuanbao', '元宝']),
    lobe('metaai', 'metaai-color', 'Meta AI', ['meta ai', 'llama']),
    lobe('minimax', 'minimax-color', 'MiniMax', ['minimax', '海螺']),
    lobe('poe', 'poe-color', 'Poe', ['poe']),
    simple('openrouter', 'openrouter', 'OpenRouter', ['openrouter']),
    dash('huggingface', 'hugging-face', 'Hugging Face', ['huggingface', 'hugging face']),
    // 影音
    reuse('netflix', 'netflix.svg', 'Apache-2.0', 'Netflix', ['netflix', '奈飞', '网飞']),
    reuse('disney', 'disney-plus.svg', 'Apache-2.0', 'Disney+', ['disney', '迪士尼']),
    dash('youtube-music', 'youtube-music', 'YouTube Music', ['youtube music', 'ytmusic']),
    reuse('youtube', 'youtube.svg', 'Apache-2.0', 'YouTube', ['youtube', '油管']),
    reuse('spotify', 'spotify.svg', 'Apache-2.0', 'Spotify', ['spotify']),
    reuse('tiktok', 'tiktok.svg', 'Apache-2.0', 'TikTok', ['tiktok', '抖音']),
    reuse('prime-video', 'prime-video.svg', 'Apache-2.0', 'Prime Video', ['prime video', 'primevideo', 'amazon prime', '亚马逊']),
    reuse('hbo', 'hbo-max.svg', 'CC0-1.0', 'HBO Max', ['hbo']),
    reuse('hulu', 'hulu.svg', 'Apache-2.0', 'Hulu', ['hulu']),
    reuse('peacock', 'peacock.svg', 'Apache-2.0', 'Peacock', ['peacock']),
    reuse('paramount', 'paramount-plus.svg', 'Apache-2.0', 'Paramount+', ['paramount']),
    reuse('crunchyroll', 'crunchyroll.svg', 'Apache-2.0', 'Crunchyroll', ['crunchyroll']),
    reuse('dazn', 'dazn.svg', 'CC0-1.0', 'DAZN', ['dazn']),
    reuse('apple-tv', 'apple-tv.svg', 'Apache-2.0', 'Apple TV', ['apple tv', 'appletv']),
    dash('apple-music', 'apple-music', 'Apple Music', ['apple music']),
    reuse('bilibili', 'bilibili.svg', 'Apache-2.0', '哔哩哔哩', ['bilibili', '哔哩哔哩', '哔哩', 'b站']),
    reuse('iqiyi', 'iqiyi.svg', 'Public domain', '爱奇艺', ['iqiyi', '爱奇艺']),
    dash('twitch', 'twitch', 'Twitch', ['twitch']),
    simple('niconico', 'niconico', 'niconico', ['niconico', 'nico']),
    dash('emby', 'emby', 'Emby', ['emby']),
    dash('jellyfin', 'jellyfin', 'Jellyfin', ['jellyfin']),
    dash('plex', 'plex', 'Plex', ['plex']),
    simple('tidal', 'tidal', 'TIDAL', ['tidal']),
    simple('soundcloud', 'soundcloud', 'SoundCloud', ['soundcloud']),
    simple('pixiv', 'pixiv', 'pixiv', ['pixiv', 'p站']),
    // 社交与通讯
    reuse('telegram', 'telegram.svg', 'Apache-2.0', 'Telegram', ['telegram', '电报']),
    reuse('x', 'x.svg', 'Apache-2.0', 'X', ['twitter', '推特', 'x']),
    reuse('instagram', 'instagram.svg', 'Apache-2.0', 'Instagram', ['instagram']),
    dash('facebook', 'facebook', 'Facebook', ['facebook', '脸书', 'fb']),
    dash('whatsapp', 'whatsapp', 'WhatsApp', ['whatsapp']),
    simple('threads', 'threads', 'Threads', ['threads']),
    dash('discord', 'discord', 'Discord', ['discord']),
    dash('signal', 'signal', 'Signal', ['signal']),
    simple('line', 'line', 'LINE', ['line']),
    simple('kakaotalk', 'kakaotalk', 'KakaoTalk', ['kakao']),
    reuse('reddit', 'reddit.svg', 'Apache-2.0', 'Reddit', ['reddit']),
    dash('linkedin', 'linkedin', 'LinkedIn', ['linkedin', '领英']),
    dash('pinterest', 'pinterest', 'Pinterest', ['pinterest']),
    simple('wechat', 'wechat', '微信', ['wechat', '微信']),
    simple('weibo', 'sinaweibo', '微博', ['weibo', '微博']),
    simple('zhihu', 'zhihu', '知乎', ['zhihu', '知乎']),
    simple('xiaohongshu', 'xiaohongshu', '小红书', ['xiaohongshu', '小红书', 'rednote']),
    // 平台与工具
    dash('google-play', 'google-play', 'Google Play', ['google play', 'googleplay']),
    reuse('google', 'google.svg', 'Apache-2.0', 'Google', ['google', '谷歌', 'fcm']),
    dash('gmail', 'gmail', 'Gmail', ['gmail']),
    dash('bing', 'microsoft-bing', 'Bing', ['bing', '必应']),
    dash('onedrive', 'microsoft-onedrive', 'OneDrive', ['onedrive']),
    reuse('microsoft', 'microsoft.svg', 'Apache-2.0', 'Microsoft', ['microsoft', '微软', 'outlook', 'teams']),
    dash('azure', 'azure', 'Azure', ['azure']),
    dash('icloud', 'icloud', 'iCloud', ['icloud']),
    dash('app-store', 'app-store', 'App Store', ['app store', 'appstore']),
    reuse('apple', 'apple.svg', 'Apache-2.0', 'Apple', ['apple', '苹果', 'ios', 'macos']),
    simple('github', 'github', 'GitHub', ['github']),
    dash('gitlab', 'gitlab', 'GitLab', ['gitlab']),
    dash('bitbucket', 'bitbucket', 'Bitbucket', ['bitbucket']),
    dash('docker', 'docker', 'Docker', ['docker']),
    // npm / PyPI 用 simple-icons:dashboard-icons 的 npm 是 18×7 的字标(16px 下只剩一条红线),
    // PyPI 那份 53 KB 且没有 viewBox(缩不到 16px)
    simple('npm', 'npm', 'npm', ['npm']),
    simple('pypi', 'pypi', 'PyPI', ['pypi']),
    simple('jetbrains', 'jetbrains', 'JetBrains', ['jetbrains', 'intellij']),
    dash('cloudflare', 'cloudflare', 'Cloudflare', ['cloudflare']),
    simple('speedtest', 'speedtest', 'Speedtest', ['speedtest', 'ookla']),
    dash('duckduckgo', 'duckduckgo', 'DuckDuckGo', ['duckduckgo']),
    reuse('wikipedia', 'wikipedia.svg', 'Apache-2.0', 'Wikipedia', ['wikipedia', '维基', 'wiki']),
    dash('zoom', 'zoom', 'Zoom', ['zoom']),
    dash('dropbox', 'dropbox', 'Dropbox', ['dropbox']),
    simple('notion', 'notion', 'Notion', ['notion']),
    simple('baidu', 'baidu', '百度', ['baidu', '百度']),
    // 腾讯用企业标志(lobe-icons tencent-color,与解锁检测「腾讯」卡共用文件);QQ 企鹅只留给「qq」。
    reuse('tencent', 'tencent.svg', 'MIT', '腾讯', ['tencent', '腾讯']),
    simple('qq', 'qq', 'QQ', ['qq']),
    thesvg('workbuddy', 'workbuddy', 'WorkBuddy', ['workbuddy']),
    reuse('netease', 'netease.svg', 'CC0-1.0', '网易', ['netease', '网易']),
    simple('huawei', 'huawei', '华为', ['huawei', '华为']),
    simple('xiaomi', 'xiaomi', '小米', ['xiaomi', '小米']),
    simple('samsung', 'samsung', 'Samsung', ['samsung', '三星']),
    simple('naver', 'naver', 'NAVER', ['naver']),
    simple('rakuten', 'rakuten', 'Rakuten', ['rakuten', '乐天']),
    simple('dmm', 'dmm', 'DMM', ['dmm']),
    // 游戏
    reuse('steam', 'steam.svg', 'Apache-2.0', 'Steam', ['steam']),
    reuse('epic', 'epic-games.svg', 'Apache-2.0', 'Epic Games', ['epic']),
    dash('playstation', 'playstation', 'PlayStation', ['playstation', 'psn', 'ps5', 'ps4']),
    dash('xbox', 'xbox', 'Xbox', ['xbox']),
    dash('nintendo', 'nintendo-switch', 'Nintendo', ['nintendo', '任天堂']),
    dash('ea', 'electronic-arts', 'EA', ['ea', 'electronic arts']),
    simple('riot', 'riotgames', 'Riot Games', ['riot', '英雄联盟', 'valorant']),
    simple('battlenet', 'battledotnet', 'Battle.net', ['battle.net', 'battlenet', '暴雪', 'blizzard']),
    simple('rockstar', 'rockstargames', 'Rockstar Games', ['rockstar', 'gta']),
    simple('gog', 'gogdotcom', 'GOG.com', ['gog']),
    reuse('ubisoft', 'ubisoft.svg', 'CC0-1.0', 'Ubisoft', ['ubisoft', '育碧']),
    simple('mihoyo', 'mihoyo', 'miHoYo', ['mihoyo', '米哈游', '原神', 'genshin', 'hoyoverse']),
    simple('roblox', 'roblox', 'Roblox', ['roblox']),
    // 支付
    reuse('paypal', 'paypal.svg', 'Apache-2.0', 'PayPal', ['paypal']),
    simple('binance', 'binance', 'Binance', ['binance', '币安']),
    simple('alipay', 'alipay', '支付宝', ['alipay', '支付宝']),
    // ⭐ 深色主题用的官方浅色版(dashboard-icons 的 `-light` 变体)。只给 `ICON_THEME` 按主题切换用 ——
    // 没有关键字,不参与组名匹配。
    dash('prime-video-light', 'prime-video-light', 'Prime Video (dark theme)', []),
    dash('tiktok-light', 'tiktok-light', 'TikTok (dark theme)', []),
    dash('peacock-light', 'peacock-light', 'Peacock (dark theme)', []),
    dash('epic-games-light', 'epic-games-light', 'Epic Games (dark theme)', []),
]);

/**
 * ⭐ 深色 / 浅色主题下看不清的图标怎么画(按文件,相对 `assets/`)。预设分组(分组规则页、代理节点页)
 * 与按组名匹配的品牌图标共用。文件本身不改:`unlock-logos/` 与解锁检测页共用,那边垫白底。
 * - `mono`:官方就是黑白单色 ⇒ 按文字颜色着色(CSS 遮罩),深浅主题都看得见。
 * - `tint`:单色图形 + 官方色(simple-icons 的品牌色值)。
 * - `swap`:多色、带深色部分 ⇒ 深色主题换成官方的浅色版(`dark`)。
 * - `mono-light`:官方色在浅色主题下太淡 ⇒ 深色主题原图,浅色主题按文字颜色。
 * 依据:项目固定版本的三个图标库元数据逐个核对;这些文件都是单一颜色的形状,遮罩不会糊成一块。
 * @type {Readonly<Record<string, { mode: 'mono' | 'tint' | 'swap' | 'mono-light', color?: string, dark?: string }>>}
 */
export const ICON_THEME = Object.freeze({
    'unlock-logos/grok.svg': { mode: 'mono' },
    'unlock-logos/x.svg': { mode: 'mono' },
    'unlock-logos/apple.svg': { mode: 'mono' },
    'unlock-logos/apple-tv.svg': { mode: 'mono' },
    'unlock-logos/dazn.svg': { mode: 'mono' },
    'unlock-logos/hbo-max.svg': { mode: 'mono' },
    'unlock-logos/nbc.svg': { mode: 'mono' },
    'unlock-logos/philo.svg': { mode: 'mono' },
    'unlock-logos/starz.svg': { mode: 'mono' },
    'unlock-logos/ubisoft.svg': { mode: 'mono' },
    'unlock-logos/okx.svg': { mode: 'mono' },
    'unlock-logos/fubo-tv.svg': { mode: 'tint', color: '#C83D1E' },
    'unlock-logos/tubi.svg': { mode: 'tint', color: '#7408FF' },
    'unlock-logos/prime-video.svg': { mode: 'swap', dark: 'group-icons/prime-video-light.svg' },
    'unlock-logos/tiktok.svg': { mode: 'swap', dark: 'group-icons/tiktok-light.svg' },
    'unlock-logos/peacock.svg': { mode: 'swap', dark: 'group-icons/peacock-light.svg' },
    'unlock-logos/epic-games.svg': { mode: 'swap', dark: 'group-icons/epic-games-light.svg' },
    'unlock-logos/pluto-tv.svg': { mode: 'mono-light' },
});

/**
 * 常见分组名的类别关键字 → 用哪个预设分组的线条图标(没有品牌命中时才看这张表)。
 * @type {ReadonlyArray<{ preset: string, keywords: string[] }>}
 */
export const CATEGORY_KEYWORDS = Object.freeze([
    { preset: '节点选择', keywords: ['节点选择', '选择节点', '手动', '代理', '节点', 'proxy', 'proxies', 'select'] },
    { preset: '自动选择', keywords: ['自动', '测速', '优选', '故障转移', '负载均衡', 'auto', 'url-test', 'fallback', 'load-balance', 'balance'] },
    { preset: '国内直连', keywords: ['直连', '国内', '大陆', '本地', 'direct', 'china', 'domestic'] },
    { preset: '广告拦截', keywords: ['广告', '拦截', '净化', '屏蔽', '隐私', '追踪', 'adblock', 'ad block', 'ads', 'reject', 'tracker', 'privacy'] },
    { preset: '其他流量', keywords: ['漏网之鱼', '漏网', '其他', '其它', '兜底', '默认', 'final', 'match', 'others', 'default'] },
    { preset: '流媒体', keywords: ['流媒体', '媒体', '视频', '影视', '音乐', '直播', 'streaming', 'media', 'video', 'music', 'tv'] },
    { preset: '游戏平台', keywords: ['游戏', 'game', 'games', 'gaming'] },
    { preset: '支付金融', keywords: ['支付', '金融', '银行', '加密', 'payment', 'finance', 'bank', 'crypto'] },
    { preset: 'AI 服务', keywords: ['人工智能', '智能', 'ai', 'llm'] },
    // 「社交媒体」要整词:只写「社交」会与流媒体的「媒体」同长,按表里先后落到流媒体
    { preset: '社交媒体', keywords: ['社交媒体', '社交', 'social media', 'social'] },
    { preset: '开发者服务', keywords: ['开发者', '开发', 'developer', 'dev'] },
]);
