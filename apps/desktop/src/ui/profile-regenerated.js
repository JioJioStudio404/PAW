// @ts-check
/**
 * ⭐ 「派生档案已重新生成」的**唯一**监听。
 *
 * 组合订阅的派生档案会跟着来源变:节点库改动、订阅更新(单个 / 批量 / 定时)、删除、改名、编辑正文保存,
 * 以及组合本身的编辑。后端每一种触发都发同一个事件 `profiles-regenerated { changed }`(字节真的变了的
 * 文件名)。正在用的那份在里面 ⇒ 走现有的 `applyUpdatedProfile`(与订阅更新命中当前订阅同一条路)。
 *
 * ⛔ 不复用 `CONFIG_UPDATED`:那条的语义是「运行配置已应用」。
 * 批量更新会在短时间里连发几次 ⇒ 攒一小段再处理,只重载一次。
 * @module ui/profile-regenerated
 */
import { COMMANDS } from '@jiojiopaw/shared';
import { invoke, listen } from '../api.js';
import { applyUpdatedProfile } from './lifecycle.js';
import { Bus, Events } from './events.js';
import { showNotification } from './notifications.js';
import { withDetail } from '../utils/error-text.js';
import { t } from '../i18n.js';
import { uiLogger } from '../utils/logger.js';

/** 后端事件名(与 `combo_store.rs` 的 `PROFILES_REGENERATED` 一致)。 */
export const PROFILES_REGENERATED = 'profiles-regenerated';

/** 攒事件的时长:批量更新几份订阅时只重载一次。 */
const SETTLE_MS = 400;

/** @type {Set<string>} */
const pending = new Set();
/** @type {ReturnType<typeof setTimeout> | undefined} */
let timer;
/** 读设置失败后隔多久重试一次(只重试一次;之后等下一次事件)。 */
const RETRY_MS = 3000;
let retried = false;

/**
 * 收下一次事件:记下变了的文件,让订阅管理等页面重画,稍后统一判断要不要重载。
 * @param {unknown} payload
 */
export function handleRegenerated(payload) {
    const changed = /** @type {any} */ (payload)?.changed;
    if (!Array.isArray(changed) || changed.length === 0) return;
    for (const file of changed) if (typeof file === 'string' && file) pending.add(file);
    // 节点数、成员都可能变了 —— 订阅管理与「节点组合」页据此重画。
    Bus.emit(Events.PROFILES_CHANGED);
    if (timer !== undefined) clearTimeout(timer);
    timer = setTimeout(() => { timer = undefined; void flushRegenerated(); }, SETTLE_MS);
}

/**
 * 正在用的那份在攒下的文件里 ⇒ 让内核重载。
 * @returns {Promise<boolean>} 是否真的重载了
 */
export async function flushRegenerated() {
    const files = [...pending];
    pending.clear();
    if (files.length === 0) return false;
    /** @type {string | undefined} */
    let active;
    try {
        active = /** @type {any} */ (await invoke(COMMANDS.GET_SETTINGS))?.last_config;
    } catch (err) {
        // ⭐ 以前静默 `return false` —— 这批改动就此丢了(正在用的那份要重载也不重载),
        //   没有日志、不再重试。现在:进运行日志(打包版没有开发者工具),把文件放回待办,几秒后重试一次。
        uiLogger.error('Reading settings failed; the regenerated profiles will be reloaded on retry', err);
        for (const file of files) pending.add(file);
        if (!retried) {
            retried = true;
            if (timer !== undefined) clearTimeout(timer);
            timer = setTimeout(() => { timer = undefined; void flushRegenerated(); }, RETRY_MS);
        }
        return false;
    }
    retried = false;
    if (!active || !files.includes(active)) return false;
    try {
        await applyUpdatedProfile(active);
        return true;
    } catch (err) {
        // 打包版没有开发者工具:原因必须进运行日志。
        showNotification(withDetail(t('comboReloadFailed'), err), 'error');
        return false;
    }
}

/** 启动时注册一次;返回取消监听的函数。 */
export async function initProfileRegeneratedListener() {
    return listen(PROFILES_REGENERATED, (/** @type {any} */ event) => handleRegenerated(event?.payload));
}
