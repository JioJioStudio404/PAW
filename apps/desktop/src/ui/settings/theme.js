// @ts-check
/**
 * Theme management submodule for settings.
 *
 * Handles theme color selection, dark/light/auto mode switching,
 * opacity slider, and system theme media query listener.
 *
 * @module ui/settings/theme
 */

import { applyTheme } from '../theme.js';
import { Bus, Events } from '../events.js';
import { debounce } from '../../utils/debounce.js';
import { saveSetting } from '../settings-helpers.js';

/**
 * Initialize theme-related settings controls.
 *
 * @param {object} opts
 * @param {string|null} opts.savedThemeMode - The theme mode from backend settings ("light", "dark", "auto").
 * @param {number|null} opts.savedOpacity - The opacity value from backend settings (0-100).
 * @param {HTMLElement|null} opts.appMainContainer - The main app container element.
 * @param {NodeListOf<HTMLElement>} opts.themeCircles - All [data-theme] circle elements.
 * @param {HTMLInputElement|null} opts.opacitySlider - The opacity slider input.
 * @param {HTMLElement|null} opts.opacityValText - The opacity value display text.
 * @param {HTMLElement|null} opts.themeModeContainer - The theme mode toggle container.
 * @param {HTMLElement|null} opts.themeModeSlider - The theme mode slider indicator.
 * @param {HTMLElement[]} opts.themeModeButtons - The [data-theme-mode] button elements.
 * @param {() => Promise<unknown>} opts.save - Callback to persist settings to backend (retained as no-op; result unused).
 */
export function initThemeSettings({
    savedThemeMode,
    savedOpacity,
    appMainContainer,
    themeCircles,
    opacitySlider,
    opacityValText,
    themeModeContainer,
    themeModeSlider,
    themeModeButtons,
    save,
}) {
    // ---- Theme color handling ----
    /**
     * @param {string} themeStr
     */
    const applyColorTheme = (themeStr) => {
        applyTheme(themeStr);
    };

    // ---- Theme mode handling ----
    /**
     * @param {boolean} isDark
     */
    const applyDarkMode = (isDark) => {
        if (isDark) {
            document.documentElement.classList.add('dark');
        } else {
            document.documentElement.classList.remove('dark');
        }
        if (appMainContainer) appMainContainer.style.backgroundColor = '';
    };

    // Appearance presets (the "auto" mode was removed). "pink" = light base +
    // brand-pink accent, echoing the white+pink logo.
    /** @type {string[]} */
    const themeModeMap = ['light', 'dark', 'pink'];
    /** 用户选的主题(皮肤开启时仍记着,关闭皮肤时回到它)。 */
    let activeThemeMode = 'dark';

    /**
     * @param {string} mode
     * @returns {boolean}
     */
    const resolveThemeModeToDark = (mode) => mode === 'dark';

    /**
     * @param {string} mode
     */
    const updateThemeModeUI = (mode) => {
        const idx = themeModeMap.indexOf(mode);
        if (themeModeSlider && idx !== -1) {
            themeModeSlider.style.transform = `translateX(${idx * 100}%)`;
        }
        themeModeButtons.forEach((btn, btnIdx) => {
            if (btnIdx === idx) {
                // Active segment: white knockout text over the blue accent slider.
                btn.classList.add('text-white');
                btn.classList.remove('text-[var(--text-secondary)]', 'text-[var(--text-primary)]', 'hover:text-[var(--text-primary)]');
            } else {
                btn.classList.remove('text-white', 'text-[var(--text-primary)]');
                btn.classList.add('text-[var(--text-secondary)]', 'hover:text-[var(--text-primary)]');
            }
        });
    };

    /**
     * @param {string} mode
     * @param {boolean} [persist=true]
     */
    async function setThemeMode(mode, persist = true) {
        if (!themeModeMap.includes(mode)) return;
        activeThemeMode = mode;
        updateThemeModeUI(mode);
        // 皮肤开启时由皮肤主题决定配色 —— 只记下用户的主题,关闭皮肤时再套上。
        if (document.documentElement.classList.contains('skin')) {
            if (persist) await saveSetting('theme_mode', mode);
            return;
        }
        applyDarkMode(resolveThemeModeToDark(mode));
        // Accent is a facet of the preset: pink → brand pink, light/dark → blue.
        if (mode === 'pink') {
            applyColorTheme('pink');
        } else {
            applyColorTheme('blue');
        }
        Bus.emit(Events.THEME_MODE_CHANGED, mode);
        if (persist) {
            localStorage.removeItem('darkMode');
            await saveSetting('theme_mode', mode);
        }
    }

    // Apply theme mode synchronously from settings (no flicker)
    // Migrate legacy localStorage keys if theme_mode not set
    let effectiveThemeMode = savedThemeMode && themeModeMap.includes(savedThemeMode) ? savedThemeMode : null;
    if (!effectiveThemeMode) {
        // First check localStorage.themeMode (used by older versions)
        const legacyThemeMode = localStorage.getItem('themeMode');
        if (legacyThemeMode !== null && themeModeMap.includes(legacyThemeMode)) {
            effectiveThemeMode = legacyThemeMode;
            saveSetting('theme_mode', effectiveThemeMode).catch(() => {});
            localStorage.removeItem('themeMode');
        } else {
            // Then check localStorage.darkMode (even older versions)
            const legacyDarkMode = localStorage.getItem('darkMode');
            if (legacyDarkMode !== null) {
                effectiveThemeMode = legacyDarkMode === 'true' ? 'dark' : 'light';
                saveSetting('theme_mode', effectiveThemeMode).catch(() => {});
                localStorage.removeItem('darkMode');
            } else {
                effectiveThemeMode = 'dark';
            }
        }
    }
    setThemeMode(effectiveThemeMode, false);

    if (!themeModeContainer?.dataset.bound) {
        if (themeModeContainer) themeModeContainer.dataset.bound = '1';
        themeModeButtons.forEach((btn) => {
            /** @type {HTMLElement} */ (btn).onclick = () => {
                const mode = btn.getAttribute('data-theme-mode');
                if (!mode) return;
                // 皮肤开启时主题选择器置灰(原因写在容器的 title 上)。
                if (document.documentElement.classList.contains('skin')) return;
                setThemeMode(mode, true);
            };
        });
    }

    // Accent is now driven by the appearance preset in setThemeMode() (pink → brand
    // pink, light/dark → blue). `themeCircles` and `save` are retained as no-ops for API
    // compatibility (the custom-colour input was dropped: its element never existed).
    void themeCircles; void save;

    // ---- Opacity slider (with debounce) ----
    // Use synchronously passed value to avoid UI flicker
    const rawOpacity = savedOpacity != null ? Number(savedOpacity) : 100;
    const opacityVal = Number.isFinite(rawOpacity) ? String(Math.min(100, Math.max(0, rawOpacity))) : '100';
    document.documentElement.style.setProperty('--app-opacity', String(Number(opacityVal) / 100));
    if (opacitySlider) {
        opacitySlider.value = opacityVal;
        if (opacityValText) opacityValText.textContent = `${opacityVal}%`;

        const debouncedOpacity = debounce(/** @param {string} val */ (val) => {
            document.documentElement.style.setProperty('--app-opacity', String(Number(val) / 100));
            saveSetting('app_opacity', Number(val));
        }, 50);

        opacitySlider.addEventListener('input', (e) => {
            const target = /** @type {HTMLInputElement} */ (e.target);
            const val = target.value;
            if (opacityValText) opacityValText.textContent = `${val}%`;
            debouncedOpacity(val);
        });
    }

    // Return helpers needed by restore defaults
    return {
        setThemeMode,
        applyColorTheme,
        /** 用户选的主题(皮肤开启时关闭皮肤要回到它)。 */
        getThemeMode: () => activeThemeMode,
    };
}
