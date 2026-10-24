// @ts-check
/**
 * Config-content editor — a CodeMirror 6 code editor for a profile's raw YAML.
 *
 * Right-click a subscription card → 「编辑正文」opens this dialog: read the raw file via
 * READ_CONFIG_FILE, edit in CM6 (YAML mode + on-brand dark theme), validate with mihomo on save,
 * write via WRITE_CONFIG_FILE, and reload the core if the edited profile is the active one
 * (mirrors the Update action's reload path). Structure borrowed from CVR editor-viewer.tsx
 * (dialog + editor + onSave→close + dirty tracking + dispose-on-close), but with our dialog
 * primitive + CM6 instead of MUI + Monaco.
 *
 * @module ui/settings/config-editor
 */
import {
    EditorView, keymap, lineNumbers, highlightActiveLine, highlightActiveLineGutter, drawSelection,
    EditorState,
    defaultKeymap, history, historyKeymap, indentWithTab,
    syntaxHighlighting, indentUnit, bracketMatching, foldGutter, foldKeymap,
    closeBrackets, closeBracketsKeymap,
    yaml,
} from '@cm';
// 四期:外观(配色、编辑器外框)与「规则与分组」页的「源码」标签共用。
import { cmHighlight, cmTheme } from '../yaml-editor.js';
import { invoke } from '../../api.js';
import { applyUpdatedProfile } from '../lifecycle.js';
import { COMMANDS } from '@jiojiopaw/shared';
import { translations, t as i18nT } from '../../i18n.js';
import { appStore } from '../state.js';
import { showNotification } from '../notifications.js';
import { errorText, withDetail } from '../../utils/error-text.js';
import { validateConfig } from '../prism.js';
import * as dialog from '../overlay/dialog.js';
import { invalidateConfigsCache } from '../cache.js';

/** Config-name compare (ignore .yaml/.yml + case) — matches subscriptions.js normalizeConfigName. */
function normalizeName(/** @type {string} */ n) {
    return typeof n === 'string' ? n.toLowerCase().replace(/\.(ya?ml)$/i, '') : '';
}

/**
 * 保存编辑后的 profile 正文:校验 → 取盘上现状 → 写盘 → 当前配置则生效,**生效失败就写回原样**。
 *
 * ⛔ 写盘与生效以前是两步,生效失败时文件**不回滚** —— 盘上是新内容、运行中是旧配置,
 * 下次冷启动就用上了这份从没生效过的内容。抽成独立函数是为了让这条回滚有行为测试
 * (`config-editor-save.test.js`),编辑器弹窗只负责调用它、展示结果。
 *
 * @param {string} name profile 文件名
 * @param {string} next 编辑后的正文
 * @param {any} t 当前语言的翻译表
 * @returns {Promise<'saved'|'invalid'>} `invalid` = 校验未通过,什么都没写
 */
export async function saveProfileEdit(name, next, t) {
    // Validate with mihomo before writing — a bad config would crash / block the core.
    // If the validator is unavailable (throws), we cannot verify → proceed (advanced.js B5).
    let valid = true;
    try { valid = await validateConfig(next); } catch { valid = true; }
    if (!valid) return 'invalid';

    const previous = /** @type {string} */ (await invoke(COMMANDS.READ_CONFIG_FILE, { configPath: name }));
    // ⭐ 先读设置、再写盘。以前写完才读 —— 读设置失败时新内容已经在盘上,既没生效也没回滚。
    const settings = /** @type {any} */ (await invoke(COMMANDS.GET_SETTINGS));
    const isActive = normalizeName(settings?.last_config || 'config.yaml') === normalizeName(name);
    await invoke(COMMANDS.WRITE_CONFIG_FILE, { configPath: name, content: next });
    invalidateConfigsCache();

    // Active profile → reload the core so edits take effect (Update's reload path).
    if (isActive) {
        // 覆盖漏洞① —— 编辑器保存当前配置也是「内容变了」,
        // 与订阅更新同一形状,此前独立写了一遍冷重启。
        try {
            await applyUpdatedProfile(name);
        } catch (applyErr) {
            try {
                await invoke(COMMANDS.WRITE_CONFIG_FILE, { configPath: name, content: previous });
            } catch (restoreErr) {
                invalidateConfigsCache();
                // 回滚也失败 ⇒ 两个原因一起报(以前回滚的错误把「为什么没生效」盖掉了)。
                throw new Error(withDetail(
                    t.editContentRestoreFailed || '修改未能生效，恢复原内容也失败了',
                    `${errorText(applyErr)}; ${errorText(restoreErr)}`,
                ));
            }
            invalidateConfigsCache();
            // 以前 `${…}: ${String(applyErr)}` ⇒ 中文里半角冒号 + 「Error: 」前缀漏出来
            throw new Error(withDetail(t.editContentApplyRolledBack || '修改未能生效，已恢复为原内容', applyErr));
        }
    }
    return 'saved';
}

/**
 * Open the raw-content editor for a profile. No-op-safe: on read failure it notifies and returns
 * without opening an empty editor.
 * @param {{ name: string, kind?: string }} opts
 */
export async function openConfigEditor({ name, kind }) {
    const t = /** @type {any} */ (translations)[appStore.get('currentLang')] || {};

    let content = '';
    try {
        content = /** @type {string} */ (await invoke(COMMANDS.READ_CONFIG_FILE, { configPath: name }));
    } catch (err) {
        showNotification(withDetail(i18nT('editorReadFailed'), err), 'error');
        return;
    }

    // Holder object (not a bare `let`) so TS keeps the EditorView|null type across the dialog's
    // async/closure boundary — a bare local gets flow-narrowed to null after the initializer.
    /** @type {{ view: EditorView | null }} */
    const ed = { view: null };
    let dirty = false;
    const initial = content;

    await dialog.open({
        title: `${t.editContent || '编辑配置正文'} · ${name}`,
        size: 'xl',
        showClose: true,
        isDirty: () => dirty,  // intercept Esc/backdrop while there are unsaved edits
        body: (bodyEl) => {
            bodyEl.classList.add('flex', 'flex-col', 'gap-2');

            // URL subscriptions: raw edits are overwritten on the next Update — say so.
            if (kind === 'link') {
                const hint = document.createElement('div');
                hint.className = 'text-2xs text-[var(--color-amber-400)] bg-[var(--jiojiopaw-bg-muted)] rounded px-2 py-1.5';
                hint.textContent = t.editContentOverwriteHint || '注意:这是 URL 订阅,手动修改会在下次更新时被覆盖。';
                bodyEl.appendChild(hint);
            }

            const host = document.createElement('div');
            host.className = 'rounded-lg border border-[var(--jiojiopaw-border-subtle)] overflow-hidden';
            host.style.height = 'min(62vh, 560px)';
            bodyEl.appendChild(host);

            ed.view = new EditorView({
                parent: host,
                state: EditorState.create({
                    doc: content,
                    extensions: [
                        lineNumbers(), highlightActiveLine(), highlightActiveLineGutter(), drawSelection(),
                        history(), foldGutter(), bracketMatching(), closeBrackets(),
                        indentUnit.of('  '), EditorState.tabSize.of(2),
                        yaml(),
                        syntaxHighlighting(cmHighlight),
                        cmTheme,
                        keymap.of([...closeBracketsKeymap, ...defaultKeymap, ...historyKeymap, ...foldKeymap, indentWithTab]),
                        EditorView.updateListener.of((u) => {
                            if (u.docChanged) dirty = u.state.doc.toString() !== initial;
                        }),
                    ],
                }),
            });
            queueMicrotask(() => ed.view?.focus());
        },
        actions: [
            { label: t.cancel || '取消', variant: 'ghost', value: null },
            {
                label: t.save || '保存', variant: 'primary', closeOnClick: false,
                onClick: async (ctx) => {
                    if (!ed.view) { ctx.close(null); return; }
                    const next = ed.view.state.doc.toString();
                    if (next === initial) { ctx.close(null); return; }  // nothing changed
                    ctx.setBusy(true);
                    try {
                        if ((await saveProfileEdit(name, next, t)) === 'invalid') {
                            showNotification(t.editContentInvalid || '配置校验未通过,未保存', 'error');
                            ctx.setBusy(false);
                            return;
                        }
                        dirty = false;
                        showNotification(t.editContentSaved || '已保存', 'success');
                        ctx.close('saved');
                    } catch (err) {
                        showNotification(withDetail(i18nT('saveFailed'), err), 'error');
                        ctx.setBusy(false);
                    }
                },
            },
        ],
    });

    // Dispose the editor + its listeners on close (mirror CVR's editor.dispose()).
    ed.view?.destroy();
    ed.view = null;
}
