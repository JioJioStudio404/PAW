// Compile-time types for the vendored CM6 bundle. At runtime the "@cm" import-map alias resolves
// to ./vendor/codemirror.esm.js (the esbuild bundle); jsconfig `paths` maps "@cm" here so tsc uses
// the real @codemirror types (full typing for the editor code) instead of walking into the minified
// bundle. Mirror the export surface of codemirror.entry.js exactly.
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
