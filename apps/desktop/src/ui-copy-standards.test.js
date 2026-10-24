// @ts-nocheck
/**
 * ⭐ / §八 · 界面文案专业化的机检守卫(翻译表全部键,含暂时无人引用的)。
 *
 * 1. 中文:不用「没能 / 没成功 / 没装好」「其它」「你 / 您」、不用「——」连接解释、引号只用「」(不用 '…' / "…" / “…”)、
 *    省略号用 `...`、中文句中不用半角括号、数字与中文之间有空格。
 * 2. 术语:不再出现「解锁测试」「DNS 改写」「智能代理设置」「滚动代理」「由链式代理驱动」「URL 订阅」
 *    「Deep Link」,订阅页提示里不把订阅叫「配置文件」;口语补语「走代理 / 读不出 / 读不到 / 连不上 / 装不下」。
 * 3. 英文:美式拼写;系统组件只叫 system component(不叫 background service / Service mode);失败句不用缩写。
 * ⛔ 回写对照:把任一条写回 ⇒ 对应用例变红(用例里列出命中的键)。
 */
import { describe, expect, it } from 'vitest';
import { translations } from './i18n.js';

/** @param {'zh'|'en'} lang */
const entries = (lang) => Object.entries(translations[lang]).filter(([, v]) => typeof v === 'string');
/** @param {'zh'|'en'} lang @param {RegExp} re */
const offenders = (lang, re) => entries(lang).filter(([, v]) => re.test(v)).map(([k, v]) => `${k}: ${v}`);

describe('中文文案', () => {
    it.each([
        ['「没能」类', /没能|没成功|没装好/],
        ['「其它」', /其它/],
        ['第二人称', /[你您]/],
        ['「——」连接的解释句', /——/],
        ['ASCII / 弯引号包名字', /'[^']*'|"[^"]*"|[“”]/],
        ['省略号「…」(统一 ...)', /…/],
        ['中文句中的半角括号', /[一-鿿]\s*\(|\)\s*[一-鿿]/],
        ['数字与中文之间没有空格', /[一-鿿]\d|\d[一-鿿]/],
    ])('⭐ 判据 1:%s —— 0 条', (_name, re) => {
        expect(offenders('zh', re)).toEqual([]);
    });

    it('⭐ 判据 2:术语统一 —— 旧叫法与口语补语 0 条', () => {
        expect(offenders('zh', /解锁测试|DNS 改写|智能代理设置|滚动代理|由链式代理驱动|URL 订阅|Deep Link|走代理|读不出|读不到|连不上|装不下/)).toEqual([]);
        const subscriptionNotices = ['notifDeleteSuccess', 'notifDeleteFailed', 'confirmDelete', 'profilesImported'];
        for (const key of subscriptionNotices) expect(translations.zh[key], key).not.toMatch(/配置文件/);
    });

    it('删除订阅的确认带上订阅名(代码按 {name} 替换,旧中文没有占位、名字从没显示过)', () => {
        expect(translations.zh.confirmDelete).toContain('{name}');
        expect(translations.en.confirmDelete).toContain('{name}');
    });
});

describe('英文文案', () => {
    it('⭐ 判据 3:美式拼写、系统组件统一叫 system component、失败句不用缩写', () => {
        expect(offenders('en', /colour|recognis|favour|programme|cancelled|behaviour|licence/i)).toEqual([]);
        expect(offenders('en', /background service|service mode/i)).toEqual([]);
        expect(offenders('en', /^(Failed to|Couldn't|Can't)\b/)).toEqual([]);
        expect(offenders('en', /\b(couldn't|didn't|doesn't|can't|won't)\b/i)).toEqual([]);
    });

    it('引号统一 “…”(不用 \'…\' 包名字)', () => {
        expect(offenders('en', /'@@|'\{|"@@/)).toEqual([]);
    });
});
