#!/usr/bin/env node
// @ts-check
//
// settings v2 / S10 迁移守卫(发布收口-07 §14.6 · §六守卫表 "settings migration" 行)。
//
// 守住四条回归路:
//   1. `CURRENT_SETTINGS_SCHEMA_VERSION` ≥ 2,**从 v1 到当前版本每一跳都必须有对应的
//      `migrate_settings_vK_to_vK+1` 函数**,且加载路径存在 `< CURRENT` 迁移分支
//      (`needs_migration`)—— schema bump 而无迁移分支正是 N-08「字段存在≠迁移系统存在」;
//      ⚠ 这一条原本硬编码「必须是 2」。schema 抬到 3 时它红了 —— 这正是它该做的,
//      但硬编码只能表达「别动」,不能表达「动了就得补迁移」。改成按跳数校验后,守的是不变量
//      本身:漏一跳照样红,而正当的 bump 不必每次改守卫(改守卫本身就是绕过守卫的入口)。
//   2. 迁移失败/未来 schema 的阻断闩(`SETTINGS_MIGRATION_BLOCKED`)必须存在,且起核路径消费它;
//   3. `enforce_control_plane` 与 `control_plane_owned` 必须存在 —— owned 模式的「None=产品默认/删除」
//      不得退化回旧的「None=继承订阅/YAML」;
//   4. 旧语义注释(`use YAML defaults`)不得回潮到 Settings 受管字段区。
//
// selfTest 每次运行都用合成缺陷输入证明检测器会红。

import { readFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

// ⚠ 用 rust-source 的切片器,不要自己写:`extractFnBody` 是**字符级**括号匹配,
// 对 CRLF 免疫。2026-08-08 一天之内有三条判据栽在「按 '\n' 找终止符」上
// (JS 的 `.` 不匹配 `\r`),其中一条静默溢出到了后面的函数里。
import { extractFnBody, stripComments, stripTestItems } from './rust-source.js';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '../..');

// Rust comments are blanked before scanning (⚠ the naive-scanner bug again, in a different language: without
// it, the doc comment that *explains* the "never stamp CURRENT" rule contains the very string the
// rule forbids, and the guard flags itself — proven in `selfTest`).
// Uses the shared `stripComments` from rust-source. The private regex version here
// deleted instead of blanking (offsets drifted) and cut `//` inside strings except after `:`.

/**
 * @param {{lib: string, coreProcess: string}} corpus
 * @returns {string[]}
 */
function check(corpus) {
  const failures = [];
  const lib = stripComments(corpus.lib);
  // The declaration may be a literal or an alias for the newest `SETTINGS_SCHEMA_Vn`; both
  // are legitimate, and the alias form is what keeps "CURRENT" and "the last hop" from
  // drifting apart.
  const declared = lib.match(/const CURRENT_SETTINGS_SCHEMA_VERSION: u32 = (?:SETTINGS_SCHEMA_V(\d+)|(\d+));/);
  const current = declared ? Number(declared[1] ?? declared[2]) : 0;
  if (current < 2) {
    failures.push(
      `lib.rs: CURRENT_SETTINGS_SCHEMA_VERSION must be declared and >= 2 (07 §14.6), read ${declared ? (declared[1] ?? declared[2]) : 'nothing'}`,
    );
  }
  // Every hop needs its own pure migration function, ITS OWN dispatch site, and its own
  // version constant. Checking only that the function is declared is what let the previous
  // version of this guard claim "every hop is wired" while production ran exactly one hop:
  // `migrate_settings_v2_to_v3` was gated on `< CURRENT` and stamped
  // `= CURRENT`, so a v4 build would have taken a v2 file straight to "v4" without ever
  // running v3→v4. A declaration is not a wiring.
  for (let from = 1; from < current; from++) {
    const to = from + 1;
    const fn = `migrate_settings_v${from}_to_v${to}`;
    const versionConst = `SETTINGS_SCHEMA_V${to}`;
    if (!lib.includes(`fn ${fn}`)) {
      failures.push(`lib.rs: the pure v${from}→v${to} migration function is missing`);
      continue;
    }
    // ≥2 occurrences = the definition plus at least one call site.
    if ((lib.match(new RegExp(`\\b${fn}\\b`, 'g')) || []).length < 2) {
      failures.push(`lib.rs: ${fn} is declared but never called — a hop that nothing dispatches`);
    }
    // The hop must be gated on the version IT produces, not on CURRENT: a `< CURRENT` gate
    // keeps firing after the next bump and starves every later hop.
    if (!lib.includes(`schema_version < ${versionConst}`)) {
      failures.push(`lib.rs: the v${from}→v${to} hop is not gated on \`schema_version < ${versionConst}\``);
    }
  }
  // …and symmetrically, no migration may CLAIM the current version — it may only claim the
  // one it produces. This is the half that cannot be expressed per-hop, because the defect is
  // the presence of a token rather than the absence of one.
  if (/schema_version\s*=\s*CURRENT_SETTINGS_SCHEMA_VERSION/.test(lib)) {
    failures.push(
      'lib.rs: a migration stamps `schema_version = CURRENT_SETTINGS_SCHEMA_VERSION` — each hop must stamp the version it actually produces (SETTINGS_SCHEMA_Vn)',
    );
  }
  if (
    !lib.includes('needs_migration') ||
    !lib.includes('schema_version < CURRENT_SETTINGS_SCHEMA_VERSION')
  ) {
    failures.push('lib.rs: the load path no longer branches on schema_version < CURRENT (N-08 shape)');
  }
  if (!lib.includes('SETTINGS_MIGRATION_BLOCKED')) {
    failures.push('lib.rs: the migration/future-schema block latch is missing');
  }
  if (corpus.lib.includes('use YAML defaults')) {
    failures.push("lib.rs: the legacy 'None = use YAML defaults' semantics comment is back — owned None means product default/delete");
  }
  if (!corpus.coreProcess.includes('pub fn enforce_control_plane')) {
    failures.push('core_process.rs: enforce_control_plane is missing (§5.10-E)');
  }
  if (!corpus.coreProcess.includes('control_plane_owned')) {
    failures.push('core_process.rs: the control_plane_owned ownership flag is missing');
  }
  if (!corpus.coreProcess.includes('settings_migration_blocked()')) {
    failures.push('core_process.rs: core start no longer consumes the migration block latch (§5.10-D)');
  }
  failures.push(...checkNodeGroupsMigration(corpus.nodeStore));
  return failures;
}

/**
 * ⭐⭐⭐ 「迁移必须在盘上收敛」。
 *
 * 真机缺陷:模板迁移只清内存、从不落盘,而 9 个调用点里有 4 个之后没有任何写盘
 * (其中两个是导入页每次渲染都会打的)—— 于是每读一次就迁移一次、告警一次
 * (3 分钟 25 条),而 `node_groups.json` 的 mtime 停在三天前。
 *
 * ⭐ 为什么这条必须是**源码守卫**而不是 Rust 单测:落盘那一步只能挂在开机路径
 * `resync_group_profiles` 上(`load_node_groups` 在三个写路径上是**持锁**调用的,
 * 而 `GROUPS_WRITE_LOCK` 不可重入),而那个函数要 `AppHandle`,单测起不来。
 * 把 `persist_template_migration(...)` 那一行从它体内删掉,Rust 测试**一条都不会红** ——
 * 正是「写对了,但没接到生产路径上」。
 * @param {string} src `core/node_store.rs` 原文
 */
function checkNodeGroupsMigration(src) {
  const failures = [];
  const production = stripTestItems(stripComments(src));
  if (!/\bfn\s+persist_template_migration\s*\(/.test(production)) {
    failures.push('node_store.rs: persist_template_migration is missing — the template migration has no on-disk convergence step');
    return failures;
  }
  const resync = extractFnBody(production, 'resync_group_profiles');
  if (resync === null) {
    failures.push('node_store.rs: resync_group_profiles could not be sliced — the wiring rule below cannot be evaluated, so treat it as unwired');
  } else if (!resync.includes('persist_template_migration(')) {
    failures.push('node_store.rs: persist_template_migration is declared but the startup path no longer calls it — a convergence step nothing dispatches');
  }
  const persist = extractFnBody(production, 'persist_template_migration');
  if (persist === null) {
    failures.push('node_store.rs: persist_template_migration could not be sliced');
  } else {
    // ⭐ 结构性盲点:`load_node_groups` 自己会先把残留清掉,拿它去问「还要不要迁移」
    // 永远得到「不用」。判定必须读原始档案。
    if (!persist.includes('load_node_groups_state(')) {
      failures.push('node_store.rs: persist_template_migration must decide from load_node_groups_state (the RAW sidecar) — load_node_groups scrubs the residue before you can see it');
    }
    if (/\bload_node_groups\(/.test(persist)) {
      failures.push('node_store.rs: persist_template_migration reads through load_node_groups — that call can never observe the residue it is supposed to detect');
    }
  }
  const migrate = extractFnBody(production, 'migrate_away_from_templates');
  if (migrate === null) {
    failures.push('node_store.rs: migrate_away_from_templates could not be sliced');
  } else if (/emit_(warn|info|error)!/.test(migrate)) {
    failures.push('node_store.rs: migrate_away_from_templates emits a backend event again — it runs on every read, so the warning can never stop (25 events in 3 minutes)');
  }
  return failures;
}

/** Minimal `node_store.rs` shape that satisfies every rule here. */
const NODE_STORE_GOOD = [
  'fn migrate_away_from_templates(groups: &mut NodeGroups) {',
  '    groups.templates.clear();',
  '    groups.default_template = None;',
  '}',
  'fn persist_template_migration(app_data_dir: &std::path::Path) {',
  '    let NodeGroupsLoad::Valid(raw) = load_node_groups_state(app_data_dir) else { return; };',
  '    if raw.templates.is_empty() { return; }',
  '    let _ = update_node_groups(app_data_dir, |_| Ok(()));',
  '}',
  'pub fn resync_group_profiles(app: &AppHandle) {',
  '    persist_template_migration(&paths.app_data_dir);',
  '}',
].join('\n');

function selfTest() {
  /** A minimal corpus that satisfies every hop rule up to `current`. */
  const hop = (from) => [
    `fn migrate_settings_v${from}_to_v${from + 1}(`,
    `    settings.schema_version = SETTINGS_SCHEMA_V${from + 1};`,
    `if settings.schema_version < SETTINGS_SCHEMA_V${from + 1} { migrate_settings_v${from}_to_v${from + 1}(settings) }`,
  ].join('\n');
  const good = {
    lib: [
      'const CURRENT_SETTINGS_SCHEMA_VERSION: u32 = 2;',
      hop(1),
      'let needs_migration = settings.schema_version < CURRENT_SETTINGS_SCHEMA_VERSION;',
      'static SETTINGS_MIGRATION_BLOCKED: AtomicBool = AtomicBool::new(false);',
    ].join('\n'),
    coreProcess: [
      'pub fn enforce_control_plane(',
      'pub control_plane_owned: bool,',
      'if crate::settings_migration_blocked() {',
    ].join('\n'),
    nodeStore: NODE_STORE_GOOD,
  };
  if (check(good).length !== 0) {
    throw new Error(`settings-migration selfTest: clean corpus flagged: ${check(good).join('; ')}`);
  }
  // The comment stripper has to be shown to work, or the "never stamp CURRENT" rule flags the
  // doc comment that explains it (fifth occurrence in this repo).
  if (stripComments('// settings.schema_version = CURRENT_SETTINGS_SCHEMA_VERSION;').includes('schema_version')) {
    throw new Error('settings-migration selfTest: the Rust comment stripper does not strip line comments');
  }
  if (stripComments('/// x = CURRENT_SETTINGS_SCHEMA_VERSION\nlet a = 1;').includes('CURRENT')) {
    throw new Error('settings-migration selfTest: the Rust comment stripper does not strip doc comments');
  }
  if (!stripComments('let path = "http://x"; // note').includes('http://x')) {
    throw new Error('settings-migration selfTest: the Rust comment stripper eats `//` inside strings');
  }
  // A legitimate later schema still passes, as long as every hop is fully wired.
  const goodV3 = {
    ...good,
    lib: good.lib.replace('u32 = 2;', 'u32 = 3;').concat(`\n${hop(2)}`),
  };
  if (check(goodV3).length !== 0) {
    throw new Error(`settings-migration selfTest: valid v3 corpus flagged: ${check(goodV3).join('; ')}`);
  }
  // Each of the four ways a hop can be half-wired must be caught SEPARATELY — the failure
  // this rule exists for was a hop that was declared, so "declared" is the weakest evidence.
  /** @type {[string, {lib: string, coreProcess: string}, string][]} */
  const halfWired = [
    ['no function at all',
      { lib: good.lib.replace('u32 = 2;', 'u32 = 3;'), coreProcess: good.coreProcess },
      'v2→v3 migration function is missing'],
    ['declared but never called',
      { lib: goodV3.lib.replace('migrate_settings_v2_to_v3(settings)', 'nothing()'), coreProcess: good.coreProcess },
      'declared but never called'],
    ['gated on CURRENT instead of its own version',
      { lib: goodV3.lib.replace('schema_version < SETTINGS_SCHEMA_V3', 'schema_version < CURRENT_SETTINGS_SCHEMA_VERSION'), coreProcess: good.coreProcess },
      'not gated on'],
    ['stamps CURRENT instead of the version it produces',
      { lib: goodV3.lib.replace('schema_version = SETTINGS_SCHEMA_V3', 'schema_version = CURRENT_SETTINGS_SCHEMA_VERSION'), coreProcess: good.coreProcess },
      'each hop must stamp the version it actually produces'],
  ];
  for (const [label, corpus, marker] of halfWired) {
    if (corpus.lib === goodV3.lib && label !== 'no function at all') {
      throw new Error(`settings-migration selfTest: the "${label}" mutation changed nothing`);
    }
    if (!check({ ...good, ...corpus }).some((f) => f.includes(marker))) {
      throw new Error(`settings-migration selfTest: a half-wired hop ("${label}") was NOT flagged`);
    }
  }
  // ── 四种「迁移不收敛」各自单独证明会红 ──────────────────────
  // ⭐ 一条一条来,不合并:它们坏的方式互不相同,合并只能证明「至少有一条会红」。
  /** @type {[string, string, string][]} */
  const nodeStoreDefects = [
    ['落盘步骤整个没有',
      NODE_STORE_GOOD.replace(/fn persist_template_migration[\s\S]*?\n\}\n/, ''),
      'has no on-disk convergence step'],
    ['写了但开机路径不调它',
      NODE_STORE_GOOD.replace('    persist_template_migration(&paths.app_data_dir);', '    let _ = app;'),
      'startup path no longer calls it'],
    ['拿会自我清洗的读法去判定',
      NODE_STORE_GOOD.replace('load_node_groups_state(app_data_dir)', 'load_node_groups(app_data_dir)'),
      'can never observe the residue'],
    ['告警又挂回每次读盘的那个函数上',
      NODE_STORE_GOOD.replace('    groups.templates.clear();', '    crate::emit_warn!(Config, X, "dropped");'),
      'emits a backend event again'],
  ];
  for (const [label, nodeStore, marker] of nodeStoreDefects) {
    if (nodeStore === NODE_STORE_GOOD) {
      throw new Error(`settings-migration selfTest: the "${label}" mutation changed nothing`);
    }
    if (!check({ ...good, nodeStore }).some((f) => f.includes(marker))) {
      throw new Error(`settings-migration selfTest: node-groups defect ("${label}") was NOT flagged`);
    }
  }
  // ⭐ 正向对照:切片器真的切到了函数体,而不是「找不到就当空串一路绿」。
  const slicedBody = extractFnBody(NODE_STORE_GOOD, 'resync_group_profiles');
  if (slicedBody === null || !slicedBody.includes('persist_template_migration(')) {
    throw new Error('settings-migration selfTest: extractFnBody did not slice resync_group_profiles');
  }
  const bad = {
    lib: [
      'const CURRENT_SETTINGS_SCHEMA_VERSION: u32 = 1;',
      '// Global user preferences (all None = use YAML defaults)',
      'fn load_settings_or_recover(path) -> Settings { serde_json::from_str(&content) }',
    ].join('\n'),
    coreProcess: 'pub fn reassert_locked_prefs(',
    // 这一半保持干净 —— 本块要证明的是 settings 那七条,node_groups 的四条上面单独证过。
    nodeStore: NODE_STORE_GOOD,
  };
  const failures = check(bad);
  const expected = [
    'must be declared and >= 2',
    'no longer branches on schema_version < CURRENT',
    'block latch is missing',
    "'None = use YAML defaults'",
    'enforce_control_plane is missing',
    'ownership flag is missing',
    'no longer consumes the migration block latch',
  ];
  for (const marker of expected) {
    if (!failures.some((failure) => failure.includes(marker))) {
      throw new Error(`settings-migration selfTest: defective input NOT flagged for: ${marker}`);
    }
  }
}

function main() {
  selfTest();
  const corpus = {
    lib: readFileSync(resolve(ROOT, 'apps/desktop/src-tauri/src/lib.rs'), 'utf8'),
    coreProcess: readFileSync(
      resolve(ROOT, 'apps/desktop/src-tauri/src/core/core_process.rs'),
      'utf8',
    ),
    nodeStore: readFileSync(
      resolve(ROOT, 'apps/desktop/src-tauri/src/core/node_store.rs'),
      'utf8',
    ),
  };
  const failures = check(corpus);
  if (failures.length > 0) {
    console.error(`✗ settings-migration audit: ${failures.length} violation(s)`);
    for (const failure of failures) console.error(`  - ${failure}`);
    process.exit(1);
  }
  const declared = corpus.lib.match(
    /const CURRENT_SETTINGS_SCHEMA_VERSION: u32 = (?:SETTINGS_SCHEMA_V(\d+)|(\d+));/,
  );
  const current = declared?.[1] ?? declared?.[2];
  console.log(
    `OK — settings schema v${current}: every migration hop, the block latch, and control-plane ownership are wired; the node-group template migration converges on disk.`,
  );
}

main();
