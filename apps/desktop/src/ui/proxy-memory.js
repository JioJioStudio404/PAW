// @ts-check
/**
 * Proxy memory v3 — persist and restore node selections **per policy group**
 * (§6.4/§6.5).
 *
 * v2 stored one `{group, node}` per profile. That shape is what forced the UI to answer
 * "which group is *the* group" on every restore, and answering it wrong wrote a leaf
 * node into the subscription's fallback group, permanently severing its
 * `MATCH → Final → Proxies` delegation. v3 stores every group's own selection, so no
 * group has to speak for the profile.
 *
 * @module ui/proxy-memory
 */

import { invoke } from '../api.js';
import { COMMANDS } from '@jiojiopaw/shared';
import { fetchProxyGroups, isWritableGroupType } from './proxy-groups.js';
import { isRecoverableSource } from './proxy-coordinator.js';
import { invalidateSettingsCache } from './cache.js';
import { proxyMemoryLogger } from '../utils/logger.js';

/** Maximum retries for waiting mihomo to be ready. */
const MAX_READY_RETRIES = 50;
/** Delay between retries in ms. */
const READY_RETRY_DELAY = 100;

/**
 * Restore an ordinary selection through Rust's chain-aware CONFIG_TXN_LOCK boundary.
 * @param {string} profile @param {string} group @param {string} node
 */
async function applyRememberedSelection(profile, group, node) {
    // The command now reports WHY nothing happened (`chain_owned` /
    // `not_applicable`); only an actual verified write counts as a restore.
    const outcome = String(await invoke(
        COMMANDS.PROXY_CHAIN.APPLY_PROXY_SELECTION_IF_UNOWNED,
        {
            profile,
            targetGroup: group,
            nodeName: node,
            expectedMode: null,
        },
    ));
    return outcome === 'applied';
}

/**
 * Persist the profile's **active control group**.
 *
 * This is the group every generic control — wheel, smart-select, failover,
 * mode-inherit — and the dashboard read-out operate on. It is written **only** by an
 * explicit user act: the dashboard group selector, or "set as control group" on a
 * proxy-page group header.
 *
 * ⚠ Clicking a node card must NOT call this. The proxy page shows Netflix, AI,
 * Telegram… side by side; configuring one of them is not a statement about where the
 * wheel should point. An earlier draft of the fix wired it that way and would have
 * traded one silent group switch for another.
 *
 * The backing settings field is still named `primary_group_preference` — kept to avoid
 * a rename migration on top of a schema bump; the logical name everywhere else is
 * `activeControlGroup`.
 *
 * ⛔ Returns a boolean and the caller MUST branch on it. The first cut swallowed the
 * persistence error here and the caller announced success unconditionally — the exact
 * false-success shape a whole round was spent eliminating, re-introduced two files away
 * from the `applied_not_persisted` state that exists to prevent it.
 *
 * @param {string} profileName
 * @param {string} groupName
 * @returns {Promise<boolean>} whether the preference reached disk
 */
export async function saveActiveControlGroup(profileName, groupName) {
    try {
        await invoke(COMMANDS.UPDATE_PRIMARY_GROUP_PREFERENCE, {
            profileName,
            groupName,
        });
        invalidateSettingsCache();
        return true;
    } catch (e) {
        proxyMemoryLogger.warn('Failed to save active control group:', e);
        return false;
    }
}

/**
 * Read the profile's active control group, or null when never chosen.
 * @param {string} profileName
 * @returns {Promise<string|null>}
 */
export async function getActiveControlGroup(profileName) {
    try {
        const settings = await invoke(COMMANDS.GET_SETTINGS);
        return settings.primary_group_preference?.[profileName] || null;
    } catch {
        return null;
    }
}

/**
 * Read the per-group selections recorded for a profile (schema v3).
 * @param {string} profileName
 * @returns {Promise<Record<string, {node: string, source: string}>>}
 */
export async function getGroupSelections(profileName) {
    try {
        const settings = await invoke(COMMANDS.GET_SETTINGS);
        return settings.proxy_group_selections?.[profileName] || {};
    } catch {
        return {};
    }
}

/**
 * Drop recorded selections for groups that no longer exist (group level).
 *
 * Profile delete/rename is cascaded in Rust; this covers the other orphan source — a
 * subscription update that removes or renames a policy group inside a profile that stays.
 *
 * @param {string} profileName
 * @param {string[]} liveGroups - authoritative group names from a fresh `/proxies`
 */
export async function pruneGroupSelections(profileName, liveGroups) {
    // An empty list means "could not read", never "no groups exist" — pruning on it
    // would wipe every record on a transient core hiccup. Rust re-checks this too.
    if (!Array.isArray(liveGroups) || liveGroups.length === 0) return;
    try {
        await invoke(COMMANDS.PRUNE_PROXY_GROUP_SELECTIONS, {
            profileName,
            liveGroups,
        });
        invalidateSettingsCache();
    } catch (e) {
        proxyMemoryLogger.warn('Failed to prune group selections:', e);
    }
}

/**
 * Wait for mihomo to be ready by polling proxy groups.
 * Considers the API ready if proxy groups are returned (even with empty proxy list,
 * e.g., in DIRECT mode where no proxy candidates exist).
 * @returns {Promise<boolean>} Whether mihomo is ready
 */
export async function waitForMihomoReady() {
    for (let i = 0; i < MAX_READY_RETRIES; i++) {
        try {
            const result = await fetchProxyGroups();
            // API is ready if we get a valid response — regardless of whether
            // writable groups exist (some profiles only have non-writable groups).
            // The key signal is that /proxies responded successfully.
            if (result) {
                return true;
            }
        } catch {
            // Ignore errors, keep retrying
        }
        await new Promise((r) => setTimeout(r, READY_RETRY_DELAY));
    }
    return false;
}

/**
 * Forget every recorded per-group selection for a profile (disk half).
 * @param {string} profileName
 * @returns {Promise<boolean>} whether the clear reached disk
 */
export async function clearGroupSelections(profileName) {
    try {
        await invoke(COMMANDS.CLEAR_PROXY_GROUP_SELECTIONS, { profileName });
        invalidateSettingsCache();
        return true;
    } catch (e) {
        proxyMemoryLogger.warn('Failed to clear group selections:', e);
        return false;
    }
}

/**
 * Decide whether one recorded selection may be replayed.
 *
 * Every condition is a **veto**, and a veto means "do nothing" — never "try somewhere
 * else". The previous implementation, on failing to place the node in its recorded
 * group, walked every writable group and wrote it into the first one that happened to
 * contain a node by that name. That turned a stale record into an unrelated group's
 * new selection, with the winner decided by object key order.
 *
 * Exported for the guard tests: each veto has to be shown to fire.
 *
 * @param {Object} ctx
 * @param {string} ctx.group
 * @param {{node?: string, source?: string}|null|undefined} ctx.record
 * @param {Record<string, any>} ctx.proxyMap
 * @returns {{ ok: true } | { ok: false, reason: string }}
 */
export function canReplaySelection(ctx) {
    const { group, record, proxyMap } = ctx;
    if (!record?.node) return { ok: false, reason: 'empty record' };
    if (!isRecoverableSource(String(record.source || ''))) {
        return { ok: false, reason: `source "${record.source}" is not recoverable` };
    }
    const entry = proxyMap?.[group];
    if (!entry) return { ok: false, reason: `group "${group}" no longer exists` };
    if (!isWritableGroupType(entry.type) || entry.hidden) {
        return { ok: false, reason: `group "${group}" is not a writable selector` };
    }
    if (!Array.isArray(entry.all) || !entry.all.includes(record.node)) {
        return { ok: false, reason: `"${record.node}" is not a member of "${group}"` };
    }
    return { ok: true };
}

/**
 * Restore per-group proxy selections for a profile after a core restart.
 *
 * ⚠ 订正: this used to say "mihomo does not persist selections unless the profile
 * sets `store-selected`". **False** — `store-selected` defaults to `true` upstream (omitting it
 * does NOT disable it; measured E3/E6/E9), and the assembler now pins it to `true` in the
 * assembler. So the core DOES carry selections across reloads and restarts.
 *
 * ⇒ What this function is still for is **not** "the core forgot":
 *   1. **Orphan sweep** (via `pruneGroupSelections` below) — our own records for
 *      groups a subscription update deleted/renamed. The core's cache never cleans ours.
 *   2. **First contact** — a group the core has no cache entry for (never written) comes back at
 *      its configured default. That is exactly the GLOBAL case (measured E10).
 *   3. Cross-profile / cross-mode gaps the core's group-name-keyed cache cannot express.
 *
 * @param {string} profileName - Profile filename
 * @returns {Promise<boolean>} Whether at least one selection was restored
 */
export async function restoreProxySelection(profileName) {
    try {
        // Always wait for mihomo to be ready, even if nothing is recorded: callers
        // removed their hardcoded delays and rely on this to gate on core readiness.
        const ready = await waitForMihomoReady();
        if (!ready) {
            proxyMemoryLogger.warn('Mihomo not ready after retries');
            return false;
        }

        const records = await getGroupSelections(profileName);
        const proxyGroupsResult = await fetchProxyGroups();
        if (!proxyGroupsResult) return false;
        /** @type {Record<string, any>} */
        const proxyMap = /** @type {any} */ (proxyGroupsResult.data)?.proxies || {};

        // Group-level orphan sweep: a subscription update can delete or
        // rename policy groups inside a profile that itself never changed.
        const liveGroups = Object.keys(proxyMap).filter(
            (name) => isWritableGroupType(proxyMap[name]?.type) && !proxyMap[name]?.hidden,
        );
        await pruneGroupSelections(profileName, liveGroups);

        let restored = 0;
        for (const [group, record] of Object.entries(records)) {
            const verdict = canReplaySelection({ group, record, proxyMap });
            if (!verdict.ok) {
                proxyMemoryLogger.warn(`[restore] skipped ${group}: ${verdict.reason}`);
                continue;
            }
            if (await applyRememberedSelection(profileName, group, record.node)) restored++;
        }
        return restored > 0;
    } catch (e) {
        proxyMemoryLogger.warn('Failed to restore proxy selection:', e);
        return false;
    }
}
