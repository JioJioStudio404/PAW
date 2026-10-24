// @ts-check
/**
 * CodeMirror 6 的 YAML 编辑器外观(配色映射到设计令牌、透明底)与工厂函数。
 * 配置正文编辑弹窗(`ui/settings/config-editor.js`)与「规则与分组」页的「源码」标签(四期)共用。
 * 只依赖 `@cm`(随包的 CodeMirror),不碰后端。
 * @module ui/yaml-editor
 */
import {
    EditorView, keymap, lineNumbers, highlightActiveLine, highlightActiveLineGutter, drawSelection,
    EditorState,
    defaultKeymap, history, historyKeymap, indentWithTab,
    syntaxHighlighting, HighlightStyle, indentUnit, bracketMatching, foldGutter, foldKeymap,
    closeBrackets, closeBracketsKeymap,
    yaml,
    tags,
} from '@cm';

/** Syntax colors — CM6 HighlightStyle mapped to our design tokens (on-brand vs a canned CM theme). */
export const cmHighlight = HighlightStyle.define([
    { tag: tags.keyword, color: 'var(--color-accent)' },
    { tag: [tags.string, tags.special(tags.string)], color: 'var(--color-emerald-400)' },
    { tag: tags.number, color: 'var(--color-amber-400)' },
    { tag: [tags.comment, tags.lineComment, tags.blockComment], color: 'var(--text-tertiary)', fontStyle: 'italic' },
    { tag: [tags.propertyName, tags.definition(tags.propertyName)], color: 'var(--color-sky-400)' },
    { tag: [tags.bool, tags.null, tags.atom], color: 'var(--color-rose-400)' },
    { tag: [tags.punctuation, tags.separator], color: 'var(--text-muted)' },
]);

/** Editor chrome — transparent surface over the dialog body, our token colors, dark scheme. */
export const cmTheme = EditorView.theme({
    '&': { color: 'var(--text-secondary)', backgroundColor: 'transparent', fontSize: '12px', height: '100%' },
    '.cm-content': { fontFamily: 'ui-monospace, SFMono-Regular, Menlo, Consolas, monospace', caretColor: 'var(--color-accent)' },
    '.cm-scroller': { overflow: 'auto', lineHeight: '1.6' },
    '&.cm-focused': { outline: 'none' },
    '.cm-gutters': { backgroundColor: 'transparent', color: 'var(--text-tertiary)', border: 'none' },
    '.cm-activeLine': { backgroundColor: 'color-mix(in srgb, var(--jiojiopaw-bg-muted) 55%, transparent)' },
    '.cm-activeLineGutter': { backgroundColor: 'transparent', color: 'var(--text-secondary)' },
    '.cm-cursor, .cm-dropCursor': { borderLeftColor: 'var(--color-accent)' },
    '.cm-selectionBackground, &.cm-focused .cm-selectionBackground': { backgroundColor: 'color-mix(in srgb, var(--color-accent) 22%, transparent)' },
}, { dark: true });

/**
 * ⭐ 四期 · 同一套外观的 YAML 编辑器,给「规则与分组」页的「源码」标签用(与本弹窗同一套扩展)。
 * 返回 `{ getText, destroy }`;`onChange(text)` 在每次改动后调用。
 * @param {HTMLElement} parent @param {string} doc @param {(text: string) => void} onChange
 */
export function createYamlEditor(parent, doc, onChange) {
    const view = new EditorView({
        parent,
        state: EditorState.create({
            doc,
            extensions: [
                lineNumbers(), highlightActiveLine(), highlightActiveLineGutter(), drawSelection(),
                history(), foldGutter(), bracketMatching(), closeBrackets(),
                indentUnit.of('  '), EditorState.tabSize.of(2),
                yaml(),
                syntaxHighlighting(cmHighlight),
                cmTheme,
                keymap.of([...closeBracketsKeymap, ...defaultKeymap, ...historyKeymap, ...foldKeymap, indentWithTab]),
                EditorView.updateListener.of((u) => {
                    if (u.docChanged) onChange(u.state.doc.toString());
                }),
            ],
        }),
    });
    return { getText: () => view.state.doc.toString(), destroy: () => view.destroy() };
}
