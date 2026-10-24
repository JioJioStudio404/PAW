// 日志设置 / 导出弹窗 —— 从 settings.js 抽出的独立模块。
//
// 为什么单独成一个模块,而不是留在 settings.js 里让 logs.js import 它:
// settings.js 是个几千行的大模块,logs.js 直接 import 它会把整块拉进日志页的加载路径,
// 而这两个弹窗和「设置页」已经没有关系了 —— 触发它们的两个按钮现在长在运行日志页的
// 工具栏上(属于某个功能的设置,跟着那个功能走)。
//
// 入口从 `getElementById` 改为**接收元素**:日志页的工具栏是 `logs.js` 运行时渲染的,
// 模块加载时那两个按钮还不存在。由调用方在渲染完之后把元素传进来,顺带也让这个模块
// 不再依赖任何具体的 DOM id。

import { translations } from '../../i18n.js';
import { debounce } from '../../utils/debounce.js';
import { settingsLogger } from '../../utils/logger.js';
import { showNotification } from '../notifications.js';
import * as dialog from '../overlay/dialog.js';
import { appStore } from '../state.js';
import { initCustomDropdown } from '../dropdown.js';
import { invoke } from '../../api.js';
import { withDetail } from '../../utils/error-text.js';

/**
 * ⭐ 数字输入框的取值:超出范围的改成最近的边界(以前 0 存成默认值 3、输入框里还是 0),
 * 不是数字 ⇒ 用上一次存下的值。
 * @param {string} raw @param {number} min @param {number} max @param {number} fallback
 */
export function clampLogNumber(raw, min, max, fallback) {
    const n = parseInt(String(raw ?? ''), 10);
    if (Number.isNaN(n)) return fallback;
    return Math.min(max, Math.max(min, n));
}

/**
 * 用户在原生保存框里点「取消」时后端回的**稳定记号**(不是给人看的文案)。
 * 对端:`src-tauri/src/core/config_manager.rs` 的 `EXPORT_CANCELLED`。只比对,从不展示。
 */
const EXPORT_CANCELLED = 'cancelled';

/** @param {HTMLElement|null} settingsBtn 齿轮按钮 @param {HTMLElement|null} exportBtn 导出按钮 */
export function initLogSettingsModal(settingsBtn, exportBtn) {

    /** @type {() => Record<string, any>} */
    const getT = () => /** @type {any} */ (translations)[appStore.get('currentLang')] ?? {};

    // --- Settings Modal (gear icon) ---
    // P2:直迁 dialog.open —— tab/开关/数值表单移入 body,Done 走 footer action(无内嵌下拉,dialog 内安全)。
    // 抽成具名函数(不再是匿名监听器):导出前置拦截里的「打开日志设置」要能直接调它。
    async function openLogSettingsDialog() {
        const t = getT();
        const logAppEnabled = appStore.get('logAppEnabled') || false;
        const logCoreEnabled = appStore.get('logCoreEnabled') || false;
        const retentionDays = appStore.get('logRetentionDays') ?? 3;
        const maxFileMb = appStore.get('logMaxFileMb') ?? 50;

        await dialog.open({
            title: t.logSettings || 'Log Settings',
            size: 'md',
            body: (bodyEl) => {
                bodyEl.classList.add('space-y-4');
                // eslint-disable-next-line no-unsanitized/property -- i18n 键 + 静态标记
                bodyEl.innerHTML = `

                <!-- Tab switcher —— 两个独立 chip,复用运行日志页的 .log-tab-btn(未选=muted 填充,
                     选中=.active 实心强调色)。
                     (注:本段注释在模板字符串里,不能出现反引号,会截断字面量。)
                     旧写法两处坏:① 选中底色走 Tailwind 任意值工具类指向「--jiojiopaw-bg-card」,
                     而这个 token 全仓无定义 → 声明在计算值阶段失效 → 透明;② 就算定义了也压不住 —— 工具类生成在
                     @layer utilities 里,.log-tab-btn 的 background 是未分层规则,未分层永远赢过分层。
                     于是两个 tab 与外层轨道同为 muted、gap 也是 muted,整条连成一块。这里直接去掉共享
                     轨道(和运行日志页一致),用 .active 切换。 -->
                <div class="flex gap-2">
                    <button id="log-settings-tab-app" class="log-tab-btn active flex-1 text-2xs py-1.5 rounded-md transition-colors">${t.logAppTab || 'App Logs'}</button>
                    <button id="log-settings-tab-core" class="log-tab-btn flex-1 text-2xs py-1.5 rounded-md transition-colors">${t.logCoreTab || 'Core Logs'}</button>
                </div>

                <!-- 单面板:两个 tab 共用同一套控件,只有「持久化 X 日志」这一行的文案 + 绑定值随 tab 变。
                     保留天数 / 单文件大小上限本来就是全局一份(后端只有 log_retention_days /
                     log_max_file_mb),旧写法每个 tab 各渲染一份再用 input 事件互相同步,既冗余,
                     又制造了切换跳动:space-y-4 只给 :not(:last-child) 加下边距,所以 App 面板恒带
                     16px 尾距、Core 面板(last-child)恒为 0,而 display:none 不改变谁是 :last-child,
                     .dialog-body 又是 overflow:auto 的 BFC(尾距计入高度)→ 两个 tab 差 16px,
                     弹窗被 .dialog-backdrop 垂直居中,高度一变整体就位移一半。单面板后高度恒定。 -->
                <div class="space-y-3">
                    <div class="flex items-center justify-between">
                        <span id="log-persist-label" class="text-xs text-[var(--text-primary)]">${t.logAppEnabled || 'Persist App Logs'}</span>
                        <label class="ios-switch">
                            <input type="checkbox" id="log-persist-toggle" ${logAppEnabled ? 'checked' : ''}>
                            <span class="switch-slider"></span>
                        </label>
                    </div>
                    <div class="grid grid-cols-2 gap-3">
                        <div class="flex flex-col gap-1">
                            <label class="text-2xs text-[var(--text-muted)] font-normal">${t.logRetentionDays || 'Retention Days'}</label>
                            <div class="flex items-center gap-1">
                                <input id="log-retention-days" type="number" min="1" max="30" value="${retentionDays}" class="input-mono text-xs w-full">
                                <span class="text-2xs text-[var(--text-muted)]">${t.logDaysUnit || 'days'}</span>
                            </div>
                        </div>
                        <div class="flex flex-col gap-1">
                            <label class="text-2xs text-[var(--text-muted)] font-normal">${t.logMaxFileMb || 'Max File Size'}</label>
                            <div class="flex items-center gap-1">
                                <input id="log-max-file-mb" type="number" min="1" max="500" value="${maxFileMb}" class="input-mono text-xs w-full">
                                <span class="text-2xs text-[var(--text-muted)]">${t.logMbUnit || 'MB'}</span>
                            </div>
                        </div>
                    </div>
                </div>

                `;

                // Tab switching —— 两个 tab 的差异只有「持久化开关」这一项,面板本身不换。
                const tabApp = /** @type {HTMLElement} */ (bodyEl.querySelector('#log-settings-tab-app'));
                const tabCore = /** @type {HTMLElement} */ (bodyEl.querySelector('#log-settings-tab-core'));
                const persistLabel = /** @type {HTMLElement} */ (bodyEl.querySelector('#log-persist-label'));
                const persistToggle = /** @type {HTMLInputElement} */ (bodyEl.querySelector('#log-persist-toggle'));

                /** 两类日志各自的持久化开关值(面板只渲染当前 tab 的那一个)。 */
                const persisted = { app: logAppEnabled, core: logCoreEnabled };
                let activeKind = /** @type {'app'|'core'} */ ('app');

                const activateTab = (/** @type {'app'|'core'} */ kind) => {
                    activeKind = kind;
                    tabApp.classList.toggle('active', kind === 'app');
                    tabCore.classList.toggle('active', kind === 'core');
                    persistLabel.textContent = kind === 'app'
                        ? (t.logAppEnabled || 'Persist App Logs')
                        : (t.logCoreEnabled || 'Persist Core Logs');
                    persistToggle.checked = persisted[kind];
                };
                activateTab('app');
                tabApp.onclick = () => activateTab('app');
                tabCore.onclick = () => activateTab('core');

                const retentionInput = /** @type {HTMLInputElement} */ (bodyEl.querySelector('#log-retention-days'));
                const maxFileInput = /** @type {HTMLInputElement} */ (bodyEl.querySelector('#log-max-file-mb'));

                retentionInput?.addEventListener('input', () => saveSettings());
                maxFileInput?.addEventListener('input', () => saveSettings());
                // 输入框清空了:打字时先不动(还在输),离开输入框时才补回上一次存下的值
                const commitEmpty = () => {
                    if (retentionInput && retentionInput.value.trim() === '') retentionInput.value = String(saved.retention);
                    if (maxFileInput && maxFileInput.value.trim() === '') maxFileInput.value = String(saved.maxMb);
                };
                retentionInput?.addEventListener('change', commitEmpty);
                maxFileInput?.addEventListener('change', commitEmpty);

                persistToggle?.addEventListener('change', () => {
                    persisted[activeKind] = persistToggle.checked;
                    appStore.set(activeKind === 'app' ? 'logAppEnabled' : 'logCoreEnabled', persistToggle.checked);
                    saveSettings();
                });

                /** 上一次真正存下的值(保存失败时退回这里)。 */
                const saved = { app: logAppEnabled, core: logCoreEnabled, retention: retentionDays, maxMb: maxFileMb };

                // Save settings via patch_settings
                const saveSettings = debounce(async () => {
                    if (retentionInput?.value.trim() === '' || maxFileInput?.value.trim() === '') return;
                    // ⭐ 超出范围的当场改正显示(输入框里就是实际存下的数)
                    const retention = clampLogNumber(retentionInput?.value, 1, 30, saved.retention);
                    const maxMb = clampLogNumber(maxFileInput?.value, 1, 500, saved.maxMb);
                    if (retentionInput && retentionInput.value !== String(retention)) retentionInput.value = String(retention);
                    if (maxFileInput && maxFileInput.value !== String(maxMb)) maxFileInput.value = String(maxMb);
                    try {
                        await invoke('patch_settings', {
                            patch: {
                                log_app_enabled: persisted.app,
                                log_core_enabled: persisted.core,
                                log_retention_days: retention,
                                log_max_file_mb: maxMb,
                            }
                        });
                        Object.assign(saved, { app: persisted.app, core: persisted.core, retention, maxMb });
                        appStore.set('logRetentionDays', retention);
                        appStore.set('logMaxFileMb', maxMb);
                    } catch (err) {
                        // ⭐ 保存失败要说出来,控件退回上一次存下的值(以前开关已显示成改过的样子)
                        settingsLogger.error('[log-settings] Failed to save:', err);
                        showNotification(withDetail(t.logSettingsSaveFailed || 'Log settings were not saved', err), 'error');
                        persisted.app = saved.app;
                        persisted.core = saved.core;
                        appStore.set('logAppEnabled', saved.app);
                        appStore.set('logCoreEnabled', saved.core);
                        persistToggle.checked = persisted[activeKind];
                        if (retentionInput) retentionInput.value = String(saved.retention);
                        if (maxFileInput) maxFileInput.value = String(saved.maxMb);
                    }
                }, 500);
            },
            actions: [{ label: t.done || 'Done', variant: 'ghost', value: null }],
        });
    }
    settingsBtn?.addEventListener('click', () => { void openLogSettingsDialog(); });

    // --- Export Modal (export button) ---
    // P2:直迁 dialog.open —— 内容移入 body;级别下拉复用 initCustomDropdown(会 portal 到 backdrop,
    // 不被 .dialog-surface{overflow:hidden} 裁剪),关窗后 dispose。导出按钮不关窗(可连续导出),Done 关。
    async function openLogExportDialog() {
        const t = getT();
        const formatDate = (/** @type {Date} */ date) => {
            const yyyy = date.getFullYear();
            const mm = String(date.getMonth() + 1).padStart(2, '0');
            const dd = String(date.getDate()).padStart(2, '0');
            return `${yyyy}-${mm}-${dd}`;
        };
        const today = formatDate(new Date());
        const threeDaysAgoDate = new Date();
        threeDaysAgoDate.setDate(threeDaysAgoDate.getDate() - 3);
        const threeDaysAgo = formatDate(threeDaysAgoDate);

        let disposeDropdown = () => {};
        // 失败原因跨出 body 回调:见下方 `failure` 的说明 —— 报错窗要等本窗关闭后才能弹。
        let failure = /** @type {string|null} */ (null);
        await dialog.open({
            title: t.logExportTitle || 'Export Logs',
            size: 'lg',
            body: (bodyEl, ctx) => {
                bodyEl.classList.add('space-y-4');
                // eslint-disable-next-line no-unsanitized/property -- i18n 键 + 静态标记
                bodyEl.innerHTML = `

                <div class="grid grid-cols-2 gap-2">
                    <div class="flex flex-col gap-1">
                        <label class="text-2xs text-[var(--text-muted)]">${t.logExportFrom || 'From'}</label>
                        <input id="log-export-from" type="date" value="${threeDaysAgo}" class="input-mono text-xs">
                    </div>
                    <div class="flex flex-col gap-1">
                        <label class="text-2xs text-[var(--text-muted)]">${t.logExportTo || 'To'}</label>
                        <input id="log-export-to" type="date" value="${today}" class="input-mono text-xs">
                    </div>
                </div>

                <div class="flex flex-col gap-1">
                    <label class="text-2xs text-[var(--text-muted)]">${t.logExportLevel || 'Severity Level'}</label>
                    <div id="log-level-wrap" class="relative w-full">
                        <button id="log-level-trigger" type="button" class="select-common w-full flex items-center justify-between">
                            <span id="log-level-label">INFO</span>
                            <svg class="dropdown-arrow w-3.5 h-3.5 text-[var(--text-muted)] transition-transform duration-200" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
                                <path d="m6 9 6 6 6-6"></path>
                            </svg>
                        </button>
                        <div id="log-level-menu" class="hidden absolute left-0 right-0 top-[calc(100%+8px)] w-full rounded-lg border border-[var(--jiojiopaw-border-default)] bg-[var(--jiojiopaw-bg-elevated)] shadow-2xl z-[var(--z-dropdown)]">
                            <div class="menu-scroll">
                                <button type="button" data-value="fatal" class="w-full text-left px-3 py-2 rounded-[var(--radius-dropdown-option)] text-xs text-[var(--text-secondary)] hover:bg-[var(--jiojiopaw-bg-muted)] transition-colors">FATAL</button>
                                <button type="button" data-value="error" class="w-full text-left px-3 py-2 rounded-[var(--radius-dropdown-option)] text-xs text-[var(--text-secondary)] hover:bg-[var(--jiojiopaw-bg-muted)] transition-colors">ERROR</button>
                                <button type="button" data-value="warn" class="w-full text-left px-3 py-2 rounded-[var(--radius-dropdown-option)] text-xs text-[var(--text-secondary)] hover:bg-[var(--jiojiopaw-bg-muted)] transition-colors">WARN</button>
                                <button type="button" data-value="info" class="w-full text-left px-3 py-2 rounded-[var(--radius-dropdown-option)] text-xs text-[var(--text-secondary)] hover:bg-[var(--jiojiopaw-bg-muted)] transition-colors">INFO</button>
                                <button type="button" data-value="debug" class="w-full text-left px-3 py-2 rounded-[var(--radius-dropdown-option)] text-xs text-[var(--text-secondary)] hover:bg-[var(--jiojiopaw-bg-muted)] transition-colors">DEBUG</button>
                                <button type="button" data-value="trace" class="w-full text-left px-3 py-2 rounded-[var(--radius-dropdown-option)] text-xs text-[var(--text-secondary)] hover:bg-[var(--jiojiopaw-bg-muted)] transition-colors">TRACE</button>
                            </div>
                        </div>
                        <select id="log-export-level" class="hidden">
                            <option value="fatal">FATAL</option>
                            <option value="error">ERROR</option>
                            <option value="warn">WARN</option>
                            <option value="info" selected>INFO</option>
                            <option value="debug">DEBUG</option>
                            <option value="trace">TRACE</option>
                        </select>
                    </div>
                </div>

                <div class="flex flex-col gap-2">
                    <button id="log-export-app" class="btn-ghost w-full">${t.logExportApp || 'Export App Logs'}</button>
                    <button id="log-export-core" class="btn-ghost w-full">${t.logExportCore || 'Export Core Logs'}</button>
                    <button id="log-export-all" class="btn-ghost w-full">${t.logExportAll || 'Export All'}</button>
                </div>
                <button id="log-open-folder" class="btn-ghost w-full">${t.logOpenFolder || 'Open Log Folder'}</button>
                `;

                const exportBtns = /** @type {HTMLButtonElement[]} */ (
                    Array.from(bodyEl.querySelectorAll('#log-export-app, #log-export-core, #log-export-all, #log-open-folder'))
                );
                let busy = false;
                /** @param {boolean} on */
                const setBusy = (on) => { busy = on; exportBtns.forEach((b) => { b.disabled = on; }); };

                const doExport = (/** @type {string} */ logType) => {
                    if (busy) return;   // 导出期间会弹原生保存框,连点会叠出多个
                    const from = /** @type {HTMLInputElement} */ (bodyEl.querySelector('#log-export-from'))?.value || threeDaysAgo;
                    const to = /** @type {HTMLInputElement} */ (bodyEl.querySelector('#log-export-to'))?.value || today;
                    const level = /** @type {HTMLSelectElement} */ (bodyEl.querySelector('#log-export-level'))?.value || null;
                    (async () => {
                        setBusy(true);
                        showNotification(t.logExporting || 'Exporting logs...');
                        try {
                            const path = await invoke('export_logs', {
                                logType,
                                fromDate: from,
                                toDate: to,
                                level: level || null,
                            });
                            // 成功不弹任何东西:原生保存框本身就是确认,路径还是用户自己选的。
                            settingsLogger.info(`[log-settings] Exported to: ${path}`);
                            showNotification(t.logExportSuccess || 'Export completed', 'success');
                        } catch (err) {
                            const msg = String(err ?? '');
                            settingsLogger.error('[log-settings] Export failed:', err);
                            // 用户自己在保存框里点了取消 —— 那不是错误,静默收场。
                            // `EXPORT_CANCELLED` 是后端回的稳定记号(config_manager.rs),只比对不展示。
                            if (msg === EXPORT_CANCELLED) return;
                            showNotification(msg, 'error');
                            failure = msg;
                            ctx.close();
                        } finally {
                            setBusy(false);
                        }
                    })();
                };
                bodyEl.querySelector('#log-export-app')?.addEventListener('click', () => doExport('app'));
                bodyEl.querySelector('#log-export-core')?.addEventListener('click', () => doExport('core'));
                bodyEl.querySelector('#log-export-all')?.addEventListener('click', () => doExport('all'));
                bodyEl.querySelector('#log-open-folder')?.addEventListener('click', async () => {
                    if (busy) return;
                    setBusy(true);
                    try {
                        // 后端会 create_dir_all,所以「目录还不存在」也能正常打开(空文件夹)。
                        // 成功无需提示:资源管理器窗口本身就是反馈。
                        await invoke('open_log_folder');
                    } catch (err) {
                        settingsLogger.error('[log-settings] Failed to open folder:', err);
                        showNotification(String(err ?? ''), 'error');
                        failure = String(err ?? '');
                        ctx.close();
                    } finally {
                        setBusy(false);
                    }
                });

                // 级别下拉:initCustomDropdown 会 portal 到 backdrop,不被 surface 裁剪;rAF 待入 DOM 后 init。
                requestAnimationFrame(() => {
                    const dd = initCustomDropdown({ wrapId: 'log-level-wrap', triggerId: 'log-level-trigger', menuId: 'log-level-menu', labelId: 'log-level-label', selectId: 'log-export-level' });
                    if (dd) disposeDropdown = () => dd.dispose();
                });
            },
            actions: [{ label: t.done || 'Done', variant: 'ghost', value: null }],
        });
        disposeDropdown();

        // 失败原因在这里才弹:`dialog.js:42` 是单实例队列 —— 在导出窗还开着时调 `open`,
        // 新窗会排在它关闭之后才出现(等于「点完过一会儿才蹦出来」)。所以先 `ctx.close()`
        // 关掉导出窗、待其 resolve,再弹独立提示窗。后端错误文案是英文的,标题用本地化标签、
        // 细节原样透出 —— 比猜着映射成中文更不容易骗人。
        if (failure) {
            await dialog.open({
                title: t.logExportFailed || 'Export failed',
                description: failure,
                size: 'sm',
                actions: [{ label: t.done || 'Done', variant: 'primary', value: null }],
            });
        }
    }

    // 导出入口的**前置闸**:磁盘上一个日志文件都没有时,不去开那个注定用不了的弹窗,
    // 直接说清楚原因、并给一条去开持久化的路。
    //
    // ⚠ 判据是「有没有文件」而**不是**「持久化开关开没开」,两者不等价:
    //   · 曾经开过再关掉 ⇒ 老日志仍在,按开关拦会误伤一个本来能用的场景;
    //   · 刚打开开关 ⇒ 目录已建但 `.log` 要等第一次写入才出现,按开关放行会白放。
    // 探测本身失败(极少)时**不拦** —— 闸门坏了不该顺手把功能也关掉,让导出流程自己去报错。
    async function openLogExportGuarded() {
        const t = getT();
        let count = -1;
        try {
            count = Number(await invoke('count_log_files')) || 0;
        } catch (err) {
            settingsLogger.error('[log-settings] count_log_files failed:', err);
        }
        if (count === 0) {
            const goToSettings = await dialog.confirm({
                title: t.logExportNoLogsTitle || 'No logs to export',
                message: t.logExportNoLogsBody || 'Log persistence is off, so no log files have been written yet. Turn it on first — only logs produced after that can be exported.',
                confirmLabel: t.logOpenLogSettings || 'Open log settings',
                cancelLabel: t.cancel || 'Cancel',
            });
            if (goToSettings) await openLogSettingsDialog();
            return;
        }
        await openLogExportDialog();
    }
    exportBtn?.addEventListener('click', () => { void openLogExportGuarded(); });
}
