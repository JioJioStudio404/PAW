// @ts-check
/**
 * 平台判定 · **唯一真相**
 *
 * ## 它为什么存在
 *
 * 2026-08-18 之前,「当前是哪个平台」这件事在前端有 **6 个文件 8 处 4 套写法**:
 *
 * | 位置 | 写法 |
 * |:--|:--|
 * | `index.html` | `/mac/i.test(navigator.platform)` |
 * | `ui/global-shortcut.js` | `navigator.platform.toLowerCase().includes('mac')` |
 * | `ui/settings.js` ×3 | `navigator.userAgent.includes('Windows')` |
 * | `ui/tray.js` | `navigator.userAgent.toLowerCase().includes('windows')` |
 * | `ui/tun.js` | mac 看 `platform`、linux 看 `userAgent`,而 **`isWindows = !isMac && !isLinux`** |
 *
 * ⛔⛔ 最后一处是**反推**,而它是 macOS 上最危险的形状:
 * 只要 `navigator.platform` 有一次没说出 "mac",一台 Mac 就会被判成 **Windows**,于是
 * `tun.js` 会去 `invoke(SERVICE.STATUS)` 探一个**不存在的 Windows 服务**、走管理员预检,
 * 失败后弹一句「需要管理员权限,或安装服务模式」—— 在 Mac 上完全是误导。
 *
 * 而 `navigator.platform` **是已废弃 API**(MDN deprecated),WebKit 有把它冻结/收窄的历史。
 * ⇒ 这不是「理论上」,是「哪天 WKWebView 收窄一次就发生」。
 *
 * ⭐ 而且这个形状**在增殖**:2026-08-11 记的是 4 处,一周后实测 8 处。
 * 没有单一真相的地方会自己长出新的副本。
 *
 * ## 真相从哪来
 *
 * **Rust 侧用 `std::env::consts::OS` 注入 `window.__JJP_OS__`**(`lib.rs` 的
 * `platform_bridge()` 插件)。这是能拿到的最权威的值 —— 它是**编译期常量**,
 * 不是运行时对 UA 字符串的猜测。
 *
 * ⚠ 为什么用插件的 `js_init_script` 而不是 `WebviewWindowBuilder::initialization_script`:
 * 主窗口有**两条创建路径** —— `tauri.conf.json` 建的那一个,和 `recreate_main_window`
 * (轻量模式销毁后重建)。逐窗口挂脚本必须两处都改,**漏一处就静默失效**;
 * 插件级注入自动覆盖所有 webview。
 *
 * ⚠ 为什么不用 `invoke` 拿:`index.html` 的内联脚本在**解析期**就要用它来加
 * `is-macos` 类(否则 macOS 会闪一下错误的窗口按钮),而 `invoke` 是异步的。
 * 注入的全局在**任何页面脚本之前**就已存在。
 *
 * ## ⚠ 回退路径的边界
 *
 * 只有在 `__JJP_OS__` 缺失时才走 UA 回退 —— 实际只发生在 **vitest / 浏览器里裸开页面**。
 * 回退**同样是正判**:三个平台各自匹配,匹配不上返回 `'unknown'`,
 * 而 `'unknown'` 会让 `isWindows()` / `isMac()` / `isLinux()` **全部为 false**。
 *
 * ⭐ 这是刻意选的失败方向:宁可三个平台专属分支都不走,也不要像旧的反推那样
 * **把一台 Mac 判成 Windows**。
 */

// ⚠ logger.js 零 import,不会与本模块形成循环依赖 —— 本模块被 tun/tray/settings/
// global-shortcut 早期引用,任何重依赖都可能绕回来。
import { uiLogger } from '../utils/logger.js';

/** @typedef {'windows'|'macos'|'linux'|'unknown'} PlatformOS */

/** 只在首次解析失败时喊一次,避免刷屏。 */
let warned = false;

/**
 * 当前平台。**全前端唯一的判定入口** —— 任何地方都不得再自己读 `navigator.*`。
 * @returns {PlatformOS}
 */
export function platformOS() {
    const injected = typeof window !== 'undefined'
        ? /** @type {unknown} */ (/** @type {any} */ (window).__JJP_OS__)
        : undefined;
    if (injected === 'windows' || injected === 'macos' || injected === 'linux') return injected;

    // ── 回退:仅 vitest / 裸浏览器。同样用正判,不用反推。 ──────────────
    const ua = (typeof navigator !== 'undefined' && navigator.userAgent) ? navigator.userAgent : '';
    if (/windows|win32|win64/i.test(ua)) return 'windows';
    if (/mac os x|macintosh|darwin/i.test(ua)) return 'macos';
    if (/linux|x11/i.test(ua)) return 'linux';

    if (!warned) {
        warned = true;
        // ⚠ 不静默 —— 走到这里意味着注入没生效,平台专属分支会**全部不走**。
        uiLogger.error('[platform] 无法判定平台:window.__JJP_OS__ 缺失且 UA 无法识别 ⇒ 所有平台专属分支将不生效');
    }
    return 'unknown';
}

/** @returns {boolean} */
export function isWindows() { return platformOS() === 'windows'; }

/** @returns {boolean} */
export function isMac() { return platformOS() === 'macos'; }

/** @returns {boolean} */
export function isLinux() { return platformOS() === 'linux'; }
