// @ts-check
/**
 * ⭐ / §5.8 · 组合订阅的新建 / 编辑弹窗。
 *
 * ⭐ **左右分栏**。左栏与链式代理的选节点是同一套界面(`ui/node-picker.js`),
 * 右栏实时列出已选结果(按来源分段,× 移除;点来源标题 ⇒ 左栏切过去)。
 *
 * ⭐ 10-05 定:
 * - 来源分类为「订阅链接 / 订阅文件 / 节点分组」(与订阅管理、链式代理同名);
 * - **只能逐个勾选**(去掉「勾选 / 跟随」按钮 —— 组合订阅一般是挑节点,不整组选);
 * - 勾选框在行尾、靠右;右栏没选时不放说明文字;
 * - 国家按钮改为**筛选**(全部 / 前几个国家 / 其他),与链式代理共用 `createCountryFilter`。
 *
 * 候选由后端给出,**不带凭据**,身份是 key(指纹的哈希 —— 指纹含凭据,不进前端)。保存也在这里做:
 * 失败原因就地显示,弹窗不关。提交给后端的内容格式不变。后端的「跟随」能力保留(旧版建的跟随来源照常生成),
 * 弹窗里遇到旧的跟随来源只显示、可移除,不能新建。
 *
 * 组合订阅只挑节点,**不含规则与分组**;规则与分组沿用节点分组的默认做法。
 * @module ui/settings/combo-editor
 */
import { COMMANDS } from '@jiojiopaw/shared';
import { invoke } from '../../api.js';
import * as dialog from '../overlay/dialog.js';
import { initCustomDropdown } from '../dropdown.js';
import { t } from '../../i18n.js';
import { errorText } from '../../utils/error-text.js';
import { flagUrl } from '../../utils/region.js';
import {
    CHIP, bindSearchToggle, createCountryFilter, dropdownOption, dropdownShell, escapeHtml, nodeCountryNow, nodeTextHtml,
    paintPickerTabs, pickerNoteHtml, pickerTabHtml, searchToggleHtml,
} from '../node-picker.js';

/**
 * @typedef {{ kind: 'library' } | { kind: 'profile', profile: string }} Origin
 * @typedef {'link'|'file'|'library'} SourceKind
 * @typedef {{ key: string, name: string, node_type: string, server: string, port: number, group?: string|null }} Candidate
 * @typedef {{ origin: Origin, kind: SourceKind, label: string, mode: 'picked'|'follow', keys: Set<string>, keyword: string,
 *             candidates: Candidate[] | null, error: string, loading?: Promise<void> }} SourceState
 */

/** @param {any} option @returns {Origin} */
function originOf(option) {
    return option.kind === 'library' ? { kind: 'library' } : { kind: 'profile', profile: String(option.profile || '') };
}

/** @param {Origin} a @param {any} b */
function sameOrigin(a, b) {
    if (!b) return false;
    if (a.kind === 'library') return b.kind === 'library';
    return b.kind === 'profile' && b.profile === a.profile;
}

/** 自动跟随的关键字匹配 —— 与后端 `combo::keywords` 同一规则(`|` / `｜` 分隔、不分大小写)。
 *  @param {string} keyword @returns {(name: string) => boolean} */
export function keywordMatcher(keyword) {
    const keys = String(keyword || '').split(/[|｜]/).map((k) => k.trim().toLowerCase()).filter(Boolean);
    return (name) => keys.length === 0 || keys.some((k) => String(name).toLowerCase().includes(k));
}

/** 一个来源用上了没有:勾了至少一个;旧的跟随来源也算。 @param {SourceState} s */
export function sourceUsed(s) {
    return s.mode === 'follow' || s.keys.size > 0;
}

/** @param {string} tag @param {string} className @param {string} [text] */
function el(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined) node.textContent = text;
    return node;
}

const ICON_REMOVE = '<svg class="w-3.5 h-3.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M18 6 6 18M6 6l12 12"/></svg>';

/** 国旗(认不出国家时留同宽的空位,行与行对齐)。 @param {string|null} code */
function flagHtml(code) {
    return code
        ? `<img src="${escapeHtml(flagUrl(code))}" alt="" class="w-[16px] h-[12px] rounded-[1px] shrink-0 object-cover">`
        : '<span class="w-[16px] shrink-0"></span>';
}

/** 候选的第二行小字:服务器:端口 · 协议(· 分组)。 @param {Candidate} c */
function candidateSub(c) {
    return [`${c.server}:${c.port}`, String(c.node_type || '').toUpperCase(), c.group || ''].filter(Boolean).join(' · ');
}

/** 来源类型标签的文字(与订阅管理的分区同名)。 @param {SourceKind} kind */
function kindLabel(kind) {
    return t(kind === 'link' ? 'subSectionLink' : kind === 'file' ? 'subSectionFile' : 'subSectionNode');
}

/**
 * 打开编辑弹窗。保存成功返回后端的写入结果;取消返回 `null`。
 * @param {{ combo?: any }} [opts] `combo` = `combo_list` 里的一项(编辑时)
 * @returns {Promise<any|null>}
 */
export async function openComboEditor({ combo = null } = {}) {
    /** @type {any[]} */
    const options = await invoke(COMMANDS.NODES.COMBO_SOURCES);
    /** @type {SourceState[]} */
    const states = options.map((option) => {
        const origin = originOf(option);
        /** @type {SourceKind} */
        const kind = origin.kind === 'library' ? 'library' : (option.profile_kind === 'link' ? 'link' : 'file');
        const label = origin.kind === 'library' ? t('comboSourceLibrary') : (option.label || option.profile || '');
        const index = combo ? combo.sources.findIndex((/** @type {any} */ s) => sameOrigin(origin, s)) : -1;
        const existing = index >= 0 ? combo.sources[index] : null;
        /** @type {SourceState} */
        const state = { origin, kind, label, mode: 'picked', keys: new Set(), keyword: '', candidates: null, error: '' };
        if (existing) {
            state.mode = existing.mode === 'follow' ? 'follow' : 'picked';
            state.keyword = existing.keyword || '';
            if (state.mode === 'picked') {
                // ⭐ 以后端给的**全部勾选**为准 —— 从成员反推会漏掉「已不在订阅中」
                // 的勾选(等它回来按名字认回)和被前面来源去重掉的勾选,编辑一次就静默丢了。
                const keys = Array.isArray(existing.picked_keys)
                    ? existing.picked_keys
                    : combo.members.filter((/** @type {any} */ m) => m.source === index).map((/** @type {any} */ m) => m.key);
                for (const key of keys) state.keys.add(key);
            }
        }
        return state;
    });
    // 编辑时,清单里引用、但已不在可选列表里的来源(被删掉的订阅)不再出现 —— 保存即移除。

    /** @type {Record<'link'|'file', number[]>} 每类订阅在 `states` 里的下标 */
    const byKind = {
        link: states.map((s, i) => (s.kind === 'link' ? i : -1)).filter((i) => i >= 0),
        file: states.map((s, i) => (s.kind === 'file' ? i : -1)).filter((i) => i >= 0),
    };
    const library = states.findIndex((s) => s.kind === 'library');
    const firstUsed = states.findIndex(sourceUsed);
    /** 左栏当前的来源类型。 @type {SourceKind} */
    let cat = firstUsed >= 0 ? states[firstUsed].kind : (byKind.link.length ? 'link' : byKind.file.length ? 'file' : 'library');
    /** 两个订阅下拉各自当前选的来源(`states` 的下标;没有 = -1)。 */
    const current = {
        link: firstUsed >= 0 && states[firstUsed].kind === 'link' ? firstUsed : (byKind.link[0] ?? -1),
        file: firstUsed >= 0 && states[firstUsed].kind === 'file' ? firstUsed : (byKind.file[0] ?? -1),
    };
    /** 「节点分组」下拉:'' = 全部分组。 */
    let libraryGroup = '';
    /** 左栏的搜索词(换来源时清空)。 */
    let query = '';
    const currentIndex = () => (cat === 'library' ? library : current[cat]);

    /** @type {HTMLInputElement} */
    const nameInput = /** @type {HTMLInputElement} */ (el('input', 'input-modal'));
    nameInput.type = 'text';
    nameInput.maxLength = 64;
    nameInput.placeholder = t('comboNamePlaceholder');
    nameInput.value = combo?.name || '';

    const errorEl = el('div', 'dialog-field-error');
    errorEl.hidden = true;
    const setError = (/** @type {string} */ message) => { errorEl.textContent = message; errorEl.hidden = !message; };

    /** @param {SourceState} s */
    const countOf = (s) => {
        if (s.mode === 'picked') return s.keys.size;
        return s.candidates ? s.candidates.filter((c) => keywordMatcher(s.keyword)(c.name)).length : null;
    };

    /** 读一个来源的候选节点;正在读的复用同一次请求(审计 A2-P2-5)。 @param {SourceState} s */
    const loadCandidates = (s) => {
        if (s.candidates || s.error) return Promise.resolve();
        s.loading ??= (async () => {
            try {
                s.candidates = /** @type {Candidate[]} */ (await invoke(COMMANDS.NODES.COMBO_CANDIDATES, { origin: s.origin }));
            } catch (err) {
                s.error = errorText(err) || t('comboCandidatesFailed');
            } finally {
                s.loading = undefined;
            }
        })();
        return s.loading;
    };

    /** @type {Array<() => void>} 下拉的全局监听,关窗时释放。 */
    const cleanups = [];
    /** @type {Record<'link'|'file', ReturnType<typeof initCustomDropdown>>} */
    const sourceDropdowns = { link: undefined, file: undefined };
    /** @type {ReturnType<typeof initCustomDropdown>} */
    let groupDropdown;

    // 弹窗骨架(body 回调里挂上)
    const panel = el('div', 'flex flex-col gap-2 min-h-0 flex-1');
    const totalEl = el('span', 'text-xs text-[var(--text-secondary)]');
    const selectedList = el('div', 'flex-1 min-h-0 overflow-y-auto custom-scrollbar p-2 flex flex-col gap-3');
    /** @type {HTMLElement|null} */
    let left = null;

    /** 下拉里每个订阅的名字带上「已选 N 个」(旧的跟随来源带「跟随」)。 @param {SourceState} s */
    const sourceLabel = (s) => {
        if (s.mode === 'follow') return `${s.label} · ${t('comboModeFollow')}`;
        return s.keys.size > 0 ? `${s.label} · ${t('comboPickedCount', { count: String(s.keys.size) })}` : s.label;
    };
    const refreshSourceLabels = () => {
        for (const kind of /** @type {const} */ (['link', 'file'])) {
            const menu = document.getElementById(`cmb-${kind}-menu`);
            const select = document.getElementById(`cmb-${kind}`);
            for (const i of byKind[kind]) {
                const text = sourceLabel(states[i]);
                const item = menu?.querySelector(`[data-value="${i}"]`);
                if (item) { item.textContent = text; item.setAttribute('data-label', text); }
                const option = select?.querySelector(`option[value="${i}"]`);
                if (option) option.textContent = text;
            }
            sourceDropdowns[kind]?.syncUI();
        }
    };

    /** 任何勾选变化之后:右栏、下拉里的数量一起更新。 */
    const changed = () => {
        setError('');
        refreshSourceLabels();
        paintRight();
    };

    /** 节点分组的分组下拉:要等「节点分组」的候选读回来才知道有哪些分组 ⇒ 第一次用到时再建。 */
    const ensureGroupDropdown = (/** @type {Candidate[]} */ candidates) => {
        const slot = left?.querySelector('#cmb-group-slot');
        if (!slot || slot.childElementCount > 0) return;
        /** @type {string[]} */
        const groups = [];
        for (const c of candidates) {
            const g = c.group || '';
            if (g && !groups.includes(g)) groups.push(g);
        }
        if (groups.length < 2) return;   // 只有一个分组 ⇒ 不需要筛
        const opts = [{ v: '', l: t('comboAllGroups') }, ...groups.map((g) => ({ v: g, l: g }))];
        // eslint-disable-next-line no-unsanitized/method -- option labels escaped by dropdownOption / escapeHtml
        slot.insertAdjacentHTML('beforeend', dropdownShell(
            'cmb-group',
            opts.map((o) => dropdownOption(o.v, o.l)).join(''),
            opts.map((o) => `<option value="${escapeHtml(o.v)}">${escapeHtml(o.l)}</option>`).join(''),
            false,
        ));
        requestAnimationFrame(() => {
            groupDropdown = initCustomDropdown({
                wrapId: 'cmb-group-wrap', triggerId: 'cmb-group-trigger', menuId: 'cmb-group-menu',
                labelId: 'cmb-group-label', selectId: 'cmb-group',
                onChange: (/** @type {string} */ val) => { libraryGroup = val; void renderPanel(); },
            });
            cleanups.push(() => groupDropdown?.dispose());
        });
    };

    /** 每画一次面板加一;读完候选回来时已经不是最新一次 ⇒ 不画(否则同一个面板画两遍)。 */
    let panelGeneration = 0;
    /** 当前面板「只重画列表」(保留搜索词与国家筛选);面板换了来源就作废。 @type {(() => void) | null} */
    let repaintList = null;
    /** 右栏移除 / 全部清空之后同步左栏的勾选:原来是跟随的要整个重画,否则只重画列表。 @param {boolean} wasFollow */
    const syncPanel = (wasFollow) => {
        if (!wasFollow && repaintList) repaintList();
        else void renderPanel();
    };
    const renderPanel = async () => {
        const generation = ++panelGeneration;
        repaintList = null;
        const searchBox = /** @type {HTMLInputElement|null} */ (left?.querySelector('#cmb-search') ?? null);
        if (searchBox && searchBox.value !== query) searchBox.value = query;
        panel.replaceChildren();
        const s = states[currentIndex()];
        if (!s) {
            // eslint-disable-next-line no-unsanitized/method -- static note (escaped by pickerNoteHtml)
            panel.insertAdjacentHTML('beforeend', pickerNoteHtml(t('pickerNoneInCat', { label: kindLabel(cat) })));
            return;
        }
        if (s.mode === 'follow') {
            // 旧版建的跟随来源只显示、不在这里改;在右栏移除后可逐个勾选。
            panel.appendChild(el('div', 'text-xs text-[var(--text-muted)] py-4 text-center', t('comboFollowLegacy')));
            return;
        }
        // eslint-disable-next-line no-unsanitized/method -- static note (escaped by pickerNoteHtml)
        panel.insertAdjacentHTML('beforeend', pickerNoteHtml(t('comboLoading')));
        await loadCandidates(s);
        if (generation !== panelGeneration) return;   // 读的时候用户已经切了来源,面板已重画
        panel.replaceChildren();
        if (s.error) {
            panel.appendChild(el('div', 'text-xs text-[var(--jiojiopaw-color-danger)]', `${t('comboCandidatesFailed')}:${s.error}`));
            return;
        }
        const all = s.candidates || [];
        if (cat === 'library') ensureGroupDropdown(all);
        const candidates = cat === 'library' && libraryGroup ? all.filter((c) => (c.group || '') === libraryGroup) : all;
        const list = el('div', 'flex-1 min-h-0 overflow-y-auto custom-scrollbar flex flex-col gap-0.5');

        // 国家筛选 + 全选 / 反选 / 清空(作用于当前筛出、搜出的节点)+ 单列勾选;搜索在来源下拉右侧
        const tools = el('div', 'flex items-center gap-1.5 shrink-0 min-w-0');
        const countryBar = el('div', 'flex-1 items-center gap-1.5');
        const countryFilter = createCountryFilter(countryBar, { onChange: () => repaint() });
        const visible = () => {
            const q = query.trim().toLowerCase();
            return candidates.filter((c) => (!q || `${c.name} ${c.server} ${c.group || ''}`.toLowerCase().includes(q))
                && countryFilter.matches(c));
        };
        function repaint() {
            const rows = visible();
            // eslint-disable-next-line no-unsanitized/property -- names / servers escaped by nodeTextHtml / flagHtml / escapeHtml
            list.innerHTML = rows.map((c) => `<label class="np-row w-full px-2 py-1.5 rounded hover:bg-[var(--jiojiopaw-bg-muted)] transition flex items-center gap-2 cursor-pointer">
                    ${flagHtml(countryFilter.codeOf(c))}
                    <span class="flex-1 min-w-0">${nodeTextHtml(c.name, candidateSub(c))}</span>
                    <input type="checkbox" class="paw-check ml-auto" data-combo-key="${escapeHtml(c.key)}"${s.keys.has(c.key) ? ' checked' : ''}>
                </label>`).join('') || pickerNoteHtml(t('proxyChainNoResults'));
            // 每个勾选框各自接线(不靠冒泡委托:代码派发的 change 不一定冒泡)
            list.querySelectorAll('input[data-combo-key]').forEach((node) => {
                const box = /** @type {HTMLInputElement} */ (node);
                box.addEventListener('change', () => {
                    const key = box.dataset.comboKey || '';
                    if (box.checked) s.keys.add(key);
                    else s.keys.delete(key);
                    changed();
                });
            });
        }
        tools.appendChild(countryBar);
        const bulkWrap = el('div', 'flex items-center gap-1.5 shrink-0 ml-auto');
        /** @type {Array<[string, () => void]>} */
        const bulk = [
            ['comboSelectAll', () => { for (const c of visible()) s.keys.add(c.key); }],
            ['comboInvert', () => { for (const c of visible()) { if (s.keys.has(c.key)) s.keys.delete(c.key); else s.keys.add(c.key); } }],
            ['comboClear', () => { for (const c of visible()) s.keys.delete(c.key); }],
        ];
        for (const [key, act] of bulk) {
            const b = /** @type {HTMLButtonElement} */ (el('button', CHIP, t(key)));
            b.type = 'button';
            b.onclick = () => { act(); repaint(); changed(); };
            bulkWrap.appendChild(b);
        }
        tools.appendChild(bulkWrap);
        panel.append(tools, list);
        countryFilter.setNodes(candidates);
        repaint();
        repaintList = repaint;
    };

    /** 左栏切到某个来源(右栏点来源标题时)。 @param {number} index */
    const jumpTo = (index) => {
        const s = states[index];
        if (!s) return;
        cat = s.kind;
        if (s.kind === 'link' || s.kind === 'file') {
            current[s.kind] = index;
            sourceDropdowns[s.kind]?.setValue(String(index));
        }
        query = '';
        paintLeft();
    };

    /** 左栏:来源类型标签、对应的下拉与列表。 */
    const paintLeft = () => {
        if (!left) return;
        paintPickerTabs(left, cat);
        left.querySelector('#cmb-link-wrap')?.classList.toggle('hidden', cat !== 'link');
        left.querySelector('#cmb-file-wrap')?.classList.toggle('hidden', cat !== 'file');
        left.querySelector('#cmb-group-slot')?.classList.toggle('hidden', cat !== 'library');
        void renderPanel();
    };

    /** 右栏:按来源分段列出已选结果;一个没选时只有顶部「已选 0」(不放大段文字)。 */
    function paintRight() {
        const used = states.map((s, i) => /** @type {[SourceState, number]} */ ([s, i])).filter(([s]) => sourceUsed(s));
        const total = used.reduce((n, [s]) => n + (countOf(s) ?? 0), 0);
        totalEl.textContent = t('comboSelectedTitle', { count: String(total) });
        selectedList.replaceChildren();
        for (const [s, index] of used) {
            const section = el('div', 'flex flex-col gap-0.5');
            section.dataset.comboSource = String(index);
            const head = /** @type {HTMLButtonElement} */ (el('button', 'flex items-center justify-between gap-2 w-full text-left px-1 py-0.5 rounded hover:bg-[var(--jiojiopaw-bg-muted)] transition'));
            head.type = 'button';
            const n = countOf(s);
            head.append(
                el('span', 'text-xs text-[var(--text-primary)] truncate min-w-0', s.label),
                el('span', 'text-2xs text-[var(--text-muted)] shrink-0', s.mode === 'follow' ? `${t('comboModeFollow')} · ${n === null ? '…' : n}` : String(n ?? 0)),
            );
            head.onclick = () => jumpTo(index);
            section.appendChild(head);
            /** @param {string} html @param {() => void} onRemove */
            const line = (html, onRemove) => {
                const row = el('div', 'flex items-center gap-2 px-1 py-0.5 min-w-0');
                // eslint-disable-next-line no-unsanitized/method -- callers pass escaped markup only
                row.insertAdjacentHTML('beforeend', html);
                const x = /** @type {HTMLButtonElement} */ (el('button', 'ml-auto shrink-0 p-0.5 text-[var(--text-muted)] hover:text-rose-400 transition-colors'));
                x.type = 'button';
                x.title = t('comboRemove');
                x.dataset.comboRemove = '';
                // eslint-disable-next-line no-unsanitized/property -- static icon markup
                x.innerHTML = ICON_REMOVE;
                x.onclick = () => {
                    const wasFollow = s.mode === 'follow';
                    onRemove();
                    changed();
                    if (currentIndex() === index) syncPanel(wasFollow);
                };
                row.appendChild(x);
                section.appendChild(row);
            };
            if (s.mode === 'follow') {
                const what = s.keyword.trim() ? t('comboFollowing', { keyword: s.keyword.trim() }) : t('comboFollowingAll');
                // × = 不再用这个来源(跟随期间藏着的勾选一并清掉,免得移除后又冒出来)
                line(`<span class="text-2xs text-[var(--text-secondary)] truncate min-w-0">${escapeHtml(what)}</span>`, () => { s.mode = 'picked'; s.keys.clear(); });
                if (!s.candidates && !s.error) void loadCandidates(s).then(paintRight);
            } else {
                const byKey = new Map((s.candidates || []).map((c) => [c.key, c]));
                let gone = 0;
                for (const key of s.keys) {
                    const c = byKey.get(key);
                    if (!c) { gone += 1; continue; }
                    line(`${flagHtml(nodeCountryNow(c.name, c.server))}<span class="text-xs text-[var(--text-primary)] truncate min-w-0">${escapeHtml(c.name)}</span>`, () => { s.keys.delete(key); });
                }
                if (!s.candidates && !s.error) {
                    section.appendChild(el('div', 'text-2xs text-[var(--text-muted)] px-1', '…'));
                    void loadCandidates(s).then(paintRight);
                } else if (gone > 0) {
                    section.appendChild(el('div', 'text-2xs text-[var(--text-muted)] px-1', t('comboMissing', { count: String(gone) })));
                }
            }
            selectedList.appendChild(section);
        }
    }

    /** 校验并组成提交给后端的内容;不通过返回错误串。 @returns {{ input?: any, error?: string }} */
    const collect = () => {
        const name = nameInput.value.trim();
        if (!name) return { error: t('comboErrName') };
        const used = states.filter(sourceUsed);
        if (used.length === 0) return { error: t('comboErrNoSource') };
        return {
            input: {
                ...(combo ? { id: combo.id } : {}),
                name,
                sources: used.map((s) => ({
                    origin: s.origin,
                    mode: s.mode,
                    keys: s.mode === 'picked' ? [...s.keys] : [],
                    keyword: s.mode === 'follow' ? s.keyword.trim() : '',
                })),
            },
        };
    };

    // 名字与各来源的取舍(勾选 / 跟随)变了 ⇒ 点外面 / Esc 不关。以前写死 `false`,点外面就丢。
    const draftSig = () => JSON.stringify({
        name: nameInput.value.trim(),
        sources: states.map((s) => [s.origin, s.mode, [...s.keys].sort(), s.keyword.trim()]),
    });
    const openedSig = draftSig();
    const result = await dialog.open({
        title: combo ? t('comboEdit') : t('comboNew'),
        size: 'xxl',
        showClose: true,
        isDirty: () => draftSig() !== openedSig,
        body: (/** @type {HTMLElement} */ b) => {
            b.classList.add('flex', 'flex-col', 'gap-3');
            const nameRow = el('div', 'flex flex-col gap-1');
            nameRow.append(el('label', 'text-xs text-[var(--text-secondary)]', t('comboName')), nameInput);
            nameInput.oninput = () => setError('');

            const split = el('div', 'grid gap-3 h-[440px] min-h-0');
            split.style.gridTemplateColumns = 'minmax(0, 1fr) 280px';
            left = el('div', 'flex flex-col gap-2 min-h-0 min-w-0');
            /** @param {'link'|'file'} kind */
            const shell = (kind) => (byKind[kind].length > 0
                ? dropdownShell(
                    `cmb-${kind}`,
                    byKind[kind].map((i) => dropdownOption(String(i), sourceLabel(states[i]))).join(''),
                    byKind[kind].map((i) => `<option value="${i}"${i === current[kind] ? ' selected' : ''}>${escapeHtml(sourceLabel(states[i]))}</option>`).join(''),
                    cat !== kind,
                )
                : '');
            // eslint-disable-next-line no-unsanitized/property -- labels escaped by pickerTabHtml / dropdownOption / escapeHtml
            left.innerHTML = `<div class="flex items-center gap-1 shrink-0">${pickerTabHtml('link', kindLabel('link'))}${pickerTabHtml('file', kindLabel('file'))}${pickerTabHtml('library', kindLabel('library'))}</div>
                <div class="flex items-center gap-2 shrink-0 min-w-0">
                    <div class="flex-1 min-w-0 flex flex-col">
                        ${shell('link')}
                        ${shell('file')}
                        <div id="cmb-group-slot" class="shrink-0${cat !== 'library' ? ' hidden' : ''}"></div>
                    </div>
                    ${searchToggleHtml('cmb-search', t('comboSearch'))}
                </div>`;
            left.append(panel);
            const search = /** @type {HTMLInputElement} */ (left.querySelector('#cmb-search'));
            search.addEventListener('input', () => { query = search.value; repaintList?.(); });
            bindSearchToggle(search);
            left.querySelectorAll('.np-cat').forEach((tab) => {
                tab.addEventListener('click', () => {
                    const next = /** @type {SourceKind} */ (/** @type {HTMLElement} */ (tab).dataset.cat || 'link');
                    if (next === cat) return;
                    cat = next;
                    query = '';
                    paintLeft();
                });
            });

            const right = el('div', 'flex flex-col min-h-0 min-w-0 rounded-lg border border-[var(--jiojiopaw-border-default)]');
            const rightHead = el('div', 'flex items-center justify-between gap-2 px-3 py-2 border-b border-[var(--jiojiopaw-border-default)] shrink-0');
            const clearAll = /** @type {HTMLButtonElement} */ (el('button', 'text-2xs text-[var(--text-muted)] hover:text-[var(--text-primary)] transition-colors', t('comboClearAll')));
            clearAll.type = 'button';
            clearAll.onclick = () => {
                const wasFollow = states[currentIndex()]?.mode === 'follow';
                for (const s of states) { s.keys.clear(); s.mode = 'picked'; }
                changed();
                syncPanel(wasFollow);
            };
            rightHead.append(totalEl, clearAll);
            right.append(rightHead, selectedList);

            split.append(left, right);
            b.append(nameRow, split, errorEl);

            // 下拉要等元素入档、量得到尺寸之后再接线
            requestAnimationFrame(() => {
                for (const kind of /** @type {const} */ (['link', 'file'])) {
                    if (byKind[kind].length === 0) continue;
                    const dd = initCustomDropdown({
                        wrapId: `cmb-${kind}-wrap`, triggerId: `cmb-${kind}-trigger`, menuId: `cmb-${kind}-menu`,
                        labelId: `cmb-${kind}-label`, selectId: `cmb-${kind}`,
                        onChange: (/** @type {string} */ val) => { current[kind] = Number(val); query = ''; void renderPanel(); },
                    });
                    if (current[kind] >= 0) dd?.setValue(String(current[kind]));
                    sourceDropdowns[kind] = dd;
                    cleanups.push(() => dd?.dispose());
                }
            });
            paintLeft();
            paintRight();
        },
        actions: [
            { label: t('cancel'), variant: 'ghost', value: null },
            {
                label: t('comboSave'),
                variant: 'primary',
                closeOnClick: false,
                onClick: async (ctx) => {
                    const { input, error } = collect();
                    if (error) { setError(error); return; }
                    ctx.setBusy(true);
                    try {
                        const saved = await invoke(COMMANDS.NODES.COMBO_SAVE, { input });
                        ctx.setBusy(false);
                        ctx.close(saved);
                    } catch (err) {
                        ctx.setBusy(false);
                        setError(errorText(err));
                    }
                },
            },
        ],
    });
    cleanups.forEach((fn) => { try { fn(); } catch { /* 只是释放监听 */ } });
    return result;
}
