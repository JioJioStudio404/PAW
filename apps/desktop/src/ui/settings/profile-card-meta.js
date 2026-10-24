// @ts-check
/**
 * 订阅文件卡 / 节点订阅卡的第二、三行(定案)。
 *
 * ```
 * 干杯                              🗑
 * VLESS 239 · VMess 196 · SS 155  +2      ← 第二行:协议分布,前 3 种 + 「+N」;悬停列全
 * 670 个节点                2026-09-26    ← 第三行:左 节点数,右 日期
 * ```
 *
 * - 日期:订阅文件 = 导入日期,节点订阅 = 分组建立日期,一律右下角。**没有记录就留空** ——
 *   不拿文件修改时间冒充。
 * - 远程节点源(proxy-providers)的节点只有这份订阅**正在使用**、内核拉下来之后才知道:
 *   那时显示总数(本地 + 远程);否则本地有节点显示「58+」并悬停说明,本地没有就留空。
 *
 * 纯 DOM 构建,不碰 IPC —— 远程节点数由调用方以函数注入,便于测试。
 *
 * @module ui/settings/profile-card-meta
 */

/** @type {Record<string, string>} */
const PROTOCOL_LABELS = {
    vless: 'VLESS',
    vmess: 'VMess',
    ss: 'SS',
    ssr: 'SSR',
    trojan: 'Trojan',
    hysteria2: 'HY2',
    hysteria: 'HY',
    tuic: 'TUIC',
    anytls: 'AnyTLS',
    wireguard: 'WG',
    socks5: 'SOCKS5',
    http: 'HTTP',
};

/** @param {string} type @returns {string} */
export function protocolLabel(type) {
    const key = String(type || '').toLowerCase();
    return PROTOCOL_LABELS[key] || key.toUpperCase();
}

/**
 * 协议分布的两种写法:卡片上的短句(前 `limit` 种 + 「+N」)和悬停的全文。
 * @param {Array<{type: string, count: number}>|null|undefined} protocols 后端已按数量排好
 * @param {number} [limit]
 * @returns {{ short: string, full: string } | null} 没有协议时为 null(第二行不画)
 */
export function protocolMix(protocols, limit = 3) {
    if (!Array.isArray(protocols) || protocols.length === 0) return null;
    const parts = protocols.map((p) => `${protocolLabel(p.type)} ${p.count}`);
    const rest = parts.length - limit;
    const head = parts.slice(0, limit).join(' · ');
    return {
        short: rest > 0 ? `${head}  +${rest}` : head,
        full: parts.join(' · '),
    };
}

/**
 * 本地日期 `YYYY-MM-DD`(与远程订阅卡右下角的到期日同一写法)。
 * @param {number|null|undefined} unixSeconds
 * @returns {string} 没有时间时为空串
 */
export function isoDate(unixSeconds) {
    if (!unixSeconds || !Number.isFinite(unixSeconds)) return '';
    const d = new Date(unixSeconds * 1000);
    return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}-${String(d.getDate()).padStart(2, '0')}`;
}

/**
 * ⭐⭐ 订阅里内核不认识的节点协议(后端按内核协议表数出来的 `unsupported_protocols`)。
 * - `none`:都认识;
 * - `partial`:装配时去掉它们、其余照常能用;
 * - `all`:本地节点全不认识、也没有外部节点源 ⇒ 装配不动它,内核整份拒收,切换会被拒。
 * 判断与装配(`repair::drop_unsupported_proxies`)同一条:「一个可用的都不剩」才算 `all`。
 * @param {any} configInfo
 * @returns {{ state: 'none'|'partial'|'all', bad: number, total: number, usable: number, list: Array<{ type: string, count: number }> }}
 */
export function unsupportedState(configInfo) {
    /** @type {Array<{ type: string, count: number }>} */
    const list = Array.isArray(configInfo?.unsupported_protocols) ? configInfo.unsupported_protocols : [];
    const bad = list.reduce((/** @type {number} */ n, p) => n + (Number(p?.count) || 0), 0);
    const local = typeof configInfo?.node_count === 'number' && configInfo.node_count >= 0 ? configInfo.node_count : bad;
    const total = Math.max(local, bad);
    if (bad === 0) return { state: 'none', bad: 0, total, usable: total, list };
    const providers = Number(configInfo?.proxy_providers) || 0;
    const state = bad >= total && providers === 0 ? 'all' : 'partial';
    return { state, bad, total, usable: Math.max(total - bad, 0), list };
}

/** 「可用 N / M 个节点」。 @param {ReturnType<typeof unsupportedState>} u @param {Record<string, string>} t */
export function usableText(u, t) {
    return (t.subNodeUsable || '{ok} of {total} nodes usable').replace('{ok}', String(u.usable)).replace('{total}', String(u.total));
}

/** 悬停:去掉了哪些协议的节点。 @param {ReturnType<typeof unsupportedState>} u @param {Record<string, string>} t */
export function leftOutHint(u, t) {
    return (t.subProtocolLeftOutTip || 'Left out (protocols the core does not support): {list}')
        .replace('{list}', u.list.map((p) => `${p.type} × ${p.count}`).join(', '));
}

/**
 * @param {object} opts
 * @param {'file'|'node'} opts.kind
 * @param {{ node_count?: number|null, protocols?: Array<{type: string, count: number}>|null,
 *           proxy_providers?: number|null, last_updated?: number|null,
 *           unsupported_protocols?: Array<{type: string, count: number}>|null }} opts.configInfo
 * @param {boolean} opts.isCurrent 这份订阅正在使用(只有它的远程节点源被内核加载了)
 * @param {Record<string, string>} opts.t 当前语言的词条
 * @param {() => Promise<number|null>} [opts.remoteNodeCount] 读内核里远程节点源的节点数
 * @returns {{ row2: HTMLElement|null, row3: HTMLElement|null }}
 */
export function buildCardMetaRows({ kind, configInfo, isCurrent, t, remoteNodeCount }) {
    // ── 第二行:协议分布 ─────────────────────────────────────────────
    /** @type {HTMLElement|null} */
    let row2 = null;
    const mix = protocolMix(configInfo.protocols);
    if (mix) {
        row2 = document.createElement('div');
        row2.className = 'text-[13px] truncate leading-tight flex items-center gap-1 min-w-0';
        const span = document.createElement('span');
        span.className = 'text-[var(--text-tertiary)] truncate';
        span.dataset.protocolMix = '';
        span.textContent = mix.short;
        span.title = mix.full;
        row2.appendChild(span);
    }

    // ── 第三行:左 节点数,右 日期 ────────────────────────────────────
    const local = typeof configInfo.node_count === 'number' && configInfo.node_count >= 0
        ? configInfo.node_count
        : -1;
    const providers = Number(configInfo.proxy_providers) || 0;
    const countOf = (/** @type {string} */ n) => (t.subNodeCount || '{n} nodes').replace('{n}', n);
    let countText = '';
    let countHint = '';
    if (providers > 0) {
        // 远程部分未知:本地有节点 ⇒「58+」;本地没有 ⇒ 留空(启用后由下面异步补上总数)。
        if (local > 0) countText = countOf(`${local}+`);
        countHint = (t.subRemoteSourcesHint || '{n} remote node source(s) — the total shows once this profile is in use')
            .replace('{n}', String(providers));
    } else if (local >= 0) {
        countText = countOf(String(local));
    }
    // ⭐ 部分节点协议不受支持 ⇒ 装配时去掉它们,其余照常能用 ⇒ 写「可用 N / 共 M 个节点」,悬停列出去掉的
    if (unsupportedState(configInfo).state === 'partial') {
        const u = unsupportedState(configInfo);
        countText = usableText(u, t);
        countHint = leftOutHint(u, t);
    }
    const dateText = isoDate(configInfo.last_updated);

    /** @type {HTMLElement|null} */
    let row3 = null;
    if (countText || dateText || (providers > 0 && isCurrent)) {
        row3 = document.createElement('div');
        row3.className = 'mt-auto flex items-center justify-between gap-2 text-[13px] tabular-nums';
        const cnt = document.createElement('span');
        cnt.className = 'text-[var(--text-muted)] truncate';
        cnt.dataset.nodeCount = '';
        cnt.textContent = countText;
        if (countHint) cnt.title = countHint;
        row3.appendChild(cnt);
        if (dateText) {
            const date = document.createElement('span');
            // 中性色:导入 / 建立日期不是「多久没更新」,不套远程订阅那套陈旧度配色。
            date.className = 'shrink-0 ml-auto text-[var(--text-tertiary)]';
            date.dataset.cardDate = '';
            date.textContent = dateText;
            date.title = kind === 'node'
                ? (t.subGroupCreatedOn || 'Group created')
                : (t.subImportedOn || 'Imported');
            row3.appendChild(date);
        }
        if (providers > 0 && isCurrent && remoteNodeCount) {
            void remoteNodeCount().then((remote) => {
                if (typeof remote !== 'number' || remote < 0) return; // 读不到 ⇒ 保持原样
                cnt.textContent = countOf(String(Math.max(local, 0) + remote));
                cnt.removeAttribute('title');
            }).catch(() => { /* 读不到 ⇒ 保持原样 */ });
        }
    }
    return { row2, row3 };
}
