// @ts-nocheck
/**
 * 第二部分三期 §22.7 · 分组图标:表里每项都指向随包的真实文件、每个文件都登记了来源与许可证、
 * 离线(只引用 assets/ 下的文件)、按组名关键字自动配、显示名去掉开头的 emoji。不能手动选图标。
 */
import { describe, expect, it } from 'vitest';
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { CATEGORY_KEYWORDS, GROUP_ICONS, ICON_SETS, ICON_THEME } from './group-icon-table.js';
import { GENERIC_GROUP_ICON, PRESET_GROUPS, groupIconHtml, iconEntryHtml, matchGroupIcon, presetGroupLabel, stripLeadingEmoji } from './preset-groups.js';
import { setLanguage } from '../i18n.js';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
const ASSETS = join(SRC, 'assets');

const brand = (name) => {
    const hit = matchGroupIcon(name);
    return hit?.kind === 'brand' ? hit.entry.id : hit?.kind === 'category' ? `cat:${hit.preset}` : null;
};

describe('分组图标表(三期 §22.7)', () => {
    it('⭐ 每项都指向真实文件、id 不重复、关键字小写且不空;每个文件都登记了来源与许可证', () => {
        const ids = new Set();
        const groupNotice = readFileSync(join(ASSETS, 'group-icons', 'NOTICE.md'), 'utf8');
        const logoNotice = readFileSync(join(ASSETS, 'unlock-logos', 'NOTICE.md'), 'utf8');
        for (const e of GROUP_ICONS) {
            expect(ids.has(e.id), `重复的 id ${e.id}`).toBe(false);
            ids.add(e.id);
            expect(existsSync(join(ASSETS, e.file)), e.file).toBe(true);
            expect(ICON_SETS[e.set], `${e.id} 的来源库`).toBeTruthy();
            expect(e.license, `${e.id} 的许可证`).toBeTruthy();
            // 作为「深色主题版」登记在 ICON_THEME 的文件只按主题切换用,不参与组名匹配 ⇒ 必须没有关键字
            const darkVariant = Object.values(ICON_THEME).some((t) => t.dark === e.file);
            if (darkVariant) expect(e.keywords, `${e.id} 是深色主题版,不该匹配组名`).toEqual([]);
            else expect(e.keywords.length, `${e.id} 没有关键字`).toBeGreaterThan(0);
            for (const k of e.keywords) expect(k, `${e.id}`).toBe(k.toLowerCase());
            if (e.set === 'unlock-logos') {
                // 那份 NOTICE 有的写文件名(`telegram.svg`),有的在「Most logos (netflix, …)」里只写名字 ⇒ 整词出现即可
                const stem = e.file.split('/')[1].replace(/\.svg$/, '');
                expect(new RegExp(`(^|[^a-z-])${stem}([^a-z-]|$)`).test(logoNotice), `${e.file} 没在 unlock-logos/NOTICE.md 登记`).toBe(true);
            } else {
                expect(e.license).toBe(ICON_SETS[e.set].license);
                expect(groupNotice, `${e.id}.svg 没在 group-icons/NOTICE.md 登记`).toContain(`\`${e.id}.svg\` ← \`${e.name}\``);
            }
        }
        // 目录里没有表外的文件(没有来源记录的文件不许随包)
        const listed = new Set(GROUP_ICONS.filter((e) => e.set !== 'unlock-logos').map((e) => `${e.id}.svg`));
        for (const f of readdirSync(join(ASSETS, 'group-icons'))) {
            if (f !== 'NOTICE.md') expect(listed.has(f), `group-icons/${f} 不在表里`).toBe(true);
        }
        for (const cat of CATEGORY_KEYWORDS) expect(PRESET_GROUPS[cat.preset]?.svg, cat.preset).toBeTruthy();
        // 顶层 NOTICE 登记了新的目录
        const top = readFileSync(join(SRC, '..', '..', '..', 'NOTICE'), 'utf8');
        expect(top).toContain('src/assets/group-icons/');
    });

    it('⭐ 离线:任何图标的 HTML 只引用 assets/ 下的文件,不出现网址', () => {
        const htmls = [...GROUP_ICONS.map(iconEntryHtml), ...Object.keys(PRESET_GROUPS).map((name) => groupIconHtml(name))];
        expect(htmls.length).toBeGreaterThan(50);
        for (const html of htmls) {
            expect(html).not.toMatch(/https?:|\/\//);
            if (html.includes('src=') || html.includes('url(')) expect(html).toMatch(/assets\/(group-icons|unlock-logos)\//);
        }
        expect(groupIconHtml('🇭🇰 香港')).toContain('assets/flags/hk.svg');
    });

    it('按组名关键字配:知名网站优先、最长的关键字赢、英文按整词;开头的国旗;类别;都不是 ⇒ 通用图标', () => {
        expect(brand('🎥 奈飞视频')).toBe('netflix');
        expect(brand('📺 哔哩哔哩')).toBe('bilibili');
        expect(brand('Ⓜ️ 微软服务')).toBe('microsoft');
        expect(brand('🍎 苹果服务')).toBe('apple');
        expect(brand('📢 谷歌FCM')).toBe('google');
        expect(brand('📲 电报消息')).toBe('telegram');
        expect(brand('💬 OpenAI')).toBe('openai');
        expect(brand('YouTube Music')).toBe('youtube-music');
        expect(brand('🎮 Xbox')).toBe('xbox');
        expect(brand('X 推特')).toBe('x');
        expect(brand('Box 网盘')).not.toBe('x');
        expect(brand('Google Play 商店')).toBe('google-play');
        expect(brand('🐟 漏网之鱼')).toBe('cat:其他流量');
        expect(brand('🛑 广告拦截')).toBe('cat:广告拦截');
        expect(brand('♻️ 自动选择')).toBe('cat:自动选择');
        expect(brand('🎯 全球直连')).toBe('cat:国内直连');
        expect(brand('机场自带的组')).toBeNull();
        expect(groupIconHtml('机场自带的组')).toBe(GENERIC_GROUP_ICON);
        // 国旗在类别之前:「🇯🇵 日本节点」不是「节点选择」那个图标
        expect(groupIconHtml('🇯🇵 日本节点')).toContain('assets/flags/jp.svg');
        // 单色图标按文字颜色着色(遮罩),彩色的用原图
        expect(groupIconHtml('GitHub')).toContain('grp-mono-icon');
        expect(groupIconHtml('Discord')).toContain('<img src="assets/group-icons/discord.svg"');
    });

    it('⭐ Q14:显示名去掉开头的 emoji,组名不变;去完是空的就原样;预设组照旧按界面语言', () => {
        setLanguage('zh');
        expect(stripLeadingEmoji('🎥 奈飞视频')).toBe('奈飞视频');
        expect(stripLeadingEmoji('🇭🇰 香港 01')).toBe('香港 01');
        expect(stripLeadingEmoji('Ⓜ️ 微软服务')).toBe('微软服务');
        expect(presetGroupLabel('🚀 节点选择')).toBe('节点选择');
        expect(presetGroupLabel('🇭🇰')).toBe('🇭🇰');
        expect(presetGroupLabel('1️⃣ 第一组')).toBe('1️⃣ 第一组');
        setLanguage('en');
        expect(presetGroupLabel('节点选择')).toBe('Proxy');
        setLanguage('zh');
    });

    it('⭐ 服务子分组用解锁测试的图标;D16:图标只按组名配(没有手动选的入口)', () => {
        expect(groupIconHtml('Netflix')).toContain('assets/unlock-logos/netflix.svg');
        expect(groupIconHtml('TVB Anywhere+')).toContain('assets/unlock-logos/tvb.svg');
        expect(groupIconHtml.length).toBe(1);
    });

    // ⭐ 腾讯用企业标志(解锁检测「腾讯」卡与「腾讯」分组共用),QQ 企鹅只给「qq」;WorkBuddy 用自己的图标。
    // ⛔ 回写对照:tencent.svg 换回 QQ 企鹅 / 「qq」关键字放回腾讯 / WorkBuddy 改回 tencent ⇒ 对应断言变红。
    it('⭐ 腾讯 = 企业标志、QQ = 企鹅、WorkBuddy = 自己的图标', () => {
        expect(brand('腾讯视频')).toBe('tencent');
        expect(brand('QQ')).toBe('qq');
        expect(groupIconHtml('WorkBuddy')).toContain('assets/group-icons/workbuddy.svg');
        const tencent = readFileSync(join(ASSETS, 'unlock-logos', 'tencent.svg'), 'utf8');
        expect(tencent).toContain('#0052D9'); // 腾讯蓝(lobe-icons tencent-color)
        expect(tencent).not.toContain('#1EBAFC'); // QQ 企鹅的蓝
        const workbuddy = readFileSync(join(ASSETS, 'group-icons', 'workbuddy.svg'), 'utf8');
        expect(workbuddy).toContain('#01C886'); // WorkBuddy 应用图标的绿
        expect(GROUP_ICONS.find((e) => e.id === 'workbuddy')?.set).toBe('thesvg');
        expect(ICON_SETS.thesvg.license).toBe('MIT');
    });
});
