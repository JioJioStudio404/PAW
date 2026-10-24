#!/usr/bin/env node
// @ts-check
/**
 * PAW · **同步命令白名单守卫**
 *
 * ## 它为什么存在
 *
 * Tauri v2:不带 `async` 的命令**在主线程上执行**(「Commands without the async keyword are
 * executed on the main thread unless defined with `#[tauri::command(async)]`」)。macOS 上主线程
 * 还负责把点击转给网页 ⇒ 一个同步命令慢一点,整个窗口就点不动。
 *
 * ⭐ 报上来「macOS 设置页的子页点不动、几次都卡死,很早以前就有」。真因:
 * 查系统代理状态是同步命令,每查一次在 macOS 上串行起 2+2N 个 `networksetup`(N = 网络服务数),
 * 托盘状态再来一遍,前端每 10 秒两个一起调;处于「标记在、系统里没开」时还要再重设一遍代理
 * ⇒ 一轮就超过 10 秒,主线程从此没有空闲。Windows 上同名函数读注册表,微秒级,所以只有 Mac 卡,
 * 也就一直没被发现。61 个同步命令逐个分了级,27 个挪到了后台线程。
 *
 * ⇒ 修好一处不够:**下一个同步命令照样可以静默地写成慢的**。本守卫让「新加一个同步命令」
 *   这件事必须过一道白名单 —— 名单里只有纯内存 / 小文件的命令,每条写明为什么可以留在主线程。
 *
 * ## 判据
 *
 *  1. 扫 `apps/desktop/src-tauri/src` 全部生产代码(剥注释、剥测试),找出所有命令定义:
 *     `#[tauri::command]` / `#[command]`(同步)与 `#[…command(async)]` / `async fn`(后台)。
 *     同名多平台变体逐个算 —— **任一变体是同步的,就算同步**。
 *  2. 只看 `generate_handler![…]` 里**注册了**的命令(没注册的不会被前端调到)。
 *  3. 已注册且同步的命令必须在 {@link ALLOWED_SYNC} 里 —— 否则红。
 *  4. 白名单里的命令,函数体里不得**直接**出现起进程 / 睡眠 / 阻塞等待的写法
 *     ({@link BLOCKING})—— 留在主线程的前提是它快;直接写了慢操作就红。
 *     ⚠ 只查函数体本身、不追调用链(追不全,会给出假的安心);调用链靠 §三 那次人工分级。
 *  5. 白名单里每一条都必须真实存在且仍是同步的 —— 已改成 async 的要从名单上删掉(名单保持精确)。
 *  6. ⛔ 失败关闭:一个命令都没扫到 / 注册表解析不出来 ⇒ 红(扫到 0 个不是绿)。
 *
 * Exit 0 = 全部成立。Exit 1 = 有违规。
 */

import { resolve, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import { collectRustFiles, extractFnBody, readProduction, relPosix } from './rust-source.js';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '../..');
const SRC = resolve(ROOT, 'apps/desktop/src-tauri/src');
const LIB = resolve(SRC, 'lib.rs');

/**
 * 允许留在主线程的同步命令 —— 每条写明理由。新命令默认写成 `#[tauri::command(async)]`;
 * 只有确实是纯内存 / 小文件、且有理由要主线程串行的,才加到这里。
 *
 * @type {Record<string, string>}
 */
const ALLOWED_SYNC = {
    // ── 纯内存 / 常量 / 原子量 ──
    get_settings: '克隆内存里的设置',
    get_runtime_snapshot: '读内存快照',
    get_core_pid: '读内存里的 PID',
    get_app_version: '常量',
    app_update_supported: '常量(按平台判定)',
    get_portable_mode: '常量',
    app_about_info: '常量',
    is_process_elevated: '一次系统调用',
    set_tun_enabled: '原子量',
    release_tun_toggle: '原子量',
    node_store_profile_name: '常量',
    probe_session_cancel: '原子量',
    take_pending_deep_links: '取走内存队列',
    get_unlock_items: '常量表',
    subscription_input_preview: '纯文本解析(输入框防抖)',
    preview_runtime_intent: '纯计算 + 短锁',
    failover_report: '短锁',
    // ── 小文件 / 短锁 ──
    geoip_remember_exit: '小 JSON 读写,不 fsync',
    get_proxy_chain_draft: '小 JSON + 目录列表',
    get_proxy_chain_status: '小 JSON + 目录列表',
    smart_score: 'DashMap + 小 TOML',
    smart_config: 'DashMap + 小 TOML',
    smart_config_save: 'DashMap + 小 TOML',
    smart_next_interval: 'DashMap + 小 TOML',
    smart_rank: 'DashMap + 小 TOML',
    smart_select_best: 'DashMap + 小 TOML',
    // ── 只发起、不等待 ──
    open_config_file_external: 'opener 插件只启动不等待',
    preview_tray_pulse: '起一个异步任务就返回',
    show_main_window: '窗口显示 / 聚焦',
    // ── 托盘:菜单 / 图标改动本来就要回到主线程 ──
    change_tray_icon: '解码内嵌图标 + 设置托盘图标',
    update_tray_full_menu: '重建托盘菜单',
    // ── ⭐ 有意留在主线程:靠主线程串行保证「按点击顺序落盘」 ──
    // 挪到后台后,快速连点两次的两个写入可能以相反顺序拿到设置锁 ⇒ 落盘的是先点的那个。
    // (`update_proxy_group_selection` 已改为 async:它唯一的调用方是前端协调器的按订阅队列,
    //  上一条整条跑完才放下一条 ⇒ 顺序由队列保证;留在主线程反而让 macOS 每次切节点整盘刷写时窗口卡住。)
    //  ⚠ 这几条(以及上面的 get_settings)与 async 的节点选择写入抢**同一把设置锁**,而那边落盘时
    //  一直持有它(macOS 上是 F_FULLFSYNC 整盘刷写)⇒ 两者撞上时主线程仍要等这次刷盘。卡顿被挪走了大半,没有消除。
    update_primary_group_preference: '分组偏好写入:要按点击顺序串行',
    update_proxy_group_layout: '分组布局写入:要按拖动顺序串行',
    clear_proxy_group_selections: '清空选择:与上面两条主线程写入同序(节点选择写入的顺序靠前端队列)',
    prune_proxy_group_selections: '裁剪选择:与上面两条主线程写入同序(节点选择写入的顺序靠前端队列)',
    // ── 非 macOS 才是同步的(macOS 上是 async) ──
    tun_preflight: '非 macOS 变体是常量',
    disable_tun_cmd: '非 macOS 变体是常量',
};

/** 白名单命令的函数体里不许直接出现的写法(起进程 / 睡眠 / 阻塞等待)。 */
const BLOCKING = [
    /\bCommand::new\s*\(/,
    /\bthread::sleep\s*\(/,
    /\bblock_on\s*\(/,
    /\.wait\s*\(\s*\)/,
    /\.output\s*\(\s*\)/,
    /\breqwest::blocking\b/,
    /\bTcpStream::connect\b/,
];

/**
 * 找出一份生产源码里的全部命令定义。
 *
 * @param {string} production
 * @returns {{ name: string, sync: boolean }[]}
 */
export function findCommands(production) {
    /** @type {{ name: string, sync: boolean }[]} */
    const out = [];
    const attr = /#\[(?:tauri::)?command(\s*\(([^)]*)\))?\]/g;
    for (const m of production.matchAll(attr)) {
        const asyncAttr = /\basync\b/.test(m[2] ?? '');
        const rest = production.slice((m.index ?? 0) + m[0].length);
        // 跳过后续属性,取紧随其后的那个 fn。
        const decl = /^(?:\s*#\[[^\]]*\])*\s*(?:pub(?:\([^)]*\))?\s+)?(async\s+)?fn\s+([A-Za-z_][A-Za-z0-9_]*)/.exec(rest);
        if (!decl) throw new Error(`命令属性后面没找到 fn:…${rest.slice(0, 80)}`);
        out.push({ name: decl[2], sync: !asyncAttr && !decl[1] });
    }
    return out;
}

/**
 * `generate_handler![…]` 里注册的命令名(取路径最后一段)。
 *
 * @param {string} production
 * @returns {string[]}
 */
export function registeredCommands(production) {
    const start = production.indexOf('generate_handler![');
    if (start < 0) return [];
    const end = production.indexOf(']', start + 'generate_handler!['.length);
    if (end < 0) return [];
    return production
        .slice(start + 'generate_handler!['.length, end)
        .split(',')
        .map((entry) => entry.trim().split('::').pop() ?? '')
        .filter((name) => /^[A-Za-z_][A-Za-z0-9_]*$/.test(name));
}

function main() {
    /** @type {string[]} */
    const errors = [];
    const files = collectRustFiles(SRC);
    if (files.length === 0) {
        console.error(`✗ ${relPosix(ROOT, SRC)} 下一个 .rs 都没扫到`);
        process.exit(1);
    }
    /** @type {Map<string, { sync: boolean, files: string[] }>} */
    const commands = new Map();
    /** @type {Map<string, string>} */
    const production = new Map();
    for (const file of files) {
        const text = readProduction(file);
        production.set(file, text);
        for (const { name, sync } of findCommands(text)) {
            const seen = commands.get(name) ?? { sync: false, files: [] };
            seen.sync ||= sync;
            seen.files.push(relPosix(ROOT, file));
            commands.set(name, seen);
        }
    }
    const registered = registeredCommands(production.get(LIB) ?? '');
    if (commands.size === 0 || registered.length === 0) {
        console.error(`✗ 扫到 ${commands.size} 个命令定义、${registered.length} 个注册项 —— 解析失败,不能当成绿`);
        process.exit(1);
    }

    const syncRegistered = registered.filter((name) => commands.get(name)?.sync);
    for (const name of syncRegistered) {
        if (!(name in ALLOWED_SYNC)) {
            errors.push(
                `${name}(${commands.get(name)?.files.join(', ')})是同步命令 ⇒ 在主线程上跑。` +
                    '改成 #[tauri::command(async)];确实是纯内存 / 小文件的,才加进 ALLOWED_SYNC 并写明理由',
            );
        }
    }
    for (const name of Object.keys(ALLOWED_SYNC)) {
        if (!syncRegistered.includes(name)) {
            errors.push(`ALLOWED_SYNC 里的 ${name} 已不是「已注册的同步命令」—— 从名单上删掉,保持名单精确`);
            continue;
        }
        for (const file of commands.get(name)?.files ?? []) {
            const body = extractFnBody(production.get(resolve(ROOT, file)) ?? '', name);
            if (body === null) continue;
            for (const pattern of BLOCKING) {
                if (pattern.test(body)) {
                    errors.push(`${name}(${file})在白名单里,函数体却直接出现 ${pattern} —— 慢操作不能留在主线程`);
                }
            }
        }
    }

    if (errors.length > 0) {
        console.error('✗ 同步命令白名单:');
        for (const error of errors) console.error(`  - ${error}`);
        process.exit(1);
    }
    console.log(
        `✓ 同步命令白名单:注册 ${registered.length} 个命令,其中 ${syncRegistered.length} 个同步,全部在白名单内且函数体无直接阻塞写法`,
    );
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) main();
