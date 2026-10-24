// @ts-check
/**
 * ⭐ 选节点界面的共用部件(当初的约定,这次落地)。
 *
 * 链式代理(单选:点一行即选中)与组合订阅(多选:勾选 + 右栏列出已选)用同一套外观 —— 来源类型标签、
 * 项目统一的下拉外壳(配 `initCustomDropdown`)、搜索框、节点行的文字部分。这里**只管长什么样**;
 * 取数、选择与过期判断各自保留(链式代理那一套经过多轮修复,不动)。
 *
 * ⭐ 第 3 / 4 条:**认国家**与**国家筛选条**也放在这里,两处共用 ——
 * 以前组合订阅只看节点名、链式代理先看名字再按服务器查,同一个节点在两处国旗不同。
 *
 * ⭐ 4 个选节点列表(分组规则、组合订阅、链式代理、IP 优选前置节点)
 * 一起改 —— 节点行只有一行名字(服务器 / 协议进悬停提示)、行间细线(`styles.css` `.np-row + .np-row`)、
 * 搜索平时收成放大镜({@link searchToggleHtml})、国家筛选只占一行(放不下的国家计入「其他」)。
 * @module ui/node-picker
 */
import { GEOIP } from '@jiojiopaw/shared';
import { invoke } from '../api.js';
import { t } from '../i18n.js';
import { countryCodeFromName, flagUrl } from '../utils/region.js';

/** @param {any} s */
export function escapeHtml(s) {
    return String(s).replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c] || c));
}

const ICON_SEARCH = '<svg class="w-4 h-4 shrink-0" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="11" cy="11" r="8"/><path d="m21 21-4.3-4.3"/></svg>';

/**
 * 来源类型标签(「订阅」「节点库」…)。配 {@link paintPickerTabs} 标出当前那个。
 * @param {string} id @param {string} label
 */
export function pickerTabHtml(id, label) {
    return `<button type="button" data-cat="${escapeHtml(id)}" class="np-cat px-3 py-1.5 rounded-md text-sm text-[var(--text-muted)] hover:text-[var(--text-primary)] transition">${escapeHtml(label)}</button>`;
}

/** 标出当前的来源类型标签。 @param {ParentNode} root @param {string} cat */
export function paintPickerTabs(root, cat) {
    root.querySelectorAll('.np-cat').forEach((b) => {
        const on = /** @type {HTMLElement} */ (b).dataset.cat === cat;
        b.classList.toggle('bg-[var(--jiojiopaw-bg-muted)]', on);
        b.classList.toggle('text-[var(--text-primary)]', on);
    });
}

/** One styled dropdown option (mirrors the app-wide `.dropdown-option` markup used with initCustomDropdown). @param {string} value @param {string} label */
export function dropdownOption(value, label) {
    return `<button type="button" data-value="${escapeHtml(value)}" data-label="${escapeHtml(label)}" class="dropdown-option w-full text-left px-3 py-2 rounded-[var(--radius-dropdown-option)] text-xs text-[var(--text-secondary)] hover:bg-[var(--jiojiopaw-bg-muted)] transition-colors">${escapeHtml(label)}</button>`;
}

/**
 * A custom-dropdown shell (trigger + portal menu + hidden mirror <select>) matching the project's
 * dropdown system. `initCustomDropdown` wires it up by these ids: `${baseId}-wrap` / `-trigger` /
 * `-menu` / `-label` / `${baseId}` (the select).
 * @param {string} baseId @param {string} menuItems pre-built .dropdown-option HTML @param {string} selectOpts pre-built <option> HTML @param {boolean} hidden
 */
export function dropdownShell(baseId, menuItems, selectOpts, hidden) {
    return `<div id="${baseId}-wrap" class="relative shrink-0${hidden ? ' hidden' : ''}">
        <button id="${baseId}-trigger" type="button" class="select-common w-full flex items-center justify-between text-xs py-1.5">
            <span id="${baseId}-label" class="truncate min-w-0"></span>
            <svg class="w-3.5 h-3.5 shrink-0 text-[var(--text-muted)] transition-transform duration-200 dropdown-arrow" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m6 9 6 6 6-6"/></svg>
        </button>
        <div id="${baseId}-menu" class="hidden absolute left-0 right-0 top-[calc(100%+6px)] rounded-lg border border-[var(--jiojiopaw-border-default)] bg-[var(--jiojiopaw-bg-elevated)] shadow-2xl z-[var(--z-dropdown)]">
            <div class="menu-scroll max-h-56">${menuItems}</div>
        </div>
        <select id="${baseId}" class="hidden">${selectOpts}</select>
    </div>`;
}

/**
 * ⭐ 可展开的搜索:与连接详情 / 运行日志页同一个组件(`styles.css` `.conn-search`)——
 * 平时是放大镜;点开展开成输入框;有搜索词时保持展开;失去焦点且为空时收回。放在来源 / 目标下拉框右侧。
 * 外层 id = `${inputId}-wrap`。配 {@link bindSearchToggle}(Esc 清空并收起)。
 * @param {string} inputId @param {string} placeholder
 */
export function searchToggleHtml(inputId, placeholder) {
    return `<div id="${inputId}-wrap" class="conn-search relative flex items-center shrink-0">
            <span class="absolute inset-y-0 left-0 pl-2.5 flex items-center text-[var(--text-secondary)] pointer-events-none">${ICON_SEARCH}</span>
            <input id="${inputId}" type="text" class="conn-search-input" placeholder="${escapeHtml(placeholder)}" aria-label="${escapeHtml(placeholder)}" />
        </div>`;
}

/**
 * Esc:清空、收起,并按清空后的内容重新筛选(派发 `input`)。弹窗里的 Esc 先由弹窗的焦点陷阱接走(关弹窗),
 * 与弹窗里其它输入框一致。
 * @param {HTMLInputElement} input
 */
export function bindSearchToggle(input) {
    input.addEventListener('keydown', (e) => {
        if (e.key !== 'Escape') return;
        e.preventDefault();
        if (input.value) {
            input.value = '';
            input.dispatchEvent(new Event('input'));
        }
        input.blur();
    });
}

/**
 * ⭐ 节点行的文字部分:**只有一行**名称;服务器 / 协议等放进悬停提示(统一提示框读 `title`)。
 * 同一份里节点名唯一(内核要求),国旗 + 名字足以区分;一屏能多显示约一倍。
 * @param {string} name @param {string} [sub] 悬停提示(如「服务器:端口 · 协议」)
 */
export function nodeTextHtml(name, sub = '') {
    return `<span class="np-name block text-sm text-[var(--text-primary)] truncate min-w-0"${sub ? ` title="${escapeHtml(sub)}"` : ''}>${escapeHtml(name)}</span>`;
}

/** 列表空 / 读取中 / 失败时的一行说明。 @param {string} text */
export function pickerNoteHtml(text) {
    return `<div class="text-xs text-[var(--text-muted)] py-4 text-center">${escapeHtml(text)}</div>`;
}

/** 按服务器查到的国家(两个选择框共用一份缓存;`null` = 查过、查不到)。 @type {Map<string, string|null>} */
const serverCountry = new Map();

/**
 * ⭐ 一个节点的国家:先看名字,认不出按服务器所在地查(结果缓存)。
 * @param {string} name @param {string} server @returns {Promise<string|null>}
 */
export async function nodeCountry(name, server) {
    const byName = countryCodeFromName(name);
    if (byName) return byName;
    if (!server) return null;
    if (serverCountry.has(server)) return serverCountry.get(server) ?? null;
    let code = null;
    try { code = /** @type {string|null} */ (await invoke(GEOIP.COUNTRY, { server })); } catch { code = null; }
    serverCountry.set(server, code || null);
    return code || null;
}

/** 不等查询:名字认得出、或服务器已经查过的,马上给;否则 `null`。 @param {string} name @param {string} server */
export function nodeCountryNow(name, server) {
    return countryCodeFromName(name) || (server ? serverCountry.get(server) ?? null : null);
}

/** 筛选条按钮的样式(与组合订阅原来的按钮一致)。 */
export const CHIP = 'px-2.5 py-1 rounded-md text-xs border border-[var(--jiojiopaw-border-strong)] text-[var(--text-secondary)] hover:text-[var(--text-primary)] transition-colors';
export const CHIP_ON = 'bg-[var(--jiojiopaw-bg-muted)] text-[var(--text-primary)]';

/**
 * @typedef {{ name?: string, server?: string }} CountryNode
 * @typedef {{ setNodes: (nodes: CountryNode[], keep?: string) => void, matches: (node: CountryNode) => boolean,
 *             codeOf: (node: CountryNode) => string|null, readonly value: string }} CountryFilter
 */

/**
 * ⭐ 第 3 / 4 条 · 国家筛选条:「全部 / 数量排前几的国家 / 其他」,一次只选一个;**只筛选,不勾选**。
 * 「其他」= 认不出国家的,以及不在显示出来的按钮里的国家。按服务器查国家是异步的,查完后数量与列表自动刷新。
 *
 * ⭐ **只占一行** —— 按节点数从多到少排,一行放不下的国家不显示、不滚动、不换行,
 * 它们的节点计入「其他」;容器宽度变了(窗口缩放)重新计算。没有布局时(隐藏、测试环境)不裁。
 * @param {HTMLElement} root 放按钮的容器(没有可筛的国家时整条隐藏)
 * @param {{ onChange: () => void, maxCountries?: number }} opts `maxCountries` = 最多排几个国家(再按宽度裁)
 * @returns {CountryFilter}
 */
export function createCountryFilter(root, { onChange, maxCountries = 12 }) {
    /** @type {CountryNode[]} */
    let nodes = [];
    let selected = 'all';
    /** 按数量排好的国家(最多 `maxCountries` 个)。 @type {string[]} */
    let ranked = [];
    /** 一行放得下的个数(`ranked` 的前几个)。 */
    let shown = 0;
    /** @type {Map<string, number>} */
    let counts = new Map();
    let generation = 0;
    /** @param {CountryNode} n */
    const codeOf = (n) => nodeCountryNow(n.name || '', n.server || '');
    const top = () => ranked.slice(0, shown);
    const otherCount = () => nodes.length - top().reduce((sum, code) => sum + (counts.get(code) || 0), 0);

    root.classList.remove('flex-wrap');
    root.classList.add('flex', 'flex-nowrap', 'overflow-hidden', 'min-w-0');

    /** 按钮的选中样式跟着 `selected` 走(不重建按钮)。 */
    const paintPressed = () => {
        root.querySelectorAll('[data-country-filter]').forEach((node) => {
            const b = /** @type {HTMLElement} */ (node);
            const on = b.dataset.countryFilter === selected;
            for (const cls of CHIP_ON.split(' ')) b.classList.toggle(cls, on);
            b.setAttribute('aria-pressed', String(on));
        });
    };

    /** 「其他」按钮(一个都不归它时不在条上)。 @type {HTMLButtonElement|null} */
    let otherChip = null;
    /** 「其他」的数字与去留。 */
    const paintOther = () => {
        if (!otherChip) return;
        const n = otherCount();
        otherChip.textContent = `${t('pickerCountryOther')} ${n}`;
        if (n > 0 && !otherChip.isConnected) root.appendChild(otherChip);
        else if (n === 0 && otherChip.isConnected) otherChip.remove();
    };

    /**
     * 一行放不下 ⇒ 从数量最少的国家开始藏(计入「其他」)。选中的国家被藏 ⇒ 回到「全部」。
     * @returns {boolean} 选中项变了
     */
    const fit = () => {
        const chips = /** @type {HTMLElement[]} */ ([...root.querySelectorAll('[data-country-code]')]);
        for (const c of chips) c.style.display = '';
        shown = ranked.length;
        paintOther();
        if (root.clientWidth > 0) {
            while (shown > 0 && root.scrollWidth > root.clientWidth) {
                shown -= 1;
                chips[shown].style.display = 'none';
                paintOther();
            }
        }
        const lost = (selected !== 'all' && selected !== 'other' && !top().includes(selected))
            || (selected === 'other' && otherCount() === 0);
        if (lost) {
            selected = 'all';
            paintPressed();
        }
        return lost;
    };

    const paint = () => {
        counts = new Map();
        for (const n of nodes) {
            const code = codeOf(n);
            if (code) counts.set(code, (counts.get(code) || 0) + 1);
        }
        ranked = [...counts.entries()].sort((a, b) => b[1] - a[1]).slice(0, maxCountries).map(([code]) => code);
        if (selected !== 'all' && selected !== 'other' && !ranked.includes(selected)) selected = 'all';
        root.replaceChildren();
        root.classList.toggle('hidden', ranked.length === 0);
        /** @param {string} value @param {(b: HTMLButtonElement) => void} fill */
        const chip = (value, fill) => {
            const b = document.createElement('button');
            b.type = 'button';
            b.className = `${CHIP} shrink-0 inline-flex items-center gap-1`;
            b.dataset.countryFilter = value;
            fill(b);
            b.addEventListener('click', () => {
                if (selected === value) return;
                selected = value;
                paintPressed();
                onChange();
            });
            root.appendChild(b);
            return b;
        };
        chip('all', (b) => { b.textContent = t('pickerCountryAll'); });
        for (const code of ranked) {
            chip(code, (b) => {
                b.dataset.countryCode = code;
                const img = document.createElement('img');
                img.className = 'w-[16px] h-[12px] rounded-[1px] object-cover';
                img.src = flagUrl(code);
                img.alt = code.toUpperCase();
                b.append(img, document.createTextNode(String(counts.get(code) || 0)));
            });
        }
        otherChip = chip('other', () => {});
        otherChip.remove();
        fit();
        paintPressed();
    };

    // 容器宽度变了 ⇒ 重新裁(窗口缩放、分栏拖动);容器离开页面 ⇒ 停止观察
    if (typeof ResizeObserver !== 'undefined') {
        const ro = new ResizeObserver(() => {
            if (!root.isConnected) {
                ro.disconnect();
                return;
            }
            if (fit()) onChange();
        });
        ro.observe(root);
    }

    return {
        setNodes(list, keep = 'all') {
            nodes = list;
            // 重画后沿用原来选的国家(不在这批节点里 / 一行放不下 ⇒ paint / fit 照旧退回「全部」)
            selected = keep || 'all';
            const ticket = ++generation;
            paint();
            const pending = nodes.filter((n) => !countryCodeFromName(n.name || '') && n.server && !serverCountry.has(n.server));
            if (pending.length === 0) return;
            void Promise.all(pending.map((n) => nodeCountry(n.name || '', n.server || ''))).then(() => {
                if (ticket !== generation) return;   // 已经换了一批节点
                paint();
                onChange();
            });
        },
        matches(n) {
            if (selected === 'all') return true;
            const code = codeOf(n);
            if (selected === 'other') return !code || !top().includes(code);
            return code === selected;
        },
        codeOf,
        get value() { return selected; },
    };
}
