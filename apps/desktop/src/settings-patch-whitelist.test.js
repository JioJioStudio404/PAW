// 前端写的设置键必须都在后端 `patch_settings` 的 `patch_field!` 白名单里。
//
// 以前 `latency_timeout_ms` 不在白名单:补丁只含这一个键时后端 `modified=false`,直接回 Ok ——
// 前端以为存了,重启后静默回到 10s。已有的 integration 测试只查「每个 Rust 字段都被前端读过」,
// 不查「前端写的键后端收不收」,于是这个方向一直没人守。
//
// ⚠ 盲区(写在这里,别以为全覆盖了):动态拼出来的补丁扫不到 —— 例如 settings.js 里由循环拼的
// `patch` 对象、`saveSettings(settingsPatch)`。只扫字面量 `saveSetting('<key>'`。
import { describe, it, expect } from 'vitest';
import { readFileSync, readdirSync } from 'node:fs';
import { join, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const LIB_RS = join(HERE, '../src-tauri/src/lib.rs');

/** @param {string} dir @returns {string[]} */
function productionJs(dir) {
    return readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
        const full = join(dir, entry.name);
        if (entry.isDirectory()) return entry.name === '_shared' || entry.name === 'vendor' ? [] : productionJs(full);
        return entry.name.endsWith('.js') && !entry.name.endsWith('.test.js') ? [full] : [];
    });
}

/** @returns {Set<string>} `patch_field!(<name>)` 的全部字段名 */
function whitelist() {
    const lib = readFileSync(LIB_RS, 'utf8');
    return new Set([...lib.matchAll(/patch_field!\(\s*([a-z_0-9]+)\s*\)/g)].map((m) => m[1]));
}

describe('settings patch whitelist closure', () => {
    it('the whitelist scan itself finds fields (a scanner that finds nothing is always green)', () => {
        expect(whitelist().size).toBeGreaterThan(30);
    });

    it('every literal saveSetting key is accepted by the backend patch whitelist', () => {
        const accepted = whitelist();
        /** @type {string[]} */
        const rejected = [];
        let seen = 0;
        for (const file of productionJs(HERE)) {
            for (const m of readFileSync(file, 'utf8').matchAll(/saveSetting\(\s*['"]([a-z_0-9]+)['"]/g)) {
                seen++;
                if (!accepted.has(m[1])) rejected.push(`${file.slice(HERE.length + 1)}: ${m[1]}`);
            }
        }
        expect(seen, '一个 saveSetting 调用都没扫到 —— 扫描器坏了').toBeGreaterThan(5);
        expect(rejected, '这些键后端会静默丢弃(patch_settings 回 Ok 却不落盘)').toEqual([]);
    });
});
