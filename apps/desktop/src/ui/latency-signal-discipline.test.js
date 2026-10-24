/**
 * 源码级守卫 —— 中止信号纪律
 *
 * 这三条钉的是「改回去以后编译过、测试绿、缺陷静默复活」的那一类回归。
 * 它们检查源码文本,因为要守的是**读法**本身,而不是某次调用的结果:
 * 一个会话内混用「捕获一次」和「每次重读全局」两种读法,在控制器易主之后就会
 * 指向不同对象 —— 会话可能一边认为自己已被中止(跳过清理、释放锁)、一边继续发探测。
 *
 * 失效窗口是毫秒级的调用顺序,真机撞不上,所以只能守在这里。
 */
import { describe, it, expect } from 'vitest';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const PROXIES = path.join(HERE, 'proxies.js');
const NODES = path.join(HERE, 'settings', 'nodes.js');

/**
 * 去掉注释,只留代码。
 *
 * 教训:朴素的文本扫描器不识别注释,于是注释里提到被禁的写法就会误报
 * (那次是 `check:i18n` 被注释里一个撇号整体打挂)。本文件第一版正好又踩了一次 ——
 * `pingNode` 的注释里解释「它**曾经**调用 resetLatencyTestController」就把守卫弄红了。
 *
 * 只剥「整行注释」与块注释,**不动行尾注释** —— 因为剥行尾 `//` 需要正确处理字符串里的
 * `http://`,得不偿失。代价是:行尾注释里提到被禁写法会误报。**这个方向是对的** ——
 * 守卫宁可吵闹地误报,也不要安静地漏过。
 * @param {string} src
 */
function stripComments(src) {
    return src
        .replace(/\/\*[\s\S]*?\*\//g, '')
        .split('\n')
        .filter((line) => !/^\s*(?:\/\/|\*)/.test(line))
        .join('\n');
}

/** @param {string} p */
function read(p) {
    const src = fs.readFileSync(p, 'utf8');
    // 自检:文件必须足够大,否则说明路径错了而不是"恰好干净"。
    expect(src.length).toBeGreaterThan(5000);
    return src;
}

/** 取 `runLatencySession` 的函数体(到下一个顶层 `\nasync function` / `\nfunction` / `\nexport` 为止)。
 *  @param {string} src */
function runLatencySessionBody(src) {
    const code = stripComments(src);
    const start = code.indexOf('async function runLatencySession(');
    expect(start).toBeGreaterThan(-1);   // 自检:函数改名了就红,而不是静默通过
    const rest = code.slice(start + 1);
    const endRel = rest.search(/\n(?:async function|function|export )/);
    return endRel === -1 ? rest : rest.slice(0, endRel);
}

describe('latency signal discipline', () => {
    it('runLatencySession 内不得再出现 fresh getLatencyTestSignal() —— 只认出生时捕获的那一个', () => {
        const body = runLatencySessionBody(read(PROXIES));

        // 允许且仅允许一处:捕获自己的 signal。
        const captures = body.match(/const mySessionSignal = getLatencyTestSignal\(\)/g) || [];
        expect(captures).toHaveLength(1);

        // 除那一处之外,函数体内不得再调用 getLatencyTestSignal()。
        const allCalls = body.match(/getLatencyTestSignal\(\)/g) || [];
        expect(
            allCalls.length,
            '会话内混用「捕获一次」与「每次重读全局」两种读法 = 老缺陷复活',
        ).toBe(1);
    });

    it('单节点 ping 不得调用 resetLatencyTestController() —— 那会顶掉别人在用的控制器', () => {
        const code = stripComments(read(NODES));
        const start = code.indexOf('async function pingNode(');
        expect(start).toBeGreaterThan(-1);
        const rest = code.slice(start + 1);
        const endRel = rest.search(/\n {4}(?:async function|function)/);
        const body = endRel === -1 ? rest : rest.slice(0, endRel);
        expect(body.length).toBeGreaterThan(200);   // 自检:切出来的必须是真的函数体

        expect(
            body.includes('resetLatencyTestController('),
            '单节点 ping 重置全局控制器 = 把代理页在飞会话的 signal 变成孤儿',
        ).toBe(false);
        // 它必须改用自己的控制器。
        expect(body).toMatch(/new AbortController\(\)/);
    });

    it('扫描器自测:必须真的能识别注释,否则前两条恒绿', () => {
        const sample = [
            '// resetLatencyTestController() 在注释里',
            '/* getLatencyTestSignal() 在块注释里 */',
            ' * getLatencyTestSignal() 在 jsdoc 续行里',
            'const real = getLatencyTestSignal();',
        ].join('\n');
        const code = stripComments(sample);
        // 三种注释形态都必须被剥掉,真代码必须留下 —— 否则本文件的断言毫无意义(R3 形状)。
        expect(code).not.toMatch(/resetLatencyTestController/);
        expect((code.match(/getLatencyTestSignal\(\)/g) || [])).toHaveLength(1);
        expect(code).toMatch(/const real =/);
    });

    it('两页忙态必须互相可见 —— 各自都要读对方的标志', () => {
        const proxies = stripComments(read(PROXIES));
        const nodes = stripComments(read(NODES));
        expect(
            proxies.includes("appStore.get('isNodeLatencyBusy')"),
            '代理页不礼让节点页批量 → 批量的热重载会在代理页探测脚下换配置',
        ).toBe(true);
        expect(
            nodes.includes("appStore.get('isTestingLatency')"),
            '节点页批量不礼让代理页会话 → 同上,且会 reset 掉对方捕获的 signal',
        ).toBe(true);
        // 标志必须成对发布,否则永远读到 false。
        expect(nodes).toMatch(/appStore\.set\('isNodeLatencyBusy', true\)/);
        expect(nodes).toMatch(/appStore\.set\('isNodeLatencyBusy', false\)/);
    });

    it('跨页忙态必须在**排队等待之前**发布 —— 否则排队那段是个洞', () => {
        // P2 让「有单节点 ping 在飞」时的组测速点击进入短暂排队(最多 12s)而不是被拒。若
        // `isNodeLatencyBusy` 仍然只在真正开跑时才发布,代理页就能在我们排队期间开一个测速会话,
        // 而我们随后的 `resetLatencyTestController()` 会把它掀掉 —— 正是 P0-3 要防的事。
        const nodes = stripComments(read(NODES));
        const published = nodes.indexOf("appStore.set('isNodeLatencyBusy', true)");
        const queueWait = nodes.indexOf('await waitForPingsDrain(');
        expect(published).toBeGreaterThan(-1);
        expect(queueWait).toBeGreaterThan(-1);
        expect(
            published < queueWait,
            '跨页忙态发布点跑到排队等待之后了 —— 排队期又变成无保护窗口',
        ).toBe(true);
    });

    it('单节点 ping 的让路判据必须覆盖「已受理但还在排队」', () => {
        // 判据若退回一个只在真正开跑时才为真的标志,用户一直点 gauge 就能把已受理的批量
        // 饿死到排队超时 —— 用户看到的是「点了组测速,转了十几秒然后报错」。
        const nodes = stripComments(read(NODES));
        expect(
            /if \(batchAccepted \|\| testingFps\.has\(fp\)\) return;/.test(nodes),
            '单节点 ping 不再让路给已受理的批量',
        ).toBe(true);
    });
});
