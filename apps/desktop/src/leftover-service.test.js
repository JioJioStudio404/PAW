/**
 * macOS 用清理工具卸载后,系统组件(root 守护进程)还在跑,但它的密钥文件被删了 ——
 * 内核起不来,报一句开发者才看得懂的英文。修法分三处,跨 Rust / JS,所以用源码判据把接线钉住:
 *
 *  ① 起核:「服务在、密钥文件确定不存在」单独认出(仍然拒绝起核 —— 那个守护进程可能还握着 root 内核),
 *     报错以 `leftover system component` 开头;
 *  ② 前端:main.js 把这个关键词注册成本地化说明(`utils/error-text.js` 的中心化替换);
 *  ③ 设置页:服务状态多一个 `leftover`,显示「残留,需修复」。
 *
 * 把任何一处改回去 ⇒ 红。
 */
import { describe, expect, it } from 'vitest';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const RS = join(HERE, '..', 'src-tauri', 'src');
const CLIENT = join(HERE, '..', '..', '..', 'crates', 'service-client', 'src');
const read = (/** @type {string} */ p) => readFileSync(p, 'utf8');

describe('leftover system component (#6)', () => {
    it('① core start: the leftover arm sits between "service absent" and the generic refusal', () => {
        const src = read(join(RS, 'core', 'core_process.rs'));
        const at = src.indexOf('let key = match read_ipc_key() {');
        expect(at, '锚点不见了 —— 判据会空转').toBeGreaterThan(0);
        const body = src.slice(at, src.indexOf('};', at));
        const absent = body.indexOf('if !service_running() => return ServiceStartOutcome::Unavailable');
        const leftover = body.indexOf('if ipc_key_missing() =>');
        const generic = body.indexOf('Err(error) => {');
        expect(absent).toBeGreaterThan(0);
        expect(leftover, '残留那一支不见了').toBeGreaterThan(absent);
        expect(generic, '残留那一支必须在通用拒绝之前').toBeGreaterThan(leftover);
        expect(body.slice(leftover, generic)).toContain('LEFTOVER_SERVICE_REASON');
        expect(src).toMatch(/const LEFTOVER_SERVICE_REASON: &str =\s*"leftover system component:/);
    });

    it('② the frontend registers the same keyword with a localized explanation', () => {
        const main = read(join(HERE, 'main.js'));
        expect(main).toMatch(/registerKnownReasons\(\[\s*\{\s*test: \/leftover system component\/i, text: \(\) => translate\('serviceLeftoverReason'\)/);
        const i18n = read(join(HERE, 'i18n.js'));
        expect(i18n.match(/serviceLeftoverReason: "/g)?.length, 'en / zh 都要有').toBe(2);
    });

    it('③ the status carries `leftover`, computed only from "running + key file definitely gone"', () => {
        const ipc = read(join(RS, 'core', 'service_ipc.rs'));
        expect(ipc).toContain('pub leftover: bool,');
        expect(ipc).toContain('let leftover = running && jiojiopaw_service_client::transport::ipc_key_missing();');
        for (const file of ['transport.rs', 'transport_unix.rs']) {
            const t = read(join(CLIENT, file));
            // 只认「确定不存在」:权限不够 / 读不了不算残留
            expect(t, file).toMatch(/pub fn ipc_key_missing\(\) -> bool \{\s*matches!\([^;]*try_exists\(\), Ok\(false\)\)/);
        }
        const settings = read(join(HERE, 'ui', 'settings.js'));
        expect(settings).toContain("if (status.leftover === true) setStatus('systemComponentLeftover'");
    });
});
