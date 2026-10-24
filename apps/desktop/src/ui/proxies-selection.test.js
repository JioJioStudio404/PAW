import { describe, it, expect, beforeEach } from 'vitest';
import { setActiveNode } from './proxies.js';

// ═══════════════════════════════════════════════════════════════════════════════
//  per-group selection (Docs/客户端/32)
//
//  The proxy accordion shows several groups at once and EACH group has its own
//  current node. Selecting a member must therefore clear only its own group's
//  previous pick — never another group's, and never nothing at all.
//
//  The original implementation kept one module-level "active card" pointer, re-synced
//  after every render with an unscoped `container.querySelector('[data-selected="1"]')`.
//  `querySelector` returns the FIRST match, so the pointer always landed on whichever
//  group came first in the DOM. Switching in group B then cleared group A's highlight
//  and left B's old pick alone → two selected cards in B, none in A.
// ═══════════════════════════════════════════════════════════════════════════════

const SELECTED_CLASSES = ['card-selected', 'bg-white/10'];
const HOVER_CLASS = 'hover:bg-[var(--jiojiopaw-bg-muted)]';

/**
 * Build one `.pg-leaves` grid with the given members, mirroring the real DOM shape
 * (`.proxy-wrapper[data-name][data-selected] > card`).
 * @param {string} group
 * @param {Array<{name: string, selected: boolean}>} members
 */
function buildGroup(group, members) {
    const section = document.createElement('div');
    section.className = 'pg-section';
    section.dataset.group = group;
    const body = document.createElement('div');
    body.className = 'pg-body';
    const grid = document.createElement('div');
    grid.className = 'pg-leaves';

    members.forEach(({ name, selected }) => {
        const wrapper = document.createElement('div');
        wrapper.className = 'w-full proxy-wrapper';
        wrapper.dataset.name = name;
        wrapper.dataset.selected = selected ? '1' : '0';
        wrapper.setAttribute('aria-selected', selected ? 'true' : 'false');

        const card = document.createElement('div');
        card.className = 'glass-card';
        card.dataset.selected = selected ? '1' : '0';
        if (selected) SELECTED_CLASSES.forEach((c) => card.classList.add(c));
        else card.classList.add(HOVER_CLASS);

        wrapper.appendChild(card);
        grid.appendChild(wrapper);
    });

    body.appendChild(grid);
    section.appendChild(body);
    return section;
}

/** @param {string} group @param {string} name */
const cardOf = (group, name) => /** @type {HTMLElement} */ (
    document.querySelector(`.pg-section[data-group="${group}"] .proxy-wrapper[data-name="${name}"] > *`)
);
/** @param {string} group @param {string} name */
const wrapperOf = (group, name) => /** @type {HTMLElement} */ (
    document.querySelector(`.pg-section[data-group="${group}"] .proxy-wrapper[data-name="${name}"]`)
);
/** @param {string} group */
const selectedNamesIn = (group) => Array.from(
    document.querySelectorAll(`.pg-section[data-group="${group}"] .proxy-wrapper[data-selected="1"]`),
).map((el) => /** @type {HTMLElement} */ (el).dataset.name);

describe('setActiveNode — per-group selection', () => {
    beforeEach(() => {
        const list = document.createElement('div');
        list.id = 'proxies-list';
        // Group A comes FIRST in the DOM — the position that used to capture the
        // global pointer and get clobbered from anywhere.
        list.appendChild(buildGroup('A', [
            { name: 'a1', selected: true },
            { name: 'a2', selected: false },
        ]));
        list.appendChild(buildGroup('B', [
            { name: 'b1', selected: true },
            { name: 'b2', selected: false },
        ]));
        document.body.replaceChildren(list);
    });

    it('leaves the OTHER group\'s selection untouched', () => {
        setActiveNode(cardOf('B', 'b2'));

        // The regression: group A used to lose its highlight entirely.
        expect(selectedNamesIn('A')).toEqual(['a1']);
        expect(cardOf('A', 'a1').classList.contains('card-selected')).toBe(true);
    });

    it('clears the previous pick inside its own group — exactly one stays selected', () => {
        setActiveNode(cardOf('B', 'b2'));

        // The reported symptom: two blue boxes in the group that was clicked.
        expect(selectedNamesIn('B')).toEqual(['b2']);
        expect(cardOf('B', 'b1').classList.contains('card-selected')).toBe(false);
        expect(cardOf('B', 'b2').classList.contains('card-selected')).toBe(true);
    });

    it('restores the hover affordance on the deselected card and removes it from the new one', () => {
        setActiveNode(cardOf('B', 'b2'));

        expect(cardOf('B', 'b1').classList.contains(HOVER_CLASS)).toBe(true);
        expect(cardOf('B', 'b2').classList.contains(HOVER_CLASS)).toBe(false);
    });

    it('keeps wrapper dataset and aria-selected in step on both cards', () => {
        setActiveNode(cardOf('B', 'b2'));

        expect(wrapperOf('B', 'b1').dataset.selected).toBe('0');
        expect(wrapperOf('B', 'b1').getAttribute('aria-selected')).toBe('false');
        expect(wrapperOf('B', 'b2').dataset.selected).toBe('1');
        expect(wrapperOf('B', 'b2').getAttribute('aria-selected')).toBe('true');
        // The card layer carries data-selected too and must not go stale — a bare
        // `[data-selected="1"]` selector matches cards as well as wrappers.
        expect(cardOf('B', 'b1').dataset.selected).toBe('0');
        expect(cardOf('B', 'b2').dataset.selected).toBe('1');
    });

    it('is idempotent — re-selecting the current node leaves exactly one selection', () => {
        setActiveNode(cardOf('B', 'b2'));
        setActiveNode(cardOf('B', 'b2'));

        expect(selectedNamesIn('B')).toEqual(['b2']);
        expect(selectedNamesIn('A')).toEqual(['a1']);
    });

    it('works in the first group too (not just later ones)', () => {
        setActiveNode(cardOf('A', 'a2'));

        expect(selectedNamesIn('A')).toEqual(['a2']);
        expect(selectedNamesIn('B')).toEqual(['b1']);
    });
});
