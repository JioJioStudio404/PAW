// esbuild bundle ENTRY for the vendored CodeMirror 6 editor.
//
// `pnpm run build:editor` bundles this into src/vendor/codemirror.esm.js (a single self-contained
// ESM), which is imported at runtime via the "@cm" import-map alias (index.html) — the same
// no-bundler + single-file-vendor pattern used for sortablejs. Keep the export surface minimal:
// only what src/ui/settings/config-editor.js composes.
export {
  EditorView,
  keymap,
  lineNumbers,
  highlightActiveLine,
  highlightActiveLineGutter,
  drawSelection,
} from '@codemirror/view';
export { EditorState, Compartment } from '@codemirror/state';
export { defaultKeymap, history, historyKeymap, indentWithTab } from '@codemirror/commands';
export {
  syntaxHighlighting,
  HighlightStyle,
  indentUnit,
  bracketMatching,
  foldGutter,
  foldKeymap,
} from '@codemirror/language';
export { closeBrackets, closeBracketsKeymap } from '@codemirror/autocomplete';
export { yaml } from '@codemirror/lang-yaml';
export { tags } from '@lezer/highlight';
