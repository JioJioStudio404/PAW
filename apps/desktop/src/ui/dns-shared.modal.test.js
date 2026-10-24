/**
 * 回归护栏 —— DNS 配置弹窗写回 `settings.json` 的行为。
 *
 * 背景：「产品默认注入境外 DoH `fallback`」曾被判为发布阻断项，后端的
 * `DEFAULT_FALLBACKS` 已删除（`fold_dns_intent` 现在产品永不注入 fallback）。但前端
 * 曾用同一组 cloudflare/google DoH 预填弹窗的 textarea，用户只要点一次「确定」，
 * 它就以**显式用户意图**（`dns_fallbacks`）写回后端 —— 后端的四档优先级按设计不能
 * 覆盖显式意图，于是 `fallback` 非空 ⇒ `fallback-filter{geoip: true, geoip-code: CN}`
 * 被注入，mihomo 的污染判定重新打开，非 CN 解析结果一律丢弃、改等直连不可达的
 * cloudflare/google（§5.1b 的第二条独立断流成因）。
 *
 * 所以这里测的不是「常量等于什么」，而是**整条写回路径**：从未设置过 fallback 的用户
 * 打开弹窗、直接点确定，不得产生非空的 `dns_fallbacks`。
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('../api.js', () => ({
    invoke: vi.fn(),
    getConfig: vi.fn(),
    closeAllConnections: vi.fn(async () => {}),
}));
vi.mock('./notifications.js', () => ({ showNotification: vi.fn() }));
vi.mock('./cache.js', () => ({ invalidateSettingsCache: vi.fn() }));

import { COMMANDS } from '@jiojiopaw/shared';
import { getConfig, invoke } from '../api.js';
import { initDnsRewriteToggle } from './dns-shared.js';

/** 后端 settings.json 的当前内容（每个用例自行覆写）。 */
let settings;
/** 本次用例里所有 PATCH_SETTINGS 的 patch。 @type {Record<string, any>[]} */
let patches;

/** 挂上弹窗依赖的两个 DOM 锚点并初始化 DNS 覆写开关。 */
async function mountToggle() {
    document.body.innerHTML = `
        <input id="dns-rewrite-toggle" type="checkbox">
        <button id="dns-config-btn" type="button"></button>
    `;
    await initDnsRewriteToggle();
}

/** 打开 DNS 配置弹窗并等 3 个 textarea 渲染完成，返回它们。 */
async function openDnsModal() {
    document.getElementById('dns-config-btn')?.dispatchEvent(new MouseEvent('click'));
    await vi.waitFor(() => {
        expect(document.querySelectorAll('.dialog-surface textarea')).toHaveLength(3);
    });
    const [nameserver, fallback, proxyServer] =
        /** @type {HTMLTextAreaElement[]} */ ([...document.querySelectorAll('.dialog-surface textarea')]);
    return { nameserver, fallback, proxyServer };
}

/** 点弹窗的「确定」。按钮的 onclick 是 async 属性处理器，直接 await 它以拿到落盘结果。 */
async function clickConfirm() {
    const confirmBtn = /** @type {HTMLButtonElement|undefined} */ (
        [...document.querySelectorAll('.dialog-footer button')]
            .find((b) => /** @type {HTMLElement} */ (b).dataset.dialogAction === 'primary')
    );
    expect(confirmBtn).toBeDefined();
    await confirmBtn?.onclick?.(new MouseEvent('click'));
}

/**
 * 关掉当前弹窗并等它真的从 DOM 摘除。
 *
 * `dialog.open` 是**单实例串行队列**：上一个 open 的 promise 不 resolve，下一个 open 就
 * 永远排队。所以用例结束时不能只清 `document.body`，必须走一次真正的关闭通道。
 */
async function closeDialog() {
    const cancelBtn = /** @type {HTMLButtonElement|null} */ (
        document.querySelector('.dialog-footer button[data-dialog-action="cancel"]')
    );
    // 已经点过「确定」的用例里 close() 早已调用过，这里的第二次调用会被 dialog 自己忽略。
    await cancelBtn?.onclick?.(new MouseEvent('click'));
    await vi.waitFor(() => {
        expect(document.querySelector('.dialog-backdrop')).toBeNull();
    });
}

/** 最后一次 PATCH_SETTINGS 的 patch。 */
function lastPatch() {
    expect(patches.length).toBeGreaterThan(0);
    return patches[patches.length - 1];
}

describe('DNS 配置弹窗 → settings.json 写回', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        patches = [];
        // 全新用户：三个 DNS 字段都没设过，DNS 覆写也没设过。
        settings = {
            dns_rewrite_enabled: null,
            dns_nameservers: null,
            dns_fallbacks: null,
            dns_proxy_server_nameservers: null,
            dns_enhanced_mode: null,
        };
        localStorage.clear();
        // TUN 关 + dns.enable 关 → 开关停在「关」，确定后不会去跑 rebuild/closeAllConnections。
        getConfig.mockImplementation(async () => ({ dns: { enable: false } }));
        invoke.mockImplementation(async (command, payload) => {
            if (command === COMMANDS.GET_SETTINGS) return settings;
            if (command === COMMANDS.PATCH_SETTINGS) {
                patches.push(payload.patch);
                return null;
            }
            return null;
        });
    });

    afterEach(async () => {
        await closeDialog();
        document.body.innerHTML = '';
    });

    it('从未设置过 fallback 的用户直接点确定，不得写回非空 dns_fallbacks', async () => {
        await mountToggle();
        await openDnsModal();
        await clickConfirm();

        // `null` = 不表达用户意图 → 后端保留订阅自带的值 / 产品不注入（四档）。
        expect(lastPatch().dns_fallbacks).toBeNull();
    });

    it('确定按钮不得把任何境外 DoH 带进 settings.json（S17 不可复活）', async () => {
        await mountToggle();
        await openDnsModal();
        await clickConfirm();

        const serialized = JSON.stringify(lastPatch());
        expect(serialized).not.toContain('dns.cloudflare.com');
        expect(serialized).not.toContain('dns.google');
    });

    it('弹窗打开时三栏对新用户都是空的（没有可供误点确定的预填值）', async () => {
        await mountToggle();
        const { fallback, nameserver, proxyServer } = await openDnsModal();

        expect(fallback.value).toBe('');
        // nameserver / 节点服务器解析同样不再预填 —— 预填值点一次确定就成了「显式设置」,
        // 从此把订阅自带的解析器顶掉。产品默认只放在 placeholder 里(也证明弹窗确实渲染了)。
        expect(nameserver.value).toBe('');
        expect(proxyServer.value).toBe('');
        expect(nameserver.placeholder).toContain('doh.pub');
        expect(proxyServer.placeholder).toContain('223.5.5.5');
    });

    it('新用户直接点确定，nameserver 与节点服务器解析都写回 null（不表达意图）', async () => {
        await mountToggle();
        await openDnsModal();
        await clickConfirm();

        expect(lastPatch().dns_nameservers).toBeNull();
        expect(lastPatch().dns_proxy_server_nameservers).toBeNull();
    });

    it('以前被预填存进去的产品默认值，打开时按「没设置」显示为空', async () => {
        settings.dns_nameservers = ['https://doh.pub/dns-query', 'https://dns.alidns.com/dns-query'];
        settings.dns_proxy_server_nameservers = ['tls://223.5.5.5:853', 'tls://1.12.12.12:853', '223.5.5.5', '119.29.29.29'];
        await mountToggle();
        const { nameserver, proxyServer } = await openDnsModal();

        expect(nameserver.value).toBe('');
        expect(proxyServer.value).toBe('');
    });

    it('fallback 的 placeholder 不得再把境外 DoH 当示例推给用户', async () => {
        await mountToggle();
        const { fallback } = await openDnsModal();

        // 值空了但 placeholder 仍写着 cloudflare/google，等于换个地方继续引导用户手填回去。
        expect(fallback.placeholder).not.toContain('dns.cloudflare.com');
        expect(fallback.placeholder).not.toContain('dns.google');
        // 而且得真的告诉用户「留空」是一个正当的选择，而不是一个空白输入框。
        expect(fallback.placeholder.length).toBeGreaterThan(0);
    });

    it('用户显式填写的 fallback 仍按原样写回（后端四档的第一档不被本修复剥夺）', async () => {
        settings.dns_fallbacks = ['tls://9.9.9.9:853'];
        await mountToggle();
        const { fallback } = await openDnsModal();
        expect(fallback.value).toBe('tls://9.9.9.9:853');

        fallback.value = 'tls://9.9.9.9:853\n1.0.0.1';
        await clickConfirm();

        expect(lastPatch().dns_fallbacks).toEqual(['tls://9.9.9.9:853', '1.0.0.1']);
    });

    it('当前订阅自带解析节点用的 DNS 时，弹窗里说明它会被原样使用，并能对这个订阅改用我的', async () => {
        settings.dns_proxy_server_nameservers = ['tls://1.12.12.12:853'];
        /** @type {Record<string, any>[]} */
        const confirmations = [];
        const base = invoke.getMockImplementation();
        invoke.mockImplementation(async (command, payload) => {
            if (command === COMMANDS.DNS_PSN_STATUS) {
                return { profile: 'sierra.yaml', entries: ['https://query.example.org/dns-query'], confirmed: false };
            }
            if (command === COMMANDS.SET_DNS_PSN_CONFIRMATION) {
                confirmations.push(payload);
                return null;
            }
            return base?.(command, payload);
        });
        await mountToggle();
        await openDnsModal();

        const note = /** @type {HTMLElement} */ (document.querySelector('.dialog-dns-psn-note'));
        expect(note).not.toBeNull();
        expect(note.textContent).toContain('sierra.yaml');
        expect(note.textContent).toContain('https://query.example.org/dns-query');

        note.querySelector('button')?.dispatchEvent(new MouseEvent('click'));
        await vi.waitFor(() => expect(confirmations).toEqual([{ profile: 'sierra.yaml', useMine: true }]));
        // 说明行换成「已按你的确认」那一版,按钮变成撤销
        await vi.waitFor(() => {
            const again = /** @type {HTMLElement} */ (document.querySelector('.dialog-dns-psn-note'));
            again.querySelector('button')?.dispatchEvent(new MouseEvent('click'));
            expect(confirmations.at(-1)).toEqual({ profile: 'sierra.yaml', useMine: false });
        });
    });

    it('当前订阅没带这一项时，弹窗里没有这行说明', async () => {
        await mountToggle();
        await openDnsModal();
        expect(document.querySelector('.dialog-dns-psn-note')).toBeNull();
    });

    it('已设过 fallback 的用户清空输入框 → 回产品默认（null），而不是空列表', async () => {
        settings.dns_fallbacks = ['https://dns.quad9.net/dns-query'];
        await mountToggle();
        const { fallback } = await openDnsModal();

        fallback.value = '   \n  ';
        await clickConfirm();

        expect(lastPatch().dns_fallbacks).toBeNull();
    });
});
