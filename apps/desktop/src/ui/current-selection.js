// @ts-check
/**
 * Dashboard "current selection" read-only widget (控制台 · 首行中列).
 *
 * Owns exactly ONE line of that card: 订阅 (the active profile's display name), as a
 * label-less value. The other two lines — 控制组 (`#current-node-group`) and 节点
 * (`#current-node-name`) — are maintained by proxies.js (syncCoreConfig /
 * updateCapsuleDisplay); we deliberately do NOT touch them here.
 *
 * Pure read: group = active config display_name. No backend changes, no core restart —
 * it just mirrors existing state.
 */
import { Bus, Events } from './events.js';
import { getConfigsCached } from './cache.js';
import { invoke } from '../api.js';
import { COMMANDS } from '@jiojiopaw/shared';
import { translations, t } from '../i18n.js';
import { appStore } from './state.js';
import { profileDisplayLabel } from './profile-label.js';
import { setScrollText } from './scroll-text.js';

/** @param {any} n */
const norm = (n) =>
    typeof n === 'string' ? n.toLowerCase().replace(/\.(ya?ml)$/i, '') : '';

async function refreshCurrentSelection() {
    const groupEl = document.getElementById('dash-sel-group');
    if (!groupEl) return;
    try {
        // last_config MUST be read fresh: the 2s settings cache can serve a stale
        // profile right after a switch (invalidation race), leaving the card on the
        // old group/type until the cache expires. The configs LIST is switch-invariant
        // → cached is fine. (See Docs/客户端/28 · sync fix.)
        const [settings, configs] = await Promise.all([
            invoke(COMMANDS.GET_SETTINGS),
            getConfigsCached(),
        ]);
        const active = norm((settings && settings.last_config) || 'config.yaml');
        const list = Array.isArray(configs) ? configs : [];
        const cfg =
            list.find((/** @type {any} */ c) => norm(c.name) === active) || null;

        const t = /** @type {any} */ (translations)[appStore.get('currentLang')] || {};
        // the TYPE line is gone. 订阅链接/文件/节点订阅 is what the user chose when they
        // added the profile — they remember it, and it cost a whole row on a card whose real
        // job is「哪个组现在指向哪个节点」. `kindOf` and the label map went with it.
        // Group: shared label (strips .yaml, maps the default bucket → 未分组).
        // Long names get the same hover-scroll marquee as the node line; the marquee reads
        // the node_scroll setting itself at hover time, so nothing is passed here.
        if (groupEl instanceof HTMLElement) {
            // 不同种类同名时带类型后缀(与订阅管理卡片同一个函数、同一份列表)
            const label = profileDisplayLabel(cfg, t, list);
            setScrollText(groupEl, label);
        }
    } catch {
        /* best-effort read-only display — leave last shown values */
    }
}

/**
 * Wire the dashboard IP-info icon (next to the node line) → open the reusable IP-info
 * card (doc 88) in a fixed-size dialog. Both the card view and the dialog are lazy-loaded
 * so nothing IP-related runs until the user opens it. `card.destroy()` on close stops the
 * card's refresh interval (dialog.open resolves when the dialog closes).
 */
function bindIpInfoButton() {
    const btn = document.getElementById('dash-ip-info-btn');
    if (!btn || btn.dataset.bound) return;
    btn.dataset.bound = '1';
    btn.addEventListener('click', async () => {
        try {
            const [{ mountIpInfoCard }, dialog] = await Promise.all([
                import('./ip-info-card.js'),
                import('./overlay/dialog.js'),
            ]);
            // Holder (not a bare `let`) so TS keeps the type across the body closure.
            /** @type {{ card: { destroy: () => void } | null }} */
            const holder = { card: null };
            await dialog.open({
                title: t('ipInfoTitle'),
                size: 'md',
                showClose: true,
                body: (/** @type {HTMLElement} */ el) => {
                    holder.card = mountIpInfoCard(el);
                },
            });
            holder.card?.destroy();
        } catch {
            /* best-effort: card/dialog import or open failed → no-op */
        }
    });
}

export function initCurrentSelection() {
    refreshCurrentSelection();
    bindIpInfoButton();
    // Active profile changed (switch / update) or core reloaded → re-read type + group.
    Bus.on(Events.CONFIG_UPDATED, refreshCurrentSelection);
    Bus.on(Events.CORE_RESTARTED, refreshCurrentSelection);
    Bus.on(Events.CONFIG_SYNCED, refreshCurrentSelection);
    // Language switched → re-localize the type label.
    Bus.on(Events.LANGUAGE_CHANGED, refreshCurrentSelection);
}
