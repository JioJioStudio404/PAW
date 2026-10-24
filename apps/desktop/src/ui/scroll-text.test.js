import { readFileSync, readdirSync, statSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

import { describe, expect, it } from 'vitest';

import {
  SCROLL_ACTIVE_CLASS,
  SCROLL_BOX_CLASS,
  SCROLL_TEXT_CLASS,
  resolveMarquee,
  scrollTextHtml,
} from './scroll-text.js';

const HERE = dirname(fileURLToPath(import.meta.url));
const SRC_DIR = resolve(HERE, '..');

/**
 * Every `.js` file under `apps/desktop/src`, excluding generated / vendored trees and the
 * tests themselves (a test naturally mentions the very strings it is policing).
 * @returns {string[]} absolute paths
 */
function sourceFiles() {
  /** @type {string[]} */
  const out = [];
  /** @param {string} dir */
  const walk = (dir) => {
    for (const entry of readdirSync(dir)) {
      if (entry === '_shared' || entry === 'vendor' || entry === 'node_modules') continue;
      const full = join(dir, entry);
      if (statSync(full).isDirectory()) { walk(full); continue; }
      if (!entry.endsWith('.js') || entry.endsWith('.test.js')) continue;
      out.push(full);
    }
  };
  walk(SRC_DIR);
  return out;
}

/** @param {string} file */
const rel = (file) => file.slice(SRC_DIR.length + 1).replace(/\\/g, '/');

describe('marquee activation policy', () => {
  it('does not animate text that fits, nor sub-pixel rounding noise', () => {
    // A fixed keyframe with nowhere to travel is what made short names jitter before.
    expect(resolveMarquee(0).scroll).toBe(false);
    expect(resolveMarquee(1.4).scroll).toBe(false);
    expect(resolveMarquee(-30).scroll).toBe(false);
  });

  it('treats a non-finite measurement as no overflow rather than animating by NaN', () => {
    expect(resolveMarquee(Number.NaN).scroll).toBe(false);
    expect(resolveMarquee(Number.POSITIVE_INFINITY).scroll).toBe(false);
  });

  it('animates real overflow and reports the exact distance to travel', () => {
    const result = resolveMarquee(180);

    expect(result.scroll).toBe(true);
    expect(result.distancePx).toBe(180);
  });

  it('scales duration with distance so every page scrolls at one speed', () => {
    // The retired design used a fixed 4s for every name, so a long name raced and a
    // barely-overflowing one crawled. Duration must now be proportional.
    const near = resolveMarquee(120);
    const far = resolveMarquee(360);

    expect(far.durationS).toBeGreaterThan(near.durationS);
    expect(far.durationS / near.durationS).toBeCloseTo(3, 1);
  });

  it('clamps duration at both ends so it is never a blur nor a standstill', () => {
    expect(resolveMarquee(3).durationS).toBeGreaterThanOrEqual(1.4);
    expect(resolveMarquee(100_000).durationS).toBeLessThanOrEqual(12);
  });
});

describe('marquee markup producers', () => {
  it('emits the same box/text classes the DOM producer uses', () => {
    const html = scrollTextHtml('node');

    expect(html).toContain(SCROLL_BOX_CLASS);
    expect(html).toContain(SCROLL_TEXT_CLASS);
    expect(html).toContain('data-scroll-text');
  });

  it('escapes the name and the title, including into the attribute', () => {
    const html = scrollTextHtml('<img src=x onerror=1>', { title: 'a"b' });

    expect(html).not.toContain('<img');
    expect(html).toContain('&lt;img');
    expect(html).not.toContain('title="a"b"');
  });

  it('never emits the active class — only a real measurement may set it', () => {
    expect(scrollTextHtml('a'.repeat(200))).not.toContain(SCROLL_ACTIVE_CLASS);
  });
});

describe('marquee single-producer guard', () => {
  // The previous design was copy-pasted into proxies.js and the copy silently stopped
  // animating, because the CSS trigger depended on an ancestor class that file never had.
  // These two tests are the reason that cannot happen again.

  it('keeps the marquee class names out of every module except the producer', () => {
    /** @type {string[]} */
    const offenders = [];
    for (const file of sourceFiles()) {
      if (rel(file) === 'ui/scroll-text.js') continue;
      const source = readFileSync(file, 'utf8');
      if (source.includes(SCROLL_BOX_CLASS) || source.includes(SCROLL_TEXT_CLASS)) {
        offenders.push(rel(file));
      }
    }

    expect(
      offenders,
      'marquee markup must come from ui/scroll-text.js — do not hand-write these classes',
    ).toEqual([]);
  });

  it('makes every node-name renderer go through the shared producer', () => {
    /** @type {string[]} */
    const offenders = [];
    for (const file of sourceFiles()) {
      if (rel(file) === 'ui/scroll-text.js') continue;
      const source = readFileSync(file, 'utf8');
      // `data-node-name` marks the element that carries a node's display name (styles.css
      // also keys the timeout colour off it), so any file emitting one owes it a marquee.
      const emitsNodeName = /data-node-name|dataset\.nodeName\s*=/.test(source);
      if (emitsNodeName && !source.includes('scroll-text.js')) offenders.push(rel(file));
    }

    expect(
      offenders,
      'these render a node name but never import ui/scroll-text.js',
    ).toEqual([]);
  });

  it('covers all three pages that show node names', () => {
    // Guards against the fix regressing by deletion rather than by duplication.
    const wired = sourceFiles()
      .filter((file) => readFileSync(file, 'utf8').includes('scroll-text.js'))
      .map(rel);

    expect(wired).toEqual(expect.arrayContaining([
      'ui/current-selection.js',   // 控制台 · 当前选定
      'ui/proxies.js',             // 代理节点 + 控制台节点行
      'ui/settings/nodes.js',      // 导入节点
    ]));
  });
});

describe('marquee stylesheet contract', () => {
  // Assert on declarations only. Comments legitimately quote the retired values while
  // explaining why they were retired, and a guard that trips on its own rationale is a
  // guard people delete.
  const css = readFileSync(resolve(SRC_DIR, 'styles.css'), 'utf8')
    .replace(/\/\*[\s\S]*?\*\//g, '');

  it('drives the travel distance from a variable instead of a hardcoded width', () => {
    // `translateX(calc(-100% + 120px))` assumed one fixed visible width, so the same
    // keyframe could not be correct on both the dashboard column and a proxy card.
    expect(css).not.toContain('-100% + 120px');
    expect(css).toContain('var(--scroll-distance');
  });

  it('triggers on the box itself, never on an ancestor class', () => {
    expect(css).not.toContain('.group:hover .scrolling-text');
    expect(css).toContain(`.${SCROLL_BOX_CLASS}.${SCROLL_ACTIVE_CLASS}`);
  });

  it('still honours reduced motion', () => {
    expect(css).toMatch(/prefers-reduced-motion[\s\S]*is-scrolling/);
  });
});
