// @ts-check
/**
 * Prism Engine — IPC utility module.
 *
 * Typed wrappers for the Prism IPC commands the app actually uses: Smart selection, failover
 * reporting and config validation. Every export has a production consumer — a cleanup removed
 * the rest together with the hand-placed rule-file capability, and `check:ipc-consumers` keeps it
 * that way (a wrapper nobody calls would make its command look consumed).
 *
 * @module ui/prism
 */

import { invoke } from '../api.js';
import { COMMANDS } from '@jiojiopaw/shared';

// ═══════════════════════════════════════════════════════════════════════
//  Smart Proxy Selector
// ═══════════════════════════════════════════════════════════════════════

/** Score a proxy node based on latency and success rate.
 *  @param {string} nodeName
 *  @param {number} latencyMs
 *  @param {boolean} success
 *  @returns {Promise<number>} Score 0.0-100.0
 */
export async function smartScore(nodeName, latencyMs, success) {
    return invoke(COMMANDS.SMART.SCORE, { nodeName, latencyMs, success });
}

/** Get the smart proxy selector configuration (smart.toml).
 *  @returns {Promise<object>}
 */
export async function smartConfig() {
    return invoke(COMMANDS.SMART.CONFIG);
}

/** Save smart proxy configuration to smart.toml.
 *  @param {object} configJson - Configuration object
 *  @returns {Promise<void>}
 */
export async function smartConfigSave(configJson) {
    return invoke(COMMANDS.SMART.CONFIG_SAVE, { configJson });
}

/** Calculate the next speed-test interval based on network quality.
 *  @param {number} networkQuality - 0.0 to 1.0
 *  @param {number} minInterval - Minimum interval in seconds
 *  @param {number} maxInterval - Maximum interval in seconds
 *  @returns {Promise<number>} Next interval in seconds
 */
export async function smartNextInterval(networkQuality, minInterval, maxInterval) {
    return invoke(COMMANDS.SMART.NEXT_INTERVAL, { networkQuality, minInterval, maxInterval });
}

/** Rank all nodes by smart score.
 *  @returns {Promise<Array<{name: string, score: number, rank: number}>>}
 */
export async function smartRank() {
    return invoke(COMMANDS.SMART.RANK);
}

/** Select the best node among a caller-supplied candidate set.
 *
 *  The candidate set is mandatory. It used to be absent, and the command ranked every
 *  node it had ever probed — fine while the write target was globally inferred, fatal
 *  once writes are confined to the user's active control group, because the global
 *  winner is usually not a member of it.
 *
 *  @param {{member: string, leaf: string}[]} candidates - direct members of the target
 *    group, each paired with the leaf it currently resolves to (see `buildSmartCandidates`)
 *  @returns {Promise<{name: string, leaf: string, score: number, successRate: number, p90Latency: number, stddev: number, recordCount: number} | null>}
 */
export async function smartSelectBest(candidates) {
    return invoke(COMMANDS.SMART.SELECT_BEST, { candidates });
}

// ═══════════════════════════════════════════════════════════════════════
//  Config validation
// ═══════════════════════════════════════════════════════════════════════

/** Validate a configuration string. */
export async function validateConfig(/** @type {string} */ config) {
    return invoke(COMMANDS.PRISM.VALIDATE_CONFIG, { config });
}

// ═══════════════════════════════════════════════════════════════════════
//  Failover
// ═══════════════════════════════════════════════════════════════════════

/** Report a proxy test result to the failover engine.
 *  @param {string} nodeName
 *  @param {boolean} success
 *  @returns {Promise<{failedNode: string, failureCount: number, target: string}|null>}
 */
export async function failoverReport(nodeName, success) {
    return invoke(COMMANDS.FAILOVER.REPORT, { nodeName, success });
}
