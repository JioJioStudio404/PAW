/**
 * 运行日志的确定缺陷。每一条对应一个已确认的缺陷;把修复写回去,相应用例必须变红。
 * 另有两条普查(引用了却不存在的文案键;成功 / 普通信息挂在失败码下),防止再犯。
 */
import { describe, expect, it } from 'vitest';
import { readFileSync, readdirSync, statSync } from 'node:fs';
import { dirname, join, relative } from 'node:path';
import { fileURLToPath } from 'node:url';
import { errorText, withDetail } from './utils/error-text.js';
import { mapStatusMessage, setLanguage, translations } from './i18n.js';
import { stripJsComments } from '../../../packages/scripts/js-source.js';

const SRC = dirname(fileURLToPath(import.meta.url));
const RS = join(SRC, '..', 'src-tauri', 'src');
/** @param {string} rel */
const read = (rel) => readFileSync(join(SRC, rel), 'utf8');
/** @param {string} rel */
const readRs = (rel) => readFileSync(join(RS, rel), 'utf8');

/** @param {string} dir @param {(name: string) => boolean} keep @returns {string[]} */
function walk(dir, keep) {
    /** @type {string[]} */
    const out = [];
    for (const name of readdirSync(dir)) {
        const path = join(dir, name);
        if (statSync(path).isDirectory()) {
            if (!['vendor', '_shared', 'node_modules', 'target', 'gen'].includes(name)) out.push(...walk(path, keep));
        } else if (keep(name)) {
            out.push(path);
        }
    }
    return out;
}
const jsSources = walk(SRC, (n) => n.endsWith('.js') && !n.endsWith('.test.js') && !n.endsWith('.min.js') && n !== 'i18n.js');
const rsSources = walk(RS, (n) => n.endsWith('.rs'));

describe('报错拼法(参考 Clash Verge Rev:前缀 + 原始原因)', () => {
    it('原始原因原样保留,只去掉 `Error:` 前缀', () => {
        expect(errorText(new Error('dial tcp 1.2.3.4:443: i/o timeout'))).toBe('dial tcp 1.2.3.4:443: i/o timeout');
        expect(errorText('Error: boom')).toBe('boom');
        expect(errorText({ message: 'x' })).toBe('x');
        expect(errorText(undefined)).toBe('');
    });

    it('中文前缀用全角冒号;原因为空时不留尾巴', () => {
        expect(withDetail('订阅下载失败', new Error('HTTP 403'))).toBe('订阅下载失败：HTTP 403');
        expect(withDetail('Failed to download subscription', 'Error: HTTP 403')).toBe('Failed to download subscription: HTTP 403');
        expect(withDetail('模式切换失败', '')).toBe('模式切换失败');
        expect(withDetail('模式切换失败', undefined)).toBe('模式切换失败');
    });

    it('不再有 `String(err)` / `error.toString()` / `${前缀}: ${原因}` 直接进日志', () => {
        // 以前只查 `showNotification(`;`addAppMessage(` 与系统通知同样进日志 / 给用户看。
        const SINKS = ['showNotification(', 'addAppMessage(', 'sendOSNotification('];
        /**
         * 每个日志出口调用的**整段参数**(按括号配平截取)—— 原因藏在三元分支里也查得到。
         * @param {string} src @returns {string[]}
         */
        const callArgs = (src) => {
            /** @type {string[]} */
            const out = [];
            for (const sink of SINKS) {
                for (let at = src.indexOf(sink); at >= 0; at = src.indexOf(sink, at + 1)) {
                    // `function addAppMessage(` 是定义,不是调用
                    if (/function\s+$/.test(src.slice(Math.max(0, at - 12), at))) continue;
                    let depth = 0;
                    let i = at + sink.length - 1;
                    for (; i < src.length; i += 1) {
                        if (src[i] === '(') depth += 1;
                        else if (src[i] === ')') { depth -= 1; if (depth === 0) break; }
                    }
                    out.push(src.slice(at, i + 1));
                }
            }
            return out;
        };
        // `err?.toString?.()` / `toError(err).toString()` 以前漏网(只认 `err.toString()`)
        const TO_STRING = /\b(?:err|error|e|reason)\s*(?:\?\.|\.)\s*toString\b|toError\([^)]*\)\s*\.\s*toString\b/;
        const offenders = [];
        for (const file of jsSources) {
            const code = stripJsComments(readFileSync(file, 'utf8'));
            for (const call of callArgs(code)) {
                // 当成值用的 `String(err)`(后面不跟 `.includes` 这类方法调用)、`err.toString()`、`${前缀}: ${原因}`
                if (/String\((?:err|error|e)\)(?!\s*\.)/.test(call)
                    || TO_STRING.test(call)
                    // 只有原因、没有前缀 —— 看日志的人不知道是哪一步失败的
                    || /^showNotification\(\s*errorText\(/.test(call)
                    || /^addAppMessage\(\s*'[a-z]+',\s*errorText\(/.test(call)
                    || /`\$\{[^}`]+\}: \$\{[^}`]+\}`/.test(call)) {
                    offenders.push(`${relative(SRC, file)}: ${call.slice(0, 80)}`);
                }
            }
            // 先存进变量再交出去的(main.js 内核启动失败就是这样漏的):整份代码里不许把 err 直接 toString,
            // 唯一放行的是 `error.message || error.toString()` 这种「message 为空才兜底」的写法。
            for (const line of code.split('\n')) {
                if (TO_STRING.test(line) && !/\.message\s*\|\|\s*\w+\.toString\(\)/.test(line)) {
                    offenders.push(`${relative(SRC, file)}: ${line.trim().slice(0, 80)}`);
                }
            }
        }
        expect(offenders).toEqual([]);
    });
});

describe('确定缺陷', () => {
    it('引用的文案键在中英文语言包里都存在(以前 `saveFailed` 等不存在,中文界面永远显示英文)', () => {
        const en = /** @type {any} */ (translations).en;
        const zh = /** @type {any} */ (translations).zh;
        const ref = /\b(?:t|t2|t3|t4|tt|tNow|texts|_t|tr|tl|tp)\.([A-Za-z_][A-Za-z0-9_]*)\s*(?:\|\||\?\?)/g;
        // `i18nT` / `translate` 是 i18n 的 `t()` 换名导入(避开局部变量 `t`)
        const call = /\b(?:t|i18nT|translate)\(\s*['"]([A-Za-z_][A-Za-z0-9_]*)['"]\s*[,)]/g;
        const missing = new Set();
        for (const file of jsSources) {
            const src = readFileSync(file, 'utf8');
            for (const m of [...src.matchAll(ref), ...src.matchAll(call)]) {
                if (!(m[1] in en) || !(m[1] in zh)) missing.add(`${m[1]} @ ${relative(SRC, file)}`);
            }
        }
        expect([...missing]).toEqual([]);
        for (const key of ['saveFailed', 'saveSuccess', 'saved', 'dnsEnableFailed', 'dnsDisableFailed']) {
            expect(zh[key], key).toMatch(/[一-鿿]/);
        }
    });

    it('内核下载进度不再每个数据块记一条日志', () => {
        const events = read('modules/backend-events.js');
        expect(events).toMatch(/if \(!text \|\| \/\\d\+%\\s\*\$\/\.test\(text\)\) return;/);
        // 同一阶段隔了一阵再来 = 新的一次更新,照记(以前一个会话里只记得住一次)
        expect(events).toMatch(/if \(text === lastDownloadStage && !UPDATE_START_STAGES\.has\(text\) && now - lastDownloadStageAt < DOWNLOAD_STAGE_DEDUPE_MS\) return;/);
        expect(events).toMatch(/lastDownloadStageAt = now;/);
        expect(events).not.toMatch(/\(\$\{Number\(status\.progress/);
        const updater = readRs('updater.rs');
        expect(updater).toMatch(/if last_progress != Some\(progress\) \{/);
        expect(mapStatusMessage('Downloading geoip.metadb...')).toMatch(/geoip\.metadb/);
    });

    it('时间 24 小时制(以前 `hour12: false` 让午夜显示成 24 点)', () => {
        for (const file of jsSources) {
            expect(readFileSync(file, 'utf8'), relative(SRC, file)).not.toMatch(/hour12:\s*false/);
        }
        expect(read('modules/backend-events.js')).toMatch(/const CLOCK = \{ hourCycle: 'h23'/);
        const midnight = new Date(2026, 9, 3, 0, 5, 3).toLocaleTimeString('en-US', { hourCycle: 'h23', hour: '2-digit', minute: '2-digit', second: '2-digit' });
        expect(midnight).toBe('00:05:03');
    });

    it('WARN / WARNING 统一为 WARN', () => {
        expect(read('ui/logs.js')).toMatch(/entry\.type === 'warning' \? 'WARN' : entry\.type\.toUpperCase\(\)/);
    });

    it('Linux 授权后仍失败,不再提示 Windows 的「以管理员身份运行」', () => {
        const tun = read('ui/tun.js');
        expect(tun).toMatch(/showNotification\(t\.tunLinuxRetryFailed/);
        expect(tun).not.toMatch(/showNotification\(t\.tunFailed \|\| 'TUN mode failed after permission grant'/);
    });

    it('读取设置失败不再报「保存失败」', () => {
        const s = read('ui/settings.js');
        const at = s.indexOf("settingsLogger.warn('Failed to load custom args settings', err);");
        expect(s.slice(at, at + 300)).toMatch(/t\.loadFailed/);
    });

    it('日志里不再写「请查看日志」(它本身就在日志里)', () => {
        const zh = /** @type {any} */ (translations).zh;
        const en = /** @type {any} */ (translations).en;
        expect(Object.values(zh).filter((v) => /查看应用日志|详见应用日志|详情见运行日志/.test(String(v)))).toEqual([]);
        expect(Object.values(en).filter((v) => /Check the app log|See the app log|Details are in the app log/.test(String(v)))).toEqual([]);
    });

    it('Deep link 的未知动作 / 读取失败不再只写控制台', () => {
        const dl = read('ui/deep-link.js');
        expect(dl).toMatch(/Unknown action[\s\S]{0,300}?showNotification\(withDetail\(tl\.deepLinkUnknownAction/);
        expect(dl).toMatch(/take_pending_deep_links failed[\s\S]{0,300}?showNotification\(withDetail\(tl\.deepLinkReadFailed/);
    });
});

describe('后端:级别与事件码', () => {
    it('普查:没有 info 挂在 *_FAILED 码下', () => {
        const offenders = [];
        for (const file of rsSources) {
            for (const m of readFileSync(file, 'utf8').matchAll(/emit_info!\(\s*\w+,\s*(\w+_FAILED)/g)) {
                offenders.push(`${relative(RS, file)}: ${m[1]}`);
            }
        }
        expect(offenders).toEqual([]);
    });

    it('`CORE_CRASHED` 不再被借用(设置文件、元数据、链日志、应用崩溃各有自己的码)', () => {
        const users = rsSources.filter((f) => !f.endsWith('backend_event.rs') && /\bCORE_CRASHED\b/.test(readFileSync(f, 'utf8')));
        expect(users.map((f) => relative(RS, f))).toEqual([]);
        expect(readRs('core/network_optim.rs')).not.toMatch(/SYS_TUN_FAILED/);
    });

    it('应用崩溃记为致命(「致命」筛选以前永远是空的)', () => {
        const lib = readRs('lib.rs');
        expect(lib).toMatch(/std::panic::set_hook\(Box::new\(move \|info\| \{[\s\S]{0,900}?BackendEvent::fatal\([\s\S]{0,120}?APP_PANICKED/);
    });

    it('导入的静默路径补上了日志(按原方案:失败 = 日志 + 红点)', () => {
        const lib = readRs('lib.rs');
        expect(lib).toMatch(/Dropped file\(s\) not imported, unsupported type/);
        expect(lib).toMatch(/emit_error!\(\s*Config,\s*IMPORT_REJECTED,\s*"Dropped file '\{name\}' was not imported/);
        expect(lib).not.toMatch(/let Ok\(storage_paths\) = core_manager::ensure_app_storage\(&app\) else \{\s*return;/);
        expect(readRs('deep_link.rs')).toMatch(/emit_error!\(\s*System,\s*SYS_DEEP_LINK_REJECTED,\s*"Import link refused/);
    });

    it('新加订阅失败不再写「Failed to update」', () => {
        const sub = readRs('core/subscription.rs');
        expect(sub).not.toMatch(/format!\("Failed to update '\{name\}'/);
        // 解析失败 / 私网拒绝也走这里 ⇒ 不说成因
        expect(sub).not.toMatch(/could not be downloaded/);
        expect(sub).toMatch(/Subscription '\{name\}' failed: \{redacted_err\}/);
    });

    it('内核 / Geo 更新的每个阶段文字都有中文(「需要重启」那条以前原样英文)', () => {
        const updater = readRs('updater.rs');
        const literals = new Set();
        for (const m of updater.matchAll(/emit_core_download_status\(\s*&?window,\s*"([^"]+)"/g)) literals.add(m[1]);
        // 规则数据更新经 `progress(…)` 闭包发出(手动有窗口、后台自动更新没有)
        for (const m of updater.matchAll(/\bprogress\(\s*"([^"]+)"/g)) literals.add(m[1]);
        expect(literals).toContain('Geo database update complete');
        // 先算好再发的(`let status_text = if … { "…" } else { "…" };`)
        const at = updater.indexOf('let status_text = if');
        expect(at).toBeGreaterThan(0);
        // 截到真正发出它的那一行(文字里自己带分号,不能按 `;` 截)
        const block = updater.slice(at, updater.indexOf('emit_core_download_status(&window, status_text', at));
        for (const m of block.matchAll(/"([^"]+)"/g)) literals.add(m[1]);
        expect(literals.size).toBeGreaterThanOrEqual(10);
        expect(literals).toContain('Core updated; runtime restart required');
        setLanguage('zh');
        try {
            const untranslated = [...literals].filter((text) => !/[一-鿿]/.test(mapStatusMessage(text)));
            expect(untranslated).toEqual([]);
        } finally {
            setLanguage('en');
        }
    });

    it('应用崩溃始终落盘,且压成一行、去掉网址凭据', () => {
        const events = readRs('backend_event.rs');
        const fn = events.slice(events.indexOf('pub const fn always_persisted'), events.indexOf('/// Set the max file size'));
        expect(fn).toMatch(/codes::APP_PANICKED/);
        const lib = readRs('lib.rs');
        const hook = lib.slice(lib.indexOf('std::panic::set_hook('), lib.indexOf('default_panic(info);'));
        expect(hook).toMatch(/redact_url_in_string\(/);
        expect(hook).toMatch(/\.split_whitespace\(\)/);
        expect(hook).toMatch(/Application crashed \(\{detail\}\)/);
    });
});

/**
 * `src[open]` 是 `{`,返回与它配对的 `}` 的下标。跳过注释、字符串、原始字符串与字符字面量里的括号。
 * @param {string} src @param {number} open @returns {number}
 */
function matchingBrace(src, open) {
    let depth = 0;
    for (let i = open; i < src.length; i += 1) {
        const rest = src.slice(i, i + 12);
        if (rest.startsWith('//')) {
            const nl = src.indexOf('\n', i);
            if (nl < 0) break;
            i = nl;
            continue;
        }
        if (rest.startsWith('/*')) {
            i = src.indexOf('*/', i + 2) + 1;
            continue;
        }
        const raw = /^r(#*)"/.exec(rest);
        if (raw && !/\w/.test(src[i - 1] ?? '')) {
            i = src.indexOf(`"${raw[1]}`, i + raw[0].length) + raw[1].length;
            continue;
        }
        const ch = /^'(?:\\u\{[0-9a-fA-F]+\}|\\.|[^\\'\n])'/.exec(rest);
        if (ch) {
            i += ch[0].length - 1;
            continue;
        }
        if (src[i] === '"') {
            for (i += 1; i < src.length && src[i] !== '"'; i += 1) {
                if (src[i] === '\\') i += 1;
            }
            continue;
        }
        if (src[i] === '{') depth += 1;
        else if (src[i] === '}') {
            depth -= 1;
            if (depth === 0) return i;
        }
    }
    return src.length - 1;
}

/**
 * 非测试代码:去掉每个测试模块**自己那一块**(括号配平)与整行注释。
 * ⛔ 不能「从第一个测试模块砍到文件末尾」:lib.rs、network_optim.rs 的测试模块在文件中间,
 *   后面还有 38 处运行时事件 —— 那样砍,普查就看不见它们(实测)。
 * 测试模块的写法不止 `#[cfg(test)] mod`:还有 `#[cfg(all(test, windows))]`、中间夹一行 `#[allow(…)]`。
 * @param {string} src
 */
function rustRuntimeCode(src) {
    const head = /^[ \t]*#\[cfg\((?!not\()[^\n]*\btest\b[^\n]*\)\][^\n]*\n(?:[ \t]*#\[[^\n]*\][^\n]*\n)*[ \t]*(?:pub\s+)?mod\s+\w+\s*\{/gm;
    let out = '';
    let last = 0;
    for (const m of src.matchAll(head)) {
        const start = /** @type {number} */ (m.index);
        if (start < last) continue;
        out += src.slice(last, start);
        last = matchingBrace(src, start + m[0].length - 1) + 1;
    }
    return (out + src.slice(last))
        .split('\n')
        .map((line) => (/^\s*\/\//.test(line) ? '' : line))
        .join('\n');
}

/**
 * 每个 `emit_info!/emit_warn!/emit_error!(` 调用的整段参数(括号配平)。
 * @param {string} src @returns {string[]}
 */
function emitCalls(src) {
    /** @type {string[]} */
    const out = [];
    for (const m of src.matchAll(/emit_(?:info|warn|error)!\s*\(/g)) {
        let depth = 0;
        let i = /** @type {number} */ (m.index) + m[0].length - 1;
        for (; i < src.length; i += 1) {
            if (src[i] === '(') depth += 1;
            else if (src[i] === ')') { depth -= 1; if (depth === 0) break; }
        }
        out.push(src.slice(/** @type {number} */ (m.index), i + 1));
    }
    return out;
}

describe('参考 Clash Verge Rev 的日志规范', () => {
    const CJK = /[㐀-鿿]/;

    it('后端事件统一为英文,不带文档号、不输出 `{:?}` 调试格式', () => {
        const offenders = [];
        let seen = 0;
        for (const file of rsSources) {
            for (const call of emitCalls(rustRuntimeCode(readFileSync(file, 'utf8')))) {
                seen += 1;
                if (CJK.test(call) || /\bdoc\d{2,3}\b/.test(call) || /\{[\w.]*:\?\}/.test(call)) {
                    offenders.push(`${relative(RS, file)}: ${call.replace(/\s+/g, ' ').slice(0, 100)}`);
                }
            }
        }
        expect(offenders).toEqual([]);
        // 普查自身的覆盖面:去测试模块去多了(例如砍到文件末尾)就会看不见运行时事件 —— 那时这里先红。
        expect(seen, '普查看到的运行时事件数(2026-10-03 为 173;砍到文件末尾时约 135)').toBeGreaterThanOrEqual(165);
    });

    it('拼进后端事件 / 返回给界面的那些片段也是英文(以前是中文,英文界面照样显示中文)', () => {
        const pieces = [
            ['config_coordinator.rs', /"(?:Subscription '\{profile\}' (?:points|carries|resolves)|removed group references|every member of group|\{\} node\(s\) (?:repeated|had))/g, 8],
            ['core/service_ipc.rs', /"service-(?:cancelled|install-failed|not-running|uninstall-failed|bins-missing): [A-Za-z]/g, 9],
            // rustfmt 会把长的 `format!(` 参数折到下一行 ⇒ 允许空白
            ['core/traffic.rs', /note_failure\(&?(?:format!\(\s*)?"[a-zA-Z]/g, 4],
        ];
        for (const [rel, re, min] of pieces) {
            const src = rustRuntimeCode(readRs(/** @type {string} */ (rel)));
            expect((src.match(/** @type {RegExp} */ (re)) || []).length, String(rel)).toBeGreaterThanOrEqual(/** @type {number} */ (min));
        }
        for (const rel of ['core/service_ipc.rs', 'core/traffic.rs', 'tray.rs']) {
            const runtime = rustRuntimeCode(readRs(rel))
                .split('\n')
                // macOS 授权框的提示语是界面文字,不是日志(两条 *_PROMPT)
                .filter((line) => !/INSTALL_PROMPT|UNINSTALL_PROMPT|"JioJio PAW 要/.test(line));
            const lits = runtime.join('\n').match(/"(?:[^"\\\n]|\\.)*"/g) || [];
            expect(lits.filter((s) => CJK.test(s)), rel).toEqual([]);
        }
        // 只认字符串本身:rustfmt 会把 `format!(` 的参数折到下一行(本条第一版就因此回写不红)
        const lock = readRs('backend_event.rs');
        expect(lock).not.toMatch(/"Lock failed: \{e\}"/);
        expect(lock).toMatch(/"Internal state is unavailable after an earlier failure \(\{e\}\); restart the app"/);
    });

    it('中文:术语只用「内核」「系统组件」;全角标点;不用感叹号', () => {
        const zh = /** @type {Record<string, string>} */ (/** @type {any} */ (translations).zh);
        const en = /** @type {Record<string, string>} */ (/** @type {any} */ (translations).en);
        const colonExamples = new Set(['invalidAddressFormat', 'invalidTargetFormat', 'importSnippetWhatNotMapping', 'proxyChainRotatingPlaceholder']);
        const bad = [];
        for (const [key, raw] of Object.entries(zh)) {
            const v = String(raw);
            if (v.includes('核心')) bad.push(`${key}: 核心`);
            if (/服务模式|后台服务|重装服务/.test(v)) bad.push(`${key}: 服务`);
            if (/[㐀-鿿],|,\s*[㐀-鿿]/.test(v)) bad.push(`${key}: ,`);
            if (/[㐀-鿿];|;\s*[㐀-鿿]/.test(v)) bad.push(`${key}: ;`);
            if (/[㐀-鿿]\?/.test(v)) bad.push(`${key}: ?`);
            if (/[!！]/.test(v)) bad.push(`${key}: !`);
            if (/[㐀-鿿）]:(?!\/\/)/.test(v) && !colonExamples.has(key)) bad.push(`${key}: :`);
            if (/[㐀-鿿] ?\([^)]*\)|\([^)]*[㐀-鿿][^)]*\)/.test(v)) bad.push(`${key}: ()`);
        }
        expect(bad).toEqual([]);
        expect(Object.entries(en).filter(([, v]) => /!$/.test(String(v))).map(([k]) => k)).toEqual([]);
    });

    it('日志行不再显示 `[模块] #事件码`;悬停与搜索里仍在', () => {
        const events = read('modules/backend-events.js');
        expect(events).not.toMatch(/message: `\[\$\{module\}\] #\$\{code\}/);
        expect(events).toMatch(/module: String\(module\),\s*\n\s*code: Number\(code\),/);
        const logs = read('ui/logs.js');
        expect(logs).toMatch(/\|\| backendEventTag\(entry\)\.toLowerCase\(\)\.includes\(query\)/);
        expect(logs).toMatch(/\? `\$\{backendEventTag\(entry\)\} \$\{entry\.message\}`\.trim\(\)/);
    });
});
