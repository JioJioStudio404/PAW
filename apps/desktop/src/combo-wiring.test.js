/**
 * 组合订阅的接线判据(跨 Rust / JS,源码级)。
 *
 * 组合订阅是派生档案:来源一变就得重新生成(C4),字节变了经同一个事件交给前端唯一的监听。触发点分散在
 * 订阅更新、删除、改名、编辑正文保存、节点库写入五处 —— 漏一处都编译得过、单测全绿,只是那条路径上
 * 组合订阅悄悄停在旧节点(教训:「必须同时改 N 处」的结构漏一处不会变红)。⇒ 逐处钉住。
 */
import { describe, expect, it } from 'vitest';
import { readdirSync, readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const RS = join(HERE, '..', 'src-tauri', 'src');
const read = (/** @type {string} */ p) => readFileSync(p, 'utf8');

/** 取一个 Rust 函数体(到下一个顶格 `}`)。 @param {string} src @param {string} head */
function fnBody(src, head) {
    const at = src.indexOf(head);
    expect(at, `${head} 不见了 —— 判据会空转`).toBeGreaterThanOrEqual(0);
    const end = src.indexOf('\n}\n', at);
    return src.slice(at, end < 0 ? undefined : end);
}

describe('combined subscriptions are refreshed on every source change', () => {
    it('订阅更新(单个 / 批量 / 定时都经过 download_sub_inner)', () => {
        const src = read(join(RS, 'core', 'subscription.rs'));
        // 外层只是去凭据的包装;写盘在 _raw 里
        expect(fnBody(src, 'pub(crate) async fn download_sub_inner(')).toContain('download_sub_inner_raw(');
        const body = fnBody(src, 'async fn download_sub_inner_raw(');
        const commit = body.indexOf('commit_v1_download(');
        const refresh = body.indexOf('combo_store::refresh_dependents(app, &result.name)');
        expect(commit).toBeGreaterThan(0);
        expect(refresh, '下载落盘之后要刷新引用它的组合').toBeGreaterThan(commit);
    });

    it('删除 / 改名 / 编辑正文保存', () => {
        const src = read(join(RS, 'core', 'config_manager.rs'));
        expect(fnBody(src, 'pub async fn delete_config(')).toContain('combo_store::refresh_dependents(&app, &clean_name)');
        expect(fnBody(src, 'pub async fn rename_config(')).toContain('combo_store::rename_origin(&app, &clean_old, &clean_new)');
        expect(fnBody(src, 'pub async fn write_config_file(')).toContain('combo_store::refresh_dependents(&app, &config_file_name)');
    });

    it('节点库写入:同一事务里重新生成,结算时把变了的交给前端', () => {
        const src = read(join(RS, 'core', 'node_store.rs'));
        expect(fnBody(src, 'fn persist_nodes_with_metadata(')).toContain('combo_store::regenerate_for_library(');
        expect(fnBody(src, '    fn settle_as_deleted(')).toContain('combo_store::notify_regenerated(app, &self.regenerated)');
    });

    it('启动时整体重新生成一遍', () => {
        const lib = read(join(RS, 'lib.rs'));
        const groups = lib.indexOf('node_store::resync_group_profiles(app.handle());');
        const combos = lib.indexOf('combo_store::resync_all(app.handle());');
        expect(groups).toBeGreaterThan(0);
        expect(combos).toBeGreaterThan(groups);
    });

    it('事件名两端一致,前端在启动时注册了唯一的监听', () => {
        const store = read(join(RS, 'core', 'combo_store.rs'));
        expect(store).toContain('pub const PROFILES_REGENERATED: &str = "profiles-regenerated";');
        expect(read(join(HERE, 'ui', 'profile-regenerated.js'))).toContain("export const PROFILES_REGENERATED = 'profiles-regenerated';");
        expect(read(join(HERE, 'main.js'))).toContain('initProfileRegeneratedListener()');
    });
});

describe('combined subscriptions share the node-group plumbing', () => {
    it('C2:默认分流与节点分组同一处生成', () => {
        const store = read(join(RS, 'core', 'combo_store.rs'));
        // 三期:同一处,经注册表给规则数据(`_with`)
        expect(fnBody(store, 'fn generate(')).toContain('node_store::build_group_profile_yaml_with(');
        expect(store).not.toMatch(/default_rules\s*\(/);
    });

    it('C6:0 个可用节点的组合与空节点分组同一道切换闸、同一条订阅管理规则', () => {
        const nodeStore = read(join(RS, 'core', 'node_store.rs'));
        expect(fnBody(nodeStore, 'pub(crate) fn is_empty_node_group_profile(')).toContain('combo_store::KIND_COMBINED');
        const subs = read(join(HERE, 'ui', 'settings', 'subscriptions.js'));
        expect(subs).toContain("(c.kind === 'node-group' || c.kind === 'combined') && nodeCountOf(c) === 0 && c.name !== currentConfig");
    });

    it('§5.3 / §十:代理节点页的节点卡片带来源提示;订阅管理的组合卡片按来源列出流量', () => {
        const proxies = read(join(HERE, 'ui', 'proxies.js'));
        expect(fnBody(proxies, 'export async function renderProxies(')).toContain('comboSourceTitles = await comboTitlesForActive();');
        expect(proxies).toContain('const comboTitle = comboSourceTitles.get(name);');
        expect(proxies).toContain('if (comboTitle) card.title = comboTitle;');
        const subs = read(join(HERE, 'ui', 'settings', 'subscriptions.js'));
        expect(subs).toContain('if (combo) item.title = comboQuotaTitle(combo, configs, t);');
        // 卡片与组合提示共用同一处流量解析
        expect(subs).toContain('const { upload, download, total, expireTs } = parseQuota(configInfo.sub_info);');
    });

    it('F5:测速 / 复制分享链接 / 二维码都能按 key 找到组合里的节点', () => {
        const probe = fnBody(read(join(RS, 'core', 'probe_core.rs')), 'fn open_blocking(');
        expect(probe).toContain('combo_store::derived_proxies(&paths)');
        expect(probe).toContain('combo_store::node_key(&fp)');
        const find = fnBody(read(join(RS, 'core', 'node_store.rs')), 'pub(crate) fn find_node_by_fingerprint(');
        expect(find).toContain('combo_store::find_by_key(&paths, fp)');
    });
});

// ⭐ 推送前全量审计的修复。每条都是「漏了也编译得过、单测全绿」的接线 ⇒ 逐条钉住。
describe('combined-subscription audit fixes are wired', () => {
    it('A1-P1:定时更新命中「正在用的组合」引用的订阅 ⇒ 后端应用(轻量模式下没有前端监听)', () => {
        const sched = read(join(RS, 'core', 'subscription_scheduler.rs'));
        expect(sched).toContain('if is_active_profile(app, &name) || active_combo_uses(app, &name) {');
        expect(fnBody(sched, 'fn active_combo_uses(')).toContain('combo_store::combo_file_uses(app, &file, name)');
    });

    it('A1-P3:重置节点库也重新生成组合;组合的重载只走 profiles-regenerated 一个出口', () => {
        const nodeStore = read(join(RS, 'core', 'node_store.rs'));
        const reset = fnBody(nodeStore, 'pub async fn node_store_force_reset(');
        expect(reset).toContain('combo_store::regenerate_for_library(&paths, &mut metadata, &empty)');
        expect(reset).toContain('pruned.regenerated = changed');
        expect(fnBody(nodeStore, 'fn persist_nodes_with_metadata(')).not.toContain('report.changed.extend');
    });

    it('A3-P1 / A1-P2-3:只拦「换到」空分组;正在用的那份被删空照常应用并报警', () => {
        const coordSrc = read(join(RS, 'config_coordinator.rs'));
        expect(fnBody(coordSrc, 'pub async fn switch_config_hot(')).toContain(
            'if let Some(rejected) = empty_node_profile_gate(&app, &paths, &profile)? {',
        );
        const coord = fnBody(coordSrc, 'fn empty_node_profile_gate(');
        const gate = coord.indexOf('is_empty_node_group_profile(paths, profile)');
        const inUse = coord.indexOf('if !in_use {');
        const reject = coord.indexOf('HotSwitchOutcome::Rejected');
        expect(gate).toBeGreaterThan(0);
        expect(inUse, '拒绝之前先问是不是正在用的那份').toBeGreaterThan(gate);
        expect(reject).toBeGreaterThan(inUse);
        expect(coord).toContain('NODE_PROFILE_EMPTIED');
        const store = read(join(RS, 'core', 'combo_store.rs'));
        expect(fnBody(store, 'pub(crate) fn notify_regenerated(')).toContain('warn_if_active_emptied(app, changed);');
        expect(fnBody(store, 'fn warn_if_active_emptied(')).toContain('NODE_PROFILE_EMPTIED');
    });

    it('A1-P3:组合订阅不进链式代理的来源下拉;0 节点组合被拒时说组合自己的话', () => {
        const chain = read(join(HERE, 'ui', 'proxy-chain.js'));
        expect(chain).toContain("if (c?.kind === 'proxy-chain' || c?.kind === 'combined') continue;");
        const lifecycle = read(join(HERE, 'ui', 'lifecycle.js'));
        expect(lifecycle).toContain("rejectedReason.includes('has no usable nodes yet')");
        expect(read(join(RS, 'config_coordinator.rs'))).toContain('has no usable nodes yet');
    });

    it('A2-P1 / A2-P3-9:进「节点组合」页按 store 切整套子标签;订阅管理的「→」与右键都设子标签', () => {
        const nodes = read(join(HERE, 'ui', 'settings', 'nodes.js'));
        expect(nodes).toContain('if (moduleShowActiveTab) moduleShowActiveTab();');
        expect(nodes).toContain('moduleShowActiveTab = () => setNodesTab(activeTab());');
        const subs = read(join(HERE, 'ui', 'settings', 'subscriptions.js'));
        expect(subs.match(/appStore\.set\('nodesActiveTab'/g)?.length).toBe(2);
    });

    it('⭐ A2-P3-6:运行时读提示文字一律经 readTitle(悬停中 title 是空串)', () => {
        // 允许的读法:刚写完 title 紧接着读(同一行 aria-label 同步)、数据对象的 title 字段
        const allowed = [
            /setAttribute\('aria-label', \w+\.title\)/,
            /\bview\.title\b/,
            /\bopts\.title\b/,
            /\boptions\.title\b/,
        ];
        /** @type {string[]} */
        const offenders = [];
        const walk = (/** @type {string} */ dir) => {
            for (const entry of readdirSync(dir, { withFileTypes: true })) {
                const path = join(dir, entry.name);
                if (entry.isDirectory()) {
                    if (entry.name !== 'vendor' && entry.name !== 'node_modules') walk(path);
                    continue;
                }
                if (!entry.name.endsWith('.js') || entry.name.endsWith('.test.js')) continue;
                if (entry.name === 'tooltip.js' || entry.name === 'i18n.js') continue;
                read(path).split('\n').forEach((line, i) => {
                    if (/^\s*(\/\/|\*)/.test(line)) return;
                    for (const m of line.matchAll(/[\w\])]\.title\b(?!\s*=[^=])/g)) {
                        if (allowed.some((re) => re.test(line))) continue;
                        offenders.push(`${path}:${i + 1}: ${line.trim()} (${m[0]})`);
                    }
                });
            }
        };
        walk(HERE);
        expect(offenders, '读 title 请用 ui/tooltip.js 的 readTitle').toEqual([]);
        expect(read(join(HERE, 'ui', 'settings.js'))).toContain('btn.dataset.titleBeforeBusy = readTitle(btn);');
    });
});
