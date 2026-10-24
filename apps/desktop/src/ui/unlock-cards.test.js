// @ts-nocheck
/**
 * 解锁测试:新分类 / 新状态 / 卡片改版(去左侧竖条、名称按状态着色、徽标保留)。
 * 香港本地默认显示(开关删掉)、页头恢复「测试全部」、裸 403 显示「拒绝访问」。
 * 状态词收成 7 个、原因与补充信息进信息图标的提示框(见 unlock.test.js)—— 这里同步改了断言。
 * 每一条对应一项决定或一个已确认的缺陷;把它改回去,相应用例必须变红。
 */
import { describe, it, expect, beforeEach, vi } from 'vitest';
import { readFileSync, existsSync, readdirSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const invokeMock = vi.fn();
vi.mock('../api.js', () => ({ invoke: (...a) => invokeMock(...a), listen: async () => () => {} }));
vi.mock('./notifications.js', () => ({ showNotification: () => {} }));

const { nameToken, statusLabel, statusReason, statusToken, renderUnlockPage } = await import('./unlock.js');
const { setLanguage } = await import('../i18n.js');

const HERE = dirname(fileURLToPath(import.meta.url));
const RS = join(HERE, '..', '..', 'src-tauri', 'src', 'core');
const LOGOS = join(HERE, '..', 'assets', 'unlock-logos');

const SUCCESS = 'var(--jiojiopaw-color-success)';
const WARNING = 'var(--jiojiopaw-color-warning)';
const DANGER = 'var(--jiojiopaw-color-danger)';

describe('状态颜色', () => {
    it('`No (…)` 一族是红色(以前落到灰色)', () => {
        expect(statusToken('No (IP Banned By Netflix)')).toBe(DANGER);
        expect(statusToken('No (Service Not Available)')).toBe(DANGER);
    });

    it('「仅自制剧」是琥珀色(以前和「未测」一样灰)', () => {
        expect(statusToken('Originals Only')).toBe(WARNING);
    });

    it('新状态:可访问 / 国内出口 绿,不可访问 红,境外出口 琥珀(是事实不是故障)', () => {
        expect(statusToken('Accessible')).toBe(SUCCESS);
        expect(statusToken('China Exit')).toBe(SUCCESS);
        expect(statusToken('Inaccessible')).toBe(DANGER);
        expect(statusToken('Overseas Exit')).toBe(WARNING);
        // 打得开但说不出出口在哪 ⇒ 不和「国内出口」一样绿;归「检测失败」(琥珀)
        expect(statusToken('Unknown')).toBe(WARNING);
    });

    it('名称颜色跟状态走;未测保持正文色', () => {
        expect(nameToken('Yes')).toBe(SUCCESS);
        expect(nameToken('No')).toBe(DANGER);
        expect(nameToken('Pending')).toBe('var(--text-primary)');
    });

    it('新状态有中文(卡片上是 7 个词之一,原因进提示框)', () => {
        setLanguage('zh');
        // 「可访问」并入「支持」,提示框写「仅验证站点可访问」
        expect(statusLabel('Accessible')).toBe('支持');
        expect(statusReason({ status: 'Accessible' })).toBe('仅验证站点可访问');
        expect(statusLabel('China Exit')).toBe('国内出口');
        expect(statusLabel('Overseas Exit')).toBe('境外出口');
        expect(statusLabel('Failed (timeout)')).toBe('检测失败');
        expect(statusReason({ status: 'Failed (timeout)' })).toBe('超时');
        // 没说原因的 403 = 服务器拒绝访问(所有探测统一);中文用全角括号
        expect(statusReason({ status: 'Failed (HTTP 403)' })).toBe('服务器拒绝访问（HTTP 403）');
        expect(statusReason({ status: 'Failed (HTTP 404)' })).toBe('HTTP 404');
        setLanguage('en');
        expect(statusLabel('Failed (timeout)')).toBe('Check failed');
        expect(statusReason({ status: 'Failed (HTTP 403)' })).toBe('Access denied by the server (HTTP 403)');
        expect(statusLabel('Overseas Exit')).toBe('Overseas exit');
        setLanguage('zh');
    });
});

const ITEMS = [
    { name: 'ChatGPT iOS', category: 'ai', status: 'Yes', region: 'SG', logo_slug: 'chatgpt', check_time: 't', detail: null },
    { name: '阿里巴巴', category: 'china', status: 'Overseas Exit', region: 'KR', logo_slug: 'alibaba', check_time: 't', detail: 'DNS (KR)' },
    { name: 'Coinbase', category: 'finance', status: 'Accessible', region: 'KR', logo_slug: 'coinbase', check_time: 't', detail: null },
    { name: 'Epic Games', category: 'gaming', status: 'Pending', region: null, logo_slug: 'epic-games', check_time: null },
    { name: 'ViuTV', category: 'hongkong', status: 'No', region: null, logo_slug: 'viutv', check_time: 't' },
];

async function mount() {
    document.body.innerHTML = '<div data-page="unlock" class="flex flex-col"></div>';
    window.localStorage.clear();
    invokeMock.mockImplementation(async (cmd) => (cmd === 'get_unlock_items' ? ITEMS : []));
    await renderUnlockPage();
    return /** @type {HTMLElement} */ (document.querySelector('[data-page="unlock"]'));
}

describe('卡片改版', () => {
    beforeEach(() => setLanguage('zh'));

    it('去掉左侧彩色竖条;名称按状态着色;底部徽标保留', async () => {
        const page = await mount();
        const card = page.querySelector('[data-unlock-name="ChatGPT iOS"]');
        expect(card.style.borderLeft).toBe('');
        expect(card.querySelector('[data-unlock-title]').getAttribute('style')).toContain(SUCCESS);
        expect(card.querySelector('[data-unlock-status]').textContent).toBe('支持');
        const overseas = page.querySelector('[data-unlock-name="阿里巴巴"]');
        expect(overseas.querySelector('[data-unlock-title]').getAttribute('style')).toContain(WARNING);
        expect(overseas.querySelector('[data-unlock-status]').textContent).toBe('境外出口');
    });

    it('RTHK 的补充行按界面语言显示(第 1 项)', async () => {
        const { detailLabel } = await import('./unlock.js');
        expect(detailLabel('Playable in the current time slot')).toBe('当前时段可播放');
        expect(detailLabel('Denied by the CDN; some RTHK programmes are Hong Kong only')).toBe('CDN 拒绝访问；RTHK 部分节目只限香港播放');
        expect(detailLabel('DNS (KR)')).toBe('DNS (KR)');
    });

    // 国内直连的细节不上卡片,进信息图标的提示框
    it('国内直连的细节(DNS 服务器)在信息图标的提示框里,不在卡片上', async () => {
        const page = await mount();
        const card = page.querySelector('[data-unlock-name="阿里巴巴"]');
        expect(card.textContent).not.toContain('DNS (KR)');
        expect(card.querySelector('[data-unlock-info]').getAttribute('title')).toBe('DNS (KR)');
    });
});

describe('新分类', () => {
    beforeEach(() => setLanguage('zh'));

    it('游戏 / 加密货币与支付 / 国内直连 都按现有排版出现', async () => {
        const page = await mount();
        for (const id of ['gaming', 'finance', 'china']) {
            const section = page.querySelector(`[data-cat-section="${id}"]`);
            expect(section, id).toBeTruthy();
            expect(section.hidden, id).toBe(false);
            expect(section.querySelector('legend'), id).toBeTruthy();
        }
    });

    // ⭐ 2026-10-04:香港本地默认显示,原来的显示 / 隐藏开关删掉。
    // ⛔ 回写对照:把「香港默认隐藏」放回 `syncCards` ⇒ 红。
    it('香港本地默认显示,页头没有显示 / 隐藏开关', async () => {
        const page = await mount();
        expect(page.querySelector('[data-cat-section="hongkong"]').hidden).toBe(false);
        expect(page.querySelector('[data-unlock-toggle-hk]')).toBeNull();
    });

    // ⭐ 页头恢复「测试全部」—— 一次发出全部服务,跑的期间页头按钮与分类按钮置灰、
    // 卡片转圈;跑完恢复,结果写回卡片。
    it('页头「测试全部」:一次发出全部服务,跑的期间置灰,跑完恢复', async () => {
        const page = await mount();
        /** @type {(v: any) => void} */
        let finish = () => {};
        invokeMock.mockImplementation((cmd, args) => {
            if (cmd === 'get_unlock_items') return Promise.resolve(ITEMS);
            if (cmd === 'check_media_unlock') {
                return new Promise((resolve) => {
                    finish = () => resolve(args.names.map((name) => ({
                        ...ITEMS.find((it) => it.name === name), status: 'Yes', check_time: 'now',
                    })));
                });
            }
            return Promise.resolve([]);
        });
        const all = () => page.querySelector('[data-unlock-test-all]');
        expect(all()).toBeTruthy();
        expect(all().getAttribute('aria-label')).toBe('检测全部');   // 解锁检测页统一叫「检测」
        all().click();
        await vi.waitFor(() => expect(invokeMock.mock.calls.some(([c]) => c === 'check_media_unlock')).toBe(true));
        const [, args] = invokeMock.mock.calls.find(([c]) => c === 'check_media_unlock');
        expect([...args.names].sort()).toEqual(ITEMS.map((it) => it.name).sort());
        expect(all().disabled).toBe(true);
        expect(page.querySelector('[data-cat-test="hongkong"]').disabled).toBe(true);
        // 跑的期间再点:不重复发
        all().click();
        expect(invokeMock.mock.calls.filter(([c]) => c === 'check_media_unlock')).toHaveLength(1);
        finish();
        await vi.waitFor(() => expect(all().disabled).toBe(false));
        expect(page.querySelector('[data-cat-test="hongkong"]').disabled).toBe(false);
        expect(page.querySelector('[data-unlock-name="ViuTV"] [data-unlock-status]').textContent).toBe('支持');
    });

    it('补充行的翻译键与 Rust 发出的说法逐字一致(否则界面上冒出英文原句)', async () => {
        const { DETAIL_I18N } = await import('./unlock.js');
        // Apple TV+ 的那句在 streaming.rs ⇒ 扫全部检测源码
        const dir = join(RS, 'media_unlock');
        const all = readdirSync(dir).map((f) => readFileSync(join(dir, f), 'utf8')).join('\n');
        const keys = Object.keys(DETAIL_I18N);
        expect(keys.length).toBeGreaterThan(2);
        for (const key of keys) expect(all, key).toContain(`"${key}"`);
    });

    it('前端认的分类 = Rust `Category` 的全部取值(否则新分类的结果会被 isValidItem 悄悄丢掉)', () => {
        const types = readFileSync(join(RS, 'media_unlock', 'types.rs'), 'utf8');
        const body = types.slice(types.indexOf('pub enum Category {'), types.indexOf('}', types.indexOf('pub enum Category {')));
        const rust = [...body.matchAll(/^\s+([A-Z][A-Za-z]+),/gm)].map((m) => m[1].toLowerCase()).sort();
        const js = readFileSync(join(HERE, 'unlock.js'), 'utf8');
        const list = /const CATEGORIES = \[([^\]]+)\]/.exec(js)[1];
        const ui = [...list.matchAll(/'([a-z]+)'/g)].map((m) => m[1]).sort();
        expect(ui).toEqual(rust);
        expect(rust).toContain('hongkong');
    });
});

describe('后端结构(纯函数单测覆盖不到的接线)', () => {
    const rs = (rel) => readFileSync(join(RS, rel), 'utf8');

    it('Netflix:片库对比是主判据,不再因 fast.com 可用就提前返回', () => {
        const src = rs('media_unlock/streaming.rs');
        const body = src.slice(src.indexOf('pub(super) async fn check_netflix('), src.indexOf('async fn netflix_titles('));
        expect(body).toMatch(/tokio::join!\(check_netflix_cdn\(client\), netflix_titles\(client\)\)/);
        expect(body).toMatch(/netflix_verdict\(&cdn, titles\)/);
        // 不管变量叫什么,`check_netflix` 里都不该有提前返回(以前是 `if cdn_result.status == "Yes" { return … }`)
        expect(body).not.toMatch(/\breturn\b/);
    });

    it('并发上限 8、每项总时限 15 秒,超时记「测不出(超时)」', () => {
        const src = rs('media_unlock.rs');
        expect(src).toMatch(/const MAX_CONCURRENT_CHECKS: usize = 8;/);
        expect(src).toMatch(/const ITEM_DEADLINE: std::time::Duration = std::time::Duration::from_secs\(15\);/);
        expect(src).toMatch(/limiter\.acquire_owned\(\)\.await/);
        expect(src).toMatch(/tokio::time::timeout\(ITEM_DEADLINE, check\(client\)\)/);
        expect(src).toMatch(/"Failed \(timeout\)"/);
    });

    it('「可访问」类不写成「解锁」', () => {
        const src = rs('media_unlock/access.rs');
        expect(src).toMatch(/EdgeVerdict::Served => "Accessible",/);
        const runtime = src.slice(0, src.indexOf('#[cfg(test)]'));
        expect(runtime).not.toMatch(/"Yes"/);
    });

    it('香港直播流:裸 403 不算「不支持」,也不替它写 HK', () => {
        const src = rs('media_unlock/hk.rs');
        expect(src).toMatch(/403 if GEO_BLOCK_MARKERS/);
        const runtime = src.slice(0, src.indexOf('#[cfg(test)]'));
        expect(runtime).not.toMatch(/checked_region\([^)]*"HK"/);
        expect(runtime).not.toMatch(/const HK: &str/);
    });
});

describe('图标', () => {
    /** 两个图标库里都没有的 —— 卡片显示名称首字母(NOTICE.md 有记录)。 */
    // 2026-10-04:第二批找到 8 个,HOY TV 用另行提供的图(见 NOTICE.md)⇒ 目前没有走首字母兜底的服务。
    // 以后新加的服务一时找不到图标,才往这里登记。
    /** @type {Set<string>} */
    // 10-06:Sling TV / Philo / Pluto TV 在 dashboard-icons 与 simple-icons 里都没有;
    // 10-07:三家改用维基共享资源的现行 logo(见 NOTICE.md)⇒ 名单清空。
    const LETTER_FALLBACK = new Set(/** @type {string[]} */ ([]));

    it('目录里每个图标要么有文件,要么在首字母兜底名单里(防拼错 slug)', () => {
        const mod = readFileSync(join(RS, 'media_unlock.rs'), 'utf8');
        const catalog = mod.slice(mod.indexOf('const CATALOG'), mod.indexOf('];', mod.indexOf('const CATALOG')));
        const slugs = [...catalog.matchAll(/\(\s*"[^"]+",\s*Category::\w+,\s*"([^"]+)"\s*\)/g)].map((m) => m[1]);
        // 不钉死个数(每加一项服务都要改);只防「正则没认出条目 ⇒ 0 条 ⇒ 空转通过」——
        // 认出来的条数必须等于目录里 `Category::` 的个数
        expect(slugs.length).toBe((catalog.match(/Category::\w+/g) ?? []).length);
        expect(slugs.length).toBeGreaterThanOrEqual(40);
        const missing = slugs.filter((slug) => !existsSync(join(LOGOS, `${slug}.svg`)) && !LETTER_FALLBACK.has(slug));
        expect(missing).toEqual([]);
        // 兜底名单里的确实没有文件(有了就该从名单里删)
        expect([...LETTER_FALLBACK].filter((slug) => existsSync(join(LOGOS, `${slug}.svg`)))).toEqual([]);
    });
});
