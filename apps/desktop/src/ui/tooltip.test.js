// @ts-nocheck
/**
 * 全项目统一提示框:接管 `title` 的悬停显示,调用方不改。
 * 守:悬停时 `title` 置空(原生提示不出现,也挡住祖先的原生提示)、离开放回;悬停期间改 `title` 跟着变;
 * 图标按钮临时补读屏名字;点击收起;触屏不弹。
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { initTooltips, readTitle, SHOW_DELAY_MS, tooltipPosition, WARM_MS, _resetTooltipsForTest } from './tooltip.js';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
const read = (/** @type {string} */ p) => readFileSync(join(SRC, p), 'utf8');

/** @param {string} type @param {Element} target @param {{ pointerType?: string, relatedTarget?: Element|null, buttons?: number }} [init] */
function fire(type, target, init = {}) {
    const ev = new MouseEvent(type, { bubbles: true, relatedTarget: init.relatedTarget ?? null, buttons: init.buttons ?? 0 });
    Object.defineProperty(ev, 'pointerType', { value: init.pointerType || 'mouse' });
    target.dispatchEvent(ev);
}

const tip = () => document.getElementById('app-tooltip');

describe('global tooltip', () => {
    beforeEach(() => {
        vi.useFakeTimers();
        document.body.innerHTML = `
            <button id="icon" title="测试延迟"><svg></svg></button>
            <button id="text" title="说明">保存</button>
            <div id="outside">x</div>
            <div id="card" title="1.2.3.4:443"><button id="inner" title="复制"><svg></svg></button><span id="plain">名字</span></div>`;
        initTooltips();
    });
    afterEach(() => {
        _resetTooltipsForTest();
        vi.useRealTimers();
        document.body.innerHTML = '';
    });

    it('⭐ 悬停:title 立刻置空,稍候显示统一样式;离开:收起提示、title 放回', () => {
        const btn = document.getElementById('text');
        fire('pointerover', btn);
        expect(btn.getAttribute('title')).toBe('');
        expect(tip()?.hidden ?? true).toBe(true);
        vi.advanceTimersByTime(SHOW_DELAY_MS + 1);
        expect(tip().hidden).toBe(false);
        expect(tip().textContent).toBe('说明');
        expect(tip().classList.contains('is-visible')).toBe(true);
        expect(btn.getAttribute('aria-describedby')).toBe('app-tooltip');
        fire('pointerout', btn, { relatedTarget: document.getElementById('outside') });
        expect(tip().hidden).toBe(true);
        expect(btn.getAttribute('title')).toBe('说明');
        expect(btn.hasAttribute('aria-describedby')).toBe(false);
    });

    it('⭐ 提示框锚定在悬停那一刻的指针位置(指针下方、左边对齐指针);之后在目标里移动不跟随', () => {
        const btn = document.getElementById('text');
        const ev = new MouseEvent('pointerover', { bubbles: true, clientX: 120, clientY: 200 });
        Object.defineProperty(ev, 'pointerType', { value: 'mouse' });
        btn.dispatchEvent(ev);
        vi.advanceTimersByTime(SHOW_DELAY_MS + 1);
        expect(tip().style.left).toBe('120px');
        expect(tip().style.top).toBe('218px');
        expect(tip().dataset.placement).toBe('bottom');
        const move = new MouseEvent('pointermove', { bubbles: true, clientX: 300, clientY: 260 });
        btn.dispatchEvent(move);
        expect(tip().style.left).toBe('120px');
    });

    it('悬停期间代码改了 title ⇒ 提示跟着换,离开时放回的是新文字', async () => {
        const btn = document.getElementById('text');
        fire('pointerover', btn);
        vi.advanceTimersByTime(SHOW_DELAY_MS + 1);
        btn.title = '正在测速';
        await Promise.resolve();   // MutationObserver 是微任务
        expect(btn.getAttribute('title')).toBe('');
        expect(tip().textContent).toBe('正在测速');
        fire('pointerout', btn, { relatedTarget: null });
        expect(btn.getAttribute('title')).toBe('正在测速');
    });

    it('只有图标的按钮:收起 title 期间补 aria-label,离开撤掉;有文字的按钮不补', () => {
        const icon = document.getElementById('icon');
        fire('pointerover', icon);
        expect(icon.getAttribute('aria-label')).toBe('测试延迟');
        fire('pointerout', icon, { relatedTarget: null });
        expect(icon.hasAttribute('aria-label')).toBe(false);
        const text = document.getElementById('text');
        fire('pointerover', text);
        expect(text.hasAttribute('aria-label')).toBe(false);
    });

    it('点击收起,同一次悬停里不再出现;触屏不弹', () => {
        const btn = document.getElementById('text');
        fire('pointerover', btn);
        fire('pointerdown', btn);
        vi.advanceTimersByTime(SHOW_DELAY_MS + 1);
        expect(tip()?.hidden ?? true).toBe(true);
        fire('pointerout', btn, { relatedTarget: null });
        const icon = document.getElementById('icon');
        fire('pointerover', icon, { pointerType: 'touch' });
        expect(icon.getAttribute('title')).toBe('测试延迟');
    });

    it('移到子元素上仍算在原目标里;移到另一个带提示的元素上换成它的', () => {
        const icon = document.getElementById('icon');
        const svg = icon.querySelector('svg');
        fire('pointerover', icon);
        fire('pointerout', icon, { relatedTarget: svg });
        fire('pointerover', svg);
        vi.advanceTimersByTime(SHOW_DELAY_MS + 1);
        expect(tip().textContent).toBe('测试延迟');
        const text = document.getElementById('text');
        fire('pointerout', svg, { relatedTarget: text });
        fire('pointerover', text);
        expect(icon.getAttribute('title')).toBe('测试延迟');
        vi.advanceTimersByTime(SHOW_DELAY_MS + 1);
        expect(tip().textContent).toBe('说明');
    });

    it('刚显示过又移到下一个带提示的元素 ⇒ 立即显示;点掉之后的下一个照常等', () => {
        const icon = document.getElementById('icon');
        const text = document.getElementById('text');
        fire('pointerover', icon);
        vi.advanceTimersByTime(SHOW_DELAY_MS + 1);
        fire('pointerout', icon, { relatedTarget: text });
        fire('pointerover', text);
        expect(tip().hidden).toBe(false);
        expect(tip().textContent).toBe('说明');
        fire('pointerdown', text);
        fire('pointerout', text, { relatedTarget: icon });
        fire('pointerover', icon);
        expect(tip().hidden).toBe(true);
        vi.advanceTimersByTime(SHOW_DELAY_MS + 1);
        expect(tip().hidden).toBe(false);
        // 离开太久再进来 ⇒ 重新等
        fire('pointerout', icon, { relatedTarget: document.getElementById('outside') });
        vi.advanceTimersByTime(WARM_MS + 1);
        fire('pointerover', text);
        expect(tip().hidden).toBe(true);
    });

    it('显示期间目标被重画掉 ⇒ 提示收起;换上来的新元素立即接着显示(不闪)', () => {
        const btn = document.getElementById('text');
        fire('pointerover', btn);
        vi.advanceTimersByTime(SHOW_DELAY_MS + 1);
        const fresh = btn.cloneNode(true);
        fresh.setAttribute('title', '说明');
        btn.replaceWith(fresh);
        vi.advanceTimersByTime(300);
        expect(tip().hidden).toBe(true);
        fire('pointerover', fresh);
        expect(tip().hidden).toBe(false);
        expect(tip().textContent).toBe('说明');
    });

    it('⭐ 带提示的按钮套在带提示的卡片里:在按钮的图标上移动,提示仍是按钮的,不跳成卡片的(审计 A2-P2-2)', () => {
        const inner = document.getElementById('inner');
        const svg = inner.querySelector('svg');
        fire('pointerover', inner);
        vi.advanceTimersByTime(SHOW_DELAY_MS + 1);
        fire('pointerout', inner, { relatedTarget: svg });
        fire('pointerover', svg);
        expect(tip().textContent).toBe('复制');
        expect(document.getElementById('card').getAttribute('title')).toBe('1.2.3.4:443');
        // 按钮的 title 是空串而不是删掉 —— 删掉的话浏览器会显示卡片的原生提示
        expect(inner.getAttribute('title')).toBe('');
        // 移出按钮、到卡片里没有提示的地方 ⇒ 换成卡片的
        const plain = document.getElementById('plain');
        fire('pointerout', svg, { relatedTarget: plain });
        fire('pointerover', plain);
        expect(inner.getAttribute('title')).toBe('复制');
        expect(tip().textContent).toBe('1.2.3.4:443');
    });

    it('按着键移动(拖动排序)不弹,title 也不动(审计 A2-P3-7)', () => {
        const btn = document.getElementById('text');
        fire('pointerover', btn, { buttons: 1 });
        vi.advanceTimersByTime(SHOW_DELAY_MS + 1);
        expect(btn.getAttribute('title')).toBe('说明');
        expect(tip()?.hidden ?? true).toBe(true);
    });

    it('悬停期间代码删掉了 title ⇒ 提示收起,离开时也不放回(审计 A2-P3-6)', async () => {
        const btn = document.getElementById('text');
        fire('pointerover', btn);
        vi.advanceTimersByTime(SHOW_DELAY_MS + 1);
        btn.removeAttribute('title');
        await Promise.resolve();
        expect(tip().hidden).toBe(true);
        fire('pointerout', btn, { relatedTarget: null });
        expect(btn.hasAttribute('title')).toBe(false);
    });

    it('readTitle:悬停中读到收起的原文;代码刚设的新值读新值;没悬停时就是 title', async () => {
        const btn = document.getElementById('text');
        expect(readTitle(btn)).toBe('说明');
        fire('pointerover', btn);
        expect(btn.title).toBe('', '前提:直接读是空串');
        expect(readTitle(btn)).toBe('说明');
        btn.title = '忙碌中';
        expect(readTitle(btn)).toBe('忙碌中');
        await Promise.resolve();
        expect(readTitle(btn)).toBe('忙碌中');
    });

    it('悬停的元素被重画掉了 ⇒ 不往已脱离的元素上放 title,也不报错', () => {
        const btn = document.getElementById('text');
        fire('pointerover', btn);
        btn.remove();
        fire('pointerover', document.getElementById('icon'));
        expect(btn.getAttribute('title')).toBe('');
    });
});

describe('wiring', () => {
    it('启动时装上;样式随主题走、层级有定义', () => {
        const main = read('main.js');
        expect(main).toContain("import { initTooltips } from './ui/tooltip.js';");
        expect(main).toMatch(/^\s+initTooltips\(\);$/m);
        const css = read('styles.css');
        const rule = css.slice(css.indexOf('.app-tooltip {'), css.indexOf('}', css.indexOf('.app-tooltip {')));
        expect(rule).toContain('z-index: var(--z-tooltip);');
        expect(rule).toContain('background: var(--dialog-surface);');
        expect(rule).toContain('pointer-events: none;');
        expect(css).toMatch(/--z-tooltip:\s*calc\(var\(--jiojiopaw-z-index-modal\) \+ 200\);/);
    });

    it('⭐ 节点组合页的节点卡片:悬停只说「服务器:端口」,不带拖动说明', () => {
        const nodes = read('ui/settings/nodes.js');
        expect(nodes).toContain('title="${escapeAttr(opts.title || `${n.server}:${n.port}`)}"');
        expect(nodes).not.toContain('nodeCardDragHint');
        expect(read('i18n.js')).not.toContain('nodeCardDragHint');
    });
});

describe('tooltip position (below the pointer)', () => {
    const view = { w: 1200, h: 800 };
    const tip = { w: 200, h: 30 };
    const rect = { left: 500, top: 300, bottom: 340, width: 100 };

    it('⭐ 在指针下方、左边对齐指针(让开光标本身)', () => {
        expect(tooltipPosition({ x: 520, y: 310 }, rect, tip, view)).toEqual({ left: 520, top: 328, placement: 'bottom' });
    });

    it('窗口底部放不下 ⇒ 放到指针上方', () => {
        expect(tooltipPosition({ x: 520, y: 780 }, rect, tip, view)).toEqual({ left: 520, top: 744, placement: 'top' });
    });

    it('靠右边 ⇒ 不出窗口', () => {
        expect(tooltipPosition({ x: 1190, y: 310 }, rect, tip, view).left).toBe(1200 - 200 - 8);
    });

    it('拿不到指针位置 ⇒ 目标元素下方居中', () => {
        expect(tooltipPosition(null, rect, tip, view)).toEqual({ left: 450, top: 346, placement: 'bottom' });
    });
});
