// @ts-check
/**
 * Settings.json persistence helpers.
 *
 * Provides a unified API for reading/writing individual fields
 * to the backend settings.json via GET_SETTINGS / PATCH_SETTINGS.
 * Fields stored here are "user preferences" that override YAML defaults;
 * `null` means "use the YAML default value".
 *
 * Writes use the backend PATCH_SETTINGS command for atomic partial updates,
 * eliminating Read-Modify-Write race conditions. A serial queue ensures
 * ordering and catches errors to prevent chain breakage.
 *
 * @module ui/settings-helpers
 */

import { invoke } from '../api.js';
import { COMMANDS } from '@jiojiopaw/shared';
import { invalidateSettingsCache } from './cache.js';
import { settingsLogger } from '../utils/logger.js';

/**
 * Result of a persistence write. `ok:false` carries the underlying error so
 * callers can decide whether to surface a failure (see Docs/客户端/29 · H1).
 * @typedef {{ ok: true } | { ok: false, error: unknown }} SaveResult
 */

/** Serial queue to ensure ordered writes. Its tail is always non-rejecting, so
 * one failed write cannot break the chain for the writes queued after it. */
let saveQueue = Promise.resolve();

/**
 * Save a single field to settings.json (atomic backend patch).
 *
 * Writes are serialized. The returned promise **resolves** to `{ ok: true }` on
 * success or `{ ok: false, error }` on failure — it **never rejects**, so existing
 * fire-and-forget callers stay safe, while callers that care can check `.ok`
 * instead of assuming the write succeeded (the H1 root-cause fix: the old queue
 * swallowed errors and always resolved, so "save failed" looked like success).
 * @param {string} key   - Field name in the Settings struct (e.g. "mode", "tun_enabled").
 * @param {*}      value - The value to store. Pass `null` to clear (fall back to YAML default).
 * @returns {Promise<SaveResult>}
 */
export function saveSetting(key, value) {
    const task = () =>
        invoke(COMMANDS.PATCH_SETTINGS, { patch: { [key]: value } }).then(() =>
            invalidateSettingsCache()
        );
    // Chain onto the queue so writes stay ordered; run regardless of the previous
    // write's outcome. `caller` reflects THIS write's real result.
    const caller = saveQueue.then(task, task);
    // Keep the queue tail non-rejecting so the next enqueue chains cleanly.
    saveQueue = caller.catch(() => {});
    return caller.then(
        () => (/** @type {SaveResult} */ ({ ok: true })),
        (error) => {
            settingsLogger.warn(`Failed to save ${key}:`, error);
            return /** @type {SaveResult} */ ({ ok: false, error });
        }
    );
}

/**
 * Save multiple fields to settings.json in a single atomic patch. Same result
 * contract as {@link saveSetting} (resolves to `{ ok }`, never rejects).
 * @param {Record<string, *>} patch - Key-value pairs to merge into settings.
 * @returns {Promise<SaveResult>}
 */
export function saveSettings(patch) {
    const task = () =>
        invoke(COMMANDS.PATCH_SETTINGS, { patch }).then(() => invalidateSettingsCache());
    const caller = saveQueue.then(task, task);
    saveQueue = caller.catch(() => {});
    return caller.then(
        () => (/** @type {SaveResult} */ ({ ok: true })),
        (error) => {
            settingsLogger.warn('Failed to save settings:', error);
            return /** @type {SaveResult} */ ({ ok: false, error });
        }
    );
}

/**
 * Read a single field from settings.json.
 *
 * @template T
 * @param {string} key          - Field name in the Settings struct.
 * @param {T}      fallback     - Value returned when the field is `null` / `undefined`.
 * @returns {Promise<T>} The stored value, or `fallback` if absent.
 */
export async function getSetting(key, fallback) {
    const settings = await invoke(COMMANDS.GET_SETTINGS);
    const value = settings[key];
    return (value === null || value === undefined) ? fallback : value;
}
