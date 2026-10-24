// @ts-check
/**
 * ⭐ 系统设置「当前版本」一行的在线更新状态 —— 纯函数,一处定义。
 *
 * 「界面一直预留了的,直接使用即可;只提示用户,不要弹窗之类的,和其他在线更新一样,
 * 使用绿色脉冲文字提示用户。」⇒ 与内核 / GeoIP 两行同一套:方括号里是状态词,右侧圆点 +「立即更新」,
 * 点与按钮的可点性由 `updateRowState` 给(这里只把阶段翻成它的输入)。
 *
 * | 阶段 | 方括号 | 圆点 / 按钮 |
 * |:--|:--|:--|
 * | idle(还没查;打开「内核与更新」子页时立即查)| 应用版本 1.24.0 | 灰 · 可点(点了就查) |
 * | checking | … · 检查中... | 中性 · 不可点 |
 * | latest | … · 已最新 | 灰 · 不可点(已是最新) |
 * | available | … · 新版本 1.24.1 | **绿色脉冲** · 可点(点了就下载安装) |
 * | downloading | … · 正在下载 37% | 中性 · 不可点 |
 * | installing | … · 正在安装 | 中性 · 不可点 |
 * | failed / downloadFailed | … · 检查失败 / 下载失败 | 中性 · 可点(重试) |
 * | 不带在线更新的平台 | … · 暂不支持应用内更新 | 不显示 |
 */

/** 后端下载进度事件(`app_update::EVT_PROGRESS`)。 */
export const EVT_APP_UPDATE_PROGRESS = 'app-update-progress';
/** 启动后多久第一次检查。 */
export const CHECK_DELAY_MS = 60 * 1000;
/** 之后多久再查一次。 */
export const CHECK_INTERVAL_MS = 24 * 60 * 60 * 1000;

/**
 * @typedef {'idle'|'checking'|'latest'|'available'|'downloading'|'installing'|'failed'|'downloadFailed'} AppUpdatePhase
 * @typedef {{ phase: AppUpdatePhase, latest?: string|null, percent?: number|null }} AppUpdateState
 */

/** 正在进行的阶段(这时不再发起检查)。 @param {AppUpdatePhase} phase */
export const isBusy = (phase) => phase === 'checking' || phase === 'downloading' || phase === 'installing';

/**
 * 方括号里的几段(由调用方用「 · 」连起来)。
 * @param {{ version: string, supported: boolean, state: AppUpdateState }} input
 * @param {Record<string, string|undefined>} texts
 * @returns {string[]}
 */
export function appVersionParts({ version, supported, state }, texts) {
    const head = `${texts.appVersion || 'App'} ${version || '-'}`;
    if (!supported) return [head, texts.statusClientUpdateUnavailable || 'In-app updates are not available'];
    switch (state.phase) {
        case 'checking': return [head, texts.checking || 'Checking...'];
        case 'latest': return [head, texts.statusUpToDate || 'Up to date'];
        case 'available':
            return [head, (texts.statusAppNewVersion || 'New version {version}').replace('{version}', String(state.latest || ''))];
        case 'downloading':
            return [head, (texts.statusAppDownloading || 'Downloading {progress}%').replace('{progress}', String(state.percent ?? 0))];
        case 'installing': return [head, texts.statusAppInstalling || 'Installing'];
        case 'failed': return [head, texts.statusCheckFailed || 'Check failed'];
        case 'downloadFailed': return [head, texts.statusAppDownloadFailed || 'Download failed'];
        default: return [head];
    }
}

/**
 * 翻成 `updateRowState` 的输入(圆点颜色 / 脉冲 / 按钮可点性)。
 * @param {AppUpdateState} state
 * @returns {import('./update-action-state.js').UpdateRowInput}
 */
export function appUpdateRowInput(state) {
    return {
        checking: isBusy(state.phase),
        failed: state.phase === 'failed' || state.phase === 'downloadFailed',
        unchecked: state.phase === 'idle',
        hasUpdate: state.phase === 'available',
    };
}

/**
 * 进度百分比(总大小未知 ⇒ null)。
 * @param {unknown} downloaded @param {unknown} total
 */
export function downloadPercent(downloaded, total) {
    const done = Number(downloaded);
    const all = Number(total);
    if (!Number.isFinite(done) || !Number.isFinite(all) || all <= 0) return null;
    return Math.max(0, Math.min(100, Math.floor((done * 100) / all)));
}
