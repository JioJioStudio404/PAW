import { beforeEach, describe, expect, it } from 'vitest';
import { initCustomDropdown } from './dropdown.js';

describe('initCustomDropdown', () => {
    beforeEach(() => {
        document.body.innerHTML = `
            <div id="wrap">
                <button id="trigger"><span id="label"></span></button>
                <div id="menu">
                    <button data-value="" data-label="Auto">自动</button>
                    <button data-value="strict" data-label="Strict">Strict</button>
                </div>
                <select id="select">
                    <option value="">Auto</option>
                    <option value="strict">Strict</option>
                </select>
            </div>
        `;
    });

    it('uses translated visible option text for the trigger label', () => {
        const dropdown = initCustomDropdown({
            wrapId: 'wrap',
            triggerId: 'trigger',
            menuId: 'menu',
            labelId: 'label',
            selectId: 'select',
        });
        expect(document.getElementById('label')?.textContent).toBe('自动');
        dropdown?.setValue('strict');
        expect(document.getElementById('label')?.textContent).toBe('Strict');
        dropdown?.dispose();
    });
});