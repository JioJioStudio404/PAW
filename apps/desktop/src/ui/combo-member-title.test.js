// @ts-nocheck
/**
 * 收尾 · 组合订阅的两处悬停提示:
 * - 节点:来源、原名、加入日期、订阅更新时间、服务器(「节点组合」页与代理节点页同一份文字);
 * - 订阅管理的组合卡片:流量 / 到期**按来源分别列出**,不合成一个数。
 */
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { COMMANDS } from '@jiojiopaw/shared';

const invoke = vi.fn();
vi.mock('../api.js', () => ({ invoke: (...a) => invoke(...a) }));

const { comboMemberTitle, comboTitlesForActive } = await import('./combo-member-title.js');
const { comboQuotaTitle, parseQuota } = await import('./settings/subscriptions.js');
const { setLanguage, translations } = await import('../i18n.js');
const { Bus, Events } = await import('./events.js');

const COMBO = {
    id: 'c1',
    file: 'combo-x.yaml',
    sources: [
        { kind: 'library', label: '', available: true },
        { kind: 'profile', profile: 'a.yaml', label: '机场A', profile_kind: 'link', last_updated: 1727000000, available: true },
        { kind: 'profile', profile: 'gone.yaml', label: '已删', profile_kind: 'file', available: false },
    ],
    members: [
        { key: 'k1', name: '香港 01 · 机场A', original_name: '香港 01', node_type: 'vless', server: 'h', port: 443, source: 1, label: '机场A', added: 1727000000 },
        { key: 'k2', name: '我的', original_name: '我的', node_type: 'ss', server: 's', port: 8388, source: 0, label: 'JioJio', added: null },
    ],
};

describe('combo tooltips', () => {
    beforeEach(() => {
        setLanguage('zh');
        invoke.mockReset();
    });

    it('节点提示:订阅来源写全,自己的节点写分组名;没记过加入时间说「未记录」', () => {
        const a = comboMemberTitle(COMBO, COMBO.members[0]);
        expect(a).toContain('来源：订阅链接「机场A」');
        expect(a).toContain('原名：香港 01');
        expect(a).toContain('订阅最近更新：');
        expect(a).toContain('h:443 · VLESS');
        const b = comboMemberTitle(COMBO, COMBO.members[1]);
        expect(b).toContain('来源：节点分组「JioJio」');
        expect(b).toContain('加入本组合：未记录');
        expect(b).not.toContain('原名');
    });

    it('代理节点页:正在用的是组合 ⇒ 节点名 → 提示;档案变了重新读', async () => {
        invoke.mockImplementation(async (cmd) => {
            if (cmd === COMMANDS.GET_SETTINGS) return { last_config: 'combo-x.yaml' };
            if (cmd === COMMANDS.NODES.COMBO_LIST) return [COMBO];
            return null;
        });
        const titles = await comboTitlesForActive();
        expect(titles.get('香港 01 · 机场A')).toContain('机场A');
        await comboTitlesForActive();
        expect(invoke.mock.calls.filter(([c]) => c === COMMANDS.NODES.COMBO_LIST)).toHaveLength(1);
        Bus.emit(Events.PROFILES_CHANGED);
        await comboTitlesForActive();
        expect(invoke.mock.calls.filter(([c]) => c === COMMANDS.NODES.COMBO_LIST)).toHaveLength(2);
        // 提示按界面语言拼好 ⇒ 换语言也重新读(审计 A2-P3-8)
        Bus.emit(Events.LANGUAGE_CHANGED, 'en');
        await comboTitlesForActive();
        expect(invoke.mock.calls.filter(([c]) => c === COMMANDS.NODES.COMBO_LIST)).toHaveLength(3);
    });

    it('节点分组里默认分组的简称按界面语言显示(后端给的是写死的「默认」)', () => {
        const member = { ...COMBO.members[1], label: '默认' };
        setLanguage('en');
        const title = comboMemberTitle(COMBO, member);
        expect(title).toContain(translations.en.nodeGroupUngrouped);
        expect(title).not.toContain('默认');
    });

    it('⭐ 订阅管理:流量 / 到期按来源分别列出,读不到的来源说明原因', () => {
        const t = translations.zh;
        const configs = [{ name: 'a.yaml', sub_info: 'upload=1073741824; download=1073741824; total=10737418240; expire=1798761600' }];
        const title = comboQuotaTitle(COMBO, configs, t);
        const lines = title.split('\n');
        expect(lines[0]).toBe(t.comboQuotaTitle);
        expect(lines[1]).toBe('节点分组：导入的节点');
        expect(lines[2]).toMatch(/^机场A：2(\.0+)? ?GB \/ 10(\.0+)? ?GB · /);
        expect(lines[2]).toContain('2027-01-01');
        expect(lines[3]).toBe('已删：无法读取节点');
    });

    it('parseQuota 与卡片同一处解析;没有流量信息全为 0', () => {
        expect(parseQuota('upload=1; download=2; total=3; expire=4')).toEqual({ upload: 1, download: 2, total: 3, expireTs: 4 });
        expect(parseQuota('nodes: 5')).toEqual({ upload: 0, download: 0, total: 0, expireTs: 0 });
        expect(parseQuota(null)).toEqual({ upload: 0, download: 0, total: 0, expireTs: 0 });
    });
});
