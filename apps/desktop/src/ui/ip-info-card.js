// @ts-check
/**
 * IP-info card (doc 88) — reusable view layer.
 *
 * Renders the current exit IP's geo info (country/flag, masked IP, ASN, ISP, org,
 * location, timezone, coords) into any container and manages a 300s auto-refresh, mirroring
 * CVR's home IP-info card. Data comes from {@link getIpInfo} (utils/ip-info.js), which
 * routes through the active node's proxy so the card reflects the true exit IP.
 *
 * Deviations from CVR: local vendored SVG flags (offline) instead of emoji; the react-query
 * + hooks refresh is reimplemented in plain JS (module cache + setInterval + viewport /
 * visibility / online gating). `mountIpInfoCard` returns a `destroy()` — callers MUST call it
 * (dialogs via `.finally`) to avoid a leaked interval.
 *
 * @module ui/ip-info-card
 */
import { getIpInfo, getCachedIpInfo, invalidateIpInfoCache } from '../utils/ip-info.js';
import { flagUrl } from '../utils/region.js';
import { copyToClipboard } from '../utils/clipboard.js';
import { COPY_PATHS, COPIED_PATHS } from './icons.js';
import { Bus, Events } from './events.js';
import { t } from '../i18n.js';

const IP_REFRESH_SECONDS = 300;
const TICK_MS = 5_000;

/**
 * Events after which the cached exit IP describes the PREVIOUS egress. The card refetches
 * immediately on any of them so an open card never keeps showing the old node's IP.
 */
const EGRESS_CHANGED_EVENTS = [
    Events.PROXY_SWITCHED,
    Events.MODE_CHANGED,
    Events.CORE_RESTARTED,
    Events.CONFIG_UPDATED,
];

const svg = (/** @type {string} */ paths, /** @type {string} */ cls = 'w-4 h-4') =>
    `<svg class="${cls} shrink-0" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">${paths}</svg>`;
const ICON_REFRESH = '<path d="M3 12a9 9 0 0 1 15-6.7L21 8"/><path d="M21 3v5h-5"/><path d="M21 12a9 9 0 0 1-15 6.7L3 16"/><path d="M3 21v-5h5"/>';
// The clipboard glyph (why not the "duplicate" glyph: see icons.js) — single source.
const ICON_COPY = COPY_PATHS;
const ICON_COPIED = COPIED_PATHS;
/** How long the copy button stays in its "copied" state before reverting. */
const COPIED_FEEDBACK_MS = 1_200;

/** @param {any} s */
function escapeHtml(s) {
    return String(s).replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c] || c));
}

/** @param {number} n */
function coord(n) {
    return Number.isFinite(n) ? n.toFixed(2) : 'N/A';
}

/**
 * Mount a reusable IP-info card into `container`.
 * @param {HTMLElement} container
 * @returns {{ destroy: () => void }}
 */
export function mountIpInfoCard(container) {
    /** @type {(import('../utils/ip-info.js').IpInfo & { lastFetchTs: number }) | null} */
    let info = getCachedIpInfo();
    /** @type {'loading'|'error'|'ready'} */
    let state = info ? 'ready' : 'loading';
    let errMsg = '';
    let revalidating = false;
    let destroyed = false;
    // Bumped on every egress change. A fetch that was already in flight when the egress changed
    // resolves with the OLD exit's address, so its result must be discarded rather than painted.
    let epoch = 0;
    /** @type {number|null} */
    let timer = null;
    /** @type {IntersectionObserver|null} */
    let io = null;
    let inView = true; // modal cards are visible on open; the observer only refines this

    /** @type {number|null} */
    let copiedTimer = null;

    // ── rendering ────────────────────────────────────────────────────────────
    // Table row: fixed-width label column + value column, a divider under each (last row
    // borderless). Text is ≥ 12px (text-xs) per the "standalone dialog can be bigger" ask.
    //
    // `valueCls` exists for the IP row: its value column holds text PLUS a copy button, and the
    // default `truncate` (overflow:hidden) would clip the button off the right edge for a long
    // address. That row passes a flex container instead and truncates the text span inside it.
    const row = (/** @type {string} */ label, /** @type {string} */ valueHtml, /** @type {string} */ valueCls = 'truncate') =>
        `<div class="grid grid-cols-[4.5rem_1fr] items-center gap-2 px-3 py-1.5 border-b border-[var(--jiojiopaw-border-subtle)] last:border-b-0">
            <span class="text-xs text-[var(--text-muted)]">${escapeHtml(label)}</span>
            <span class="text-xs text-[var(--text-primary)] min-w-0 ${valueCls}">${valueHtml}</span>
        </div>`;

    const readyHtml = () => {
        const d = /** @type {NonNullable<typeof info>} */ (info);
        const code = (d.country_code || '').toLowerCase();
        const flag = code
            ? `<img class="ipc-flag w-6 h-4 rounded-[1px] object-cover shrink-0 ring-1 ring-black/5" src="${escapeHtml(flagUrl(code))}" alt="" data-on-error-hide>`
            : '';
        const asn = d.asn ? `AS${d.asn}` : 'N/A';
        const location = [d.city, d.region].filter(Boolean).join(', ');
        // `ml-auto` parks the button on the right edge of the value column, in line with the
        // other rows' right-hand content, instead of trailing the address at whatever width it
        // happens to be. The text span still truncates, so a long IPv6 stops short of the button.
        const ipCell = `<span class="font-mono truncate">${escapeHtml(d.ip)}</span>
                <button type="button" class="ipc-copy ml-auto shrink-0 text-[var(--text-muted)] hover:text-[var(--text-primary)] transition" aria-label="${escapeHtml(t('ipInfoCopy'))}" title="${escapeHtml(t('ipInfoCopy'))}">${svg(ICON_COPY, 'w-3.5 h-3.5')}</button>`;
        return `
        <div class="flex flex-col gap-2 min-h-[232px]">
            <div class="flex items-center gap-2 shrink-0 min-w-0">
                ${flag}
                <span class="text-sm text-[var(--text-primary)] truncate">${escapeHtml(d.country || t('ipInfoUnknown'))}</span>
            </div>
            <div class="rounded-lg border border-[var(--jiojiopaw-border-subtle)] overflow-hidden shrink-0">
                ${row(t('ipInfoLabelIp'), ipCell, 'flex items-center gap-1.5')}
                ${row(t('ipInfoLabelAsn'), escapeHtml(asn))}
                ${row(t('ipInfoLabelIsp'), escapeHtml(d.organization || t('ipInfoUnknown')))}
                ${row(t('ipInfoLabelOrg'), escapeHtml(d.asn_organization || t('ipInfoUnknown')))}
                ${row(t('ipInfoLabelLocation'), escapeHtml(location || t('ipInfoUnknown')))}
                ${row(t('ipInfoLabelTimezone'), escapeHtml(d.timezone || t('ipInfoUnknown')))}
            </div>
            <div class="flex items-center justify-between gap-2 pt-2 border-t border-[var(--jiojiopaw-border-subtle)] text-xs text-[var(--text-muted)]">
                <span class="flex items-center gap-1.5 shrink-0">
                    <span>${escapeHtml(t('ipInfoAutoRefresh'))}: <span class="ipc-countdown">${revalidating ? '…' : `${IP_REFRESH_SECONDS}s`}</span></span>
                    <button type="button" class="ipc-refresh hover:text-[var(--text-primary)] transition" aria-label="${escapeHtml(t('ipInfoRefresh'))}">${svg(ICON_REFRESH, 'w-3.5 h-3.5')}</button>
                </span>
                <span class="truncate">${escapeHtml(`${d.country_code || 'N/A'}, ${coord(d.longitude)}, ${coord(d.latitude)}`)}</span>
            </div>
        </div>`;
    };

    const loadingHtml = () => `
        <div class="flex flex-col gap-2.5 min-h-[232px]">
            <div class="h-5 w-2/5 rounded bg-[var(--jiojiopaw-bg-muted)] animate-pulse shrink-0"></div>
            <div class="flex-1 rounded-lg bg-[var(--jiojiopaw-bg-muted)] animate-pulse"></div>
        </div>`;

    const errorHtml = () => `
        <div class="flex flex-col items-center justify-center gap-3 min-h-[232px] text-center">
            <span class="text-sm text-rose-400">${escapeHtml(errMsg || t('ipInfoLoadError'))}</span>
            <button type="button" class="ipc-retry px-3 py-1.5 rounded-md text-sm bg-[var(--jiojiopaw-bg-muted)] text-[var(--text-primary)] hover:ring-1 hover:ring-[var(--jiojiopaw-border-strong)] transition">${escapeHtml(t('ipInfoRetry'))}</button>
        </div>`;

    // Copy the exit IP, then swap the icon to a check for a beat. The value comes from `info`,
    // not from the DOM: re-reading the rendered text would copy whatever a concurrent repaint
    // happens to have put there. `copyToClipboard` falls back to execCommand in non-secure
    // contexts, so no "clipboard unavailable" branch is needed here.
    const copyIp = async () => {
        const ip = info?.ip;
        if (!ip) return;
        try {
            await copyToClipboard(ip);
        } catch {
            return; // a failed write must not show the ✓
        }
        const btn = container.querySelector('.ipc-copy');
        if (!(btn instanceof HTMLElement)) return;
        // eslint-disable-next-line no-unsanitized/property -- static SVG constant
        btn.innerHTML = svg(ICON_COPIED, 'w-3.5 h-3.5');
        btn.classList.add('text-emerald-400');
        btn.setAttribute('aria-label', t('ipInfoCopied'));
        btn.setAttribute('title', t('ipInfoCopied'));
        if (copiedTimer != null) clearTimeout(copiedTimer);
        copiedTimer = window.setTimeout(() => {
            copiedTimer = null;
            // A repaint may have replaced the button; re-query rather than closing over it.
            const live = container.querySelector('.ipc-copy');
            if (!(live instanceof HTMLElement) || destroyed) return;
            // eslint-disable-next-line no-unsanitized/property -- static SVG constant
            live.innerHTML = svg(ICON_COPY, 'w-3.5 h-3.5');
            live.classList.remove('text-emerald-400');
            live.setAttribute('aria-label', t('ipInfoCopy'));
            live.setAttribute('title', t('ipInfoCopy'));
        }, COPIED_FEEDBACK_MS);
    };

    const paint = () => {
        if (destroyed) return;
        const html = state === 'loading' ? loadingHtml() : state === 'error' ? errorHtml() : readyHtml();
        // eslint-disable-next-line no-unsanitized/property -- all interpolations escaped via escapeHtml
        container.innerHTML = html;
        container.querySelector('.ipc-refresh')?.addEventListener('click', () => void refresh());
        container.querySelector('.ipc-retry')?.addEventListener('click', () => void refresh());
        container.querySelector('.ipc-copy')?.addEventListener('click', () => void copyIp());
    };

    const setCountdownText = (/** @type {string} */ text) => {
        const el = container.querySelector('.ipc-countdown');
        if (el) el.textContent = text;
    };

    // ── data + refresh scheduling ────────────────────────────────────────────
    const refresh = async () => {
        if (destroyed || revalidating) return;
        revalidating = true;
        const startedAt = epoch;
        if (state !== 'ready') { state = 'loading'; paint(); }
        else setCountdownText('…');
        try {
            const next = await getIpInfo();
            if (startedAt === epoch) {
                info = next; state = 'ready'; errMsg = '';
                // ⭐ This reading went through the proxy, so it IS the active node's real
                // landing country — the most authoritative geo answer in the app. It used to be
                // painted here and then thrown away, while the dashboard flag kept showing a guess
                // derived from the node's DIAL address. Broadcast it; proxies.js owns "which node
                // is active" and persists + repaints (never re-derive that here — a second derivation was a bug once).
                Bus.emit(Events.EXIT_GEO_MEASURED, { code: next.country_code, ip: next.ip });
            }
        } catch (e) {
            if (startedAt === epoch && !info) { state = 'error'; errMsg = e instanceof Error ? e.message : String(e); }
        } finally {
            revalidating = false;
            if (destroyed) { /* nothing to do */ }
            else if (startedAt !== epoch) { void refresh(); } // answer was for the previous exit
            else paint();
        }
    };

    const tick = () => {
        if (destroyed || revalidating || state !== 'ready' || !info?.lastFetchTs) return;
        const remaining = IP_REFRESH_SECONDS - Math.floor((Date.now() - info.lastFetchTs) / 1000);
        if (remaining <= 0) {
            if (inView && navigator.onLine && document.visibilityState === 'visible') void refresh();
        } else {
            setCountdownText(`${remaining}s`);
        }
    };

    const onVisibility = () => {
        if (document.visibilityState === 'visible') tick();
    };

    // The egress just changed, so whatever is on screen (and in the cache) describes the old
    // one. Drop it and refetch rather than waiting out the countdown. Painting `loading` here
    // matters: keeping the previous reading visible would assert it is the current exit.
    const onEgressChanged = () => {
        if (destroyed) return;
        invalidateIpInfoCache();
        epoch += 1;
        info = null;
        state = 'loading';
        errMsg = '';
        paint();
        void refresh();
    };

    // ── lifecycle ────────────────────────────────────────────────────────────
    paint();
    // Fetch on mount when we have nothing or the cached value is already past its refresh window.
    if (!info || (Date.now() - info.lastFetchTs) / 1000 >= IP_REFRESH_SECONDS) {
        void refresh();
    }
    timer = window.setInterval(tick, TICK_MS);
    document.addEventListener('visibilitychange', onVisibility);
    const unsubscribeEgress = EGRESS_CHANGED_EVENTS.map((event) => Bus.on(event, onEgressChanged));
    if (typeof IntersectionObserver === 'function') {
        io = new IntersectionObserver((entries) => {
            inView = entries.some((en) => en.isIntersecting);
        });
        io.observe(container);
    }

    return {
        destroy() {
            destroyed = true;
            if (timer != null) { clearInterval(timer); timer = null; }
            if (copiedTimer != null) { clearTimeout(copiedTimer); copiedTimer = null; }
            document.removeEventListener('visibilitychange', onVisibility);
            for (const off of unsubscribeEgress) off();
            io?.disconnect();
            io = null;
        },
    };
}
