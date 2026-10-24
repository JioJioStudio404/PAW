// @ts-check
/**
 * ⭐⭐ 「分组规则」页(侧栏「分组规则」,内部标识仍是 `data-nav="rules"`,M11)。
 *
 * 界面照组合订阅的思路:顶部选**目标**(节点分组 / 组合订阅),左栏是这个目标的全部节点,右栏是分组;
 * 在右栏点一个分组,左栏的勾选就是它的节点(一个节点可以在好几个分组里 —— 是映射,不是搬家)。
 * - 大分组固定(「国内直连」「广告拦截」不显示,「节点选择」「自动选择」也不显示):
 *   挑了节点 ⇒ 只用挑的,没挑 = 全部节点。
 * - 有服务的大分组:行上的「添加服务」图标打开弹窗(两列、按名称排、描边多选)⇒ 建 / 删子分组
 *   (名字、图标、规则都固定,D6 / D9 / D12);点行本身 = 编辑大分组自己的节点(与其它行一样)。子分组从这个目标的
 *   全部节点里挑(D7,不受大分组限制);没放节点 ⇒ 不生成,流量走大分组。
 * - 右栏每个分组的已选节点默认收起、只显示数量;正在编辑的展开。
 * - 规则不显示、不让改(D3);右栏标题写「内置规则」。
 *
 * 改动攒在页面里,「保存」一次写入、一次重新生成(`group_members_save`);字节变了的派生档案交给
 * `profiles-regenerated` 的唯一监听(正在用的那份就重载)。候选节点由后端给、只带 key。
 * @module ui/rules/group-rules-page
 */
import { COMMANDS } from '@jiojiopaw/shared';
import { invoke } from '../../api.js';
import { t } from '../../i18n.js';
import * as dialog from '../overlay/dialog.js';
import { showNotification } from '../notifications.js';
import { withDetail } from '../../utils/error-text.js';
import { flagUrl } from '../../utils/region.js';
import { initCustomDropdown } from '../dropdown.js';
import { getSettingsCached } from '../cache.js';
import { Bus, Events } from '../events.js';
import { groupIconHtml, presetGroupLabel } from '../preset-groups.js';
import {
    CHIP, bindSearchToggle, createCountryFilter, dropdownOption, dropdownShell, escapeHtml, nodeCountryNow, nodeTextHtml,
    paintPickerTabs, pickerNoteHtml, pickerTabHtml, searchToggleHtml,
} from '../node-picker.js';

/**
 * @typedef {{ kind: 'node_group'|'combo', key: string, name: string, file?: string, nodes: number }} Target
 * @typedef {{ kind: 'node_group', group: string } | { kind: 'combo', id: string }} MemberTarget
 * @typedef {{ name: string, parent?: string, picked: string[], missing: number }} GroupView
 * @typedef {{ name: string, parent: string, domestic?: boolean }} ServiceView `domestic` = 国内大模型
 * @typedef {{ kind: 'profile'|'library', name: string }} CandidateSource 组合订阅成员的来源(订阅显示名 / 节点分组名)
 * @typedef {{ key: string, name: string, node_type: string, server: string, port: number, source?: CandidateSource, original_name?: string }} Candidate
 *   `source` / `original_name` 只有组合订阅才有
 * @typedef {{ groups: GroupView[], services: ServiceView[], candidates: Candidate[] }} MembersView
 */

const ICON_REMOVE = '<svg class="w-3.5 h-3.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M18 6 6 18M6 6l12 12"/></svg>';
/** 页头两个图标按钮(撤销修改 / 保存)。 */
const ICON_UNDO = '<svg class="w-4 h-4" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M9 14 4 9l5-5"/><path d="M4 9h10.5a5.5 5.5 0 0 1 0 11H11"/></svg>';
const ICON_SAVE = '<svg class="w-4 h-4" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M15.2 3a2 2 0 0 1 1.4.6l3.8 3.8a2 2 0 0 1 .6 1.4V19a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2z"/><path d="M17 21v-7a1 1 0 0 0-1-1H8a1 1 0 0 0-1 1v7"/><path d="M7 3v4a1 1 0 0 0 1 1h7"/></svg>';
/** 有服务的大分组行上的「添加服务」(方形加号,线性 16 px)。 */
const ICON_ADD_SERVICE = '<svg class="w-4 h-4" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="3" y="3" width="18" height="18" rx="2"/><path d="M12 8v8"/><path d="M8 12h8"/></svg>';
const SPINNER = '<span class="inline-block w-3.5 h-3.5 border-2 border-current border-t-transparent rounded-full animate-spin"></span>';
/** 「内置规则」旁的信息图标(悬停看说明)。 */
const ICON_INFO = '<svg class="w-3.5 h-3.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M12 11v5"/><path d="M12 8h.01"/></svg>';

/** 页面状态(离开页面后保留:回来时同一个目标的未保存改动还在)。 */
const S = {
    /** @type {HTMLElement|null} */ mount: null,
    /** @type {Target[]} */ targets: [],
    /** @type {'node_group'|'combo'} */ cat: 'node_group',
    /** 当前目标(`kind:key`)。 */ current: '',
    /** @type {MembersView|null} */ view: null,
    /** 分组 → 勾选的 key(大分组 + 建了的服务子分组)。 @type {Map<string, Set<string>>} */ draft: new Map(),
    /** 上次读到 / 存下的样子(判断有没有改动)。 */ savedSig: '',
    /** 用户点了「不再等它们」的分组 —— 保存时不再保留它们暂时不在的旧勾选。 @type {Set<string>} */ released: new Set(),
    /** 右栏选中的分组(左栏的勾选作用在它上面)。 */ selected: '',
    /**
     * 「默认收起,正在编辑的那个自动展开」:右栏里展开了已选节点的分组。⭐ **只有正在编辑的
     * 那一个**(以前展开过的一直开着,列表越拉越长,正在编辑的被挤出可视区);再点它收起 / 展开。
     * 正在编辑的是大分组时,收起它也收起它的子分组(手风琴,`isOpen`)。
     * @type {Set<string>}
     */
    expanded: new Set(),
    /** 左栏国家筛选选中的国家(重画、换分组后沿用;换目标回到「全部」)。 */ country: 'all',
    /** 下一次重画后把选中的分组滚进右栏可视区(选中变了时置上)。 */ revealSelected: false,
    /** 上一次画的是哪个目标(同一个目标重画才保留两栏的滚动位置)。 */ renderedFor: '',
    query: '',
    activeFile: '',
    loading: false,
    saving: false,
    loadError: '',
    /** 从别的页跳过来要选中的目标与分组(画一次就清掉)。 @type {{ target: MemberTarget, group?: string } | null} */
    pending: null,
    listenersBound: false,
    /** 目标列表 / 节点在页面不可见时变过 ⇒ 下次进页面重读。 */
    stale: true,
    /** 第 3.2 项:「添加服务」弹窗开着时的预览层(哪个大分组、弹窗里勾了哪些)。 @type {{ parent: string, chosen: Set<string> } | null} */
    preview: null,
};

/** @param {string} tag @param {string} [className] @param {string} [text] */
function el(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined) node.textContent = text;
    return node;
}

/** @param {Target} x */
const targetId = (x) => `${x.kind}:${x.key}`;

/** @param {Target} x @returns {MemberTarget} */
function memberTarget(x) {
    return x.kind === 'combo' ? { kind: 'combo', id: x.key } : { kind: 'node_group', group: x.key };
}

/** @param {MemberTarget} m */
const memberTargetId = (m) => (m.kind === 'combo' ? `combo:${m.id}` : `node_group:${m.group}`);

/** 目标的显示名(默认分组没有名字)。 @param {Target} x */
function targetName(x) {
    return x.kind === 'node_group' && !x.key ? t('subNodeDefault') : x.name;
}

function currentTarget() {
    return S.targets.find((x) => targetId(x) === S.current) || null;
}

/** 一个分组是不是服务子分组(按后端给的服务表)。 @param {string} name */
function serviceOf(name) {
    return S.view?.services.find((s) => s.name === name) || null;
}

/** 大分组名(按页面顺序)。 */
function bigGroups() {
    return (S.view?.groups || []).filter((g) => !g.parent).map((g) => g.name);
}

/** 草稿的签名:有没有改动。 */
function draftSig() {
    const groups = [...S.draft.entries()].map(([g, keys]) => [g, [...keys].sort()]).sort((a, b) => String(a[0]).localeCompare(String(b[0])));
    return JSON.stringify([groups, [...S.released].sort()]);
}

/** 这个分组暂时不在的旧勾选有几个(后端给的)。 @param {string} name */
function missingOf(name) {
    return S.view?.groups.find((g) => g.name === name)?.missing || 0;
}

function isDirty() {
    return !!S.view && draftSig() !== S.savedSig;
}

/**
 * ⭐ 选中一个分组编辑:只展开它(其余收起),重画后滚进可视区。所有改选中的地方都走这里 ——
 * 以前首次进入、从别的页跳过来、删掉子分组、撤销这几处选中了却不展开,与点击时不一致(§4 d)。
 * @param {string} name
 */
function selectOnly(name) {
    S.selected = name;
    S.expanded = new Set(name ? [name] : []);
    S.revealSelected = true;
}

/**
 * 选中的分组没了(子分组被删 / 撤销掉)⇒ 回到它的大分组;没有大分组可回 ⇒ 第一个大分组。
 * 以前撤销回第一个、删除回大分组,两处不一致(§4 e)。
 * @param {string} name
 */
function fallbackOf(name) {
    const parent = serviceOf(name)?.parent;
    return parent && S.draft.has(parent) ? parent : (bigGroups()[0] || '');
}

/** 后端给的视图 → 草稿(只有大分组与建了的服务子分组)。 @param {MembersView} view */
function draftFromView(view) {
    /** @type {Map<string, Set<string>>} */
    const draft = new Map();
    for (const g of view.groups) draft.set(g.name, new Set(g.picked));
    return draft;
}

/**
 * 草稿 → 提交给后端的内容:大分组没挑 = 全部节点(不提交);服务子分组哪怕是空的也提交(= 建了)。
 * ⭐ 大分组现在一个都没挑、但有**暂时不在**的旧勾选 ⇒ 也提交(空列表),后端才会把它们留着;
 * 以前不提交 ⇒ 保存别的分组时这个分组被当成「全部节点」,节点回来后限制已经丢了。
 * 用户点了「不再等它们」(`released`)的才不提交。
 * @param {Map<string, Set<string>>} draft
 * @param {(name: string) => boolean} isService
 * @param {(name: string) => number} [missing]
 * @param {Set<string>} [released]
 */
export function membersPayload(draft, isService, missing = () => 0, released = new Set()) {
    /** @type {Record<string, string[]>} */
    const out = {};
    for (const [group, keys] of draft) {
        const waiting = missing(group) > 0 && !released.has(group);
        if (keys.size > 0 || isService(group) || waiting) out[group] = [...keys];
    }
    return out;
}

// ── 读 ───────────────────────────────────────────────────────────────────

async function loadTargets() {
    S.targets = /** @type {Target[]} */ (await invoke(COMMANDS.NODES.GROUP_RULES_TARGETS)) || [];
    try {
        S.activeFile = String(/** @type {any} */ (await getSettingsCached())?.last_config || '');
    } catch {
        S.activeFile = '';
    }
    S.stale = false;
}

/** 选哪个目标:跳过来指定的 > 上次选的 > 当前在用的 > 第一个。 */
function pickCurrent() {
    const ids = S.targets.map(targetId);
    if (S.pending && ids.includes(memberTargetId(S.pending.target))) return memberTargetId(S.pending.target);
    if (ids.includes(S.current)) return S.current;
    const active = S.targets.find((x) => x.file && x.file === S.activeFile);
    return active ? targetId(active) : (ids[0] || '');
}

async function loadView() {
    const target = currentTarget();
    S.view = null;
    S.loadError = '';
    if (!target) return;
    try {
        S.view = /** @type {MembersView} */ (await invoke(COMMANDS.NODES.GROUP_MEMBERS_GET, { target: memberTarget(target) }));
    } catch (err) {
        S.loadError = String(withDetail(t('grLoadFailed'), err));
        return;
    }
    S.draft = draftFromView(S.view);
    S.released = new Set();
    S.savedSig = draftSig();
    const focus = S.pending?.group;
    // 换目标、重读后只展开选中的那一个(展开状态不再按组名带到别的目标)
    selectOnly(focus && S.draft.has(focus) ? focus : (S.draft.has(S.selected) ? S.selected : (bigGroups()[0] || '')));
}

/** 重读目标列表与当前目标的分组成员(有未保存的改动 ⇒ 不动草稿,只更新目标列表)。 @param {{ keepDraft?: boolean }} [opts] */
async function reload({ keepDraft = false } = {}) {
    S.loading = true;
    render();
    try {
        await loadTargets();
        const next = pickCurrent();
        const same = next === S.current;
        S.current = next;
        if (!same) S.country = 'all';
        const t0 = currentTarget();
        if (t0) S.cat = t0.kind;
        if (!(keepDraft && same && isDirty())) await loadView();
        else if (S.pending?.group && S.draft.has(S.pending.group)) selectOnly(S.pending.group);
    } catch (err) {
        S.loadError = String(withDetail(t('grLoadFailed'), err));
    } finally {
        S.pending = null;
        S.loading = false;
        render();
    }
}

// ── 改 ───────────────────────────────────────────────────────────────────

/** 换目标:有未保存的改动先问一句。 @param {string} id */
async function switchTarget(id) {
    if (id === S.current) return;
    if (isDirty() && !(await confirmDiscard())) {
        render();
        return;
    }
    S.current = id;
    S.query = '';
    S.country = 'all';
    S.loading = true;
    render();
    await loadView();
    S.loading = false;
    render();
}

async function confirmDiscard() {
    return dialog.confirm({
        title: t('grDiscardTitle'),
        message: t('grDiscardMessage'),
        confirmLabel: t('grDiscardConfirm'),
        cancelLabel: t('cancel'),
    });
}

/** 建一个服务子分组并选中、展开它(「添加服务」弹窗确定后逐个走这里的效果见 `applyServices`)。 @param {string} name */
function addService(name) {
    if (!S.draft.has(name)) S.draft.set(name, new Set());
    selectOnly(name);
    render();
}

/** 删掉一个服务子分组。 @param {string} name */
function removeService(name) {
    S.draft.delete(name);
    S.expanded.delete(name);
    if (S.selected === name) selectOnly(fallbackOf(name));
    render();
}

async function save() {
    const target = currentTarget();
    if (!target || !S.view || S.saving) return;
    S.saving = true;
    render();
    try {
        const members = membersPayload(S.draft, (g) => !!serviceOf(g), missingOf, S.released);
        const released = [...S.released].filter((g) => S.draft.has(g));
        const res = /** @type {any} */ (await invoke(COMMANDS.NODES.GROUP_MEMBERS_SAVE, { target: memberTarget(target), members, released }));
        const regen = await import('../profile-regenerated.js');
        regen.handleRegenerated({ changed: Array.isArray(res?.changed) ? res.changed : [] });
        showNotification(t('grSaved'), 'success');
        await loadView();
    } catch (err) {
        showNotification(withDetail(t('grSaveFailed'), err), 'error');
    } finally {
        S.saving = false;
        render();
    }
}

async function undo() {
    if (!isDirty()) return;
    if (!(await confirmDiscard())) return;
    if (S.view) {
        S.draft = draftFromView(S.view);
        S.released = new Set();
        if (!S.draft.has(S.selected)) selectOnly(fallbackOf(S.selected));
    }
    render();
}

// ── 画 ───────────────────────────────────────────────────────────────────

/** 国旗(认不出国家时留同宽的空位,行与行对齐)。 @param {string|null} code */
function flagHtml(code) {
    return code
        ? `<img src="${escapeHtml(flagUrl(code))}" alt="" class="w-[16px] h-[12px] rounded-[1px] shrink-0 object-cover">`
        : '<span class="w-[16px] shrink-0"></span>';
}

/**
 * ⭐ 悬停提示:组合订阅的节点显示来源(订阅显示名 / 「节点分组 · 分组名」,重名被改过名的再加一行原名)
 * —— 组合订阅的来源复杂,用户容易忘了节点来自哪份订阅;节点分组的节点全来自这一个分组,
 * 照旧显示「服务器:端口 · 协议」。
 * @param {Candidate} c
 */
function candidateSub(c) {
    if (c.source) {
        const where = c.source.kind === 'library'
            ? [t('comboSourceLibrary'), c.source.name].filter(Boolean).join(' · ')
            : c.source.name;
        const lines = [t('grNodeSource', { source: where })];
        if (c.original_name) lines.push(t('comboOriginalName', { name: c.original_name }));
        return lines.join('\n');
    }
    return [`${c.server}:${c.port}`, String(c.node_type || '').toUpperCase()].filter(Boolean).join(' · ');
}

/** 分组的显示名(大分组按界面语言,服务是品牌名)。 @param {string} name */
const groupLabel = (name) => presetGroupLabel(name);

/** 有服务的大分组(行上有「添加服务」图标)。 @param {string} name */
const hasServices = (name) => (S.view?.services || []).some((s) => s.parent === name);

/**
 * ⭐ 一个分组的状态词:大分组「全部节点 / 已选 N 个节点」;子分组「已选 N 个节点 /
 * 未选择节点 · 沿用「大分组」」。
 * @param {string} name
 */
function statusWord(name) {
    const n = S.draft.get(name)?.size || 0;
    if (n > 0) return t('grPickedCount', { count: String(n) });
    const service = serviceOf(name);
    // 国内大模型没放节点 ⇒ 子分组不生成、规则不出,照默认规则走(国内版直连),不是「沿用大分组」
    if (service?.domestic) return t('grSubDefault');
    return service ? t('grSubEmpty', { parent: groupLabel(service.parent) }) : t('grAllNodes');
}

/**
 * 纯图标的工具按钮(与其它页页头同一种 `proxy-tool-btn`);文字放进悬停提示。
 * @param {string} icon @param {string} label @param {() => void} onClick
 */
function iconButton(icon, label, onClick) {
    const b = /** @type {HTMLButtonElement} */ (el('button', 'proxy-tool-btn relative flex items-center justify-center w-8 h-8 disabled:opacity-50 disabled:pointer-events-none'));
    b.type = 'button';
    b.title = label;
    b.setAttribute('aria-label', label);
    // eslint-disable-next-line no-unsanitized/property -- static icon markup
    b.innerHTML = icon;
    b.addEventListener('click', onClick);
    return b;
}

/**
 * ⭐ 页头:「撤销修改」「保存」两个图标按钮。没有改动时置灰;有未保存的修改 ⇒ 保存图标变强调色,
 * 右上角一个带脉冲光晕的小圆点(与系统设置页服务状态点同一种;减少动态效果时静止),悬停提示写明。
 */
function renderHeader() {
    const header = el('header', 'flex items-center justify-between relative z-10 shrink-0 gap-3');
    // 标题与侧栏同名(page-title-sidebar.test.js 按这段写法认)
    // eslint-disable-next-line no-unsanitized/method -- text escaped
    header.insertAdjacentHTML('afterbegin', `<h2 class="page-title" data-i18n="rulesPage">${escapeHtml(t('rulesPage'))}</h2>`);
    const tools = el('div', 'flex items-center gap-2');
    const dirty = isDirty();
    const undoBtn = iconButton(ICON_UNDO, t('grUndo'), () => { void undo(); });
    undoBtn.disabled = !dirty || S.saving;
    undoBtn.dataset.grUndo = '';
    const saveLabel = S.saving ? t('grSaving') : (dirty ? t('grSaveDirty') : t('grSave'));
    const saveBtn = iconButton(S.saving ? SPINNER : ICON_SAVE, saveLabel, () => { void save(); });
    saveBtn.disabled = !dirty || S.saving;
    saveBtn.dataset.grSave = '';
    if (dirty) {
        saveBtn.classList.add('gr-save--dirty');
        saveBtn.insertAdjacentHTML('beforeend', '<span class="gr-dirty-dot svc-dot svc-dot--pulse" data-gr-dirty aria-hidden="true"><span class="svc-dot__halo"></span><span class="svc-dot__core"></span></span>');
    }
    tools.append(undoBtn, saveBtn);
    header.append(tools);
    return header;
}

/** @type {ReturnType<typeof initCustomDropdown>} */
let targetDropdown;
/** 左栏当前的重画函数(搜索框在顶栏,输入时调它)。 @type {(() => void)|null} */
let repaintLeft = null;

/**
 * 顶部一行:节点分组 / 组合订阅 两个标签 → 目标下拉 → 搜索(平时是放大镜)……
 * 右侧「X节点选择 · 状态词」。
 */
function renderTargetBar() {
    const bar = el('div', 'flex items-center gap-2 shrink-0 min-w-0');
    // eslint-disable-next-line no-unsanitized/property -- labels escaped by pickerTabHtml
    bar.innerHTML = `<div class="flex items-center gap-1 shrink-0">${pickerTabHtml('node_group', t('nodesTabGroups'))}${pickerTabHtml('combo', t('nodesTabCombos'))}</div>`;
    paintPickerTabs(bar, S.cat);
    bar.querySelectorAll('.np-cat').forEach((tab) => {
        tab.addEventListener('click', () => {
            const next = /** @type {'node_group'|'combo'} */ (/** @type {HTMLElement} */ (tab).dataset.cat || 'node_group');
            if (next === S.cat) return;
            const first = S.targets.find((x) => x.kind === next);
            if (!first) {
                S.cat = next;
                render();
                return;
            }
            void switchTarget(targetId(first)).then(() => { S.cat = currentTarget()?.kind || S.cat; render(); });
        });
    });
    const list = S.targets.filter((x) => x.kind === S.cat);
    if (list.length === 0) {
        bar.appendChild(el('span', 'text-xs text-[var(--text-muted)]', t(S.cat === 'combo' ? 'grNoCombos' : 'grNoGroups')));
        return bar;
    }
    const label = (/** @type {Target} */ x) => `${targetName(x)} · ${t('grNodeCount', { count: String(x.nodes) })}${x.file && x.file === S.activeFile ? ` · ${t('grActive')}` : ''}`;
    const wrap = el('div', 'shrink-0');
    wrap.style.width = '18rem';
    // eslint-disable-next-line no-unsanitized/property -- labels escaped by dropdownOption / escapeHtml
    wrap.innerHTML = dropdownShell(
        'gr-target',
        list.map((x) => dropdownOption(targetId(x), label(x))).join(''),
        list.map((x) => `<option value="${escapeHtml(targetId(x))}"${targetId(x) === S.current ? ' selected' : ''}>${escapeHtml(label(x))}</option>`).join(''),
        false,
    );
    bar.appendChild(wrap);
    if (S.view && S.view.candidates.length > 0) {
        // eslint-disable-next-line no-unsanitized/method -- placeholder escaped by searchToggleHtml
        bar.insertAdjacentHTML('beforeend', searchToggleHtml('gr-search', t('comboSearch')));
        const search = /** @type {HTMLInputElement} */ (bar.querySelector('#gr-search'));
        search.value = S.query;
        search.addEventListener('input', () => { S.query = search.value; repaintLeft?.(); });
        bindSearchToggle(search);
    }
    if (S.view && S.draft.has(S.selected)) {
        const title = el('div', 'ml-auto flex items-center gap-1.5 min-w-0 text-sm');
        title.dataset.grPickTitle = '';
        title.append(
            el('span', 'text-[var(--text-primary)] truncate min-w-0', t('grPickFor', { group: groupLabel(S.selected) })),
            el('span', 'text-[var(--text-muted)] shrink-0', '·'),
            el('span', 'text-xs text-[var(--text-muted)] shrink-0', statusWord(S.selected)),
        );
        title.lastElementChild?.setAttribute('data-gr-status', '');
        bar.appendChild(title);
    }
    requestAnimationFrame(() => {
        targetDropdown?.dispose();
        targetDropdown = initCustomDropdown({
            wrapId: 'gr-target-wrap', triggerId: 'gr-target-trigger', menuId: 'gr-target-menu',
            labelId: 'gr-target-label', selectId: 'gr-target',
            onChange: (/** @type {string} */ val) => { void switchTarget(val); },
        });
        targetDropdown?.setValue(S.current);
    });
    return bar;
}

/** 左栏:当前选中分组的节点勾选(工具行一行:国家筛选靠左,全选 / 反选 / 清空靠右)。 */
function renderLeft() {
    const left = el('div', 'flex flex-col gap-2 min-h-0 min-w-0');
    repaintLeft = null;
    const view = S.view;
    const keys = S.draft.get(S.selected);
    if (!view || !keys) return left;
    if (view.candidates.length === 0) {
        // eslint-disable-next-line no-unsanitized/method -- static note (escaped by pickerNoteHtml)
        left.insertAdjacentHTML('beforeend', pickerNoteHtml(t('grNoNodes')));
        return left;
    }
    const tools = el('div', 'flex items-center gap-1.5 shrink-0 min-w-0');
    const countryBar = el('div', 'flex-1 items-center gap-1.5');
    const list = el('div', 'flex-1 min-h-0 overflow-y-auto custom-scrollbar flex flex-col gap-0.5');
    list.dataset.grLeftList = '';
    const countryFilter = createCountryFilter(countryBar, {
        onChange: () => {
            S.country = countryFilter.value;
            repaint();
        },
    });
    const visible = () => {
        const q = S.query.trim().toLowerCase();
        return view.candidates.filter((c) => (!q || `${c.name} ${c.server}`.toLowerCase().includes(q)) && countryFilter.matches(c));
    };
    function repaint() {
        const rows = visible();
        // eslint-disable-next-line no-unsanitized/property -- names / servers escaped by nodeTextHtml / flagHtml / escapeHtml
        list.innerHTML = rows.map((c) => `<label class="np-row w-full px-2 py-1.5 rounded hover:bg-[var(--jiojiopaw-bg-muted)] transition flex items-center gap-2 cursor-pointer">
                ${flagHtml(countryFilter.codeOf(c))}
                <span class="flex-1 min-w-0">${nodeTextHtml(c.name, candidateSub(c))}</span>
                <input type="checkbox" class="paw-check ml-auto" data-gr-key="${escapeHtml(c.key)}"${keys?.has(c.key) ? ' checked' : ''}>
            </label>`).join('') || pickerNoteHtml(t('proxyChainNoResults'));
        list.querySelectorAll('input[data-gr-key]').forEach((node) => {
            const box = /** @type {HTMLInputElement} */ (node);
            box.addEventListener('change', () => {
                const key = box.dataset.grKey || '';
                if (box.checked) keys?.add(key);
                else keys?.delete(key);
                changed();
            });
        });
    }
    tools.appendChild(countryBar);
    const bulkWrap = el('div', 'flex items-center gap-1.5 shrink-0 ml-auto');
    /** @type {Array<[string, () => void]>} */
    const bulk = [
        ['comboSelectAll', () => { for (const c of visible()) keys.add(c.key); }],
        ['comboInvert', () => { for (const c of visible()) { if (keys.has(c.key)) keys.delete(c.key); else keys.add(c.key); } }],
        ['comboClear', () => { for (const c of visible()) keys.delete(c.key); }],
    ];
    for (const [key, act] of bulk) {
        const b = /** @type {HTMLButtonElement} */ (el('button', CHIP, t(key)));
        b.type = 'button';
        b.onclick = () => { act(); repaint(); changed(); };
        bulkWrap.appendChild(b);
    }
    tools.appendChild(bulkWrap);
    left.append(tools, list);
    countryFilter.setNodes(view.candidates, S.country);
    repaint();
    repaintLeft = repaint;
    return left;
}

/** 右栏分组列表(滚动的那一层)。 @returns {HTMLElement|null} */
function rightList() {
    return /** @type {HTMLElement|null} */ (S.mount?.querySelector('[data-gr-list]') || null);
}

/**
 * ⭐ 右栏换新但**保留滚动位置**。以前每勾一个节点右栏整列换新、滚回顶部 ⇒ 正在编辑的子分组跑到
 * 可视区外(截图 3)。
 */
function replaceRight() {
    const right = S.mount?.querySelector('[data-gr-right]');
    if (!right) return;
    const top = rightList()?.scrollTop || 0;
    right.replaceWith(renderRight());
    const list = rightList();
    if (list) list.scrollTop = top;
}

/** 勾选变了:右栏、页头与顶栏的状态词跟着变,左栏不重画(保留滚动位置);右栏同样保留滚动位置。 */
function changed() {
    replaceRight();
    const header = S.mount?.querySelector('header');
    if (header) header.replaceWith(renderHeader());
    const status = S.mount?.querySelector('[data-gr-status]');
    if (status) status.textContent = statusWord(S.selected);
}

/**
 * 选中一个分组编辑(左栏显示它的勾选),只展开它(其余收起);再点一次正在编辑的 ⇒ 收起 / 展开。
 * 大分组收起时它的子分组一起收起(手风琴,见 {@link isOpen});正在编辑它的子分组时点大分组 ⇒ 改为编辑大分组、不收起。
 * @param {string} name
 */
function selectGroup(name) {
    if (S.selected === name) {
        S.expanded = S.expanded.has(name) ? new Set() : new Set([name]);
    } else {
        selectOnly(name);
    }
    render();
}

/**
 * ⭐ 手风琴:只有正在编辑的大分组(选中的是子分组时按它所属的大分组)展开、列出它的子分组;
 * 选中的就是这个大分组、又被再点一次收起了(`S.expanded` 里没有它)⇒ 子分组一起收起,其后的分组顶上来。
 * 其余大分组的子分组一律收起。界面不加任何标记,只改点击行为。
 * @param {string} big
 */
function isOpen(big) {
    const current = serviceOf(S.selected)?.parent || S.selected;
    if (big !== current) return false;
    return S.selected !== big || S.expanded.has(big);
}

/**
 * ⭐ 一个分组的已选节点列表(展开时)+ 失效节点一行(总是显示)。
 * @param {HTMLElement} block @param {string} name
 */
function appendPicked(block, name) {
    const view = /** @type {MembersView} */ (S.view);
    const keys = S.draft.get(name) || new Set();
    if (S.expanded.has(name) && keys.size > 0) {
        const list = el('div', 'flex flex-col gap-0.5 pl-8 pr-1 py-0.5');
        list.dataset.grPicked = name;
        // 按左栏的先后列(以前按勾选先后,两栏对不上)
        for (const c of view.candidates.filter((x) => keys.has(x.key))) {
            const key = c.key;
            const row = el('div', 'flex items-center gap-2 py-0.5 min-w-0');
            // eslint-disable-next-line no-unsanitized/method -- flag URL / name escaped
            row.insertAdjacentHTML('beforeend', `${flagHtml(nodeCountryNow(c.name, c.server))}<span class="text-xs text-[var(--text-secondary)] truncate min-w-0">${escapeHtml(c.name)}</span>`);
            const x = /** @type {HTMLButtonElement} */ (el('button', 'ml-auto shrink-0 p-0.5 text-[var(--text-muted)] hover:text-rose-400 transition-colors'));
            x.type = 'button';
            x.title = t('comboRemove');
            // eslint-disable-next-line no-unsanitized/property -- static icon markup
            x.innerHTML = ICON_REMOVE;
            x.addEventListener('click', () => {
                keys.delete(key);
                // 以前移除正在编辑的分组里的节点要整页重画(两栏滚动、国家筛选全归零);
                // 现在只重画左栏的勾选(列表与滚动不动)+ 右栏
                if (S.selected === name) repaintLeft?.();
                changed();
            });
            row.appendChild(x);
            list.appendChild(row);
        }
        block.appendChild(list);
    }
    const missing = missingOf(name);
    if (missing > 0 && S.released.has(name)) {
        block.appendChild(el('div', 'text-2xs text-[var(--text-muted)] pl-8', t('grMissingReleased', { count: String(missing) })));
    } else if (missing > 0) {
        const line = el('div', 'flex items-center gap-2 pl-8 min-w-0');
        const note = el('span', 'text-2xs text-[var(--text-muted)] min-w-0', t('grMissing', { count: String(missing) }));
        note.title = t('grMissingTip');
        line.appendChild(note);
        // 暂时不在的旧勾选默认一直留着;用户明确不要了才丢(保存时生效)。
        const release = /** @type {HTMLButtonElement} */ (el('button', 'shrink-0 text-2xs text-[var(--text-muted)] hover:text-[var(--text-primary)] underline underline-offset-2 transition-colors', t('grMissingRelease')));
        release.type = 'button';
        release.dataset.grRelease = name;
        release.addEventListener('click', (e) => {
            e.stopPropagation();
            S.released.add(name);
            render();
        });
        line.appendChild(release);
        block.appendChild(line);
    }
}

/**
 * ⭐ 大分组一行:`[图标] 名称 …… [添加服务] [状态词]`。点行(含状态词)⇒ 选中编辑它的节点、
 * 再点收起 / 展开已选节点 —— 与子分组行、没有服务的大分组同一种行为;状态词是纯文字。
 * 有服务的大分组在状态词左侧多一个「添加服务」图标按钮:**只开弹窗,不改选中、不改展开**(事件不冒泡到行)。
 * @param {string} name
 */
function bigBlock(name) {
    const block = el('div', 'flex flex-col gap-0.5');
    block.dataset.grGroup = name;
    const row = el('div', `gr-row gr-row--big flex items-center gap-2 px-2 py-1.5 rounded-md cursor-pointer${S.selected === name ? ' gr-row--selected' : ''}`);
    row.tabIndex = 0;
    row.setAttribute('role', 'button');
    row.setAttribute('aria-pressed', String(S.selected === name));
    // 建了子分组的大分组:展开 / 收起只给读屏(看不见,界面不动)
    if ((S.view?.services || []).some((s) => s.parent === name && S.draft.has(s.name))) {
        row.setAttribute('aria-expanded', String(isOpen(name)));
    }
    row.dataset.grEdit = name;
    const icon = el('span', 'w-4 h-4 shrink-0 flex items-center justify-center text-[var(--text-secondary)]');
    // eslint-disable-next-line no-unsanitized/property -- groupIconHtml only emits constants / whitelisted file names
    icon.innerHTML = groupIconHtml(name);
    row.append(icon, el('span', 'text-sm text-[var(--text-primary)] truncate min-w-0 flex-1', groupLabel(name)));
    if (hasServices(name)) {
        const add = /** @type {HTMLButtonElement} */ (el('button', 'gr-add-service shrink-0 p-0.5 rounded text-[var(--text-muted)] hover:text-[var(--text-primary)] transition-colors'));
        add.type = 'button';
        add.dataset.grAddService = name;
        add.title = t('grAddService');
        add.setAttribute('aria-label', t('grAddService'));
        // eslint-disable-next-line no-unsanitized/property -- static icon markup
        add.innerHTML = ICON_ADD_SERVICE;
        add.addEventListener('click', (e) => {
            e.stopPropagation();
            void openAddServices(name);
        });
        row.appendChild(add);
    }
    const status = el('span', 'shrink-0 px-2 py-0.5 text-2xs text-[var(--text-muted)]', statusWord(name));
    status.dataset.grWord = name;
    row.appendChild(status);
    row.addEventListener('click', () => selectGroup(name));
    row.addEventListener('keydown', (e) => {
        if (e.target !== row || (e.key !== 'Enter' && e.key !== ' ')) return;
        e.preventDefault();
        selectGroup(name);
    });
    block.appendChild(row);
    appendPicked(block, name);
    return block;
}

/**
 * ⭐ 子分组一行(缩进、底色浅一档):`[图标] 名称 …… [N 个节点] [×]`;点一下选中并展开,
 * 再点收起。
 * @param {string} name
 */
function subBlock(name) {
    const keys = S.draft.get(name) || new Set();
    const block = el('div', 'flex flex-col gap-0.5 ml-4');
    block.dataset.grGroup = name;
    // 行与大分组行同一种写法(可聚焦的 role=button + 回车 / 空格),删除 × 是真按钮 ——
    // 以前行是 <button>、× 是嵌在里面的 span,键盘够不到 ×。
    const row = el('div', `gr-row gr-row--sub flex items-center gap-2 w-full text-left px-2 py-1.5 rounded-md cursor-pointer${S.selected === name ? ' gr-row--selected' : ''}`);
    row.tabIndex = 0;
    row.setAttribute('role', 'button');
    row.dataset.grEdit = name;
    row.setAttribute('aria-pressed', String(S.selected === name));
    const icon = el('span', 'w-4 h-4 shrink-0 flex items-center justify-center text-[var(--text-secondary)]');
    // eslint-disable-next-line no-unsanitized/property -- groupIconHtml only emits constants / whitelisted file names
    icon.innerHTML = groupIconHtml(name);
    const count = keys.size > 0 ? t('grNodeCount', { count: String(keys.size) }) : t('grSubNone');
    row.append(icon, el('span', 'text-sm text-[var(--text-primary)] truncate min-w-0 flex-1', groupLabel(name)), el('span', 'text-2xs text-[var(--text-muted)] shrink-0', count));
    row.addEventListener('click', () => selectGroup(name));
    row.addEventListener('keydown', (e) => {
        if (e.target !== row || (e.key !== 'Enter' && e.key !== ' ')) return;
        e.preventDefault();
        selectGroup(name);
    });
    const x = /** @type {HTMLButtonElement} */ (el('button', 'shrink-0 p-0.5 rounded text-[var(--text-muted)] hover:text-rose-400 transition-colors'));
    x.type = 'button';
    x.title = t('grRemoveSub');
    x.setAttribute('aria-label', t('grRemoveSub'));
    x.dataset.grRemoveSub = name;
    // eslint-disable-next-line no-unsanitized/property -- static icon markup
    x.innerHTML = ICON_REMOVE;
    x.addEventListener('click', (e) => { e.stopPropagation(); removeService(name); });
    row.appendChild(x);
    block.appendChild(row);
    appendPicked(block, name);
    return block;
}

/**
 * ⭐ 「添加服务」弹窗:两列「图标 + 服务名」,按名称排序;选中只用强调色描边;已添加的打开时带描边、
 * 显示节点数;取消描边 = 删除这个子分组。确定后进入未保存状态(保存才生效、撤销可撤回),不另弹确认。
 * @param {string} parent
 */
async function openAddServices(parent) {
    const services = (S.view?.services || [])
        .filter((s) => s.parent === parent)
        .sort((a, b) => a.name.localeCompare(b.name, 'en', { sensitivity: 'base' }));
    if (services.length === 0) return;
    const chosen = new Set(services.filter((s) => S.draft.has(s.name)).map((s) => s.name));
    // ⭐ 第 3.2 项:弹窗开着时右栏按勾选实时预览;怎么关的都先撤掉预览层,确定再落草稿。
    const preview = () => {
        S.preview = { parent, chosen: new Set(chosen) };
        repaintRight();
    };
    preview();
    const result = await dialog.open({
        title: t('grAddServiceTitle', { group: groupLabel(parent) }),
        trackChanges: true, // 勾了 / 取消了服务(aria-pressed)之后点外面 / Esc 不关
        size: 'md',
        body: (body, ctx) => {
            // ⭐ 海外服务在上、国内大模型在下,中间一条横线;两段各自按名称排。
            const overseas = services.filter((s) => !s.domestic);
            const domestic = services.filter((s) => s.domestic);
            const grid = el('div', 'grid grid-cols-2 gap-2');
            const domesticGrid = el('div', 'grid grid-cols-2 gap-2');
            for (const s of [...overseas, ...domestic]) {
                const tag = /** @type {HTMLButtonElement} */ (el('button', 'gr-svc flex items-center gap-2 px-2.5 py-2 rounded-md text-left min-w-0'));
                tag.type = 'button';
                tag.dataset.grSvc = s.name;
                const paint = () => {
                    tag.classList.toggle('gr-svc--on', chosen.has(s.name));
                    tag.setAttribute('aria-pressed', String(chosen.has(s.name)));
                };
                const icon = el('span', 'w-4 h-4 shrink-0 flex items-center justify-center');
                // eslint-disable-next-line no-unsanitized/property -- groupIconHtml only emits constants / whitelisted file names
                icon.innerHTML = groupIconHtml(s.name);
                const n = S.draft.get(s.name)?.size || 0;
                tag.append(icon, el('span', 'text-sm text-[var(--text-primary)] truncate min-w-0', n > 0 ? `${s.name} · ${n}` : s.name));
                tag.addEventListener('click', () => {
                    if (chosen.has(s.name)) chosen.delete(s.name);
                    else chosen.add(s.name);
                    paint();
                    preview();
                });
                paint();
                (s.domestic ? domesticGrid : grid).appendChild(tag);
            }
            if (overseas.length > 0) body.appendChild(grid);
            if (overseas.length > 0 && domestic.length > 0) {
                const divider = el('div', 'my-3 border-t border-[var(--jiojiopaw-border-subtle)]');
                divider.dataset.grSvcDivider = '';
                divider.setAttribute('role', 'separator');
                body.appendChild(divider);
            }
            if (domestic.length > 0) body.appendChild(domesticGrid);
            // 回车 = 确定(空格照常切换描边)
            body.addEventListener('keydown', (e) => {
                if (e.key !== 'Enter') return;
                e.preventDefault();
                ctx.close([...chosen]);
            });
        },
        actions: [
            { label: t('cancel'), variant: 'ghost', value: null },
            { label: t('confirm'), variant: 'primary', closeOnClick: false, onClick: (ctx) => ctx.close([...chosen]) },
        ],
    });
    S.preview = null;
    if (!Array.isArray(result)) repaintRight();
    else applyServices(parent, result);
    // 预览把右栏换新了,弹窗记下的「打开前的焦点」(旧的加号按钮)已不在页面上 ⇒ 交还给新的这一个
    /** @type {HTMLElement|null} */ (S.mount?.querySelector(`[data-gr-add-service="${CSS.escape(parent)}"]`) || null)?.focus();
}

/**
 * 弹窗的结果落到草稿:勾上的建子分组(空的)、取消的删掉;新增的第一个选中并展开。
 * @param {string} parent @param {string[]} wanted
 */
function applyServices(parent, wanted) {
    const want = new Set(wanted);
    /** @type {string[]} */
    const added = [];
    for (const s of (S.view?.services || []).filter((x) => x.parent === parent)) {
        if (want.has(s.name) && !S.draft.has(s.name)) {
            S.draft.set(s.name, new Set());
            added.push(s.name);
        } else if (!want.has(s.name) && S.draft.has(s.name)) {
            S.draft.delete(s.name);
            S.expanded.delete(s.name);
            if (S.selected === s.name) selectOnly(parent);
        }
    }
    // 新增的第一个选中、展开,并滚进可视区(以前重画后回到顶部,新子分组可能在可视区外)
    const first = (S.view?.services || []).find((s) => added.includes(s.name));
    if (first) selectOnly(first.name);
    render();
}

/**
 * ⭐ 第 3.2 项 · 预览行:弹窗里勾上、还没确定的子分组。样式区分(虚线、半透明),没有按钮、点不了。
 * @param {string} name
 */
function previewBlock(name) {
    const block = el('div', 'flex flex-col gap-0.5 ml-4');
    block.dataset.grGroup = name;
    block.dataset.grPreview = '';
    const row = el('div', 'gr-row gr-row--sub gr-row--preview flex items-center gap-2 w-full px-2 py-1.5 rounded-md');
    const icon = el('span', 'w-4 h-4 shrink-0 flex items-center justify-center text-[var(--text-secondary)]');
    // eslint-disable-next-line no-unsanitized/property -- groupIconHtml only emits constants / whitelisted file names
    icon.innerHTML = groupIconHtml(name);
    row.append(icon, el('span', 'text-sm text-[var(--text-primary)] truncate min-w-0 flex-1', groupLabel(name)), el('span', 'text-2xs text-[var(--text-muted)] shrink-0', t('grSubNone')));
    block.appendChild(row);
    return block;
}

/** 只重画右栏(弹窗开着时的实时预览;左栏与页头不动;保留滚动位置)。 */
function repaintRight() {
    replaceRight();
}

/** 右栏:大分组(固定)+ 建了的服务子分组(挂在大分组下)。 */
function renderRight() {
    const right = el('div', 'flex flex-col min-h-0 min-w-0 rounded-lg border border-[var(--jiojiopaw-border-default)]');
    right.dataset.grRight = '';
    const head = el('div', 'flex items-center justify-between gap-2 px-3 py-2 border-b border-[var(--jiojiopaw-border-default)] shrink-0');
    const fixed = el('span', 'flex items-center gap-1 text-2xs text-[var(--text-muted)] shrink-0');
    fixed.dataset.grRulesFixed = '';
    fixed.title = t('grRulesFixedTip');
    fixed.appendChild(el('span', '', t('grRulesFixed')));
    // eslint-disable-next-line no-unsanitized/method -- static icon markup
    fixed.insertAdjacentHTML('beforeend', ICON_INFO);
    head.append(el('span', 'text-xs text-[var(--text-secondary)]', t('grGroupsTitle')), fixed);
    const list = el('div', 'flex-1 min-h-0 overflow-y-auto custom-scrollbar p-2 flex flex-col gap-1');
    list.dataset.grList = '';
    // ⭐ 点击某一个大分组,其他分组底部对齐,凸显当前编辑的分组:正在编辑的分组
    // (选中的是子分组时按它所属的大分组)连同它的子分组留在原位,其后的分组整体沉到列表底部,中间的空白
    // 留给它新添加的子分组。顺序不变、不跳动;内容放不下时空白自然消失,列表照常滚动。
    // ⭐ 手风琴(`isOpen`):只有展开的那个大分组列出子分组;再点收起 ⇒ 子分组收起、其后的分组不再沉底。
    const current = serviceOf(S.selected)?.parent || S.selected;
    let pushNext = false;
    for (const big of bigGroups()) {
        const open = isOpen(big);
        const block = bigBlock(big);
        if (pushNext) {
            block.classList.add('gr-push-rest');
            block.dataset.grPushRest = '';
            pushNext = false;
        }
        list.appendChild(block);
        // ⭐ 第 3.2 项:「添加服务」弹窗开着时,这个大分组下按弹窗里的勾选显示(实时预览,收起着也显示);
        // 草稿里没有的是预览行(虚线、半透明,点不了),取消了描边的已建子分组暂时不显示。
        const preview = S.preview?.parent === big ? S.preview.chosen : null;
        if (preview || open) {
            for (const s of (S.view?.services || []).filter((x) => x.parent === big && (preview ? preview.has(x.name) : S.draft.has(x.name)))) {
                list.appendChild(S.draft.has(s.name) ? subBlock(s.name) : previewBlock(s.name));
            }
        }
        if (big === current && open) pushNext = true;
    }
    right.append(head, list);
    return right;
}

/** 没有节点分组也没有组合订阅:一句状态 + 两个动作按钮。 */
function renderEmpty() {
    const box = el('div', 'flex flex-col items-center gap-3 py-8');
    box.appendChild(el('div', 'text-sm text-[var(--text-muted)]', S.loadError || t('grNoTargets')));
    if (S.loadError) return box;
    const row = el('div', 'flex items-center gap-2');
    const go = /** @type {HTMLButtonElement} */ (el('button', 'btn-ghost', t('grGoImport')));
    go.type = 'button';
    go.dataset.grGoImport = '';
    go.addEventListener('click', () => {
        /** @type {HTMLElement|null} */ (document.querySelector('[data-nav="nodes"]'))?.click();
        requestAnimationFrame(() => { /** @type {HTMLElement|null} */ (document.getElementById('nodes-tab-groups'))?.click(); });
    });
    const combo = /** @type {HTMLButtonElement} */ (el('button', 'btn-primary', t('grGoNewCombo')));
    combo.type = 'button';
    combo.dataset.grGoNewCombo = '';
    combo.addEventListener('click', () => { void newCombo(); });
    row.append(go, combo);
    box.appendChild(row);
    return box;
}

/** 新建组合订阅(与节点组合页同一个编辑器);存好后目标列表重读。 */
async function newCombo() {
    try {
        const { openComboEditor } = await import('../settings/combo-editor.js');
        const result = await openComboEditor({});
        if (!result) return;
        Bus.emit(Events.PROFILES_CHANGED);
    } catch (err) {
        showNotification(withDetail(t('comboSaveFailed'), err), 'error');
    }
}

function render() {
    const mount = S.mount;
    if (!mount) return;
    // ⭐ 同一个目标重画(选分组、删子分组、添加服务确定、撤销…)保留两栏的滚动位置;换了目标从头开始。
    const sameTarget = S.renderedFor === S.current;
    const leftTop = sameTarget ? (/** @type {HTMLElement|null} */ (mount.querySelector('[data-gr-left-list]'))?.scrollTop || 0) : 0;
    const rightTop = sameTarget ? (rightList()?.scrollTop || 0) : 0;
    targetDropdown?.dispose();
    targetDropdown = undefined;
    repaintLeft = null;
    mount.replaceChildren();
    mount.appendChild(renderHeader());
    if (S.loading && !S.view) {
        // eslint-disable-next-line no-unsanitized/method -- static note
        mount.insertAdjacentHTML('beforeend', pickerNoteHtml(t('comboLoading')));
        return;
    }
    if (S.targets.length === 0) {
        mount.appendChild(renderEmpty());
        return;
    }
    mount.appendChild(renderTargetBar());
    if (S.loadError) {
        mount.appendChild(el('div', 'text-xs text-[var(--jiojiopaw-color-danger)]', S.loadError));
        return;
    }
    if (!S.view || currentTarget()?.kind !== S.cat) return;
    const split = el('div', 'grid gap-3 flex-1 min-h-0');
    split.style.gridTemplateColumns = 'minmax(0, 1fr) minmax(300px, 380px)';
    split.append(renderLeft(), renderRight());
    mount.appendChild(split);
    S.renderedFor = S.current;
    const leftList = /** @type {HTMLElement|null} */ (mount.querySelector('[data-gr-left-list]'));
    if (leftList) leftList.scrollTop = leftTop;
    const list = rightList();
    if (list) list.scrollTop = rightTop;
    // 选中变了 ⇒ 把它滚进右栏可视区(已在可视区就不动)
    if (S.revealSelected) {
        S.revealSelected = false;
        const block = list?.querySelector(`[data-gr-group="${CSS.escape(S.selected)}"]`);
        if (block && typeof block.scrollIntoView === 'function') block.scrollIntoView({ block: 'nearest' });
    }
}

// ── 入口 ─────────────────────────────────────────────────────────────────

function bindListeners() {
    if (S.listenersBound) return;
    S.listenersBound = true;
    // 节点、分组、组合变了 ⇒ 页面可见且没有未保存的改动就重读,否则等下次进页面。
    Bus.on(Events.PROFILES_CHANGED, () => {
        S.stale = true;
        if (S.mount && !S.mount.classList.contains('hidden') && !isDirty() && !S.saving) void reload();
    });
}

/**
 * ⭐ M6 · 从别的页跳过来(节点组合页的「分组成员」、代理页分组头右键):选好那一份与那个分组。
 * @param {{ target: MemberTarget, group?: string }} opts
 */
export async function openGroupRules(opts) {
    S.pending = opts;
    const nav = /** @type {HTMLElement|null} */ (document.querySelector('[data-nav="rules"]'));
    if (nav) nav.click();
    else await renderGroupRulesPage();
}

/** 进入页面(导航)。 */
export async function renderGroupRulesPage() {
    const container = document.querySelector('[data-page="rules"]');
    if (!(container instanceof HTMLElement)) return;
    S.mount = container;
    bindListeners();
    if (S.pending && isDirty() && memberTargetId(S.pending.target) !== S.current && !(await confirmDiscard())) {
        S.pending = null;
        render();
        return;
    }
    await reload({ keepDraft: true });
}

/** 仅测试:页面状态与几个内部函数。 */
export const __test = { S, render, reload, save, addService, removeService, applyServices, isDirty, switchTarget };
