// @ts-check
/**
 * ⭐ 「要用 TUN 就装服务」的共用流程。
 *
 * 定案:要用 TUN 就装服务,不用 TUN 不装;服务是 TUN 的前提,不是让用户权衡的独立选项。
 * 于是用户不再面对「装不装服务」:第一次开 TUN 时在这里说明、授权一次、安装;装了但不可用就「修复」。
 * TUN 开关(`tun.js`)与设置页「系统组件」(`settings.js`)共用这里的判断与动作,不各写一份。
 */
import { invoke } from '../api.js';
import { COMMANDS } from '@jiojiopaw/shared';
import * as dialog from './overlay/dialog.js';
import { showNotification } from './notifications.js';
import { tunLogger } from '../utils/logger.js';

/**
 * 服务此刻能不能用:装了、在跑、而且连得上(版本对、已授权),并且不是旧一代。
 * ⭐ 旧一代(`outdated`,协议次版本低于本界面)连得上,但缺新行为(例如 WireGuard
 * 私钥被删、TUN 下 WARP 节点不可用)⇒ 这里按「不可用」处理:开 TUN 时先更新,设置页显示「需要更新」。
 * @param {any} status `SERVICE.STATUS` 的返回值
 */
export function isServiceUsable(status) {
    return status?.installed === true && status?.running === true && status?.compatible === true
        && status?.outdated !== true;
}

/**
 * 服务连得上、只是旧一代。
 * @param {any} status
 */
export function isServiceOutdated(status) {
    return status?.installed === true && status?.running === true && status?.compatible === true
        && status?.outdated === true;
}

/**
 * 装了但不可用时,一句话说清是哪一种。
 * @param {any} status
 * @param {Record<string, string>} t
 */
export function brokenServiceReason(status, t) {
    // 查询失败 ≠ 没装。
    if (status?.query_error) return t.systemComponentUnknown || 'its status could not be read';
    // 服务在跑、密钥文件没了 —— 上次卸载不完整(清理工具删了文件却没结束进程)。
    if (status?.leftover === true) return t.systemComponentLeftoverReason || 'left over from an incomplete uninstall: it is still running but its key file is gone';
    if (status?.installed !== true) return t.systemComponentMissing || 'it is not installed';
    if (status?.running !== true) return t.systemComponentNotRunning || 'it is not running';
    if (isServiceOutdated(status)) return t.systemComponentOutdatedReason || 'it is an older version than this app';
    return t.systemComponentIncompatible || 'it does not match this app or is not authorized';
}

/**
 * 后端报错带着机器前缀(`service-not-running:` 等)与系统给的原因:去掉前缀,原因原样留下 ——
 * 打包版没有开发者工具,这句话就是唯一的诊断出口(阶段 A)。
 * @param {unknown} err
 */
export function humanServiceError(err) {
    const raw = err instanceof Error ? err.message : String(err);
    return raw.replace(/^Error:\s*/, '').replace(/^service-[a-z-]+:\s*/, '');
}

/**
 * 跑一个要授权的服务命令。`true` = 成功;`false` = 用户在授权框上取消;其它失败抛出(带原因)。
 * @param {string} cmd
 * @param {Record<string, unknown>} [args]
 */
export async function runServiceCommand(cmd, args) {
    try {
        await invoke(cmd, args);
        return true;
    } catch (err) {
        const message = err instanceof Error ? err.message : String(err);
        if (message.includes('service-cancelled')) return false;
        throw new Error(message);
    }
}

/**
 * 修复 = 重新安装,两端都是**一次授权**。macOS 的安装器自带「先停旧守护进程再换密钥」;
 * Windows 带 `reinstall` ⇒ 安装器先停掉并删除旧服务、等 exe 解锁,再换密钥(与更新内核后的重装同一条路)。
 * ⭐ 以前 Windows 是先卸后装、两次 UAC —— 第二次取消就把一个「需要修复」的组件变成了「没装」。
 * @param {boolean} _mac 保留参数(两端已是同一做法)
 */
export async function repairService(_mac) {
    return runServiceCommand(COMMANDS.SERVICE.INSTALL, { reinstall: true });
}

/**
 * @typedef {{ kind: 'ready', status: any }
 *   | { kind: 'elevated' }
 *   | { kind: 'legacy', reason: string }
 *   | { kind: 'cancelled' }
 *   | { kind: 'failed', reason: string }} ServiceSetupOutcome
 */

/**
 * 开 TUN 而服务不可用时调用(§4.1–4.4)。
 *
 * - `ready`:服务现在可用(装好 / 修好了),走服务开 TUN;
 * - `elevated`:Windows 上整个程序以管理员运行 —— 本来就能开 TUN,不弹框、不催装服务;
 * - `legacy`:macOS 上服务装不上 ⇒ 本次退回输密码的老路(已告诉用户原因);
 * - `cancelled`:用户在说明框或授权框上取消 ⇒ 什么都没装、没改;
 * - `failed`:Windows 上装不上 ⇒ TUN 不开,已告诉用户原因与「以管理员运行」这条路。
 * @param {{ isWindows: boolean, isMac: boolean, status: any, t: Record<string, string> }} opts
 * @returns {Promise<ServiceSetupOutcome>}
 */
export async function ensureServiceForTun({ isWindows, isMac, status, t }) {
    if (isServiceUsable(status)) return { kind: 'ready', status };
    if (isWindows) {
        // 探测本身出错 ⇒ 放行(与原来的提权预检同一原则:检查失败不能把开关锁死)。
        const elevated = await invoke(COMMANDS.IS_PROCESS_ELEVATED).catch((/** @type {unknown} */ err) => {
            tunLogger.error('elevation check failed — treating the process as elevated', err);
            return true;
        });
        if (elevated) return { kind: 'elevated' };
    }

    // 查询失败时不知道装没装 ⇒ 走「修复」(带 reinstall:装了就替换,没装就是全新安装)。
    const repair = status?.installed === true || !!status?.query_error;
    // 旧一代与「不可用」走同一个修复动作,只是说法不同。
    const outdated = isServiceOutdated(status);
    const repairDesc = isMac
        ? (t.systemComponentRepairDescMac || 'It will be installed again (one password prompt).')
        : (t.systemComponentRepairDesc || 'It will be removed and installed again (one UAC prompt).');
    const ok = repair
        ? await dialog.confirm(outdated
            ? {
                title: t.tunServiceUpdateTitle || 'The system component needs an update',
                message: `${t.tunServiceUpdateLead || 'The installed system component is an older version than this app.'}\n${repairDesc}`,
                confirmLabel: t.tunServiceSetupUpdate || 'Update and turn on',
                cancelLabel: t.cancel || 'Cancel',
            }
            : {
                title: t.tunServiceRepairTitle || 'The system component needs repair',
                message: `${t.tunServiceRepairLead || 'The installed system component is not usable:'} ${brokenServiceReason(status, t)}\n${repairDesc}`,
                confirmLabel: t.tunServiceSetupRepair || 'Repair and turn on',
                cancelLabel: t.cancel || 'Cancel',
            })
        : await dialog.confirm({
            title: t.tunServiceSetupTitle || 'TUN needs a system component',
            message: isMac
                ? (t.tunServiceSetupMessageMac || 'TUN takes over all network traffic, which needs a component that runs with system rights (the PAW service).\nmacOS will ask for your password once; after that, turning TUN on or off no longer asks for it.\nYou can remove it later in Settings → System & Compatibility.')
                : (t.tunServiceSetupMessage || 'TUN takes over all network traffic, which needs a component that runs with system rights (the PAW service).\nWindows will ask for administrator approval once; after that, turning TUN on or off needs no approval.\nYou can remove it later in Settings → System & Compatibility.'),
            confirmLabel: t.tunServiceSetupInstall || 'Install and turn on',
            cancelLabel: t.cancel || 'Cancel',
        });
    if (!ok) return { kind: 'cancelled' };

    try {
        const done = repair ? await repairService(isMac) : await runServiceCommand(COMMANDS.SERVICE.INSTALL);
        if (!done) return { kind: 'cancelled' };
        const fresh = await invoke(COMMANDS.SERVICE.STATUS).catch(() => null);
        if (isServiceUsable(fresh)) return { kind: 'ready', status: fresh };
        throw new Error(brokenServiceReason(fresh, t));
    } catch (err) {
        const reason = humanServiceError(err);
        tunLogger.error('system component setup for TUN failed', err);
        if (isMac) {
            showNotification(
                `${t.tunServiceSetupFallbackMac || 'The system component could not be installed; TUN will use a password prompt this time.'} [${reason}]`,
                'warning',
            );
            return { kind: 'legacy', reason };
        }
        showNotification(
            `${t.tunServiceSetupFailed || 'TUN was not turned on — the system component could not be installed.'} [${reason}] `
                + (t.tunServiceSetupAdminHint || 'You can also right-click PAW and choose “Run as administrator” to use TUN.'),
            'error',
        );
        return { kind: 'failed', reason };
    }
}
