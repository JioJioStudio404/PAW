import { describe, expect, it } from 'vitest';
import { isOptimizedProfile, profileDisplayLabel } from './profile-label.js';

// 链 profile 的 display_name 是后端写死的中文 ⇒ 控制台「当前选定」按界面语言显示。
describe('profileDisplayLabel', () => {
    it('链 profile 按当前语言显示,不用后端写死的中文', () => {
        const chain = { name: 'proxy-chain.yaml', kind: 'proxy-chain', display_name: '链式代理' };
        expect(profileDisplayLabel(chain, { proxyChain: 'Proxy Chain' })).toBe('Proxy Chain');
        expect(profileDisplayLabel(chain, { proxyChain: '链式代理' })).toBe('链式代理');
    });

    it('其余照旧:有 display_name 用它,否则去掉扩展名', () => {
        expect(profileDisplayLabel({ name: 'a.yaml', display_name: '机场 A' }, {})).toBe('机场 A');
        expect(profileDisplayLabel({ name: 'b.yaml' }, {})).toBe('b');
        expect(profileDisplayLabel(null, {})).toBe('—');
    });
});

// 不同种类同名时,显示时两边都加类型后缀;真实名字不动。
describe('profileDisplayLabel · 同名加类型后缀', () => {
    const zh = { profileSuffixSub: '（订阅）', profileSuffixGroup: '（分组）', profileSuffixCombo: '（组合）' };
    const group = { name: 'nodegroup-JioJio.yaml', kind: 'node-group', display_name: 'JioJio' };
    const combo = { name: 'combo-1.yaml', kind: 'combined', display_name: 'JioJio' };
    const sub = { name: 'jiojio.yaml', url_display: 'https://example.invalid/s' };
    const other = { name: 'nodegroup-Golf.yaml', kind: 'node-group', display_name: 'Golf' };
    const chain = { name: 'proxy-chain.yaml', kind: 'proxy-chain', display_name: '链式代理' };

    it('⭐ 节点分组与组合订阅同名 ⇒ 两边都带后缀', () => {
        const all = [group, combo, other];
        expect(profileDisplayLabel(group, zh, all)).toBe('JioJio（分组）');
        expect(profileDisplayLabel(combo, zh, all)).toBe('JioJio（组合）');
        expect(profileDisplayLabel(other, zh, all)).toBe('Golf');
    });

    it('不分大小写;订阅(没有 display_name 时用文件名)也参与', () => {
        const all = [group, combo, sub];
        expect(profileDisplayLabel(sub, zh, all)).toBe('jiojio（订阅）');
        expect(profileDisplayLabel(group, zh, all)).toBe('JioJio（分组）');
    });

    it('不重名、不传列表、只有同一种类时都不带后缀', () => {
        expect(profileDisplayLabel(group, zh, [group, other])).toBe('JioJio');
        expect(profileDisplayLabel(group, zh)).toBe('JioJio');
        const twin = { ...group, name: 'nodegroup-jiojio-2.yaml' };
        expect(profileDisplayLabel(group, zh, [group, twin])).toBe('JioJio');
    });

    it('链式代理不参与:它的名字按界面语言显示', () => {
        const named = { name: 'nodegroup-x.yaml', kind: 'node-group', display_name: '链式代理' };
        const all = [chain, named];
        expect(profileDisplayLabel(named, zh, all)).toBe('链式代理');
        expect(profileDisplayLabel(chain, { ...zh, proxyChain: '链式代理' }, all)).toBe('链式代理');
    });

    it('缺文案时用中文兜底;英文带空格的括号', () => {
        expect(profileDisplayLabel(combo, {}, [group, combo])).toBe('JioJio（组合）');
        expect(profileDisplayLabel(combo, { profileSuffixCombo: ' (Combo)' }, [group, combo])).toBe('JioJio (Combo)');
    });

    it('⭐ 控制台「当前选定」与订阅管理卡片都把全部配置传进来(两处显示一致)', async () => {
        const { readFileSync } = await import('node:fs');
        const { join, dirname } = await import('node:path');
        const { fileURLToPath } = await import('node:url');
        const here = dirname(fileURLToPath(import.meta.url));
        expect(readFileSync(join(here, 'current-selection.js'), 'utf8')).toContain('profileDisplayLabel(cfg, t, list)');
        expect(readFileSync(join(here, 'settings', 'subscriptions.js'), 'utf8')).toContain('profileDisplayLabel(configInfo, t, configs)');
    });
});

// 优选订阅 —— 与后端 `is_optimized` 同一规则;同名时带「（优选）」。
describe('isOptimizedProfile · 优选订阅', () => {
    it('⭐ 按 kind 或生成的文件名认;用户自己叫 opt-hk.yaml 的订阅不算', () => {
        expect(isOptimizedProfile({ name: 'x.yaml', kind: 'ip-optimized' })).toBe(true);
        expect(isOptimizedProfile({ name: 'opt-0123456789ab.yaml' })).toBe(true);
        expect(isOptimizedProfile({ name: 'OPT-0123456789AB.yaml' })).toBe(true);
        // WARP 导入删掉后,盘上留下的那一份是普通订阅
        expect(isOptimizedProfile({ name: 'opt-warp-import.yaml' })).toBe(false);
        expect(isOptimizedProfile({ name: 'opt-hk.yaml' })).toBe(false);
        expect(isOptimizedProfile({ name: 'opt-0123456789abc.yaml' })).toBe(false);
        expect(isOptimizedProfile({ name: 'combo-1.yaml', kind: 'combined' })).toBe(false);
        expect(isOptimizedProfile(null)).toBe(false);
    });

    it('与订阅同名 ⇒ 两边都带后缀', () => {
        const opt = { name: 'opt-0123456789ab.yaml', kind: 'ip-optimized', display_name: 'WARP' };
        const sub = { name: 'warp.yaml' };
        const zh = { profileSuffixSub: '（订阅）', profileSuffixOpt: '（优选）' };
        expect(profileDisplayLabel(opt, zh, [opt, sub])).toBe('WARP（优选）');
        expect(profileDisplayLabel(sub, zh, [opt, sub])).toBe('warp（订阅）');
    });
});
