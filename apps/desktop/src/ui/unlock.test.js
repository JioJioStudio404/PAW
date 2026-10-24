// @ts-nocheck
import { afterEach, beforeEach, describe, it, expect, vi } from 'vitest';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const invokeMock = vi.fn();
/** @type {((e: any) => void)|null} */
let emit = null;
const listenMock = vi.fn(async (_name, cb) => { emit = cb; return () => {}; });
vi.mock('../api.js', () => ({ invoke: (...a) => invokeMock(...a), listen: (...a) => listenMock(...a) }));
vi.mock('./notifications.js', () => ({ showNotification: () => {} }));

const {
    EVT_UNLOCK_ITEMS, STATUS_VERDICT, VERDICTS, _resetForTest, failedDetail, renderUnlockPage,
    statusLabel, statusReason, statusToken, verdictOf,
} = await import('./unlock.js');
const { translations, setLanguage } = await import('../i18n.js');

const HERE = dirname(fileURLToPath(import.meta.url));

// ═══════════════════════════════════════════════════════════════════════════════
//  Unlock-test status words
//
//  Perplexity once rendered a bare English "Banned" on a Chinese UI: `statusLabel` translated four
//  statuses and returned everything else verbatim. A later change closed the vocabulary further — a card shows
//  one of SEVEN words, and the cause moves into the info icon's tooltip. These guards are over the
//  whole vocabulary, not the reported instance.
// ═══════════════════════════════════════════════════════════════════════════════

/** Every fixed status `core/media_unlock/*.rs` can emit, transcribed from that module. */
const BACKEND_STATUSES = [
    'Yes', 'No', 'Pending', 'Banned', 'Blocked', 'Soon', 'Unknown', 'Originals Only', 'Disallowed ISP',
    'Unsupported Country/Region', 'Yes (region unknown)', 'No (Service Not Available)',
    'No (IP Banned By Netflix)', 'No (IP Banned By Disney+)', 'No (Proxy Detected)',
    'Accessible', 'Inaccessible',
    // 原 'Direct' / 'Proxied'
    'China Exit', 'Overseas Exit',
];

/** The `Failed (…)` family. */
const FAILED_VARIANTS = [
    'Failed', 'Failed (read)', 'Failed (parse)', 'Failed (CDN API)', 'Failed (Network Connection)',
    'Failed (PAGE ERROR)', 'Failed (assertion)', 'Failed (refresh token)', 'Failed (token read)',
    'Failed (network)', 'Failed (trace)', 'Failed (page shape)', 'Failed (HTTP 404)', 'Failed (HTTP 403)',
    'Failed (timeout)', 'Failed (challenge)', 'Failed (no signal)',
];

const WORDS = { zh: ['支持', '部分支持', '不支持', '检测失败', '待检测', '国内出口', '境外出口'] };

describe('卡片上只有 7 个状态词', () => {
    it('词表就是这 7 个,中英都有', () => {
        expect(Object.keys(VERDICTS).sort()).toEqual(['chinaExit', 'failed', 'overseasExit', 'partial', 'pending', 'supported', 'unsupported']);
        for (const { key } of Object.values(VERDICTS)) {
            expect(translations.en[key], key).toBeTruthy();
            expect(translations.zh[key], key).toBeTruthy();
        }
        expect(Object.values(VERDICTS).map((v) => translations.zh[v.key]).sort()).toEqual([...WORDS.zh].sort());
    });

    it('每个后端状态都登记了,且落到 7 个词之一(这就是当年「Banned」漏掉的地方)', () => {
        setLanguage('zh');
        expect(BACKEND_STATUSES.filter((s) => !STATUS_VERDICT[s])).toEqual([]);
        for (const s of [...BACKEND_STATUSES, ...FAILED_VARIANTS]) {
            expect(WORDS.zh, s).toContain(statusLabel(s));
        }
    });

    it('每条原因键中英都有(改了 i18n 的键名、表没跟 ⇒ 红)', () => {
        for (const [status, [, key]] of Object.entries(STATUS_VERDICT)) {
            if (!key) continue;
            expect(typeof translations.zh[key], `${status} → ${key}`).toBe('string');
            expect(typeof translations.en[key], `${status} → ${key}`).toBe('string');
        }
    });

    it('按定案归类:可访问并入支持、仅自制剧是部分支持、Soon / 封禁 / 代理都是不支持、Unknown 是检测失败', () => {
        expect(verdictOf('Yes').verdict).toBe('supported');
        expect(verdictOf('Yes (region unknown)').verdict).toBe('supported');
        expect(verdictOf('Accessible').verdict).toBe('supported');
        expect(verdictOf('Originals Only').verdict).toBe('partial');
        for (const s of ['No', 'Unsupported Country/Region', 'No (Service Not Available)', 'Inaccessible', 'Soon', 'Banned', 'Blocked', 'Disallowed ISP', 'No (IP Banned By Netflix)', 'No (IP Banned By Disney+)', 'No (Proxy Detected)']) {
            expect(verdictOf(s).verdict, s).toBe('unsupported');
        }
        expect(verdictOf('Unknown').verdict).toBe('failed');
        for (const s of FAILED_VARIANTS) expect(verdictOf(s).verdict, s).toBe('failed');
        expect(verdictOf('Pending').verdict).toBe('pending');
        expect(verdictOf('China Exit').verdict).toBe('chinaExit');
        expect(verdictOf('Overseas Exit').verdict).toBe('overseasExit');
    });

    it('颜色跟着词走:支持 / 国内出口 绿,不支持 红,部分支持 / 检测失败 / 境外出口 琥珀,待检测 灰', () => {
        const SUCCESS = 'var(--jiojiopaw-color-success)';
        const WARNING = 'var(--jiojiopaw-color-warning)';
        const DANGER = 'var(--jiojiopaw-color-danger)';
        expect(statusToken('Yes (region unknown)')).toBe(SUCCESS);
        expect(statusToken('Accessible')).toBe(SUCCESS);
        expect(statusToken('China Exit')).toBe(SUCCESS);
        expect(statusToken('Banned')).toBe(DANGER);
        expect(statusToken('No (Proxy Detected)')).toBe(DANGER);
        expect(statusToken('Originals Only')).toBe(WARNING);
        expect(statusToken('Overseas Exit')).toBe(WARNING);
        // 检测失败证明不了「不支持」⇒ 不标红
        expect(new Set(FAILED_VARIANTS.map((s) => statusToken(s)))).toEqual(new Set([WARNING]));
        expect(statusToken('Pending')).toBe('var(--text-muted)');
    });
});

describe('原因进提示框', () => {
    beforeEach(() => setLanguage('zh'));

    it('词相同、原因不同:四种失败成因在提示框里仍分得开', () => {
        const variants = ['Failed (network)', 'Failed (HTTP 404)', 'Failed (read)', 'Failed (page shape)'];
        expect(new Set(variants.map((s) => statusLabel(s))).size).toBe(1);
        const reasons = variants.map((s) => statusReason({ status: s, detail: null }));
        expect(reasons.every(Boolean)).toBe(true);
        expect(new Set(reasons).size).toBe(variants.length);
    });

    it('固定说法翻译,开放的原样;裸 403 是服务器拒绝访问', () => {
        const zh = translations.zh;
        expect(statusReason({ status: 'Failed (network)' })).toBe(zh.unlockFailNetwork);
        expect(statusReason({ status: 'Failed (Network Connection)' })).toBe(zh.unlockFailNetwork);
        expect(statusReason({ status: 'Failed (HTTP 404)' })).toBe('HTTP 404');
        expect(statusReason({ status: 'Failed (HTTP 403)' })).toBe(zh.unlockWhyForbidden);
        expect(statusReason({ status: 'Accessible' })).toBe('仅验证站点可访问');
        expect(statusReason({ status: 'Yes' })).toBe('');
        expect(statusReason({ status: 'Failed' })).toBe('');
    });

    it('补充信息与原因合在一起,一行一条;都没有 ⇒ 空(不显示图标)', () => {
        expect(statusReason({ status: 'Overseas Exit', detail: 'DNS (KR)' })).toBe('DNS (KR)');
        expect(statusReason({ status: 'Yes (region unknown)', detail: 'Playable in the current time slot' }))
            .toBe('地区未知\n当前时段可播放');
        expect(statusReason({ status: 'No', detail: null })).toBe('');
    });

    it('开放的 Yes (…) / No (…) 归到支持 / 不支持,括号里的进提示框;不认识的状态落到检测失败,原文进提示框', () => {
        expect(verdictOf('No (Some New Reason)')).toEqual({ verdict: 'unsupported', reason: 'Some New Reason' });
        expect(verdictOf('Yes (Something)')).toEqual({ verdict: 'supported', reason: 'Something' });
        expect(verdictOf('Some Future Status')).toEqual({ verdict: 'failed', reason: 'Some Future Status' });
        expect(statusLabel('Some Future Status')).toBe('检测失败');
        // 含「Failed」字样但不是失败一族的,不改写成失败的原因
        expect(failedDetail('Verification Failed Somewhere')).toBe(null);
        expect(failedDetail('Failed')).toBe('');
        expect(failedDetail('Failed (read)')).toBe('read');
    });

    it('英文同样只有词;原因在提示框', () => {
        setLanguage('en');
        expect(statusLabel('Failed (timeout)')).toBe('Check failed');
        expect(statusReason({ status: 'Failed (timeout)' })).toBe('Timed out');
        expect(statusLabel('Accessible')).toBe('Supported');
        for (const s of BACKEND_STATUSES) expect(statusLabel(s), s).toMatch(/^[A-Z]/);
        setLanguage('zh');
    });
});

// ═══════════════════════════════════════════════════════════════════════════════
//  有结果就更新
// ═══════════════════════════════════════════════════════════════════════════════

const ITEMS = [
    { name: 'Netflix', category: 'streaming', status: 'Pending', region: null, logo_slug: 'netflix', check_time: null },
    { name: 'Disney+', category: 'streaming', status: 'Pending', region: null, logo_slug: 'disney-plus', check_time: null },
    { name: 'Spotify', category: 'music', status: 'Pending', region: null, logo_slug: 'spotify', check_time: null },
];

/** @returns {Promise<{ page: HTMLElement, finish: () => void, args: () => any }>} */
async function mountWithPendingCheck() {
    document.body.innerHTML = '<div data-page="unlock" class="flex flex-col"></div>';
    /** @type {() => void} */
    let finish = () => {};
    invokeMock.mockImplementation((cmd, args) => {
        if (cmd === 'get_unlock_items') return Promise.resolve(ITEMS);
        if (cmd === 'check_media_unlock') {
            return new Promise((resolve) => {
                finish = () => resolve(args.names.map((name) => ({ ...ITEMS.find((it) => it.name === name), status: 'No', check_time: 'end' })));
            });
        }
        return Promise.resolve([]);
    });
    await renderUnlockPage();
    const page = /** @type {HTMLElement} */ (document.querySelector('[data-page="unlock"]'));
    return {
        page,
        finish: () => finish(),
        args: () => invokeMock.mock.calls.find(([c]) => c === 'check_media_unlock')?.[1],
    };
}

const card = (page, name) => page.querySelector(`[data-unlock-name="${name}"]`);
const spinning = (page, name) => card(page, name).querySelector('[data-unlock-refresh]').disabled;

describe('逐项事件', () => {
    beforeEach(() => {
        _resetForTest();
        invokeMock.mockReset();
        listenMock.mockClear();
        emit = null;
        window.localStorage.clear();
        setLanguage('zh');
    });
    afterEach(() => { document.body.innerHTML = ''; });

    it('事件名与 Rust 一致,载荷是 run_id + items', () => {
        const rs = readFileSync(join(HERE, '..', '..', 'src-tauri', 'src', 'core', 'media_unlock.rs'), 'utf8');
        expect(rs).toContain(`pub const EVT_UNLOCK_ITEMS: &str = "${EVT_UNLOCK_ITEMS}";`);
        expect(rs).toMatch(/pub struct UnlockProgress \{\s*pub run_id: String,\s*pub items: Vec<UnlockItem>,\s*\}/);
        // 每一批先补分类 / 图标,再发
        const loop = rs.slice(rs.indexOf('while let Some(res) = tasks.join_next().await {'));
        expect(loop.indexOf('enrich(&mut items);')).toBeLessThan(loop.indexOf('EVT_UNLOCK_ITEMS,'));
    });

    it('⭐ 一项回来就更新那张卡片、停它的转圈;别的卡片继续转;本类最后一项回来时按钮恢复', async () => {
        const { page, finish, args } = await mountWithPendingCheck();
        page.querySelector('[data-cat-test="streaming"]').click();
        await vi.waitFor(() => expect(args()).toBeTruthy());
        const { runId, names } = args();
        expect(typeof runId).toBe('string');
        expect([...names].sort()).toEqual(['Disney+', 'Netflix']);
        expect(spinning(page, 'Netflix')).toBe(true);
        expect(page.querySelector('[data-cat-test="streaming"]').disabled).toBe(true);
        expect(emit).toBeTypeOf('function');

        emit({ payload: { run_id: runId, items: [{ ...ITEMS[0], status: 'Yes', region: 'US', check_time: 'early' }] } });
        expect(card(page, 'Netflix').querySelector('[data-unlock-status]').textContent).toBe('支持');
        expect(spinning(page, 'Netflix')).toBe(false);
        expect(spinning(page, 'Disney+')).toBe(true);
        expect(page.querySelector('[data-cat-test="streaming"]').disabled).toBe(true);

        emit({ payload: { run_id: runId, items: [{ ...ITEMS[1], status: 'Originals Only', check_time: 'early' }] } });
        expect(card(page, 'Disney+').querySelector('[data-unlock-status]').textContent).toBe('部分支持');
        // 本类最后一项回来 ⇒ 按钮当场恢复(不等整次调用返回)
        expect(page.querySelector('[data-cat-test="streaming"]').disabled).toBe(false);

        finish();
        await vi.waitFor(() => expect(card(page, 'Netflix').querySelector('[data-unlock-status]').textContent).toBe('不支持'));
    });

    it('⛔ 编号对不上的事件不处理(上一次运行的迟到结果 / 别处的运行)', async () => {
        const { page, args } = await mountWithPendingCheck();
        card(page, 'Spotify').querySelector('[data-unlock-refresh]').click();
        await vi.waitFor(() => expect(args()).toBeTruthy());
        emit({ payload: { run_id: 'someone-else', items: [{ ...ITEMS[2], status: 'Yes' }] } });
        expect(card(page, 'Spotify').querySelector('[data-unlock-status]').textContent).toBe('待检测');
        expect(spinning(page, 'Spotify')).toBe(true);
        emit({ payload: { run_id: args().runId, items: [{ ...ITEMS[2], status: 'Yes' }] } });
        expect(card(page, 'Spotify').querySelector('[data-unlock-status]').textContent).toBe('支持');
        expect(spinning(page, 'Spotify')).toBe(false);
    });

    it('卡片固定两行:没有说明行;有原因才有信息图标,文字在 title 里', async () => {
        document.body.innerHTML = '<div data-page="unlock" class="flex flex-col"></div>';
        const page = document.querySelector('[data-page="unlock"]');
        invokeMock.mockImplementation(async (cmd) => (cmd === 'get_unlock_items'
            ? [
                { name: 'RTHK', category: 'hongkong', status: 'Yes', region: null, logo_slug: 'rthk', check_time: 't', detail: 'Playable in the current time slot' },
                { name: 'Netflix', category: 'streaming', status: 'Yes', region: 'US', logo_slug: 'netflix', check_time: 't', detail: null },
            ]
            : []));
        await renderUnlockPage();
        const rthk = card(page, 'RTHK');
        expect(rthk.children).toHaveLength(2);
        expect(rthk.textContent).not.toContain('当前时段可播放');
        expect(rthk.querySelector('[data-unlock-info]').getAttribute('title')).toBe('当前时段可播放');
        expect(card(page, 'Netflix').children).toHaveLength(2);
        expect(card(page, 'Netflix').querySelector('[data-unlock-info]')).toBeNull();
    });

    it('⭐ 本机存着的旧 Gemini 结果读取时丢掉', async () => {
        window.localStorage.setItem('jiojiopaw_unlock_results', JSON.stringify([
            { name: 'Gemini', category: 'ai', status: 'Yes', region: 'US', logo_slug: 'gemini', check_time: 't' },
            { name: 'Netflix', category: 'streaming', status: 'Yes', region: 'US', logo_slug: 'netflix', check_time: 't' },
        ]));
        document.body.innerHTML = '<div data-page="unlock" class="flex flex-col"></div>';
        // 后端目录读不到时退回缓存 —— 缓存里的 Gemini 也不能冒出来
        invokeMock.mockImplementation(async () => { throw new Error('down'); });
        await renderUnlockPage();
        const page = document.querySelector('[data-page="unlock"]');
        expect(card(page, 'Gemini')).toBeNull();
        expect(card(page, 'Netflix')).toBeTruthy();
    });
});
