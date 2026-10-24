// @ts-nocheck
/**
 * 推送前二次确认与代码审计:修复的结构判据。
 *
 * 行为能单测的(解锁判定、日志拼法、切换计时、香港开关、快捷键迁移、服务净化……)在各自模块的测试里;
 * 这里只收「只能看代码形状」的那几条。每一条对应审计里的一个编号 —— 把对应的缺陷写回去,相应用例必须变红
 * (记录了逐条的负向对照)。
 */
import { describe, expect, it } from 'vitest';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { stripJsComments } from '../../../packages/scripts/js-source.js';
import { collectRustFiles, readProduction, relPosix } from '../../../packages/scripts/rust-source.js';
import { translations } from './i18n.js';

const SRC = dirname(fileURLToPath(import.meta.url));
const APP = join(SRC, '..');
const RS = join(APP, 'src-tauri', 'src');
const REPO = join(APP, '..', '..');
/** @param {string} rel */
const js = (rel) => stripJsComments(readFileSync(join(SRC, rel), 'utf8'));
/** @param {string} rel */
const rs = (rel) => readFileSync(join(RS, rel), 'utf8');
/** Rust 源码去掉 `//` 整行注释(含 `///`)。 @param {string} src */
const rsCode = (src) => src.split('\n').filter((l) => !l.trim().startsWith('//')).join('\n');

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

describe('P0', () => {
    it('P0-2:构建链不再用 node_modules 原版覆盖打过补丁的 SortableJS', () => {
        const pkg = JSON.parse(readFileSync(join(APP, 'package.json'), 'utf8'));
        expect(pkg.scripts['build:css']).not.toMatch(/copy-sortable/);
        expect(pkg.scripts['dev:css']).not.toMatch(/copy-sortable/);
        // 手动升级时,见到补丁就拒绝覆盖
        expect(pkg.scripts['copy-sortable']).toMatch(/PAW 本地补丁/);
        expect(pkg.scripts['copy-sortable']).toMatch(/process\.exit\(1\)/);
        expect(readFileSync(join(SRC, 'vendor', 'sortable.esm.js'), 'utf8')).toMatch(/PAW 本地补丁/);
    });

    it('P0-4:生产代码用到的 tokio 特性,正式依赖里要自己开(只在 dev-dependencies 里开 / 靠别的包顺带 ⇒ 测试绿、打包可能编不过)', () => {
        const toml = readFileSync(join(RS, '..', 'Cargo.toml'), 'utf8');
        const deps = toml.slice(toml.indexOf('\n[dependencies]'), toml.indexOf('\n[', toml.indexOf('\n[dependencies]') + 2));
        const tokio = /^tokio\s*=\s*\{[^}]*\}/m.exec(deps)?.[0] ?? '';
        expect(tokio, '[dependencies] 里找不到 tokio').not.toBe('');
        const production = collectRustFiles(RS).map((file) => ({ file: relPosix(RS, file), code: readProduction(file) }));
        // 不只 `macros` —— `tokio::fs` 以前靠 tauri 顺带打开
        for (const [feature, use] of /** @type {const} */ ([
            ['macros', /\btokio::(?:join|try_join|select)!|#\[tokio::main\]/],
            ['fs', /\btokio::fs::/],
            ['process', /\btokio::process::/],
            ['signal', /\btokio::signal::/],
        ])) {
            const users = production.filter(({ code }) => use.test(code)).map(({ file }) => file);
            if (feature === 'macros' || feature === 'fs') {
                // 自检:已知的用处(解锁检测的 join!、smart_state 的 fs)确实被认出来了 —— 认不出是判据坏了
                expect(users.length, `一个用到 tokio ${feature} 的生产文件都没认出来`).toBeGreaterThan(0);
            }
            if (users.length > 0) {
                expect(tokio, `这些生产文件用了 tokio ${feature}:${users.join(', ')}`).toContain(`"${feature}"`);
            }
        }
    });

    it('P0-3 / B-P2-5:Linux 自启动 —— appimage 先转 PathBuf;目录与插件一致($HOME/.config);文件不在不算失败', () => {
        const lib = rsCode(rs('lib.rs'));
        const linux = between(lib, '#[cfg(target_os = "linux")]\nfn quote_autostart_entry(', '\n}\n');
        expect(linux).toMatch(/\.appimage\s*\.map\(std::path::PathBuf::from\)/);
        // 复核 R5:与插件同一个 home(`dirs::home_dir`,空 / 没设 HOME 时退回用户数据库),不直接读环境变量
        expect(linux).toMatch(/\.path\(\)\s*\.home_dir\(\)/);
        expect(linux).not.toMatch(/var_os\("HOME"\)/);
        expect(linux).not.toMatch(/XDG_CONFIG_HOME/);
        expect(linux).toMatch(/ErrorKind::NotFound => return Ok\(\(\)\)/);
    });
});

describe('P1', () => {
    it('P1-1:macOS 卸载系统组件后,原来经它运行的内核要重新拉起(否则断网)', () => {
        const settings = js('ui/settings.js');
        const fn = between(settings, 'async function uninstall()', '\n    }\n');
        const flag = fn.indexOf("const coreViaService = getApiMode() === 'service';");
        const call = fn.indexOf('runServiceCommand(COMMANDS.SERVICE.UNINSTALL)');
        expect(flag, '要在卸载之前记下内核是不是经系统组件运行').toBeGreaterThanOrEqual(0);
        expect(flag).toBeLessThan(call);
        expect(fn.slice(call)).toMatch(/if \(coreViaService\) \{\s*try \{\s*await submitRuntimeIntent\('user_restart'\);/);
    });
});

describe('复核 · 解锁检测', () => {
    it('F3:解锁检测的并发名额全进程共用(以前每次调用各建一个)', () => {
        const mod = rs('core/media_unlock.rs');
        expect(mod).toMatch(/static CHECK_SLOTS: std::sync::LazyLock<Arc<Semaphore>>/);
        const fn = between(mod, 'pub async fn check_media_unlock(', '\n}\n');
        expect(fn).toMatch(/let limiter = Arc::clone\(&CHECK_SLOTS\);/);
        expect(fn).not.toMatch(/Semaphore::new\(/);
    });
});

describe('复核 · 平台与系统集成', () => {
    it('A-F3:提权运行的 cmd.exe 路径取自 GetSystemDirectoryW,不读环境变量 SystemRoot', () => {
        const optim = rsCode(rs('core/network_optim.rs'));
        expect(optim).not.toMatch(/var_os\("SystemRoot"\)/);
        expect(between(optim, 'fn system32() -> std::path::PathBuf {', '\n}\n')).toMatch(/GetSystemDirectoryW\(/);
        expect(readFileSync(join(RS, '..', 'Cargo.toml'), 'utf8')).toMatch(/"Win32_System_SystemInformation"/);
    });

    it('A-F4 / A-F5:恢复默认 —— 开关按后端真实值回填;运行时重建之后才发 SETTINGS_RESTORED', () => {
        const settings = js('ui/settings.js');
        const handler = between(settings, 'restoreDefaultsBtn.onclick = async () => {', '\n        };\n');
        expect(handler).not.toMatch(/closeTrayToggle\.checked = true;/);
        // 复核 F3:读不回来时按平台默认兜底(Linux 上默认是 false)
        expect(handler).toMatch(/closeTrayToggle\.checked = restoredBool\('close_to_tray', !isLinux\(\)\);/);
        const reload = handler.indexOf('await loadSettingsFromCore();');
        const emit = handler.indexOf('Bus.emit(Events.SETTINGS_RESTORED);');
        expect(reload).toBeGreaterThan(0);
        expect(emit, 'SETTINGS_RESTORED 要在运行时重建、重新读回之后').toBeGreaterThan(reload);
        expect(handler.indexOf("submitRuntimeIntent('settings_changed')")).toBeLessThan(emit);
    });

    it('A-F6:节点评分设置读不出来就不开对话框(以前按空对象保存,把 smart.toml 冲成默认值)', () => {
        const settings = js('ui/settings.js');
        const load = between(settings, 'config = await prism.smartConfig();', 'const fields = readSmartFields(config);');
        // 复核 F4:读失败 ⇒ 报错 + 问一句;只有用户同意才用默认值打开(保存会覆盖)
        expect(load).toMatch(/catch \(err\) \{[\s\S]*?showNotification\(withDetail\(i18nT\('smartConfigLoadFailed'\), err\), 'error'\);[\s\S]*?showConfirmModal\([\s\S]*?if \(!reset\) return;\s*config = \{\};\s*\}/);
    });

    it('A-F7:自定义参数不生效的说法是「内核经系统组件运行时」(macOS 上与 TUN 无关)', () => {
        for (const lang of ['en', 'zh']) {
            expect(translations[lang].customArgsIgnoredInService, lang).not.toMatch(/TUN/);
        }
    });

    it('A-F8 / J15:切换语言只重画文字,不重新检查(不联网、不起进程、不动「立即更新」按钮)', () => {
        const settings = js('ui/settings.js');
        const onLang = between(settings, 'Bus.on(Events.LANGUAGE_CHANGED, () => {\n        paintCoreStatusText();', '});');
        expect(onLang).not.toMatch(/refreshCoreUpdateStatus|refreshGeoStatus|applyCoreRow|applyUpdateRow/);
        expect(onLang).toMatch(/paintGeoStatusText\(\);/);
    });

    it('A-F9:「修复」的英文兜底不再说两次 UAC', () => {
        expect(js('ui/settings.js')).not.toMatch(/two UAC prompts/);
        expect(js('ui/service-setup.js')).not.toMatch(/two UAC prompts/);
    });

    it('B-P2-2:服务模式的内核日志镜像与导出 / 日志文件夹同一个根(便携版)', () => {
        const mirror = rsCode(rs('core/service_log_mirror.rs'));
        const fn = between(mirror, 'fn mirror_path(', '\n}\n');
        expect(fn).toMatch(/resolve_app_paths\(app\)/);
        expect(fn).not.toMatch(/\.path\(\)\.app_data_dir\(\)/);
    });

    it('B-P2-3:Linux 的 getcap 按绝对路径找;polkit 规则读不了是「不知道」', () => {
        const tun = rsCode(rs('core/tun_manager.rs'));
        const fn = between(tun, 'pub fn linux_tun_permission_status(', '\n}\n');
        expect(fn).toMatch(/\["\/usr\/sbin\/getcap", "\/sbin\/getcap", "getcap"\]/);
        expect(fn).not.toMatch(/Path::new\(LINUX_POLKIT_RULE\)\.exists\(\)/);
        expect(tun).toMatch(/pub polkit_rule: Option<bool>,/);
        const row = js('ui/settings.js');
        // 复核 F1 / R6:两项都可能是 null;只在确知有东西可撤时给「撤销」
        expect(tun).toMatch(/pub core_caps: Option<bool>,/);
        expect(row).toMatch(/const granted = !!state && \(caps === true \|\| polkit === true\);/);
        expect(row).toMatch(/revokeBtn\.hidden = !granted;/);
        expect(translations.zh.linuxTunPermissionGrantedRuleUnknown).toMatch(/[一-鿿]/);
    });
});

describe('复核 · 订阅与节点', () => {
    it('F5:macOS 系统组件的 poll 立即返回却没有连接时退避,不空转', () => {
        const server = readFileSync(join(REPO, 'crates', 'service', 'src', 'ipc', 'unix_server.rs'), 'utf8');
        const fn = between(server, 'fn wait_for_connection(', '\n}\n');
        expect(fn).toMatch(/let ready = unsafe \{ libc::poll\(&mut fd, 1, ms\) \};/);
        expect(fn).toMatch(/libc::POLLERR \| libc::POLLHUP \| libc::POLLNVAL/);
        expect(fn).toMatch(/std::thread::sleep\(ACCEPT_ERROR_BACKOFF\);/);
        expect(fn).not.toMatch(/let _ = unsafe/);
    });

    it('F7:「我的图片」说明:支持的格式与大小、建议分辨率 2560 × 1440(16:9 壁纸存盘上限;以前写 2560 × 1600)', () => {
        expect(translations.zh.skinHint).toBe('支持 PNG、JPG、WebP 与 GIF 格式，单张不超过 10 MB；建议分辨率不低于 2560 × 1440；最多保存 3 张。');
        expect(translations.en.skinHint).toBe('Supports PNG, JPG, WebP and GIF, up to 10 MB each. Recommended resolution: 2560 × 1440 or higher. Up to 3 images are kept.');
    });
});

describe('复核(独立审查,前端)', () => {
    it('F2:切换语言时更新按钮的悬停提示也换语言(只改提示,不碰可点状态)', () => {
        const settings = js('ui/settings.js');
        const onLang = between(settings, 'Bus.on(Events.LANGUAGE_CHANGED, () => {\n        paintCoreStatusText();', '});');
        expect(onLang).toMatch(/for \(const \[btn, input\] of lastUpdateRowInput\) applyUpdateTitle\(btn, input\);/);
        const title = between(settings, 'const applyUpdateTitle = (btn, input) => {', '\n    };\n');
        expect(title).not.toMatch(/\.disabled\s*=/);
    });

    it('F5:编辑器保存回滚的报错是「前缀 + 原因」(没有半角冒号 + Error: 前缀)', () => {
        const editor = js('ui/settings/config-editor.js');
        expect(editor).toMatch(/throw new Error\(withDetail\(t\.editContentApplyRolledBack/);
        expect(editor).not.toMatch(/String\(applyErr\)/);
    });

    it('F6:订阅二维码生成失败有前缀', () => {
        const subs = js('ui/settings/subscriptions.js');
        expect(subs).toMatch(/: withDetail\(i18nT\('nodeQrFailed'\), err\), 'error'\);/);
        expect(subs).not.toMatch(/: reason, 'error'\)/);
    });

    it('F7:点「确定」等结果期间框里又改了,旧的报错不再写', () => {
        const dialog = js('ui/add-subscription-dialog.js');
        const submit = between(dialog, 'const submit = async (ctx) => {', '\n    };\n');
        expect(submit).toMatch(/const mine = \+\+seq;[\s\S]*?const kind = await pastedContentKind\(text\);\s*if \(mine !== seq\) return;\s*setError\(missMessage\(kind\)\);/);
    });

    it('F8:提示同时说「订阅内容」与「节点链接」(单条节点链接贴进来也准确;后来改了句式)', () => {
        expect(translations.zh.subInputIsContent).toMatch(/节点链接[\s\S]*订阅内容|订阅内容[\s\S]*节点链接/);
        expect(translations.en.subInputIsContent).toContain('subscription content or node links');
    });

    it('F9:前一步已经成功、后一步失败时,不说成整件事失败', () => {
        const settings = js('ui/settings.js');
        expect(settings).toMatch(/try \{\s*await submitRuntimeIntent\('geo_updated'\);\s*\} catch \(restartErr\) \{\s*showNotification\(withDetail\(i18nT\('geoUpdatedRestartFailed'\), restartErr\)/);
        expect(settings).toMatch(/\} catch \(refreshErr\) \{\s*showNotification\(withDetail\(i18nT\('coreUpdatedRefreshFailed'\), refreshErr\), 'warning'\);/);
        expect(js('ui/settings/subscriptions.js')).toMatch(/\} else \{\s*showNotification\(withDetail\(i18nT\('subUpdatedApplyFailed'\), err\), 'error'\);/);
        const shortcut = js('ui/global-shortcut.js');
        expect(shortcut).toMatch(/try \{\s*await updateSysProxyUI\(\);\s*await updateTrayStatus\(\);\s*\} catch \(refreshErr\) \{\s*apiLogger\.warn/);
        for (const key of ['geoUpdatedRestartFailed', 'coreUpdatedRefreshFailed', 'subUpdatedApplyFailed']) {
            expect(translations.zh[key], key).toMatch(/[一-鿿]/);
            expect(translations.en[key], key).toBeTruthy();
        }
    });
});
