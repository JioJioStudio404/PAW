// @ts-check
/**
 * ⭐ 端口弹窗显示**生效值**,而且**全部预设好**。
 *
 * 新装时设置里的端口都是空(`null`),由应用默认生效(`core_process.rs` `enforce_control_plane`):
 * 混合端口 7890(`DEFAULT_MIXED_PORT`)、独立 SOCKS5 端口 7891(`DEFAULT_SOCKS_PORT`,
 * `effective_socks_port`)。以前弹窗两格都空、7890 / 7891 只是灰色占位 —— 看起来像没设置;
 * 而且「空 = 0 = 关闭」,什么都不改直接点确定会报「至少启用一个端口」。
 *
 * 二次定(10-06):「干脆全部预设好,对初级用户友好,高级用户可以自己手动改」⇒
 * SOCKS5 也有应用默认,不再是「未启用」。填 0 / 清空仍是关闭。
 *
 * 不往设置里写数:没改过 = 用应用默认。
 * @module ui/settings/port-defaults
 */

/** 应用默认的混合端口 —— 与 Rust `core_process.rs` 的 `DEFAULT_MIXED_PORT` 同一个值(测试核对)。 */
export const APP_DEFAULT_MIXED_PORT = 7890;
/** 应用默认的 SOCKS5 端口 —— 与 Rust `core_process.rs` 的 `DEFAULT_SOCKS_PORT` 同一个值(测试核对)。 */
export const APP_DEFAULT_SOCKS_PORT = 7891;

/**
 * 端口弹窗两个输入框的初始值。
 *
 * - 混合端口:设置有值用设置值(含 0 = 用户关掉了),否则应用默认;
 * - SOCKS5:设了正数显示它;设了 0 留空(占位「未启用」);没设过 = 应用默认 —— 但它与生效的
 *   混合端口或设置里的 HTTP 端口撞了就留空(与 Rust `effective_socks_port` 同一条规则:那时内核不监听它)。
 * @param {any} settings `get_settings` 的结果
 * @returns {{ mixed: string, socks: string }}
 */
export function portDialogInitialValues(settings) {
    const mixed = settings?.mixed_port ?? APP_DEFAULT_MIXED_PORT;
    const socks = settings?.socks_port;
    let socksShown = '';
    if (typeof socks === 'number') {
        socksShown = socks > 0 ? String(socks) : '';
    } else if (mixed !== APP_DEFAULT_SOCKS_PORT && settings?.http_port !== APP_DEFAULT_SOCKS_PORT) {
        socksShown = String(APP_DEFAULT_SOCKS_PORT);
    }
    return { mixed: String(mixed), socks: socksShown };
}
