// @ts-check
/**
 * 内核更新「部分成功」时给用户看的话。
 *
 * 后端 `CoreUpdateResult.warning` 是写给运行日志的英文细节(含安装器退出码、底层错误),以前原样弹给用户,
 * macOS 上还写着「UAC」。这里按 `serviceOutcome` 分成四类说法,授权方式按平台措辞。
 *
 * @param {{ serviceOutcome?: string }|null|undefined} result
 * @param {Record<string, string>} t   当前语言的翻译表
 * @param {'windows'|'macos'} platform
 * @returns {string}
 */
export function coreUpdatePartialMessage(result, t, platform) {
    const auth = platform === 'macos'
        ? (t.authPromptMacos || 'the administrator password prompt')
        : (t.authPromptWindows || 'the administrator prompt (UAC)');
    switch (result?.serviceOutcome) {
        case 'cancelled':
            return (t.coreUpdatePartialCancelled
                || 'Core updated, but the system component was not reinstalled ({auth} was cancelled). TUN through the system component still runs the previous core — reinstall the component from the System tab when convenient.')
                .replace('{auth}', auth);
        case 'preflight_failed':
            return t.coreUpdatePartialPreflight
                || 'Core updated, but reinstalling the system component could not start; the existing component was left unchanged and still runs the previous core.';
        case 'runtime_restore_failed':
            return t.coreUpdatePartialRuntime
                || 'Core and system component updated, but the previous running state could not be restored. Check that TUN and the proxy are as you expect.';
        default:
            // removal_uncertain / after_removal_failed / install_failed / compatibility_failed:都要用户重装系统组件。
            return t.coreUpdatePartialInstall
                || 'Core updated, but reinstalling the system component failed. Reinstall it from the System tab before using TUN.';
    }
}
