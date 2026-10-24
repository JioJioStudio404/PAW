#!/usr/bin/env node
// @ts-check
//
// Which node types, and which option keys, the bundled mihomo core understands.
//
// mihomo decodes a proxy mapping into a Go option struct and silently DROPS every key the struct
// does not declare (`common/structure`: exact key, else case-insensitive with `_` read as `-`; no
// ErrorUnused). So `mihomo -t` passing proves nothing about key names: a node imported with a
// misspelled or invented key passes the check and then runs without that setting — the "imported
// but degraded" outcome we forbid. The only authority on key names is the core's source.
//
// This script reads that source for one release tag and writes
// `crates/core/src/config/mihomo_schema.rs`:
//   · PROXY_TYPES          — every `type:` in `adapter/parser.go` except the built-in policies;
//   · BUILTIN_POLICY_TYPES — `direct` / `dns` / `reject` / `rematch` (policies, not nodes);
//   · PROXY_KEYS           — per type, every option key, nested ones dot-joined (`ws-opts.path`);
//   · PLUGIN_KEYS          — per ss plugin, the keys of its `plugin-opts`.
// Only key NAMES are taken (facts about the configuration interface), no code.
//
//   node packages/scripts/gen-mihomo-schema.js             # tag from bundled-assets.lock.json
//   node packages/scripts/gen-mihomo-schema.js v1.19.31    # explicit tag
//
// `check-mihomo-schema.js` (offline, CI) holds the generated file to the lock's core tag.

import { readFileSync, writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = dirname(fileURLToPath(import.meta.url));
const LOCK = resolve(__dirname, 'bundled-assets.lock.json');
const OUT = resolve(__dirname, '../../crates/core/src/config/mihomo_schema.rs');

const tag = process.argv.slice(2).find((a) => /^v\d+\.\d+\.\d+$/.test(a))
    ?? JSON.parse(readFileSync(LOCK, 'utf8')).core.tag;
const RAW = `https://raw.githubusercontent.com/MetaCubeX/mihomo/${tag}/`;

/** @param {string} url */
async function text(url) {
    const res = await fetch(url);
    if (!res.ok) throw new Error(`${url}: HTTP ${res.status}`);
    return res.text();
}

const BUILTIN = ['direct', 'dns', 'reject', 'rematch'];
// `option.Plugin == <pkg>.Mode` in shadowsocks.go — the constants' values (transport/<pkg>).
const PLUGIN_MODE_CONSTANTS = {
    'shadowtls.Mode': 'shadow-tls',
    'restls.Mode': 'restls',
    'jls.Mode': 'jls',
    'kcptun.Mode': 'kcptun',
};

const listing = /** @type {{name: string}[]} */ (JSON.parse(
    await text(`https://api.github.com/repos/MetaCubeX/mihomo/contents/adapter/outbound?ref=${tag}`),
));
const files = listing.map((f) => f.name).filter((n) => n.endsWith('.go') && !n.endsWith('_test.go'));
/** @type {Record<string, string>} */
const sources = {};
for (const name of files) sources[name] = await text(`${RAW}adapter/outbound/${name}`);
const parser = await text(`${RAW}adapter/parser.go`);
// ⭐ 三期(T8):规则类型表 —— 方案的「整行写法」按它逐行检查(写错的类型说出来,不装作生效)。
const ruleParser = await text(`${RAW}rules/parser.go`);
// ⭐ 四期(T8):分组字段表 —— 方案「源码」里的分组字段按它核对(内核不认识的键静默忽略)。
const groupListing = /** @type {{name: string}[]} */ (JSON.parse(
    await text(`https://api.github.com/repos/MetaCubeX/mihomo/contents/adapter/outboundgroup?ref=${tag}`),
));
/** @type {Set<string>} */
const groupKeySet = new Set();
for (const f of groupListing.map((x) => x.name).filter((n) => n.endsWith('.go') && !n.endsWith('_test.go'))) {
    const src = await text(`${RAW}adapter/outboundgroup/${f}`);
    for (const m of src.matchAll(/`group:"([a-z0-9-]+)/g)) groupKeySet.add(m[1]);
}
const groupKeys = [...groupKeySet].sort();
for (const must of ['name', 'type', 'proxies', 'filter', 'url', 'interval', 'tolerance', 'include-all']) {
    if (!groupKeys.includes(must)) throw new Error(`adapter/outboundgroup: group key ${must} not recognised`);
}

/** @typedef {{name: string, type: string, tag: string}} Field */
/** @type {Map<string, Field[]>} */
const structs = new Map();
for (const src of Object.values(sources)) {
    for (const m of src.matchAll(/type (\w+) struct \{([\s\S]*?)\n\}/g)) {
        /** @type {Field[]} */
        const fields = [];
        for (const raw of m[2].split('\n')) {
            const line = raw.replace(/\/\/.*$/, '').trim();
            if (!line) continue;
            const tagMatch = line.match(/`([^`]*)`/);
            const decl = (tagMatch ? line.slice(0, tagMatch.index) : line).trim().split(/\s+/);
            const fieldTag = tagMatch ? tagMatch[1] : '';
            if (decl.length === 1) fields.push({ name: '', type: decl[0].replace(/^\*/, ''), tag: fieldTag });
            else fields.push({ name: decl[0], type: decl.slice(1).join(' '), tag: fieldTag });
        }
        // A struct defined twice (build-tag variants) keeps the richer definition.
        if ((structs.get(m[1])?.length ?? -1) < fields.length) structs.set(m[1], fields);
    }
}

/** @param {string} fieldTag @param {string} tagName */
function keyOf(fieldTag, tagName) {
    const m = fieldTag.match(new RegExp(`${tagName}:"([^"]*)"`));
    return m ? m[1].split(',')[0] : null;
}

/**
 * Flattened keys of one struct ("a", "a.b", …). Embedded structs merge in; a field whose type is
 * a same-package struct (or a slice of one) nests; anything else (maps, scalars, other packages'
 * types) is a leaf.
 * @param {string} name @param {string} tagName @param {string} prefix @param {string[]} seen
 * @returns {string[]}
 */
function flatten(name, tagName, prefix = '', seen = []) {
    const fields = structs.get(name);
    if (!fields) throw new Error(`struct ${name} not found in adapter/outbound`);
    /** @type {string[]} */
    const out = [];
    for (const f of fields) {
        const key = keyOf(f.tag, tagName);
        if (f.name === '') {
            if (!key && structs.has(f.type)) out.push(...flatten(f.type, tagName, prefix, [...seen, name]));
            continue;
        }
        if (!key || key === '-') continue;
        const path = `${prefix}${key.toLowerCase()}`;
        out.push(path);
        const inner = f.type.replace(/^(\[\]|\*)+/, '');
        if (!f.type.startsWith('map[') && structs.has(inner) && !seen.includes(inner)) {
            out.push(...flatten(inner, tagName, `${path}.`, [...seen, name]));
        }
    }
    return out;
}

/** @type {[string, string][]} */
const cases = [...parser.matchAll(/case "([a-z0-9-]+)":\s*\n\s*\w+ := &outbound\.(\w+)\{/g)].map((m) => [m[1], m[2]]);
if (cases.length < 20) throw new Error(`parser.go: only ${cases.length} proxy cases recognised`);
const smux = flatten('SingMuxOption', 'proxy', 'smux.');

const proxyKeys = cases
    .filter(([type]) => !BUILTIN.includes(type))
    .map(([type, struct]) => [type, [...new Set(['name', 'type', ...flatten(struct, 'proxy'), 'smux', ...smux])].sort()]);

const ss = sources['shadowsocks.go'];
/** @type {[string, string[]][]} */
const pluginKeys = [];
// Each `option.Plugin == X {` branch decodes `option.PluginOpts` into one variable; that
// variable's struct literal names the option struct.
for (const branch of ss.split(/option\.Plugin == /).slice(1)) {
    const head = branch.match(/^("([a-z0-9-]+)"|(\w+\.Mode)) \{/);
    const target = branch.match(/decoder\.Decode\(option\.PluginOpts, &?(\w+)\)/);
    if (!head || !target) continue;
    const literal = branch.match(new RegExp(`${target[1]} := &?(\\w+)\\{`));
    const plugin = head[2] ?? PLUGIN_MODE_CONSTANTS[/** @type {keyof typeof PLUGIN_MODE_CONSTANTS} */ (head[3])];
    if (!plugin) throw new Error(`shadowsocks.go: unknown plugin constant ${head[3]}`);
    if (!literal) throw new Error(`shadowsocks.go: no option struct for plugin ${plugin}`);
    pluginKeys.push([plugin, [...new Set(flatten(literal[1], 'obfs'))].sort()]);
}
if (pluginKeys.length < 6) throw new Error(`shadowsocks.go: only ${pluginKeys.length} plugins recognised`);

// `func ParseRule(...)` 里 switch 的每个 case:`case "A":` 或 `case "A", "B":`。带 `RC.ParseParams(params)`
// 的那几类接受 `no-resolve` / `src` 参数。
const parseRule = ruleParser.slice(ruleParser.indexOf('func ParseRule('));
const ruleCases = [...parseRule.matchAll(/case ((?:"[A-Z0-9-]+"(?:,\s*)?)+):([\s\S]*?)(?=\n\s*case |\n\s*default:|\n\})/g)];
/** @type {string[]} */
const ruleTypes = [];
/** @type {string[]} */
const ruleTypesWithParams = [];
for (const m of ruleCases) {
    const names = [...m[1].matchAll(/"([A-Z0-9-]+)"/g)].map((x) => x[1]);
    ruleTypes.push(...names);
    if (/RC\.ParseParams\(params\)/.test(m[2])) ruleTypesWithParams.push(...names);
}
for (const must of ['DOMAIN', 'DOMAIN-SUFFIX', 'GEOSITE', 'GEOIP', 'IP-CIDR', 'RULE-SET', 'AND', 'OR', 'NOT', 'MATCH']) {
    if (!ruleTypes.includes(must)) throw new Error(`rules/parser.go: rule type ${must} not recognised`);
}

/** @param {string[]} xs */
const strs = (xs) => xs.map((x) => `"${x}"`).join(', ');
const rust = `// GENERATED by packages/scripts/gen-mihomo-schema.js from mihomo ${tag} — do not edit by hand.
//
// The node types and option keys of the bundled core, read from its source
// (\`adapter/parser.go\`, \`adapter/outbound/*.go\`). mihomo silently ignores keys it does not
// declare, so these tables — not \`mihomo -t\` — decide whether a key name is real.
// \`check-mihomo-schema.js\` holds MIHOMO_SCHEMA_TAG to the core tag in bundled-assets.lock.json.

/// The mihomo release these tables were generated from.
pub const MIHOMO_SCHEMA_TAG: &str = "${tag}";

/// Every node \`type:\` the core can build.
pub const PROXY_TYPES: &[&str] = &[${strs(proxyKeys.map(([t]) => /** @type {string} */ (t)))}];

/// Types the parser accepts that are built-in policies, not nodes.
pub const BUILTIN_POLICY_TYPES: &[&str] = &[${strs(BUILTIN)}];

/// Option keys per node type, lowercase, nested keys dot-joined. A key with no \`key.\` children
/// holds a free-form value (a scalar, a list, or a map such as \`headers\`).
pub const PROXY_KEYS: &[(&str, &[&str])] = &[
${proxyKeys.map(([t, keys]) => `    ("${t}", &[${strs(/** @type {string[]} */ (keys))}]),`).join('\n')}
];

/// \`plugin-opts\` keys per shadowsocks plugin (decoded case-insensitively, no \`_\`→\`-\`).
pub const PLUGIN_KEYS: &[(&str, &[&str])] = &[
${pluginKeys.map(([p, keys]) => `    ("${p}", &[${strs(keys)}]),`).join('\n')}
];

/// Every rule type \`rules/parser.go\` \`ParseRule\` accepts (\`TYPE,payload,target[,params]\`).
pub const RULE_TYPES: &[&str] = &[${strs(ruleTypes)}];

/// Rule types that take the \`no-resolve\` / \`src\` parameters (\`RC.ParseParams\`).
pub const RULE_TYPES_WITH_PARAMS: &[&str] = &[${strs(ruleTypesWithParams)}];

/// Every proxy-group key the core decodes (\`group:"…"\` tags in \`adapter/outboundgroup/*.go\`).
pub const GROUP_KEYS: &[&str] = &[${strs(groupKeys)}];
`;
writeFileSync(OUT, rust);
console.log(`[gen-mihomo-schema] ${tag}: ${proxyKeys.length} node types, ${pluginKeys.length} ss plugins, ${ruleTypes.length} rule types, ${groupKeys.length} group keys → ${OUT}`);
