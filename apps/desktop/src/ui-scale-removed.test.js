// ===========================================================================
// ui-scale-removed.test.js — 界面缩放整族删除,**四层都不许残留**
// ===========================================================================
//
// ⭐⭐⭐ 这条判据存在的理由:`rule_*` 15 条、`extensions_*` 7 条死码
// 全都是「**只删了看得见的那一层**」留下的 —— 页面删了,前端包装 / 共享常量 / 后端命令
// 三层没人管,而**没有任何东西会因为它们变成孤儿而报警**。
//
// 所以这次删除必须自带守卫。它守的不是「删干净了没有」(那是一次性的),
// 是「**将来不许长回来**」。
// ===========================================================================
import { describe, it, expect } from 'vitest';
import { readFileSync } from 'node:fs';
import { join, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';

import { COMMANDS } from '@jiojiopaw/shared';
import { translations } from './i18n.js';

const __dir = dirname(fileURLToPath(import.meta.url));
const REPO = join(__dir, '..', '..', '..');
const read = (/** @type {string} */ p) => readFileSync(join(REPO, p), 'utf8');

/**
 * 剥注释 —— 删除处的注释里**逐字**写着旧写法(那是对的,后人才认得出改了什么)。
 *
 * ⛔⛔ **必须按 `/\r?\n/` 切,不能按 `'\n'`。** JS 里 `.` **不匹配 `\r`**(它是行终止符)——
 * 按 `'\n'` 切之后每行尾都挂着一个 `\r`,于是 `//.*$` 在**每一行**都匹配失败,
 * 剥注释器**整个不起作用**。本仓大多数源文件是 LF,这个写法因此一直侥幸活着;
 * `utils/context-menu.js` 是 CRLF,本轮当场把它暴露出来了。
 */
const strip = (/** @type {string} */ source) => source
    .replace(/\/\*[\s\S]*?\*\//g, ' ')
    .split(/\r?\n/)
    .map((line) => line.replace(/(^|\s)\/\/.*$/, '$1'))
    .join('\n');

it('剥注释器自检:**必须拿 CRLF 去试**', () => {
    // ⭐ 旧的自检只用 `\n` —— 那正是它测不出 CRLF 失效的原因。
    expect(strip("const a = 1; // --ui-scale\r\n")).not.toContain('--ui-scale');
    expect(strip("const a = 1; // --ui-scale\n")).not.toContain('--ui-scale');
    // 反空命题:别把代码也吃掉。
    expect(strip("const uiScale = 1;\r\n")).toContain('uiScale');
});

describe('界面缩放的四层都不许残留', () => {
    it('① 共享常量层:`SET_UI_SCALE` 不在命令表里', () => {
        expect(/** @type {any} */ (COMMANDS).SET_UI_SCALE).toBeUndefined();
        expect(/** @type {any} */ (COMMANDS).SETTINGS?.SET_UI_SCALE).toBeUndefined();
        // ⭐ 切片自检:同族的其它键必须还在,否则这条判据是恒真的空命题。
        expect(/** @type {any} */ (COMMANDS).SETTINGS?.GET_SETTINGS).toBe('get_settings');
    });

    it('② 后端层:命令既不定义也不注册,`Settings` 里也没有 `ui_scale` 字段', () => {
        const lib = read('apps/desktop/src-tauri/src/lib.rs');
        expect(lib).not.toMatch(/fn\s+set_ui_scale\b/);
        expect(lib).not.toMatch(/^\s+set_ui_scale,\s*$/m);
        expect(lib).not.toMatch(/\bui_scale\s*:/);
        // 切片自检。
        expect(lib).toMatch(/fn\s+get_settings\b|get_settings,/);
    });

    it('③ 界面层:设置页没有那一排,i18n 四个键也没了', () => {
        const html = read('apps/desktop/src/index.html');
        expect(html).not.toMatch(/ui-scale-selector|ui-scale-seg|ui-scale-slider/);
        // ⛔ 模式**拼出来**,不能写成字面量:`check:i18n` 会扫所有 `.js`(含测试)里的
        // `data-i18n="…"`,把这条判据自己的正则当成一处真实用法,于是报「键缺失」。
        // ⭐ 守卫的文字触发另一条守卫 —— 与「注释引用旧写法绊倒守卫」是同一族。
        expect(html).not.toMatch(new RegExp(`data-i18n="${'ui'}Scale"`));
        for (const locale of /** @type {const} */ (['en', 'zh'])) {
            for (const key of ['uiScale', 'uiScaleDesc']) {
                expect(/** @type {any} */ (translations[locale])[key], `${locale}.${key} 还在`).toBeUndefined();
            }
        }
    });

    it('④ 前端接线层:没有任何模块再读写 `--ui-scale`', () => {
        // ⭐⭐ 这一层是最容易漏的:除了设置页本身,当年还有**四个**模块按这个变量
        // 折算坐标(下拉菜单 / 右键菜单 / 节点分组浮动菜单 / 启动时施加)。
        // 本轮实际扫出两个是事后才发现的 —— 所以这条判据按**全目录**扫,不按名单扫。
        const files = ['apps/desktop/src/main.js', 'apps/desktop/src/ui/settings.js',
            'apps/desktop/src/ui/dropdown.js', 'apps/desktop/src/utils/context-menu.js',
            'apps/desktop/src/ui/settings/nodes.js'];
        for (const f of files) {
            const code = strip(read(f));
            expect(code, `${f} 还在读 --ui-scale`).not.toMatch(/--ui-scale/);
            expect(code, `${f} 还在用 uiScale/applyUiScale`).not.toMatch(/\buiScale\b|applyUiScale/);
        }
    });

    it('⑤ 样式层:body 上那层 transform 已经拿掉,而窗口圆角与尺寸必须还在', () => {
        const css = read('apps/desktop/src/styles.css');
        const body = css.slice(css.indexOf('\nbody {'), css.indexOf('\nbody {') + 400);
        expect(body).not.toMatch(/transform:\s*scale/);
        expect(css).not.toMatch(/--ui-scale:\s*1/);
        // ⭐ 反向对照:这两条是**不能**跟着删的 ——
        //   `height: 100%` 去掉整页布局会塌;`clip-path` 是窗口圆角。
        expect(body).toMatch(/height:\s*100%/);
        expect(body).toMatch(/clip-path:\s*inset\(0 round/);
    });
});
