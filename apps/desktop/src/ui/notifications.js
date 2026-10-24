// @ts-check
/**
 * Notification, Modal, and Confirm Modal UI components.
 * Extracted from ui.js for modularity.
 */

import { markdownToHtml } from '../utils/markdown.js';
import { sanitizeHtml } from '../utils/sanitize.js';
import { translations } from '../i18n.js';
import { appStore } from './state.js';
import * as dialog from './overlay/dialog.js';
import { addAppMessage } from '../modules/backend-events.js';

/**
 * 消息投递入口(历史 API 名保留)。
 *
 * **安静 UI(doc 30)**:不再弹出右下角浮动 toast —— 消息静默进入「应用日志」
 * (可搜、留 500 条历史);`error`/`warning` 额外点亮导航栏「运行日志」红点。
 * 成功的即时确认交给 UI 状态(开关态/选中态/列表变化)。签名不变 → ~285 调用点零改。
 *
 * 注:表单校验类错误应改用内联 `.dialog-field-error`(见 doc 30 §3.3),按站点增量迁移;
 * 未迁的暂经此入日志(功能不缺,只是不如内联即时)。
 *
 * @param {string} message
 * @param {'info'|'success'|'warning'|'error'} [type]
 * @param {string|null} [title]
 */
export function showNotification(message, type = 'info', title = null) {
    addAppMessage(type, message, title);
}

/**
 * 单行输入弹窗(历史 API 名保留)。转发到 `dialog.prompt` 新原语:返回输入值,取消为 `null`。
 * 旧自定义内容型(`#modal-bg` 宿主 + `customHtml`/`onReady`)已随各页直迁 `dialog.open` 退休,
 * 全部 11 处调用点均为输入型,故仅保留转发。
 * @param {string} title
 * @param {string} [placeholder]
 * @param {string} [defaultValue]
 * @returns {Promise<string|null>}
 */
export function showModal(title, placeholder = '', defaultValue = '') {
    const _t = /** @type {any} */ (translations)[appStore.get('currentLang')] || {};
    return dialog.prompt({ title, placeholder, defaultValue, confirmLabel: _t.confirm || 'OK', cancelLabel: _t.cancel || 'Cancel' });
}

/**
 * Show a confirmation modal dialog.
 *
 * P1-①(弹窗迁移):**薄封装 → `dialog.confirm` 新原语**。签名/返回值(`Promise<boolean>`)
 * 与旧实现一致,11 个调用点零改。较旧 `#modal-bg` 实现的收益:①获单实例队列(旧实现
 * **无 `_modalOpen` 防重入**,会叠层——P0)②焦点陷阱/滚动锁/进出动画/门禁样式统一。
 * 透传 i18n `confirm`/`cancel` 文案(原语默认英文)。破坏性确认的 `danger` 升级留待 P2 逐页。
 * @param {string} title
 * @param {string} message
 * @returns {Promise<boolean>}
 */
export function showConfirmModal(title, message = '') {
    const t = /** @type {any} */ (translations)[appStore.get('currentLang')] || {};
    return dialog.confirm({
        title,
        message,
        confirmLabel: t.confirm || 'Confirm',
        cancelLabel: t.cancel || 'Cancel',
    });
}

// ---------------------------------------------------------------------------
// Update notes modal (renders Markdown release notes)
// ---------------------------------------------------------------------------

/**
 * Show a modal with rendered Markdown release notes and confirm/cancel buttons.
 * Content is scrollable.
 * @param {string} title - Modal title
 * @param {string} releaseNotesMd - Raw Markdown release notes
 * @returns {Promise<boolean>} true if user confirmed
 */
export function showUpdateNotesModal(title, releaseNotesMd) {
    // P1-③(弹窗迁移):直接重写为 dialog.open + actions —— 去掉旧实现对 #modal-confirm 的 id 反向
    // 耦合(那是自定义型 showModal 唯一按 id 抓宿主按钮的调用,故不走通用 shim),并少一个自定义型
    // showModal 调用。Markdown 经 sanitizeHtml 消毒后注入可滚动 body,Update/Cancel 走原语按钮。
    const t = /** @type {any} */ (translations)[appStore.get('currentLang')] || {};
    const html = sanitizeHtml(markdownToHtml(releaseNotesMd || ''));
    return dialog.open({
        title,
        size: 'lg',
        body: (/** @type {HTMLElement} */ bodyEl) => {
            bodyEl.classList.add('space-y-1');
            // eslint-disable-next-line no-unsanitized/property -- releaseNotes 已由上方 sanitizeHtml 消毒
            bodyEl.innerHTML = html;
        },
        actions: [
            { label: t.cancel || 'Cancel', variant: 'ghost', value: false },
            { label: t.update || 'Update', variant: 'primary', value: true },
        ],
    }).then((/** @type {any} */ v) => v === true);
}
