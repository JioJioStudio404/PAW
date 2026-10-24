// @ts-nocheck
/**
 * 组合订阅编辑弹窗:勾选按 key 提交、校验就地显示、关键字规则与后端 `combo::keywords` 一致。
 * 左右分栏(左:同链式代理的选节点,右:已选结果)。
 * 第 3 / 4 条:来源分「订阅链接 / 订阅文件 / 节点分组」;只能逐个勾选(没有「勾选 / 跟随」按钮);
 * 勾选框在行尾;右栏不放说明文字;国家按钮只筛选不勾选(全部 / 前几个国家 / 其他),与链式代理共用。
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { COMMANDS } from '@jiojiopaw/shared';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..', '..');
const read = (p) => readFileSync(join(SRC, p), 'utf8');

const invoke = vi.fn();
vi.mock('../../api.js', () => ({ invoke: (...a) => invoke(...a) }));

const { keywordMatcher, openComboEditor } = await import('./combo-editor.js');
const { setLanguage } = await import('../../i18n.js');

const SOURCES = [
    { kind: 'library', profile: null, label: '' },
    { kind: 'profile', profile: 'a.yaml', label: '机场A', profile_kind: 'link' },
    { kind: 'profile', profile: 'b.yaml', label: '本地B', profile_kind: 'file' },
];
const CANDIDATES = [
    { key: 'k1', name: '香港 01', node_type: 'trojan', server: 'h1', port: 443, group: null },
    { key: 'k2', name: '日本 01', node_type: 'trojan', server: 'j1', port: 443, group: null },
    { key: 'k3', name: 'Node X', node_type: 'vless', server: 'x1', port: 443, group: null },
];
const FILE_NODES = [{ key: 'f1', name: '美国 01', node_type: 'ss', server: 'u1', port: 8388, group: null }];
const MINE = [{ key: 'm1', name: '新加坡家宽', node_type: 'vless', server: 's1', port: 443, group: '默认' }];

/** 默认的后端:按来源给候选;按服务器查国家一律查不到。 */
const backend = async (cmd, args) => {
    if (cmd === COMMANDS.NODES.COMBO_SOURCES) return SOURCES;
    if (cmd === COMMANDS.NODES.COMBO_CANDIDATES) {
        if (args.origin.kind === 'library') return MINE;
        return args.origin.profile === 'a.yaml' ? CANDIDATES : FILE_NODES;
    }
    if (cmd === COMMANDS.NODES.COMBO_SAVE) return { id: 'c1', file: 'combo-x.yaml', changed: [] };
    return null;
};

const q = (sel) => document.querySelector(sel);
const qa = (sel) => [...document.querySelectorAll(sel)];
const button = (text) => qa('button').find((b) => b.textContent?.trim() === text);
const right = () => q('[role="dialog"] .grid > div:last-child');
const rows = () => qa('[data-combo-key]').map((b) => b.dataset.comboKey);
const tick = async (key) => {
    await vi.waitFor(() => expect(q(`[data-combo-key="${key}"]`)).not.toBeNull());
    const box = q(`[data-combo-key="${key}"]`);
    box.checked = !box.checked;
    box.dispatchEvent(new Event('change'));
};
const saveArgs = () => invoke.mock.calls.find(([c]) => c === COMMANDS.NODES.COMBO_SAVE)?.[1];
const opened = async () => {
    await vi.waitFor(() => expect(q('.input-modal')).not.toBeNull());
    await vi.waitFor(() => expect(q('[data-combo-key]')).not.toBeNull());
};

beforeEach(() => {
    setLanguage('zh');
    invoke.mockReset();
    invoke.mockImplementation(backend);
});
afterEach(() => {
    button('取消')?.click();   // 弹窗一次只开一个,不关后面的用例打不开
    document.body.innerHTML = '';
});

describe('combo editor', () => {
    it('关键字:`|` 分隔、不分大小写,空 = 全部(与后端一致)', () => {
        expect(keywordMatcher('香港|hk')('HK 02')).toBe(true);
        expect(keywordMatcher('香港｜jp')('日本 01')).toBe(false);
        expect(keywordMatcher(' ')('任何')).toBe(true);
    });

    it('⭐ 勾选的节点按 key 提交;没勾就保存 ⇒ 就地报错、不提交', async () => {
        const done = openComboEditor();
        await opened();
        q('.input-modal').value = '我的混合';
        button('保存').click();
        await vi.waitFor(() => expect(q('.dialog-field-error')?.hidden).toBe(false));
        expect(saveArgs()).toBeUndefined();
        await tick('k1');
        button('保存').click();
        expect(await done).toEqual({ id: 'c1', file: 'combo-x.yaml', changed: [] });
        expect(saveArgs().input).toEqual({
            name: '我的混合',
            sources: [{ origin: { kind: 'profile', profile: 'a.yaml' }, mode: 'picked', keys: ['k1'], keyword: '' }],
        });
    });

    it('后端拒绝时原因就地显示、弹窗不关', async () => {
        invoke.mockImplementation(async (cmd, args) => {
            if (cmd === COMMANDS.NODES.COMBO_SAVE) throw new Error('A combined subscription with this name already exists');
            return backend(cmd, args);
        });
        void openComboEditor();
        await opened();
        q('.input-modal').value = '重名';
        await tick('k2');
        button('保存').click();
        await vi.waitFor(() => expect(q('.dialog-field-error')?.textContent).toContain('already exists'));
        expect(q('[role="dialog"], .dialog-surface')).not.toBeNull();
    });

    it('⭐ 编辑:勾选以后端给的全部勾选为准 —— 暂时不在订阅里的勾选只改名保存也不丢(审计 A2-P2-4)', async () => {
        const combo = {
            id: 'c1', name: '旧名', file: 'combo-x.yaml',
            sources: [{ kind: 'profile', profile: 'a.yaml', label: '机场A', mode: 'picked', picked: 2, picked_keys: ['k1', 'gone'], available: true }],
            // 「gone」已不在订阅中,不是成员
            members: [{ key: 'k1', name: '香港 01', source: 0 }],
        };
        const done = openComboEditor({ combo });
        await opened();
        q('.input-modal').value = '新名';
        button('保存').click();
        await done;
        expect(saveArgs().input.sources[0].keys).toEqual(['k1', 'gone']);
    });

    it('候选还在读时来回切来源 ⇒ 只读一次,列表只画一份(审计 A2-P2-5)', async () => {
        /** @type {() => void} */
        let release = () => {};
        invoke.mockImplementation(async (cmd, args) => {
            if (cmd === COMMANDS.NODES.COMBO_CANDIDATES && args.origin.profile === 'a.yaml') {
                return new Promise((resolve) => { release = () => resolve(CANDIDATES); });
            }
            return backend(cmd, args);
        });
        void openComboEditor();
        await vi.waitFor(() => expect(q('[data-cat="file"]')).not.toBeNull());
        q('[data-cat="file"]').click();
        q('[data-cat="link"]').click();
        release();
        await vi.waitFor(() => expect(rows()).toEqual(['k1', 'k2', 'k3']));
        await new Promise((r) => setTimeout(r, 0));
        expect(rows()).toEqual(['k1', 'k2', 'k3']);
        const reads = invoke.mock.calls.filter(([c, a]) => c === COMMANDS.NODES.COMBO_CANDIDATES && a.origin.profile === 'a.yaml');
        expect(reads.length).toBe(1);
    });
});

describe('combo editor · 来源与勾选(第 3 条)', () => {
    it('⭐ 来源分「订阅链接 / 订阅文件 / 节点分组」三类,与订阅管理同名;没有「勾选 / 跟随」按钮', async () => {
        void openComboEditor();
        await opened();
        expect(qa('.np-cat').map((b) => [b.dataset.cat, b.textContent.trim()])).toEqual([
            ['link', '订阅链接'], ['file', '订阅文件'], ['library', '节点分组'],
        ]);
        expect(button('勾选')).toBeUndefined();
        expect(button('跟随')).toBeUndefined();
        // 每类有自己的下拉;切到「订阅文件」⇒ 列出文件订阅的节点
        q('[data-cat="file"]').click();
        await vi.waitFor(() => expect(rows()).toEqual(['f1']));
        expect(q('#cmb-file-wrap').classList.contains('hidden')).toBe(false);
        expect(q('#cmb-link-wrap').classList.contains('hidden')).toBe(true);
    });

    it('某一类没有来源 ⇒ 左栏一句「还没有…」', async () => {
        invoke.mockImplementation(async (cmd, args) => (cmd === COMMANDS.NODES.COMBO_SOURCES ? SOURCES.slice(0, 2) : backend(cmd, args)));
        void openComboEditor();
        await opened();
        q('[data-cat="file"]').click();
        await vi.waitFor(() => expect(q('[role="dialog"] .grid > div:first-child').textContent).toContain('还没有订阅文件'));
        expect(q('#cmb-file-wrap')).toBeNull();
    });

    it('⭐ 勾选框在行尾(节点名在前、靠右对齐)', async () => {
        void openComboEditor();
        await opened();
        const box = q('[data-combo-key="k1"]');
        const row = box.closest('label');
        expect(row.lastElementChild).toBe(box);
        expect(box.classList.contains('ml-auto')).toBe(true);
        expect(row.textContent).toContain('香港 01');
    });
});

describe('combo editor · 国家筛选(第 3 条)', () => {
    const chip = (v) => q(`[data-country-filter="${v}"]`);

    it('⭐ 国家按钮只筛选、不勾选;「全部」恢复;「其他」= 认不出国家的', async () => {
        void openComboEditor();
        await opened();
        await vi.waitFor(() => expect(chip('other')).not.toBeNull());
        expect(qa('[data-country-filter]').map((b) => b.dataset.countryFilter)).toEqual(['all', 'hk', 'jp', 'other']);
        expect(chip('all').getAttribute('aria-pressed')).toBe('true');
        chip('hk').click();
        expect(rows()).toEqual(['k1']);
        expect(q('[data-combo-key="k1"]').checked).toBe(false);   // 只是筛出来,没有勾上
        expect(right().textContent).toContain('已选 0');
        chip('other').click();
        expect(rows()).toEqual(['k3']);
        chip('all').click();
        expect(rows()).toEqual(['k1', 'k2', 'k3']);
    });

    it('⭐ 全选 / 反选 / 清空只作用于筛出来的节点', async () => {
        const done = openComboEditor();
        await opened();
        q('.input-modal').value = '只要日本';
        await vi.waitFor(() => expect(chip('jp')).not.toBeNull());
        chip('jp').click();
        button('全选').click();
        await vi.waitFor(() => expect(right().textContent).toContain('已选 1'));
        chip('all').click();
        expect(qa('[data-combo-key]').filter((b) => b.checked).map((b) => b.dataset.comboKey)).toEqual(['k2']);
        button('保存').click();
        await done;
        expect(saveArgs().input.sources[0].keys).toEqual(['k2']);
    });

    it('右栏 × 移除后,左栏的筛选与搜索词保持不变', async () => {
        void openComboEditor();
        await opened();
        await vi.waitFor(() => expect(chip('hk')).not.toBeNull());
        chip('hk').click();
        await tick('k1');
        await vi.waitFor(() => expect(right().textContent).toContain('香港 01'));
        right().querySelector('[data-combo-remove]').click();
        expect(chip('hk').getAttribute('aria-pressed')).toBe('true');
        expect(rows()).toEqual(['k1']);
        expect(q('[data-combo-key="k1"]').checked).toBe(false);
    });

    it('按服务器查到的国家:查完后自动出现在筛选条上', async () => {
        // 查询结果整个会话缓存 ⇒ 用一个别的用例没查过的服务器
        const fresh = CANDIDATES.map((c) => (c.key === 'k3' ? { ...c, server: 'sg-only-here' } : c));
        invoke.mockImplementation(async (cmd, args) => {
            if (cmd === 'geoip_country') return args.server === 'sg-only-here' ? 'sg' : null;
            if (cmd === COMMANDS.NODES.COMBO_CANDIDATES && args.origin.profile === 'a.yaml') return fresh;
            return backend(cmd, args);
        });
        void openComboEditor();
        await opened();
        await vi.waitFor(() => expect(chip('sg')).not.toBeNull());
        chip('sg').click();
        expect(rows()).toEqual(['k3']);
    });
});

describe('combo editor split view', () => {
    it('⭐ 弹窗加宽到左右两栏;右栏没选时不放说明文字;左栏勾选 ⇒ 右栏立即出现,× 移除 ⇒ 左栏同步取消', async () => {
        void openComboEditor();
        await opened();
        expect(q('.dialog-surface').style.getPropertyValue('--dialog-width')).toBe('860px');
        expect(right().textContent.replace(/\s+/g, '')).toBe('已选0全部清空');
        await tick('k1');
        await vi.waitFor(() => expect(right().textContent).toContain('香港 01'));
        expect(right().textContent).toContain('已选 1');
        expect(q('#cmb-link-menu [data-value="1"]').textContent).toBe('机场A · 已选 1 个');
        right().querySelector('[data-combo-remove]').click();
        await vi.waitFor(() => expect(right().textContent).not.toContain('香港 01'));
        expect(q('[data-combo-key="k1"]').checked).toBe(false);
    });

    it('⭐ 不同来源的已选按来源分段;点来源标题 ⇒ 左栏切过去;保存的内容格式不变', async () => {
        const done = openComboEditor();
        await opened();
        q('.input-modal').value = '混合';
        await tick('k1');
        q('[data-cat="library"]').click();
        await tick('m1');
        await vi.waitFor(() => expect(right().querySelectorAll('[data-combo-source]').length).toBe(2));
        right().querySelector('[data-combo-source="1"] button').click();
        await vi.waitFor(() => expect(q('[data-combo-key="k1"]')).not.toBeNull());
        expect(q('[data-cat="link"]').classList.contains('bg-[var(--jiojiopaw-bg-muted)]')).toBe(true);
        button('保存').click();
        await done;
        expect(saveArgs().input.sources).toEqual([
            { origin: { kind: 'library' }, mode: 'picked', keys: ['m1'], keyword: '' },
            { origin: { kind: 'profile', profile: 'a.yaml' }, mode: 'picked', keys: ['k1'], keyword: '' },
        ]);
    });

    it('全部清空 ⇒ 什么都不选,保存就地报错', async () => {
        void openComboEditor();
        await opened();
        await tick('k2');
        await vi.waitFor(() => expect(right().textContent).toContain('日本 01'));
        button('全部清空').click();
        await vi.waitFor(() => expect(right().textContent).not.toContain('日本 01'));
        expect(q('[data-combo-key="k2"]').checked).toBe(false);
        q('.input-modal').value = '空';
        button('保存').click();
        await vi.waitFor(() => expect(q('.dialog-field-error')?.hidden).toBe(false));
        expect(saveArgs()).toBeUndefined();
    });
});

describe('旧的跟随来源(只显示、可移除,不能新建)', () => {
    const combo = {
        id: 'c1', name: '旧跟随', file: 'combo-x.yaml',
        sources: [{ kind: 'profile', profile: 'a.yaml', label: '机场A', mode: 'follow', keyword: '香港', available: true }],
        members: [{ key: 'k1', name: '香港 01', source: 0 }],
    };

    it('原样保存:关键字照旧提交', async () => {
        const done = openComboEditor({ combo });
        await vi.waitFor(() => expect(q('[role="dialog"] .grid > div:first-child').textContent).toContain('跟随中'));
        await vi.waitFor(() => expect(right().textContent).toContain('跟随 · 1'));
        button('保存').click();
        await done;
        expect(saveArgs().input.sources).toEqual([{ origin: { kind: 'profile', profile: 'a.yaml' }, mode: 'follow', keys: [], keyword: '香港' }]);
    });

    it('右栏 × 移除 ⇒ 左栏换成逐个勾选', async () => {
        const done = openComboEditor({ combo });
        await vi.waitFor(() => expect(right().querySelector('[data-combo-remove]')).not.toBeNull());
        right().querySelector('[data-combo-remove]').click();
        await tick('k2');
        button('保存').click();
        await done;
        expect(saveArgs().input.sources).toEqual([{ origin: { kind: 'profile', profile: 'a.yaml' }, mode: 'picked', keys: ['k2'], keyword: '' }]);
    });
});

describe('与链式代理共用(第 4 条 / J2)', () => {
    it('⭐ 认国家与国家筛选条只有 ui/node-picker.js 一份;链式代理不再自带', () => {
        const chain = read('ui/proxy-chain.js');
        expect(chain).toMatch(/import \{[^}]*\bcreateCountryFilter\b[^}]*\bnodeCountry\b[^}]*\} from '\.\/node-picker\.js';/);
        expect(chain).not.toMatch(/function nodeCountry\(|geoFlagCache/);
        const editor = read('ui/settings/combo-editor.js');
        expect(editor).toMatch(/import \{[^}]*\bcreateCountryFilter\b[^}]*\} from '\.\.\/node-picker\.js';/);
        expect(editor).not.toMatch(/countryCodeFromName/);
    });

    it('⭐ 链式代理选节点的分类:订阅链接 / 订阅文件 / 节点分组 / 外部链接', () => {
        const chain = read('ui/proxy-chain.js');
        const tabs = [...chain.matchAll(/\$\{catBtn\('([A-Za-z]+)', t\('([A-Za-z]+)'\)\)\}/g)].map((m) => [m[1], m[2]]);
        expect(tabs).toEqual([
            ['link', 'subSectionLink'], ['file', 'subSectionFile'],
            ['nodeStore', 'proxyChainSourceLibrary'], ['external', 'proxyChainSourceExternal'],
        ]);
        expect(chain).toContain("searchToggleHtml('np-search', t('proxyChainSearch'))");
    });

    it('「节点分组」在三处同名(订阅管理分区 / 组合订阅 / 链式代理)', async () => {
        const { translations } = await import('../../i18n.js');
        for (const lang of ['zh', 'en']) {
            const tr = translations[lang];
            expect(tr.comboSourceLibrary).toBe(tr.subSectionNode);
            expect(tr.proxyChainSourceLibrary).toBe(tr.subSectionNode);
        }
        expect(translations.zh.subSectionNode).toBe('节点分组');
    });
});
