// @ts-check
/**
 * 排序类写入之后「要不要让内核重载」。
 *
 * 节点库的排序命令(调分组顺序、调组内节点顺序 / 跨组拖动)会重建派生档案,并返回
 * `changed` = 这次**字节真的变了**的档案文件名。只有正在用的那份在里面才需要重载:
 * 分组先后只写在节点库总档案里,正在用某个分组的派生档案时调分组顺序,那份档案一个字节都没变 ——
 * 以前照样重载一次(`nodeWrite` 默认重载),白白打断一次内核。
 *
 * @module ui/settings/active-profile
 */

import { COMMANDS } from '@jiojiopaw/shared';
import { invoke } from '../../api.js';
import { switchToConfig } from '../lifecycle.js';

/**
 * 纯判定:正在用的档案在不在 `changed` 里。
 * @param {unknown} changed 命令返回的 `changed`
 * @param {string | null | undefined} active 当前 `last_config`
 */
export function activeProfileChanged(changed, active) {
    return Boolean(active) && Array.isArray(changed) && changed.includes(active);
}

/**
 * @param {unknown} changed 命令返回的 `changed`
 * @returns {Promise<boolean>} 是否真的重载了
 */
export async function reloadActiveIfChanged(changed) {
    if (!Array.isArray(changed) || changed.length === 0) return false;
    const settings = /** @type {any} */ (await invoke(COMMANDS.GET_SETTINGS));
    const active = settings?.last_config;
    if (!activeProfileChanged(changed, active)) return false;
    await switchToConfig(active);
    return true;
}
