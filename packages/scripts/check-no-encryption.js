#!/usr/bin/env node
// @ts-check
/**
 * PAW · 「桌面端生产路径不产生新密文」守卫
 *
 * ## 为什么存在
 *
 * 把加密面积收敛到 CVR 的水平：`metadata.json` 的 `url`/`sub_info`、
 * `proxy-chains.json`、profile YAML 全部改为明文落盘，`encrypt_configs` 开关移除。
 * 理由不是「加密不好」，而是这层加密**在威胁模型上不成立** —— 密钥 `.encryption_key`
 * 与密文同目录，任何能读到密文的人同样读得到密钥。它唯一能挡的「部分泄露」场景已由
 * `redact_url_in_string` / `mask_url` / `redact_error_message` 覆盖（CVR 也正是这么做的）。
 *
 * 而代价是 S18 / S19 / D3 / D4 / **D11** 一整类数据丢失缺陷。其中 D11 最要命：
 * degraded 视图下把**解不开的密文当明文又加密一层**，`Enc(K3, Enc(K1, 明文))`，
 * 于是一个「只要找回密钥就能救」的状态变成永久不可恢复。
 *
 * ## 它守的是什么
 *
 * 「生产路径不再产生任何新密文」是一条**会被无声破坏**的不变式。将来任何人为了
 * 「保护某个敏感字段」加回一行加密，D11 那一类缺陷就可能原地复活，而**没有任何测试会
 * 失败** —— 那正是反复出现的形状。`clippy -D warnings` 也抓不到：加回来的
 * 代码完全合法。
 *
 * ## 作用域
 *
 * 只扫 {@link DESKTOP_ROOT}。`crates/core/src/crypto.rs` **刻意不在范围内**：那是给仓外
 * 移动端消费的纯函数面（Android Keystore / iOS Keychain 自己管密钥），桌面端零调用 ——
 * 这一点由 `check:orphans` 的债务台账持续钉住（`crates/core/src/crypto.rs::encrypt_with_key`
 * 与 `::decrypt_with_key` 两条）。若哪天桌面端开始引用它，那条台账会先红。
 *
 * ## 四条断言（对剥掉注释与 `#[cfg(test)]` 的生产语料）
 *
 *  1. 不存在 `fn encrypt_with` 的定义 —— 它必须只活在 `cfg(test)` 下（测试要造存量密文夹具）。
 *  2. 不存在任何 AES 加密调用点（`.encrypt(`）。
 *  3. 符号 `obfuscate_string` 完全不存在（`deobfuscate_string` 是解密，不算）。
 *  4. `write_profile_file` 的签名里不得再出现 `encrypt` 参数。
 *
 * ## 纪律
 *
 * 注释一律先剥掉，`#[cfg(test)]` 项一律先剥掉。每次运行都跑
 * {@link selfTest} —— 一个从未被证明会失败的守卫不是守卫（R3 就是这么来的）。
 *
 * Exit 0 = 四条都成立。Exit 1 = 至少一条断了。
 */

import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

import { collectRustFiles, readProduction, relPosix, stripComments, stripTestItems } from './rust-source.js';

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(__dirname, '../..');

/** 唯一被扫描的树。见文件头「作用域」。 */
const DESKTOP_ROOT = 'apps/desktop/src-tauri/src';

// ---------------------------------------------------------------------------
// 断言（纯函数 —— 这样自测能拿合成输入驱动它们）
// ---------------------------------------------------------------------------

/** 断言 1：`fn encrypt_with` 只能活在 `cfg(test)` 下。 */
const ENCRYPT_WITH_DEF = /\bfn\s+encrypt_with\s*[(<]/;

/** 断言 2：AES 加密调用点。`cipher.encrypt(nonce, ..)` 是 aes-gcm 唯一的加密入口。 */
const AES_ENCRYPT_CALL = /\.\s*encrypt\s*\(/;

/** 断言 3：加密封装的名字。`\b` 保证不会误伤 `deobfuscate_string`。 */
const OBFUSCATE_SYMBOL = /\bobfuscate_string\b/;

/** 断言 4：`write_profile_file` 的参数表。 */
const WRITE_PROFILE_FILE_SIG = /\bfn\s+write_profile_file\s*\(([^)]*)\)/;

/**
 * 对单个文件的生产语料跑四条断言。
 *
 * @param {string} rel 仓库相对路径（只用于报错文案）
 * @param {string} production 已剥注释 / 剥 `#[cfg(test)]`
 * @returns {string[]} 失败描述；空数组 = 通过
 */
export function auditFile(rel, production) {
    /** @type {string[]} */
    const failures = [];

    if (ENCRYPT_WITH_DEF.test(production)) {
        failures.push(
            `${rel}: 生产代码里出现了 \`fn encrypt_with\`。它现在只允许存在于 \`#[cfg(test)]\` 下 ——` +
                `唯一合法用途是给解密测试造存量密文夹具。若确实需要重新引入落盘加密，先想清楚：` +
                `密钥与密文同目录，这层加密挡不住任何能读文件的人，却是 D11（可恢复 → 永久不可恢复）的唯一来源。`,
        );
    }

    if (AES_ENCRYPT_CALL.test(production)) {
        failures.push(
            `${rel}: 生产代码里出现了 AES 加密调用（\`.encrypt(\`）。桌面端不再产生任何新密文。` +
                `若这是一个与 aes-gcm 无关的同名 API，请**有意识地**修改本守卫而不是顺手加白名单 —— ` +
                `R3 的教训就是「反射式加白名单」会把守卫变成恒绿装饰。`,
        );
    }

    if (OBFUSCATE_SYMBOL.test(production)) {
        failures.push(
            `${rel}: 生产代码里出现了 \`obfuscate_string\`。它是加密封装，已随落盘加密删除；` +
                `解密侧叫 \`deobfuscate_string\`，那个是允许的（存量数据的唯一生路）。`,
        );
    }

    const signature = production.match(WRITE_PROFILE_FILE_SIG);
    if (signature && /\bencrypt\b/.test(signature[1] ?? '')) {
        failures.push(
            `${rel}: \`write_profile_file\` 的签名里又出现了 \`encrypt\` 参数。` +
                `落盘只有一种形态（明文）；保密由该函数内部的 PROTECTED DACL / 0600 承担。`,
        );
    }

    return failures;
}

// ---------------------------------------------------------------------------
// 负向自测
// ---------------------------------------------------------------------------

/**
 * 证明四条断言在缺陷输入下**确实会红**，每次运行都跑。
 *
 * 只证明「现在是绿的」不算数：`check-orphan-policy.js` 就曾经又绿又没用。
 *
 * @returns {boolean}
 */
function selfTest() {
    /** @param {string} raw */
    const prod = (raw) => stripTestItems(stripComments(raw));

    /** @type {string[]} */
    const failures = [];
    /** @param {string} label @param {boolean} ok */
    const expect = (label, ok) => {
        if (!ok) failures.push(label);
    };

    // —— 干净的形状必须绿 ——
    const healthy = prod(
        'pub fn write_profile_file(path: &Path, content: &str) -> Result<(), String> {\n' +
            '    write_file_secure_atomic(path, content)\n' +
            '}\n' +
            'fn decrypt_with(key: &[u8], nonce: &[u8], ct: &[u8]) -> Result<String, String> {\n' +
            '    let cipher = Aes256Gcm::new_from_slice(key)?;\n' +
            '    let plaintext = cipher.decrypt(Nonce::from_slice(nonce), ct)?;\n' +
            '    String::from_utf8(plaintext).map_err(|e| e.to_string())\n' +
            '}\n' +
            'pub fn deobfuscate_string(s: &str) -> Result<String, String> { decrypt_candidates(s) }\n',
    );
    expect('误报了一份干净的生产语料（解密 + 明文写入）', auditFile('a.rs', healthy).length === 0);

    // —— 断言 1 ——
    expect(
        '断言1 漏掉了「生产代码里重新出现 fn encrypt_with」',
        auditFile('a.rs', prod('fn encrypt_with(key: &[u8], s: &str) -> Result<String, String> { todo!() }\n'))
            .length > 0,
    );
    expect(
        '断言1 误报了「encrypt_with 只在 #[cfg(test)] 下」',
        auditFile(
            'a.rs',
            prod('#[cfg(test)]\nmod t {\n    fn encrypt_with(k: &[u8], s: &str) -> String { String::new() }\n}\n'),
        ).length === 0,
    );

    // —— 断言 2 ——
    expect(
        '断言2 漏掉了「生产代码里出现 AES 加密调用」',
        auditFile('a.rs', prod('fn seal(c: &Aes256Gcm) { let ct = c.encrypt(nonce, data); }\n')).length > 0,
    );
    expect(
        '断言2 误报了「加密调用在 #[cfg(test)] 块内」',
        auditFile('a.rs', prod('#[cfg(test)]\nmod t {\n    fn seal(c: &X) { let ct = c.encrypt(n, d); }\n}\n'))
            .length === 0,
    );
    expect(
        '断言2 误报了 decrypt —— 解密是允许的（存量数据的唯一生路）',
        auditFile('a.rs', prod('fn open(c: &Aes256Gcm) { let pt = c.decrypt(nonce, ct); }\n')).length === 0,
    );

    // —— 断言 3 ——
    expect(
        '断言3 漏掉了「obfuscate_string 回到生产代码」',
        auditFile('a.rs', prod('fn save(v: &str) { let x = obfuscate_string(v); }\n')).length > 0,
    );
    expect(
        '断言3 误伤了 deobfuscate_string（那是解密，必须放行）',
        auditFile('a.rs', prod('fn load(v: &str) { let x = deobfuscate_string(v); }\n')).length === 0,
    );
    expect(
        '断言3 漏掉了「只在注释里提到」应放行（注释不是事实，但也不该误报）',
        auditFile('a.rs', prod('// 这里以前调用 obfuscate_string\nfn save() {}\n')).length === 0,
    );

    // —— 断言 4 ——
    expect(
        '断言4 漏掉了「write_profile_file 又长回 encrypt 参数」',
        auditFile(
            'a.rs',
            prod('pub fn write_profile_file(path: &Path, content: &str, encrypt: bool) -> Result<(), String> {}\n'),
        ).length > 0,
    );

    if (failures.length > 0) {
        console.error('SELF-TEST FAILED —— 本守卫自己坏了，它的结论不可信：\n');
        for (const failure of failures) console.error(`  - ${failure}`);
        console.error('\n先修守卫，再看它对仓库的判断。\n');
        process.exitCode = 1;
        return false;
    }
    return true;
}

// ---------------------------------------------------------------------------
// Main
// ---------------------------------------------------------------------------

function main() {
    if (!selfTest()) return;

    const files = collectRustFiles(resolve(ROOT, DESKTOP_ROOT));
    // ⛔ 以前扫到 0 个文件也报 OK。`collectRustFiles` 在目录读不到时返回空数组,
    // 于是一次改名或搬家就让这条守卫永久全绿。现在要求扫描集非空,且必须包含已知的锚点文件。
    const anchor = resolve(ROOT, DESKTOP_ROOT, 'lib.rs');
    if (files.length === 0 || !files.includes(anchor)) {
        console.error(
            `✗ 扫描集里没有 ${DESKTOP_ROOT}/lib.rs(共扫到 ${files.length} 个 Rust 文件)—— 守卫钉错了位置。\n` +
            '  扫到 0 个文件的扫描器永远全绿。先把 DESKTOP_ROOT 指回桌面端源码目录。',
        );
        process.exitCode = 1;
        return;
    }
    /** @type {string[]} */
    const failures = [];
    for (const abs of files) {
        failures.push(...auditFile(relPosix(ROOT, abs), readProduction(abs)));
    }

    console.log('========================================');
    console.log('  No-New-Ciphertext Report');
    console.log('  Self-test: PASS (四条断言均已证明会在缺陷输入下变红)');
    console.log(`  Scanned ${files.length} Rust files under ${DESKTOP_ROOT}`);
    console.log('  Out of scope: crates/core/src/crypto.rs (仓外移动端的纯函数面，桌面端零调用；');
    console.log('                由 check:orphans 的债务台账持续钉住)');
    console.log('========================================\n');

    if (failures.length > 0) {
        console.error(`✗ ${failures.length} 处违反：\n`);
        for (const failure of failures) console.error(`  - ${failure}\n`);
        console.error(
            '这条不变式是去掉落盘加密的成果本身：桌面端生产路径不产生任何新密文，于是「把解不开的\n' +
                '值拿去加密」（D11）在代码里无法表达 —— 不是被守卫拦住，是机制不存在。\n',
        );
        process.exitCode = 1;
        return;
    }
    console.log('OK —— 桌面端生产路径没有任何加密调用点，write_profile_file 也没有 encrypt 参数。');
}

main();
