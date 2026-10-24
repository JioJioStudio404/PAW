// 端口弹窗显示生效值,而且全部预设好 —— 新装时混合端口 7890、SOCKS5 7891。
import { describe, it, expect } from 'vitest';
import { readFileSync } from 'node:fs';
import { join, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import { APP_DEFAULT_MIXED_PORT, APP_DEFAULT_SOCKS_PORT, portDialogInitialValues } from './port-defaults.js';

const HERE = dirname(fileURLToPath(import.meta.url));
const read = (/** @type {string} */ p) => readFileSync(join(HERE, p), 'utf8');

describe('端口弹窗初始值(第 1 条)', () => {
    it('⭐ 新装(设置里都是空):混合端口显示 7890,SOCKS5 显示 7891', () => {
        expect(portDialogInitialValues({ mixed_port: null, socks_port: null })).toEqual({ mixed: '7890', socks: '7891' });
        expect(portDialogInitialValues({})).toEqual({ mixed: '7890', socks: '7891' });
        expect(portDialogInitialValues(null)).toEqual({ mixed: '7890', socks: '7891' });
    });

    it('设过的照实显示;SOCKS5 关掉(0)显示为空(未启用)', () => {
        expect(portDialogInitialValues({ mixed_port: 7899, socks_port: 7891 })).toEqual({ mixed: '7899', socks: '7891' });
        expect(portDialogInitialValues({ mixed_port: 0, socks_port: 1080 })).toEqual({ mixed: '0', socks: '1080' });
        expect(portDialogInitialValues({ mixed_port: 7890, socks_port: 0 })).toEqual({ mixed: '7890', socks: '' });
    });

    it('SOCKS5 没设过、但混合 / HTTP 端口占了 7891 ⇒ 留空(内核那时不监听它)', () => {
        expect(portDialogInitialValues({ mixed_port: 7891, socks_port: null })).toEqual({ mixed: '7891', socks: '' });
        expect(portDialogInitialValues({ mixed_port: 7890, http_port: 7891 })).toEqual({ mixed: '7890', socks: '' });
        // 混合端口关掉(0)不占 7891 ⇒ 照样预设。
        expect(portDialogInitialValues({ mixed_port: 0 })).toEqual({ mixed: '0', socks: '7891' });
    });

    it('⭐ 前端的默认值与 Rust 的 DEFAULT_MIXED_PORT / DEFAULT_SOCKS_PORT 是同一个数', () => {
        const rust = readFileSync(join(HERE, '..', '..', '..', 'src-tauri', 'src', 'core', 'core_process.rs'), 'utf8');
        const mixed = rust.match(/pub const DEFAULT_MIXED_PORT: u16 = (\d+);/);
        const socks = rust.match(/pub const DEFAULT_SOCKS_PORT: u16 = (\d+);/);
        expect(mixed, 'core_process.rs 里找不到 DEFAULT_MIXED_PORT').not.toBeNull();
        expect(socks, 'core_process.rs 里找不到 DEFAULT_SOCKS_PORT').not.toBeNull();
        expect(APP_DEFAULT_MIXED_PORT).toBe(Number(mixed?.[1]));
        expect(APP_DEFAULT_SOCKS_PORT).toBe(Number(socks?.[1]));
        // Rust 侧撞口让路的规则在,前端才敢照它显示。
        expect(rust).toMatch(/pub fn effective_socks_port\(prefs: &GlobalPreferences\) -> Option<u16>/);
        expect(rust).toContain('match effective_socks_port(prefs) {');
    });

    it('弹窗用的是它;清空时占位仍是「未启用」', () => {
        const src = read('../settings.js');
        expect(src).toContain('portDialogInitialValues(userSettings)');
        expect(src).not.toMatch(/String\(userSettings\.(mixed|socks)_port \?\? ''\)/);
        expect(src).toContain('t.socksPortPlaceholder');
        expect(src).not.toMatch(/mkField\(t\.socksPort \|\| 'SOCKS5 Port', '7891'/);
    });
});
