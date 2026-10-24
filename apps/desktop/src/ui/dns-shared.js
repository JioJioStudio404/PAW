// @ts-check
/**
 * Shared DNS logic — single source of truth for DNS configuration,
 * validation, rewrite payload construction, and toggle UI initialization.
 *
 * Consumed by both settings.js and dns.js to eliminate code duplication.
 *
 * @module ui/dns-shared
 */

// `closeAllConnections` 已从本模块彻底移除（不是闲置留着）——
// 留一个能 import 的名字，就是给「顺手再断一次」留一条回头路。
import { getConfig, invoke } from '../api.js';
import { dnsLogger } from '../utils/logger.js';
import { showNotification } from './notifications.js';
import { withDetail } from '../utils/error-text.js';
import { invalidateSettingsCache } from './cache.js';
import { translations, currentLang, t as i18nT } from '../i18n.js';
import { COMMANDS } from '@jiojiopaw/shared';
import * as dialog from './overlay/dialog.js';
import { getSetting, saveSetting } from './settings-helpers.js';
import { appStore } from './state.js';
import { submitRuntimeIntent } from './lifecycle.js';
import { Bus, Events } from './events.js';

// ---------------------------------------------------------------------------
//  Helper: DNS rewrite enabled state (default true for new users)
// ---------------------------------------------------------------------------

/**
 * Check if DNS rewrite is saved as enabled in settings.json.
 * Default to true for new users (security feature).
 * @returns {Promise<boolean>}
 */
async function isDnsRewriteSavedEnabled() {
    const saved = await getSetting('dns_rewrite_enabled', null);
    if (saved !== null) {
        return saved;
    }
    // Migrate from legacy localStorage.dnsRewrite
    const legacy = localStorage.getItem('dnsRewrite');
    if (legacy !== null) {
        const enabled = legacy === 'true';
        saveSetting('dns_rewrite_enabled', enabled).catch(() => {});
        localStorage.removeItem('dnsRewrite');
        return enabled;
    }
    return true; // Default
}

// ---------------------------------------------------------------------------
//  Default DNS configuration
// ---------------------------------------------------------------------------

export const DEFAULT_DNS_CONFIG = {
    nameserver: [
        'https://doh.pub/dns-query',
        'https://dns.alidns.com/dns-query',
    ],
    // **产品永不提供 fallback 默认值**，这里必须保持空数组。
    // 后端的 `DEFAULT_FALLBACKS`（同一组 cloudflare/google DoH）已按发布阻断项删除，而这个
    // 常量只用于预填下面那个弹窗的 textarea —— 弹窗的「确定」会把 textarea 的内容当成
    // **显式用户意图**写回 `dns_fallbacks`，后端的四档优先级按设计不覆盖显式意图。所以这里
    // 一旦有值，用户点一次确定就等于亲手把后端删掉的默认值喂回去：`fallback` 非空 ⇒ 注入
    // `fallback-filter{geoip: true, geoip-code: CN}` ⇒ GeoIP 非 CN 的解析结果全被判为污染、
    // 改等直连不可达的 cloudflare/google（§5.1b 的第二条独立断流成因）。
    /** @type {string[]} */
    fallback: [],
    // 解析代理节点 `server:` 域名的专用解析器。全部零依赖（IP 直连），
    // 因为它必须在代理还没连通时就能工作 —— 用需二次引导的主机名会成环（即断流根因）。
    // 与后端 `DEFAULT_PROXY_SERVER_DNS` 保持一致；留空时后端自己用这组值。
    proxyServer: [
        'tls://223.5.5.5:853',
        'tls://1.12.12.12:853',
        '223.5.5.5',
        '119.29.29.29',
    ],
};

// ---------------------------------------------------------------------------
//  DNS config helpers
// ---------------------------------------------------------------------------

/**
 * The user's own setting, or `[]` when it is unset **or equal to the product
 * default**. The DNS dialog used to prefill the defaults, so one click on 确定 stored them as an
 * explicit choice that then pushed the subscription's own resolvers aside (the same trap
 * `fallback` was fixed for earlier). The backend applies the same rule
 * (`explicit_dns_setting`), so both sides agree on what "set" means.
 * @param {unknown} value
 * @param {string[]} productDefault
 * @returns {string[]}
 */
function explicitDnsSetting(value, productDefault) {
    if (!Array.isArray(value) || value.length === 0) return [];
    const same = value.length === productDefault.length
        && value.every((entry, i) => String(entry).trim() === productDefault[i]);
    return same ? [] : value.map(String);
}

/**
 * Fetch the user's **own** DNS settings from the backend. An empty list means "not set" — the
 * subscription's own value, or else the product default, applies (the dialog shows the
 * defaults as placeholders instead of prefilling them).
 *
 * @returns {Promise<{ nameserver: string[], fallback: string[], proxyServer: string[], enhancedMode: string|null }>}
 */
export async function getDnsConfig() {
    try {
        const settings = await invoke(COMMANDS.GET_SETTINGS);
        return {
            nameserver: explicitDnsSetting(settings.dns_nameservers, DEFAULT_DNS_CONFIG.nameserver),
            fallback: settings.dns_fallbacks || DEFAULT_DNS_CONFIG.fallback,
            proxyServer: explicitDnsSetting(settings.dns_proxy_server_nameservers, DEFAULT_DNS_CONFIG.proxyServer),
            enhancedMode: settings.dns_enhanced_mode || null,
        };
    } catch (e) {
        dnsLogger.warn('Failed to get DNS settings, using defaults', e);
        return { nameserver: [], fallback: [], proxyServer: [], enhancedMode: null };
    }
}

/**
 * Does the active subscription carry its own node-server DNS, and has the user
 * confirmed "use mine anyway" for exactly that content? `null` = no such conflict possible.
 * @returns {Promise<{ profile: string, entries: string[], confirmed: boolean } | null>}
 */
async function getDnsPsnStatus() {
    try {
        return (await invoke(COMMANDS.DNS_PSN_STATUS)) || null;
    } catch (e) {
        dnsLogger.warn('Failed to read the subscription node-server DNS status', e);
        return null;
    }
}

// ---------------------------------------------------------------------------
//  DNS validation helpers
// ---------------------------------------------------------------------------

/**
 * Validate an IPv6 address string.
 *
 * @param {string} ipv6
 * @returns {boolean}
 */
export function isValidIPv6(ipv6) {
    if (!ipv6.includes(':')) return false;
    if ((ipv6.match(/::/g) || []).length > 1) return false;
    const groups = ipv6.split(':');
    if (groups.length > 8) return false;
    return groups.every(g => g === '' || /^[0-9a-fA-F]{1,4}$/.test(g));
}

/**
 * Validate a DNS server address.
 * Supports DoH (https://), DoT (tls://), IPv4, and IPv6 formats.
 *
 * @param {string} url
 * @returns {boolean}
 */
export function isValidDns(url) {
    // DoH (DNS over HTTPS)
    if (url.startsWith('https://')) {
        try {
            const parsed = new URL(url);
            return parsed.hostname.length > 0;
        } catch {
            return false;
        }
    }

    // DoT (DNS over TLS)
    if (url.startsWith('tls://')) {
        const host = url.slice(6);
        if (!host || host.includes(' ')) return false;

        const ipv6WithPortMatch = host.match(/^\[([0-9a-fA-F:]+)\]:(\d+)$/);
        if (ipv6WithPortMatch) {
            const port = parseInt(ipv6WithPortMatch[2], 10);
            return isValidIPv6(ipv6WithPortMatch[1]) && port > 0 && port <= 65535;
        }

        const ipv6BareMatch = host.match(/^\[([0-9a-fA-F:]+)\]$/);
        if (ipv6BareMatch) {
            return isValidIPv6(ipv6BareMatch[1]);
        }

        const portMatch = host.match(/^([^:]+):(\d+)$/);
        if (portMatch) {
            const port = parseInt(portMatch[2], 10);
            return port > 0 && port <= 65535;
        }

        return host.length > 0;
    }

    // IPv4 with optional port
    const ipv4Match = url.match(/^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})(?::(\d+))?$/);
    if (ipv4Match) {
        const octets = [ipv4Match[1], ipv4Match[2], ipv4Match[3], ipv4Match[4]];
        const validOctets = octets.every(octet => {
            const num = parseInt(octet, 10);
            return num >= 0 && num <= 255;
        });
        const port = ipv4Match[5];
        const validPort = !port || (parseInt(port, 10) > 0 && parseInt(port, 10) <= 65535);
        return validOctets && validPort;
    }

    // IPv6 with optional port
    const ipv6Match = url.match(/^\[([0-9a-fA-F:]+)\](?::(\d+))?$/);
    if (ipv6Match) {
        const ipv6 = ipv6Match[1];
        const port = ipv6Match[2];
        const validPort = !port || (parseInt(port, 10) > 0 && parseInt(port, 10) <= 65535);
        return isValidIPv6(ipv6) && validPort;
    }

    return false;
}

// ---------------------------------------------------------------------------
//  DNS rewrite payload & apply
// ---------------------------------------------------------------------------

// The DNS payload builder here was dead code (imported but never called) that
// duplicated the authoritative Rust `fold_dns_intent` (config_coordinator.rs) constants —
// a second source of truth that would silently drift. DNS is now assembled server-side; the
// toggle below just triggers a coordinator rebuild via `applyDnsRewrite`.

/**
 * Apply the DNS rewrite payload to the core via API only.
 * Does NOT persist to the original profile file — DNS rewrite is a runtime
 * overlay that must not corrupt subscription-specific DNS configurations.
 *
 * @returns {Promise<boolean>}
 */
export async function applyDnsRewrite() {
    try {
        await submitRuntimeIntent('settings_changed');   // DNS 是可热应用配置
        return true;
    } catch (err) {
        dnsLogger.error('Failed to apply DNS rewrite', err);
        throw err;
    }
}

// ---------------------------------------------------------------------------
//  DNS Rewrite Toggle UI
// ---------------------------------------------------------------------------

/**
 * Initialize the DNS Rewrite toggle, config modal, and save logic.
 */
export async function initDnsRewriteToggle() {
    const toggle = /** @type {HTMLInputElement|null} */ (document.getElementById('dns-rewrite-toggle'));
    const configBtn = document.getElementById('dns-config-btn');

    if (!toggle) return;

    // The user's persisted DNS Rewrite intent. Under TUN it is visually
    // overridden to "on" (see applyTunLock), so we keep the real value here to restore
    // when TUN turns off.
    let desiredChecked = false;
    // ⭐ 读到内核配置之前开关保持禁用(与以前读失败时一致,免得用户拨了又被回填覆盖)。
    //   以前第一次 `getConfig` 一失败(内核还没起好 / 正在重启)就**整场会话**禁用,没有重试;
    //   现在回填是可重复调用的函数,本函数末尾在内核重启 / 配置更新时重试。
    let initFailed = true;
    toggle.disabled = true;
    const hydrateFromCore = async () => {
        try {
            /** @type {{dns?: {enable?: boolean}}} */
            const config = await getConfig();
            const isEnabled = config?.dns?.enable === true;
            const savedEnabled = await isDnsRewriteSavedEnabled();

            desiredChecked = savedEnabled && isEnabled;
            initFailed = false;
            toggle.disabled = false;
            toggle.checked = desiredChecked;
            applyTunLock();
        } catch {
            initFailed = true;
            toggle.checked = false;
            toggle.disabled = true;
        }
    };

    // TUN relies on the core DNS module, so the backend enforces
    // `tun.enable ⇒ dns.enable=true`. Reflect that in the UI by locking the toggle ON
    // (disabled + tooltip) while TUN is on, and restoring the user's real choice when
    // TUN turns off. Reactive — fires whenever tun.js flips isTunEnabled.
    const applyTunLock = () => {
        if (initFailed) return; // config was unavailable; init already disabled the toggle
        const tt = /** @type {Record<string, string>} */ (/** @type {any} */ (translations)[currentLang] || {});
        const lockHost = toggle.closest('label') || toggle.parentElement;
        if (appStore.get('isTunEnabled')) {
            toggle.checked = true;
            toggle.disabled = true;
            toggle.title = tt.dnsRewriteTunLocked || '';
            if (lockHost instanceof HTMLElement) {
                lockHost.title = tt.dnsRewriteTunLocked || '';
                // The .ios-switch has no :disabled CSS, so convey the lock visually
                // here: dim the switch + not-allowed cursor. Inline → no CSS rebuild.
                lockHost.style.opacity = '0.5';
                lockHost.style.cursor = 'not-allowed';
            }
        } else {
            toggle.disabled = false;
            toggle.checked = desiredChecked;
            toggle.removeAttribute('title');
            if (lockHost instanceof HTMLElement) {
                lockHost.removeAttribute('title');
                lockHost.style.opacity = '';
                lockHost.style.cursor = '';
            }
        }
    };
    applyTunLock();
    appStore.subscribe('isTunEnabled', applyTunLock);

    // Open DNS config dialog: 载入当前配置 → 双 textarea 表单 → 保存校验并落盘(dialog.* 统一浮层)。
    // 用 const 箭头(声明在 `if (!toggle) return` 守卫之后)以保留 toggle 的非空收窄。
    const openDnsModal = async () => {
        const [config, psnStatus] = await Promise.all([getDnsConfig(), getDnsPsnStatus()]);
        /** @type {Record<string, string>} */
        const t = /** @type {Record<string, string>} */ (/** @type {any} */ (translations)[currentLang] || {});

        /** @type {HTMLTextAreaElement|null} */ let nameserversInput = null;
        /** @type {HTMLTextAreaElement|null} */ let fallbacksInput = null;
        /** @type {HTMLTextAreaElement|null} */ let proxyServersInput = null;
        /** @type {HTMLElement|null} 校验错误内联行(.dialog-field-error) */ let dnsErrorEl = null;
        const setDnsError = (/** @type {string} */ message) => {
            if (!dnsErrorEl) return;
            dnsErrorEl.textContent = message;
            dnsErrorEl.hidden = !message;
        };

        /** 构造单个 DNS 字段(标签 + textarea + 提示)。 */
        const mkField = (/** @type {string} */ labelText, /** @type {string} */ placeholder, /** @type {string} */ hintText, /** @type {string} */ value) => {
            const wrap = document.createElement('div');
            const label = document.createElement('label');
            label.className = 'block text-2xs text-[var(--text-muted)] mb-2';
            label.textContent = labelText;
            const ta = document.createElement('textarea');
            ta.rows = 3;
            ta.className = 'textarea-common w-full';
            ta.placeholder = placeholder;
            ta.value = value;
            const hint = document.createElement('p');
            hint.className = 'text-2xs text-[var(--text-muted)] mt-1.5 ml-1';
            hint.textContent = hintText;
            wrap.append(label, ta, hint);
            return { wrap, ta };
        };

        dialog.open({
            title: t.dnsConfigTitle || 'DNS Server Configuration',
            description: t.dnsConfigDesc || 'Customize DNS servers for DNS Rewrite feature',
            size: 'md',
            trackChanges: true, // 有「保存」的表单 —— 改了之后点外面 / Esc 不关
            showClose: true,
            body: (bodyEl) => {
                bodyEl.classList.add('space-y-4');
                // 三栏都不预填 —— 产品默认只放在 placeholder 里,留空 = 不表达意图。
                const ns = mkField(
                    t.dnsNameservers || 'Nameservers (DoH)',
                    DEFAULT_DNS_CONFIG.nameserver.join('\n'),
                    t.dnsNameserversHint || "One URL per line. Leave empty to use the subscription's own, or the defaults.",
                    config.nameserver.join('\n'),
                );
                // placeholder 不给示例地址：这一栏的产品默认就是「什么都不填」，示例会把用户
                // 引回 S17 那组境外 DoH（见 DEFAULT_DNS_CONFIG.fallback 处的说明）。
                const fb = mkField(
                    t.dnsFallbacks || 'Fallback Servers (DoH)',
                    t.dnsFallbacksPlaceholder || 'Leave empty — no fallback servers by default',
                    t.dnsFallbacksHint || 'One URL per line. Leave empty for the default: no fallback servers.',
                    config.fallback.join('\n'),
                );
                // 这一项决定「能不能连上节点」，上面两项决定「连上之后怎么解析网站」。
                // 两者可达性要求相反，混在一起就是断流的根因，所以在 UI 上也分开展示。
                const psn = mkField(
                    t.dnsProxyServer || 'Node Server Resolver',
                    DEFAULT_DNS_CONFIG.proxyServer.join('\n'),
                    t.dnsProxyServerHint || 'One per line. Must stay directly reachable. Leave empty for defaults.',
                    config.proxyServer.join('\n'),
                );
                nameserversInput = ns.ta;
                fallbacksInput = fb.ta;
                proxyServersInput = psn.ta;
                bodyEl.append(ns.wrap, fb.wrap, psn.wrap);
                if (psnStatus) bodyEl.appendChild(renderPsnNote(psnStatus, t));
                dnsErrorEl = document.createElement('div');
                dnsErrorEl.className = 'dialog-field-error';
                dnsErrorEl.setAttribute('aria-live', 'polite');
                dnsErrorEl.hidden = true;
                bodyEl.appendChild(dnsErrorEl);
                [nameserversInput, fallbacksInput, proxyServersInput].forEach((el) => el?.addEventListener('input', () => setDnsError('')));
            },
            actions: [
                { label: t.cancel || 'Cancel', variant: 'ghost', value: null },
                {
                    label: t.confirm || 'Confirm',
                    variant: 'primary',
                    closeOnClick: false,
                    onClick: async (ctx, btn) => {
                        const nameservers = (nameserversInput?.value || '').split('\n').map(/** @param {string} s */ s => s.trim()).filter(/** @param {string} s */ s => s);
                        const fallbacks = (fallbacksInput?.value || '').split('\n').map(/** @param {string} s */ s => s.trim()).filter(/** @param {string} s */ s => s);
                        const proxyServers = (proxyServersInput?.value || '').split('\n').map(/** @param {string} s */ s => s.trim()).filter(/** @param {string} s */ s => s);

                        // 校验(内联 .dialog-field-error,聚焦问题字段,保持弹窗打开)。
                        // nameserver 允许留空 = 用订阅自带的,订阅没有再用产品默认。

                        const invalidNameservers = nameservers.filter(/** @param {string} s */ s => !isValidDns(s));
                        const invalidFallbacks = fallbacks.filter(/** @param {string} s */ s => !isValidDns(s));
                        const invalidProxyServers = proxyServers.filter(/** @param {string} s */ s => !isValidDns(s));
                        if (invalidNameservers.length > 0 || invalidFallbacks.length > 0 || invalidProxyServers.length > 0) {
                            setDnsError(t.invalidDnsFormat || 'Invalid DNS server format. Use https://, tls://, or IP address');
                            // 「至少一项零依赖」的判定故意不在前端重写 —— 避免造第二个真相源。
                            // 后端装配期的 fail-closed 校验会回显可读错误（§5.3/§5.4）。
                            let target = fallbacksInput;
                            if (invalidNameservers.length > 0) {
                                target = nameserversInput;
                            } else if (invalidFallbacks.length === 0) {
                                target = proxyServersInput;
                            }
                            target?.focus();
                            return;
                        }
                        setDnsError('');

                        // 当前订阅自带解析节点用的 DNS 时,「对它也用我的」由弹窗里那行说明的
                        // 按钮单独决定(`renderPsnNote`),保存不代为选择。⛔ 不在这里再弹 dialog.confirm ——
                        // dialog 是单实例串行队列,本弹窗没关时再 open 会排在自己后面,永远等不到。

                        ctx.setBusy(true);
                        btn.disabled = true;
                        try {
                            await invoke(COMMANDS.PATCH_SETTINGS, { patch: {
                                dns_nameservers: nameservers.length > 0 ? nameservers : null,
                                // 留空 = `null` = 不表达用户意图 → 后端保留订阅自带的 fallback、
                                // 产品自己不注入。送 `[]` 会变成「用户显式要求清空」，那会连订阅
                                // 自带的值一起抹掉（四档里的第二档），本弹窗不表达该意图。
                                dns_fallbacks: fallbacks.length > 0 ? fallbacks : null,
                                // 留空 = 回产品默认（订阅解析器 + 零依赖兜底组并列），而非“空列表”。
                                dns_proxy_server_nameservers: proxyServers.length > 0 ? proxyServers : null,
                            } });
                            invalidateSettingsCache();

                            showNotification(/** @type {any} */ (translations)[currentLang]?.dnsConfigSaved || 'DNS configuration saved', 'success');
                            ctx.close(true);

                            if (toggle.checked) {
                                // ⭐ 这里原本紧跟一句 `closeAllConnections()`,已删。
                                // 判据(§3.2):既有 TCP/UDP 会话**不会重新查询 DNS** —— 它们的目标
                                // 地址在建连时就解析完了。强行掐断它们不会让新 DNS「更生效」,只是
                                // 制造一次与本次操作无关的断流。新配置自然作用于新连接。
                                //
                                // 冷路径(服务模式,或热应用失败)由重启本身终止连接,记
                                // `restart_implied`;那不是这里少调一次全关能改变的事。
                                await applyDnsRewrite();
                            }
                        } catch (err) {
                            dnsLogger.error('Failed to save DNS config', err);
                            showNotification(withDetail(/** @type {any} */ (translations)[currentLang]?.dnsConfigSaveFailed || 'Failed to save DNS configuration', err), 'error');
                        } finally {
                            ctx.setBusy(false);
                            btn.disabled = false;
                        }
                    },
                },
            ],
        });
    };

    /**
     * 「当前订阅自带解析节点用的 DNS」说明行 + 切换按钮(对这个订阅用我的 / 改回订阅的)。
     * @param {{ profile: string, entries: string[], confirmed: boolean }} status
     * @param {Record<string, string>} t
     */
    const renderPsnNote = (status, t) => {
        const note = document.createElement('div');
        note.className = 'dialog-dns-psn-note';
        const text = document.createElement('p');
        const template = status.confirmed
            ? (t.dnsPsnNoteMine || "The current subscription '{name}' carries its own node-server DNS ({list}); as you confirmed, your setting above is used for it instead.")
            : (t.dnsPsnNoteSubscription || "The current subscription '{name}' carries its own node-server DNS ({list}); it is used as given, and the field above applies only to subscriptions without one.");
        text.textContent = template.replace('{name}', status.profile).replace('{list}', status.entries.join(', '));
        const toggleBtn = document.createElement('button');
        toggleBtn.type = 'button';
        toggleBtn.className = 'btn-ghost text-xs px-2 py-1.5';
        toggleBtn.textContent = status.confirmed
            ? (t.dnsPsnRevert || "Use the subscription's again")
            : (t.dnsPsnUseMineForThis || 'Use my setting for this subscription');
        toggleBtn.addEventListener('click', async () => {
            toggleBtn.disabled = true;
            try {
                await invoke(COMMANDS.SET_DNS_PSN_CONFIRMATION, { profile: status.profile, useMine: !status.confirmed });
                status.confirmed = !status.confirmed;
                note.replaceWith(renderPsnNote(status, t));
                if (toggle.checked) await applyDnsRewrite();
            } catch (err) {
                dnsLogger.error('Failed to change the subscription node-server DNS choice', err);
                showNotification(withDetail(i18nT('dnsPsnChangeFailed'), err), 'error');
                toggleBtn.disabled = false;
            }
        });
        note.append(text, toggleBtn);
        return note;
    };

    if (configBtn) {
        configBtn.addEventListener('click', () => { openDnsModal(); });
    }

    toggle.addEventListener('change', async (e) => {
        const target = /** @type {HTMLInputElement} */ (e.target);
        const enabled = target.checked;
        /** @type {Record<string, string>} */
        const t = /** @type {Record<string, string>} */ (/** @type {any} */ (translations)[currentLang]);

        if (enabled) {
            try {
                const saved = await saveSetting('dns_rewrite_enabled', true);
                if (!saved.ok) throw saved.error || new Error('Failed to save DNS Rewrite setting');
                // 删除热应用成功后的全关,理由同上(既有会话不再查 DNS)。
                await applyDnsRewrite();
                desiredChecked = true;
                showNotification(t.notifDnsEnabled, 'success');
            } catch (_err) {
                await saveSetting('dns_rewrite_enabled', false);
                showNotification(t.dnsEnableFailed || 'Failed to enable DNS Rewrite', 'error');
                toggle.checked = false;
            }
        } else {
            // Turning DNS Rewrite off is only reachable when TUN is off — while
            // TUN is on the toggle is locked on (applyTunLock) because the backend forces
            // `dns.enable=true` under TUN. So no TUN guard/confirm is needed here anymore.
            try {
                const saved = await saveSetting('dns_rewrite_enabled', false);
                if (!saved.ok) throw saved.error || new Error('Failed to save DNS Rewrite setting');
                // 同上。停用 DNS 改写同样不需要掐断既有会话。
                await submitRuntimeIntent('settings_changed');   // 同上
                desiredChecked = false;
                showNotification(t.notifDnsDisabled, 'info');
            } catch (err) {
                await saveSetting('dns_rewrite_enabled', true);
                dnsLogger.error('Failed to disable DNS rewrite', err);
                showNotification(t.dnsDisableFailed || 'Failed to disable DNS Rewrite', 'error');
                toggle.checked = true;
            }
        }
    });

    // 接线在前、回填在后(以前回填 —— 一次最长 10 秒的 `getConfig` —— 挡在齿轮按钮与开关的接线前面)。
    await hydrateFromCore();
    const retryIfUnavailable = () => {
        if (initFailed) void hydrateFromCore();
    };
    Bus.on(Events.CORE_RESTARTED, retryIfUnavailable);
    Bus.on(Events.CONFIG_UPDATED, retryIfUnavailable);
    // 「恢复默认」把 DNS 改写写回了默认值 —— `desiredChecked` 是本函数的闭包状态,以前不跟着变,
    //   下一次关 TUN 时 `applyTunLock` 会把旧值恢复回来。
    Bus.on(Events.SETTINGS_RESTORED, () => { void hydrateFromCore(); });
}
