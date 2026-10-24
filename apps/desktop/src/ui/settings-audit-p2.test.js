/**
 * 系统设置页三端审计(会坏数据 / 误导用户)的判据。每一条对应审计里的一个缺陷 ID;
 * 把对应的修复写回去(删掉 / 改回原样),相应用例必须变红。
 *
 * Rust 侧(退出还原系统代理、Dock 恢复窗口、保存时校验启动参数、netsh 读回比对……)由
 * `lib.rs::platform_wiring_tests` 与 `network_optim.rs` 的单测守。
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { stripJsComments } from '../../../../packages/scripts/js-source.js';
import { readSmartFields, applySmartFields, SMART_DEFAULTS } from './settings/smart-config.js';
import { coreUpdatePartialMessage } from './settings/core-update-text.js';
import { describeTunnel } from './settings/tunnels.js';
import { translations } from '../i18n.js';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
/** @param {string} rel */
const read = (rel) => stripJsComments(readFileSync(join(SRC, rel), 'utf8'));
/** @param {string} html */
const stripHtml = (html) => html.replace(/<!--[\s\S]*?-->/g, '');
const settings = read('ui/settings.js');

/**
 * 从 `start` 起到 `end`(不含)的片段;找不到起点即失败。
 * @param {string} src @param {string} start @param {string} end
 */
function between(src, start, end) {
    const at = src.indexOf(start);
    expect(at, `找不到 \`${start}\``).toBeGreaterThanOrEqual(0);
    const stop = src.indexOf(end, at + start.length);
    return src.slice(at, stop < 0 ? undefined : stop);
}

describe('J12 · 节点评分设置框按真实的嵌套结构读写', () => {
    const backend = {
        enabled: true,
        score: { weights: { latency_p90: 0.5, success_rate: 0.3, stability: 0.2 }, decay: { half_life_hours: 2 } },
        scheduler: { min_interval_secs: 30, max_interval_secs: 600, adaptive: true },
        proxy_groups: ['Auto'],
    };

    it('读:框里显示的是 smart.toml 里的值,而不是默认值', () => {
        expect(readSmartFields(backend)).toEqual({
            latencyWeight: 0.5, successWeight: 0.3, stabilityWeight: 0.2,
            halfLifeHours: 2, minIntervalSecs: 30, maxIntervalSecs: 600,
        });
        // 缺字段 ⇒ 后端默认值(不是 0、不是 undefined)
        expect(readSmartFields({})).toEqual({ ...SMART_DEFAULTS });
    });

    it('写:只改这 6 个字段,其余原样保留,并带上开关状态', () => {
        const out = applySmartFields(backend, { ...readSmartFields(backend), latencyWeight: 0.7, minIntervalSecs: 15.4 }, true);
        expect(out.score.weights.latency_p90).toBe(0.7);
        expect(out.scheduler.min_interval_secs).toBe(15);
        expect(out.scheduler.adaptive).toBe(true);
        expect(out.proxy_groups).toEqual(['Auto']);
        expect(out.enabled, '保存时没带开关状态 ⇒ 后端按「关」写盘').toBe(true);
        // 开关状态取自参数,不取自读回来的旧配置(两个方向各验一次 —— 夹具里的旧值不能恰好等于期望值)
        expect(applySmartFields({ ...backend, enabled: false }, readSmartFields(backend), true).enabled).toBe(true);
        expect(applySmartFields({ ...backend, enabled: true }, readSmartFields(backend), false).enabled).toBe(false);
        expect(applySmartFields({ score: {} }, readSmartFields({}), true).enabled).toBe(true);
        // 扁平的旧字段名不得再出现
        expect(out).not.toHaveProperty('latency_weight');
        expect(out).not.toHaveProperty('half_life_hours');
        // 不改入参
        expect(backend.score.weights.latency_p90).toBe(0.5);
    });

    it('接线:设置框经这两个函数读写,保存时带当前开关', () => {
        expect(settings).toMatch(/readSmartFields\(/);
        expect(settings).toMatch(/applySmartFields\([\s\S]{0,900}?smartToggle\?\.checked \?\? false\)/);
    });
});

describe('F13 / F12 · 自定义启动参数', () => {
    it('前端不再有一份比后端窄的黑名单;保存失败显示在框里且不重启', () => {
        expect(settings).not.toMatch(/findBlockedCustomArg/);
        const save = between(settings, "invoke(COMMANDS.PATCH_SETTINGS, { patch: { custom_args: customArgs } })", "submitRuntimeIntent('core_args_changed'");
        expect(save).toMatch(/catch \(saveErr\) \{[\s\S]*?setError\([\s\S]*?return;/);
    });

    it('占位提示是后端允许的参数(以前的 `--ext-ui ui` 本身就被拒)', () => {
        expect(settings).not.toMatch(/--ext-ui ui/);
        expect(settings).toMatch(/textarea\.placeholder = '-m'/);
    });

    it('TUN 经系统组件运行时如实说「不生效」,不再说「内核已重启」', () => {
        expect(settings).toMatch(/getApiMode\(\) === 'service' && customArgs\.length > 0\)[\s\S]{0,200}?customArgsIgnoredInService/);
    });
});

describe('J13 / F17 · 恢复默认', () => {
    const restore = between(settings, 'invoke(COMMANDS.RESTORE_DEFAULTS)', 'Bus.emit(Events.CONFIG_UPDATED);');

    it('按后端的真实值整页回填(不在前端再猜一遍默认值)', () => {
        expect(restore).toMatch(/invoke\(COMMANDS\.GET_SETTINGS\)/);
        for (const field of ['default_skip_cert_verify', 'lightweight_mode', 'tray_speed_enabled', 'default_utls_fingerprint', 'latency_timeout_ms', 'locked_prefs', 'smart_auto_test']) {
            expect(restore, `恢复默认后没回填 ${field}`).toContain(`after.${field}`);
        }
        expect(restore).toMatch(/adoptLatencyTimeoutMs\(after\.latency_timeout_ms\)/);
    });

    it('快捷键回默认;发出 SETTINGS_RESTORED 让自持状态的模块(DNS 改写开关)重新回填', () => {
        expect(restore).toMatch(/resetShortcutsToDefaults/);
        expect(restore).toMatch(/Bus\.emit\(Events\.SETTINGS_RESTORED\)/);
        expect(read('ui/dns-shared.js')).toMatch(/Bus\.on\(Events\.SETTINGS_RESTORED,[\s\S]{0,60}?hydrateFromCore\(\)/);
    });

    it('自定义启动参数被清掉时冷重启(参数热重载改不了)', () => {
        expect(restore).toMatch(/else if \(argsReset\)[\s\S]{0,120}?submitRuntimeIntent\('core_args_changed', \{[^}]*customArgs: \[\]/);
    });

    it('确认框说清楚保留什么', () => {
        const zh = /** @type {any} */ (translations).zh.restoreDefaultsConfirm;
        expect(zh).toMatch(/订阅/);
        expect(zh).toMatch(/TUN/);
    });
});

describe('F16 / J19 / F27 · 内核版本检查', () => {
    const update = between(settings, 'checkUpdateBtn.onclick = async () => {', '// --- Smart Proxy Selector ---');

    it('F16:检查失败不再说「已是最新」', () => {
        const failed = update.indexOf('if (!latest)');
        const upToDate = update.indexOf('t.notifNoUpdate');
        expect(failed, '检查失败分支不见了').toBeGreaterThanOrEqual(0);
        expect(failed).toBeLessThan(upToDate);
        expect(update.slice(failed, upToDate)).toMatch(/notifUpdateCheckFailed[\s\S]*?'error'/);
    });

    it('J19:结束时按最近一次结论恢复按钮,不再一律放开', () => {
        expect(update).not.toMatch(/checkUpdateBtn\.disabled = false/);
        expect(update).toMatch(/finally \{[\s\S]*?applyCoreRow\(lastCoreRow\)/);
    });

    it('F27:部分成功按结果分类、按平台措辞;英文细节进运行日志', () => {
        const t = /** @type {any} */ (translations).zh;
        const mac = coreUpdatePartialMessage({ serviceOutcome: 'cancelled' }, t, 'macos');
        const win = coreUpdatePartialMessage({ serviceOutcome: 'cancelled' }, t, 'windows');
        expect(mac).not.toMatch(/UAC/);
        expect(mac).toContain(t.authPromptMacos);
        expect(win).toContain('UAC');
        expect(coreUpdatePartialMessage({ serviceOutcome: 'install_failed' }, t, 'windows')).toBe(t.coreUpdatePartialInstall);
        expect(coreUpdatePartialMessage({ serviceOutcome: 'compatibility_failed' }, t, 'windows')).toBe(t.coreUpdatePartialInstall);
        expect(coreUpdatePartialMessage({ serviceOutcome: 'preflight_failed' }, t, 'macos')).toBe(t.coreUpdatePartialPreflight);
        expect(coreUpdatePartialMessage({ serviceOutcome: 'runtime_restore_failed' }, t, 'macos')).toBe(t.coreUpdatePartialRuntime);
        expect(settings).not.toMatch(/updateResult\.warning \|\| 'Core updated, but service mode needs attention\.'/);
        expect(settings).toMatch(/addAppMessage\('info', `\[core update\] \$\{updateResult\.warning\}`\)/);
    });

    it('F27:版本行带上系统组件里那份内核的版本(不同时才显示)', () => {
        expect(settings).toMatch(/invoke\(COMMANDS\.GET_SERVICE_CORE_VERSION\)/);
        expect(between(settings, 'const serviceCorePart = async () => {', 'const refreshCoreUpdateStatus'))
            .toMatch(/normalizeVersion\(serviceVersion\) === normalizeVersion\(currentCoreVersion\)\) return ''/);
    });
});

describe('J18 / F20 / L12 · 系统组件行', () => {
    const row = between(settings, 'export function initServiceMode() {', '\n}\n');

    it('J18:打开「系统与兼容」子页、TUN 变化时都重查', () => {
        expect(row).toMatch(/Bus\.on\(Events\.SETTINGS_PANEL_SHOWN,[\s\S]{0,120}?key === 'settingsSystemCompatibility'[\s\S]{0,40}?refresh\(\)/);
        expect(row).toMatch(/appStore\.subscribe\('isTunEnabled',[\s\S]{0,60}?refresh\(\)/);
        // 事件确实会被发出:切子页时,以及从别的页回到设置页时
        expect(settings).toMatch(/activeKey = key;\s*Bus\.emit\(Events\.SETTINGS_PANEL_SHOWN, key\)/);
        expect(settings).toMatch(/\[data-nav="settings"\]'\)\?\.addEventListener\('click'[\s\S]{0,120}?SETTINGS_PANEL_SHOWN/);
    });

    it('F20:查询失败显示「无法查询」,不再伪造一个「未安装」', () => {
        expect(row).not.toMatch(/catch \{\s*s = \{ installed: false, running: false, compatible: null \};/);
        expect(row).toMatch(/if \(status\.query_error\) \{[\s\S]{0,200}?serviceStatusUnknown/);
    });

    it('L12:TUN 正经由系统组件运行时,先关 TUN 再卸', () => {
        const uninstall = between(row, 'async function uninstall() {', 'async function repair()');
        const off = uninstall.indexOf('turnTunOffAndWait()');
        const run = uninstall.indexOf('runServiceCommand(COMMANDS.SERVICE.UNINSTALL)');
        expect(off, '卸载前没有先关 TUN').toBeGreaterThan(0);
        expect(off).toBeLessThan(run);
        expect(uninstall).toMatch(/tunViaService = appStore\.get\('isTunEnabled'\) === true && getApiMode\(\) === 'service'/);
    });
});

describe('F2 / F3 · 网络优化(前端)', () => {
    const optim = read('ui/network-optim.js');

    it('F2:还原即关掉「启动时自动应用」', () => {
        const revert = between(optim, 'await invoke(COMMANDS.REVERT_NET_OPTIM);', 'catch (e)');
        expect(revert).toMatch(/saveSetting\('network_optim_auto_apply', false\)/);
    });

    it('F3:弹窗里的修改项与说明按平台给,每个键两种语言都有', async () => {
        const { networkOptimCopyKeys } = await import('./network-optim.js');
        const en = /** @type {any} */ (translations).en;
        const zh = /** @type {any} */ (translations).zh;
        const win = networkOptimCopyKeys('windows');
        const mac = networkOptimCopyKeys('macos');
        const linux = networkOptimCopyKeys('linux');
        expect(win.changes).toHaveLength(5);
        expect(mac.changes).toHaveLength(3);
        expect(linux.changes).toHaveLength(5);
        for (const key of [...win.changes, ...mac.changes, ...linux.changes, win.info, mac.info, linux.info]) {
            expect(en[key], `en 缺 ${key}`).toBeTruthy();
            expect(zh[key], `zh 缺 ${key}`).toBeTruthy();
        }
        // Windows 不写 Linux 的项目;说明里没有「注册表」
        expect(win.changes.join()).not.toMatch(/networkOptimChange\d/);
        expect(en[win.info]).toMatch(/UAC/);
        expect(en[mac.info]).toMatch(/restarts/);
        expect(en).not.toHaveProperty('networkOptimPlatformNote');
    });
});

describe('J20 / J21 · 开关失败回到保存前的值', () => {
    it('J20:不再按「取反当前值」回滚', () => {
        expect(settings).not.toMatch(/(\w+)\.checked = !\1\.checked/);
        expect(settings).toMatch(/const revertToggleOnSaveFail = \([^)]*previous\) => \{\s*if \(toggle\) toggle\.checked = previous;/);
    });

    it('J20:这些开关保存期间禁用', () => {
        for (const name of ['closeTrayToggle', 'lightweightModeToggle', 'traySpeedToggle', 'hideTimeoutToggle', 'failoverToggle',
            'autostartToggle', 'unifiedDelayToggle', 'ipv6Toggle', 'skipCertToggle', 'allowLanToggle', 'nodeScrollToggle']) {
            expect(settings, `${name} 没有经 whileSaving`).toContain(`${name}?.addEventListener('change', whileSaving(${name},`);
        }
        expect(between(settings, 'const whileSaving = (toggle, run) => async () => {', '};')).toMatch(/toggle\.disabled = true;[\s\S]*finally \{\s*toggle\.disabled = false;/);
    });

    it('J21:uTLS 指纹下拉、节点评分开关、自动测速开关的失败都回滚并可见', () => {
        expect(settings).toMatch(/if \(result\.persisted\) persistedUtlsFp = val;\s*else utlsFpDropdown\?\.setValue\(persistedUtlsFp\);/);
        const smart = between(settings, 'smartToggle.onchange = async () => {', 'Bus.emit(Events.CONFIG_UPDATED');
        expect(smart).toMatch(/catch \(err\) \{[\s\S]*?smartToggle\.checked = previous;[\s\S]*?showNotification\(/);
        const autoTest = between(settings, 'autoTestToggle.onchange = async () => {', 'startSmartAutoTest();');
        expect(autoTest).toMatch(/const r = await saveSetting\('smart_auto_test', enabled\);/);
        expect(autoTest).toMatch(/if \(!r\.ok\) \{[\s\S]*?autoTestToggle\.checked = !enabled;[\s\S]*?return;/);
    });
});

describe('J22 / J11 · 进行中 / 排队时有迹可循', () => {
    it('J22:Geo 与 UWP 按钮在其它网络操作进行中变灰并挂说明', () => {
        expect(settings).toMatch(/if \(updateGeoBtn\) markBusyWhileNetworkUpdating\(updateGeoBtn\);/);
        expect(settings).toMatch(/markBusyWhileNetworkUpdating\(exemptBtn\);/);
        expect(between(settings, 'function markBusyWhileNetworkUpdating(btn) {', '\n}\n')).toMatch(/appStore\.subscribe\('isNetworkUpdating', sync\)/);
    });

    describe('J11:新弹窗排在后面时,正在显示的那个脉冲一下', () => {
        beforeEach(() => {
            vi.stubGlobal('requestAnimationFrame', (/** @type {FrameRequestCallback} */ cb) => { cb(0); return 0; });
        });
        afterEach(() => {
            vi.unstubAllGlobals();
            document.body.innerHTML = '';
        });

        it('第二个 open 让第一个的表面带上 dialog-attention', async () => {
            const dialog = await import('./overlay/dialog.js');
            const tick = () => new Promise((resolve) => setTimeout(resolve, 0));
            const clickLastOk = () => {
                const buttons = document.querySelectorAll('.dialog-footer button');
                /** @type {HTMLButtonElement} */ (buttons[buttons.length - 1]).click();
            };
            const first = dialog.open({ title: 'first', actions: [{ label: 'OK', value: 1 }] });
            await tick();
            const surface = document.querySelector('.dialog-surface');
            expect(surface).not.toBeNull();
            expect(surface?.classList.contains('dialog-attention')).toBe(false);
            const second = dialog.open({ title: 'second', actions: [{ label: 'OK', value: 2 }] });
            expect(surface?.classList.contains('dialog-attention'), '排队时正在显示的弹窗没有任何提示').toBe(true);
            // 收尾:两个都按顺序关掉(队列语义不变:第二个在第一个关闭之后才出现)
            clickLastOk();
            await expect(first).resolves.toBe(1);
            await tick();
            clickLastOk();
            await expect(second).resolves.toBe(2);
        });
    });
});

describe('J8 / J23 · 端口转发', () => {
    it('J8:字符串写法与对象写法都能显示', () => {
        expect(describeTunnel('tcp/udp,127.0.0.1:6553,114.114.114.114:53,proxy')).toEqual({
            network: 'tcp, udp', address: '127.0.0.1:6553', target: '114.114.114.114:53', proxy: 'proxy',
        });
        expect(describeTunnel({ network: ['tcp'], address: '0.0.0.0:1', target: 'a:2' })).toEqual({
            network: 'tcp', address: '0.0.0.0:1', target: 'a:2', proxy: '',
        });
        // 形状不认识也不抛错(以前一条坏的就让列表只画一半)
        expect(() => describeTunnel(null)).not.toThrow();
        expect(() => describeTunnel(42)).not.toThrow();
    });

    it('J23:删除保存期间不再响应连点;按条目本身定位', () => {
        const tunnels = read('ui/settings/tunnels.js');
        const del = between(tunnels, 'delBtn.onclick = async () => {', 'item.appendChild(info);');
        expect(del).toMatch(/if \(deleting\) return;/);
        expect(del).toMatch(/currentTunnels\.indexOf\(tunnel\)/);
        expect(del).toMatch(/finally \{[\s\S]*?deleting = false;/);
        expect(tunnels).not.toMatch(/tunnel\.network\.join/);
    });
});

describe('F22 · DNS 兼容模式不生效时说明', () => {
    it('DNS 改写与 TUN 都关时显示行内说明', () => {
        const html = stripHtml(readFileSync(join(SRC, 'index.html'), 'utf8'));
        expect(html).toMatch(/id="dns-enhanced-mode-inactive"[^>]*data-i18n="dnsEnhancedModeInactive"/);
        const sync = between(settings, 'const syncDnsModeHint = () => {', '};');
        expect(sync).toMatch(/appStore\.get\('isTunEnabled'\) === true \|\| dnsRewriteToggleEl\?\.checked === true/);
        expect(sync).toMatch(/classList\.toggle\('hidden', active\)/);
        for (const ev of ['SETTINGS_PANEL_SHOWN', 'CONFIG_UPDATED', 'SETTINGS_RESTORED']) {
            expect(settings).toContain(`Bus.on(Events.${ev}, syncDnsModeHint)`);
        }
    });
});
