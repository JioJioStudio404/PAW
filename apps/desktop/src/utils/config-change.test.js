import { describe, it, expect } from 'vitest';
import { readFileSync, readdirSync } from 'node:fs';
import { join } from 'node:path';
import process from 'node:process'; // eslint 的 env 不给这个文件全局 process
import { payloadTouchesProbePlane, payloadTouchesProxies, POST_SWITCH_REFRESH, PROBE_FIELDS, PROXY_FIELDS } from './config-change.js';

describe('payloadTouchesProxies:两个方向都要问一遍', () => {
    it('代理面变了 ⇒ true', () => {
        for (const field of PROXY_FIELDS) {
            expect(payloadTouchesProxies({ changedFields: [field] })).toBe(true);
        }
        expect(payloadTouchesProxies({ changedFields: ['dns', 'proxies'] })).toBe(true);
    });

    it('⭐ 只有别的字段变了 ⇒ false(这一格是本次修复的全部意义)', () => {
        expect(payloadTouchesProxies({ changedFields: ['dns'] })).toBe(false);
        expect(payloadTouchesProxies({ changedFields: ['rules', 'log-level', 'mode'] })).toBe(false);
        expect(payloadTouchesProxies({ changedFields: [] })).toBe(false);
    });

    it('⛔ 拿不到字段表 ⇒ **保守当作变了**,不能读成「没变」', () => {
        // 缺席有两种成因(非应用态 / 后端没算出来),两种都不能当「没变」。
        expect(payloadTouchesProxies(undefined)).toBe(true);
        expect(payloadTouchesProxies(null)).toBe(true);
        expect(payloadTouchesProxies({})).toBe(true);
        expect(payloadTouchesProxies({ changedFields: null })).toBe(true);
        expect(payloadTouchesProxies({ changedFields: 'proxies' })).toBe(true); // 不是数组
    });
});

describe('源码守卫:两个消费方都真的接上了这一份判据', () => {
    const read = (/** @type {string[]} */ ...p) => readFileSync(join(process.cwd(), 'src', ...p), 'utf8');
    const proxies = read('ui', 'proxies.js');
    const nodes = read('ui', 'settings', 'nodes.js');

    it('守卫读的是它以为的那两个文件', () => {
        // ⛔ 缺了这一条,路径写错会让下面两条**空转变绿**。
        expect(proxies).toContain('Bus.on(Events.CONFIG_UPDATED');
        expect(nodes).toContain('latencyByFp.clear()');
    });

    it('代理页的延迟清空受判据约束', () => {
        expect(proxies).toContain('payloadTouchesProxies');
        // 测速结果与失败原因一起清(`forgetLatencies`),判据仍是代理面。
        expect(proxies).toMatch(/if \(payloadTouchesProxies\(payload\)\) forgetLatencies\(\)/);
    });

    // ⭐ 节点页改用「探测面」判据 —— 删节点后那次重载(只动代理面)不许清掉其余节点的结果。
    it('节点页的延迟清空受判据约束(探测面,不是代理面)', () => {
        expect(nodes).toContain('payloadTouchesProbePlane');
        expect(nodes).toMatch(/if \(!payloadTouchesProbePlane\(payload\)\) return;/);
        expect(nodes, '节点页不许再按代理面清空').not.toContain('payloadTouchesProxies');
        expect(nodes, '内核重启不再清空节点页').not.toMatch(/Events\.CORE_RESTARTED/);
        expect(nodes, '拨号偏好改了要清空').toMatch(/Bus\.on\(Events\.PROBE_ENV_CHANGED/);
        expect(nodes, '删节点只丢那一条').toMatch(/latencyByFp\.delete\(fingerprint\)/);
    });

    it('⭐ 两处引用的是**同一个**模块,不是各写一份', () => {
        // 这个项目在「同一事实两份表述、一份没跟着改」上栽过不止一次。
        expect(proxies).toContain("from '../utils/config-change.js'");
        expect(nodes).toContain("from '../../utils/config-change.js'");
        // 反向:任何一处自己又定义一遍字段名单,就是分叉的开始。
        expect(proxies).not.toContain("'proxy-providers'");
        expect(nodes).not.toContain("'proxy-providers'");
    });
});

// ⭐ 探测面判据:两个方向各问一遍 + 与 Rust 的 SHARED_DIAL_FIELDS 一一对应。
describe('payloadTouchesProbePlane', () => {
    const read = (/** @type {string[]} */ ...p) => readFileSync(join(process.cwd(), 'src', ...p), 'utf8');
    it('删节点后的重载(只动代理面)与切模式 ⇒ false', () => {
        expect(payloadTouchesProbePlane({ changedFields: ['proxies', 'proxy-groups'] })).toBe(false);
        expect(payloadTouchesProbePlane({ changedFields: ['mode'] })).toBe(false);
        expect(payloadTouchesProbePlane({ changedFields: [] })).toBe(false);
    });

    it('动了探测核继承的字段 ⇒ true', () => {
        for (const field of PROBE_FIELDS) {
            expect(payloadTouchesProbePlane({ changedFields: ['proxies', field] }), field).toBe(true);
        }
    });

    it('⛔ 拿不到字段表 ⇒ 保守当作变了', () => {
        expect(payloadTouchesProbePlane(undefined)).toBe(true);
        expect(payloadTouchesProbePlane({})).toBe(true);
        expect(payloadTouchesProbePlane({ changedFields: 'dns' })).toBe(true);
    });

    it('⭐ 5 个拨号字段与 core_process.rs 的 SHARED_DIAL_FIELDS 一一对应', () => {
        const rust = read('..', 'src-tauri', 'src', 'core', 'core_process.rs');
        const block = rust.match(/pub const SHARED_DIAL_FIELDS: \[&str; \d+\] = \[([\s\S]*?)\];/);
        expect(block, 'SHARED_DIAL_FIELDS 没找到').not.toBeNull();
        const shared = [...String(block?.[1]).matchAll(/"([^"]+)"/g)].map((m) => m[1]);
        expect(shared.length, '切片自检').toBeGreaterThanOrEqual(5);
        for (const field of shared) expect(PROBE_FIELDS, field).toContain(field);
    });

    it('拨号偏好保存时发 PROBE_ENV_CHANGED', () => {
        const settings = read('ui', 'settings.js');
        expect(settings).toMatch(/'default_skip_cert_verify' in patch \|\| 'default_utls_fingerprint' in patch/);
        expect(settings).toMatch(/Bus\.emit\(Events\.PROBE_ENV_CHANGED\)/);
    });
});

// ⭐⭐ 20260929 包实测:删节点后导入节点页的测速结果**仍然**整页消失。
// 当时只核对了后端 `runtime-applied` 那一路(带字段表,判为不清),漏了同一次操作里
// `postRestartRecovery` 收尾补发的那一次 **不带字段表** 的 `CONFIG_UPDATED` —— 判据按
// 「拿不到就当作变了」全清。这里把**一次删节点实际发出的事件序列**原样喂进判据。
describe('删节点时实际发出的事件序列', () => {
    const read = (/** @type {string[]} */ ...p) => readFileSync(join(process.cwd(), 'src', ...p), 'utf8');

    it('切换收尾的补发刷新:导入节点页不清,代理页照旧保守清', () => {
        expect(payloadTouchesProbePlane({ source: POST_SWITCH_REFRESH })).toBe(false);
        expect(payloadTouchesProxies({ source: POST_SWITCH_REFRESH })).toBe(true);
    });

    it('⭐ 删节点 = 后端申报(只动代理面)+ 收尾补发 ⇒ 一次都不清', () => {
        const sequence = [{ changedFields: ['proxies', 'proxy-groups'] }, { source: POST_SWITCH_REFRESH }];
        expect(sequence.map(payloadTouchesProbePlane)).toEqual([false, false]);
    });

    it('换到 DNS 不同的订阅 ⇒ 后端那一次就清(补发不是唯一的清空机会)', () => {
        const sequence = [{ changedFields: ['dns', 'proxies'] }, { source: POST_SWITCH_REFRESH }];
        expect(sequence.map(payloadTouchesProbePlane)).toEqual([true, false]);
    });

    it('后端说不知道(changedFields: null)⇒ 仍然保守清', () => {
        expect(payloadTouchesProbePlane({ changedFields: null })).toBe(true);
    });

    it('收尾补发真的带着来源标记(写的是常量)', () => {
        const lifecycle = read('ui', 'lifecycle.js');
        expect(lifecycle).toContain("import { POST_SWITCH_REFRESH } from '../utils/config-change.js';");
        const recovery = /export async function postRestartRecovery[\s\S]*?\n}\n/.exec(lifecycle)?.[0] || '';
        expect(recovery, '切片自检').toContain('startSmartAutoTest()');
        expect(recovery).toContain('Bus.emit(Events.CONFIG_UPDATED, { source: POST_SWITCH_REFRESH });');
        expect(recovery).not.toMatch(/Bus\.emit\(Events\.CONFIG_UPDATED\);/);
    });

    // ⭐⭐ 「N 个同形位置要逐个判」:把全仓每一个 CONFIG_UPDATED 发送点都列出来,
    // 逐个说清它会不会清空导入节点页。新增一个发送点 ⇒ 这里变红,逼着人先想一遍。
    it('⭐⭐ 发送点普查:只有「恢复默认设置」会无条件清空导入节点页', () => {
        const files = ['main.js', 'ui/lifecycle.js', 'ui/settings.js', 'ui/proxies.js', 'ui/settings/nodes.js'];
        /** @type {{file: string, arg: string}[]} */
        const emits = [];
        for (const file of files) {
            const text = read(...file.split('/'));
            for (const m of text.matchAll(/Bus\.emit\(Events\.CONFIG_UPDATED(?:,\s*([^;]*?))?\);/g)) {
                emits.push({ file, arg: (m[1] ?? '').trim() });
            }
        }
        // 全仓其余文件不许出现发送点(否则上面的清单不完整)。
        const all = /** @type {string[]} */ ([]);
        const walk = (/** @type {string} */ dir) => {
            for (const name of readdirSync(join(process.cwd(), 'src', dir), { withFileTypes: true })) {
                const rel = dir ? `${dir}/${name.name}` : name.name;
                if (name.isDirectory()) { if (!['vendor', '_shared'].includes(name.name)) walk(rel); }
                else if (rel.endsWith('.js') && !rel.endsWith('.test.js')) all.push(rel);
            }
        };
        walk('');
        const elsewhere = all.filter((f) => !files.includes(f)
            && /Bus\.emit\(Events\.CONFIG_UPDATED/.test(readFileSync(join(process.cwd(), 'src', f), 'utf8')));
        expect(elsewhere, '有新的发送点不在普查清单里').toEqual([]);

        const verdict = (/** @type {string} */ arg) => {
            if (arg === '') return payloadTouchesProbePlane(undefined);
            if (arg === 'event.payload') return 'backend';
            if (arg === '{ source: POST_SWITCH_REFRESH }') return payloadTouchesProbePlane({ source: POST_SWITCH_REFRESH });
            const fields = /changedFields:\s*\[([^\]]*)\]/.exec(arg);
            if (fields) {
                const list = [...fields[1].matchAll(/'([^']+)'/g)].map((x) => x[1]);
                return payloadTouchesProbePlane({ changedFields: list });
            }
            return `unclassified: ${arg}`;
        };
        const table = emits.map((e) => `${e.file} ${String(verdict(e.arg))}`).sort();
        expect(table).toEqual([
            'main.js backend',                 // 转发后端 runtime-applied(字段表由后端算)
            'ui/lifecycle.js false',           // 切模式:{ changedFields: ['mode'] }
            'ui/lifecycle.js false',           // 切换收尾的补发刷新
            'ui/settings.js false',            // 隐藏超时节点:空集
            'ui/settings.js false',            // smart 开关:空集
            'ui/settings.js true',             // 恢复默认设置:会改拨号偏好,清空是对的
        ].sort());
    });
});
