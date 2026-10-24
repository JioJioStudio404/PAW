// @ts-check
/**
 * ⭐ 「IP 优选」页:WARP 经前置节点(Cloudflare IP 页与 WARP 页都已删去)。
 *
 * - 左右分栏:左栏选前置节点(来源标签 + 下拉 + 搜索 + 国家筛选,与组合订阅 / 链式代理共用
 *   `ui/node-picker.js` 的外观),右栏结果表。
 * - ⭐⭐ 生成的订阅里放前 N 个入口(生成数量,默认 5、最多 10),每个节点一个账号;在代理节点页选节点、
 *   测速,和普通订阅一样。结果表「节点」列是进了订阅的那几个的名字(「WARP · 3」);订阅里的这次没通过 ⇒ 顶上一行
 *   「不可用」。已有任务的「开始」只记结果,订阅不动 ⇒ 点了会有变化时「更新订阅」可点。程序不替用户重测。
 * - 问题 1:切走再回来不重画左栏(候选只在订阅 / 节点库变了时重取);问题 2:右侧只显示**当前选中的
 *   前置节点**自己的结果(这次刚测的 > 它的任务里存的 > 无结果)。
 * - 测速进度不加行(页面不跳动):结果表卡片上边 2 像素进度线,页头预计文字那一格原地换成计数。
 * - 节点身份用 key(指纹的哈希),凭据不进前端;WARP 账号的私钥与令牌不出 Rust。
 * - 设置按任务保存在后端(`ipopt_settings` / `ipopt_save_settings`),前端不存。
 * - 页面里没有说明文字(10-08 界面四规矩):只有状态词与动作按钮。
 * @module ui/ip-optimize
 */
import { COMMANDS } from '@jiojiopaw/shared';
import { invoke, listen } from '../api.js';
import { currentLang, t } from '../i18n.js';
import { Bus, Events } from './events.js';
import * as dialog from './overlay/dialog.js';
import { initCustomDropdown } from './dropdown.js';
import { showNotification } from './notifications.js';
import { isLinux } from './platform.js';
import { appStore } from './state.js';
import { errorText, withDetail } from '../utils/error-text.js';
import { formatBytes, getLatencyClass } from '../utils/format.js';
import { flagUrl } from '../utils/region.js';
import { CF_COLOS } from './cf-colos.js';
import {
    CHIP, CHIP_ON, bindSearchToggle, createCountryFilter, dropdownOption, dropdownShell, escapeHtml, nodeTextHtml,
    paintPickerTabs, pickerNoteHtml, pickerTabHtml, searchToggleHtml,
} from './node-picker.js';

/** 后端事件名(`ip_optimize::commands::EVT_*`、`auto_register::EVT_ACCOUNTS`)。 */
export const EVT_PROGRESS = 'ipopt-progress';
export const EVT_FINISHED = 'ipopt-finished';
export const EVT_ACCOUNTS = 'warp-accounts-changed';

/** 设置弹窗开着时,账号 / 授权码变了要刷的那一处(弹窗关了 ⇒ null)。 @type {(() => void)|null} */
let onAccountsChanged = null;

/**
 * @typedef {'front'} Page
 * @typedef {{ kind: 'library' } | { kind: 'profile', profile: string }} Origin
 * @typedef {{ origin: Origin, key: string }} PickRef
 * @typedef {PickRef & { name: string }} Picked
 * @typedef {{ key: string, name: string, node_type: string, server: string, port: number, group?: string|null, eligible: boolean, unusable: boolean }} Candidate
 * @typedef {{ rank: number, address: string, colo?: string|null, latency_ms: number, speed_bps?: number|null, download_error?: string|null }} Row
 * @typedef {{ run_id: string, page: Page, ok: boolean, error?: string|null, rows: Row[], front?: PickRef|null, task_id?: string|null }} Finished
 * @typedef {{ number: number, name: string, address: string, unusable: boolean }} NodeView
 * @typedef {{ id: string, page: Page, name: string, file: string, lost: boolean, settings: any, last_at?: number|null, rows: Row[], front?: PickRef|null, origin?: Origin|null, colo?: string|null, excluded?: number, nodes?: NodeView[], can_update?: boolean, front_name?: string|null, created?: number }} Task
 * @typedef {{ role: string, state: string, plus: boolean, cooldown_secs?: number|null }} Account
 * @typedef {{ accounts: Account[], registered: number, plus: number, total: number, licenses: { valid: number, pending: number }, auto?: boolean|null, cooldown_secs?: number|null, unbound?: boolean }} WarpStatus
 * @typedef {'link'|'file'|'library'} SourceKind
 */

/** @type {readonly Page[]} */
const PAGES = ['front'];
/** 左栏选节点的用途(后端 `PickRole`)。 */
const ROLE = 'front_warp';

/** 页面状态(模块级:切页回来原样复原)。 */
const S = {
    /** @type {Page} */
    page: 'front',
    /** @type {Task[]} */
    tasks: [],
    /** 每页当前的测速设置(当前任务的,或这一页的默认)。 @type {Record<Page, any>} */
    prefs: { front: null },
    /** 左栏选中的前置节点。 @type {{ front: Picked|null }} */
    pick: { front: null },
    /** 从订阅卡片「重新绑定」过来时盯住的任务。 @type {Record<Page, string|null>} */
    focus: { front: null },
    running: false,
    /** @type {string|null} */
    runId: null,
    /** @type {Page|null} */
    runPage: null,
    /** @type {{ phase: string, done: number, total: number }|null} */
    progress: null,
    /** 每页最近一次运行的结束结果。 @type {Record<Page, Finished|null>} */
    finished: { front: null },
    /** @type {Account[]} */
    accounts: [],
    /** 账号汇总、授权码个数、自动注册与全局冷却。 @type {WarpStatus|null} */
    warp: null,
    /** `combo_sources` 的结果(节点分组 + 订阅;优选订阅后端已排除)。 @type {any[]} */
    sources: [],
    /** 左栏的来源选择;`group` = 「节点分组」下拉选中的分组(还没选 ⇒ null,见 `pickLibraryGroup`)。
     *  @type {{ cat: SourceKind, link: number, file: number, query: string, group: string|null }} */
    src: { cat: 'link', link: -1, file: -1, query: '', group: null },
    /** 候选缓存:`${originKey}`。 @type {Map<string, Candidate[]>} */
    candidates: new Map(),
    /** 读不出的来源:`${originKey}` → 原因。 @type {Map<string, string>} */
    candidateErrors: new Map(),
    /** 问题 1:左栏画过了、来源列表的样子(没变 ⇒ 回到页面不重画左栏)。 */
    leftSig: '',
    /** 订阅 / 节点库变了(候选要重取)⇒ 下次进页面重画左栏。 */
    leftStale: true,
};

/** @type {HTMLElement|null} */
let root = null;
let listening = false;
/** 左栏下拉的全局监听,重画左栏时释放。 @type {Array<() => void>} */
let leftCleanups = [];
/** 每画一次左栏加一;读完候选回来时已不是最新一次 ⇒ 不画。 */
let leftGeneration = 0;

// ───────────────────────────── 小工具 ─────────────────────────────

/** @param {Origin} origin */
export function originKey(origin) {
    return origin.kind === 'library' ? 'library' : `profile:${origin.profile}`;
}

/** @param {any} option @returns {Origin} */
function originOf(option) {
    return option.kind === 'library' ? { kind: 'library' } : { kind: 'profile', profile: String(option.profile || '') };
}

/** @param {PickRef|null|undefined} a @param {PickRef|null|undefined} b */
function samePick(a, b) {
    return !!a && !!b && a.key === b.key && originKey(a.origin) === originKey(b.origin);
}

/** @param {Picked|null} p @returns {PickRef|null} */
function pickRef(p) {
    return p ? { origin: p.origin, key: p.key } : null;
}

/** @param {string} tag @param {string} [className] @param {string} [text] */
function el(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined) node.textContent = text;
    return node;
}

/** @param {string} id */
function byId(id) {
    return /** @type {HTMLElement|null} */ (root?.querySelector(`#${id}`) ?? null);
}

const isZh = () => String(currentLang || '').toLowerCase().startsWith('zh');


/** @param {string|null|undefined} colo @returns {{ cc: string|null, text: string }} */
export function coloLabel(colo) {
    const code = String(colo || '').toUpperCase();
    const hit = CF_COLOS[code];
    if (!hit) return { cc: null, text: code || '—' };
    return { cc: hit[0], text: isZh() ? hit[1] : hit[2] };
}

/** 字节 / 秒 → 「12.3 MB/s」。 @param {number|null|undefined} bps */
export function speedText(bps) {
    if (!bps || bps <= 0) return '—';
    return `${(bps / (1024 * 1024)).toFixed(1)} MB/s`;
}

/** 预筛与准备大约要几秒(实测预筛 128 个约 6 秒,留足余量)。 */
const PREPARE_SECS = 60;
/** 每个入口真连 3 次 + 读一次机房大约要几秒(真连的是预筛通过的,连不上的已经去掉)。 */
const ENTRY_SECS = 4;
/** 前 N 之外多测几个(后端 `EXTRA_CANDIDATES`)。 */
const EXTRA = 3;

/**
 * 页头的预计(§7.3):准备 + 前 N + 3 个入口的真连 + 测下载(打开时前 N + 3 个,前两名相差不到 10% 各补测一次)的上限;
 * 流量按下载上限算(走前置节点)。
 * @param {Page} _page @param {any} s
 */
export function estimateText(_page, s) {
    if (!s) return '';
    const entries = Math.min(10, Math.max(1, Number(s.nodes) || 5)) + EXTRA;
    const downloads = s.download ? entries + 2 : 0;
    const secs = PREPARE_SECS + entries * ENTRY_SECS + downloads * Number(s.cap_secs || 0);
    const parts = [t('ipoptEstMinutes', { n: String(Math.ceil(secs / 60)) })];
    if (s.download) parts.push(t('ipoptEstTraffic', { mb: String(downloads * Number(s.cap_mb || 0)) }));
    return parts.join(' · ');
}

/** 进度线的位置:各阶段占一段(快筛最长)。 @param {{ phase: string, done: number, total: number }|null} p */
export function progressFraction(p) {
    if (!p) return 0;
    /** @type {Record<string, [number, number]>} */
    const BAND = { prepare: [0, 0.03], screen: [0.03, 0.4], connect: [0.4, 0.75], download: [0.75, 1] };
    const [lo, hi] = BAND[p.phase] || [0, 1];
    const f = p.total > 0 ? Math.min(1, p.done / p.total) : 0;
    return lo + (hi - lo) * f;
}

/** 后端拒绝开跑的机器码:Linux 上开着 TUN(`commands::TUN_ON`)。 */
export const TUN_ON = 'tun-on';

/**
 * ⭐ Linux 不绑物理网卡,开着 TUN 时探测流量会被 TUN 截走、结果不可用 ⇒ 优选整页不能开始(先关 TUN)。
 * 后端同样拒绝(`commands::tun_blocks_probe`);这里只是让页头先说清楚、「开始」先置灰。
 * @param {boolean} [linux] @param {boolean} [tunOn]
 */
export function tunBlocksProbe(linux = isLinux(), tunOn = appStore.get('isTunEnabled') === true) {
    return linux && tunOn;
}

/**
 * 下载测速没完成的原因(后端 `download::DownloadFailure::code`)→ 状态提示里的一句话。
 * @param {string} code @returns {string}
 */
export function downloadErrorText(code) {
    const [kind, value] = String(code).split(':');
    const reason = kind === 'status' ? t('ipoptDlStatus', { code: value || '' })
        : kind === 'short' ? t('ipoptDlShort', { size: formatBytes(Number(value) || 0) })
            : kind === 'timing' ? t('ipoptDlTiming')
                : kind === 'timeout' ? t('ipoptDlTimeout')
                    : kind === 'connect' ? t('ipoptDlConnect') : t('ipoptDlInterrupted');
    return t('ipoptDlIncomplete', { reason });
}

/** 结束结果的机器码 → 状态词。 @param {string|null|undefined} code */
export function errorWord(code) {
    switch (code) {
        case 'cancelled': return t('ipoptErrCancelled');
        case 'aborted': return t('ipoptErrAborted');
        case 'busy': return t('ipoptErrBusy');
        case 'ineligible': return t('ipoptErrIneligible');
        case 'front-unusable': return t('ipoptErrFrontUnusable');
        case 'warp-rate-limited': return t('ipoptAcctLimited', { time: '' }).replace(/\s*·\s*$/, '');
        case 'commit-failed': return t('ipoptErrCommit');
        case 'front-lost': return t('ipoptSourceLost');
        case 'accounts-pending': return t('ipoptAcctRegistering');
        case TUN_ON: return t('ipoptErrTunOn');
        default: return t('ipoptErrFailed');
    }
}

// ───────────────────────────── 任务与账号 ─────────────────────────────

/** 当前页对应的任务:盯住的 > 按左栏选择认出的。 @param {Page} page @returns {Task|null} */
export function currentTask(page) {
    const focus = S.focus[page];
    if (focus) {
        const hit = S.tasks.find((x) => x.id === focus);
        if (hit) return hit;
    }
    const pick = S.pick.front;
    return pick ? S.tasks.find((x) => x.page === 'front' && samePick(x.front, pick)) || null : null;
}

async function reloadTasks() {
    try {
        S.tasks = /** @type {Task[]} */ (await invoke(COMMANDS.IP_OPTIMIZE.IPOPT_TASKS));
    } catch {
        S.tasks = [];
    }
}

/** @param {Page} page */
async function loadSettings(page) {
    const task = currentTask(page);
    try {
        S.prefs[page] = await invoke(COMMANDS.IP_OPTIMIZE.IPOPT_SETTINGS, { page, taskId: task?.id ?? null });
    } catch {
        S.prefs[page] = null;
    }
}

/** @param {Page} page @param {any} prefs */
async function saveSettings(page, prefs) {
    const task = currentTask(page);
    S.prefs[page] = await invoke(COMMANDS.IP_OPTIMIZE.IPOPT_SAVE_SETTINGS, { page, taskId: task?.id ?? null, settings: prefs });
}

async function reloadAccounts() {
    try {
        S.warp = /** @type {WarpStatus} */ (await invoke(COMMANDS.IP_OPTIMIZE.WARP_STATUS));
        S.accounts = Array.isArray(S.warp?.accounts) ? S.warp.accounts : [];
    } catch {
        S.warp = null;
        S.accounts = [];
    }
}

/** @param {number} secs */
function clockAfter(secs) {
    const until = new Date(Date.now() + secs * 1000);
    return `${String(until.getHours()).padStart(2, '0')}:${String(until.getMinutes()).padStart(2, '0')}`;
}

/**
 * WARP 账号的徽标:一次只显示最要紧的一种。账号由后台逐步自动注册(失效的也会补上),这里只剩注销未完成、
 * 全局冷却、测速账号结果未知、授权码绑不上(还有空位却有账号没升 WARP+,§9.2 #18)。
 * @param {WarpStatus|null} [status]
 * @returns {{ text: string, actions: Array<[string, () => Promise<void>, string?]>, blocksStart: boolean }|null}
 */
export function accountIssue(status = S.warp, need = nodesWanted()) {
    const accounts = status?.accounts || [];
    if (accounts.some((a) => a.state === 'delete_pending')) {
        return {
            text: t('ipoptAcctDeletePending'),
            actions: [
                [t('ipoptRetryDeregister'), () => deregister(true)],
                [t('ipoptRemoveLocal'), async () => { await invoke(COMMANDS.IP_OPTIMIZE.WARP_REMOVE_LOCAL); }, 'ghost'],
            ],
            blocksStart: false,
        };
    }
    const test = accounts.find((a) => a.role === 'test');
    const ready = accountsReady(accounts, need);
    // ⭐ 注册只由用户点「注册」开始(打开页面不注册;注销后也要再点一次)。
    if (!ready.ok && status?.auto !== true) {
        return {
            text: t('ipoptAcctNotRegistered'),
            actions: [[t('ipoptRegister'), async () => { await invoke(COMMANDS.IP_OPTIMIZE.WARP_AUTO_ENABLE); }]],
            blocksStart: true,
        };
    }
    const cooldown = Number(status?.cooldown_secs) || 0;
    if (cooldown > 0) {
        return { text: t('ipoptAcctLimited', { time: clockAfter(cooldown) }), actions: [], blocksStart: !ready.ok };
    }
    if (test && (test.state === 'unknown' || test.state === 'registering')) {
        return {
            text: t('ipoptAcctUnknown'),
            actions: [[t('ipoptRetry'), async () => { await invoke(COMMANDS.IP_OPTIMIZE.WARP_REGISTER); }]],
            blocksStart: true,
        };
    }
    // ⭐ 本次要用的账号没齐 ⇒ 不能开始(否则「要 5 个只出来 2 个」);其余账号照常在后台补。
    if (!ready.ok) {
        return { text: t('ipoptAcctRegisteringCount', { done: String(ready.done), total: String(ready.total) }), actions: [], blocksStart: true };
    }
    if (status?.unbound) {
        return { text: t('ipoptAcctPartial'), actions: [[t('ipoptRetry'), async () => { await invoke(COMMANDS.IP_OPTIMIZE.WARP_RETRY_BIND); }]], blocksStart: false };
    }
    return null;
}

/** 本次的「生成数量」(1–10,默认 5)。 @param {Page} [page] */
function nodesWanted(page = S.page) {
    return Math.min(NODES_MAX, Math.max(1, Number(S.prefs[page]?.nodes) || NODES_DEFAULT));
}

/**
 * 「开始」要的账号齐了没有:测速账号 + 生成数量个节点账号都已注册。账号表还没读到(空)⇒ 不拦。
 * @param {Account[]} accounts @param {number} need
 * @returns {{ ok: boolean, done: number, total: number }}
 */
export function accountsReady(accounts, need) {
    if (accounts.length === 0) return { ok: true, done: 0, total: 0 };
    const registered = (/** @type {Account} */ a) => a.state === 'registered';
    const test = accounts.some((a) => a.role === 'test' && registered(a)) ? 1 : 0;
    const nodes = accounts.filter((a) => a.role.startsWith('node-') && registered(a)).length;
    const done = test + Math.min(nodes, need);
    return { ok: done === 1 + need, done, total: 1 + need };
}

/**
 * 设置弹窗「WARP 账号」一行的状态词:还在补齐 ⇒「已注册 7 / 11 · WARP+ 7」;都注册好 ⇒「WARP+ 7 / 11」或「免费」。
 * @param {WarpStatus|null} status
 */
export function accountWord(status) {
    if (!status) return '';
    const total = Number(status.total) || 0;
    const registered = Number(status.registered) || 0;
    const plus = Number(status.plus) || 0;
    if (registered < total) return t('ipoptAcctProgress', { done: String(registered), total: String(total), plus: String(plus) });
    return plus > 0 ? t('ipoptAcctPlusCount', { plus: String(plus), total: String(total) }) : t('ipoptFree');
}

/** 授权码个数的状态词:「有效 2 个 · 待验证 1 个」。 @param {WarpStatus|null} status */
export function licenseWord(status) {
    const valid = Number(status?.licenses?.valid) || 0;
    const pending = Number(status?.licenses?.pending) || 0;
    const parts = [t('ipoptLicenseCount', { n: String(valid) })];
    if (pending > 0) parts.push(t('ipoptLicensePending', { n: String(pending) }));
    return parts.join(' · ');
}

/** 录入授权码的结论(后端机器码)→ 提示的 i18n 键;认不出的 = 操作失败。 */
const LICENSE_NOTE = Object.freeze({
    'bound': 'ipoptLicenseBound',
    'pending': 'ipoptLicensePendingWord',
    'license-limit': 'ipoptLicenseLimit',
    // ⭐ Cloudflare 接受了码、读回仍不是 WARP+ —— 以前被说成「名额已满」
    'not-plus': 'ipoptLicenseNotPlus',
    'invalid-license': 'ipoptLicenseInvalid',
});

/** @param {string} result @returns {string} */
export function licenseNoteKey(result) {
    return /** @type {Record<string, string>} */ (LICENSE_NOTE)[result] || 'ipoptActionFailed';
}

/** 注销全部 PAW 注册的 WARP 账号(§4.2:先撤引用,再删远端,最后删本地)。 @param {boolean} confirmed */
async function deregister(confirmed) {
    if (!confirmed) {
        const ok = await dialog.confirm({
            title: t('ipoptDeregister'),
            message: t('ipoptDeregisterConfirm'),
            confirmLabel: t('ipoptDeregister'),
            cancelLabel: t('cancel'),
            danger: true,
        });
        if (!ok) return;
    }
    const result = /** @type {any} */ (await invoke(COMMANDS.IP_OPTIMIZE.WARP_DEREGISTER, { confirmed: true }));
    await Promise.all([reloadAccounts(), reloadTasks()]);
    if (!result?.pending?.length) showNotification(t('ipoptDeregistered'), 'success');
}

// ───────────────────────────── 事件 ─────────────────────────────

function ensureListening() {
    if (listening) return;
    listening = true;
    void listen(EVT_PROGRESS, (/** @type {any} */ e) => {
        if (!S.running) return;
        S.progress = e.payload;
        paintProgress();
    });
    // 后台注册好一个账号 / 绑上授权码 ⇒ 页头与设置弹窗里的个数跟着变
    void listen(EVT_ACCOUNTS, () => {
        void reloadAccounts().then(() => {
            if (root && !root.classList.contains('hidden')) paintHeader();
            onAccountsChanged?.();
        });
    });
    // Linux:TUN 一开一关,页头的「开启 TUN 时不可用」与「开始」跟着变
    appStore.subscribe('isTunEnabled', () => {
        if (root && !root.classList.contains('hidden')) paintHeader();
    });
    // 问题 1:订阅 / 节点库真的变了才重取候选(下次进页面重画左栏)
    Bus.on(Events.PROFILES_CHANGED, () => {
        S.candidates.clear();
        S.candidateErrors.clear();
        S.leftStale = true;
    });
    void listen(EVT_FINISHED, (/** @type {any} */ e) => {
        const f = /** @type {Finished} */ (e.payload);
        if (!f) return;
        S.running = false;
        S.progress = null;
        S.finished[f.page] = f;
        if (!f.ok && f.error && f.error !== 'cancelled' && root && !root.classList.contains('hidden')) {
            showNotification(errorWord(f.error), 'warning');
        }
        void reloadTasks().then(() => Promise.all([reloadAccounts(), loadSettings(S.page)])).then(paint);
    });
}

/**
 * 订阅卡片的「重新绑定」:打开这个任务所在的子页并盯住它(页头显示「源节点失效」+「重新绑定」)。
 * @param {Task} task
 */
export function openForTask(task) {
    S.page = task.page;
    S.focus[task.page] = task.id;
    /** @type {HTMLElement|null} */
    const nav = document.querySelector('[data-nav="ipopt"]');
    nav?.click();
}

// ───────────────────────────── 骨架 ─────────────────────────────

const ICON = {
    // 状态列:规则的勾与叉(颜色由外层的语义色给)
    check: '<svg class="w-4 h-4" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M20 6 9 17l-5-5"/></svg>',
    cross: '<svg class="w-4 h-4" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M18 6 6 18M6 6l12 12"/></svg>',
    start: '<svg class="w-4 h-4" viewBox="0 0 24 24"><path d="M8 5v14l11-7z" fill="currentColor"/></svg>',
    stop: '<svg class="w-4 h-4" viewBox="0 0 24 24"><rect x="6" y="6" width="12" height="12" rx="1.5" fill="currentColor"/></svg>',
    gen: '<svg class="w-4 h-4" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M14.5 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7.5L14.5 2z"/><polyline points="14 2 14 8 20 8"/><line x1="12" y1="18" x2="12" y2="12"/><line x1="9" y1="15" x2="15" y2="15"/></svg>',
    gear: '<svg class="w-4 h-4" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="3"/><path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 0 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 0 1-4 0v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 0 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 0 1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 0 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 0 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 0 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9a1.65 1.65 0 0 0 1.51 1H21a2 2 0 0 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z"/></svg>',
    reverify: '<svg class="w-3.5 h-3.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 12a9 9 0 1 1-2.64-6.36"/><polyline points="21 3 21 9 15 9"/></svg>',
};
const TOOL = 'proxy-tool-btn flex items-center justify-center w-8 h-8 disabled:opacity-40 disabled:pointer-events-none';
const BTN = 'px-2.5 py-1 rounded-md text-xs border border-[var(--jiojiopaw-border-strong)] text-[var(--text-secondary)] hover:text-[var(--text-primary)] transition-colors';

function build() {
    if (!root) return;
    // eslint-disable-next-line no-unsanitized/property -- static markup; translated labels escaped by escapeHtml
    root.innerHTML = `
        <header class="flex items-center gap-3 flex-wrap relative z-10 shrink-0 min-h-8">
            <h2 class="page-title">${escapeHtml(t('ipoptPage'))}</h2>
            <span id="ipopt-badge" class="hidden px-2 py-0.5 rounded-full text-xs"></span>
            <span id="ipopt-badge-actions" class="flex items-center gap-1.5"></span>
            <span id="ipopt-excluded" class="hidden flex items-center gap-1.5 text-xs text-[var(--text-muted)]">
                <span id="ipopt-excluded-text" class="tabular-nums"></span>
                <button id="ipopt-restore" type="button" class="${BTN}">${escapeHtml(t('ipoptRestore'))}</button>
            </span>
            <div class="ml-auto flex items-center gap-2">
                <label id="ipopt-dl" class="flex items-center gap-1.5 text-xs text-[var(--text-secondary)] cursor-pointer select-none">
                    <span class="ios-switch"><input type="checkbox" id="ipopt-dl-toggle"><span class="switch-slider"></span></span>
                    <span>${escapeHtml(t('ipoptDownload'))}</span>
                </label>
                <span id="ipopt-est" class="text-xs text-[var(--text-muted)] tabular-nums text-right min-w-[12rem] whitespace-nowrap"></span>
                <button id="ipopt-start" type="button" class="${TOOL}" title="${escapeHtml(t('ipoptStart'))}">${ICON.start}</button>
                <button id="ipopt-stop" type="button" class="${TOOL} hidden" title="${escapeHtml(t('ipoptStop'))}">${ICON.stop}</button>
                <button id="ipopt-gen" type="button" class="${TOOL}" title="${escapeHtml(t('ipoptGenerate'))}">${ICON.gen}</button>
                <button id="ipopt-set" type="button" class="${TOOL}" title="${escapeHtml(t('ipoptSettings'))}">${ICON.gear}</button>
            </div>
        </header>
        <div id="ipopt-body" class="flex-1 min-h-0 grid gap-3 relative z-10">
            <div id="ipopt-left" class="min-h-0 min-w-0 flex flex-col gap-2 p-2.5 rounded-lg border border-[var(--jiojiopaw-border-default)] bg-[var(--jiojiopaw-bg-subtle)] overflow-hidden"></div>
            <div class="relative min-h-0 min-w-0 flex flex-col rounded-lg border border-[var(--jiojiopaw-border-default)] bg-[var(--jiojiopaw-bg-subtle)] overflow-hidden">
                <span id="ipopt-edge" class="absolute left-0 right-0 top-0 h-[2px] hidden"><i class="block h-full w-0 bg-[var(--accent-primary)] transition-[width] duration-300"></i></span>
                <div class="flex-1 min-h-0 overflow-auto custom-scrollbar">
                    <!-- 表格给出基础文字色:序号 / 节点 / 机房 / 下载几列不另写颜色,不给的话继承浏览器默认的黑色,深色主题下看不见 -->
                    <table class="w-full text-sm tabular-nums text-[var(--text-primary)]">
                        <thead><tr class="text-xs text-[var(--text-muted)] text-left">
                            <th class="px-3 py-2 font-normal">${escapeHtml(t('ipoptColRank'))}</th>
                            <th class="px-3 py-2 font-normal">${escapeHtml(t('ipoptColNode'))}</th>
                            <th id="ipopt-col-region" class="px-3 py-2 font-normal"></th>
                            <th id="ipopt-col-addr" class="px-3 py-2 font-normal ipopt-addr"></th>
                            <th class="px-3 py-2 font-normal">${escapeHtml(t('ipoptColLatency'))}</th>
                            <th class="px-3 py-2 font-normal">${escapeHtml(t('ipoptColSpeed'))}</th>
                            <th class="px-3 py-2 font-normal">${escapeHtml(t('ipoptColStatus'))}</th>
                        </tr></thead>
                        <tbody id="ipopt-rows"></tbody>
                    </table>
                </div>
            </div>
        </div>`;
    byId('ipopt-start')?.addEventListener('click', () => { void start(); });
    byId('ipopt-stop')?.addEventListener('click', () => { void invoke(COMMANDS.IP_OPTIMIZE.IPOPT_STOP).catch(() => {}); });
    byId('ipopt-gen')?.addEventListener('click', () => { void generate(); });
    byId('ipopt-set')?.addEventListener('click', () => { void openSettings(); });
    byId('ipopt-restore')?.addEventListener('click', () => { void restoreExcluded(); });
    const dl = /** @type {HTMLInputElement|null} */ (byId('ipopt-dl-toggle'));
    dl?.addEventListener('change', async () => {
        const page = S.page;
        const s = S.prefs[page];
        if (!s) return;
        try {
            await saveSettings(page, { ...s, download: dl.checked });
        } catch (err) {
            dl.checked = !!s.download;
            showNotification(withDetail(t('ipoptSaveFailed'), err), 'error');
        }
        paintHeader();
    });
}

// ───────────────────────────── 画 ─────────────────────────────

function paint() {
    if (!root) return;
    paintHeader();
    paintTable();
}

function paintHeader() {
    if (!root) return;
    const page = S.page;
    const s = S.prefs[page];
    const task = currentTask(page);
    const runningHere = S.running;
    const lost = !!task?.lost && S.focus[page] === task.id;

    // 徽标:源节点失效 > Linux 开着 TUN > WARP 账号
    const badge = byId('ipopt-badge');
    const badgeActions = byId('ipopt-badge-actions');
    const tunBlocked = tunBlocksProbe();
    const issue = tunBlocked ? null : accountIssue();
    badgeActions?.replaceChildren();
    if (badge) {
        badge.classList.toggle('hidden', !lost && !tunBlocked && !issue);
        badge.className = `px-2 py-0.5 rounded-full text-xs ${lost ? 'bg-rose-500/15 text-rose-400' : 'bg-amber-500/15 text-amber-400'}${!lost && !tunBlocked && !issue ? ' hidden' : ''}`;
        badge.textContent = lost ? t('ipoptSourceLost') : tunBlocked ? t('ipoptErrTunOn') : (issue?.text || '');
    }
    /** @param {string} label @param {() => Promise<void>} act @param {string} [variant] */
    const action = (label, act, variant) => {
        const b = /** @type {HTMLButtonElement} */ (el('button', variant === 'ghost' ? `${BTN} border-transparent` : BTN, label));
        b.type = 'button';
        b.onclick = async () => {
            b.disabled = true;
            try {
                await act();
            } catch (err) {
                showNotification(withDetail(t('ipoptActionFailed'), err), 'error');
            }
            await reloadAccounts();
            paint();
        };
        badgeActions?.appendChild(b);
    };
    if (lost) action(t('ipoptRebind'), rebind);
    else for (const [label, act, variant] of issue?.actions || []) action(label, act, variant);

    // 「已排除 N 个」+「恢复」(节点组合页删掉的地址,恢复后又可以被选中)
    const excluded = task?.excluded || 0;
    byId('ipopt-excluded')?.classList.toggle('hidden', !excluded);
    const excludedText = byId('ipopt-excluded-text');
    if (excludedText) excludedText.textContent = t('ipoptExcludedCount', { count: String(excluded) });
    const restoreBtn = /** @type {HTMLButtonElement|null} */ (byId('ipopt-restore'));
    if (restoreBtn) restoreBtn.disabled = runningHere;

    // 测下载 + 预计 / 计数
    const dl = /** @type {HTMLInputElement|null} */ (byId('ipopt-dl-toggle'));
    if (dl) {
        dl.checked = !!s?.download;
        dl.disabled = runningHere || !s;
    }
    byId('ipopt-dl')?.classList.toggle('opacity-50', runningHere);
    paintProgress();

    // 按钮
    const startBtn = /** @type {HTMLButtonElement|null} */ (byId('ipopt-start'));
    const stopBtn = byId('ipopt-stop');
    startBtn?.classList.toggle('hidden', runningHere);
    stopBtn?.classList.toggle('hidden', !runningHere);
    if (startBtn) startBtn.disabled = !canStart(page) || lost || tunBlocked || !!issue?.blocksStart;
    // 已有任务 ⇒「更新订阅」(点了会有变化时可点:自己测完有了新结果、节点数能补齐、要补国旗);
    // 新组合 ⇒「生成订阅」(这次刚测的、是它自己的结果)
    const genBtn = /** @type {HTMLButtonElement|null} */ (byId('ipopt-gen'));
    const fin = freshFinished(page);
    if (genBtn) {
        genBtn.disabled = task
            ? runningHere || lost || !task.can_update
            : runningHere || !fin?.ok || !fin.rows?.length;
        const label = t(task ? 'ipoptUpdate' : 'ipoptGenerate');
        genBtn.title = label;
        // 可生成 / 可更新 ⇒ 按钮可点,同时图标呼吸提醒(与「立即更新」同一个语义色)
        genBtn.classList.toggle('attn-pulse', !genBtn.disabled);
        genBtn.setAttribute('aria-label', label);
    }
    const setBtn = /** @type {HTMLButtonElement|null} */ (byId('ipopt-set'));
    if (setBtn) setBtn.disabled = runningHere || !s;

    // 左右分栏:左栏选前置节点
    const body = byId('ipopt-body');
    if (body) body.style.gridTemplateColumns = 'minmax(220px, 300px) minmax(0, 1fr)';
}

function paintProgress() {
    const page = S.page;
    const est = byId('ipopt-est');
    if (est) {
        est.textContent = S.running && S.progress
            ? `${S.progress.done.toLocaleString()} / ${S.progress.total.toLocaleString()}`
            : (S.running ? '' : estimateText(page, S.prefs[page]));
    }
    const edge = byId('ipopt-edge');
    edge?.classList.toggle('hidden', !S.running);
    const bar = /** @type {HTMLElement|null} */ (edge?.firstElementChild ?? null);
    if (bar) bar.style.width = `${Math.round(progressFraction(S.progress) * 100)}%`;
}

/** @param {Page} page */
function canStart(page) {
    if (S.running || !S.prefs[page]) return false;
    return !!S.pick.front;
}

/**
 * ⭐ 问题 2 · 这一页最近一次运行的结果 —— 只认**当前选中的前置节点**自己的(换了左栏的节点 ⇒ 不算)。
 * @param {Page} page @returns {Finished|null}
 */
export function freshFinished(page) {
    const fin = S.finished[page];
    if (!fin) return null;
    return samePick(fin.front, S.pick.front) ? fin : null;
}

/**
 * ⭐ 结果表的行:(这一行的结果, 地址, 节点名, 不可用, 在不在订阅里)。
 * - 「节点」列:进了订阅的那几个按编号的名字(「WARP · 3」),其余「—」;还没有任务(新组合)⇒ 前 N 个预示「WARP · 1…N」。
 * - 订阅里的地址这次不在结果里(没通过)⇒ 顶上一行它自己,标「不可用」。
 * - 只显示前 `limit` 名(「生成数量」);多测的几个是备用,不显示 —— 但已经在订阅里的照常显示。
 * @param {Row[]} rows @param {NodeView[]|undefined|null} nodes @param {number} [preview] @param {number} [limit]
 * @returns {Array<{ row: Row|null, address: string, name: string, unusable: boolean, inSubscription: boolean }>}
 */
export function tableRows(rows, nodes, preview = 0, limit = Infinity) {
    const list = nodes || [];
    const byAddress = new Map(list.map((n) => [n.address, n]));
    /** @type {Array<{ row: Row|null, address: string, name: string, unusable: boolean, inSubscription: boolean }>} */
    const out = list
        .filter((n) => !rows.some((r) => r.address === n.address))
        .map((n) => ({ row: null, address: n.address, name: n.name, unusable: true, inSubscription: true }));
    rows.forEach((r, i) => {
        const node = byAddress.get(r.address);
        if (!node && i >= limit) return;
        const name = node ? node.name : (preview > 0 && i < preview ? `WARP · ${i + 1}` : '');
        out.push({ row: r, address: r.address, name, unusable: false, inSubscription: !!node });
    });
    return out;
}

function paintTable() {
    const page = S.page;
    const region = byId('ipopt-col-region');
    const addr = byId('ipopt-col-addr');
    if (region) region.textContent = t('ipoptColColo');
    if (addr) addr.textContent = t('ipoptColEndpoint');
    const tbody = byId('ipopt-rows');
    if (!tbody) return;
    tbody.replaceChildren();
    const task = currentTask(page);
    // 问题 2:这次刚测的(且是当前选中的前置节点的)> 它的任务里存的 > 无结果
    const fin = freshFinished(page);
    const fresh = !!fin?.ok && (fin.rows?.length ?? 0) > 0;
    const preview = !task && fresh ? Math.min(10, Math.max(1, Number(S.prefs[page]?.nodes) || 5)) : 0;
    // 「生成数量」:已有任务按任务自己的设置,新组合按这一页现在的设置
    const wanted = Math.min(NODES_MAX, Math.max(1, Number((task ? task.settings : S.prefs[page])?.nodes) || NODES_DEFAULT));
    const lines = tableRows(fresh ? fin.rows : (task?.rows || []), task?.nodes, preview, wanted);
    tbody.classList.toggle('opacity-60', S.running);
    if (lines.length === 0) {
        const tr = el('tr');
        const td = /** @type {HTMLTableCellElement} */ (el('td', 'px-3 py-16 text-center text-[var(--text-muted)]', t('ipoptNoResults')));
        td.colSpan = 7;
        tr.appendChild(td);
        tbody.appendChild(tr);
    }
    for (const { row: r, address, name, unusable, inSubscription } of lines) {
        const tr = el('tr', 'border-t border-[var(--jiojiopaw-border-subtle)]');
        tr.dataset.address = address;
        tr.appendChild(el('td', 'px-3 py-2 whitespace-nowrap', r ? String(r.rank) : '—'));
        const nameTd = el('td', 'px-3 py-2 whitespace-nowrap', name || '—');
        nameTd.dataset.node = name;
        tr.appendChild(nameTd);
        const where = coloLabel(r?.colo);
        const regionTd = el('td', 'px-3 py-2 whitespace-nowrap');
        const regionWrap = el('span', 'inline-flex items-center gap-1.5');
        if (where.cc) {
            const img = /** @type {HTMLImageElement} */ (el('img', 'w-[16px] h-[12px] rounded-[1px] object-cover'));
            img.src = flagUrl(where.cc);
            img.alt = '';
            regionWrap.appendChild(img);
        }
        regionWrap.appendChild(el('span', '', where.text));
        regionTd.appendChild(regionWrap);
        if (r && !r.colo) regionTd.title = t('ipoptColoUnknown');
        tr.appendChild(regionTd);
        tr.appendChild(el('td', 'px-3 py-2 whitespace-nowrap text-[var(--text-secondary)] ipopt-addr', address));
        const lat = el('td', 'px-3 py-2 whitespace-nowrap');
        if (r) lat.appendChild(el('span', `text-xs tabular-nums ${getLatencyClass(r.latency_ms)}`, `${r.latency_ms} ms`));
        else lat.textContent = '—';
        tr.appendChild(lat);
        const speedTd = el('td', 'px-3 py-2 whitespace-nowrap', speedText(r?.speed_bps));
        const downloadNote = r?.download_error ? downloadErrorText(r.download_error) : '';
        if (downloadNote) speedTd.title = downloadNote;
        tr.appendChild(speedTd);
        // 状态列:勾 = 可用(悬停写明在不在订阅里、下载测速有没有完成),叉 = 订阅里的这个最近一次重测没通过
        const status = el('td', 'px-3 py-2 whitespace-nowrap');
        const mark = el('span', `inline-flex ${unusable ? 'text-[var(--jiojiopaw-color-danger)]' : 'text-[var(--jiojiopaw-color-success)]'}`);
        // eslint-disable-next-line no-unsanitized/property -- static SVG constants
        mark.innerHTML = unusable ? ICON.cross : ICON.check;
        mark.dataset.status = unusable ? 'unusable' : 'ok';
        const placement = unusable ? t('ipoptStatusRetestFailed')
            : inSubscription ? t('ipoptStatusInSub')
                : task ? t('ipoptStatusOnUpdate') : t('ipoptStatusOnGenerate');
        const tip = [placement, downloadNote].filter(Boolean).join('\n');
        mark.title = tip;
        mark.setAttribute('role', 'img');
        mark.setAttribute('aria-label', tip);
        status.appendChild(mark);
        tr.appendChild(status);
        tbody.appendChild(tr);
    }
}

// ───────────────────────────── 左栏(前置节点页)─────────────────────────────

/** @param {SourceKind} kind */
function kindLabel(kind) {
    return t(kind === 'link' ? 'subSectionLink' : kind === 'file' ? 'subSectionFile' : 'subSectionNode');
}

/** 每个来源属于哪一类。 @param {any} option @returns {SourceKind} */
function kindOfSource(option) {
    if (option.kind === 'library') return 'library';
    return option.profile_kind === 'link' ? 'link' : 'file';
}

/** 把左栏切到某个来源(复原任务的前置节点时)。 @param {Origin} origin */
function selectOrigin(origin) {
    const index = S.sources.findIndex((o) => originKey(originOf(o)) === originKey(origin));
    if (index < 0) return;
    const kind = kindOfSource(S.sources[index]);
    S.src.cat = kind;
    if (kind === 'link' || kind === 'file') S.src[kind] = index;
    else S.src.group = null;
}

/** @param {Origin} origin */
async function loadCandidates(origin) {
    const cacheKey = originKey(origin);
    if (S.candidates.has(cacheKey) || S.candidateErrors.has(cacheKey)) return;
    try {
        S.candidates.set(cacheKey, /** @type {Candidate[]} */ (await invoke(COMMANDS.IP_OPTIMIZE.IPOPT_CANDIDATES, { role: ROLE, origin })));
    } catch (err) {
        S.candidateErrors.set(cacheKey, errorText(err));
    }
}

function disposeLeft() {
    for (const fn of leftCleanups) { try { fn(); } catch { /* 只是释放监听 */ } }
    leftCleanups = [];
    groupDropdown?.dispose();
    groupDropdown = null;
}

/** 「节点分组」下拉的选项值:全部分组 / 默认分组(没有分组名的节点)/ 某个分组。 */
const GROUP_ALL = 'all';
const GROUP_DEFAULT = 'default';
/** @param {string|null|undefined} name 分组名;空 = 默认分组 */
const groupValue = (name) => (name ? `g:${name}` : GROUP_DEFAULT);

/**
 * ⭐ 纯函数:「节点分组」下拉的选项 —— 最前面「全部分组」,然后用户的分组(按候选里出现的先后,与「节点组合」页一致),
 * 默认分组放最后(与「节点组合」页一样钉在最后);没有可选节点的分组不列。
 * @param {Candidate[]} candidates @returns {string[]}
 */
export function libraryGroupOptions(candidates) {
    /** @type {string[]} */
    const named = [];
    let hasDefault = false;
    for (const c of candidates) {
        if (!c.group) hasDefault = true;
        else if (!named.includes(c.group)) named.push(c.group);
    }
    return [GROUP_ALL, ...named.map(groupValue), ...(hasDefault ? [GROUP_DEFAULT] : [])];
}

/**
 * ⭐ 纯函数:选哪个分组 —— 选过的(还在)⇒ 它;要复原的前置节点在这个来源里 ⇒ 它所在的分组;否则第一个分组
 * (不默认「全部分组」:节点多时就是一张大表)。
 * @param {string[]} options @param {string|null} chosen @param {Candidate[]} candidates @param {string} frontKey
 */
export function pickLibraryGroup(options, chosen, candidates, frontKey) {
    if (chosen && options.includes(chosen)) return chosen;
    const front = frontKey ? candidates.find((c) => c.key === frontKey) : undefined;
    if (front) return groupValue(front.group);
    return options[1] ?? GROUP_ALL;
}

/** 「节点分组」的分组下拉(每次画面板时按候选重建)。 @type {ReturnType<typeof initCustomDropdown> | null} */
let groupDropdown = null;

/** 在来源下拉的位置画「节点分组」的分组下拉。 @param {string[]} options @param {string} value */
function paintGroupDropdown(options, value) {
    const slot = byId('ipo-group-slot');
    if (!slot) return;
    groupDropdown?.dispose();
    groupDropdown = null;
    /** @param {string} v */
    const label = (v) => (v === GROUP_ALL ? t('comboAllGroups') : v === GROUP_DEFAULT ? t('nodeGroupUngrouped') : v.slice(2));
    slot.replaceChildren();
    // eslint-disable-next-line no-unsanitized/method -- option labels escaped by dropdownOption / escapeHtml
    slot.insertAdjacentHTML('beforeend', dropdownShell(
        'ipo-group',
        options.map((v) => dropdownOption(v, label(v))).join(''),
        options.map((v) => `<option value="${escapeHtml(v)}"${v === value ? ' selected' : ''}>${escapeHtml(label(v))}</option>`).join(''),
        false,
    ));
    groupDropdown = initCustomDropdown({
        wrapId: 'ipo-group-wrap', triggerId: 'ipo-group-trigger', menuId: 'ipo-group-menu',
        labelId: 'ipo-group-label', selectId: 'ipo-group',
        onChange: (/** @type {string} */ val) => { S.src.group = val; S.src.query = ''; void renderPanel(); },
    });
    groupDropdown?.setValue(value);
}

/** 左栏:来源标签、下拉、搜索、国家筛选与节点列表。 */
function buildLeft() {
    const left = byId('ipopt-left');
    if (!left) return;
    disposeLeft();
    const src = S.src;
    /** @type {Record<'link'|'file', number[]>} */
    const byKind = {
        link: S.sources.map((o, i) => (kindOfSource(o) === 'link' ? i : -1)).filter((i) => i >= 0),
        file: S.sources.map((o, i) => (kindOfSource(o) === 'file' ? i : -1)).filter((i) => i >= 0),
    };
    for (const k of /** @type {const} */ (['link', 'file'])) {
        if (src[k] < 0 || !byKind[k].includes(src[k])) src[k] = byKind[k][0] ?? -1;
    }
    /** @param {'link'|'file'} kind */
    const shell = (kind) => (byKind[kind].length > 0
        ? dropdownShell(
            `ipo-${kind}`,
            byKind[kind].map((i) => dropdownOption(String(i), String(S.sources[i].label || S.sources[i].profile || ''))).join(''),
            byKind[kind].map((i) => `<option value="${i}"${i === src[kind] ? ' selected' : ''}>${escapeHtml(String(S.sources[i].label || S.sources[i].profile || ''))}</option>`).join(''),
            src.cat !== kind,
        )
        : '');
    // eslint-disable-next-line no-unsanitized/property -- labels escaped by pickerTabHtml / dropdownOption / escapeHtml
    left.innerHTML = `<div class="flex items-center gap-1 shrink-0">${pickerTabHtml('link', kindLabel('link'))}${pickerTabHtml('file', kindLabel('file'))}${pickerTabHtml('library', kindLabel('library'))}</div>
        <div class="flex items-center gap-2 shrink-0 min-w-0">
            <div class="flex-1 min-w-0 flex flex-col">${shell('link')}${shell('file')}<div id="ipo-group-slot" class="${src.cat !== 'library' ? 'hidden' : ''}"></div></div>
            ${searchToggleHtml('ipo-search', t('comboSearch'))}
        </div>
        <div id="ipo-panel" class="flex flex-col gap-2 min-h-0 flex-1"></div>`;
    // 搜索在来源下拉右侧,平时是放大镜;换来源时清空(由 renderPanel 跟着 `src.query` 同步)
    const search = /** @type {HTMLInputElement} */ (left.querySelector('#ipo-search'));
    search.value = src.query;
    search.addEventListener('input', () => { src.query = search.value; repaintPanel?.(); });
    bindSearchToggle(search);
    paintPickerTabs(left, src.cat);
    left.querySelectorAll('.np-cat').forEach((tab) => {
        tab.addEventListener('click', () => {
            const next = /** @type {SourceKind} */ (/** @type {HTMLElement} */ (tab).dataset.cat || 'link');
            if (next === src.cat) return;
            src.cat = next;
            src.query = '';
            paintPickerTabs(left, next);
            left.querySelector('#ipo-link-wrap')?.classList.toggle('hidden', next !== 'link');
            left.querySelector('#ipo-file-wrap')?.classList.toggle('hidden', next !== 'file');
            left.querySelector('#ipo-group-slot')?.classList.toggle('hidden', next !== 'library');
            void renderPanel();
        });
    });
    requestAnimationFrame(() => {
        for (const kind of /** @type {const} */ (['link', 'file'])) {
            if (byKind[kind].length === 0 || !document.getElementById(`ipo-${kind}-wrap`)) continue;
            const dd = initCustomDropdown({
                wrapId: `ipo-${kind}-wrap`, triggerId: `ipo-${kind}-trigger`, menuId: `ipo-${kind}-menu`,
                labelId: `ipo-${kind}-label`, selectId: `ipo-${kind}`,
                onChange: (/** @type {string} */ val) => { src[kind] = Number(val); src.query = ''; void renderPanel(); },
            });
            if (src[kind] >= 0) dd?.setValue(String(src[kind]));
            leftCleanups.push(() => dd?.dispose());
        }
    });
    void renderPanel();
}

/** 当前左栏列表的重画函数(搜索框在下拉右侧,输入时调它);换来源时作废。 @type {(() => void)|null} */
let repaintPanel = null;

/** 左栏下半部分(换来源时重画)。 */
async function renderPanel() {
    const generation = ++leftGeneration;
    repaintPanel = null;
    const panel = byId('ipo-panel');
    if (!panel) return;
    const searchBox = /** @type {HTMLInputElement|null} */ (byId('ipo-search'));
    if (searchBox && searchBox.value !== S.src.query) searchBox.value = S.src.query;
    const page = S.page;
    const src = S.src;
    const index = src.cat === 'library' ? S.sources.findIndex((o) => o.kind === 'library') : src[src.cat];
    const option = S.sources[index];
    panel.replaceChildren();
    if (!option) {
        // eslint-disable-next-line no-unsanitized/method -- static note (escaped by pickerNoteHtml)
        panel.insertAdjacentHTML('beforeend', pickerNoteHtml(t('pickerNoneInCat', { label: kindLabel(src.cat) })));
        return;
    }
    const origin = originOf(option);
    // eslint-disable-next-line no-unsanitized/method -- static note (escaped by pickerNoteHtml)
    panel.insertAdjacentHTML('beforeend', pickerNoteHtml(t('comboLoading')));
    await loadCandidates(origin);
    if (generation !== leftGeneration || S.page !== page) return;
    panel.replaceChildren();
    const cacheKey = originKey(origin);
    const failure = S.candidateErrors.get(cacheKey);
    if (failure) {
        panel.appendChild(el('div', 'text-xs text-[var(--jiojiopaw-color-danger)]', `${t('comboCandidatesFailed')}:${failure}`));
        return;
    }
    // 静态条件不符合的不出现(无提示,§2.2.3)
    const all = (S.candidates.get(cacheKey) || []).filter((c) => c.eligible);
    const ok = originKey(origin);
    // 节点分组:与订阅链接 / 文件一样先在下拉里选一个分组,只列这个分组的节点(国家筛选与搜索也只在其中)
    let pool = all;
    if (src.cat === 'library') {
        const options = libraryGroupOptions(all);
        const front = S.pick.front && originKey(S.pick.front.origin) === ok ? S.pick.front.key : '';
        const group = pickLibraryGroup(options, src.group, all, front);
        src.group = group;
        paintGroupDropdown(options, group);
        if (group !== GROUP_ALL) pool = all.filter((c) => groupValue(c.group) === group);
    }

    // 国家筛选(只占一行)+ 重新验证(清掉这个来源 24 小时内的「不可用」记录)
    const toolsRow = el('div', 'flex items-center gap-1.5 shrink-0 min-w-0');
    const reverify = /** @type {HTMLButtonElement} */ (el('button', 'shrink-0 w-8 h-[26px] ml-auto flex items-center justify-center rounded-md border border-[var(--jiojiopaw-border-strong)] text-[var(--text-muted)] hover:text-[var(--text-primary)] transition-colors'));
    reverify.type = 'button';
    reverify.title = t('ipoptReverify');
    // eslint-disable-next-line no-unsanitized/property -- static icon markup
    reverify.innerHTML = ICON.reverify;
    reverify.onclick = async () => {
        reverify.disabled = true;
        try { await invoke(COMMANDS.IP_OPTIMIZE.IPOPT_REVERIFY, { origin }); } catch { /* 清不掉就照旧 */ }
        S.candidates.delete(cacheKey);
        void renderPanel();
    };
    const countryBar = el('div', 'flex-1 items-center gap-1.5');
    const countryFilter = createCountryFilter(countryBar, { onChange: () => repaint() });
    toolsRow.append(countryBar, reverify);
    panel.appendChild(toolsRow);
    const list = el('div', 'flex-1 min-h-0 overflow-y-auto custom-scrollbar flex flex-col gap-0.5');
    panel.appendChild(list);

    const visible = () => {
        const query = src.query.trim().toLowerCase();
        return pool.filter((c) => (!query || `${c.name} ${c.server} ${c.group || ''}`.toLowerCase().includes(query))
            && countryFilter.matches(c));
    };
    function repaint() {
        list.replaceChildren();
        const rows = visible();
        if (rows.length === 0) {
            // eslint-disable-next-line no-unsanitized/method -- static note (escaped by pickerNoteHtml)
            list.insertAdjacentHTML('beforeend', pickerNoteHtml(t('proxyChainNoResults')));
            return;
        }
        for (const c of rows) {
            const selectable = !c.unusable;
            const selected = samePick(S.pick.front, { origin, key: c.key });
            const row = /** @type {HTMLButtonElement} */ (el('button', `np-row w-full px-2 py-1.5 rounded flex items-center gap-2 text-left transition ${selected ? 'bg-[var(--accent-primary)]/15' : 'hover:bg-[var(--jiojiopaw-bg-muted)]'} ${selectable ? '' : 'opacity-50 cursor-default'}`));
            row.type = 'button';
            row.dataset.ipoptKey = c.key;
            const radio = el('span', `w-3.5 h-3.5 rounded-full shrink-0 border ${selected ? 'border-[4px] border-[var(--accent-primary)]' : 'border-[var(--jiojiopaw-border-strong)]'}`);
            row.appendChild(radio);
            const code = countryFilter.codeOf(c);
            if (code) {
                const img = /** @type {HTMLImageElement} */ (el('img', 'w-[16px] h-[12px] rounded-[1px] shrink-0 object-cover'));
                img.src = flagUrl(code);
                img.alt = '';
                row.appendChild(img);
            } else {
                row.appendChild(el('span', 'w-[16px] shrink-0'));
            }
            const text = el('span', 'flex-1 min-w-0');
            const sub = [String(c.node_type || '').toUpperCase(), c.port ? String(c.port) : '', c.group || ''].filter(Boolean).join(' · ');
            // eslint-disable-next-line no-unsanitized/property -- name / sub escaped by nodeTextHtml
            text.innerHTML = nodeTextHtml(c.name, sub);
            row.appendChild(text);
            const st = el('span', 'shrink-0 text-xs');
            if (!selectable) {
                st.textContent = t('ipoptUnusable');
                st.classList.add('text-[var(--text-muted)]');
            }
            row.appendChild(st);
            row.onclick = () => {
                if (!selectable) return;
                S.pick.front = { origin, key: c.key, name: c.name };
                if (!currentTask(page)?.lost) S.focus[page] = null;
                void loadSettings(page).then(() => { repaint(); paint(); });
            };
            list.appendChild(row);
        }
    }
    countryFilter.setNodes(pool);
    // 问题 1:选中的节点滚到可见处
    requestAnimationFrame(() => {
        const key = S.pick.front && originKey(S.pick.front.origin) === ok ? S.pick.front.key : '';
        if (key) list.querySelector(`[data-ipopt-key="${CSS.escape(key)}"]`)?.scrollIntoView({ block: 'nearest' });
    });
    // 复原:任务的前置节点在这一来源里 ⇒ 补上名字
    const pick = S.pick.front;
    if (pick && originKey(pick.origin) === ok && !pick.name) {
        const hit = all.find((c) => c.key === pick.key);
        if (hit) pick.name = hit.name;
    }
    repaint();
    repaintPanel = repaint;
    paintHeader();
}

// ───────────────────────────── 动作 ─────────────────────────────

/** 「恢复」:清空当前任务的「已排除」名单(下次优选时这些地址又可以被选中)。 */
async function restoreExcluded() {
    const task = currentTask(S.page);
    if (!task) return;
    try {
        await invoke(COMMANDS.IP_OPTIMIZE.IPOPT_RESTORE_EXCLUDED, { taskId: task.id });
    } catch (err) {
        showNotification(withDetail(t('ipoptActionFailed'), err), 'error');
    }
    await reloadTasks();
    paint();
}

async function start() {
    const page = S.page;
    const prefs = S.prefs[page];
    if (!prefs || !canStart(page)) return;
    const task = currentTask(page);
    /** @type {any} */
    const request = { page, settings: prefs, task_id: task?.id ?? null, front: null };
    if (page === 'front') request.front = pickRef(S.pick.front);
    try {
        ensureListening();
        const runId = /** @type {string} */ (await invoke(COMMANDS.IP_OPTIMIZE.IPOPT_START, { request }));
        S.running = true;
        S.runId = runId;
        S.runPage = page;
        S.progress = null;
        S.finished[page] = null;
        paint();
    } catch (err) {
        showNotification(withDetail(t('ipoptStartFailed'), errorText(err) === TUN_ON ? errorWord(TUN_ON) : err), 'error');
    }
}

async function generate() {
    const page = S.page;
    const task = currentTask(page);
    const fin = freshFinished(page);
    if (!task && (!fin?.ok || !fin.rows?.length)) return;
    const btn = /** @type {HTMLButtonElement|null} */ (byId('ipopt-gen'));
    if (btn) btn.disabled = true;
    try {
        const generated = /** @type {any} */ (task
            ? await invoke(COMMANDS.IP_OPTIMIZE.IPOPT_UPDATE, { taskId: task.id })
            : await invoke(COMMANDS.IP_OPTIMIZE.IPOPT_GENERATE, { runId: fin?.run_id }));
        await Promise.all([reloadTasks(), reloadAccounts()]);
        S.focus[page] = null;
        showNotification(t(task ? 'ipoptUpdated' : 'ipoptGenerated', { name: String(generated?.name || '') }), 'success');
    } catch (err) {
        const code = errorText(err);
        showNotification(code === 'accounts-pending' ? t('ipoptAcctRegistering') : withDetail(t('ipoptGenerateFailed'), err), 'error');
    }
    paint();
}

/** 「重新绑定」:用左栏现在选的前置节点换掉失效的那个,用上一次的结果重新生成(不重测)。 */
async function rebind() {
    const page = S.page;
    const task = currentTask(page);
    if (!task) return;
    const args = { taskId: task.id, front: pickRef(S.pick.front) };
    if (!args.front) {
        showNotification(t('ipoptPickFirst'), 'warning');
        return;
    }
    await invoke(COMMANDS.IP_OPTIMIZE.IPOPT_REBIND, args);
    await reloadTasks();
    S.focus[page] = null;
    showNotification(t('ipoptRebound'), 'success');
}

// ───────────────────────────── 设置弹窗 ─────────────────────────────

/**
 * 一组互斥的小按钮(与筛选条同一种样式)。
 * @param {Array<[string, string]>} options [值, 文字] @param {string} value @param {(v: string) => void} onChange
 */
function segmented(options, value, onChange) {
    const wrap = el('div', 'flex flex-wrap items-center gap-1.5');
    let current = value;
    const paintAll = () => {
        wrap.querySelectorAll('button').forEach((b) => {
            const on = /** @type {HTMLElement} */ (b).dataset.value === current;
            b.className = `${CHIP}${on ? ` ${CHIP_ON}` : ''}`;
            b.setAttribute('aria-pressed', String(on));
        });
    };
    for (const [v, label] of options) {
        const b = /** @type {HTMLButtonElement} */ (el('button', CHIP, label));
        b.type = 'button';
        b.dataset.value = v;
        b.onclick = () => { current = v; paintAll(); onChange(v); };
        wrap.appendChild(b);
    }
    paintAll();
    return wrap;
}

/** 生成数量的默认值与上限(与后端 `DEFAULT_NODES` / `MAX_NODES` 一致)。 */
const NODES_DEFAULT = 5;
const NODES_MAX = 10;

/** @param {number} value @param {number} min @param {number} max @param {(n: number) => void} onChange */
function numberInput(value, min, max, onChange) {
    const input = /** @type {HTMLInputElement} */ (el('input', 'input-modal w-20 tabular-nums'));
    input.type = 'number';
    input.min = String(min);
    input.max = String(max);
    input.value = String(value);
    input.oninput = () => {
        const n = Math.round(Number(input.value));
        if (Number.isFinite(n)) onChange(Math.min(max, Math.max(min, n)));
    };
    return input;
}

async function openSettings() {
    const page = S.page;
    const base = S.prefs[page];
    if (!base) return;
    const draft = { ...base };
    await reloadAccounts();
    const errorEl = el('div', 'dialog-field-error');
    errorEl.hidden = true;

    const saved = await dialog.open({
        title: t('ipoptSettings'),
        size: 'md',
        trackChanges: true, // 改了设置点外面 / Esc 不关(授权码输入框不算,见下)
        body: (/** @type {HTMLElement} */ b) => {
            const grid = el('div', 'grid items-center gap-x-4 gap-y-3');
            grid.style.gridTemplateColumns = '8.5rem minmax(0, 1fr)';
            /** @param {string} key @param {HTMLElement} control @param {string} [cls] */
            const field = (key, control, cls = '') => {
                const k = el('span', `text-xs text-[var(--text-secondary)] ${cls}`, t(key));
                const v = el('div', `min-w-0 ${cls}`);
                v.appendChild(control);
                grid.append(k, v);
                return [k, v];
            };
            const sep = () => grid.appendChild(Object.assign(el('div', 'col-span-2 border-t border-[var(--jiojiopaw-border-subtle)]'), {}));

            // 生成数量 1–10(默认 5;越界由输入框与后端夹回)
            field('ipoptNodes', numberInput(Math.min(NODES_MAX, Math.max(1, Number(draft.nodes) || NODES_DEFAULT)), 1, NODES_MAX, (n) => { draft.nodes = n; }));
            const caps = el('div', 'flex items-center gap-2 text-xs text-[var(--text-secondary)]');
            caps.append(
                numberInput(draft.cap_secs, 2, 30, (n) => { draft.cap_secs = n; }), el('span', '', t('ipoptSeconds')),
                numberInput(draft.cap_mb, 1, 100, (n) => { draft.cap_mb = n; }), el('span', '', 'MB'),
            );
            field('ipoptCap', caps);
            field('ipoptJunk', segmented([['auto', t('ipoptJunkAuto')], ['off', t('ipoptJunkOff')], ['on', t('ipoptJunkOn')]], draft.junk, (v) => { draft.junk = v; }));
            sep();
            // WARP+ 授权码 —— 不列码,只写个数;录入后当场验证、其余账号自动绑
            const licenseBox = el('div', 'flex flex-col gap-1.5');
            licenseBox.dataset.dirtyIgnore = '';
            const licenseCount = el('span', 'text-xs text-[var(--text-secondary)] tabular-nums');
            licenseCount.dataset.ipoptLicenseCount = '';
            const licenseRow = el('div', 'flex items-center gap-2');
            const license = /** @type {HTMLInputElement} */ (el('input', 'input-modal flex-1 min-w-0'));
            license.type = 'text';
            license.placeholder = t('ipoptLicense');
            license.autocomplete = 'off';
            license.spellcheck = false;
            const bind = /** @type {HTMLButtonElement} */ (el('button', BTN, t('ipoptBind')));
            bind.type = 'button';
            const bindNote = el('span', 'text-xs text-[var(--text-muted)] whitespace-nowrap');
            bind.onclick = async () => {
                const key = license.value.trim();
                if (!key) return;
                bind.disabled = true;
                try {
                    const report = /** @type {any} */ (await invoke(COMMANDS.IP_OPTIMIZE.WARP_BIND_LICENSE, { license: key }));
                    const result = String(report?.result || '');
                    bindNote.textContent = t(licenseNoteKey(result));
                    if (result === 'bound' || result === 'pending') license.value = '';
                } catch (err) {
                    bindNote.textContent = errorText(err) === 'invalid-license' ? t('ipoptLicenseInvalid') : t('ipoptActionFailed');
                }
                await reloadAccounts();
                paintAccount();
                bind.disabled = false;
            };
            licenseRow.append(license, bind, bindNote);
            licenseBox.append(licenseCount, licenseRow);
            field('ipoptLicense', licenseBox);
            // WARP 账号:状态词(已注册 7 / 11 · WARP+ 7)+ 注销
            const accountRow = el('div', 'flex items-center gap-2');
            const plan = el('span', 'px-2 py-0.5 rounded-full text-xs bg-[var(--jiojiopaw-bg-muted)] text-[var(--text-secondary)] tabular-nums');
            plan.dataset.ipoptAccountWord = '';
            const leave = /** @type {HTMLButtonElement} */ (el('button', `${BTN} text-rose-400 border-rose-500/40`, t('ipoptDeregister')));
            leave.type = 'button';
            leave.onclick = async () => {
                try {
                    await deregister(false);
                } catch (err) {
                    showNotification(withDetail(t('ipoptActionFailed'), err), 'error');
                }
                await reloadAccounts();
                paintAccount();
            };
            const paintAccount = () => {
                plan.textContent = accountWord(S.warp);
                licenseCount.textContent = licenseWord(S.warp);
                leave.classList.toggle('hidden', !S.accounts.some((a) => a.state !== 'unregistered'));
            };
            paintAccount();
            onAccountsChanged = paintAccount;
            accountRow.append(plan, leave);
            field('ipoptAccount', accountRow);
            b.append(grid, errorEl);
        },
        actions: [
            { label: t('cancel'), variant: 'ghost', value: null },
            {
                label: t('save'),
                variant: 'primary',
                closeOnClick: false,
                onClick: async (/** @type {any} */ ctx) => {
                    ctx.setBusy(true);
                    try {
                        await saveSettings(page, draft);
                        ctx.setBusy(false);
                        ctx.close(true);
                    } catch (err) {
                        ctx.setBusy(false);
                        errorEl.textContent = errorText(err);
                        errorEl.hidden = false;
                    }
                },
            },
        ],
    });
    onAccountsChanged = null;
    if (saved) buildLeft();
    paint();
}

// ───────────────────────────── 入口 ─────────────────────────────

/** 切到当前子页:读设置、复原选择;左栏只在需要时重画(问题 1),表与页头照常画。 @param {boolean} rebuildLeft */
async function enterPage(rebuildLeft) {
    const page = S.page;
    if (page === 'front' && !S.pick.front) {
        // 有这一页的任务 ⇒ 默认选上最近那一个任务的前置节点
        const task = S.focus.front
            ? S.tasks.find((x) => x.id === S.focus.front)
            : [...S.tasks].reverse().find((x) => x.page === 'front');
        const ref = task?.front;
        if (ref) {
            S.pick.front = { ...ref, name: '' };
            selectOrigin(ref.origin);
            rebuildLeft = true;
        }
    }
    if (page === 'front' && S.focus.front) {
        const ref = S.tasks.find((x) => x.id === S.focus.front)?.front;
        if (ref) {
            selectOrigin(ref.origin);
            rebuildLeft = true;
        }
    }
    await loadSettings(page);
    if (S.page !== page) return;
    if (rebuildLeft) buildLeft();
    paint();
}

/**
 * 进入「IP 优选」页(导航回调)。第一次进来搭骨架、挂事件;每次进来都重读任务、账号、来源与运行状态。
 * ⭐ 问题 1:回到页面时**不清候选缓存、不重画左栏**(以前每次进页都清空重取 ⇒ 左栏先「加载中」再整块
 * 重画、滚动回到顶部);订阅 / 节点库真的变了(`PROFILES_CHANGED`)或来源列表变了才重画。右侧先用已有数据画,
 * 读回来再更新。⭐ 打开这一页不注册任何账号 —— 注册只由页头的「注册」开始。
 */
export async function renderIpOptimizePage() {
    const container = /** @type {HTMLElement|null} */ (document.querySelector('[data-page="ipopt"]'));
    if (!container) return;
    const fresh = root !== container || !container.querySelector('#ipopt-body');
    if (fresh) {
        root = container;
        build();
        S.leftStale = true;
    } else {
        paint();
    }
    ensureListening();
    const [, , sources, status] = await Promise.all([
        reloadTasks(),
        reloadAccounts(),
        invoke(COMMANDS.NODES.COMBO_SOURCES).catch(() => []),
        invoke(COMMANDS.IP_OPTIMIZE.IPOPT_STATUS).catch(() => null),
    ]);
    S.sources = Array.isArray(sources) ? sources : [];
    // 订阅更新过(`last_updated` 变了)也算变了:候选要重取
    const sig = JSON.stringify(S.sources.map((o) => [o.kind, o.profile ?? null, o.label ?? '', o.last_updated ?? null]));
    if (sig !== S.leftSig) {
        S.candidates.clear();
        S.candidateErrors.clear();
    }
    const rebuildLeft = S.leftStale || sig !== S.leftSig;
    S.leftSig = sig;
    S.leftStale = false;
    const st = /** @type {any} */ (status);
    if (st) {
        S.running = !!st.running;
        S.runId = st.run_id || null;
        S.runPage = st.page || null;
        S.progress = st.progress || null;
        if (st.finished?.page && PAGES.includes(st.finished.page)) S.finished[/** @type {Page} */ (st.finished.page)] = st.finished;
        if (S.running && st.page && PAGES.includes(st.page)) S.page = st.page;
    }
    await enterPage(rebuildLeft);
}

/** 只给测试用:重置模块状态。 */
export function _resetForTest() {
    root = null;
    listening = false;
    S.page = 'front';
    S.tasks = [];
    S.prefs = { front: null };
    S.pick = { front: null };
    S.focus = { front: null };
    S.running = false;
    S.runId = null;
    S.runPage = null;
    S.progress = null;
    S.finished = { front: null };
    S.accounts = [];
    S.warp = null;
    S.sources = [];
    S.leftSig = '';
    S.leftStale = true;
    onAccountsChanged = null;
    S.src = { cat: 'link', link: -1, file: -1, query: '', group: null };
    S.candidates.clear();
    S.candidateErrors.clear();
}

/** 只给测试用。 */
export const _state = S;
