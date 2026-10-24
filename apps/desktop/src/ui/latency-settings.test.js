/**
 * 延迟超时设置项（对标 CVR 的 `default_latency_timeout`）。
 */
import { describe, expect, it } from 'vitest';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import {
    DEFAULT_LATENCY_TIMEOUT_MS,
    MAX_LATENCY_TIMEOUT_MS,
    MIN_LATENCY_TIMEOUT_MS,
    normalizeLatencyTimeout,
} from './latency-settings.js';

const HERE = path.dirname(fileURLToPath(import.meta.url));

describe('normalizeLatencyTimeout', () => {
    it('无法解析时回落默认值 —— 取不到设置不该让测速不可用', () => {
        expect(normalizeLatencyTimeout(undefined)).toBe(DEFAULT_LATENCY_TIMEOUT_MS);
        expect(normalizeLatencyTimeout(null)).toBe(DEFAULT_LATENCY_TIMEOUT_MS);
        expect(normalizeLatencyTimeout('')).toBe(DEFAULT_LATENCY_TIMEOUT_MS);
        expect(normalizeLatencyTimeout('abc')).toBe(DEFAULT_LATENCY_TIMEOUT_MS);
        expect(normalizeLatencyTimeout(0)).toBe(DEFAULT_LATENCY_TIMEOUT_MS);
        expect(normalizeLatencyTimeout(-1)).toBe(DEFAULT_LATENCY_TIMEOUT_MS);
    });

    it('越界值被夹到区间内,而不是照单全收', () => {
        // 下限:再低连握手都来不及,只会把所有节点报成超时。
        expect(normalizeLatencyTimeout(1)).toBe(MIN_LATENCY_TIMEOUT_MS);
        expect(normalizeLatencyTimeout(999)).toBe(MIN_LATENCY_TIMEOUT_MS);
        // 上限:再高一次「测试全部」会长到用户以为卡死。
        expect(normalizeLatencyTimeout(999_999)).toBe(MAX_LATENCY_TIMEOUT_MS);
    });

    it('区间内的值原样保留（含字符串形态的表单输入）', () => {
        expect(normalizeLatencyTimeout(3000)).toBe(3000);
        expect(normalizeLatencyTimeout('4500')).toBe(4500);
        expect(normalizeLatencyTimeout(2500.7)).toBe(2500); // 截断,不四舍五入
    });

    it('默认值必须是 10000 —— **不要降**', () => {
        // 记录过一次真机回归:5000 会把「拥堵机场里抖 2–5s+ 的慢节点」
        // 误报成超时,而同一订阅在 CVR(10000)全通。要短交给用户自己调,别改默认值。
        // CVR 同为 10000(`misc-viewer.tsx` 默认值 / `proxy-groups.tsx` 的 `|| 10000`)。
        expect(DEFAULT_LATENCY_TIMEOUT_MS).toBe(10_000);
    });

    it('前后端默认值必须一致 —— 否则首启与改过设置后的行为不同', () => {
        // 后端 `default_latency_timeout_ms()` 决定 settings.json 缺字段时的值;
        // 前端 `DEFAULT_LATENCY_TIMEOUT_MS` 决定读不到设置时的值。两者分叉的表现很隐蔽:
        // 全新安装用一个值、改过设置的用另一个值。
        const libRs = fs.readFileSync(
            path.join(HERE, '..', '..', 'src-tauri', 'src', 'lib.rs'),
            'utf8',
        );
        const m = libRs.match(/fn default_latency_timeout_ms\(\)\s*->\s*u32\s*\{\s*([0-9_]+)\s*\}/);
        expect(m, '后端默认值函数没解析出来 —— 解析不出必须红,不能当成"没问题"').not.toBeNull();
        expect(Number(String(m?.[1]).replace(/_/g, ''))).toBe(DEFAULT_LATENCY_TIMEOUT_MS);
    });

    it('前后端合法区间必须一致 —— 后端拒收前端夹出来的值,等于又一次「界面存了、盘上没存」', () => {
        const libRs = fs.readFileSync(
            path.join(HERE, '..', '..', 'src-tauri', 'src', 'lib.rs'),
            'utf8',
        );
        /** @param {string} name */
        const constant = (name) => {
            const m = libRs.match(new RegExp(`const ${name}: u32 = ([0-9_]+);`));
            expect(m, `后端常量 ${name} 没解析出来`).not.toBeNull();
            return Number(String(m?.[1]).replace(/_/g, ''));
        };
        expect(constant('LATENCY_TIMEOUT_MS_MIN')).toBe(MIN_LATENCY_TIMEOUT_MS);
        expect(constant('LATENCY_TIMEOUT_MS_MAX')).toBe(MAX_LATENCY_TIMEOUT_MS);
    });

    it('⭐ 上限四处一致:界面、后端校验、服务端封顶、代理页单测的截断', () => {
        const read = (...p) => fs.readFileSync(path.join(HERE, ...p), 'utf8');
        const policy = read('..', '..', '..', '..', 'crates', 'service-proto', 'src', 'delay_policy.rs');
        const service = policy.match(/pub const DEADLINE_MAX_MS: u32 = ([0-9_]+);/);
        expect(service, '服务端封顶常量没解析出来').not.toBeNull();
        expect(Number(String(service?.[1]).replace(/_/g, ''))).toBe(MAX_LATENCY_TIMEOUT_MS);
        const api = read('..', 'api.js');
        const clamp = api.match(/export async function diagnoseProxy[\s\S]*?Math\.min\(Number\(options\.timeout\) \|\| DEFAULT_TIMEOUT, ([0-9_]+)\)/);
        expect(clamp, 'diagnoseProxy 的截断没解析出来').not.toBeNull();
        expect(Number(String(clamp?.[1]).replace(/_/g, ''))).toBe(MAX_LATENCY_TIMEOUT_MS);
        const html = read('..', 'index.html');
        expect(html).toMatch(new RegExp(`id="setting-latency-timeout"[^>]*max="${MAX_LATENCY_TIMEOUT_MS}"`));
    });
});

describe('延迟测速的两条 CVR 对标形状', () => {
    /** 剥掉整行/块注释 —— 守卫要断言的是代码,不是注释里说了什么。
     *  本会话这个坑踩了三次（Rust 侧两次、`integration.test.js` 一次）。 */
    function stripComments(src) {
        return src
            .replace(/\/\*[\s\S]*?\*\//g, (m) => m.replace(/[^\n]/g, ' '))
            .split('\n')
            .filter((l) => !l.trim().startsWith('//') && !l.trim().startsWith('*'))
            .join('\n');
    }

    it('**不得有延迟重试** —— CVR 全仓零重试,我们按决定对齐', () => {
        // 重试是「事后检测」,成本是每个失败节点再吃满一次超时;CVR 用抖动 + 并发上限做
        // 「预防」,成本每节点 0~200ms。差一个数量级。回退的表现是「组测速越跑越久、
        // 同几个超时节点反复转」—— 2026-07-28 真机反馈的原话。
        const nodes = stripComments(fs.readFileSync(path.join(HERE, 'settings', 'nodes.js'), 'utf8'));
        const proxies = stripComments(fs.readFileSync(path.join(HERE, 'proxies.js'), 'utf8'));
        expect(nodes).not.toMatch(/RETRY_POOL|retryPool|probeBatchWithHalving/);
        expect(proxies).not.toMatch(/LATENCY_RETRY_TIMEOUT_MS/);
    });

    it('必须有 CVR 式抖动 —— 它是重试被去掉之后唯一的防突发手段', () => {
        const nodes = stripComments(fs.readFileSync(path.join(HERE, 'settings', 'nodes.js'), 'utf8'));
        expect(nodes).toMatch(/PROBE_JITTER_MAX_MS/);
        expect(
            /Math\.random\(\)\s*\*\s*PROBE_JITTER_MAX_MS/.test(nodes),
            '抖动常量还在,但没有真的用上 —— 那就只剩一个没人读的常量',
        ).toBe(true);
    });

    it('两页都不得再写死超时,必须读同一个来源', () => {
        const nodes = stripComments(fs.readFileSync(path.join(HERE, 'settings', 'nodes.js'), 'utf8'));
        const proxies = stripComments(fs.readFileSync(path.join(HERE, 'proxies.js'), 'utf8'));
        expect(nodes).toMatch(/getLatencyTimeoutMs\(\)/);
        expect(proxies).toMatch(/getLatencyTimeoutMs\(\)/);
        // 写死的常量必须已经消失（否则两页会各走各的）。
        expect(proxies).not.toMatch(/const LATENCY_TIMEOUT_MS = /);
    });
});
