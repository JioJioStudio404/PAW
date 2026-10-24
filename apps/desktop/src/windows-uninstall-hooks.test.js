/**
 * ⭐ 卸载 PAW 时连同系统组件(Windows 服务)一起卸掉 —— 形状守卫。
 *
 * NSIS 钩子与 WiX 片段只有在发版彩排(Windows 构建)里才会被真正编译,卸载行为更只能在真机上看;
 * 这里钉住会让它们「悄悄不起作用」的那几处:配置没挂上、升级时也卸、调错程序、钩子里混进非 ASCII。
 * J6。
 */
import { describe, expect, it } from 'vitest';
import { readFileSync, existsSync } from 'node:fs';
import { join } from 'node:path';
import process from 'node:process'; // eslint 的 env 不给这个文件全局 process

const tauriDir = join(process.cwd(), 'src-tauri');
const read = (/** @type {string} */ ...parts) => readFileSync(join(...parts), 'utf8');
const conf = JSON.parse(read(tauriDir, 'tauri.windows.conf.json'));

describe('Windows uninstall removes the system component', () => {
    it('NSIS:钩子挂上了,只在真卸载时跑,调的是随包卸载器', () => {
        const hookPath = conf.bundle?.windows?.nsis?.installerHooks;
        expect(hookPath, 'tauri.windows.conf.json 必须挂 installerHooks').toBeTruthy();
        expect(existsSync(join(tauriDir, hookPath))).toBe(true);
        const hook = read(tauriDir, hookPath);
        expect(hook).toContain('!macro NSIS_HOOK_PREUNINSTALL');
        expect(hook, '内置更新器升级时不卸').toContain('${If} $UpdateMode <> 1');
        expect(hook, '新版安装器原地调用旧卸载程序(升级)时不卸').toContain('${AndIf} "$EXEDIR" != "$INSTDIR"');
        expect(hook, '服务没注册就什么都不做').toContain('sc.exe" query jiojiopaw-service');
        expect(hook).toContain('ExecShellWait "runas" "$INSTDIR\\service\\jiojiopaw-svc-uninstall.exe"');
        // makensis 按系统代码页读没有 BOM 的被包含文件 ⇒ 只能是 ASCII。
        expect(/^[\x09\x0a\x0d\x20-\x7e]*$/.test(hook), '钩子文件必须是纯 ASCII').toBe(true);
    });

    it('MSI:片段挂上了、组件被引用(否则 WiX 不链接),只在真卸载时以系统身份跑卸载器', () => {
        const wix = conf.bundle?.windows?.wix;
        expect(wix?.fragmentPaths?.length).toBe(1);
        const fragment = read(tauriDir, wix.fragmentPaths[0]);
        const component = fragment.match(/<Component Id="([^"]+)"/)?.[1];
        expect(component).toBeTruthy();
        expect(wix.componentRefs).toContain(component);
        expect(fragment).toContain('service\\jiojiopaw-svc-uninstall.exe');
        expect(fragment).toContain('Execute="deferred"');
        expect(fragment).toContain('Impersonate="no"');
        expect(fragment).toContain('Return="ignore"');
        expect(fragment).toContain('REMOVE="ALL" AND NOT UPGRADINGPRODUCTCODE');
    });

    it('便携版:没有卸载程序 ⇒ 包里带说明,打包脚本保持 ASCII', () => {
        const script = read(process.cwd(), '..', '..', 'scripts', 'pack-portable.ps1');
        expect(script).toContain("scripts\\portable-readme.txt");
        // CI 用 Windows PowerShell 5.1 跑,它按系统代码页读没有 BOM 的脚本:说明文字(中文)必须放在
        // 单独的 UTF-8 文件里,脚本里不得出现中文(注释里原有的破折号一直无害,不在此列)。
        expect(/[　-鿿＀-￯]/.test(script), '打包脚本里不得出现中文').toBe(false);
        const note = read(process.cwd(), '..', '..', 'scripts', 'portable-readme.txt');
        expect(note).toContain('不会移除系统组件');
    });
});
