import { describe, it, expect } from 'vitest';
import { parseLogLevel, parseCoreLogLine, highlightSearch, isConnectionLine, formatLineCount } from './log-parse.js';
import { readFileSync } from 'node:fs';
import { join, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';

const TS = 'time="2026-07-09T09:22:03.401075400+08:00"';

describe('parseLogLevel — normalisation', () => {
    it('level=error → error', () => expect(parseLogLevel('x level=error y')).toBe('error'));
    it('level=warn → warn', () => expect(parseLogLevel('x level=warn y')).toBe('warn'));
    it('level=warning → warn', () => expect(parseLogLevel('x level=warning y')).toBe('warn'));
    it('level=info → info', () => expect(parseLogLevel('x level=info y')).toBe('info'));
    it('level=debug → debug', () => expect(parseLogLevel('x level=debug y')).toBe('debug'));
    // Severity must NOT be swallowed to info:
    it('level=fatal → error (not info)', () => expect(parseLogLevel('x level=fatal y')).toBe('error'));
    it('level=panic → error (not info)', () => expect(parseLogLevel('x level=panic y')).toBe('error'));
    it('level=trace → debug (not info)', () => expect(parseLogLevel('x level=trace y')).toBe('debug'));
    it('bracket format [ERROR] → error', () => expect(parseLogLevel('[ERROR] boom')).toBe('error'));
    it('case-insensitive Level=Error → error', () => expect(parseLogLevel('Level=Error')).toBe('error'));
    it('no level → info fallback', () => expect(parseLogLevel('goroutine 1 [running]:')).toBe('info'));
});

describe('parseCoreLogLine — timestamp', () => {
    it('slices HH:mm:ss out of RFC3339 (no tz rewrite)', () => {
        const r = parseCoreLogLine(`${TS} level=info msg="hi"`);
        expect(r.hms).toBe('09:22:03');
        expect(r.tsFull).toBe('2026-07-09T09:22:03.401075400+08:00');
    });
    it('no time= field → empty hms/tsFull, still parses msg', () => {
        const r = parseCoreLogLine('level=warn msg="no timestamp here"');
        expect(r.hms).toBe('');
        expect(r.tsFull).toBe('');
        expect(r.msg).toBe('no timestamp here');
    });
});

describe('parseCoreLogLine — message boundary', () => {
    it('extracts a simple quoted msg', () => {
        const r = parseCoreLogLine(`${TS} level=error msg="Start HTTP server error"`);
        expect(r.level).toBe('error');
        expect(r.msg).toBe('Start HTTP server error');
    });
    it('msg is NOT the last field — trailing structured fields excluded', () => {
        const r = parseCoreLogLine(`${TS} level=info msg="matched rule" proxy="JP-01" rule="DOMAIN"`);
        expect(r.msg).toBe('matched rule');
    });
    it('bare (unquoted) msg=abc → up to whitespace', () => {
        expect(parseCoreLogLine('level=info msg=connected').msg).toBe('connected');
        expect(parseCoreLogLine('level=info msg=connected extra=1').msg).toBe('connected');
    });
    it('escaped quotes inside the msg are preserved', () => {
        const r = parseCoreLogLine(`level=info msg="he said \\"hi\\"" k=v`);
        expect(r.msg).toBe('he said "hi"');
    });
    it('multibyte (Chinese) msg preserved intact', () => {
        const r = parseCoreLogLine(`${TS} level=warn msg="节点 日本家宽08 超时"`);
        expect(r.msg).toBe('节点 日本家宽08 超时');
    });
    it('no msg= at all → whole line is the message (never dropped)', () => {
        const raw = 'goroutine 1 [running]:';
        const r = parseCoreLogLine(raw);
        expect(r.msg).toBe(raw);
        expect(r.level).toBe('info');
        expect(r.hms).toBe('');
    });
    it('unterminated quote → takes the remainder rather than dropping', () => {
        const r = parseCoreLogLine('level=error msg="oops no closing quote');
        expect(r.msg).toBe('oops no closing quote');
    });
    it('trailing newline / whitespace does not corrupt the last field', () => {
        const r = parseCoreLogLine(`${TS} level=info msg="tail"\n`);
        expect(r.msg).toBe('tail');
    });
});

describe('parseCoreLogLine — fatal end to end', () => {
    it('a real fatal line lands in the error tier and keeps its message', () => {
        const r = parseCoreLogLine(`${TS} level=fatal msg="core exited"`);
        expect(r.level).toBe('error');
        expect(r.msg).toBe('core exited');
    });
});

describe('highlightSearch — HTML-safe, entity-preserving', () => {
    it('no query → just escapes', () => {
        expect(highlightSearch('a<b>&c', '')).toBe('a&lt;b&gt;&amp;c');
    });
    it('wraps a plain match in <mark>', () => {
        expect(highlightSearch('hello world', 'world'))
            .toBe('hello <mark class="bg-accent/30 text-accent rounded px-0.5">world</mark>');
    });
    it('does NOT split an HTML entity when the query matches "amp"', () => {
        const out = highlightSearch('R&D ramp', 'amp');
        // the & stays a whole &amp; entity; only the "amp" inside "ramp" is highlighted
        expect(out).toBe('R&amp;D r<mark class="bg-accent/30 text-accent rounded px-0.5">amp</mark>');
        expect(out).not.toContain('&amp;amp;');       // entity not double-escaped/broken
    });
    it('escapes the matched text itself (query can be a special char)', () => {
        expect(highlightSearch('a<b', '<'))
            .toBe('a<mark class="bg-accent/30 text-accent rounded px-0.5">&lt;</mark>b');
    });
    it('treats regex specials in the query literally', () => {
        expect(highlightSearch('a.b.c', '.'))
            .toBe('a<mark class="bg-accent/30 text-accent rounded px-0.5">.</mark>b<mark class="bg-accent/30 text-accent rounded px-0.5">.</mark>c');
    });
    it('case-insensitive match keeps original casing', () => {
        expect(highlightSearch('Error here', 'error'))
            .toBe('<mark class="bg-accent/30 text-accent rounded px-0.5">Error</mark> here');
    });
});


// ===========================================================================
// 隐藏 [TCP]/[UDP] 连接流水
// ===========================================================================
describe('isConnectionLine — 每条连接一行的路由流水', () => {
    // 真机原文(已去掉订阅名里的凭据部分)。
    const REAL = [
        '[TCP] 127.0.0.1:49576(BlueMail.exe) --> graph.microsoft.com:443 match Match using JMS[node]',
        '[TCP] 127.0.0.1:49596 --> geo.prod.do.dsp.mp.microsoft.com:443 match Match using JMS[node]',
        '[UDP] 127.0.0.1:5353 --> 8.8.8.8:53 match Match using DIRECT',
    ];
    for (const line of REAL) {
        it(`真机原文命中: ${line.slice(0, 28)}…`, () => expect(isConnectionLine(line, 'info')).toBe(true));
    }

    // ⛔⛔ 反向对照比正向重要得多:**误伤这些行,就等于把排障锚点删了**。
    // 上一轮 #4007 就埋在这类洪流里,而下面这些正是当时唯一有用的那几行。
    const KEEP = [
        'Start initial configuration in progress',
        'RESTful API listening at: 127.0.0.1:9099',
        'Start initial compatible provider JMS Auto',
        'Mixed(http+socks) proxy listening at: [::]:7890',
        'Sniffer is loaded and working',
        'Use tcp concurrent',
        '#4007 switching to Hotel.yaml will cold-restart: process-level field changed (secret)',
        // ⚠ 含 match / using 但不是连接行 —— 判据钉行首协议标记就是为了这一条。
        'rule provider match-list updated, using cache',
    ];
    for (const line of KEEP) {
        it(`不许误伤: ${line.slice(0, 34)}…`, () => expect(isConnectionLine(line, 'info')).toBe(false));
    }

    // ⭐⭐ 连接**失败**行是 warning 级,开头同样是 [TCP] —— 本机四天的警告里 99.4% 是它。
    // 「某个网站打不开」时最该看的就是这几行 ⇒ 永远不藏。⛔ 回写对照:判据改回只看开头 ⇒ 红。
    const DIAL_FAILED = '[TCP] dial Proxy (match Match/) 127.0.0.1:50002(chrome.exe) --> b.example.com:443 error: dial tcp 203.0.113.5:443: i/o timeout';
    it('⭐ warning / error 级的连接失败行不藏', () => {
        expect(isConnectionLine(DIAL_FAILED, 'warn')).toBe(false);
        expect(isConnectionLine(DIAL_FAILED, 'warning')).toBe(false);
        expect(isConnectionLine(DIAL_FAILED, 'error')).toBe(false);
        expect(isConnectionLine(REAL[0], 'warn')).toBe(false);
        expect(isConnectionLine(REAL[0], 'debug')).toBe(true);
        // 没给等级 ⇒ 不认(不能悄悄退回「只看开头」)
        expect(isConnectionLine(REAL[0], '')).toBe(false);
        const parsed = parseCoreLogLine(`${TS} level=warning msg="${DIAL_FAILED}"`);
        expect(parsed.level).toBe('warn');
        expect(isConnectionLine(parsed.msg, parsed.level)).toBe(false);
    });

    it('坏输入不炸', () => {
        expect(isConnectionLine('', 'info')).toBe(false);
        // @ts-expect-error 故意传坏值
        expect(isConnectionLine(null, 'info')).toBe(false);
        // @ts-expect-error 故意传坏值
        expect(isConnectionLine(undefined, 'info')).toBe(false);
    });

    it('⭐ 判据吃的是 parseCoreLogLine 的产物,不是原始行', () => {
        const parsed = parseCoreLogLine(`${TS} level=info msg="[TCP] 1.2.3.4:1 --> a.b:443 match Match using X"`);
        expect(parsed.level).toBe('info');
        expect(isConnectionLine(parsed.msg, parsed.level)).toBe(true);
    });
});

describe('logs.js 的接线', () => {
    const __dir = dirname(fileURLToPath(import.meta.url));
    const raw = readFileSync(join(__dir, '../ui/logs.js'), 'utf8');
    const code = raw
        .replace(/\/\*[\s\S]*?\*\//g, (m) => m.replace(/[^\n]/g, ' '))
        .split(/\r?\n/).map((l) => l.replace(/(^|\s)\/\/.*$/, '$1')).join('\n');

    it('切片自检:剥注释器没把代码吃掉,也确实吃掉了注释', () => {
        expect(code).toContain('_hideConnLines');
        expect(code.length).toBeGreaterThan(raw.length * 0.4);
        expect(raw, '前提变了:注释里不再提 resetState 不重置').toContain('故意不在这里重置');
    });

    it('⭐⭐ L1 · resetState **不许**把两个等级筛选写回 all —— 那正是「每次回来都要重点一遍」', () => {
        const at = code.indexOf('function resetState()');
        expect(at, 'resetState 没找到').toBeGreaterThan(-1);
        const body = code.slice(at, code.indexOf('\n}', at));
        expect(body, 'resetState 又把 _levelFilter 清了').not.toMatch(/_levelFilter\s*=/);
        expect(body, 'resetState 又把 _extLevelFilter 清了').not.toMatch(/_extLevelFilter\s*=/);
        expect(body, 'resetState 把 _hideConnLines 也清了').not.toMatch(/_hideConnLines\s*=/);
        // 正向对照:该清的缓存字段仍然清着,否则这条判据可以靠「整个函数被删了」通过。
        expect(body, '按旧行数组建的索引没清 —— 这条不能一起放过').toMatch(/_lastRenderedFilterHash\s*=\s*-1/);
    });

    it('⭐⭐ L1 · 模板里不许再写死 active,高亮只有 syncFilterChips 一个来源', () => {
        expect(code, '模板又把「全部」写死点亮了 —— 界面与实际过滤会分家')
            .not.toMatch(/class="log-level-btn active"/);
        expect(code).toMatch(/function syncFilterChips\(\)/);
        // 建完 DOM 之后必须调一次,否则记住的那一档在界面上看不出来。
        expect((code.match(/syncFilterChips\(\)/g) || []).length,
            '定义了却没在建完 DOM 后调用').toBeGreaterThanOrEqual(3);
    });

    it('⭐⭐⭐ L2 · 开关必须同时进「快路径前提」「哈希」「过滤循环」三处', () => {
        // 少任何一处,开关按下去都**毫无反应且不报错**:
        //   · 快路径:level=all 且无搜索时直接全放行
        //   · 哈希:filterChanged 为假 ⇒ rebuildFilteredIndices 早退
        //   · 循环:真正的过滤动作
        expect(code, '快路径漏了 _hideConnLines 前提')
            .toMatch(/_levelFilter === 'all' && !_searchQuery && !_hideConnLines/);
        const hashAt = code.indexOf('function computeFilterHash()');
        expect(code.slice(hashAt, code.indexOf('\n}', hashAt)), '哈希没算进开关')
            .toMatch(/_hideConnLines/);
        // / §6.6:按等级认(传 p.level),有搜索词时不藏(被隐藏的路由行也参与匹配)
        expect(code, '过滤循环里没有实际动作')
            .toMatch(/if \(_hideConnLines && !query && isConnectionLine\(p\.msg, p\.level\)\) continue;/);
    });

    it('⛔ L2 · 等级按钮的选择器必须带 [data-level],否则新开关会被当成一个等级', () => {
        // 「隐藏连接流水」共用 `.log-level-btn` 的外观但不是等级。不加限定 ⇒
        // 点它会把 _levelFilter 写成 undefined→'all',并抹掉三个等级键的 active。
        // ⚠ 只看**选择器字符串**,不看模板里的 class 属性 —— 后者本来就该是裸类名。
        const selectors = [...code.matchAll(/querySelectorAll?\(\s*'([^']*\.log-level-btn[^']*)'/g)]
            .map((m) => m[1]);
        expect(selectors.length, '一条选择器都没找到 —— 判据切错地方了').toBeGreaterThan(0);
        for (const sel of selectors) {
            expect(sel, `选择器漏了 [data-level]: ${sel}`).toContain('[data-level]');
        }
    });

    it('L2 · 默认开启 —— 默认关的样子就是本次报上来的那条缺陷', () => {
        expect(code).toMatch(/let _hideConnLines = true/);
    });

    // ── 行数角标 ──────────────────────────────────────────────
    //
    // ⭐ 规则本身由上面 `formatLineCount` 那一组用例证明;这里只钉**接线** ——
    //    纯函数证明规则对,证明不了规则被接上了。

    it('⭐ 核心日志的行数读的是**过滤后**的条数,不是缓冲区总数', () => {
        const at = code.indexOf('function updateLineCount()');
        expect(at, '找不到 updateLineCount —— 判据切错地方了').toBeGreaterThan(-1);
        const body = code.slice(at, code.indexOf('\n}', at));
        expect(body, '行数又回到了 _allLines.length ——「41 行」而屏幕上只有 3 行')
            .toMatch(/formatLineCount\(\s*_filteredIndices\.length\s*,\s*_allLines\.length/);
    });

    it('⭐ 扩展日志同理,且与显示共用同一份过滤判据', () => {
        const at = code.indexOf('function updateExtLineCount()');
        expect(at, '找不到 updateExtLineCount').toBeGreaterThan(-1);
        const body = code.slice(at, code.indexOf('\n}', at));
        expect(body).toMatch(/filter\(extEventPasses\)\.length\s*,\s*all\.length/);
    });

    it('⛔ 过滤判据只准有一份 —— 行数与显示必须按同一把尺算', () => {
        // 它曾经有两份:整表重建一份、单条追加一份,内容相同写法不同。
        // 三个消费方(行数 + 两个渲染路径)都必须调用同一个 `extEventPasses`。
        const uses = [...code.matchAll(/extEventPasses\b/g)].length;
        expect(uses, `extEventPasses 只出现了 ${uses} 次 —— 定义 1 + 三个消费方 = 至少 4`)
            .toBeGreaterThanOrEqual(4);
        // 而旧的内联判据不许残留(残留 = 又回到两份真相)。
        expect(code).not.toMatch(/events\s*=\s*events\.filter\(/);
    });
});

describe('formatLineCount —— 角标报的是看得见的那个数', () => {
    it('没有东西被藏起来时只报一个数', () => {
        expect(formatLineCount(41, 41, '行')).toBe('41 行');
        expect(formatLineCount(0, 0, 'lines')).toBe('0 lines');
    });

    it('⭐ 有东西被过滤掉时必须两个数一起报', () => {
        // 只报前者的话,「41 → 3」会让人以为日志被清掉了。
        expect(formatLineCount(3, 41, '行')).toBe('3 / 41 行');
        expect(formatLineCount(0, 41, '行')).toBe('0 / 41 行');
    });

    it('单位由调用方传进来 —— 本函数不认识 i18n', () => {
        expect(formatLineCount(2, 5, 'строк')).toBe('2 / 5 строк');
    });
});
