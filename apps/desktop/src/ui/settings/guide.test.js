// @ts-nocheck
/**
 * ⭐ / §六 · 使用指南的守卫与接线。
 *
 * - 侧栏的每一页(IP 优选也算)两种语言都有条目,顺序同侧栏,标题就是侧栏上的名字;
 * - 四块(用途 / 常用操作 / 状态与标识 / 常见问题)齐全不空;中英逐条对应(同样多的操作、状态、问题,每个操作同样多的步骤);
 * - 左栏点击切换右栏;语言切换后即时重画;侧栏里没有的页不列。
 * ⛔ 回写对照:删掉任一页的英文条目 ⇒ 第一条变红。
 */
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { GUIDE_ZH } from './guide/guide-zh.js';
import { GUIDE_EN } from './guide/guide-en.js';
import { translations } from '../../i18n.js';
import { Bus, Events } from '../events.js';
import { appStore } from '../state.js';
import { GUIDE_PANEL, _resetGuideForTest, initGuide, renderGuide } from './guide.js';

const html = readFileSync(join(dirname(fileURLToPath(import.meta.url)), '..', '..', 'index.html'), 'utf8');
/** 侧栏按钮:页 → 名字的 i18n 键。 */
const SIDEBAR = [...html.matchAll(/<button data-nav="([a-z]+)" data-i18n-title="([A-Za-z]+)"/g)].map((m) => ({ page: m[1], key: m[2] }));

describe('使用指南的条目', () => {
    it('⭐ 侧栏的每一页两种语言都有条目,顺序同侧栏', () => {
        expect(SIDEBAR.map((s) => s.page)).toEqual([
            'home', 'proxies', 'subscriptions', 'nodes', 'rules', 'connections',
            'proxychain', 'ipopt', 'unlock', 'logs', 'skin', 'settings',
        ]);
        expect(GUIDE_ZH.map((e) => e.page)).toEqual(SIDEBAR.map((s) => s.page));
        expect(GUIDE_EN.map((e) => e.page)).toEqual(SIDEBAR.map((s) => s.page));
    });

    it('标题就是侧栏上的名字', () => {
        for (const { page, key } of SIDEBAR) {
            expect(GUIDE_ZH.find((e) => e.page === page)?.name, page).toBe(translations.zh[key]);
            expect(GUIDE_EN.find((e) => e.page === page)?.name, page).toBe(translations.en[key]);
        }
    });

    it('⭐ 四块齐全不空;中英逐条对应', () => {
        for (const [i, zh] of GUIDE_ZH.entries()) {
            const en = GUIDE_EN[i];
            for (const entry of [zh, en]) {
                expect(Object.keys(entry).sort(), entry.page).toEqual(['faq', 'name', 'page', 'purpose', 'states', 'tasks']);
                expect(entry.purpose.trim(), entry.page).not.toBe('');
                expect(entry.tasks.length, `${entry.page} tasks`).toBeGreaterThan(0);
                expect(entry.states.length, `${entry.page} states`).toBeGreaterThan(0);
                expect(entry.faq.length, `${entry.page} faq`).toBeGreaterThan(0);
                for (const task of entry.tasks) {
                    expect(task.name.trim()).not.toBe('');
                    expect(task.steps.length).toBeGreaterThan(0);
                    for (const s of task.steps) expect(String(s).trim()).not.toBe('');
                }
                for (const s of entry.states) expect(s.term.trim() && s.meaning.trim()).toBeTruthy();
                for (const f of entry.faq) expect(f.q.trim() && f.a.trim()).toBeTruthy();
            }
            expect(en.tasks.length, `${zh.page} tasks`).toBe(zh.tasks.length);
            expect(en.states.length, `${zh.page} states`).toBe(zh.states.length);
            expect(en.faq.length, `${zh.page} faq`).toBe(zh.faq.length);
            zh.tasks.forEach((task, k) => expect(en.tasks[k].steps.length, `${zh.page} task ${k}`).toBe(task.steps.length));
        }
    });
});

/** 一页指南的全部文字(用途、步骤、状态、问答)拼成一段。 @param {any} entry */
const textOf = (entry) => JSON.stringify(entry);

describe('使用指南与界面一致', () => {
    it('⭐ 判据 6:分组规则页不再有「状态按钮」的说法(状态词是纯文字,点行即编辑)', () => {
        for (const guide of [GUIDE_ZH, GUIDE_EN]) {
            const text = guide.map(textOf).join('\n');
            expect(text).not.toMatch(/状态按钮|status button/i);
        }
        const rules = (g) => textOf(g.find((e) => e.page === 'rules'));
        expect(rules(GUIDE_ZH)).toContain('「添加服务」图标');
        expect(rules(GUIDE_EN)).toContain('“Add services” icon');
    });

    it('⭐ 判据 4:指南里引用的界面名称(中文「」、英文 “”)都能在界面文案里找到 —— 界面改名漏改指南会变红', () => {
        /** 带占位 / 格式说明 / 语言名的引用(不是一字不差的界面文字)。 */
        const ALLOW = {
            zh: ['已识别：…', '已移除（N）', '服务器:端口', 'N 个已不在订阅中', '添加服务 · 流媒体', '已选 N 个节点', 'N 个节点',
                '…节点选择', '游戏平台节点选择 · 全部节点', 'N 个节点已失效', '名称 · N', '已承载流量（N 条连接）', '-- --', 'N 行',
                '可见行数 / 总行数 行', '[TCP] dial', 'English', '简体中文', '可用 N / M 个节点', '新版本 x.y.z', '正在下载 N%'],
            en: ['Recognized: …', 'Removed (N)', 'server:port', 'N no longer in the subscription', 'Add services · Streaming',
                'N nodes selected', 'N nodes', '… node selection', 'N nodes unavailable', 'Name · N', 'carrying traffic (N)', '-- --',
                'N lines', 'visible / total lines', '[TCP] dial', 'English', '简体中文', 'current version → latest version',
                'Game Platforms node selection · All nodes', 'N of M nodes usable', 'New version x.y.z', 'Downloading N%'],
        };
        for (const [lang, guide, re] of [['zh', GUIDE_ZH, /「([^「」]{1,40})」/g], ['en', GUIDE_EN, /“([^“”]{1,48})”/g]]) {
            const ui = Object.values(translations[lang]).filter((v) => typeof v === 'string').join('\n');
            const missing = new Set();
            for (const entry of guide) {
                for (const m of textOf(entry).matchAll(re)) {
                    const name = m[1];
                    const parts = name.split(/\s*→\s*/);
                    if (parts.every((p) => ui.includes(p)) || ALLOW[lang].includes(name)) continue;
                    missing.add(name);
                }
            }
            expect([...missing], lang).toEqual([]);
        }
    });

    it('⭐ 「开了 TUN 仍直连」写在指南的控制台问答里(界面不加状态词)', () => {
        const home = (g) => g.find((e) => e.page === 'home');
        expect(home(GUIDE_ZH).faq.some((f) => f.q === '开启 TUN 后，网站仍然没有经过代理。' && f.a.includes('内置的空配置'))).toBe(true);
        expect(home(GUIDE_EN).faq.some((f) => f.q.startsWith('TUN is on, but websites') && f.a.includes('built-in empty configuration'))).toBe(true);
    });
});

describe('使用指南的接线', () => {
    beforeEach(() => {
        _resetGuideForTest();
        // eslint-disable-next-line no-unsanitized/property -- 测试夹具(固定的页名)
        document.body.innerHTML = `
            <aside>${SIDEBAR.map((s) => `<button data-nav="${s.page}"><svg data-icon="${s.page}"></svg></button>`).join('')}</aside>
            <div id="settings-guide"></div>`;
    });
    afterEach(() => {
        initGuide(null);
        document.body.innerHTML = '';
    });
    const root = () => /** @type {HTMLElement} */ (document.getElementById('settings-guide'));
    const title = () => root().querySelector('.guide-page-title')?.textContent;

    it('左栏按侧栏列出各页,图标就是侧栏那一个;点哪一页右栏就是哪一页', () => {
        renderGuide(root(), 'zh');
        const items = [...root().querySelectorAll('[data-guide-page]')];
        expect(items.map((b) => b.getAttribute('data-guide-page'))).toEqual(SIDEBAR.map((s) => s.page));
        expect(items[3].querySelector('svg[data-icon="nodes"]')).not.toBeNull();
        expect(title()).toBe(GUIDE_ZH[0].name);
        items[7].dispatchEvent(new MouseEvent('click'));
        expect(title()).toBe(GUIDE_ZH[7].name);
        expect(root().querySelector('[data-guide-page="ipopt"]')?.classList.contains('active')).toBe(true);
        for (const block of ['purpose', 'tasks', 'states', 'faq']) {
            expect(root().querySelector(`[data-guide-block="${block}"]`), block).not.toBeNull();
        }
    });

    it('侧栏里没有的页不列', () => {
        document.querySelector('button[data-nav="ipopt"]')?.remove();
        renderGuide(root(), 'zh');
        expect(root().querySelector('[data-guide-page="ipopt"]')).toBeNull();
        expect(root().querySelectorAll('[data-guide-page]')).toHaveLength(SIDEBAR.length - 1);
    });

    it('⭐ 子页显示时画;切换语言后即时换语言,选中的页不变', () => {
        initGuide(root());
        appStore.set('currentLang', 'zh');
        Bus.emit(Events.SETTINGS_PANEL_SHOWN, GUIDE_PANEL);
        expect(title()).toBe(GUIDE_ZH[0].name);
        root().querySelectorAll('[data-guide-page]')[2].dispatchEvent(new MouseEvent('click'));
        appStore.set('currentLang', 'en');
        Bus.emit(Events.I18N_APPLIED);
        expect(title()).toBe(GUIDE_EN[2].name);
        appStore.set('currentLang', 'zh');
    });
});
