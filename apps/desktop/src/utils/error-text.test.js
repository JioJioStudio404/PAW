// 「前缀 + 原因」里,少数要用户动手处理的后端原因换成本地化说明;其余原样。
import { afterEach, describe, expect, it } from 'vitest';
import { errorText, registerKnownReasons, withDetail } from './error-text.js';

const LEFTOVER = 'leftover system component: it is still running but its key file is gone '
    + '(an incomplete uninstall); repair the system component, or restart the computer '
    + '(service ipc key unavailable: cannot read ipc.key: No such file or directory (os error 2))';

describe('known backend reasons (#6)', () => {
    afterEach(() => registerKnownReasons([]));

    it('without a registration every reason stays verbatim', () => {
        expect(errorText(new Error(LEFTOVER))).toBe(LEFTOVER);
        expect(withDetail('内核启动失败', LEFTOVER)).toBe(`内核启动失败：${LEFTOVER}`);
    });

    it('a registered reason is replaced wherever it appears, other reasons are untouched', () => {
        registerKnownReasons([{ test: /leftover system component/i, text: () => '残留说明' }]);
        expect(withDetail('内核启动失败', LEFTOVER)).toBe('内核启动失败：残留说明');
        // 后端在外面又包了一层(切换配置时)也认得出
        expect(withDetail('切换配置失败', new Error(`Core failed to start ('a.yaml'): ${LEFTOVER}`)))
            .toBe('切换配置失败：残留说明');
        expect(withDetail('内核启动失败', 'port 7890 is in use')).toBe('内核启动失败：port 7890 is in use');
    });

    it('an empty translation falls back to the original reason', () => {
        registerKnownReasons([{ test: /leftover system component/i, text: () => '' }]);
        expect(errorText(LEFTOVER)).toBe(LEFTOVER);
    });
});
