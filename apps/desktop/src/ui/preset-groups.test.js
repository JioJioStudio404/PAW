// @ts-nocheck
/**
 * 第一部分 · 预设分组的界面显示(名字按界面语言、图标、说明)与接线。
 */
import { describe, expect, it } from 'vitest';
import { existsSync, readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { GENERIC_GROUP_ICON, PRESET_GROUPS, groupIconHtml, presetGroupDescription, presetGroupLabel } from './preset-groups.js';
import { GROUP_ICONS } from './group-icon-table.js';
import { setLanguage, translations } from '../i18n.js';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
const REPO = join(SRC, '..', '..', '..');
const read = (/** @type {string} */ p) => readFileSync(p, 'utf8');

/** Rust `preset.rs` 里 `GROUP_NAMES` 的 15 个组名(按常量名解析)。 */
function rustGroupNames() {
    const src = read(join(REPO, 'crates', 'core', 'src', 'config', 'preset.rs'));
    const consts = Object.fromEntries([...src.matchAll(/pub const (\w+): &str = "([^"]+)";/g)].map((m) => [m[1], m[2]]));
    const list = src.match(/pub const GROUP_NAMES: \[&str; \d+\] = \[([^\]]+)\]/);
    expect(list, 'GROUP_NAMES 不见了 —— 判据失去目标').not.toBeNull();
    return list[1].split(',').map((s) => s.trim()).filter(Boolean).map((id) => consts[id]);
}

/** Rust `preset.rs` 里 `SERVICES` 的服务子分组名(`svc("组名", 大分组, …)` / `svc_cn(…)`)。 */
function rustSubGroupNames() {
    const src = read(join(REPO, 'crates', 'core', 'src', 'config', 'preset.rs'));
    const block = src.match(/pub const SERVICES: &\[Service\] = &\[([\s\S]*?)\n\];/);
    expect(block, 'SERVICES 不见了 —— 判据失去目标').not.toBeNull();
    // `svc_cn(` = 国内大模型 —— 以前只认 `svc(`,会把它们整个漏掉
    return [...block[1].matchAll(/\bsvc(?:_cn)?\(\s*"([^"]+)",/g)].map((m) => m[1]);
}

describe('preset group views', () => {
    it('⭐ 名单与 Rust 预设的 15 个大分组 + 75 个服务子分组完全一致(组名契约;含 6 个国内大模型、社交媒体与开发者服务)', () => {
        const names = rustGroupNames();
        expect(names).toHaveLength(15);
        const subs = rustSubGroupNames();
        expect(subs).toHaveLength(75);
        expect(subs.every(Boolean)).toBe(true);
        expect(Object.keys(PRESET_GROUPS)).toEqual([...names, ...subs]);
    });

    it('通用组按界面语言显示,品牌名不翻译;不是预设的原样', () => {
        setLanguage('en');
        expect(presetGroupLabel('节点选择')).toBe('Proxy');
        expect(presetGroupLabel('其他流量')).toBe('Everything Else');
        expect(presetGroupLabel('Telegram')).toBe('Telegram');
        expect(presetGroupLabel('机场自带的组')).toBe('机场自带的组');
        setLanguage('zh');
        expect(presetGroupLabel('节点选择')).toBe('节点选择');
        expect(presetGroupLabel('支付金融')).toBe('支付金融');
        expect(presetGroupDescription('机场自带的组')).toBe('');
        expect(presetGroupDescription('AI 服务')).toContain('香港');
    });

    it('每个预设分组的名字键与说明键中英都有', () => {
        for (const view of Object.values(PRESET_GROUPS)) {
            for (const key of [view.label, view.desc].filter(Boolean)) {
                expect(translations.en[key], `en.${key}`).toBeTruthy();
                expect(translations.zh[key], `zh.${key}`).toBeTruthy();
            }
        }
    });

    it('⭐ 分组说明用行业通用写法 —— 不写「快 N ms 才换」「没认出」「回国」,不用破折号', () => {
        // 服务子分组是品牌名,没有说明
        for (const view of Object.values(PRESET_GROUPS).filter((v) => v.desc)) {
            for (const lang of ['zh', 'en']) {
                const text = translations[lang][view.desc];
                expect(text, `${lang}.${view.desc}`).not.toMatch(/快\s*\d+\s*ms|没认出|回国|——|—/);
                expect(text, `${lang}.${view.desc}:说明不能只是组名`).not.toMatch(/^(Telegram)$/);
            }
        }
        expect(translations.zh.presetGroupAutoDesc).toContain('容差 150ms');
        expect(translations.en.presetGroupAutoDesc).toContain('150ms tolerance');
    });

    it('品牌图标文件都在、都登记了许可证;其余分组用通用图标(D-4:不出现空白)', () => {
        const notice = read(join(SRC, 'assets', 'unlock-logos', 'NOTICE.md'));
        for (const [name, view] of Object.entries(PRESET_GROUPS)) {
            if (view.logo) {
                expect(existsSync(join(SRC, 'assets', 'unlock-logos', view.logo)), view.logo).toBe(true);
                expect(notice).toContain(`\`${view.logo}\``);
                expect(groupIconHtml(name)).toContain(`assets/unlock-logos/${view.logo}`);
            } else if (view.icon) {
                // 没有解锁检测的服务子分组用分组图标表里的图标
                const entry = GROUP_ICONS.find((e) => e.id === view.icon);
                expect(entry, view.icon).toBeTruthy();
                expect(existsSync(join(SRC, 'assets', /** @type {any} */ (entry).file)), view.icon).toBe(true);
                expect(groupIconHtml(name)).toContain(`assets/${/** @type {any} */ (entry).file}`);
            } else {
                expect(groupIconHtml(name)).toContain('<svg');
            }
        }
        // 每个服务子分组都有品牌图标(不落到通用 / 类别图标)
        for (const name of rustSubGroupNames()) {
            const view = PRESET_GROUPS[name];
            expect(Boolean(view.logo || view.icon), `${name} 没有品牌图标`).toBe(true);
        }
        expect(groupIconHtml('机场自带的组')).toBe(GENERIC_GROUP_ICON);
    });
});

describe('preset group wiring', () => {
    const RS = join(SRC, '..', 'src-tauri', 'src');

    it('代理页分组头用预设的图标、显示名与说明;控制组那行也按界面语言', () => {
        const proxies = read(join(SRC, 'ui', 'proxies.js'));
        expect(proxies).toContain('iconEl.innerHTML = groupIconHtml(name);');
        expect(proxies).toContain('nameEl.textContent = presetGroupLabel(name);');
        expect(proxies).toContain("groupLabelEl.textContent = path.map(presetGroupLabel).join(' › ');");
    });

    it('⭐ 设置页「分流规则库」:立即更新只下载不重启;已下载未生效时出现「立即生效」;自动更新开关与间隔', () => {
        const settings = read(join(SRC, 'ui', 'settings.js'));
        const updateAt = settings.indexOf('await invoke(COMMANDS.UPDATE_GEO_DATA)');
        expect(updateAt, '找不到「立即更新」的调用 —— 判据失去目标').toBeGreaterThan(0);
        const update = settings.slice(updateAt, settings.indexOf("const applyGeoBtn = document.getElementById('apply-geo-btn');"));
        expect(update.length).toBeGreaterThan(0);
        expect(update, '立即更新不能重启内核(D-7)').not.toContain('submitRuntimeIntent');
        const apply = settings.slice(settings.indexOf("applyGeoBtn?.addEventListener('click'"));
        expect(apply).toContain("await submitRuntimeIntent('geo_updated');");
        expect(settings).toContain("document.getElementById('apply-geo-btn')?.classList.toggle('hidden', !pending);");
        expect(settings).toContain('{ geo_auto_update: next }');
        expect(settings).toContain('{ geo_update_interval_hours: hours }');
        expect(settings).toContain("void listen('geo-data-updated'");
        const html = read(join(SRC, 'index.html'));
        for (const id of ['apply-geo-btn', 'setting-geo-auto-update', 'geo-interval-select']) expect(html).toContain(`id="${id}"`);
        for (const v of ['24', '72', '168']) expect(html).toContain(`data-value="${v}"`);
    });

    it('⭐ GeoIP 库 / 分流规则库两行;一个「立即更新」(GeoIP 行)、一个自动更新开关(分流规则库行);没有说明文字', () => {
        const html = read(join(SRC, 'index.html'));
        const at = (/** @type {string} */ s) => html.indexOf(s);
        for (const id of ['geoip-status-text', 'geo-status-text', 'update-geo-btn', 'apply-geo-btn', 'setting-geo-auto-update']) {
            expect(html.split(`id="${id}"`).length - 1, id).toBe(1);
        }
        // 顺序:GeoIP 行(状态 → 状态点 → 立即更新 → 立即生效)→ 分流规则库行(状态 → 自动更新)
        expect(at('id="geoip-status-text"')).toBeLessThan(at('id="geo-update-dot"'));
        expect(at('id="geo-update-dot"')).toBeLessThan(at('id="update-geo-btn"'));
        expect(at('id="update-geo-btn"')).toBeLessThan(at('id="apply-geo-btn"'));
        expect(at('id="apply-geo-btn"')).toBeLessThan(at('id="geo-status-text"'));
        expect(at('id="geo-status-text"')).toBeLessThan(at('id="setting-geo-auto-update"'));
        expect(html).not.toContain('geoDataDesc');
        const settings = read(join(SRC, 'ui', 'settings.js'));
        expect(settings).toContain("[[geoIpStatusText, 'geoip'], [geoStatusText, 'geosite']]");
        // 每一行只看自己那个文件的状态(不是合并后的总状态)
        expect(settings).toContain('const file = status[key] || {};');
        expect(settings).toContain("outcome?.changed === false ? 'notifGeoUpToDate' : 'notifGeoDownloaded'");
        const paint = settings.slice(settings.indexOf('function paintGeoStatusText() {'), settings.indexOf('async function refreshGeoStatus() {'));
        expect(paint, '不再显示上游的标签名「latest」(G5)').not.toMatch(/local_version|latest_version/);
    });

    it('⭐ 与上游一致的文件不下载、不替换;待生效按文件、在起核之后换过才算', () => {
        const updater = read(join(RS, 'updater.rs'));
        const fetch = updater.slice(updater.indexOf('async fn fetch_geo_file('), updater.indexOf('/// 一个 Geo 文件这次的结果'));
        const skip = fetch.indexOf('if local_file_matches(&core_dir.join(name), &expected).await {');
        expect(skip).toBeGreaterThan(0);
        expect(skip).toBeLessThan(fetch.indexOf('// 2. download'));
        expect(updater).toContain('pending_restart: present && geo_file_pending(file_modified_millis(path), started),');
        expect(updater).toContain('Ok(false) => failing = false, // 已是最新:不换文件、不报');
    });

    it('⭐ Rust 侧:预设经 C2 一处生成;链接订阅 / 文件导入套预设;规则数据更新核对分类、不重启、后台自动更新;Q9 删除', () => {
        const nodeStore = read(join(RS, 'core', 'node_store.rs'));
        // 第二部分零期:同一处生成,多带了分组成员(§7.10);一期:按这个目标用的方案生成(预设 = 渲染预设方案)
        // 三期:规则数据(随包分类 + 清单)经注册表给(§22.1),仍是同一处
        expect(nodeStore).toMatch(/match jiojiopaw_core::config::scheme::build_scheme_config_with\(\s*scheme,\s*members,\s*data,\s*&index_picks,?\s*\)\s*\{/);
        const combo = read(join(RS, 'core', 'combo_store.rs'));
        // 方案只有预设(开了 AdGuard ⇒ 预设 + AdGuard),由这一轮的规则数据给(`data.scheme()`)
        expect(combo).toMatch(/node_store::build_group_profile_yaml_with\(\s*members,\s*&data\.ctx\(\),\s*&combo\.members,\s*data\.scheme\(\),\s*&combo\.name,?\s*\)/);
        const preset = read(join(RS, '..', '..', '..', '..', 'crates', 'core', 'src', 'config', 'preset.rs'));
        expect(preset).toMatch(/scheme::build_scheme_config\(&preset_scheme\(\), proxies, available, picks\)/);
        const sub = read(join(RS, 'core', 'subscription.rs'));
        expect(sub).toContain('match nodes_text_to_clash_yaml_reporting(&content, available) {');
        expect(sub).toContain('apply_preset_if_bare(&mut yaml_val, available);');
        const cm = read(join(RS, 'core', 'config_manager.rs'));
        expect(cm).toContain('super::subscription::apply_preset_if_bare(&mut yaml, available.as_deref());');
        const updater = read(join(RS, 'updater.rs'));
        const fetch = updater.slice(updater.indexOf('async fn fetch_geo_file('), updater.indexOf('/// 新的 `GeoSite.dat` 是否含预设用到的全部分类。'));
        expect(fetch.indexOf('check_geosite_categories(&tmp)')).toBeGreaterThan(fetch.indexOf('verify_sha256(&tmp, &expected)'));
        expect(fetch.indexOf('check_geosite_categories(&tmp)')).toBeLessThan(fetch.indexOf('std::fs::rename(&tmp, &final_path)'));
        // 离线时后台更新每小时失败一次 ⇒ 只报一串失败的第一次,不每小时点一次红点
        expect(updater).toContain('if !std::mem::replace(&mut failing, true) {');
        // 专用事件码,不借用别的
        expect(sub).toMatch(/SUB_NO_RULES,\s*"This subscription has proxy groups but no rules/);
        expect(nodeStore).toMatch(/PRESET_RULES_SKIPPED,\s*"The local rule data lacks categories/);
        const lib = read(join(RS, 'lib.rs'));
        expect(lib).toContain('updater::spawn_geo_auto_update(app.handle().clone());');
        expect(lib).toContain('la::purge_legacy_rule_file_archives(&archive_paths.app_data_dir)');
        const proc = read(join(RS, 'core', 'core_process.rs'));
        expect(proc.match(/\.inspect\(\|_\| crate::updater::note_core_started\(\)\)/g)?.length).toBe(2);
    });
});
