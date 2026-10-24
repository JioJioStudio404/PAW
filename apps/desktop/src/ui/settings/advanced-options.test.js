import { beforeEach, describe, expect, it } from 'vitest';
import { applyAdvancedOptionsVisibility, buildTunStackPatch } from './advanced-options.js';

describe('buildTunStackPatch', () => {
    it('keeps TUN enabled while changing the stack', () => {
        expect(buildTunStackPatch('mixed')).toEqual({
            tun: { enable: true, stack: 'mixed' },
        });
    });

    it('rejects unsupported stack values', () => {
        expect(() => buildTunStackPatch('lwip')).toThrow(/Unsupported TUN stack/);
    });
});

describe('applyAdvancedOptionsVisibility', () => {
    beforeEach(() => {
        document.body.innerHTML = `
            <div id="advanced-row" data-advanced-setting class="hidden" aria-hidden="true">
                <input id="advanced-value" value="keep-me">
            </div>
            <div id="tun-row" data-advanced-setting data-requires-tun class="hidden" aria-hidden="true"></div>
            <div id="normal-row"></div>
        `;
    });

    it('reveals and hides marked elements without changing their values', () => {
        const row = document.getElementById('advanced-row');
        const input = /** @type {HTMLInputElement} */ (document.getElementById('advanced-value'));

        expect(applyAdvancedOptionsVisibility(true, document, { tunEnabled: true })).toBe(2);
        expect(row?.classList.contains('hidden')).toBe(false);
        expect(row?.hasAttribute('aria-hidden')).toBe(false);
        expect(input.value).toBe('keep-me');

        applyAdvancedOptionsVisibility(false, document, { tunEnabled: true });
        expect(row?.classList.contains('hidden')).toBe(true);
        expect(row?.getAttribute('aria-hidden')).toBe('true');
        expect(input.value).toBe('keep-me');
    });

    it('leaves unmarked settings untouched', () => {
        const normal = document.getElementById('normal-row');
        applyAdvancedOptionsVisibility(false);
        expect(normal?.classList.contains('hidden')).toBe(false);
        expect(normal?.hasAttribute('aria-hidden')).toBe(false);
    });

    it('keeps TUN-dependent advanced settings hidden until TUN is enabled', () => {
        const tunRow = document.getElementById('tun-row');
        applyAdvancedOptionsVisibility(true, document, { tunEnabled: false });
        expect(tunRow?.classList.contains('hidden')).toBe(true);
        expect(tunRow?.getAttribute('aria-hidden')).toBe('true');

        applyAdvancedOptionsVisibility(true, document, { tunEnabled: true });
        expect(tunRow?.classList.contains('hidden')).toBe(false);
        expect(tunRow?.hasAttribute('aria-hidden')).toBe(false);
    });
});