// @ts-check
/**
 * TUN toggle logic - manage TUN virtual adapter mode.
 * Extracted from ui.js for modularity.
 */

// 补漏：`closeAllConnections` 已从本模块彻底移除（不是闲置留着）。
// TUN 的每一条应用路径都以内核重启告终，重启本身就是最彻底的断流；再补一刀只会
// 打在新内核刚建立的连接上。要恢复它，先证明存在一条**不重启**的 TUN 应用路径。
import { getApiMode, getConfig, invoke } from '../api.js';
import { tunLogger } from '../utils/logger.js';
import { showNotification } from './notifications.js';
import { errorText } from '../utils/error-text.js';
import * as dialog from './overlay/dialog.js';
import { translations, currentLang } from '../i18n.js';
import { saveSetting } from './settings-helpers.js';
import { appStore } from './state.js';
import { COMMANDS } from '@jiojiopaw/shared';
import { submitRuntimeIntent } from './lifecycle.js';
import { isMac as isMacPlatform, isLinux as isLinuxPlatform, isWindows as isWindowsPlatform } from './platform.js';
import { ensureServiceForTun, isServiceUsable } from './service-setup.js';

/**
 * 这次 TUN 切换走不走常驻服务。
 *
 * - **Windows**:服务已在用(`apiMode === 'service'`),或要**开** TUN 且服务装好可用;
 *   关 TUN 回到用户态 sidecar(①)。
 * - **macOS**:服务已在用,或服务装好可用 —— **开、关都走服务**。服务的核永远是 root,
 *   关 TUN 也留在服务里;换回用户态核会撞 XNU 的跨 uid 端口保护(M-24,约 30 秒)。
 *   没装服务时返回 false,走原来的 osascript 路径(每次输密码)。
 *
 * @param {{ isWindows: boolean, isMac?: boolean, enable: boolean, apiMode: string, serviceStatus: any }} options
 */
export function shouldUseServiceForTun({ isWindows, isMac = false, enable, apiMode, serviceStatus }) {
    if (!isWindows && !isMac) return false;
    if (apiMode === 'service') return true;
    const usable = serviceStatus?.installed === true
        && serviceStatus?.running === true
        && serviceStatus?.compatible === true;
    return isMac ? usable : enable && usable;
}

/**
 * Windows 专用的旧入口(保留给既有调用与测试);判定委托给 [`shouldUseServiceForTun`]。
 * @param {{ isWindows: boolean, enable: boolean, apiMode: string, serviceStatus: any }} options
 */
export function shouldUseWindowsServiceForTun(options) {
    return shouldUseServiceForTun({ ...options, isMac: false });
}

    /**
     * @param {any} coreResult
     * @param {any} probe
     */
    export function isWindowsTunServiceActive(coreResult, probe) {
        return coreResult?.api_mode === 'service'
        && probe?.available === true
        && probe?.status?.core_state === 'running'
        && probe?.status?.tun_active === true;
    }

/**
 * ⭐ 由别处(设置页卸载系统组件之前)关掉 TUN,并等这次切换走完。
 * 走的就是开关自己的流程(同一套回滚、恢复与提示),不另写一份。
 * @returns {Promise<boolean>} TUN 现在是关着的
 */
export async function turnTunOffAndWait() {
    const toggle = /** @type {HTMLInputElement|null} */ (document.getElementById('tun-proxy-toggle'));
    if (!toggle || !toggle.checked) return appStore.get('isTunEnabled') !== true;
    toggle.checked = false;
    await /** @type {any} */ (toggle.onchange)?.(new Event('change'));
    return appStore.get('isTunEnabled') !== true;
}

export function initTunToggle() {
    const toggle = /** @type {HTMLInputElement|null} */ (document.getElementById('tun-proxy-toggle'));
    if (!toggle) return;

    // 不再自己调重启原语,而是提交 `tun_toggled` 意图。
    // 分类器恒判 L4(TUN 会重建 Wintun 适配器与路由表,`PUT /configs` 做不到)⇒ 冷重启,
    // 与改动前**行为逐句一致**;区别只在于「用什么手段」这个判断从这里搬走了。
    async function restartCurrentCore() {
        const { coreResult } = await submitRuntimeIntent('tun_toggled');
        return coreResult;
    }

    /**
     * ⭐ Windows / Linux 上 TUN 切换失败之后:**确认手里还有核**。
     *
     * 冷启动一开始就停掉了旧核(服务持有的 Remote 核也一样),之后任何失败 —— 服务 `Failed`、
     * 关 TUN 时 sidecar 起不来、健康检查失败 —— 都直接返回。以前这里只弹一句提示、**不起核**
     * ⇒ 断网直到用户手动重启内核(与 mac 的 M-21 同一后果;mac 的两支早就有恢复)。
     *
     * ⛔ 不叠加断流:核还活着(失败发生在碰核之前)就什么都不做。
     * `force`:服务模式开 TUN 的后置条件失败 —— 服务核其实**在跑**(带着 TUN),意图却已回滚成关
     * (F05 P-18 的三方不一致)⇒ 按回滚后的意图重起一次来收敛。
     * @param {boolean} force
     * @returns {Promise<unknown>} 恢复起核的错误;不需要起核或起核成功时为 `null`
     */
    async function ensureCoreAfterTunFailure(force) {
        if (!force) {
            try {
                await getConfig();
                return null;
            } catch { /* 核不在 —— 下面把它起回来 */ }
        }
        try {
            await restartCurrentCore();
            return null;
        } catch (recoverErr) {
            tunLogger.error('Core recovery after failed TUN toggle also failed', recoverErr);
            return recoverErr;
        }
    }

    toggle.onchange = async () => {
        if (appStore.get('isNetworkUpdating')) {
            toggle.checked = !toggle.checked;
            return;
        }

        const enable = toggle.checked;
        /** 服务核已带着 TUN 起来、但后置条件没过。 */
        let servicePostconditionFailed = false;
        /** @type {Record<string, string>} */
        const t = /** @type {Record<string, string>} */ (/** @type {any} */ (translations)[currentLang]);
        // ⭐ 三个都是**正判**。旧写法 `isWindows = !isMac && !isLinux` 是反推 ——
        // `navigator.platform` 一旦没说出 "mac",一台 Mac 就会被判成 Windows,
        // 于是下面去探不存在的 Windows 服务、走管理员预检,再弹一句 Windows 专属指引。
        const isMac = isMacPlatform();
        const isLinux = isLinuxPlatform();
        const isWindows = isWindowsPlatform();
        // P2.4: in service mode the SYSTEM Windows service owns the core and brings up Wintun,
        // so the GUI's own elevation is irrelevant — TUN works from a non-elevated GUI, and the
        // config must be applied by restarting the core through the service (not an HTTP reload
        // the GUI can't route to a pipe-only core). Only the sidecar path behaves like before.
        appStore.set('isNetworkUpdating', true);
        const apiMode = getApiMode();
        let serviceStatus = null;
        // macOS 开 / 关两个方向都要探 —— 关 TUN 也要留在服务里。
        if (((isWindows && enable) || isMac) && apiMode !== 'service') {
            serviceStatus = await invoke(COMMANDS.SERVICE.STATUS).catch((err) => {
                tunLogger.error('service transition probe failed', err);
                return null;
            });
        }
        // ⭐ 开 TUN 时服务可能在下面刚刚装好 / 修好 ⇒ 这两个判定要能在那之后重算。
        let serviceMode = shouldUseServiceForTun({
            isWindows,
            isMac,
            enable,
            apiMode,
            serviceStatus,
        });
        // 「macOS 且没有可用的服务」才走 osascript 老路(每次输密码、关 TUN 要等端口)。
        // 下面凡是 mac 专属的清理 / 恢复分支,判据都是它,而不是 `isMac`。
        let macLegacy = isMac && !serviceMode;
        // ⭐ 清理失败要能被 catch 看到。以前它是 try 块里的 `let`,catch 里
        //   不在作用域 ⇒「清理报错 + 起核也失败」这个组合下,通知说的是「清理也成功」,
        //   清理的判别串(`tun_kill_*`)永远到不了应用日志。
        /** @type {unknown} */
        let macCleanupError = null;

        try {
            // ⭐ macOS 开 TUN 前先查冲突 —— 必须在 `saveSetting` **之前**:Rust 冷启动
            //   会先停掉正在工作的核、再弹密码框,查到冲突时用户原来那个可用的核就已经没了。
            //   预检自身出错 ⇒ 放行(与 Windows 的提权预检同一个原则:检查失败不能把开关锁死)。
            if (isMac && enable) {
                const conflicts = await invoke(COMMANDS.PREFLIGHT).catch((err) => {
                    tunLogger.error('TUN preflight failed — continuing without it', err);
                    return [];
                });
                if (Array.isArray(conflicts) && conflicts.length > 0) {
                    toggle.checked = false;
                    appStore.set('isTunEnabled', false);
                    showNotification(
                        `${t.tunPreflightConflict || 'TUN was not enabled — something else on this Mac would clash with it:'} `
                            + conflicts.map((c) => /** @type {{detail: string}} */ (c).detail).join('; '),
                        'error',
                    );
                    return;
                }
            }

            // ⭐ 要用 TUN 就装服务。开 TUN 而服务不可用 ⇒ 在这里说明、授权一次、
            //   安装(装了但不可用 ⇒ 修复)。以前 Windows 非管理员在这里只弹一句「去设置里装服务模式」就拒绝,
            //   macOS 则默默走每次输密码的老路 —— 用户得自己权衡「装不装」,那正是要解决的矛盾。
            //   以管理员运行的 Windows 进程不打扰(本来就能开);macOS 装不上 ⇒ 本次回落输密码并说明原因。
            //   放在冲突预检之后:有冲突时根本不该先装服务。
            if (enable && (isWindows || isMac) && apiMode !== 'service' && !isServiceUsable(serviceStatus)) {
                const setup = await ensureServiceForTun({ isWindows, isMac, status: serviceStatus, t });
                if (setup.kind === 'ready') {
                    serviceStatus = setup.status;
                    serviceMode = shouldUseServiceForTun({ isWindows, isMac, enable, apiMode, serviceStatus });
                    macLegacy = isMac && !serviceMode;
                } else if (setup.kind === 'cancelled' || setup.kind === 'failed') {
                    // 什么都还没改(落盘、Rust 侧 TUN 意图、内核都没碰)⇒ 开关回关即可,不走 catch 的回滚。
                    toggle.checked = false;
                    appStore.set('isTunEnabled', false);
                    return;
                }
                // 'elevated'(Windows 以管理员运行)与 'legacy'(macOS 装不上)照原路继续。
            }

            const saved = await saveSetting('tun_enabled', enable);
            if (!saved.ok) throw saved.error;
            await invoke(COMMANDS.SET_TUN_ENABLED, { enable });

            if (macLegacy) {
                // ⛔⛔ 2026-08-19 真机实发:这里原来是
                //     `if (!enable) await invoke(COMMANDS.DISABLE_CMD);`
                // 一抛错,下面那句 `restartCurrentCore()` 就**永远不执行**,而 catch 的恢复分支
                // 只覆盖 `isMac && enable` ⇒ 用户手里**没有核** ⇒ **断网**。
                //
                // ⚠ 判据不是「DISABLE_CMD 不会失败」,而是「**它失败时网络仍然在**」。
                //   特权清理失败是一回事,把用户的网络带走是另一回事,不能合并处理。
                if (!enable) {
                    try {
                        await invoke(COMMANDS.DISABLE_CMD);
                    } catch (cleanupErr) {
                        macCleanupError = cleanupErr;
                        tunLogger.error('macOS TUN cleanup failed — 仍然重启内核以免断网', cleanupErr);
                    }
                }
                await restartCurrentCore();
                if (macCleanupError) {
                    // ⭐ 状态**往前收敛到 off**,不回滚成 on。
                    // Rust 侧 `set_tun_mode(false)` 已生效、核也已按非 TUN 配置起来了 ——
                    // 把落盘 / UI 回滚成 on 是在描述一个不存在的状态。失败的是**特权清理**,
                    // 不是「关闭」本身。落盘在上面 `saveSetting('tun_enabled', enable)` 已是 false。
                    appStore.set('isTunEnabled', false);
                    toggle.checked = false;
                    // ⛔⛔ 判别串必须走 `showNotification` —— 它落到**应用日志**(`addAppMessage`)。
                    // `tunLogger.error` 只写 console,而**打包版没有 devtools**,
                    // 只写 console 的诊断等于不存在。M-20 的两条失败分支就靠这串区分:
                    //   · `tun_kill_not_authorized:` ⇒ 密码框被取消 / 鉴权失败
                    //   · `tun_kill_survivors:`      ⇒ 点名的 PID 真的没杀掉(方括号里是谁)
                    showNotification(
                        `${t.tunDisableCleanupFailed
                            || 'TUN is off, but privileged cleanup failed — a root core or routes may remain.'} `
                            + `[${errorText(macCleanupError)}]`,
                        'error',
                    );
                    return;
                }
            } else if (serviceMode) {
                // Service mode (like macOS root TUN): apply TUN by RESTARTING the core through
                // the service — it re-reads run_config.yaml and (re)creates Wintun as SYSTEM.
                // The hot-reload path (REBUILD_AND_APPLY → HTTP PUT /configs) cannot reach a
                // service core: it has no TCP controller (port sentinel 0, empty secret), only
                // the external-controller-pipe. See core_process::try_start_core_via_service
                // (conditional restart on TUN/hash change) + config_coordinator::reload_run_config.
                const coreResult = await restartCurrentCore();
                if (enable) {
                    const probe = await invoke(COMMANDS.SERVICE.PROBE).catch((err) => {
                        tunLogger.error('service TUN postcondition probe failed', err);
                        return null;
                    });
                    if (!isWindowsTunServiceActive(coreResult, probe)) {
                        servicePostconditionFailed = true;
                        throw new Error('service TUN postcondition failed');
                    }
                }
            } else {
                // ⭐ 第三条分支此前**直接** REBUILD_AND_APPLY,绕过分类器。
                // 现在与前两条走同一条路:`tun_toggled` 恒 L4 ⇒ `ColdRequired` ⇒ 冷重启。
                await submitRuntimeIntent('tun_toggled');
            }

            // ⭐ 补漏（2026-08-02）：这里原本紧跟一句 `await closeAllConnections()`，已删。
            //
            // 上面三条分支**全部以内核重启告终**，所以那一句是多余的。
            //
            // ⛔⛔ **但它当初给出的理由是错的，2026-08-05 订正**：
            //
            // > 原文：「第三条 `REBUILD_AND_APPLY` 也必然冷路径 —— `extract_cold_key` 把整个
            // >   `tun:` mapping 规范化后参与冷键比较，`enable` 一翻冷键就变，`cold_switch_required` 恒真。」
            //
            // **`cold_switch_required` 全仓只被 `switch_config_hot` 调用过一次。**
            // `rebuild_and_apply` 的 sidecar 分支直接走 `run_config_txn` → `PUT /configs?force=true`，
            // **从来不做冷键判定**。也就是说：当时那条分支很可能是**热应用**，既有连接不会自动断，
            // 而删掉 `closeAllConnections()` 的理由是一个**不存在的机制**。
            //
            // ⇒ 结论碰巧没错（现在），但当时是**蒙对的**。后来它才真正成立：
            // 第三条分支已改为提交 `tun_toggled`，分类器恒判 L4 ⇒ `ColdRequired` ⇒ 前端冷重启。
            // **理由从「读错了的源码」换成了「一条 CI 里可断言的纯函数」**
            //（`the_cold_threshold_is_l4_and_nothing_else_decides_it`）。
            //
            // ⭐ 这是本仓「注释描述了不存在的机制」的第三例，而且是**唯一一次照着假注释删了代码**。
            //
            // ⛔ 它不只是多余，还有害：这一句打在**新内核**上。从旧内核死到这一行之间，
            // 浏览器 / Telegram 往往已经重连成功，这一刀正好把刚活过来的连接再杀一次 ——
            // 「开关 TUN 必掉线」的体感里有一截是它自己造的。
            //
            // ⚠ 判据是「这条路径本来就重启」，不是「TUN 切换不该断线」。TUN 开关必然重建
            // Wintun 适配器与路由表，断线是**机制固有**的，删这一句不会、
            // 也不该让它不断线。别把两件事混起来（本仓最大教训：删掉一次多余的断流 ≠ 这条路径不再断线）。
            appStore.set('isTunEnabled', enable);
            showNotification(t.configSuccess, 'success');
        } catch (error) {
            tunLogger.error('TUN intent apply failed', error);
            toggle.checked = !enable;
            appStore.set('isTunEnabled', !enable);

            const rollback = await saveSetting('tun_enabled', !enable);
            if (!rollback.ok) {
                tunLogger.error('failed to roll back persisted TUN intent', rollback.error);
            }

            if (!macLegacy) {
                await invoke(COMMANDS.SET_TUN_ENABLED, { enable: !enable }).catch(() => {});
            }
            if (isLinux && enable) {
                const grantPermission = await dialog.confirm({
                    title: t.tunMode || 'TUN',
                    message: t.tunLinuxPermissionPrompt ||
                        'TUN mode requires network capabilities and polkit rules.\nGrant permission now?',
                    confirmLabel: t.confirm || 'OK',
                    cancelLabel: t.cancel || 'Cancel',
                });
                let retriedWithPermission = false;
                if (grantPermission) {
                    let permissionGranted = false;
                    try {
                        await invoke(COMMANDS.GRANT_LINUX_PERMISSION);
                        permissionGranted = true;
                    } catch (grantErr) {
                        tunLogger.error('Linux TUN permission grant failed', grantErr);
                        if (grantErr === 'canceled') {
                            showNotification(t.tunAuthCanceled || 'Authorization canceled', 'error');
                        } else {
                            showNotification(t.tunLinuxPermissionFailed || 'Failed to grant permission', 'error');
                        }
                    }

                    if (permissionGranted) {
                        retriedWithPermission = true;
                        try {
                            showNotification(t.tunLinuxPermissionGranted || 'Permission granted. Restarting core...', 'success');
                            const savedRetry = await saveSetting('tun_enabled', true);
                            if (!savedRetry.ok) throw savedRetry.error;
                            await invoke(COMMANDS.SET_TUN_ENABLED, { enable: true });
                            try { await invoke(COMMANDS.STOP_CORE); } catch (_) {}
                            // 补漏：同上，`restartCurrentCore()` 之后的
                            // `closeAllConnections()` 已删（重启已断净，补刀只会误伤重连）。
                            await restartCurrentCore();

                            appStore.set('isTunEnabled', true);
                            toggle.checked = true;
                            showNotification(t.configSuccess, 'success');
                            return;
                        } catch (retryErr) {
                            tunLogger.error('TUN retry failed after permission grant', retryErr);
                            await saveSetting('tun_enabled', false);
                            await invoke(COMMANDS.SET_TUN_ENABLED, { enable: false }).catch(() => {});
                            try {
                                await restartCurrentCore();
                            } catch (restartErr) {
                                tunLogger.error('Core restart without TUN also failed', restartErr);
                            }
                            // 这里只在 Linux 上走到 —— 以前用的 `tunFailed` 是 Windows 的「请右键以管理员身份运行」
                            showNotification(t.tunLinuxRetryFailed || 'TUN still failed to start after the permission was granted.', 'error');
                        }
                    }
                }
                if (!retriedWithPermission) {
                    // 拒绝授权 / 授权失败时,那次开 TUN 的冷重启已经把旧核停了。
                    const recoveryError = await ensureCoreAfterTunFailure(false);
                    if (recoveryError) {
                        showNotification(
                            `${t.tunRecoveryFailed || 'The core could not be restarted — you currently have no working core.'} `
                                + `[${errorText(recoveryError)}]`,
                            'error',
                        );
                    }
                }
            } else if (macLegacy && !enable) {
                // ⛔ mac **关** TUN 路径原来根本没有恢复分支 —— 落到最后那个
                // `else` 只弹个提示,不起核。正常路径的清理失败已在 try 里就地处理了,能走到这里
                // 的只剩「`restartCurrentCore()` 自己失败」,那更要再试一次:此刻用户没有核。
                //
                // ⚠ 上面 catch 开头把落盘 / 开关**回滚成了 on**,这条路径要把它们推回 off ——
                //   Rust 的 `set_tun_mode(false)` 已经生效,回滚成 on 会造成三方不一致(M-22)。
                appStore.set('isTunEnabled', false);
                toggle.checked = false;
                const reSave = await saveSetting('tun_enabled', false);
                if (!reSave.ok) tunLogger.error('failed to converge persisted TUN intent to off', reSave.error);
                await invoke(COMMANDS.SET_TUN_ENABLED, { enable: false }).catch(() => {});
                /** @type {unknown} */
                let recoveryError = null;
                try {
                    await restartCurrentCore();
                } catch (recoverErr) {
                    recoveryError = recoverErr;
                    tunLogger.error('Core recovery after failed TUN disable also failed', recoverErr);
                }
                // ⛔⛔ **上一轮引入的缺陷**:这里原来复用了
                // `tunDisableCleanupFailed`「特权清理失败 —— 可能残留 root 内核或路由」。
                // 可**能走到这条分支就意味着清理已经成功了**(清理失败在 try 块里就地返回),
                // 失败的是**起核**。2026-08-19 真机拿到的正是这句错误文案,差点又把人指去查
                // 一个根本没坏的地方。
                // ⇒ 两条失败路径必须两句文案。判据见 `tun-disable-recovery.test.js`。
                //
                // 判别串仍然拼进通知(它走 addAppMessage ⇒ 运行日志页)——
                // `tunLogger.error` 只写 console,而打包版没有 devtools。
                //
                // ⭐ 文案按**实际发生的事**选 ——
                //   · 恢复那次成功了 ⇒ 不许再说「没有可用内核」(第五次真机就是这么误报的);
                //   · 清理本身也失败了 ⇒ 不许说「清理成功」,清理的判别串一并带上。
                const cleanupPart = macCleanupError
                    ? ` ${t.tunDisableCleanupFailed
                        || 'TUN is off, but privileged cleanup failed — a root core or routes may remain.'} [${errorText(macCleanupError)}]`
                    : '';
                const headline = recoveryError
                    ? (macCleanupError
                        ? (t.tunDisableNoCoreAfterCleanupFailure
                            || 'TUN is off, but the core could not be restarted — you currently have no working core.')
                        : (t.tunDisableCoreRestartFailed
                            || 'TUN is off and cleanup succeeded, but the core failed to restart — you currently have no working core.'))
                    : (t.tunDisableRecoveredOnRetry
                        || 'TUN is off. The first core restart failed; it recovered on retry.');
                showNotification(
                    `${headline} [${errorText(error)}]`
                        + (recoveryError ? ` [${errorText(recoveryError)}]` : '')
                        + cleanupPart,
                    recoveryError ? 'error' : 'warning',
                );
            } else if (macLegacy && enable) {
                const message = String(error);
                await invoke(COMMANDS.SET_TUN_ENABLED, { enable: false }).catch(() => {});
                if (message.includes('root_start_failed')) {
                    await invoke(COMMANDS.DISABLE_CMD).catch(() => {});
                }
                try {
                    await restartCurrentCore();
                } catch (recoverErr) {
                    tunLogger.error('Core recovery without TUN failed', recoverErr);
                }
                // ⭐ 输密码回退的安全校验没通过(应用不在「应用程序」文件夹、随包内核或文件被改过)——
                //   不是「授权失败」,要说清楚并带上原因;办法是装系统组件。
                const refused = message.includes('tun_root_refused');
                showNotification(
                    refused
                        ? `${t.tunRootRefused || 'TUN was not started with the password fallback because a safety check failed. Install the system component, then turn TUN on again.'} [${errorText(message)}]`
                        : message.includes('canceled')
                            ? (t.tunAuthCanceled || 'Authorization canceled')
                            : message.includes('root_start_failed')
                                ? (t.tunStartFailed || 'TUN failed to start')
                                : (t.tunAuthFailed || 'Authorization failed'),
                    'error',
                );
            } else {
                // ⭐ Windows(sidecar / 服务)两个方向 + Linux 关闭。先确认手里还有核。
                const recoveryError = await ensureCoreAfterTunFailure(servicePostconditionFailed);
                // 文案按方向与平台选:关闭失败以前弹的是「开启 TUN 失败:请以管理员身份运行」,
                // Linux 上也会看到这句 Windows 专用的话。原始错误一并带上(打包版没有 devtools)。
                const headline = !enable
                    ? (t.tunDisableFailed || 'Turning TUN off failed — TUN stays on.')
                    : serviceMode
                        ? (t.serviceTunFailed || 'Service Mode could not start TUN. Check the app log for details.')
                        : isWindows
                            ? t.tunFailed
                            : (t.tunStartFailedPlain || 'TUN failed to start.');
                showNotification(
                    `${headline} [${errorText(error)}]`
                        + (recoveryError
                            ? ` ${t.tunRecoveryFailed || 'The core could not be restarted — you currently have no working core.'} [${errorText(recoveryError)}]`
                            : ''),
                    'error',
                );
            }

        } finally {
            appStore.set('isNetworkUpdating', false);
            invoke(COMMANDS.RELEASE_TUN_TOGGLE).catch(() => {});
        }
    };
}
