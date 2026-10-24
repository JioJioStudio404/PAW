// @ts-nocheck
/**
 * 「分组规则」页:顶部选目标(节点分组 / 组合订阅),左栏勾节点,右栏是分组 —— 大分组固定,
 * 有服务的大分组下能建服务子分组;规则不显示、不让改。保存只提交分组成员(大分组没挑不提交,子分组空的也提交)。
 * 节点选择 / 自动选择不显示;大分组点行 = 编辑节点(与子分组同一种),有服务的另有「添加服务」图标(只开弹窗);
 * 子分组点一下选中并展开、再点收起;已选节点默认收起;大分组手风琴(只展开正在编辑的那个,再点收起它的子分组);
 * 页头两个图标按钮 + 未保存脉冲圆点;搜索收成放大镜。
 */
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { COMMANDS } from '@jiojiopaw/shared';
import { readFileSync, readdirSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..', '..');
const read = (p) => readFileSync(join(SRC, p), 'utf8');

const invoke = vi.fn();
vi.mock('../../api.js', () => ({ invoke: (...a) => invoke(...a), listen: async () => () => {} }));
vi.mock('../cache.js', () => ({ getSettingsCached: async () => ({ last_config: 'nodegroup-US.yaml' }) }));
const notify = vi.fn();
vi.mock('../notifications.js', () => ({ showNotification: (...a) => notify(...a) }));
const confirm = vi.fn(async () => true);
/** 「添加服务」弹窗:测试里按 `pickServices` 的安排点标签,再按 `dialogAnswer` 关(确定 / 取消)。 */
let pickServices = [];
let dialogAnswer = 'confirm';
let lastDialog = null;
/** 第 3.2 项:点完标签、弹窗还开着时调一次(看右栏的实时预览)。 */
let duringDialog = null;
const open = vi.fn(async (opts) => {
    const body = document.createElement('div');
    let closedWith;
    const ctx = { body, surface: body, close: (v) => { closedWith = v; }, setBusy: () => {} };
    opts.body(body, ctx);
    document.body.appendChild(body);
    lastDialog = { opts, body };
    for (const name of pickServices) body.querySelector(`[data-gr-svc="${name}"]`).click();
    duringDialog?.();
    body.remove();
    if (dialogAnswer === 'cancel') return null;
    opts.actions.at(-1).onClick(ctx);
    return closedWith;
});
vi.mock('../overlay/dialog.js', () => ({ confirm: (...a) => confirm(...a), open: (...a) => open(...a) }));
const regenerated = vi.fn();
vi.mock('../profile-regenerated.js', () => ({ handleRegenerated: (...a) => regenerated(...a) }));

const { setLanguage } = await import('../../i18n.js');
const page = await import('./group-rules-page.js');

// 节点选择、自动选择不在能挑表里 ⇒ 后端视图里没有
const BIG = ['AI 服务', '流媒体', 'Telegram', '支付金融', 'Google', 'Microsoft', 'Apple', '游戏平台', '其他流量'];
const SERVICES = [
    { name: 'OpenAI', parent: 'AI 服务' }, { name: 'Claude', parent: 'AI 服务' }, { name: 'Antigravity', parent: 'AI 服务' },
    // 国内大模型(后端视图带 domestic)
    { name: 'Kimi', parent: 'AI 服务', domestic: true }, { name: 'DeepSeek', parent: 'AI 服务', domestic: true },
    { name: 'Netflix', parent: '流媒体' }, { name: 'Disney+', parent: '流媒体' }, { name: 'Apple Music', parent: '流媒体' },
    { name: 'Steam', parent: '游戏平台' }, { name: 'PayPal', parent: '支付金融' }, { name: 'Google Play', parent: 'Google' },
    { name: 'Azure', parent: 'Microsoft' }, { name: 'LinkedIn', parent: 'Microsoft' },
];
const TARGETS = [
    { kind: 'node_group', key: 'JP', name: 'JP', file: 'nodegroup-JP.yaml', nodes: 2 },
    { kind: 'node_group', key: 'US', name: 'US', file: 'nodegroup-US.yaml', nodes: 2 },
    { kind: 'combo', key: 'c1', name: '我的混合', file: 'combo-x.yaml', nodes: 2 },
];
const CANDIDATES = [
    { key: 'k1', name: '美国 01', node_type: 'trojan', server: 'u1', port: 443 },
    { key: 'k2', name: '美国 02', node_type: 'vless', server: 'u2', port: 443 },
];

/** 后端:US 的 AI 服务挑了 k1,建了 Netflix(放了 k2、1 个不在了);JP 什么都没挑。 */
function viewFor(target) {
    const us = target.kind === 'node_group' && target.group === 'US';
    const groups = BIG.map((name) => ({ name, picked: us && name === 'AI 服务' ? ['k1'] : [], missing: 0 }));
    if (us) groups.splice(BIG.indexOf('流媒体') + 1, 0, { name: 'Netflix', parent: '流媒体', picked: ['k2'], missing: 1 });
    return { groups, services: SERVICES, candidates: CANDIDATES };
}

const backend = async (cmd, args) => {
    if (cmd === COMMANDS.NODES.GROUP_RULES_TARGETS) return TARGETS;
    if (cmd === COMMANDS.NODES.GROUP_MEMBERS_GET) return viewFor(args.target);
    if (cmd === COMMANDS.NODES.GROUP_MEMBERS_SAVE) return { changed: ['nodegroup-US.yaml'] };
    return null;
};

const q = (sel) => document.querySelector(sel);
const qa = (sel) => [...document.querySelectorAll(sel)];
const groupsShown = () => qa('[data-gr-group]').map((n) => n.dataset.grGroup);
/** 编辑一个分组:点它那一行(大分组也一样)。 */
const select = (name) => q(`[data-gr-edit="${name}"]`).click();
const box = (key) => q(`[data-gr-key="${key}"]`);
const saveArgs = () => invoke.mock.calls.filter(([c]) => c === COMMANDS.NODES.GROUP_MEMBERS_SAVE).at(-1)?.[1];
const picked = (name) => qa(`[data-gr-picked="${name}"] .truncate`).map((n) => n.textContent);

async function openPage() {
    document.body.innerHTML = '<button data-nav="rules"></button><div data-page="rules"></div>';
    q('[data-nav="rules"]').addEventListener('click', () => { void page.renderGroupRulesPage(); });
    await page.renderGroupRulesPage();
    await vi.waitFor(() => expect(q('[data-gr-right]')).not.toBeNull());
}

describe('分组规则页', () => {
    beforeEach(() => {
        setLanguage('zh');
        invoke.mockReset();
        invoke.mockImplementation(backend);
        notify.mockReset();
        regenerated.mockReset();
        open.mockClear();
        pickServices = [];
        dialogAnswer = 'confirm';
        duringDialog = null;
        page.__test.S.current = '';
        page.__test.S.view = null;
        page.__test.S.selected = '';
        page.__test.S.pending = null;
        page.__test.S.query = '';
        page.__test.S.expanded.clear();
        page.__test.S.country = 'all';
        page.__test.S.renderedFor = '';
    });

    it('⭐ 默认选当前在用的那一份;右栏 = 9 个大分组 + 展开的那个大分组的子分组(挂在大分组后面);没有规则界面、没有「+ 添加服务」行', async () => {
        await openPage();
        expect(page.__test.S.current).toBe('node_group:US');
        // 一进来编辑 AI 服务 ⇒ 只有它展开;流媒体的 Netflix 收着
        expect(groupsShown()).toEqual(BIG);
        select('流媒体');
        expect(groupsShown()).toEqual([...BIG.slice(0, 2), 'Netflix', ...BIG.slice(2)]);
        expect(q('[data-gr-group="Netflix"]').className).toContain('ml-4');
        for (const hidden of ['国内直连', '广告拦截', '节点选择', '自动选择']) expect(groupsShown()).not.toContain(hidden);
        const text = q('[data-page="rules"]').textContent;
        expect(text).not.toMatch(/方案|测一测|源码|添加服务|有未保存的修改/);
        expect(q('h2.page-title').textContent).toBe('分组规则');
        // 失效节点的写法 + 悬停说明
        const missing = [...q('[data-gr-group="Netflix"]').querySelectorAll('span')].find((n) => n.textContent === '1 个节点已失效');
        expect(missing?.getAttribute('title')).toBe('保存时保留，节点恢复后自动生效');
        // 有服务的大分组(行上有「添加服务」图标按钮)= 后端服务表里有它的大分组;Telegram / Apple / 其他流量没有
        expect(qa('[data-gr-add-service]').every((b) => b.tagName === 'BUTTON' && b.getAttribute('title') === '添加服务')).toBe(true)
        expect(qa('[data-gr-add-service]').map((b) => b.dataset.grAddService).sort())
            .toEqual(['AI 服务', 'Google', 'Microsoft', '支付金融', '流媒体', '游戏平台'].sort());
        // 「内置规则」+ 悬停说明
        expect(q('[data-gr-rules-fixed]').textContent).toBe('内置规则');
        expect(q('[data-gr-rules-fixed]').getAttribute('title')).toBe('分流规则为内置规则，随版本更新');
    });

    it('⭐ 顶栏右侧「X节点选择 · 状态词」;大分组状态词 = 全部节点 / 已选 N 个节点(纯文字);子分组没放节点 = 沿用大分组', async () => {
        await openPage();
        expect(q('[data-gr-word="AI 服务"]').textContent).toBe('已选 1 个节点');
        expect(q('[data-gr-word="流媒体"]').textContent).toBe('全部节点');
        expect(q('[data-gr-word="流媒体"]').tagName).toBe('SPAN');
        select('AI 服务');
        expect(q('[data-gr-pick-title]').textContent).toContain('AI 服务节点选择');
        expect(q('[data-gr-status]').textContent).toBe('已选 1 个节点');
        page.__test.addService('Claude');
        expect(q('[data-gr-status]').textContent).toBe('未选择节点 · 沿用「AI 服务」');
        // 勾一个 ⇒ 状态词当场跟着变(不重画左栏)
        box('k2').checked = true;
        box('k2').dispatchEvent(new Event('change'));
        expect(q('[data-gr-status]').textContent).toBe('已选 1 个节点');
    });

    // ⭐ 「默认收起,正在编辑的那个自动展开」:只有正在编辑的那一个展开,
    // 没在编辑的(子分组、大分组)都收起。⛔ 回写对照:恢复「展开过的一直开着」⇒ 选 AI 服务后 Netflix 仍列着节点,变红。
    it('⭐ 正在编辑的那个展开、其余收起;再点 ⇒ 收起;没有服务的大分组同样', async () => {
        await openPage();
        // 一进来就选中 AI 服务 ⇒ 它自动展开(§4 d:以前首次进入选中了却不展开);别的收起
        expect(page.__test.S.selected).toBe('AI 服务');
        expect(picked('AI 服务')).toEqual(['美国 01']);
        expect(picked('Netflix')).toEqual([]);
        expect(q('[data-gr-group="AI 服务"] .gr-row').className).toContain('gr-row--selected');
        // 再点正在编辑的 ⇒ 收起;再点 ⇒ 展开
        select('AI 服务');
        expect(picked('AI 服务')).toEqual([]);
        select('AI 服务');
        expect(picked('AI 服务')).toEqual(['美国 01']);
        // 换去编辑子分组(先展开它的大分组)⇒ 它展开,AI 服务收起
        select('流媒体');
        select('Netflix');
        expect(picked('Netflix')).toEqual(['美国 02']);
        expect(picked('AI 服务')).toEqual([]);
        // 换回来 ⇒ 没在编辑的子分组收起
        select('AI 服务');
        expect(picked('AI 服务')).toEqual(['美国 01']);
        expect(picked('Netflix')).toEqual([]);
        // 没有服务的大分组:点行 = 编辑
        q('[data-gr-group="Telegram"] .gr-row').click();
        expect(page.__test.S.selected).toBe('Telegram');
        expect(open).not.toHaveBeenCalled();
    });

    // ⭐ 勾节点时右栏不再滚回顶部,正在编辑的子分组留在原处。
    // ⛔ 回写对照:`changed()` 换回直接 replaceWith(不记滚动)⇒ 第一条断言变红。
    it('⭐ 勾选 / 全选 / 移除已选节点都不让右栏滚回顶部;整页重画(选分组)也保留滚动', async () => {
        await openPage();
        select('流媒体');
        select('Netflix');
        const list = () => q('[data-gr-list]');
        list().scrollTop = 137;
        box('k1').checked = true;
        box('k1').dispatchEvent(new Event('change'));
        expect(list().scrollTop).toBe(137);
        // 全选 / 反选 / 清空同理
        qa('button').find((b) => b.textContent === '清空').click();
        expect(list().scrollTop).toBe(137);
        // 选另一个分组(整页重画)⇒ 右栏、左栏都不归零
        q('[data-gr-left-list]').scrollTop = 42;
        list().scrollTop = 99;
        select('Telegram');
        expect(list().scrollTop).toBe(99);
        expect(q('[data-gr-left-list]').scrollTop).toBe(42);
    });

    it('⭐ 移除正在编辑的分组里的已选节点不整页重画;国家筛选换分组后照样保留', async () => {
        await openPage();
        expect(picked('AI 服务')).toEqual(['美国 01']);
        const leftList = q('[data-gr-left-list]');
        // 选「美国」国家筛选
        await vi.waitFor(() => expect(q('[data-country-filter="us"]')).not.toBeNull());
        q('[data-country-filter="us"]').click();
        expect(page.__test.S.country).toBe('us');
        // 点已选节点的 × ⇒ 节点移除、左栏那一格取消勾选,但左栏不是新画的(同一个元素)
        q('[data-gr-picked="AI 服务"] button').click();
        expect(picked('AI 服务')).toEqual([]);
        expect(q('[data-gr-left-list]')).toBe(leftList);
        expect(box('k1').checked).toBe(false);
        // 换个分组(整页重画)⇒ 国家筛选还是「美国」
        select('Telegram');
        expect(q('[data-country-filter="us"]').getAttribute('aria-pressed')).toBe('true');
    });

    it('⭐ 已选节点按左栏的先后列(不按勾选先后)', async () => {
        await openPage();
        page.__test.addService('Claude');
        box('k2').checked = true;
        box('k2').dispatchEvent(new Event('change'));
        box('k1').checked = true;
        box('k1').dispatchEvent(new Event('change'));
        expect(picked('Claude')).toEqual(['美国 01', '美国 02']);
    });

    // ⭐ 组合订阅的来源复杂 ⇒ 悬停显示来源(订阅显示名 / 「节点分组 · 分组名」,改过名的再加原名);
    // 节点分组照旧「服务器:端口 · 协议」。⛔ 回写对照:不看 `source` ⇒ 组合订阅那两条变红。
    it('⭐ 组合订阅的节点悬停显示来源;节点分组照旧显示服务器与协议', async () => {
        invoke.mockImplementation(async (cmd, args) => {
            if (cmd === COMMANDS.NODES.GROUP_MEMBERS_GET && args.target.kind === 'combo') {
                const v = viewFor(args.target);
                v.candidates = [
                    { ...CANDIDATES[0], source: { kind: 'profile', name: '机场 A' } },
                    { ...CANDIDATES[1], name: '美国 02 · US', source: { kind: 'library', name: 'US' }, original_name: '美国 02' },
                ];
                return v;
            }
            return backend(cmd, args);
        });
        await openPage();
        const tip = (key) => box(key)?.closest('label')?.querySelector('.np-name')?.getAttribute('title');
        await vi.waitFor(() => expect(tip('k1')).toBe('u1:443 · TROJAN'));
        await page.openGroupRules({ target: { kind: 'combo', id: 'c1' } });
        await vi.waitFor(() => expect(tip('k1')).toBe('来源：机场 A'));
        expect(tip('k2')).toBe('来源：节点分组 · US\n原名：美国 02');
    });

    it('⭐ 撤销后回到被撤掉的子分组所属的大分组;换目标不带走展开状态', async () => {
        await openPage();
        page.__test.addService('Disney+');
        expect(page.__test.S.selected).toBe('Disney+');
        q('[data-gr-undo]').click();
        await vi.waitFor(() => expect(page.__test.S.selected).toBe('流媒体'));
        expect(picked('流媒体')).toEqual([]);   // 流媒体没挑节点 ⇒ 没有可列的,但它是展开的那一个
        expect([...page.__test.S.expanded]).toEqual(['流媒体']);
        select('Netflix');
        await page.__test.switchTarget('node_group:JP');
        expect([...page.__test.S.expanded]).toEqual([page.__test.S.selected]);
    });

    it('子分组行可聚焦、回车选中;删除 × 是真按钮(不嵌在按钮里)', async () => {
        await openPage();
        select('流媒体');
        const row = q('[data-gr-group="Netflix"] .gr-row');
        expect(row.tagName).not.toBe('BUTTON');
        expect(row.tabIndex).toBe(0);
        const x = q('[data-gr-remove-sub="Netflix"]');
        expect(x.tagName).toBe('BUTTON');
        expect(x.closest('button')).toBe(x);
        row.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
        expect(page.__test.S.selected).toBe('Netflix');
    });

    it('⭐ 正在编辑的分组之后的分组沉到底部(只标它后面的第一个大分组);选中子分组按所属大分组;顺序不变', async () => {
        await openPage();
        const pushed = () => qa('[data-gr-push-rest]').map((n) => n.dataset.grGroup);
        const bigOrder = () => groupsShown().filter((n) => BIG.includes(n));
        // 一进来编辑 AI 服务(展开)
        expect(page.__test.S.selected).toBe('AI 服务');
        expect(pushed()).toEqual(['流媒体']);
        select('流媒体');
        select('Netflix');
        expect(page.__test.S.selected).toBe('Netflix');
        expect(pushed()).toEqual(['Telegram']);
        q('[data-gr-group="其他流量"] .gr-row').click();
        expect(page.__test.S.selected).toBe('其他流量');
        expect(pushed()).toEqual([]);
        expect(bigOrder()).toEqual(BIG);
        expect(q('[data-gr-push-rest]')).toBeNull();
        const css = readFileSync(join(dirname(fileURLToPath(import.meta.url)), '..', '..', 'styles.css'), 'utf8');
        expect(css).toMatch(/\.gr-push-rest\s*\{\s*margin-top:\s*auto;?\s*\}/);
    });

    // ⭐ 手风琴:点开大分组 ⇒ 列出子分组;再点 ⇒ 子分组收起、其后的分组顶上来(不再沉底);
    // 正在编辑它的子分组时点大分组 ⇒ 改编辑大分组、保持展开;界面不加标记(只有读屏用的 aria-expanded)。
    // ⛔ 回写对照:子分组恢复「一直列着」⇒ 第一段(收着时看不到 Netflix)变红;收起后仍沉底 ⇒ pushed 断言变红。
    it('⭐ 大分组手风琴:再点收起子分组、其后的分组顶上来;子分组选中时点大分组不收起', async () => {
        await openPage();
        const pushed = () => qa('[data-gr-push-rest]').map((n) => n.dataset.grGroup);
        const row = (name) => q(`[data-gr-group="${name}"] .gr-row`);
        // 流媒体建了 Netflix,但正在编辑 AI 服务 ⇒ 收着
        expect(groupsShown()).not.toContain('Netflix');
        expect(row('流媒体').getAttribute('aria-expanded')).toBe('false');
        expect(row('AI 服务').hasAttribute('aria-expanded')).toBe(false);   // 没建子分组的不带
        // 点开
        select('流媒体');
        expect(groupsShown().indexOf('Netflix')).toBe(groupsShown().indexOf('流媒体') + 1);
        expect(pushed()).toEqual(['Telegram']);
        expect(row('流媒体').getAttribute('aria-expanded')).toBe('true');
        // 再点 ⇒ 收起:子分组不列、不沉底,仍是正在编辑的分组
        select('流媒体');
        expect(page.__test.S.selected).toBe('流媒体');
        expect(groupsShown()).not.toContain('Netflix');
        expect(pushed()).toEqual([]);
        expect(row('流媒体').getAttribute('aria-expanded')).toBe('false');
        expect(row('流媒体').className).toContain('gr-row--selected');
        // 再点 ⇒ 又展开
        select('流媒体');
        expect(groupsShown()).toContain('Netflix');
        // 编辑子分组时点大分组 ⇒ 改编辑大分组、不收起
        select('Netflix');
        expect(page.__test.S.selected).toBe('Netflix');
        select('流媒体');
        expect(page.__test.S.selected).toBe('流媒体');
        expect(groupsShown()).toContain('Netflix');
        expect(pushed()).toEqual(['Telegram']);
        // 换去编辑别的大分组 ⇒ 流媒体收起
        select('Google');
        expect(groupsShown()).not.toContain('Netflix');
        expect(pushed()).toEqual(['Microsoft']);
        // 没有子分组的大分组再点同样收起(其后的分组顶上来)
        select('Google');
        expect(pushed()).toEqual([]);
    });

    it('⭐ 点有服务的大分组的行 ⇒「添加服务」弹窗:两列、按名称排、已添加的带描边与节点数;确定 ⇒ 增删进草稿、选中新增的第一个', async () => {
        await openPage();
        pickServices = ['Disney+', 'Netflix', 'Apple Music'];   // 加 Disney+、取消 Netflix(= 删)、加 Apple Music
        q('[data-gr-add-service="流媒体"]').click();
        await vi.waitFor(() => expect(open).toHaveBeenCalledTimes(1));
        const { opts, body } = lastDialog;
        expect(opts.title).toBe('添加服务 · 流媒体');
        expect(body.querySelector('.grid').className).toContain('grid-cols-2');
        const tags = [...body.querySelectorAll('[data-gr-svc]')];
        expect(tags.map((n) => n.dataset.grSvc)).toEqual(['Apple Music', 'Disney+', 'Netflix']);
        expect(opts.actions.map((a) => a.label)).toEqual(['取消', '确定']);
        await vi.waitFor(() => expect(groupsShown()).toContain('Disney+'));
        expect(groupsShown()).not.toContain('Netflix');
        expect(groupsShown().indexOf('Apple Music')).toBe(groupsShown().indexOf('流媒体') + 2);
        expect(page.__test.S.selected).toBe('Disney+');   // 新增的第一个 = 右栏里(服务清单顺序)排在最前的
        expect(page.__test.isDirty()).toBe(true);
        await page.__test.save();
        expect(saveArgs().members).toEqual({ 'AI 服务': ['k1'], 'Disney+': [], 'Apple Music': [] });
    });

    // ⭐ 「添加服务 · AI 服务」里海外服务在上、国内大模型在下,中间一条横线,两段各自按名称排;
    // 没有国内大模型的大分组(流媒体)不出横线。⛔ 回写对照:两段不分开 ⇒ 第一条(顺序)变红。
    it('⭐ AI 服务弹窗分两段、中间一条横线;没有国内大模型的弹窗不出横线', async () => {
        await openPage();
        dialogAnswer = 'cancel';
        q('[data-gr-add-service="AI 服务"]').click();
        await vi.waitFor(() => expect(open).toHaveBeenCalledTimes(1));
        const { body } = lastDialog;
        const tags = [...body.querySelectorAll('[data-gr-svc]')].map((n) => n.dataset.grSvc);
        expect(tags).toEqual(['Antigravity', 'Claude', 'OpenAI', 'DeepSeek', 'Kimi']);
        const divider = body.querySelector('[data-gr-svc-divider]');
        expect(divider).not.toBeNull();
        expect(divider.getAttribute('role')).toBe('separator');
        // 横线前面是海外那一段、后面是国内那一段
        const grids = [...body.querySelectorAll('.grid')];
        expect(grids).toHaveLength(2);
        expect(grids[0].nextElementSibling).toBe(divider);
        expect([...grids[1].querySelectorAll('[data-gr-svc]')].map((n) => n.dataset.grSvc)).toEqual(['DeepSeek', 'Kimi']);
        q('[data-gr-add-service="流媒体"]').click();
        await vi.waitFor(() => expect(open).toHaveBeenCalledTimes(2));
        expect(lastDialog.body.querySelector('[data-gr-svc-divider]')).toBeNull();
    });

    // ⭐ 国内大模型没放节点 ⇒ 子分组不生成、规则不出,照默认规则走 —— 状态词不能说「沿用 AI 服务」。
    it('⭐ 国内大模型子分组没放节点 ⇒「未选择节点 · 按默认规则」;海外服务照旧「沿用 AI 服务」', async () => {
        await openPage();
        page.__test.addService('Kimi');
        expect(q('[data-gr-status]').textContent).toBe('未选择节点 · 按默认规则');
        page.__test.addService('Claude');
        expect(q('[data-gr-status]').textContent).toBe('未选择节点 · 沿用「AI 服务」');
    });

    it('⭐ 判据 1:点有服务的大分组行(含状态词)⇒ 只选中、其后分组沉底,不开弹窗;再点 ⇒ 收起 / 展开', async () => {
        await openPage();
        select('AI 服务');
        q('[data-gr-group="流媒体"] .gr-row').click();
        expect(page.__test.S.selected).toBe('流媒体');
        expect(qa('[data-gr-push-rest]').map((n) => n.dataset.grGroup)).toEqual(['Telegram']);
        expect(q('[data-gr-group="流媒体"] .gr-row').className).toContain('gr-row--selected');
        q('[data-gr-word="流媒体"]').click();   // 点状态词 = 点行
        expect(page.__test.S.selected).toBe('流媒体');
        expect(page.__test.S.expanded.has('流媒体')).toBe(false);
        q('[data-gr-group="流媒体"] .gr-row').click();
        expect(page.__test.S.expanded.has('流媒体')).toBe(true);
        expect(open).not.toHaveBeenCalled();
    });

    it('⭐ 判据 2:点「添加服务」图标 ⇒ 弹窗标题「添加服务 · 流媒体」,选中与展开都不变(事件不冒泡到行)', async () => {
        await openPage();
        dialogAnswer = 'cancel';
        select('AI 服务');
        const before = { selected: page.__test.S.selected, expanded: [...page.__test.S.expanded] };
        q('[data-gr-add-service="流媒体"]').click();
        await vi.waitFor(() => expect(open).toHaveBeenCalledTimes(1));
        expect(lastDialog.opts.title).toBe('添加服务 · 流媒体');
        expect(page.__test.S.selected).toBe(before.selected);
        expect([...page.__test.S.expanded]).toEqual(before.expanded);
    });

    it('⭐ 判据 4:键盘 —— 行上 Enter 只选中、不开弹窗;图标上的按键不落到行上', async () => {
        await openPage();
        const row = q('[data-gr-group="流媒体"] .gr-row');
        row.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
        expect(page.__test.S.selected).toBe('流媒体');
        expect(open).not.toHaveBeenCalled();
        select('AI 服务');
        q('[data-gr-add-service="流媒体"]').dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
        expect(page.__test.S.selected).toBe('AI 服务');
    });

    it('⭐ 判据 5:弹窗关掉(取消 / ×,都返回 null)⇒ 预览撤掉、选中不变', async () => {
        await openPage();
        dialogAnswer = 'cancel';
        pickServices = ['Disney+'];
        select('Google');
        q('[data-gr-add-service="流媒体"]').click();
        await vi.waitFor(() => expect(open).toHaveBeenCalledTimes(1));
        await vi.waitFor(() => expect(page.__test.S.preview).toBeNull());
        expect(qa('[data-gr-preview]')).toHaveLength(0);
        expect(page.__test.S.selected).toBe('Google');
    });

    it('弹窗:已添加的带描边与节点数;取消 ⇒ 草稿不变', async () => {
        await openPage();
        dialogAnswer = 'cancel';
        pickServices = ['Disney+'];
        q('[data-gr-add-service="流媒体"]').click();
        await vi.waitFor(() => expect(open).toHaveBeenCalledTimes(1));
        const netflix = lastDialog.body.querySelector('[data-gr-svc="Netflix"]');
        expect(netflix.classList.contains('gr-svc--on')).toBe(true);
        expect(netflix.textContent).toBe('Netflix · 1');
        expect(lastDialog.body.querySelector('[data-gr-svc="Disney+"]').classList.contains('gr-svc--on')).toBe(true);   // 点过
        expect(page.__test.isDirty()).toBe(false);
        expect(groupsShown()).not.toContain('Disney+');
    });

    it('⭐ 弹窗里勾选 ⇒ 右栏立即出现预览行、取消描边 ⇒ 立即去掉;取消 ⇒ 整层丢弃、恢复原样', async () => {
        await openPage();
        dialogAnswer = 'cancel';
        pickServices = ['Disney+', 'Netflix'];   // 加 Disney+、取消已有的 Netflix
        let seen = null;
        duringDialog = () => {
            seen = { shown: groupsShown(), preview: qa('[data-gr-preview]').map((n) => n.dataset.grGroup) };
        };
        // 流媒体收着(正在编辑 AI 服务)也照样实时预览
        const before = groupsShown();
        expect(before).not.toContain('Netflix');
        q('[data-gr-add-service="流媒体"]').click();
        await vi.waitFor(() => expect(open).toHaveBeenCalledTimes(1));
        expect(seen.shown).toContain('Disney+');
        expect(seen.shown).not.toContain('Netflix');
        expect(seen.shown.indexOf('Disney+')).toBe(seen.shown.indexOf('流媒体') + 1);   // 挂在大分组下,按服务清单顺序
        expect(seen.preview).toEqual(['Disney+']);
        // 取消 ⇒ 右栏回到原样(流媒体照旧收着),草稿不变
        expect(groupsShown()).toEqual(before);
        select('流媒体');
        expect(groupsShown()).toContain('Netflix');
        expect(groupsShown()).not.toContain('Disney+');
        expect(qa('[data-gr-preview]')).toHaveLength(0);
        expect(page.__test.isDirty()).toBe(false);
    });

    it('弹窗确定 ⇒ 预览转正(不再是预览行),进入未保存状态', async () => {
        await openPage();
        pickServices = ['Disney+'];
        q('[data-gr-add-service="流媒体"]').click();
        await vi.waitFor(() => expect(groupsShown()).toContain('Disney+'));
        expect(qa('[data-gr-preview]')).toHaveLength(0);
        expect(page.__test.isDirty()).toBe(true);
        const css = readFileSync(join(SRC, 'styles.css'), 'utf8');
        expect(css).toMatch(/\.gr-row--preview\s*\{[^}]*border-style:\s*dashed/);
    });

    it('⭐ 页头是两个图标按钮(文字在悬停提示);没改动置灰、没有圆点;有改动 ⇒ 保存按钮带脉冲圆点、提示写明', async () => {
        await openPage();
        const save = () => q('[data-gr-save]');
        const undo = () => q('[data-gr-undo]');
        expect(save().textContent.trim()).toBe('');
        expect(save().getAttribute('title')).toBe('保存');
        expect(undo().getAttribute('title')).toBe('撤销修改');
        expect(save().disabled).toBe(true);
        expect(undo().disabled).toBe(true);
        expect(q('[data-gr-dirty]')).toBeNull();
        select('Google');
        box('k2').checked = true;
        box('k2').dispatchEvent(new Event('change'));
        expect(save().disabled).toBe(false);
        expect(save().getAttribute('title')).toBe('保存（有未保存的修改）');
        expect(save().querySelector('[data-gr-dirty]').className).toContain('svc-dot--pulse');
        expect(save().className).toContain('gr-save--dirty');
    });

    it('⭐ 搜索平时是放大镜、在目标下拉右侧;输入即筛;Esc 清空并收起', async () => {
        await openPage();
        select('Google');
        const search = q('#gr-search');
        expect(search.className).toBe('conn-search-input');
        expect(q('#gr-search-wrap').className).toContain('conn-search');
        expect(qa('[data-gr-key]')).toHaveLength(2);
        search.value = '02';
        search.dispatchEvent(new Event('input'));
        expect(qa('[data-gr-key]').map((n) => n.dataset.grKey)).toEqual(['k2']);
        search.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }));
        expect(search.value).toBe('');
        expect(qa('[data-gr-key]')).toHaveLength(2);
    });

    it('⭐ 选中一个分组 ⇒ 左栏的勾选就是它的节点;勾选只改它;保存提交:大分组没挑不提交、子分组空的也提交', async () => {
        await openPage();
        select('AI 服务');
        expect(box('k1').checked).toBe(true);
        expect(box('k2').checked).toBe(false);
        box('k2').checked = true;
        box('k2').dispatchEvent(new Event('change'));
        expect(page.__test.isDirty()).toBe(true);
        page.__test.addService('Claude');
        expect(groupsShown().indexOf('Claude')).toBe(groupsShown().indexOf('AI 服务') + 1);
        expect(page.__test.S.selected).toBe('Claude');
        q('[data-gr-save]').click();
        await vi.waitFor(() => expect(saveArgs()).toBeTruthy());
        const { target, members } = saveArgs();
        expect(target).toEqual({ kind: 'node_group', group: 'US' });
        expect(members).toEqual({ 'AI 服务': ['k1', 'k2'], Netflix: ['k2'], Claude: [] });
        await vi.waitFor(() => expect(regenerated).toHaveBeenCalledWith({ changed: ['nodegroup-US.yaml'] }));
    });

    it('删掉一个子分组 ⇒ 右栏没了它、保存不再提交它;选中的回到它的大分组', async () => {
        await openPage();
        select('流媒体');
        select('Netflix');
        q('[data-gr-remove-sub="Netflix"]').click();
        expect(groupsShown()).not.toContain('Netflix');
        expect(page.__test.S.selected).toBe('流媒体');
        await page.__test.save();
        expect(saveArgs().members).toEqual({ 'AI 服务': ['k1'] });
    });

    it('⭐ M6:从别的页跳过来 ⇒ 选好那一份与那个分组;有未保存的改动先问一句', async () => {
        await openPage();
        await page.openGroupRules({ target: { kind: 'combo', id: 'c1' }, group: '流媒体' });
        await vi.waitFor(() => expect(page.__test.S.current).toBe('combo:c1'));
        expect(page.__test.S.selected).toBe('流媒体');
        expect(page.__test.S.cat).toBe('combo');
        select('AI 服务');
        box('k1').checked = true;
        box('k1').dispatchEvent(new Event('change'));
        confirm.mockResolvedValueOnce(false);
        await page.openGroupRules({ target: { kind: 'node_group', group: 'JP' } });
        expect(page.__test.S.current).toBe('combo:c1');
    });

    it('没有节点分组也没有组合订阅 ⇒ 一句状态 + 「导入节点」「新建组合订阅」两个动作', async () => {
        invoke.mockImplementation(async (cmd, args) => (cmd === COMMANDS.NODES.GROUP_RULES_TARGETS ? [] : backend(cmd, args)));
        document.body.innerHTML = '<button data-nav="nodes"></button><div data-page="rules"></div>';
        await page.renderGroupRulesPage();
        await vi.waitFor(() => expect(q('[data-gr-go-import]')).not.toBeNull());
        expect(q('[data-page="rules"]').textContent).toContain('暂无节点分组或组合订阅');
        expect(q('[data-gr-go-import]').textContent).toBe('导入节点');
        expect(q('[data-gr-go-new-combo]').textContent).toBe('新建组合订阅');
        const nav = vi.fn();
        q('[data-nav="nodes"]').addEventListener('click', nav);
        q('[data-gr-go-import]').click();
        expect(nav).toHaveBeenCalledTimes(1);
    });

    it('membersPayload:大分组没挑 = 全部节点(不提交);服务子分组空的也提交(= 建了)', () => {
        const draft = new Map([['AI 服务', new Set()], ['流媒体', new Set(['k1'])], ['Netflix', new Set()]]);
        expect(page.membersPayload(draft, (g) => g === 'Netflix')).toEqual({ 流媒体: ['k1'], Netflix: [] });
    });

    it('⭐ 大分组只挑的节点暂时都不在 ⇒ 保存别的分组时它照样提交(空列表),旧勾选才不丢;点「移除失效节点」⇒ 不提交、并告诉后端', async () => {
        const draft = new Map([['AI 服务', new Set()], ['流媒体', new Set(['k1'])]]);
        const missing = (g) => (g === 'AI 服务' ? 1 : 0);
        expect(page.membersPayload(draft, () => false, missing)).toEqual({ 'AI 服务': [], 流媒体: ['k1'] });
        expect(page.membersPayload(draft, () => false, missing, new Set(['AI 服务']))).toEqual({ 流媒体: ['k1'] });
        invoke.mockImplementation(async (cmd, args) => {
            if (cmd === COMMANDS.NODES.GROUP_MEMBERS_GET) {
                const v = viewFor(args.target);
                v.groups = v.groups.map((g) => (g.name === 'Telegram' ? { ...g, missing: 1 } : g));
                return v;
            }
            return backend(cmd, args);
        });
        await openPage();
        select('Google');
        box('k2').checked = true;
        box('k2').dispatchEvent(new Event('change'));
        await page.__test.save();
        expect(saveArgs().members.Telegram).toEqual([]);
        expect(saveArgs().released).toEqual([]);
        q('[data-gr-release="Telegram"]').click();
        expect(page.__test.isDirty()).toBe(true);
        expect(q('[data-gr-group="Telegram"]').textContent).toContain('保存后将移除 1 个失效节点');
        await page.__test.save();
        expect(saveArgs().members.Telegram).toBeUndefined();
        expect(saveArgs().released).toEqual(['Telegram']);
    });
});

describe('分组规则页接线', () => {
    it('⭐ 方案相关的命令、页面与弹窗全删干净(D3 / M10);入口都改到这一页(M6)', () => {
        const files = [];
        const walk = (dir) => {
            for (const e of readdirSync(join(SRC, dir), { withFileTypes: true })) {
                const rel = `${dir}/${e.name}`;
                if (e.isDirectory()) { if (!['vendor', '_shared', 'assets', 'fonts', 'types'].includes(e.name)) walk(rel); }
                else if (e.name.endsWith('.js') && !e.name.endsWith('.test.js')) files.push(rel);
            }
        };
        walk('.');
        const offenders = files.filter((f) => /COMMANDS\.NODES\.SCHEME_|RULE_DATA_SEARCH|(?<![\w-])rules-page\.js|(?<![\w-])group-members\.js|openScheme\(|connection-quick-rules/.test(read(f)));
        expect(offenders).toEqual([]);
        const nodes = read('ui/settings/nodes.js');
        expect(nodes).toContain("m.openGroupRules({ target: { kind: 'node_group', group } })");
        expect(nodes).toContain("m.openGroupRules({ target: { kind: 'combo', id: combo.id } })");
        const proxies = read('ui/proxies.js');
        expect(proxies).toContain('COMMANDS.NODES.GROUP_RULES_TREE');
        expect(proxies).toContain('m.openGroupRules({ target, group: name })');
        expect(read('main.js')).toContain("import('./ui/rules/group-rules-page.js').then(m => m.renderGroupRulesPage?.())");
    });

    it('⭐ D14:设置页 AdGuard 一行 —— 开关走专门的命令(要重新生成全部),自动更新开关与间隔走设置', () => {
        const settings = read('ui/settings.js');
        expect(settings).toContain('COMMANDS.NODES.RULE_DATA_SET_ADGUARD, { enabled: next }');
        expect(settings).toContain('{ patch: { adguard_auto_update: next } }');
        expect(settings).toContain('{ patch: { adguard_update_interval_hours: hours } }');
        expect(settings).toContain("void listen('rule-data-changed'");
        const html = read('index.html');
        for (const id of ['setting-adguard-enabled', 'update-adguard-btn', 'setting-adguard-auto-update', 'adguard-interval-select', 'adguard-status-text']) {
            expect(html.split(`id="${id}"`).length - 1, id).toBe(1);
        }
        expect(html).not.toContain('adguard-open-rules-btn');
    });

    it('⭐ M8:页面里不写 HTML 里的事件处理(CSP `script-src \'self\'` 下一律不执行)', () => {
        const files = ['index.html'];
        const walk = (dir) => {
            for (const e of readdirSync(join(SRC, dir), { withFileTypes: true })) {
                const rel = `${dir}/${e.name}`;
                if (e.isDirectory()) { if (!['vendor', '_shared', 'assets', 'fonts'].includes(e.name)) walk(rel); }
                else if (e.name.endsWith('.js') && !e.name.endsWith('.test.js')) files.push(rel);
            }
        };
        walk('.');
        const inline = files.filter((f) => /<[a-z][^>]*\son(error|load|click|change|input)\s*=\s*["']/i.test(read(f)));
        expect(inline).toEqual([]);
        expect(read('main.js')).toContain('installImageFallbacks();');
    });
});
