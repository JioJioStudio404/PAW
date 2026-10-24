// @ts-check
/**
 * Pure mihomo/logrus core-log line parsing — no DOM, no side effects, unit-tested
 * in isolation (see log-parse.test.js). Extracted from ui/logs.js so the tricky
 * timestamp/level/message boundary logic can be exercised without the render layer.
 *
 * @module utils/log-parse
 */

import { escapeHtml } from './sanitize.js';

/**
 * @typedef {Object} CoreLogLine
 * @property {string} hms      Time-of-day `HH:mm:ss` (empty if the line has no timestamp)
 * @property {string} tsFull   Full original timestamp string (for a hover title)
 * @property {'debug'|'info'|'warn'|'error'} level  Normalised severity
 * @property {string} msg      The message body (falls back to the whole raw line)
 */

// mihomo format: level=info / level=warn / level=error / level=debug (+ fatal/panic/trace).
// The backend export scan (core/config_manager.rs) recognises fatal/trace too, and folds
// fatal into the error tier — so we must normalise them here rather than let them fall
// back to `info` and be swallowed (a fatal shown as info + invisible to the error filter).
const LEVEL_RE = /(?:\[|\blevel=)(DEBUG|INFO|WARN|WARNING|ERROR|FATAL|PANIC|TRACE)(?:\]|\b)/i;

// logrus TextFormatter emits `time="<RFC3339>"`; slice HH:mm:ss out of it as a string
// (NOT Date.parse — that would rewrite the timezone of the displayed log time).
const CORE_TS_RE  = /(?:^|\s)time="([^"]*)"/;
const CORE_HMS_RE = /T(\d{2}:\d{2}:\d{2})/;

/**
 * Extract + normalise a log level from a line.
 * Supports mihomo logfmt (`level=info`) and bracket format (`[INFO]`).
 * `fatal`/`panic` → error (severity preserved, aligns with backend `"error" => is_fatal`),
 * `trace` → debug, `warning` → warn.
 * @param {string} line
 * @returns {'debug'|'info'|'warn'|'error'}
 */
export function parseLogLevel(line) {
    const m = LEVEL_RE.exec(line);
    if (!m) return 'info';
    switch (m[1].toUpperCase()) {
        case 'DEBUG':
        case 'TRACE':   return 'debug';
        case 'WARN':
        case 'WARNING': return 'warn';
        case 'ERROR':
        case 'FATAL':
        case 'PANIC':   return 'error';
        default:        return 'info';
    }
}

/**
 * Parse a mihomo/logrus core-log line into displayable parts.
 *
 * logrus orders fields `time level msg [extra…]`, so `msg` is NOT guaranteed to sit at
 * the end of the line — we read the quoted value and stop at its first *unescaped*
 * closing quote, leaving any trailing structured fields out of the message. Any parse
 * miss (continuation line, non-logfmt, no `msg=`) falls back to the raw line as `msg`,
 * so a line is never dropped or mangled to empty.
 *
 * @param {string} line
 * @returns {CoreLogLine}
 */
export function parseCoreLogLine(line) {
    const level = parseLogLevel(line);

    const tsM = CORE_TS_RE.exec(line);
    const tsFull = tsM ? tsM[1] : '';
    let hms = '';
    if (tsFull) {
        const hM = CORE_HMS_RE.exec(tsFull);
        if (hM) hms = hM[1];
    }

    let msg = line;
    const msgIdx = line.search(/\bmsg=/);
    if (msgIdx >= 0) {
        const after = line.slice(msgIdx + 4); // past 'msg='
        if (after.charAt(0) === '"') {
            // Quoted value: read to the first unescaped closing quote.
            let out = '';
            let closed = false;
            for (let i = 1; i < after.length; i++) {
                const c = after.charAt(i);
                if (c === '\\' && i + 1 < after.length) { out += after.charAt(++i); continue; }
                if (c === '"') { closed = true; break; }
                out += c;
            }
            msg = closed ? out : after.slice(1); // unterminated → take the remainder
        } else {
            // Bare value (`msg=abc`): up to the next whitespace.
            const sp = after.search(/\s/);
            msg = sp >= 0 ? after.slice(0, sp) : after;
        }
    }

    return { hms, tsFull, level, msg };
}

/**
 * ⭐⭐ **这一行是不是一条「某个连接命中了哪条规则」的流水?**
 *
 * mihomo 在 `log-level: info` 下会为**每一条连接**打一行:
 *
 * ```
 * [TCP] 127.0.0.1:49576(BlueMail.exe) --> graph.microsoft.com:443 match Match using JMS[…]
 * ```
 *
 * 真机实测:「运行日志 → 核心日志」41 行里 **39 行**是这种,而
 * 那条 `#4007` 就埋在里面(是一条一条翻出来的)。
 *
 * ⛔ **它不是「和连接详情重复」** —— 连接详情是**活的表**(连接一断就消失),
 * 日志是**历史**。删掉这份就再也回溯不了。所以做成**可切换的显示过滤**,
 * 不动核心的 `log-level`,更不动用户订阅里那个值。
 *
 * ⛔ 判据钉在**行首的协议标记**上,不钉 `match` / `using` 这些词 ——
 * 后者会误伤 `Start initial compatible provider …` 这类真正要看的行。
 *
 * ⭐⭐ **只认 info 级(及以下)的路由行**。内核每次连不上都打一行
 * warning 级的 `[TCP] dial … error: …`,开头同样是 `[TCP]` —— 以前一起被藏,本机四天的警告里 99.4% 是它,
 * 「某个网站打不开」时最该看的那几行全看不见。连接失败行永远不藏,只受等级筛选管。
 *
 * @param {string} msg 已由 {@link parseCoreLogLine} 取出的消息体
 * @param {string} level 同一行的等级(`parseCoreLogLine` 的 `level`)
 * @returns {boolean}
 */
export function isConnectionLine(msg, level) {
    const lv = String(level || '').toLowerCase();
    if (lv !== 'info' && lv !== 'debug') return false;
    return /^\s*\[(?:TCP|UDP)\]\s/i.test(String(msg || ''));
}

/**
 * 日志页右上角那个行数角标的文案。
 *
 * ⭐ **它原本读的是总数,而它就挂在过滤按钮旁边。**
 * 开着过滤器时报的是一个屏幕上并不存在的数字:界面 3 行、角标写 41 行。
 *
 * ⇒ 报**看得见的那个数**;有东西被藏起来时用 `看得见 / 总数` 说出来 ——
 * 只报前者的话,「41 → 3」会让人以为日志被清掉了。
 *
 * ⚠ 单位由调用方传进来(它是 i18n 的),这样本函数保持纯粹、可直接断言。
 * @param {number} shown 当前过滤器下真正会渲染出来的条数
 * @param {number} total 缓冲区里持有的总条数
 * @param {string} unit  已本地化的单位词(「行」/ "lines")
 * @returns {string}
 */
export function formatLineCount(shown, total, unit) {
    return shown === total ? `${total} ${unit}` : `${shown} / ${total} ${unit}`;
}

/**
 * Highlight query matches in `raw` plain text, HTML-escaping each segment so the
 * injected <mark> tags can never land inside an HTML entity (e.g. searching "amp"
 * must not split "&amp;"). Safe by construction: every emitted character comes from
 * escapeHtml, and regex specials in the query are escaped first.
 * @param {string} raw    Raw (unescaped) text
 * @param {string} query  Search query (plain substring, case-insensitive)
 * @returns {string} HTML-safe string with <mark>…</mark> around matches
 */
export function highlightSearch(raw, query) {
    if (!query) return escapeHtml(raw);
    const q = query.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    const re = new RegExp(q, 'gi');
    let out = '';
    let last = 0;
    let m;
    while ((m = re.exec(raw)) !== null) {
        out += escapeHtml(raw.slice(last, m.index));
        out += `<mark class="bg-accent/30 text-accent rounded px-0.5">${escapeHtml(m[0])}</mark>`;
        last = m.index + m[0].length;
        if (re.lastIndex === m.index) re.lastIndex++; // guard against zero-width matches
    }
    out += escapeHtml(raw.slice(last));
    return out;
}
