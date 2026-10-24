// Compile-time types for SortableJS. At runtime the index.html import map remaps "sortablejs"
// to ./vendor/sortable.esm.js; jsconfig `paths` remaps it here for tsc so type-checking uses
// this shim instead of walking into the minified node_modules bundle (which is untyped and
// would spew implicit-any). Minimal surface — enough for the drag-sort wiring in subscriptions.js.
export interface SortableOptions {
  [key: string]: unknown;
}
export default class Sortable {
  constructor(el: HTMLElement, options?: SortableOptions);
  destroy(): void;
  option(name: string, value?: unknown): unknown;
  static create(el: HTMLElement, options?: SortableOptions): Sortable;
}
