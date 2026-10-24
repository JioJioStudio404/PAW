// ===========================================================================
// update-action-state.test.js — 「内核版本 / Geo 数据库」两行的状态位
// ===========================================================================
//
// ⛔⛔ 这一组里**最重要的不是「该灰的灰了」,是「不该禁用的没被禁用」**:
//     检查失败时 `hasUpdate` 也是 `false`,而那恰恰是用户最需要能点的时候。
//     把闸写成 `!hasUpdate ⇒ 禁用` 会连重试路径一起关掉 —— 与同日「清除」同一个坑。
// ===========================================================================
import { describe, it, expect } from 'vitest';
import { readFileSync } from 'node:fs';
import { join, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';

import { RECHECK_AFTER_RESTART_MS, RECHECK_ON_OPEN_MS, shouldRecheck, updateRowState, UPDATE_TONE_COLOR } from './update-action-state.js';

const __dir = dirname(fileURLToPath(import.meta.url));

describe('更新行的四档状态', () => {
    it('⭐ 可更新 ⇒ 绿点 + 脉冲 + 可点', () => {
        expect(updateRowState({ hasUpdate: true })).toEqual({
            tone: 'available', pulse: true, enabled: true, blockedBecauseUpToDate: false,
        });
    });

    it('⭐ 确定已最新 ⇒ 灰点、不脉冲、**禁用**,而且说得出为什么', () => {
        expect(updateRowState({ hasUpdate: false })).toEqual({
            tone: 'idle', pulse: false, enabled: false, blockedBecauseUpToDate: true,
        });
    });

    it('⭐⭐⭐ 检查失败 ⇒ **必须可点**(这是唯一的重试路径)', () => {
        // 缺陷形状:失败时 `hasUpdate` 同样是 false。把闸挂在「没有可更新」上,
        // 用户就被关在一个「查不到、又更新不了」的死角里。
        const s = updateRowState({ failed: true, hasUpdate: false });
        expect(s.enabled, '检查失败时把重试路径关掉了').toBe(true);
        expect(s.tone, '失败不该显示成「已最新」的灰').toBe('unknown');
        expect(s.pulse, '未知状态不该呼吸 —— 呼吸是在召唤点击').toBe(false);
        expect(s.blockedBecauseUpToDate, '失败不是「已最新」').toBe(false);
    });

    it('检查中 ⇒ 中性点、暂时不可点,但**不**挂「已最新」提示', () => {
        const s = updateRowState({ checking: true });
        expect(s.enabled).toBe(false);
        expect(s.pulse).toBe(false);
        // ⭐ 与「已最新」区分:两者给用户的下一步不同,提示只能挂在后者上。
        expect(s.blockedBecauseUpToDate).toBe(false);
    });

    it('还没查过 ⇒ 灰点、不脉冲、**可点**(点了就查),不挂「已最新」提示', () => {
        const s = updateRowState({ unchecked: true });
        expect(s).toEqual({ tone: 'idle', pulse: false, enabled: true, blockedBecauseUpToDate: false });
        // 正在查、或已经失败时,以那两档为准
        expect(updateRowState({ unchecked: true, checking: true }).enabled).toBe(false);
        expect(updateRowState({ unchecked: true, failed: true }).tone).toBe('unknown');
    });

    it('⭐ 优先级:检查中 > 失败 > 可更新 —— 结论未落地时不许先宣布结论', () => {
        expect(updateRowState({ checking: true, failed: true, hasUpdate: true }).enabled).toBe(false);
        expect(updateRowState({ failed: true, hasUpdate: true }).tone).toBe('unknown');
    });

    it('坏输入不炸,且**偏向可用**不成立于此 —— 无输入 = 无从判断已最新', () => {
        // @ts-expect-error 故意传坏值
        expect(() => updateRowState(null)).not.toThrow();
        // @ts-expect-error 故意传坏值
        const s = updateRowState(undefined);
        // 三个布尔都为假 ⇒ 落到「确定已最新」那一档。这是**有意**的:
        // 调用方在还没查之前应当传 `checking: true`,而判据不替它猜。
        expect(s.enabled).toBe(false);
        expect(s.blockedBecauseUpToDate).toBe(true);
    });

    it('语义色只能来自颜色 token,不许裸 hex(配色单源化)', () => {
        for (const v of Object.values(UPDATE_TONE_COLOR)) {
            expect(v, `裸色值:${v}`).toMatch(/^var\(--/);
        }
        expect(Object.keys(UPDATE_TONE_COLOR).sort()).toEqual(['available', 'idle', 'unknown']);
    });
});

describe('检查失败的行自动重查', () => {
    it('⭐ 只重查失败的、没在查的、离上次检查够久的', () => {
        const now = 1_000_000;
        expect(shouldRecheck({ failed: true, checking: false, at: now - 61_000 }, now, RECHECK_ON_OPEN_MS)).toBe(true);
        expect(shouldRecheck({ failed: true, checking: false, at: now - 30_000 }, now, RECHECK_ON_OPEN_MS), '一分钟内查过').toBe(false);
        expect(shouldRecheck({ failed: true, checking: false, at: now - 30_000 }, now, RECHECK_AFTER_RESTART_MS), '内核重启后只隔 10 秒').toBe(true);
        expect(shouldRecheck({ failed: false, checking: false, at: 0 }, now, 0), '没失败不查').toBe(false);
        expect(shouldRecheck({ failed: true, checking: true, at: 0 }, now, 0), '正在查不再查').toBe(false);
    });
});

describe('接线', () => {
    const settings = readFileSync(join(__dir, 'settings.js'), 'utf8');
    const html = readFileSync(join(__dir, '..', 'index.html'), 'utf8');

    it('⭐⭐ 两行都必须有点,而且复用服务模式那套 .svc-dot(不另造一份)', () => {
        for (const id of ['core-update-dot', 'geo-update-dot']) {
            expect(html, `${id} 不在页面上`).toMatch(new RegExp(`id="${id}"[^>]*class="svc-dot"`));
        }
    });

    it('⭐⭐⭐ 四个状态转移都要喂进去 —— 漏一个,那一档就永远停在上一次的样子', () => {
        // Geo:检查中 / 结论 / 失败 = 3 处直接调用。
        const geo = settings.match(/applyUpdateRow\('geo-update-dot'/g) || [];
        expect(geo.length, `Geo 行只接了 ${geo.length} 处,应当是 3 处`).toBe(3);
        expect(settings).toMatch(/applyUpdateRow\('geo-update-dot'[\s\S]{0,120}?checking: true/);
        expect(settings, '失败分支没喂 failed').toMatch(/applyUpdateRow\('geo-update-dot'[\s\S]{0,80}?failed: true/);
        // 内核行:经 `applyCoreRow` —— 它记下最近一次输入(「立即更新」结束时按它恢复按钮),
        //   其余只是原样转发。三档各一处 + 结束时的恢复一处。
        expect(settings).toMatch(/const applyCoreRow = \(input\) => \{\s*lastCoreRow = input;\s*applyUpdateRow\('core-update-dot', checkUpdateBtn, input\);/);
        expect(settings).toMatch(/applyCoreRow\(\{ checking: true \}\)/);
        expect(settings).toMatch(/applyCoreRow\(\{ hasUpdate: coreHasUpdate \}\)/);
        expect(settings, '失败分支没喂 failed').toMatch(/applyCoreRow\(\{ failed: true \}\)/);
        expect(settings, '「立即更新」结束时没按最近一次结论恢复按钮').toMatch(/applyCoreRow\(lastCoreRow\)/);
        // 只有那一处转发直接碰内核行。
        expect(settings.match(/applyUpdateRow\('core-update-dot'/g)?.length).toBe(1);
    });

    it('⭐ 打开「内核与更新」子页时,应用版本还没查过就立刻查', () => {
        expect(settings).toMatch(/Bus\.on\(Events\.SETTINGS_PANEL_SHOWN,[\s\S]{0,120}?key === 'settingsCoreUpdates' && appUpdate\.phase === 'idle'\) void checkAppUpdate\(\)/);
        expect(html).toMatch(/data-target="settingsCoreUpdates"/);
    });

    it('⭐ 内核(重新)启动后、打开「内核与更新」子页时重查失败的行;三行都记下最近一次检查', () => {
        expect(settings).toMatch(/Bus\.on\(Events\.CORE_RESTARTED, \(\) => recheckFailedRows\(RECHECK_AFTER_RESTART_MS, false\)\)/);
        expect(settings).toMatch(/key === 'settingsCoreUpdates'\) recheckFailedRows\(RECHECK_ON_OPEN_MS, true\)/);
        expect(settings).toMatch(/coreCheck\.at = Date\.now\(\);\s*coreCheck\.checking = true;/);
        expect(settings).toMatch(/geoCheck\.at = Date\.now\(\);\s*geoCheck\.checking = true;/);
        expect(settings).toMatch(/appCheckAt = Date\.now\(\);\s*appUpdate = \{ phase: 'checking' \};/);
    });

    it('⭐ geo 文件缺失必须当成「有东西要下」', () => {
        // `has_update` 可能为假,而按钮恰恰是把缺失文件补回来的唯一入口。
        expect(settings).toMatch(/hasUpdate: !!status\.has_update \|\| missing/);
    });

    it('⛔ 页面不许自己重算状态(第二份真相)', () => {
        // 点的颜色与按钮的可点性必须都来自纯函数。
        expect(settings, '颜色不是从 token 表取的').toMatch(/UPDATE_TONE_COLOR\[st\.tone\]/);
        expect(settings, '可点性不是从纯函数取的').toMatch(/btn\.disabled = !st\.enabled/);
        expect(settings, '灰掉却没挂理由').toMatch(/st\.blockedBecauseUpToDate/);
        expect(settings, '解除时没有移除提示').toMatch(/btn\.removeAttribute\('title'\)/);
    });
});
