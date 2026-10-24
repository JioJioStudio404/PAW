// @ts-check
/**
 * RuntimeReadModel consumer.
 *
 * Reflects the coordinator's EFFECTIVE value on control-panel toggles and flags drift
 * (overridden by Extended Config / pending apply / failed) on managed controls. Invoked
 * reactively on every `runtime-read-model-updated` event (via main.js) and after local
 * refreshes (loadSettingsFromCore). No-op when the read model is unavailable, so it never
 * regresses first paint.
 *
 * Display policy: the control panel shows the EFFECTIVE value; system-settings
 * controls keep the user's DESIRED value and only surface a drift marker.
 */
import { appStore } from './state.js';
import { translations } from '../i18n.js';

/** Control-panel toggles → reflect EFFECTIVE value + drift outline. */
const PANEL_TOGGLES = [
    { id: 'setting-unified-delay', path: 'unified-delay' },
    { id: 'setting-ipv6', path: 'ipv6' },
    { id: 'setting-allow-lan', path: 'allow-lan' },
];

/** System-settings controls → keep DESIRED display, only flag drift.
 *
 * ⭐ `utls-fp-wrap` 已移出。uTLS 指纹不再落在任何顶层键上
 * (上游 v1.19.27 删了 `global-client-fingerprint`),改为逐 proxy 注入 ——
 * 继续拿顶层路径去比,只会**恒报漂移**。per-proxy 的加法没有"单值漂移"这个概念。 */
const SETTINGS_CONTROLS = [
    { id: 'core-log-level-wrap', path: 'log-level' },
    { id: 'find-process-mode-wrap', path: 'find-process-mode' },
];

/** Amber ring = "attention: runtime value diverges from your intent". */
const DRIFT_OUTLINE = '2px solid #f59e0b';

function driftText() {
    const table = /** @type {any} */ (translations)[appStore.get('currentLang')] || {};
    return table.settingDriftOverridden || 'Overridden by Extended Config or pending apply';
}

/**
 * Toggle a visible drift outline + tooltip on a host element (no DOM insertion, so it is
 * robust to markup changes and layout-neutral).
 * @param {HTMLElement|null} host
 * @param {boolean} drifted
 * @param {string} text
 */
function markDrift(host, drifted, text) {
    if (!host) return;
    if (drifted) {
        host.style.outline = DRIFT_OUTLINE;
        host.style.outlineOffset = '2px';
        host.title = text;
    } else {
        host.style.outline = '';
        host.style.outlineOffset = '';
        host.removeAttribute('title');
    }
}

/**
 * Overlay effective value + drift markers on managed controls from the RuntimeReadModel.
 * @param {any} [readModel] Optional read model; falls back to the appStore snapshot.
 */
export function applyRuntimeDrift(readModel) {
    const model = readModel || appStore.get('runtimeReadModel');
    const fields = model && model.fields;
    if (!fields) return;
    const text = driftText();

    for (const { id, path } of PANEL_TOGGLES) {
        const el = /** @type {HTMLInputElement|null} */ (document.getElementById(id));
        if (!el) continue;
        const field = fields[path];
        // Control panel reflects the real applied value.
        if (field && field.effective != null) el.checked = !!field.effective;
        markDrift(
            /** @type {HTMLElement|null} */ (el.closest('label')),
            !!(field && field.status === 'drifted'),
            text,
        );
    }

    for (const { id, path } of SETTINGS_CONTROLS) {
        const wrap = /** @type {HTMLElement|null} */ (document.getElementById(id));
        if (!wrap) continue;
        const field = fields[path];
        markDrift(wrap, !!(field && field.status === 'drifted'), text);
    }
}
