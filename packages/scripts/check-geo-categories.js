#!/usr/bin/env node
/**
 * 第一部分 · 预设分流用到的 GeoSite 分类,必须都在**随包**的 `GeoSite.dat` 里。
 *
 * 为什么:mihomo 加载 `GEOSITE,<分类>` 时当场试加载,分类不存在就报错 ⇒ 整份配置被拒 ⇒ 断网。
 * 随包规则数据取的是 MetaCubeX 的 `latest`(`bundled-assets.lock.json`),上游哪天删了 / 改名了一个分类,
 * 我们写死在 `crates/core/src/config/preset.rs` 里的规则就会变成那条坏规则。运行时有两道兜底
 * (装配时跳过缺的分类、更新时缺分类不替换),这里是第三道:**构建时就红**,不让缺分类的数据进安装包。
 *
 * 用法:`node packages/scripts/check-geo-categories.js [--require] [path/to/GeoSite.dat]`
 *   - 默认读 `apps/desktop/src-tauri/bundled/GeoSite.dat`(`fetch-bundled-assets.js` 取到的那份);
 *   - 文件不在:本地跳过(打印原因);`--require`(CI 取完随包资产之后)⇒ 红。
 */
import { existsSync, readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..', '..');
const PRESET = join(ROOT, 'crates', 'core', 'src', 'config', 'preset.rs');
const args = process.argv.slice(2);
const requireFile = args.includes('--require');
const datPath = args.find((a) => !a.startsWith('--')) || join(ROOT, 'apps', 'desktop', 'src-tauri', 'bundled', 'GeoSite.dat');

/** 预设规则里的 `Match::Site("…")`(去掉 `@` 属性、小写、去重)。 */
export function presetCategories(source) {
    const out = new Set();
    for (const m of source.matchAll(/Match::Site\("([^"]+)"\)/g)) out.add(m[1].split('@')[0].toLowerCase());
    return [...out];
}

/** 读 varint;越界返回 null。 @param {Uint8Array} buf @param {{at: number}} pos */
function varint(buf, pos) {
    let result = 0;
    let mul = 1;
    for (;;) {
        if (pos.at >= buf.length) return null;
        const byte = buf[pos.at++];
        result += (byte & 0x7f) * mul;
        if ((byte & 0x80) === 0) return result;
        mul *= 128;
        if (mul > 2 ** 56) return null;
    }
}

/** `GeoSiteList` 里全部分类名(小写)。线格式坏 ⇒ 抛错。 @param {Uint8Array} buf */
export function geositeCategories(buf) {
    const codes = new Set();
    const pos = { at: 0 };
    while (pos.at < buf.length) {
        const key = varint(buf, pos);
        if (key === null) throw new Error('truncated key');
        const field = Math.floor(key / 8);
        const wire = key % 8;
        if (wire !== 2) throw new Error(`unexpected wire type ${wire}`);
        const len = varint(buf, pos);
        if (len === null || pos.at + len > buf.length) throw new Error('entry runs past the end');
        const entry = buf.subarray(pos.at, pos.at + len);
        pos.at += len;
        if (field !== 1) continue;
        const inner = { at: 0 };
        const k = varint(entry, inner);
        if (k === 8 * 1 + 2) {
            const n = varint(entry, inner);
            if (n !== null) codes.add(Buffer.from(entry.subarray(inner.at, inner.at + n)).toString('utf8').toLowerCase());
        }
    }
    if (codes.size === 0) throw new Error('no categories found');
    return codes;
}

function main() {
    const wanted = presetCategories(readFileSync(PRESET, 'utf8'));
    // 判据失去目标(正则没匹配到 / preset.rs 改了写法)时必须红,不能变成「0 个都在」的恒绿。
    if (wanted.length < 20) {
        console.error(`✗ 只从 preset.rs 读到 ${wanted.length} 个分类 —— 判据失去目标了,请更新本脚本。`);
        process.exit(1);
    }
    if (!existsSync(datPath)) {
        const msg = `GeoSite.dat 不在(${datPath})`;
        if (requireFile) {
            console.error(`✗ ${msg} —— CI 取完随包资产之后它必须在。`);
            process.exit(1);
        }
        console.log(`跳过:${msg};CI 里带 --require 会真查。`);
        return;
    }
    const have = geositeCategories(readFileSync(datPath));
    const missing = wanted.filter((c) => !have.has(c));
    if (missing.length > 0) {
        console.error(`✗ 随包 GeoSite.dat 缺预设用到的分类:${missing.join(', ')}`);
        console.error('  上游删除 / 改名了分类 ⇒ 改 crates/core/src/config/preset.rs 的规则(组名不改,§6.5)。');
        process.exit(1);
    }
    console.log(`OK — 预设用到的 ${wanted.length} 个分类都在随包 GeoSite.dat(共 ${have.size} 个分类)里`);
}

// 被测试 import 时不跑;直接执行时跑。
if (process.argv[1]?.replace(/\\/g, '/').endsWith('/check-geo-categories.js')) {
    main();
}
