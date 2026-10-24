//! ⭐ 第一部分 · 预设分流:项目自己维护的 15 个大分组 + 规则(数据用 MetaCubeX,随包)。
//!
//! 用在哪(D2 / Q8):节点分组、组合订阅(经 `build_group_profile_yaml`,C2 一处);订阅正文是分享链接
//! 的机场订阅、只有节点没有分组和规则的 YAML 订阅(下载时套)。链式代理不用它(Q4,仍是 `default_rules`)。
//!
//! 定案:
//! - **组名一经发布不再改**(§6.5)—— 每组选中的节点、代理页的置顶 / 隐藏 / 排序都按组名记;只加不改。
//! - 代理优先:除「国内直连」「广告拦截」外,每组第一个选项都是「节点选择」。
//! - 「自动选择」快 150ms 以上才换、用到时才测(D-1c)—— 门槛为 0 时会在几个差不多快的节点间来回换 IP。
//! - ⭐⭐ 规则不让用户改;用户只能在大分组下**建服务子分组**(名字、图标、规则都固定)。
//!   每个服务一条内置规则([`SERVICES`]),去向是它的子分组;子分组没放节点 ⇒ 不生成,规则自动改走大分组
//!   (方案渲染的 T4)⇒ 没建子分组的用户最终走的节点不变(§9.3)。
//! - 规则顺序是承重的:服务规则全部排在宽泛规则(`category-ai-!cn`、品牌大类、`cn`、`geolocation-!cn`)之前,
//!   更具体的服务排在前面(Hulu 日本在 Disney+ 前、Peacock 在 NBC 前、Apple TV+ 在 Apple 前、Google Play
//!   在 Google 前、myTV SUPER / TVB Anywhere+ 在 TVB 大类前);GitHub 在 Microsoft 前(microsoft 分类含 GitHub);
//!   npm 在 GitHub 前(github 分类含 npm);兜底指向「其他流量」。
//! - 社交媒体、开发者服务的宽泛规则排在 `cn` 之后、`geolocation-!cn` 之前:只接住原本落到「节点选择」的流量,
//!   两组默认第一个选项又是「节点选择」⇒ 不碰这两组的用户最终走的节点不变。

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use serde_yaml::{Mapping, Value};

use super::default_rules::geo_assets_present;
use super::geo_assets::GEO_SITE;
use super::geosite_index;
use super::scheme::{self, Group, Rule, Scheme};
use super::share_link::MIHOMO_BUILTIN_NAMES;
use crate::error::AppError;

/// 主组。⛔ 名字不能改(C2):节点分组记住的选择、控制组都按它。
pub const MAIN: &str = "节点选择";
pub const AUTO: &str = "自动选择";
pub const AI: &str = "AI 服务";
pub const MEDIA: &str = "流媒体";
pub const SOCIAL: &str = "社交媒体";
pub const TELEGRAM: &str = "Telegram";
pub const FINANCE: &str = "支付金融";
pub const GOOGLE: &str = "Google";
pub const MICROSOFT: &str = "Microsoft";
pub const APPLE: &str = "Apple";
pub const DEV: &str = "开发者服务";
pub const GAMES: &str = "游戏平台";
pub const DOMESTIC: &str = "国内直连";
/// 兜底:所有规则都没认出的流量(D-1d,四份参考模板都有)。
pub const OTHERS: &str = "其他流量";
pub const ADS: &str = "广告拦截";

/// 15 个大分组,按代理页从上到下的顺序。⛔ 只加不改(§6.5);主组必须排第一 ——
/// 控制组取「配置里第一个可写的选择组」(`control_group_ladder`)。
pub const GROUP_NAMES: [&str; 15] = [
    MAIN, AUTO, AI, MEDIA, SOCIAL, TELEGRAM, FINANCE, GOOGLE, MICROSOFT, APPLE, DEV, GAMES,
    DOMESTIC, OTHERS, ADS,
];

/// ⭐ 「分组规则」页能挑节点的大分组(按顺序)。「国内直连」默认直连、「广告拦截」没有节点,
/// 都不显示;存着的这两组的挑选生成时不用(1.20.0 挑过「国内直连」的,升级后照预设)。
/// ⭐ 「节点选择」「自动选择」也不在这里 —— 这两组的范围本来就由选的目标(节点分组 / 组合订阅)
/// 决定,生成时一律用全部节点;以前存的这两组挑选生成时不用,下次保存时清掉(不留看不见的限制)。
pub const PICKABLE_GROUPS: [&str; 11] = [
    AI, MEDIA, SOCIAL, TELEGRAM, FINANCE, GOOGLE, MICROSOFT, APPLE, DEV, GAMES, OTHERS,
];

/// 「自动选择」的测速地址(与以前的 AUTO 组一致)。
pub const AUTO_TEST_URL: &str = "http://www.gstatic.com/generate_204";
/// 「自动选择」的测速间隔(秒)。
pub const AUTO_INTERVAL_SECS: u32 = 300;
/// ⭐ D-1c:新节点要快这么多(毫秒)才换 —— 避免在差不多快的节点间来回换出口 IP。
pub const AUTO_TOLERANCE_MS: u32 = 150;

/// 一个分组的一个选项。
#[derive(Clone, Copy)]
enum Opt {
    Group(&'static str),
    Direct,
    Reject,
    /// 全部节点(逐个列出)。
    Nodes,
}

/// 代理优先:节点选择、自动选择、直连、全部节点。
const PROXY_FIRST: &[Opt] = &[Opt::Group(MAIN), Opt::Group(AUTO), Opt::Direct, Opt::Nodes];

/// 选择类分组(「自动选择」是测速组,另外生成)。顺序与 [`GROUP_NAMES`] 一致。
const SELECT_GROUPS: [(&str, &[Opt]); 14] = [
    (MAIN, &[Opt::Group(AUTO), Opt::Direct, Opt::Nodes]),
    (AI, PROXY_FIRST),
    (MEDIA, PROXY_FIRST),
    (SOCIAL, PROXY_FIRST),
    (TELEGRAM, PROXY_FIRST),
    (FINANCE, PROXY_FIRST),
    (GOOGLE, PROXY_FIRST),
    (MICROSOFT, PROXY_FIRST),
    (APPLE, PROXY_FIRST),
    (DEV, PROXY_FIRST),
    (GAMES, PROXY_FIRST),
    (
        DOMESTIC,
        &[Opt::Direct, Opt::Group(MAIN), Opt::Group(AUTO), Opt::Nodes],
    ),
    (OTHERS, PROXY_FIRST),
    (ADS, &[Opt::Reject, Opt::Direct]),
];

/// 规则的匹配部分。
#[derive(Clone, Copy)]
enum Match {
    /// `GEOIP,LAN,…,no-resolve`:私有地址;内核特判,不查数据库。
    Lan,
    /// `GEOSITE,<分类>`(可带 `@cn` 这类属性)。
    Site(&'static str),
    /// `GEOIP,<代码>`。
    Ip(&'static str),
    /// ⭐ `DOMAIN-SUFFIX,<域名>`:规则库里没有这个服务自己的分类时由 PAW 维护(随版本更新,§9.1)。
    Suffix(&'static str),
    /// `DOMAIN-KEYWORD,<关键字>`(RTHK 的直播走公共 CDN,域名里只有 `rthk`)。
    Keyword(&'static str),
}

/// 规则的去向。
#[derive(Clone, Copy)]
enum To {
    Group(&'static str),
    Direct,
}

/// ⭐⭐ 一个服务:子分组的名字(固定,D9)、挂在哪个大分组下、它的内置规则(D12 / §九)。
/// 名字同时是代理页的组名与图标的查表键(子分组图标 = 解锁测试的图标,M9)。⛔ 一经发布不再改(§6.5)。
pub struct Service {
    pub name: &'static str,
    pub parent: &'static str,
    matches: &'static [Match],
    /// ⭐ 国内大模型:默认直连(`category-ai-cn` → 国内直连)。子分组没生成时它的规则**不出**
    /// (不改走大分组),走法与没加这个服务时完全一样;「添加服务」弹窗里与海外服务用横线隔开。
    pub domestic: bool,
}

const fn svc(name: &'static str, parent: &'static str, matches: &'static [Match]) -> Service {
    Service {
        name,
        parent,
        matches,
        domestic: false,
    }
}

/// 国内大模型(见 [`Service::domestic`])。
const fn svc_cn(name: &'static str, parent: &'static str, matches: &'static [Match]) -> Service {
    Service {
        name,
        parent,
        matches,
        domestic: true,
    }
}

/// ⭐⭐ 服务清单 = 解锁测试的服务(Wikipedia、YouTube Music、哔哩哔哩港澳台、国内 5 项不提供子分组),
/// 加上按类别补的服务(没有解锁检测,在守卫的「有子分组、不做检测」登记表里)。
/// 顺序就是规则顺序(弹窗里按名称排)。只在 [`SERVICE_PARENTS`] 这 8 个大分组下有服务。
/// ⛔ 守卫:`packages/scripts/check-preset-services.js` 核对解锁测试的每一项都在这里或在「不提供子分组」名单里,
/// 每个服务要么有解锁检测项、要么在登记表里;登记的探测域名按规则顺序必须落到它自己的子分组。
pub const SERVICES: &[Service] = &[
    // AI 服务
    svc("OpenAI", AI, &[Match::Site("openai")]),
    svc("Claude", AI, &[Match::Site("anthropic")]),
    // ⭐ Antigravity 的域名混在 `google-gemini` 里 ⇒ 由 PAW 维护的后缀规则,**排在 Gemini 之前**。
    // 登录类域名(oauth2.googleapis.com 等)是 Google 全部产品共用的,不纳入(仍走「Google」)。
    svc(
        "Antigravity",
        AI,
        &[
            Match::Suffix("daily-cloudcode-pa.googleapis.com"),
            Match::Suffix("antigravity-unleash.goog"),
            Match::Suffix("antigravity.google"),
            Match::Suffix("antigravity.googleapis.com"),
            Match::Suffix("antigravity-pa.googleapis.com"),
        ],
    ),
    svc("Gemini", AI, &[Match::Site("google-gemini")]),
    svc("Grok", AI, &[Match::Site("xai")]),
    svc(
        "Copilot",
        AI,
        &[
            Match::Suffix("copilot.microsoft.com"),
            Match::Suffix("copilot.cloud.microsoft"),
        ],
    ),
    svc("Perplexity", AI, &[Match::Site("perplexity")]),
    svc("Mistral", AI, &[Match::Suffix("mistral.ai")]),
    // 模型文件动辄几 GB;本来就归 AI 服务(`category-ai-!cn`),子分组不改变没建时的走向。
    svc("Hugging Face", AI, &[Match::Site("huggingface")]),
    // ⭐ 国内大模型:域名按 10-19 本机实测(连接日志 + 网页版 + API),国内版、海外版都算;
    // 各家共用的第三方统计 / CDN 不收。没建子分组 ⇒ 规则不出,照旧由 `category-ai-cn`(直连)/ `category-ai-!cn` 接住。
    svc_cn("DeepSeek", AI, &[Match::Site("deepseek")]),
    svc_cn(
        "GLM",
        AI,
        &[
            Match::Suffix("bigmodel.cn"),
            Match::Suffix("chatglm.cn"),
            Match::Suffix("zhipuai.cn"),
            Match::Suffix("zhipucn.com"),
            Match::Suffix("z.ai"),
        ],
    ),
    svc_cn(
        "Kimi",
        AI,
        &[
            Match::Suffix("kimi.com"),
            Match::Suffix("kimi.ai"),
            Match::Suffix("moonshot.cn"),
            Match::Suffix("moonshot.ai"),
        ],
    ),
    // 海螺(国内 hailuoai.com、海外 hailuoai.video)是 MiniMax 的;星野、Talkie 是陪伴类应用,不算。
    svc_cn(
        "MiniMax",
        AI,
        &[
            Match::Suffix("minimaxi.com"),
            Match::Suffix("minimax.io"),
            Match::Suffix("minimax.cn"),
            Match::Suffix("minimax.chat"),
            Match::Suffix("hailuoai.com"),
            Match::Suffix("hailuoai.video"),
        ],
    ),
    // 含百炼 API 三个地域(算进 Qwen;经百炼调别家模型也走这里)。
    svc_cn(
        "Qwen",
        AI,
        &[
            Match::Suffix("qwen.ai"),
            Match::Suffix("qwenlm.ai"),
            Match::Suffix("qianwen.com"),
            Match::Suffix("qianwenai.com"),
            Match::Suffix("tongyi.com"),
            Match::Suffix("tongyi.aliyun.com"),
            Match::Suffix("qianwen.aliyun.com"),
            Match::Suffix("dashscope.aliyuncs.com"),
            Match::Suffix("dashscope-intl.aliyuncs.com"),
            Match::Suffix("dashscope-us.aliyuncs.com"),
        ],
    ),
    // 国内版 workbuddy.cn、海外版 workbuddy.ai;下载与登录用 CodeBuddy 的两个主机(只收这两个 ——
    // CodeBuddy 是另一个产品,10-19 定不加它的子分组)。
    svc_cn(
        "WorkBuddy",
        AI,
        &[
            Match::Suffix("workbuddy.ai"),
            Match::Suffix("workbuddy.cn"),
            Match::Suffix("download.codebuddy.ai"),
            Match::Suffix("tencent.sso.codebuddy.cn"),
        ],
    ),
    // 流媒体
    svc("Netflix", MEDIA, &[Match::Site("netflix")]),
    svc(
        "Hulu 日本",
        MEDIA,
        &[Match::Suffix("hulu.jp"), Match::Suffix("happyon.jp")],
    ),
    svc("Disney+", MEDIA, &[Match::Site("disney")]),
    svc("YouTube", MEDIA, &[Match::Site("youtube")]),
    svc("Prime Video", MEDIA, &[Match::Site("primevideo")]),
    svc("HBO Max", MEDIA, &[Match::Site("hbo")]),
    svc("Paramount+", MEDIA, &[Match::Site("cbs")]),
    svc("Apple TV+", MEDIA, &[Match::Site("apple-tvplus")]),
    // 按类别归流媒体(以前走 Apple 的宽泛规则)
    svc("Apple Music", MEDIA, &[Match::Site("apple-music")]),
    svc("DAZN", MEDIA, &[Match::Site("dazn")]),
    svc(
        "Crunchyroll",
        MEDIA,
        &[Match::Suffix("crunchyroll.com"), Match::Suffix("vrv.co")],
    ),
    // ⭐ 只放国际版:整个 iqiyi 分类里也有大陆的爱奇艺。
    svc("iQIYI 国际版", MEDIA, &[Match::Suffix("iq.com")]),
    svc(
        "Peacock",
        MEDIA,
        &[Match::Suffix("peacocktv.com"), Match::Suffix("peacock.com")],
    ),
    svc("NBC", MEDIA, &[Match::Site("nbcuniversal")]),
    svc(
        "Sling TV",
        MEDIA,
        &[Match::Site("sling"), Match::Suffix("movetv.com")],
    ),
    svc("fuboTV", MEDIA, &[Match::Suffix("fubo.tv")]),
    svc("Philo", MEDIA, &[Match::Suffix("philo.com")]),
    svc("Starz", MEDIA, &[Match::Suffix("starz.com")]),
    svc("Tubi", MEDIA, &[Match::Site("tubi")]),
    svc("Pluto TV", MEDIA, &[Match::Site("plutotv")]),
    svc("Spotify", MEDIA, &[Match::Site("spotify")]),
    svc("myTV SUPER", MEDIA, &[Match::Site("mytvsuper")]),
    svc(
        "TVB Anywhere+",
        MEDIA,
        &[
            Match::Suffix("tvbanywhere.com"),
            Match::Suffix("tvbanywhere.com.sg"),
        ],
    ),
    svc(
        "ViuTV",
        MEDIA,
        &[Match::Suffix("viu.tv"), Match::Suffix("viu.now.com")],
    ),
    svc("HOY TV", MEDIA, &[Match::Suffix("hoy.tv")]),
    svc(
        "RTHK",
        MEDIA,
        &[Match::Site("rthk"), Match::Keyword("rthk")],
    ),
    // 社交媒体
    // ⭐ X 用 `twitter` 分类:`x` 分类还含 x.ai、grok.com、grokipedia.com(xAI 的)—— 现在靠 Grok 的规则
    // 排在前面才没被接走;用 `twitter` 就不依赖这个先后。
    svc("X", SOCIAL, &[Match::Site("twitter")]),
    // Instagram、WhatsApp 排在 Facebook 前(同属 Meta)
    svc("Instagram", SOCIAL, &[Match::Site("instagram")]),
    svc("WhatsApp", SOCIAL, &[Match::Site("whatsapp")]),
    svc("Facebook", SOCIAL, &[Match::Site("facebook")]),
    svc("Discord", SOCIAL, &[Match::Site("discord")]),
    svc("Reddit", SOCIAL, &[Match::Site("reddit")]),
    // 解锁测试把 TikTok 归「社交」;以前挂在流媒体下
    svc("TikTok", SOCIAL, &[Match::Site("tiktok")]),
    // 以前挂在 Microsoft 下;规则仍排在宽泛规则 `microsoft` 之前(服务规则都在宽泛规则前)
    svc("LinkedIn", SOCIAL, &[Match::Site("linkedin")]),
    // 开发者服务
    // ⭐ npm 排在 GitHub 前:`github` 分类含 npmjs.com / npmjs.org(npm 归 GitHub 所有)。
    svc("npm", DEV, &[Match::Site("npmjs")]),
    // 以前一条宽泛规则把 `github` 写死到「节点选择」;现在由这条服务规则接住(没建子分组时走开发者服务)。
    svc("GitHub", DEV, &[Match::Site("github")]),
    svc("GitLab", DEV, &[Match::Site("gitlab")]),
    // 规则库没有单独的 `bitbucket` 分类(在 `atlassian` 里,与 Jira、Trello 混在一起)⇒ 由 PAW 维护的后缀规则;
    // Atlassian 各产品共用的登录与静态资源(id.atlassian.com、atl-paas.net)不收,由宽泛规则 `atlassian` 接住。
    svc(
        "Bitbucket",
        DEV,
        &[
            Match::Suffix("bitbucket.org"),
            Match::Suffix("bitbucket.io"),
            Match::Suffix("bytebucket.org"),
        ],
    ),
    // 含 Docker Hub 存放镜像层的存储域名
    svc("Docker", DEV, &[Match::Site("docker")]),
    // 不用 `python` 分类:它还含 python.org 官网与 PyCon(那些由宽泛规则 `category-dev` 接住)
    svc(
        "PyPI",
        DEV,
        &[
            Match::Suffix("pypi.org"),
            Match::Suffix("pypi.io"),
            Match::Suffix("pythonhosted.org"),
        ],
    ),
    svc("JetBrains", DEV, &[Match::Site("jetbrains")]),
    // 游戏平台
    svc("Steam", GAMES, &[Match::Site("steam")]),
    svc("Epic Games", GAMES, &[Match::Site("epicgames")]),
    svc("Ubisoft", GAMES, &[Match::Site("ubisoft")]),
    svc("Humble Bundle", GAMES, &[Match::Site("humblebundle")]),
    // xbox / nintendo / playstation 原来的宽泛规则保留(去向同为游戏平台,无副作用)
    svc("Xbox", GAMES, &[Match::Site("xbox")]),
    svc("PlayStation", GAMES, &[Match::Site("playstation")]),
    svc("Nintendo", GAMES, &[Match::Site("nintendo")]),
    svc("EA", GAMES, &[Match::Site("ea")]),
    svc("Battle.net", GAMES, &[Match::Site("blizzard")]),
    svc("Riot Games", GAMES, &[Match::Site("riot")]),
    svc("Rockstar Games", GAMES, &[Match::Site("rockstar")]),
    svc("GOG.com", GAMES, &[Match::Site("gog")]),
    // 支付金融
    svc("PayPal", FINANCE, &[Match::Site("paypal")]),
    svc("OKX", FINANCE, &[Match::Site("okx")]),
    svc("Kraken", FINANCE, &[Match::Site("kraken")]),
    svc("Coinbase", FINANCE, &[Match::Suffix("coinbase.com")]),
    svc("Crypto.com", FINANCE, &[Match::Suffix("crypto.com")]),
    // Google
    svc("Google Play", GOOGLE, &[Match::Site("google-play")]),
    // Microsoft(§3.4;排在 `microsoft` 宽泛规则之前)
    svc("Azure", MICROSOFT, &[Match::Site("azure")]),
];

/// ⭐ 有服务(「添加服务」弹窗)的大分组:Telegram、Apple 没有服务(Apple TV+ / Apple Music 归流媒体、
/// Copilot 归 AI 服务);Microsoft 只有 Azure(LinkedIn 归社交媒体)。
pub const SERVICE_PARENTS: [&str; 8] = [AI, MEDIA, SOCIAL, DEV, GAMES, FINANCE, GOOGLE, MICROSOFT];

/// 按名字找服务。
#[must_use]
pub fn service(name: &str) -> Option<&'static Service> {
    SERVICES.iter().find(|s| s.name == name)
}

/// ⭐ 生成时认的分组成员:能挑节点的大分组 + 全部服务子分组(其余存着的挑选这次不用)。
#[must_use]
pub fn pickable_names() -> Vec<&'static str> {
    let mut out: Vec<&'static str> = PICKABLE_GROUPS.to_vec();
    out.extend(SERVICES.iter().map(|s| s.name));
    out
}

/// ⭐ 服务规则之后的宽泛规则,从上往下先命中先生效。服务规则([`SERVICES`])排在这些之前,
/// 广告规则之后;兜底 `MATCH` 另加在最后。
///
/// 预设 2 的三个「国内」子分组:国内 AI 改回普通规则(→ 国内直连);微软国内、游戏国内的
/// 规则与后面的大类去向相同(`microsoft@cn` 紧挨 `microsoft`,`steam@cn` 由 Steam 服务规则接住),去掉。
const BROAD_RULES: &[(Match, To)] = &[
    (Match::Site("category-ai-!cn"), To::Group(AI)),
    // 国内 AI 默认直连(与预设 2 的「国内 AI」默认一致)—— 必须在 cn 之前
    (Match::Site("category-ai-cn"), To::Group(DOMESTIC)),
    (Match::Site("hulu"), To::Group(MEDIA)),
    (Match::Site("bahamut"), To::Group(MEDIA)),
    (Match::Site("twitch"), To::Group(MEDIA)),
    (Match::Site("abema"), To::Group(MEDIA)),
    (Match::Site("viu"), To::Group(MEDIA)),
    (Match::Site("tvb"), To::Group(MEDIA)),
    (Match::Site("biliintl"), To::Group(MEDIA)),
    (Match::Site("telegram"), To::Group(TELEGRAM)),
    (Match::Site("stripe"), To::Group(FINANCE)),
    (Match::Site("wise"), To::Group(FINANCE)),
    (Match::Site("category-cryptocurrency"), To::Group(FINANCE)),
    // Xbox 必须在 Microsoft 前
    (Match::Site("nintendo"), To::Group(GAMES)),
    (Match::Site("playstation"), To::Group(GAMES)),
    (Match::Site("xbox"), To::Group(GAMES)),
    (Match::Site("category-games-!cn"), To::Group(GAMES)),
    // ⭐ microsoft 分类含 GitHub:由服务规则 GitHub(在全部宽泛规则之前)先分走,用户把 Microsoft
    // 切到直连时 GitHub 不受牵连。
    (Match::Site("google"), To::Group(GOOGLE)),
    (Match::Site("microsoft"), To::Group(MICROSOFT)),
    (Match::Site("apple-cn"), To::Direct),
    (Match::Site("apple"), To::Group(APPLE)),
    (Match::Site("cn"), To::Group(DOMESTIC)),
    // ⭐ 社交媒体、开发者服务:排在 cn 之后、geolocation-!cn 之前 —— 前面已有去向的(广告、Google、
    // Microsoft、Apple、国内)照旧,只接住原本落到「节点选择」的流量。
    // `category-social-media-!cn` 不含 Messenger、Pinterest、Snapchat、Tumblr、LINE,另列;
    // 不用 `category-communication`(含 Slack 等办公工具)。
    (Match::Site("category-social-media-!cn"), To::Group(SOCIAL)),
    (Match::Site("messenger"), To::Group(SOCIAL)),
    (Match::Site("pinterest"), To::Group(SOCIAL)),
    (Match::Site("snap"), To::Group(SOCIAL)),
    (Match::Site("tumblr"), To::Group(SOCIAL)),
    (Match::Site("line"), To::Group(SOCIAL)),
    // Go(归 Google)、VS Code(归 Microsoft)、Apple 开发者站点(归 Apple)在前面已分走;国内镜像仍直连。
    (Match::Site("category-dev"), To::Group(DEV)),
    (Match::Site("atlassian"), To::Group(DEV)),
    (Match::Site("geolocation-!cn"), To::Group(MAIN)),
    (Match::Ip("CN"), To::Group(DOMESTIC)),
];

/// 预设的全部规则(不含兜底),按顺序:局域网直连、广告、服务、宽泛规则。
fn all_rules() -> Vec<(Match, To)> {
    let mut out = vec![
        (Match::Lan, To::Direct),
        (Match::Site("category-ads-all"), To::Group(ADS)),
    ];
    for s in SERVICES {
        out.extend(s.matches.iter().map(|m| (*m, To::Group(s.name))));
    }
    out.extend_from_slice(BROAD_RULES);
    out
}

/// 预设规则用到的全部 GeoSite 分类(去掉 `@` 属性)。规则数据更新时要核对它们都在(§6.8)。
#[must_use]
pub fn required_geosite_categories() -> Vec<&'static str> {
    let mut out: Vec<&'static str> = Vec::new();
    for (m, _) in all_rules() {
        if let Match::Site(cat) = m {
            let base = cat.split('@').next().unwrap_or(cat);
            if !out.contains(&base) {
                out.push(base);
            }
        }
    }
    out
}

/// 节点名不能与之相同的名字:预设组名、服务子分组名、内核内建名、`GLOBAL`。
#[must_use]
pub fn reserved_names() -> Vec<&'static str> {
    let mut out: Vec<&'static str> = GROUP_NAMES.to_vec();
    out.extend(SERVICES.iter().map(|s| s.name));
    out.extend_from_slice(&MIHOMO_BUILTIN_NAMES);
    out.push("GLOBAL");
    out
}

fn ystr(s: &str) -> Value {
    Value::String(s.to_owned())
}

/// 每个分组手动挑的节点:分组名 → 节点在 `proxies` 里的下标。表里没有的分组照预设。
pub use super::scheme::MemberPicks;

fn opt_name(opt: &Opt) -> String {
    match opt {
        Opt::Group(g) => (*g).to_owned(),
        Opt::Direct => scheme::DIRECT.to_owned(),
        Opt::Reject => scheme::REJECT.to_owned(),
        Opt::Nodes => scheme::NODES.to_owned(),
    }
}

fn preset_group(name: &str, kind: &str, options: Vec<String>) -> Group {
    Group {
        name: name.to_owned(),
        kind: kind.to_owned(),
        parent: None,
        options,
        picked_only: false,
        defaults_if_empty: false,
    }
}

fn preset_rule(m: Match, to: To) -> Rule {
    let target = match to {
        To::Group(g) => g.to_owned(),
        To::Direct => scheme::DIRECT.to_owned(),
    };
    let (kind, value, data) = match m {
        Match::Lan => (scheme::RULE_LAN, String::new(), None),
        Match::Site(cat) => (
            scheme::RULE_DATA,
            cat.to_owned(),
            Some(scheme::DATA_GEOSITE.to_owned()),
        ),
        Match::Ip(code) => (
            scheme::RULE_DATA,
            code.to_owned(),
            Some(scheme::DATA_GEOIP.to_owned()),
        ),
        Match::Suffix(domain) => (scheme::RULE_DOMAIN_SUFFIX, domain.to_owned(), None),
        Match::Keyword(word) => (scheme::RULE_DOMAIN_KEYWORD, word.to_owned(), None),
    };
    Rule {
        kind: kind.to_owned(),
        value,
        data,
        target,
    }
}

/// ⭐⭐ **预设方案**(预设 3):15 个大分组 + 全部服务子分组 + 规则,写成方案模型。
///
/// - 大分组与第一部分**逐字节相同**(测试用原来的生成代码对照钉住);
/// - 服务子分组紧跟在大分组后面(代理页缩进挂在大分组下),选项 = 「加进去的节点…, 大分组」(默认第一个节点,
///   D8 / M3),**只用挑的节点**(M1):没放节点 ⇒ 不生成,它的规则改走大分组;大分组的选项里不列子分组;
/// - 所有方案最前面多一条「测 IP 的网站走主组」(T13,渲染时加)。
#[must_use]
pub fn preset_scheme() -> Scheme {
    let mut groups = Vec::with_capacity(GROUP_NAMES.len() + SERVICES.len());
    for (name, opts) in SELECT_GROUPS {
        groups.push(preset_group(
            name,
            scheme::KIND_SELECT,
            opts.iter().map(opt_name).collect(),
        ));
        if name == MAIN {
            groups.push(preset_group(
                AUTO,
                scheme::KIND_URL_TEST,
                vec![scheme::NODES.to_owned()],
            ));
        }
        for s in SERVICES.iter().filter(|s| s.parent == name) {
            let mut group = preset_group(
                s.name,
                scheme::KIND_SELECT,
                vec![scheme::NODES.to_owned(), name.to_owned()],
            );
            group.parent = Some(name.to_owned());
            group.picked_only = true;
            group.defaults_if_empty = s.domestic;
            groups.push(group);
        }
    }
    let rules = all_rules()
        .into_iter()
        .map(|(m, to)| preset_rule(m, to))
        .collect();
    Scheme {
        groups,
        rules,
        fallback: OTHERS.to_owned(),
    }
}

/// 用预设生成一份完整的 Clash 配置(节点分组、组合订阅、分享链接订阅)。返回配置与跳过的分类。
///
/// # Errors
/// 没有节点(空的预设里「自动选择」会让内核拒收整份配置 —— 调用方另给最简配置,二次确认 S6)、序列化失败。
pub fn build_preset_config(
    proxies: Vec<Value>,
    available: Option<&HashSet<String>>,
) -> Result<(String, Vec<String>), AppError> {
    build_preset_config_with(proxies, available, &MemberPicks::new())
}

/// 同 [`build_preset_config`],带分组成员(§7.10)。`picks` 里不是 [`member_groups`] 的分组、下标越界、
/// 挑了零个的分组都忽略(照预设)—— 「挑的都不在了」由调用方先认出来并报警告。
///
/// # Errors
/// 同 [`build_preset_config`]。
pub fn build_preset_config_with(
    proxies: Vec<Value>,
    available: Option<&HashSet<String>>,
    picks: &MemberPicks,
) -> Result<(String, Vec<String>), AppError> {
    let (yaml, report) = scheme::build_scheme_config(&preset_scheme(), proxies, available, picks)?;
    Ok((yaml, report.skipped_categories))
}

/// ⭐ 生成出来的配置**写盘前**的结构检查(内核遇到这些会拒收整份配置,或换掉控制组):
///
/// - 主组排第一(控制组取「第一个可写的选择组」,T5);
/// - 分组名不重复,节点名不重复、也不与分组名撞;
/// - 每个分组至少一个成员,成员是分组 / 节点 / `DIRECT` / `REJECT`(T4:空组会被装配悄悄补成拦截);
/// - 每条规则的去向存在。
///
/// # Errors
/// 第一处不对的地方(给日志看,英文)。
pub fn check_generated(config: &Value) -> Result<(), String> {
    let seq = |key: &str| config.get(key).and_then(Value::as_sequence);
    let name_of = |v: &Value| v.get("name").and_then(Value::as_str).map(str::to_owned);
    let groups = seq("proxy-groups").ok_or("no proxy-groups")?;
    let group_names: Vec<String> = groups.iter().filter_map(name_of).collect();
    if group_names.len() != groups.len() {
        return Err("a proxy group has no name".to_owned());
    }
    if group_names.first().map(String::as_str) != Some(MAIN) {
        return Err(format!("the main group '{MAIN}' is not the first group"));
    }
    let proxy_names: Vec<String> =
        seq("proxies").map_or_else(Vec::new, |p| p.iter().filter_map(name_of).collect());
    let unique = |names: &[String]| {
        let mut seen = HashSet::new();
        names.iter().find(|n| !seen.insert(n.as_str())).cloned()
    };
    if let Some(dup) = unique(&group_names) {
        return Err(format!("duplicate group name '{dup}'"));
    }
    if let Some(dup) = unique(&proxy_names) {
        return Err(format!("duplicate node name '{dup}'"));
    }
    if let Some(clash) = proxy_names.iter().find(|n| group_names.contains(n)) {
        return Err(format!("node name '{clash}' collides with a group"));
    }
    let known = |target: &str| {
        matches!(target, "DIRECT" | "REJECT")
            || group_names.iter().any(|g| g == target)
            || proxy_names.iter().any(|p| p == target)
    };
    for group in groups {
        let name = name_of(group).unwrap_or_default();
        let members = group.get("proxies").and_then(Value::as_sequence);
        if members.is_none_or(Vec::is_empty) {
            return Err(format!("group '{name}' has no members"));
        }
        if let Some(missing) = members
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .find(|m| !known(m))
        {
            return Err(format!("group '{name}' lists unknown member '{missing}'"));
        }
    }
    for rule in seq("rules").into_iter().flatten().filter_map(Value::as_str) {
        // ⭐ 三期:按顶层逗号拆 —— 逻辑组合(`AND,((…),(…)),去向`)括号里的逗号不算。
        let parts = scheme::split_top(rule);
        let target = if parts.first() == Some(&"MATCH") {
            parts.get(1)
        } else {
            parts.get(2)
        };
        match target {
            Some(t) if known(t) => {}
            _ => return Err(format!("rule '{rule}' points at an unknown group")),
        }
    }
    Ok(())
}

/// 一份订阅 YAML 套预设的结果。
#[derive(Debug, PartialEq, Eq)]
pub enum BareProfile {
    /// 只有节点、没有分组和规则 ⇒ 已套上预设(附跳过的分类)。
    Applied(Vec<String>),
    /// 有分组却没有规则 —— 不动(没有规则 ⇒ 内核把流量全部直连),由调用方报警告。
    GroupsWithoutRules,
    /// 有自己的规则(或节点来自节点源),不动。
    Untouched,
}

fn is_empty_seq(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => true,
        Some(Value::Sequence(s)) => s.is_empty(),
        Some(_) => false,
    }
}

/// ⭐ Q8 / D-3:订阅 YAML 只有节点、没有分组也没有规则(内核会把它全部直连)⇒ 套预设。
#[must_use]
pub fn apply_preset_to_bare_profile(
    yaml: &mut Value,
    available: Option<&HashSet<String>>,
) -> BareProfile {
    let Some(map) = yaml.as_mapping_mut() else {
        return BareProfile::Untouched;
    };
    let has_nodes = !is_empty_seq(map.get("proxies"));
    let no_groups = is_empty_seq(map.get("proxy-groups"));
    let no_rules = is_empty_seq(map.get("rules"));
    let no_providers = map
        .get("proxy-providers")
        .is_none_or(|p| matches!(p, Value::Null) || p.as_mapping().is_some_and(Mapping::is_empty));
    if !(has_nodes && no_rules) {
        return BareProfile::Untouched;
    }
    if !no_groups {
        return BareProfile::GroupsWithoutRules;
    }
    if !no_providers {
        return BareProfile::Untouched;
    }
    let Some(Value::Sequence(proxies)) = map.get_mut("proxies") else {
        return BareProfile::Untouched;
    };
    let parts = scheme::render_parts(&preset_scheme(), proxies, available, &MemberPicks::new());
    map.insert(ystr("proxy-groups"), Value::Sequence(parts.groups));
    map.insert(
        ystr("rules"),
        Value::Sequence(parts.rules.into_iter().map(Value::String).collect()),
    );
    BareProfile::Applied(parts.report.skipped_categories)
}

/// 本机规则数据里有哪些分类。数据文件不全(`geo_assets_present` 为假)或读不出 ⇒ `None`(只留兜底)。
#[must_use]
pub fn available_categories(core_dir: &Path) -> Option<Arc<HashSet<String>>> {
    if !geo_assets_present(core_dir) {
        return None;
    }
    geosite_index::categories_of(&core_dir.join(GEO_SITE.local_name)).ok()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    struct PresetRules {
        rules: Vec<String>,
        skipped: Vec<String>,
    }

    /// 预设自己的规则(去掉所有方案最前面共有的「测 IP 的网站走主组」,T13)—— 与生成派生档案同一条路。
    fn preset_rules(available: Option<&HashSet<String>>) -> PresetRules {
        let parts = scheme::render_parts(&preset_scheme(), &mut [], available, &MemberPicks::new());
        PresetRules {
            rules: parts
                .rules
                .into_iter()
                .skip(scheme::IP_CHECK_HOSTS.len())
                .collect(),
            skipped: parts.report.skipped_categories,
        }
    }

    /// ⭐ 第一部分原来的生成代码(一期改成渲染预设方案之前),只留作对照:新路径必须与它逐字节相同。
    mod legacy {
        use super::super::*;
        use std::collections::HashMap;

        pub fn groups(node_names: &[Value], picked: &HashMap<&str, Vec<Value>>) -> Vec<Value> {
            let options = |opts: &[Opt]| -> Value {
                let mut out = Vec::new();
                for opt in opts {
                    match opt {
                        Opt::Group(g) => out.push(ystr(g)),
                        Opt::Direct => out.push(ystr("DIRECT")),
                        Opt::Reject => out.push(ystr("REJECT")),
                        Opt::Nodes => out.extend(node_names.iter().cloned()),
                    }
                }
                Value::Sequence(out)
            };
            let select = |name: &str, opts: &[Opt]| -> Value {
                let mut m = Mapping::new();
                m.insert(ystr("name"), ystr(name));
                m.insert(ystr("type"), ystr("select"));
                let proxies = picked
                    .get(name)
                    .map_or_else(|| options(opts), |names| Value::Sequence(names.clone()));
                m.insert(ystr("proxies"), proxies);
                Value::Mapping(m)
            };
            let mut groups = Vec::with_capacity(GROUP_NAMES.len());
            for (name, opts) in SELECT_GROUPS {
                groups.push(select(name, opts));
                if name == MAIN {
                    let mut auto = Mapping::new();
                    auto.insert(ystr("name"), ystr(AUTO));
                    auto.insert(ystr("type"), ystr("url-test"));
                    auto.insert(ystr("url"), ystr(AUTO_TEST_URL));
                    auto.insert(ystr("interval"), Value::Number(AUTO_INTERVAL_SECS.into()));
                    auto.insert(ystr("tolerance"), Value::Number(AUTO_TOLERANCE_MS.into()));
                    auto.insert(ystr("lazy"), Value::Bool(true));
                    let members = picked.get(AUTO).map_or(node_names, Vec::as_slice);
                    auto.insert(ystr("proxies"), Value::Sequence(members.to_vec()));
                    groups.push(Value::Mapping(auto));
                }
            }
            groups
        }
    }

    /// 第一部分(预设 1)的规则:去掉去向的那一段 → 去向。二期加子分组之后只拿来核对升级不变量。
    const V1_RULES: &[(&str, &str)] = &[
        ("GEOIP,LAN", "DIRECT"),
        ("GEOSITE,category-ads-all", ADS),
        ("GEOSITE,openai", AI),
        ("GEOSITE,anthropic", AI),
        ("GEOSITE,google-gemini", AI),
        ("GEOSITE,xai", AI),
        ("GEOSITE,category-ai-!cn", AI),
        ("GEOSITE,netflix", MEDIA),
        ("GEOSITE,disney", MEDIA),
        ("GEOSITE,youtube", MEDIA),
        ("GEOSITE,spotify", MEDIA),
        ("GEOSITE,tiktok", MEDIA),
        ("GEOSITE,primevideo", MEDIA),
        ("GEOSITE,hbo", MEDIA),
        ("GEOSITE,hulu", MEDIA),
        ("GEOSITE,bahamut", MEDIA),
        ("GEOSITE,twitch", MEDIA),
        ("GEOSITE,abema", MEDIA),
        ("GEOSITE,dazn", MEDIA),
        ("GEOSITE,viu", MEDIA),
        ("GEOSITE,tvb", MEDIA),
        ("GEOSITE,biliintl", MEDIA),
        ("GEOSITE,telegram", TELEGRAM),
        ("GEOSITE,paypal", FINANCE),
        ("GEOSITE,stripe", FINANCE),
        ("GEOSITE,wise", FINANCE),
        ("GEOSITE,category-cryptocurrency", FINANCE),
        ("GEOSITE,steam", GAMES),
        ("GEOSITE,epicgames", GAMES),
        ("GEOSITE,nintendo", GAMES),
        ("GEOSITE,playstation", GAMES),
        ("GEOSITE,xbox", GAMES),
        ("GEOSITE,category-games-!cn", GAMES),
        ("GEOSITE,github", MAIN),
        ("GEOSITE,google", GOOGLE),
        ("GEOSITE,microsoft", MICROSOFT),
        ("GEOSITE,apple-cn", "DIRECT"),
        ("GEOSITE,apple", APPLE),
        ("GEOSITE,cn", DOMESTIC),
        ("GEOSITE,geolocation-!cn", MAIN),
        ("GEOIP,CN", DOMESTIC),
    ];

    /// 社交媒体、开发者服务的宽泛规则(第一部分没有):这些域名以前落 `geolocation-!cn` → 节点选择。
    const SOCIAL_DEV_BROAD: &[(&str, &str)] = &[
        ("GEOSITE,category-social-media-!cn", SOCIAL),
        ("GEOSITE,messenger", SOCIAL),
        ("GEOSITE,pinterest", SOCIAL),
        ("GEOSITE,snap", SOCIAL),
        ("GEOSITE,tumblr", SOCIAL),
        ("GEOSITE,line", SOCIAL),
        ("GEOSITE,category-dev", DEV),
        ("GEOSITE,atlassian", DEV),
    ];

    /// 沿每个分组的第一个选项(默认)一路走到终点:直连 / 拦截 / 节点(自动选择)。
    fn terminal(scheme: &Scheme, target: &str) -> String {
        let mut current = target.to_owned();
        for _ in 0..=scheme.groups.len() {
            match scheme.groups.iter().find(|g| g.name == current) {
                Some(g) if g.kind == scheme::KIND_SELECT => {
                    current = g.options.first().cloned().unwrap_or_default();
                }
                Some(g) => return format!("auto:{}", g.name),
                None => return current,
            }
        }
        current
    }

    /// 规则拆成(去掉去向的那段, 去向)。
    fn split_rule(rule: &str) -> (String, String) {
        let rule = rule.strip_suffix(",no-resolve").unwrap_or(rule);
        let (head, target) = rule.rsplit_once(',').unwrap();
        (head.to_owned(), target.to_owned())
    }

    /// 一条服务规则写成规则行(去掉去向)的样子。
    fn service_heads() -> Vec<(String, &'static Service)> {
        SERVICES
            .iter()
            .flat_map(|s| {
                s.matches.iter().map(move |m| {
                    let head = match m {
                        Match::Site(c) => format!("GEOSITE,{c}"),
                        Match::Suffix(d) => format!("DOMAIN-SUFFIX,{d}"),
                        Match::Keyword(k) => format!("DOMAIN-KEYWORD,{k}"),
                        Match::Lan | Match::Ip(_) => {
                            unreachable!("服务规则只有分类 / 域名 / 关键字")
                        }
                    };
                    (head, s)
                })
            })
            .collect()
    }

    /// ⭐⭐ 预设方案与第一部分:
    /// ① **大分组逐字节不变**(没建子分组时生成的就只有 15 个大分组,与第一部分原来的生成代码相同;覆盖全部分类 /
    ///    缺两个分类 / 没有规则数据 × 有无分组成员);
    /// ② **升级不变量**:第一部分的每条规则在预设 3 里还在,没建子分组时沿默认选项走到的终点不变;
    ///    多出来的只有服务规则(去向 = 它的大分组)、「国内 AI → 国内直连」(在 cn 之前)与社交媒体 / 开发者服务的
    ///    宽泛规则(在 cn 与 geolocation-!cn 之间,默认终点 = 节点选择的终点)。
    /// ⛔ 回写对照:子分组没挑节点也生成 ⇒ ① 红;服务规则没改走大分组 ⇒ ② 红;大分组改一个选项 ⇒ ① 红;
    ///    社交 / 开发者宽泛规则挪到 cn 之前或 geolocation-!cn 之后 ⇒ ② 红。
    #[test]
    fn the_preset_keeps_part_one_and_every_default_exit() {
        let mut some = all_categories();
        some.remove("xai");
        some.remove("steam");
        let nodes = || vec![node("a"), node("b"), node("c")];
        let mut picks = MemberPicks::new();
        picks.insert(AI.to_owned(), vec![1]);
        picks.insert(AUTO.to_owned(), vec![0, 2]);
        picks.insert(ADS.to_owned(), vec![0]);
        for available in [Some(&all_categories()), Some(&some), None] {
            for picks in [MemberPicks::new(), picks.clone()] {
                let (yaml, _) = build_preset_config_with(nodes(), available, &picks).unwrap();
                let names: Vec<Value> = ["a", "b", "c"].map(ystr).to_vec();
                let mut picked: HashMap<&str, Vec<Value>> = HashMap::new();
                for (g, idx) in &picks {
                    if let Some(g) = GROUP_NAMES.iter().copied().find(|n| n == g && *n != ADS) {
                        picked.insert(g, idx.iter().map(|i| names[*i].clone()).collect());
                    }
                }
                assert_eq!(
                    serde_yaml::to_string(&Value::Sequence(groups_of(&yaml))).unwrap(),
                    serde_yaml::to_string(&Value::Sequence(legacy::groups(&names, &picked)))
                        .unwrap()
                );
            }
        }
        let preset = preset_scheme();
        let rules: Vec<(String, String)> = preset_rules(Some(&all_categories()))
            .rules
            .iter()
            .filter(|r| !r.starts_with("MATCH,"))
            .map(|r| split_rule(r))
            .collect();
        for (head, v1_target) in V1_RULES {
            let (_, v3_target) = rules
                .iter()
                .find(|(h, _)| h == head)
                .unwrap_or_else(|| panic!("{head} 在预设 3 里不见了"));
            assert_eq!(
                terminal(&preset, v3_target),
                terminal(&preset, v1_target),
                "{head}:{v1_target} → {v3_target} 默认出口变了"
            );
        }
        let services = service_heads();
        let at = |head: &str| rules.iter().position(|(h, _)| h == head).unwrap();
        for (head, target) in rules
            .iter()
            .filter(|(h, _)| !V1_RULES.iter().any(|(v1, _)| v1 == h))
        {
            if head == "GEOSITE,category-ai-cn" {
                assert_eq!(target, DOMESTIC);
                continue;
            }
            if let Some((_, expected)) = SOCIAL_DEV_BROAD.iter().find(|(h, _)| h == head) {
                assert_eq!(target, expected, "{head}");
                assert_eq!(
                    terminal(&preset, target),
                    terminal(&preset, MAIN),
                    "{head}:默认出口要与以前的节点选择相同"
                );
                assert!(
                    at("GEOSITE,cn") < at(head) && at(head) < at("GEOSITE,geolocation-!cn"),
                    "{head} 要在 cn 之后、geolocation-!cn 之前"
                );
                continue;
            }
            let (_, s) = services
                .iter()
                .find(|(h, _)| h == head)
                .unwrap_or_else(|| panic!("多出来的规则 {head} 不是服务规则"));
            assert_eq!(target, s.parent, "{head}:没建子分组时应走大分组");
        }
        assert!(at("GEOSITE,category-ai-cn") < at("GEOSITE,cn"));
        // 国内 AI 默认直连(与预设 2 的「国内 AI」默认一致)。
        assert_eq!(terminal(&preset, DOMESTIC), "DIRECT");
    }

    /// ⭐⭐ 国内大模型 6 个:没建子分组 ⇒ 规则一条都不出(照旧由 `category-ai-cn` 直连、海外版由
    /// `category-ai-!cn` 走 AI 服务 —— 全体用户走法不变);建了 ⇒ 国内版、海外版、API 域名都指向子分组,
    /// 且排在两条宽泛 AI 规则之前。
    /// ⛔ 回写对照:国内大模型改用 `svc`(没建时改走大分组)⇒ 第一段变红。
    #[test]
    fn domestic_ai_services_change_nothing_until_built() {
        let domestic: Vec<&Service> = SERVICES.iter().filter(|s| s.domestic).collect();
        assert_eq!(
            domestic.iter().map(|s| s.name).collect::<Vec<_>>(),
            ["DeepSeek", "GLM", "Kimi", "MiniMax", "Qwen", "WorkBuddy"]
        );
        assert!(domestic.iter().all(|s| s.parent == AI));
        let rules = preset_rules(Some(&all_categories())).rules;
        for s in &domestic {
            assert!(
                !rules.iter().any(|r| r.ends_with(&format!(",{}", s.name))
                    || r.ends_with(&format!(",{AI}"))
                        && s.matches
                            .iter()
                            .any(|m| matches!(m, Match::Suffix(d) if r.contains(d)))),
                "{} 没建子分组却出了规则",
                s.name
            );
        }
        assert!(rules.contains(&format!("GEOSITE,category-ai-cn,{DOMESTIC}")));
        let picks: MemberPicks = domestic
            .iter()
            .map(|s| (s.name.to_owned(), vec![0]))
            .collect();
        let mut proxies = vec![node("a")];
        let built = scheme::render_parts(
            &preset_scheme(),
            &mut proxies,
            Some(&all_categories()),
            &picks,
        )
        .rules;
        let at = |rule: &str| {
            built
                .iter()
                .position(|r| r == rule)
                .unwrap_or_else(|| panic!("{rule} 不在"))
        };
        for rule in [
            "GEOSITE,deepseek,DeepSeek",
            "DOMAIN-SUFFIX,z.ai,GLM",
            "DOMAIN-SUFFIX,kimi.ai,Kimi",
            "DOMAIN-SUFFIX,hailuoai.video,MiniMax",
            "DOMAIN-SUFFIX,dashscope-intl.aliyuncs.com,Qwen",
            "DOMAIN-SUFFIX,workbuddy.ai,WorkBuddy",
            "DOMAIN-SUFFIX,tencent.sso.codebuddy.cn,WorkBuddy",
        ] {
            assert!(
                at(rule) < at(&format!("GEOSITE,category-ai-!cn,{AI}")),
                "{rule}"
            );
            assert!(
                at(rule) < at(&format!("GEOSITE,category-ai-cn,{DOMESTIC}")),
                "{rule}"
            );
        }
        // 只收 WorkBuddy 用的两个 CodeBuddy 主机,不把 CodeBuddy 整个收进来
        assert!(!built
            .iter()
            .any(|r| r.starts_with("DOMAIN-SUFFIX,codebuddy.")));
    }

    fn all_categories() -> HashSet<String> {
        let mut set: HashSet<String> = required_geosite_categories()
            .into_iter()
            .map(str::to_owned)
            .collect();
        set.insert("cn".to_owned());
        set
    }

    fn node(name: &str) -> Value {
        serde_yaml::from_str(&format!(
            "{{name: '{name}', type: trojan, server: s.example.com, port: 443, password: p}}"
        ))
        .unwrap()
    }

    fn groups_of(yaml: &str) -> Vec<Value> {
        let v: Value = serde_yaml::from_str(yaml).unwrap();
        v["proxy-groups"].as_sequence().unwrap().clone()
    }

    fn rules_of(yaml: &str) -> Vec<String> {
        let v: Value = serde_yaml::from_str(yaml).unwrap();
        v["rules"]
            .as_sequence()
            .unwrap()
            .iter()
            .map(|r| r.as_str().unwrap().to_owned())
            .collect()
    }

    fn position(rules: &[String], prefix: &str) -> usize {
        rules
            .iter()
            .position(|r| r.starts_with(prefix))
            .unwrap_or_else(|| panic!("no rule {prefix}"))
    }

    /// ⭐⭐ §6.5 组名契约:组名与顺序钉死 —— 改名会让用户记住的选择、置顶 / 隐藏 / 排序全部丢失。
    /// ⛔ 回写对照:任何一个组名改动 ⇒ 红。
    #[test]
    fn the_group_names_are_a_published_contract() {
        assert_eq!(
            GROUP_NAMES,
            [
                "节点选择",
                "自动选择",
                "AI 服务",
                "流媒体",
                "社交媒体",
                "Telegram",
                "支付金融",
                "Google",
                "Microsoft",
                "Apple",
                "开发者服务",
                "游戏平台",
                "国内直连",
                "其他流量",
                "广告拦截"
            ]
        );
        // ⭐ 服务子分组的(名字, 大分组)同样是契约(§6.5)—— 代理页的选择、置顶 / 隐藏 / 排序都按组名记。
        assert_eq!(
            SERVICES
                .iter()
                .map(|s| (s.name, s.parent))
                .collect::<Vec<_>>(),
            [
                ("OpenAI", "AI 服务"),
                ("Claude", "AI 服务"),
                ("Antigravity", "AI 服务"),
                ("Gemini", "AI 服务"),
                ("Grok", "AI 服务"),
                ("Copilot", "AI 服务"),
                ("Perplexity", "AI 服务"),
                ("Mistral", "AI 服务"),
                ("Hugging Face", "AI 服务"),
                // 国内大模型(只加不改)
                ("DeepSeek", "AI 服务"),
                ("GLM", "AI 服务"),
                ("Kimi", "AI 服务"),
                ("MiniMax", "AI 服务"),
                ("Qwen", "AI 服务"),
                ("WorkBuddy", "AI 服务"),
                ("Netflix", "流媒体"),
                ("Hulu 日本", "流媒体"),
                ("Disney+", "流媒体"),
                ("YouTube", "流媒体"),
                ("Prime Video", "流媒体"),
                ("HBO Max", "流媒体"),
                ("Paramount+", "流媒体"),
                ("Apple TV+", "流媒体"),
                ("Apple Music", "流媒体"),
                ("DAZN", "流媒体"),
                ("Crunchyroll", "流媒体"),
                ("iQIYI 国际版", "流媒体"),
                ("Peacock", "流媒体"),
                ("NBC", "流媒体"),
                ("Sling TV", "流媒体"),
                ("fuboTV", "流媒体"),
                ("Philo", "流媒体"),
                ("Starz", "流媒体"),
                ("Tubi", "流媒体"),
                ("Pluto TV", "流媒体"),
                ("Spotify", "流媒体"),
                ("myTV SUPER", "流媒体"),
                ("TVB Anywhere+", "流媒体"),
                ("ViuTV", "流媒体"),
                ("HOY TV", "流媒体"),
                ("RTHK", "流媒体"),
                ("X", "社交媒体"),
                ("Instagram", "社交媒体"),
                ("WhatsApp", "社交媒体"),
                ("Facebook", "社交媒体"),
                ("Discord", "社交媒体"),
                ("Reddit", "社交媒体"),
                // 首次公开发布前从流媒体 / Microsoft 移来(组名不变,按名字记的选择不丢)
                ("TikTok", "社交媒体"),
                ("LinkedIn", "社交媒体"),
                ("npm", "开发者服务"),
                ("GitHub", "开发者服务"),
                ("GitLab", "开发者服务"),
                ("Bitbucket", "开发者服务"),
                ("Docker", "开发者服务"),
                ("PyPI", "开发者服务"),
                ("JetBrains", "开发者服务"),
                ("Steam", "游戏平台"),
                ("Epic Games", "游戏平台"),
                ("Ubisoft", "游戏平台"),
                ("Humble Bundle", "游戏平台"),
                ("Xbox", "游戏平台"),
                ("PlayStation", "游戏平台"),
                ("Nintendo", "游戏平台"),
                ("EA", "游戏平台"),
                ("Battle.net", "游戏平台"),
                ("Riot Games", "游戏平台"),
                ("Rockstar Games", "游戏平台"),
                ("GOG.com", "游戏平台"),
                ("PayPal", "支付金融"),
                ("OKX", "支付金融"),
                ("Kraken", "支付金融"),
                ("Coinbase", "支付金融"),
                ("Crypto.com", "支付金融"),
                ("Google Play", "Google"),
                ("Azure", "Microsoft"),
            ]
        );
        for s in SERVICES {
            assert!(
                SERVICE_PARENTS.contains(&s.parent),
                "{} 挂在没有服务下拉的分组下",
                s.name
            );
            assert!(!s.matches.is_empty(), "{} 没有规则(D12)", s.name);
        }
        let nodes = vec![node("a"), node("b")];
        let (yaml, _) = build_preset_config(nodes.clone(), Some(&all_categories())).unwrap();
        let names = |yaml: &str| -> Vec<String> {
            groups_of(yaml)
                .iter()
                .map(|g| g["name"].as_str().unwrap().to_owned())
                .collect()
        };
        // 没建子分组 ⇒ 只有 15 个大分组。
        assert_eq!(names(&yaml), GROUP_NAMES.map(str::to_owned));
        // 全部建上 ⇒ 子分组紧跟在大分组后面(按服务清单的顺序)。
        let all: MemberPicks = SERVICES
            .iter()
            .map(|s| (s.name.to_owned(), vec![0]))
            .collect();
        let (yaml, _) = build_preset_config_with(nodes, Some(&all_categories()), &all).unwrap();
        let mut expected: Vec<String> = Vec::new();
        for top in GROUP_NAMES {
            expected.push(top.to_owned());
            expected.extend(
                SERVICES
                    .iter()
                    .filter(|s| s.parent == top)
                    .map(|s| s.name.to_owned()),
            );
        }
        assert_eq!(names(&yaml), expected);
        assert_eq!(expected.len(), 15 + 75); // 含 6 个国内大模型
        for name in expected {
            assert!(!name.contains(','), "组名不许含逗号(会把规则劈开)");
        }
    }

    /// ⭐ 建上全部服务子分组(含后补的 12 个)的预设配置**整份能过内核校验**,
    /// 用随包的 `GeoSite.dat` / `geoip.metadb`(分类不在规则数据里时内核拒收)。
    /// 要真内核:`PAW_MIHOMO_BIN=<jiojiopaw-mihomo 路径> cargo test -p jiojiopaw-core -- --ignored real_kernel`。
    /// 只跑 `-t`(只解析、不监听端口),每次一个新进程,跑完即退出。
    #[test]
    #[ignore = "needs a mihomo binary (PAW_MIHOMO_BIN)"]
    fn the_full_preset_passes_the_real_kernel_check() {
        let bin = std::env::var("PAW_MIHOMO_BIN").expect("PAW_MIHOMO_BIN");
        let bundled = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../apps/desktop/src-tauri/bundled");
        let dir = std::env::temp_dir().join(format!("paw-preset-kcheck-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for f in ["GeoSite.dat", "geoip.metadb"] {
            std::fs::copy(bundled.join(f), dir.join(f)).unwrap();
        }
        let all: MemberPicks = SERVICES
            .iter()
            .map(|s| (s.name.to_owned(), vec![0]))
            .collect();
        // ⚠ 要给真实的分类表:`None` ⇒ 规则数据类规则全部跳过,内核就什么分类都没核(10-10 自己踩过)
        let categories = geosite_index::categories_of(&dir.join("GeoSite.dat")).unwrap();
        let (yaml, skipped) =
            build_preset_config_with(vec![node("a"), node("b")], Some(&categories), &all).unwrap();
        assert!(
            skipped.is_empty(),
            "the bundled GeoSite.dat lacks {skipped:?}"
        );
        for rule in [
            "GEOSITE,azure,Azure",
            "GEOSITE,apple-music,Apple Music",
            "GEOSITE,gog,GOG.com",
            "DOMAIN-SUFFIX,daily-cloudcode-pa.googleapis.com,Antigravity",
            "GEOSITE,twitter,X",
            "GEOSITE,npmjs,npm",
            "DOMAIN-SUFFIX,bitbucket.org,Bitbucket",
            "GEOSITE,huggingface,Hugging Face",
            "GEOSITE,category-social-media-!cn,社交媒体",
            "GEOSITE,category-dev,开发者服务",
        ] {
            assert!(yaml.contains(rule), "{rule}");
        }
        let mut cfg: Value = serde_yaml::from_str(&yaml).unwrap();
        // 与装配一致(core_process 强制关自动更新):只用随包的 GeoSite.dat / geoip.metadb,不让内核去下载
        cfg["geo-auto-update"] = Value::Bool(false);
        let file = dir.join("preset.yaml");
        std::fs::write(&file, serde_yaml::to_string(&cfg).unwrap()).unwrap();
        let out = std::process::Command::new(&bin)
            .arg("-t")
            .arg("-d")
            .arg(&dir)
            .arg("-f")
            .arg(&file)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            out.status.success(),
            "the kernel rejected the full preset:\n{text}"
        );
        for s in ["Antigravity", "Apple Music", "Azure", "GOG.com"] {
            assert!(
                yaml.contains(&format!("name: {s}")) || yaml.contains(&format!("name: '{s}'")),
                "{s}"
            );
        }
    }

    /// ⭐ 默认值(每组第一个选项):代理优先;国内直连默认直连;广告拦截默认拦截;主组默认自动选择(Q7)。
    #[test]
    fn defaults_follow_the_proxy_first_decision() {
        let (yaml, _) = build_preset_config(vec![node("a")], Some(&all_categories())).unwrap();
        let first = |name: &str| -> String {
            groups_of(&yaml)
                .into_iter()
                .find(|g| g["name"].as_str() == Some(name))
                .unwrap()["proxies"][0]
                .as_str()
                .unwrap()
                .to_owned()
        };
        assert_eq!(first(MAIN), AUTO);
        for g in [
            AI, MEDIA, SOCIAL, TELEGRAM, FINANCE, GOOGLE, MICROSOFT, APPLE, DEV, GAMES, OTHERS,
        ] {
            assert_eq!(first(g), MAIN, "{g} 应默认走节点选择(代理优先)");
        }
        assert_eq!(first(DOMESTIC), "DIRECT");
        assert_eq!(first(ADS), "REJECT");
    }

    /// ⭐ D-1c:「自动选择」门槛 150ms、用到时才测 —— 门槛 0 会在差不多快的节点间来回换 IP。
    #[test]
    fn auto_select_does_not_flap() {
        let (yaml, _) = build_preset_config(vec![node("a")], Some(&all_categories())).unwrap();
        let auto = groups_of(&yaml)
            .into_iter()
            .find(|g| g["name"].as_str() == Some(AUTO))
            .unwrap();
        assert_eq!(auto["type"].as_str(), Some("url-test"));
        assert_eq!(auto["tolerance"].as_u64(), Some(150));
        assert_eq!(auto["lazy"].as_bool(), Some(true));
    }

    /// ⭐⭐ 规则顺序是承重的:服务规则在宽泛规则前、更具体的服务在前、服务在国内前、兜底在最后。
    /// ⛔ 回写对照:把 Google 挪到 Google Play 前、Disney+ 挪到 Hulu 日本前、把 Microsoft 挪到 Xbox / GitHub 前、
    ///    把 npm 挪到 GitHub 后、X 改用 `x` 分类 ⇒ 红。
    #[test]
    fn rule_order_puts_the_specific_before_the_general() {
        let rules = preset_rules(Some(&all_categories())).rules;
        assert_eq!(rules[0], "GEOIP,LAN,DIRECT,no-resolve");
        let at = |prefix: &str| position(&rules, prefix);
        let ads = at("GEOSITE,category-ads-all,");
        let broad = at("GEOSITE,category-ai-!cn,");
        // 国内大模型没建子分组时规则不出,它们的先后在 `domestic_ai_services_change_nothing_until_built` 里核
        for (head, s) in service_heads().into_iter().filter(|(_, s)| !s.domestic) {
            let p = at(&format!("{head},"));
            assert!(
                ads < p && p < broad,
                "{} 的 {head} 要在广告之后、宽泛规则之前",
                s.name
            );
        }
        let google = at("GEOSITE,google,");
        assert!(at("GEOSITE,google-gemini,") < google);
        assert!(at("GEOSITE,youtube,") < google);
        assert!(at("GEOSITE,google-play,") < google);
        assert!(at("DOMAIN-SUFFIX,hulu.jp,") < at("GEOSITE,disney,"));
        assert!(at("DOMAIN-SUFFIX,peacocktv.com,") < at("GEOSITE,nbcuniversal,"));
        assert!(at("GEOSITE,apple-tvplus,") < at("GEOSITE,apple,"));
        assert!(at("GEOSITE,mytvsuper,") < at("GEOSITE,tvb,"));
        assert!(at("DOMAIN-SUFFIX,tvbanywhere.com,") < at("GEOSITE,tvb,"));
        // Antigravity 的域名混在 google-gemini 里 ⇒ 它的规则必须排在 Gemini 前
        assert!(
            at("DOMAIN-SUFFIX,daily-cloudcode-pa.googleapis.com,") < at("GEOSITE,google-gemini,")
        );
        assert!(at("DOMAIN-SUFFIX,antigravity-unleash.goog,") < at("GEOSITE,google-gemini,"));
        assert!(at("GEOSITE,apple-music,") < at("GEOSITE,apple,"));
        let microsoft = at("GEOSITE,microsoft,");
        assert!(at("GEOSITE,azure,") < microsoft);
        assert!(at("GEOSITE,linkedin,") < microsoft);
        assert!(at("DOMAIN-SUFFIX,copilot.microsoft.com,") < microsoft);
        assert!(at("GEOSITE,xbox,") < microsoft);
        assert!(at("GEOSITE,github,") < microsoft);
        // github 分类含 npm ⇒ npm 必须在 GitHub 前
        assert!(at("GEOSITE,npmjs,") < at("GEOSITE,github,"));
        // `x` 分类含 xAI 的域名(grok.com 等)⇒ X 只用 `twitter`,不依赖 Grok 排在前面
        assert!(!rules.iter().any(|r| r.starts_with("GEOSITE,x,")));
        assert!(at("GEOSITE,instagram,") < at("GEOSITE,facebook,"));
        assert!(at("GEOSITE,whatsapp,") < at("GEOSITE,facebook,"));
        assert!(at("GEOSITE,apple-cn,DIRECT") < at("GEOSITE,apple,"));
        let cn = at("GEOSITE,cn,");
        for svc in [
            "openai",
            "netflix",
            "telegram",
            "paypal",
            "steam",
            "google",
            "microsoft",
            "apple",
        ] {
            assert!(
                at(&format!("GEOSITE,{svc},")) < cn,
                "{svc} 必须排在国内之前"
            );
        }
        assert!(at("DOMAIN-SUFFIX,iq.com,") < cn, "iQIYI 国际版走代理");
        assert!(cn < at("GEOSITE,geolocation-!cn,"));
        assert!(rules.contains(&"DOMAIN-KEYWORD,rthk,流媒体".to_owned()));
        assert_eq!(rules.last().unwrap(), "MATCH,其他流量");
        // 没建子分组 ⇒ 服务规则走大分组
        assert!(rules.contains(&"GEOSITE,github,开发者服务".to_owned()));
        assert!(rules.contains(&"GEOSITE,tiktok,社交媒体".to_owned()));
        assert!(rules.contains(&"GEOSITE,linkedin,社交媒体".to_owned()));
        assert!(rules.contains(&"GEOSITE,huggingface,AI 服务".to_owned()));
    }

    /// ⭐⭐ 服务子分组:放了节点才生成,选项 = 加进去的节点 + 大分组(默认第一个节点);
    /// 没放 / 放的下标都不在 ⇒ 不生成,规则改走大分组;大分组的选项里不列子分组。
    /// ⛔ 回写对照:没挑也生成(只剩大分组一个选项)⇒ 红;子分组把挑的节点以外的节点也列进来 ⇒ 红。
    #[test]
    fn a_service_sub_group_exists_only_with_picked_nodes() {
        let nodes = || vec![node("a"), node("b"), node("c")];
        let cats = all_categories();
        let (yaml, _) = build_preset_config(nodes(), Some(&cats)).unwrap();
        let config = parsed(&yaml);
        assert!(rules_of(&yaml).contains(&"GEOSITE,netflix,流媒体".to_owned()));
        assert!(!config["proxy-groups"]
            .as_sequence()
            .unwrap()
            .iter()
            .any(|g| g["name"].as_str() == Some("Netflix")));

        let mut picks = MemberPicks::new();
        picks.insert("Netflix".to_owned(), vec![2, 1]);
        picks.insert("Disney+".to_owned(), vec![9]);
        let (yaml, _) = build_preset_config_with(nodes(), Some(&cats), &picks).unwrap();
        let config = parsed(&yaml);
        assert_eq!(members(&config, "Netflix"), ["c", "b", MEDIA]);
        assert_eq!(group(&config, "Netflix")["type"].as_str(), Some("select"));
        assert!(!members(&config, MEDIA).contains(&"Netflix".to_owned()));
        let rules = rules_of(&yaml);
        assert!(rules.contains(&"GEOSITE,netflix,Netflix".to_owned()));
        // 下标都不在 ⇒ 不生成,规则走大分组
        assert!(rules.contains(&"GEOSITE,disney,流媒体".to_owned()));
        assert!(!config["proxy-groups"]
            .as_sequence()
            .unwrap()
            .iter()
            .any(|g| g["name"].as_str() == Some("Disney+")));
        assert!(check_generated(&config).is_ok());
    }

    /// 每条规则的去向都是存在的分组或内建策略 —— 指向不存在的组,内核会拒收整份配置。
    #[test]
    fn every_rule_target_and_group_option_exists() {
        let (yaml, _) =
            build_preset_config(vec![node("a"), node("b")], Some(&all_categories())).unwrap();
        let groups = groups_of(&yaml);
        let mut known: HashSet<String> = groups
            .iter()
            .map(|g| g["name"].as_str().unwrap().to_owned())
            .collect();
        known.extend(["DIRECT", "REJECT", "a", "b"].map(str::to_owned));
        for rule in rules_of(&yaml) {
            let target = rule
                .split(',')
                .nth(if rule.starts_with("MATCH") { 1 } else { 2 })
                .unwrap();
            assert!(known.contains(target), "{rule} 指向不存在的 {target}");
        }
        for g in &groups {
            for member in g["proxies"].as_sequence().unwrap() {
                assert!(known.contains(member.as_str().unwrap()), "{member:?}");
            }
        }
    }

    /// ⭐ §6.9:本机数据里没有的分类 ⇒ 那条跳过(内核遇到不存在的分类会拒收整份配置);数据不在 ⇒ 只留兜底。
    /// ⛔ 回写对照:不核对就照写 ⇒ 红。
    #[test]
    fn missing_categories_are_skipped_and_no_data_means_only_the_fallback() {
        let mut some = all_categories();
        some.remove("xai");
        some.remove("hbo");
        let out = preset_rules(Some(&some));
        assert_eq!(out.skipped, ["xai", "hbo"]);
        assert!(!out
            .rules
            .iter()
            .any(|r| r.contains(",xai,") || r.contains(",hbo,")));
        // 没有规则数据 ⇒ 分类类规则全部跳过;PAW 维护的域名 / 关键字规则不要数据文件,照写。
        let bare = preset_rules(None).rules;
        assert_eq!(bare.last().map(String::as_str), Some("MATCH,其他流量"));
        for r in &bare[..bare.len() - 1] {
            assert!(
                r.starts_with("DOMAIN-SUFFIX,") || r.starts_with("DOMAIN-KEYWORD,"),
                "{r}"
            );
        }
    }

    /// 节点名与组名 / 内建名相同 ⇒ 改名(同名会让内核拒收整份配置)。
    #[test]
    fn nodes_named_like_a_group_are_renamed() {
        let (yaml, _) = build_preset_config(
            vec![
                node("Telegram"),
                node("DIRECT"),
                node("节点选择"),
                node("美国 01"),
            ],
            Some(&all_categories()),
        )
        .unwrap();
        let v: Value = serde_yaml::from_str(&yaml).unwrap();
        let names: Vec<&str> = v["proxies"]
            .as_sequence()
            .unwrap()
            .iter()
            .map(|p| p["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["Telegram-1", "DIRECT-1", "节点选择-1", "美国 01"]);
    }

    /// ⭐ Q8:只有节点的订阅 YAML 套预设;有分组没规则的不动;有自己规则的不动;没有节点报错不在这里。
    #[test]
    fn a_bare_profile_gets_the_preset_and_others_are_left_alone() {
        let cats = all_categories();
        let mut bare: Value =
            serde_yaml::from_str("proxies:\n- {name: a, type: ss, server: s, port: 1, cipher: aes-128-gcm, password: p}\n")
                .unwrap();
        assert!(matches!(
            apply_preset_to_bare_profile(&mut bare, Some(&cats)),
            BareProfile::Applied(_)
        ));
        assert_eq!(
            bare["proxy-groups"].as_sequence().unwrap().len(),
            GROUP_NAMES.len()
        );
        assert_eq!(
            bare["rules"]
                .as_sequence()
                .unwrap()
                .last()
                .unwrap()
                .as_str(),
            Some("MATCH,其他流量")
        );

        let mut grouped: Value = serde_yaml::from_str(
            "proxies:\n- {name: a, type: ss, server: s, port: 1, cipher: aes-128-gcm, password: p}\nproxy-groups:\n- {name: G, type: select, proxies: [a]}\n",
        )
        .unwrap();
        assert_eq!(
            apply_preset_to_bare_profile(&mut grouped, Some(&cats)),
            BareProfile::GroupsWithoutRules
        );

        let mut ruled: Value = serde_yaml::from_str(
            "proxies:\n- {name: a, type: ss, server: s, port: 1, cipher: aes-128-gcm, password: p}\nrules: [MATCH,DIRECT]\n",
        )
        .unwrap();
        let before = ruled.clone();
        assert_eq!(
            apply_preset_to_bare_profile(&mut ruled, Some(&cats)),
            BareProfile::Untouched
        );
        assert_eq!(ruled, before);
    }

    /// 没有节点 ⇒ 报错(调用方给最简配置;空的「自动选择」会让内核拒收,二次确认 S6)。
    #[test]
    fn no_nodes_is_an_error() {
        assert!(build_preset_config(Vec::new(), Some(&all_categories())).is_err());
    }

    fn parsed(yaml: &str) -> Value {
        serde_yaml::from_str(yaml).unwrap()
    }

    fn group<'a>(config: &'a Value, name: &str) -> &'a Value {
        config["proxy-groups"]
            .as_sequence()
            .unwrap()
            .iter()
            .find(|g| g["name"].as_str() == Some(name))
            .unwrap()
    }

    fn members(config: &Value, name: &str) -> Vec<String> {
        group(config, name)["proxies"]
            .as_sequence()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_owned())
            .collect()
    }

    /// ⭐ 能挑节点的 = 11 个大分组(没有「国内直连」「广告拦截」,也没有「节点选择」
    /// 「自动选择」—— 这两组一律全部节点)+ 全部服务子分组。
    /// ⛔ 回写对照:把「节点选择」或「自动选择」加回能挑表 ⇒ 前两条变红。
    #[test]
    fn pickable_groups_leave_out_domestic_and_ads() {
        assert!(!PICKABLE_GROUPS.contains(&MAIN), "节点选择一律全部节点");
        assert!(!PICKABLE_GROUPS.contains(&AUTO), "自动选择一律全部节点");
        assert!(!PICKABLE_GROUPS.contains(&ADS));
        assert!(!PICKABLE_GROUPS.contains(&DOMESTIC));
        let names = pickable_names();
        assert_eq!(names.len(), 11 + SERVICES.len());
        // 能挑的大分组在预设里都列着节点
        let scheme = preset_scheme();
        for g in PICKABLE_GROUPS {
            let group = scheme.groups.iter().find(|x| x.name == g).unwrap();
            assert!(group.options.iter().any(|o| o == scheme::NODES), "{g}");
        }
        assert!(service("Netflix").is_some_and(|s| s.parent == MEDIA));
        assert!(service("流媒体").is_none());
    }

    #[test]
    fn a_picked_group_contains_only_the_picked_nodes() {
        let mut picks = MemberPicks::new();
        picks.insert(AI.to_owned(), vec![1]);
        picks.insert(AUTO.to_owned(), vec![0, 2]);
        let (yaml, _) = build_preset_config_with(
            vec![node("a"), node("b"), node("c")],
            Some(&all_categories()),
            &picks,
        )
        .unwrap();
        let config = parsed(&yaml);
        // 手动挑的分组只有挑中的节点 —— 不再有「节点选择 / 自动选择 / 直连」
        assert_eq!(members(&config, AI), vec!["b"]);
        assert_eq!(members(&config, AUTO), vec!["a", "c"]);
        // 没挑的分组照预设
        assert_eq!(
            members(&config, MEDIA),
            vec![MAIN, AUTO, "DIRECT", "a", "b", "c"]
        );
        assert!(check_generated(&config).is_ok());
    }

    #[test]
    fn picks_that_cannot_apply_are_ignored() {
        let mut picks = MemberPicks::new();
        picks.insert(ADS.to_owned(), vec![0]); // 不能挑节点的分组
        picks.insert("别的分组".to_owned(), vec![0]); // 不认识的分组
        picks.insert(AI.to_owned(), vec![9]); // 下标越界 ⇒ 等于没挑
        let (yaml, _) =
            build_preset_config_with(vec![node("a")], Some(&all_categories()), &picks).unwrap();
        let config = parsed(&yaml);
        assert_eq!(members(&config, ADS), vec!["REJECT", "DIRECT"]);
        assert_eq!(members(&config, AI), vec![MAIN, AUTO, "DIRECT", "a"]);
    }

    #[test]
    fn picks_follow_renamed_nodes() {
        // 节点名与组名撞了会被改名(Google → Google-1);挑的是下标,改名后照样对得上
        let mut picks = MemberPicks::new();
        picks.insert(MEDIA.to_owned(), vec![0]);
        let (yaml, _) =
            build_preset_config_with(vec![node("Google")], Some(&all_categories()), &picks)
                .unwrap();
        let config = parsed(&yaml);
        let picked = members(&config, MEDIA);
        assert_eq!(picked.len(), 1);
        assert_ne!(picked[0], "Google");
        assert!(check_generated(&config).is_ok());
    }

    #[test]
    fn check_generated_catches_what_the_core_would_reject() {
        let (yaml, _) = build_preset_config(vec![node("a")], Some(&all_categories())).unwrap();
        let good = parsed(&yaml);
        assert!(check_generated(&good).is_ok());

        // T5:主组不在第一
        let mut swapped = good.clone();
        swapped["proxy-groups"]
            .as_sequence_mut()
            .unwrap()
            .swap(0, 1);
        assert!(check_generated(&swapped).unwrap_err().contains("first"));
        // T4:空分组
        let mut empty = good.clone();
        empty["proxy-groups"][1]["proxies"] = Value::Sequence(Vec::new());
        assert!(check_generated(&empty).unwrap_err().contains("no members"));
        // 成员不存在
        let mut dangling = good.clone();
        dangling["proxy-groups"][1]["proxies"] = Value::Sequence(vec![ystr("ghost")]);
        assert!(check_generated(&dangling).unwrap_err().contains("ghost"));
        // 规则去向不存在
        let mut rule = good.clone();
        rule["rules"]
            .as_sequence_mut()
            .unwrap()
            .push(ystr("DOMAIN,x.com,不存在的组"));
        assert!(check_generated(&rule).unwrap_err().contains("x.com"));
        // ⭐ 三期:逻辑组合的去向在括号外(⛔ 回写对照:按每个逗号拆 ⇒ 第一条被当成「去向不存在」⇒ 红)
        let mut logic = good.clone();
        let seq = logic["rules"].as_sequence_mut().unwrap();
        seq.insert(0, ystr("AND,((RULE-SET,a),(NOT,((RULE-SET,b)))),REJECT"));
        seq.insert(
            0,
            ystr("OR,((DOMAIN,a.com),(DST-PORT,443)),DIRECT,no-resolve"),
        );
        assert!(check_generated(&logic).is_ok());
        logic["rules"]
            .as_sequence_mut()
            .unwrap()
            .insert(0, ystr("AND,((DOMAIN,a.com),(DST-PORT,443)),不存在的组"));
        assert!(check_generated(&logic).is_err());
        // 节点与分组同名
        let mut clash = good;
        clash["proxies"][0]["name"] = ystr(AI);
        assert!(check_generated(&clash).is_err());
    }
}
