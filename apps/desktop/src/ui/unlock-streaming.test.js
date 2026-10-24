// 10-06:「影视」改「流媒体」;加美国主流流媒体 8 项;TikTok 移到「社交」;
// Paramount+ 改为按跳转地址判(以前跟随跳转后正文里满是 intl,把「不可用」判成「解锁」)。
import { describe, it, expect } from 'vitest';
import { readFileSync } from 'node:fs';
import { join, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import { translations } from '../i18n.js';

const HERE = dirname(fileURLToPath(import.meta.url));
const RS = join(HERE, '..', '..', 'src-tauri', 'src', 'core');
const MOD = readFileSync(join(RS, 'media_unlock.rs'), 'utf8');
const CATALOG = MOD.slice(MOD.indexOf('const CATALOG'), MOD.indexOf('];', MOD.indexOf('const CATALOG')));
const entries = new Map([...CATALOG.matchAll(/\(\s*"([^"]+)",\s*Category::(\w+),\s*"[^"]+"\s*\)/g)].map((m) => [m[1], m[2]]));

describe('解锁测试 · 流媒体(第 6 条)', () => {
    it('分类名「流媒体」(中文),英文仍是 Streaming;前端兜底文案同步', () => {
        expect(translations.zh.unlockCatStreaming).toBe('流媒体');
        expect(translations.en.unlockCatStreaming).toBe('Streaming');
        expect(readFileSync(join(HERE, 'unlock.js'), 'utf8')).toContain("i18n: 'unlockCatStreaming', fallback: '流媒体'");
    });

    it('⭐ 美国主流流媒体 8 项都在「流媒体」;TikTok 在「社交」', () => {
        for (const name of ['Peacock', 'NBC', 'Sling TV', 'fuboTV', 'Philo', 'Starz', 'Tubi', 'Pluto TV']) {
            expect(entries.get(name), name).toBe('Streaming');
        }
        expect(entries.get('TikTok')).toBe('Social');
        expect(entries.has('Hulu')).toBe(false);   // Hulu(美)不恢复
    });

    it('⭐ 按跳转判的几项必须走不跟随跳转的客户端(跟随后正文里的字样会把结论判反)', () => {
        for (const name of ['Paramount+', 'Peacock', 'Tubi', 'Pluto TV']) {
            expect(MOD, name).toMatch(new RegExp(`probe_nr!\\(\\["${name.replace('+', '\\+')}"\\]`));
        }
    });

    // 卡片上是「不支持」,「被识别为代理」进提示框
    it('Starz「识别为代理」有自己的原因(中英)', () => {
        expect(readFileSync(join(HERE, 'unlock.js'), 'utf8')).toContain("'No (Proxy Detected)': ['unsupported', 'unlockWhyProxyDetected']");
        expect(translations.zh.unlockWhyProxyDetected).toBeTruthy();
        expect(translations.en.unlockWhyProxyDetected).toBeTruthy();
    });
});
