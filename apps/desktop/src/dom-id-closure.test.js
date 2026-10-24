// DOM-id 闭包:生产 JS 用字面量 `getElementById('<id>')` 取的元素,必须真的存在 ——
// 在 index.html 里,或者由 JS 自己拼出来(`id="<id>"` / `.id = '<id>'`)。
//
// 为什么要这条:1206dce 把端口转发的列表容器和「恢复默认」按钮从 index.html 删了,JS 没跟着改。
// `getElementById` 回 null,调用方一句 `if (!el) return` 就静默跳过 —— 端口转发「能加不能看、
// 不能删」,整段恢复默认流程两个月不可达,没有任何东西变红。
//
// 豁免表里每一项都要写理由;**失效的豁免同样会红**(元素补回来了、或 JS 删掉了,豁免就得跟着删),
// 否则豁免表会慢慢变成「谁都不敢删的旧名单」。
//
// ⚠ 盲区:只认字面量 id。`getElementById(someVar)`、`querySelector('#x')` 扫不到。
import { describe, it, expect, beforeEach } from 'vitest';
import { readFileSync, readdirSync } from 'node:fs';
import { join, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import { stripJsComments } from '../../../packages/scripts/js-source.js';
import { stripHtmlComments } from '../../../packages/scripts/text-source.js';
import { initTunnelSettings } from './ui/settings/tunnels.js';

const HERE = dirname(fileURLToPath(import.meta.url));
const INDEX_HTML = readFileSync(join(HERE, 'index.html'), 'utf8');

/**
 * 已知悬空、各有去处的 id。**P8(死码删除)时连同 JS 一起删掉,再从这里移除。**
 * @type {Record<string, string>}
 */
const EXEMPT = {
    'detail-duration': '由 renderDetailRow(label, value, id) 的第三个参数动态生成,扫描器看不见函数参数',
};

/** @param {string} dir @returns {string[]} */
function productionJs(dir) {
    return readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
        const full = join(dir, entry.name);
        if (entry.isDirectory()) return entry.name === '_shared' || entry.name === 'vendor' ? [] : productionJs(full);
        return entry.name.endsWith('.js') && !entry.name.endsWith('.test.js') ? [full] : [];
    });
}

const sources = productionJs(HERE).map((file) => ({
    file: file.slice(HERE.length + 1).replace(/\\/g, '/'),
    code: stripJsComments(readFileSync(file, 'utf8')),
}));

/** index.html 里的 id + JS 自己拼出来的 id。 */
function knownIds() {
    const html = stripHtmlComments(INDEX_HTML);
    const ids = new Set([...html.matchAll(/\bid="([^"]+)"/g)].map((m) => m[1]));
    for (const { code } of sources) {
        for (const m of code.matchAll(/\bid=\\?["']([A-Za-z0-9_-]+)\\?["']/g)) ids.add(m[1]);
        for (const m of code.matchAll(/\.id\s*=\s*['"]([A-Za-z0-9_-]+)['"]/g)) ids.add(m[1]);
    }
    return ids;
}

/** @returns {Map<string, string[]>} 悬空 id → 引用它的文件 */
function danglingIds() {
    const known = knownIds();
    /** @type {Map<string, string[]>} */
    const dangling = new Map();
    for (const { file, code } of sources) {
        for (const m of code.matchAll(/getElementById\(\s*['"]([A-Za-z0-9_-]+)['"]\s*\)/g)) {
            if (known.has(m[1])) continue;
            dangling.set(m[1], [...new Set([...(dangling.get(m[1]) ?? []), file])]);
        }
    }
    return dangling;
}

describe('DOM-id closure', () => {
    it('the scanner itself sees ids and lookups (a scanner that finds nothing is always green)', () => {
        expect(knownIds().size).toBeGreaterThan(100);
        const lookups = sources.reduce((n, { code }) => n + [...code.matchAll(/getElementById\(\s*['"]/g)].length, 0);
        expect(lookups).toBeGreaterThan(100);
    });

    it('every literal getElementById target exists (or is exempted with a reason)', () => {
        const unexplained = [...danglingIds()]
            .filter(([id]) => !(id in EXEMPT))
            .map(([id, files]) => `${id} ← ${files.join(', ')}`);
        expect(unexplained, '这些元素在 index.html 里不存在,JS 也没有创建 —— 调用方会静默跳过').toEqual([]);
    });

    it('every exemption is still needed (a stale exemption hides the next regression)', () => {
        const dangling = danglingIds();
        const stale = Object.keys(EXEMPT).filter((id) => !dangling.has(id));
        expect(stale, '这些 id 已不再悬空 —— 把它们从 EXEMPT 里删掉').toEqual([]);
    });
});

// 共用下拉 dropdownShell(baseId) 一次拼出 baseId 与 baseId-wrap / -trigger / -label / -menu 五个 id。
// 链式代理选节点里订阅下拉曾取名 'np-link',与同一弹窗里「外部链接」输入框的 id="np-link" 撞了 ——
// querySelector('#np-link') 先碰到隐藏的 <select>,外部链接加不进去,也没有任何东西变红。
// ⚠ 盲区:只认字面量 baseId;dropdownShell(`cmb-${kind}`) 这种模板写法扫不到。
describe('dropdownShell ids never collide', () => {
    const shell = readFileSync(join(HERE, 'ui', 'node-picker.js'), 'utf8');
    const suffixes = [...shell.matchAll(/id="\$\{baseId\}([A-Za-z0-9_-]*)"/g)].map((m) => m[1]);

    /** @param {string} code @returns {Array<{ id: string, from: string }>} */
    const idsIn = (code) => [
        ...[...code.matchAll(/\bid=\\?["']([A-Za-z0-9_-]+)\\?["']/g)].map((m) => ({ id: m[1], from: 'id="…"' })),
        ...[...code.matchAll(/dropdownShell\(\s*['"]([A-Za-z0-9_-]+)['"]/g)]
            .flatMap((m) => suffixes.map((s) => ({ id: m[1] + s, from: `dropdownShell('${m[1]}')` }))),
    ];

    it('the scanner sees the shell suffixes and literal bases', () => {
        expect(suffixes.sort()).toEqual(['', '-label', '-menu', '-trigger', '-wrap']);
        const bases = sources.reduce((n, { code }) => n + [...code.matchAll(/dropdownShell\(\s*['"]/g)].length, 0);
        expect(bases).toBeGreaterThanOrEqual(4);
    });

    it('in each file, every id produced by dropdownShell is unique', () => {
        const clashes = [];
        for (const { file, code } of sources) {
            /** @type {Map<string, string>} */
            const seen = new Map();
            for (const { id, from } of idsIn(code)) {
                const prev = seen.get(id);
                if (prev && (prev.startsWith('dropdownShell') || from.startsWith('dropdownShell'))) {
                    clashes.push(`${file}: #${id} ← ${prev} / ${from}`);
                }
                seen.set(id, prev ?? from);
            }
        }
        expect(clashes, '同一页面里两个元素同 id,querySelector 只会拿到前一个').toEqual([]);
    });
});

describe('port forwarding list renders from the real index.html', () => {
    beforeEach(() => {
        // 只挂 <body>:<head> 里的 <link> 会让 happy-dom 去请求样式表。
        const body = INDEX_HTML.match(/<body[^>]*>([\s\S]*)<\/body>/)?.[1] ?? '';
        // eslint-disable-next-line no-unsanitized/property -- test fixture: the app's own index.html
        document.body.innerHTML = body.replace(/<script[\s\S]*?<\/script>|<link[^>]*>/g, '');
    });

    it('shows each rule with a delete button', () => {
        initTunnelSettings({
            addTunnelBtn: document.getElementById('add-tunnel-btn'),
            tunnelsCount: document.getElementById('tunnels-count'),
            tunnelsList: document.getElementById('tunnels-list'),
            tunnelsEmpty: document.getElementById('tunnels-empty'),
            initialTunnels: [{ network: ['tcp'], address: '127.0.0.1:6553', target: '114.114.114.114:53', proxy: 'DIRECT' }],
            saveConfigToCore: async () => true,
        });
        const list = document.getElementById('tunnels-list');
        expect(list, 'index.html 里没有 #tunnels-list').not.toBeNull();
        expect(list?.querySelectorAll('.btn-delete-icon').length).toBe(1);
        expect(list?.textContent).toContain('114.114.114.114:53');
        expect(document.getElementById('tunnels-count')?.textContent).toBe('1');
    });

    it('shows the empty state when there are no rules', () => {
        initTunnelSettings({
            addTunnelBtn: document.getElementById('add-tunnel-btn'),
            tunnelsCount: document.getElementById('tunnels-count'),
            tunnelsList: document.getElementById('tunnels-list'),
            tunnelsEmpty: document.getElementById('tunnels-empty'),
            initialTunnels: [],
            saveConfigToCore: async () => true,
        });
        expect(document.getElementById('tunnels-empty')?.style.display).toBe('block');
    });
});
