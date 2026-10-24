/**
 * ⭐ 测速失败分类显示(两页同源)。
 *
 * 以前两页四个显示点把失败一律写成「超时」;伪装 SNI 节点的证书校验失败(内核 503)也显示成
 * 「超时」,用户以为是网络慢。09-29 的硬要求:**中文最多四个字**、**不能与长
 * 节点名重叠**(版面由探针另行量过,这里守结构与字数)。
 */
import { describe, expect, it } from 'vitest';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { stripJsComments } from '../../../../packages/scripts/js-source.js';
import { translations } from '../i18n.js';
import { FAILURE_I18N, FAILURE_LABEL_MAX, failureKind, latencyFailureView } from './latency-failure.js';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
const read = (/** @type {string[]} */ ...p) => stripJsComments(readFileSync(join(SRC, ...p), 'utf8'));
const tables = /** @type {Record<string, Record<string, string>>} */ (/** @type {unknown} */ (translations));

describe('failureKind —「超时」要有正向证据', () => {
    it('只有 timeout 是「超时」', () => {
        expect(failureKind('timeout')).toBe('timeout');
        for (const other of ['probe_failed', 'network', 'bad_request', 'not_found', null, undefined, 'unknown']) {
            expect(failureKind(other), String(other)).not.toBe('timeout');
        }
    });

    it('分类逐条', () => {
        expect(failureKind('not_found')).toBe('not_ready');
        expect(failureKind('network')).toBe('error');
        expect(failureKind('bad_request')).toBe('error');
        expect(failureKind('probe_failed')).toBe('failed');
    });

    it('⭐ 没有分类(分组一把测、内核历史、旧服务)⇒「连接失败」,不是「超时」', () => {
        expect(failureKind(null)).toBe('failed');
        expect(failureKind(undefined)).toBe('failed');
        expect(failureKind('something-new')).toBe('failed');
    });
});

describe('latencyFailureView — 文字、颜色、悬停说明', () => {
    const zh = tables.zh;

    it('中文四类各不相同,且都来自译文表', () => {
        const texts = ['timeout', 'probe_failed', 'network', 'not_found'].map((f) => latencyFailureView(f, zh).text);
        expect(new Set(texts).size).toBe(4);
        expect(texts).toEqual(['超时', '连接失败', '测速出错', '未就绪']);
    });

    it('没连通(超时 / 连接失败)红条红字;不是节点的问题(测速出错 / 未就绪)灰字无色条', () => {
        for (const f of ['timeout', 'probe_failed', null]) {
            const { cls } = latencyFailureView(f, zh);
            expect(cls, String(f)).toContain('text-red-500');
            expect(cls, String(f)).toContain('border-r-[3px]');
        }
        for (const f of ['network', 'bad_request', 'not_found']) {
            const { cls } = latencyFailureView(f, zh);
            expect(cls, f).not.toContain('text-red-500');   // styles.css 的 :has 就不会把节点名染红
            expect(cls, f).not.toContain('border-r');
            expect(cls, f).toContain('text-[var(--text-muted)]');
        }
    });

    it('⛔ 标签一律不换行(与长名同行时让位的是名称)', () => {
        for (const f of ['timeout', 'probe_failed', 'network', 'not_found', null]) {
            expect(latencyFailureView(f, zh).cls, String(f)).toContain('whitespace-nowrap');
        }
    });

    it('每类都有悬停说明;连接失败的说明列出证书校验这一原因(说明里不再写「去设置里打开」的指引)', () => {
        for (const f of ['timeout', 'probe_failed', 'network', 'not_found']) {
            expect(latencyFailureView(f, zh).hint.length, f).toBeGreaterThan(0);
            expect(latencyFailureView(f, tables.en).hint.length, f).toBeGreaterThan(0);
        }
        expect(latencyFailureView('probe_failed', zh).hint).toContain('证书校验失败');
        expect(latencyFailureView('probe_failed', zh).hint).not.toMatch(/可在设置里/);
    });

    it('译文缺失时有英文兜底,不渲染键名', () => {
        expect(latencyFailureView('timeout', {}).text).toBe('Timeout');
        expect(latencyFailureView('probe_failed', undefined).text).toBe('Failed');
    });
});

describe('⛔ 字数上限(报错文字最多四个字)', () => {
    it('中文每个标签 ≤ 4 字,英文 ≤ 9 个字符', () => {
        let checked = 0;
        for (const { label } of Object.values(FAILURE_I18N)) {
            const zhText = tables.zh[label];
            const enText = tables.en[label];
            expect(zhText, `zh.${label}`).toBeTruthy();
            expect(enText, `en.${label}`).toBeTruthy();
            expect([...zhText].length, `zh.${label} = ${zhText}`).toBeLessThanOrEqual(FAILURE_LABEL_MAX.zh);
            expect([...enText].length, `en.${label} = ${enText}`).toBeLessThanOrEqual(FAILURE_LABEL_MAX.en);
            checked += 1;
        }
        expect(checked, '切片自检').toBe(4);
        expect(FAILURE_LABEL_MAX.zh).toBe(4);
    });
});

describe('源码守卫:两页四个显示点都走这一份', () => {
    const proxies = read('ui', 'proxies.js');
    const nodes = read('ui', 'settings', 'nodes.js');

    it('守卫读的是它以为的文件(否则下面全是空转)', () => {
        expect(proxies).toContain('function paintLatencyValue');
        expect(nodes).toContain('function latencyBadge');
    });

    it('没有任何一处再直接写「超时」译文', () => {
        expect(proxies).not.toMatch(/translations\)\[currentLang\]\.timeout/);
        expect(proxies).not.toMatch(/\.timeout \|\| 'Timeout'/);
        expect(nodes).not.toMatch(/nodeTimeout/);
        expect(nodes).not.toMatch(/nodeProbeNotReady/);
    });

    it('导入节点页:失败走 latencyFailureView,并带悬停说明', () => {
        const body = /function latencyBadge[\s\S]*?\n {4}}\n/.exec(nodes)?.[0] || '';
        expect(body).toContain('latencyFailureView(failure, L())');
        expect(body).toContain('title=');
    });

    it('代理页:四个显示点都调 latencyCell(单卡 / 缓存 / 分组一把测共用 paintLatencyValue;进入视野重涂)', () => {
        // 定义 1 处 + paintLatencyValue + 批量回填 + 卡片渲染 + 进入视野重涂(第 1 项)。
        expect((proxies.match(/latencyCell\(/g) || []).length).toBe(5);
        const repaint = /function repaintShown[\s\S]*?\n}\n/.exec(proxies)?.[0] || '';
        expect(repaint).toContain('latencyCell(name, delay)');
        const paint = /function paintLatencyValue[\s\S]*?\n}\n/.exec(proxies)?.[0] || '';
        expect(paint).toContain('latencyCell(name, delay)');
        expect(proxies).toMatch(/const cell = latencyCell\(name, delay\);[\s\S]{0,2400}latVal\.textContent = cell\.text;/);
        expect(proxies).toMatch(/const cell = latencyCell\(historySource === proxy \? name : String\(groupLeaf\), lastDelay\);/);
    });

    it('⛔ 失败原因与测速缓存同处写、同处清', () => {
        // 写:只在 rememberLatency 里。
        for (const op of ['set', 'delete']) {
            expect((proxies.match(new RegExp(`_latencyCache\\.${op}\\(`, 'g')) || []).length, op).toBe(1);
        }
        expect((proxies.match(/_failureByName\.set\(/g) || []).length).toBe(1);
        const remember = /function rememberLatency[\s\S]*?\n}\n/.exec(proxies)?.[0] || '';
        expect(remember).toContain('_latencyCache.set(');
        expect(remember).toContain('_failureByName.set(');
        // 清:只在 forgetLatencies 里,两份一起。
        expect((proxies.match(/_latencyCache\.clear\(/g) || []).length).toBe(1);
        expect((proxies.match(/_failureByName\.clear\(/g) || []).length).toBe(1);
        const forget = /function forgetLatencies[\s\S]*?\n}\n/.exec(proxies)?.[0] || '';
        expect(forget).toContain('_latencyCache.clear()');
        expect(forget).toContain('_failureByName.clear()');
        // 两个作废入口(代理面变了 / 内核重启)都叫它。
        expect((proxies.match(/forgetLatencies\(\);/g) || []).length).toBe(2);
    });

    it('失败原因取自与延迟数同一个采样(cloudflare_204)', () => {
        const body = /function standardFailureOf[\s\S]*?\n}\n/.exec(proxies)?.[0] || '';
        expect(body).toContain("s?.probeId === 'cloudflare_204'");
        expect(body).toContain("if (!sample) return 'network';");
        // 标准测速的两条路径都把分类交回调用方。
        expect(proxies).toContain('return { delay: standardDelayOf(report), failure: standardFailureOf(report) };');
        expect(proxies).toContain('const failure = standardFailureOf(standard);');
    });

    it('脱钩回来的诊断只刷悬停时,把失败说明原样拼回去', () => {
        const body = /function paintDiagnosticTooltip[\s\S]*?\n}\n/.exec(proxies)?.[0] || '';
        expect(body).toContain("setLatencyTitle(latVal, latVal.dataset.hint || '', details)");
    });
});
