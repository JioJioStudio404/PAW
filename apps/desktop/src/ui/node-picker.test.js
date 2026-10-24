// @ts-nocheck
// 第 3 / 4 条 · 共用的国家筛选条(组合订阅与链式代理选节点各用一份实例,逻辑只有一份)。
import { beforeEach, describe, expect, it, vi } from 'vitest';

const invoke = vi.fn();
vi.mock('../api.js', () => ({ invoke: (...a) => invoke(...a) }));

const { createCountryFilter, nodeCountry, nodeCountryNow, nodeTextHtml, searchToggleHtml, bindSearchToggle } = await import('./node-picker.js');
const { readFileSync } = await import('node:fs');
const { join } = await import('node:path');
const { default: process } = await import('node:process');   // eslint 的 env 不给这个文件全局 process
const { setLanguage } = await import('../i18n.js');

const chips = (root) => [...root.querySelectorAll('[data-country-filter]')].map((b) => b.dataset.countryFilter);
const pressed = (root) => root.querySelector('[aria-pressed="true"]')?.dataset.countryFilter;
const click = (root, v) => root.querySelector(`[data-country-filter="${v}"]`).click();

const NODES = [
    { name: '香港 01', server: 'a' }, { name: '香港 02', server: 'b' }, { name: '香港 03', server: 'c' },
    { name: '日本 01', server: 'd' }, { name: '日本 02', server: 'e' },
    { name: '美国 01', server: 'f' },
    { name: 'mystery', server: '' },
];

describe('createCountryFilter', () => {
    beforeEach(() => {
        setLanguage('zh');
        invoke.mockReset();
        invoke.mockResolvedValue(null);
    });

    it('⭐ 全部 / 数量排前几的国家 / 其他;「其他」= 认不出的 + 不在前几个里的', () => {
        const root = document.createElement('div');
        const onChange = vi.fn();
        const f = createCountryFilter(root, { onChange, maxCountries: 2 });
        f.setNodes(NODES);
        expect(chips(root)).toEqual(['all', 'hk', 'jp', 'other']);
        expect(root.querySelector('[data-country-filter="hk"]').textContent).toBe('3');
        expect(root.querySelector('[data-country-filter="other"]').textContent).toBe('其他 2');
        expect(pressed(root)).toBe('all');
        expect(NODES.filter(f.matches)).toHaveLength(7);

        click(root, 'jp');
        expect(onChange).toHaveBeenCalledTimes(1);
        expect(pressed(root)).toBe('jp');
        expect(f.value).toBe('jp');
        expect(NODES.filter(f.matches).map((n) => n.name)).toEqual(['日本 01', '日本 02']);

        click(root, 'other');
        expect(NODES.filter(f.matches).map((n) => n.name)).toEqual(['美国 01', 'mystery']);

        click(root, 'other');   // 已选中的再点 ⇒ 不变、不通知
        expect(onChange).toHaveBeenCalledTimes(2);
    });

    it('一个国家都认不出 ⇒ 整条隐藏;换一批节点 ⇒ 回到「全部」', () => {
        const root = document.createElement('div');
        const f = createCountryFilter(root, { onChange: () => {} });
        f.setNodes([{ name: 'alpha', server: '' }]);
        expect(root.classList.contains('hidden')).toBe(true);
        expect(f.matches({ name: 'alpha' })).toBe(true);
        f.setNodes(NODES);
        expect(root.classList.contains('hidden')).toBe(false);
        click(root, 'hk');
        f.setNodes(NODES);
        expect(f.value).toBe('all');
    });

    it('⭐ 名字认不出的按服务器查(缓存);查完自动刷新;已经换了一批的旧结果不再通知', async () => {
        /** @type {Record<string, (v: any) => void>} */
        const pending = {};
        invoke.mockImplementation((_cmd, { server }) => new Promise((resolve) => { pending[server] = resolve; }));
        const root = document.createElement('div');
        const onChange = vi.fn();
        const f = createCountryFilter(root, { onChange });
        f.setNodes([{ name: 'n1', server: 'srv-old' }]);
        f.setNodes([{ name: 'n2', server: 'srv-new' }]);
        pending['srv-old']('de');
        pending['srv-new']('sg');
        await vi.waitFor(() => expect(chips(root)).toEqual(['all', 'sg']));
        expect(onChange).toHaveBeenCalledTimes(1);
        expect(nodeCountryNow('n1', 'srv-old')).toBe('de');   // 旧的一批也进了缓存
        expect(await nodeCountry('n2', 'srv-new')).toBe('sg');
        // 第二次走缓存:每台服务器只查一次。⚠ 全量跑时偶尔会多出几次别的调用(来源未查明,已记录)——
        // 按服务器数,并把全部调用写进失败说明,下次红了能直接看到多出来的是谁。
        const calls = JSON.stringify(invoke.mock.calls);
        const of = (server) => invoke.mock.calls.filter(([, a]) => a?.server === server).length;
        expect(of('srv-new'), calls).toBe(1);
        expect(of('srv-old'), calls).toBe(1);
        expect(invoke).toHaveBeenCalledWith('geoip_country', { server: 'srv-new' });
    });

    // ⭐ 国家筛选只占一行 —— 放不下的国家不显示、不滚动、不换行,它们的节点计入「其他」。
    // happy-dom 没有布局 ⇒ 按「每个按钮 30px、容器 100px」模拟宽度。⛔ 回写对照:去掉裁剪 ⇒ 红。
    it('⭐ 一行放不下的国家藏起来、计入「其他」;选中的国家被藏 ⇒ 回到「全部」并通知', () => {
        const root = document.createElement('div');
        let width = 100;
        const shown = () => [...root.children].filter((c) => c.style.display !== 'none').length;
        Object.defineProperty(root, 'clientWidth', { get: () => width });
        Object.defineProperty(root, 'scrollWidth', { get: () => 30 * shown() });
        /** @type {() => void} */
        let resized = () => {};
        vi.stubGlobal('ResizeObserver', class { constructor(cb) { resized = () => cb([]); } observe() {} disconnect() {} });
        document.body.appendChild(root);
        const onChange = vi.fn();
        const f = createCountryFilter(root, { onChange });
        f.setNodes(NODES);
        expect(root.classList.contains('flex-nowrap')).toBe(true);
        expect(root.classList.contains('flex-wrap')).toBe(false);
        const visible = () => [...root.children].filter((c) => c.style.display !== 'none').map((b) => b.dataset.countryFilter);
        // 全部 / 香港 / 其他(日本 2 + 美国 1 + 认不出 1)
        expect(visible()).toEqual(['all', 'hk', 'other']);
        expect(root.querySelector('[data-country-filter="other"]').textContent).toBe('其他 4');
        click(root, 'other');
        expect(NODES.filter(f.matches).map((n) => n.name)).toEqual(['日本 01', '日本 02', '美国 01', 'mystery']);
        click(root, 'hk');
        expect(onChange).toHaveBeenCalledTimes(2);
        // 变宽 ⇒ 多显示;选中日本后窗口又变窄(容器尺寸变化)⇒ 日本被藏,回到「全部」并通知
        width = 1000;
        f.setNodes(NODES);
        expect(visible()).toEqual(['all', 'hk', 'jp', 'us', 'other']);
        click(root, 'jp');
        expect(onChange).toHaveBeenCalledTimes(3);
        width = 100;
        resized();
        expect(visible()).toEqual(['all', 'hk', 'other']);
        expect(f.value).toBe('all');
        expect(pressed(root)).toBe('all');
        expect(onChange).toHaveBeenCalledTimes(4);
        root.remove();
        vi.unstubAllGlobals();
    });

    it('查询失败算「查不到」,不抛', async () => {
        invoke.mockRejectedValue(new Error('offline'));
        expect(await nodeCountry('n3', 'srv-fail')).toBeNull();
        expect(nodeCountryNow('n3', 'srv-fail')).toBeNull();
        expect(nodeCountryNow('香港 09', '')).toBe('hk');
    });
});

// ⭐ / §3.7:4 个选节点列表一起改 —— 一行名字(服务器 / 协议进悬停提示)、行间细线、
// 搜索收成放大镜、国家筛选一行。⛔ 回写对照:任一处恢复两行小字 / 自写搜索框 ⇒ 这里红。
describe('4 个选节点列表共用同一种行与搜索', () => {
    const SRC = join(process.cwd(), 'src');
    const read = (rel) => readFileSync(join(SRC, rel), 'utf8');
    const FILES = ['ui/rules/group-rules-page.js', 'ui/settings/combo-editor.js', 'ui/proxy-chain.js', 'ui/ip-optimize.js'];

    it('节点行的文字只有一行名字;服务器 / 协议在 title 里(统一提示框读它)', () => {
        const host = document.createElement('div');
        // eslint-disable-next-line no-unsanitized/property -- the function under test escapes its inputs
        host.innerHTML = nodeTextHtml('香港 01', 'h.example:443 · VLESS');
        expect(host.children).toHaveLength(1);
        const span = host.firstElementChild;
        expect(span.children).toHaveLength(0);
        expect(span.textContent).toBe('香港 01');
        expect(span.getAttribute('title')).toBe('h.example:443 · VLESS');
        expect(span.className).toContain('truncate');
        // eslint-disable-next-line no-unsanitized/property -- the function under test escapes its inputs
        host.innerHTML = nodeTextHtml('<b>x</b>', 'a"b');
        expect(host.firstElementChild.textContent).toBe('<b>x</b>');
        expect(host.firstElementChild.getAttribute('title')).toBe('a"b');
    });

    it('4 处都用共用的行文字、np-row、可展开搜索(与连接详情同一个组件),没有自写的搜索框', () => {
        for (const f of FILES) {
            const src = read(f);
            expect(src, f).toContain('nodeTextHtml(');
            // 行的类名以 np-row 开头(HTML 模板串里的 class="np-row …",或 el() 的 `np-row …`)
            expect(['class="np-row ', '`np-row '].some((s) => src.includes(s)), f).toBe(true);
            expect(src, f).toContain('searchToggleHtml(');
            expect(src, f).toContain('bindSearchToggle(');
            expect(src, f).not.toContain('searchBoxHtml');
        }
        expect(read('ui/node-picker.js')).not.toMatch(/export function searchBoxHtml/);
    });

    it('行间细线是一条共用样式(首行上方、末行下方不画)', () => {
        const css = read('styles.css');
        expect(css).toMatch(/\.np-row \+ \.np-row \{\s*border-top: 1px solid var\(--jiojiopaw-border-subtle\);\s*\}/);
    });

    it('搜索:放大镜 + 输入框是连接详情那一个组件;Esc 清空、收起并重新筛选', () => {
        const host = document.createElement('div');
        // eslint-disable-next-line no-unsanitized/property -- the function under test escapes its inputs
        host.innerHTML = searchToggleHtml('x-search', '搜索');
        document.body.appendChild(host);
        expect(host.querySelector('#x-search-wrap').className).toContain('conn-search');
        const input = host.querySelector('#x-search');
        expect(input.className).toBe('conn-search-input');
        bindSearchToggle(input);
        const onInput = vi.fn();
        input.addEventListener('input', onInput);
        input.focus();
        input.value = 'hk';
        input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }));
        expect(input.value).toBe('');
        expect(onInput).toHaveBeenCalledTimes(1);
        expect(document.activeElement).not.toBe(input);
        host.remove();
    });
});
