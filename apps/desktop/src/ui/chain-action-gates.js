// @ts-check
/**
 * 链式代理页三个动作按钮(启动 / 停止 / 清除)的**启用表** —— 全页唯一一处。
 *
 * 需求 F。在此之前只有「启动」有闸(缺端点时禁用),而
 * **「停止」「清除」任何时候都可点**,「启动」在链已经跑着的时候也照样可点。
 *
 * ⛔⛔ **不能简单地写成「链在跑才让停」。** 页面里有一条明确的旧约:
 *
 * > 停止/清除 are NEVER gated: `needs_reconcile` / `runtime_unknown` are exactly the
 * > states a user has to be able to escape from.
 *
 * 那条约束是对的 —— 把逃生口关掉会把用户**困死**在一个说不清的状态里。
 * 关键区分是本文件存在的全部理由:
 *
 * ```
 * 「确定没有东西可停」   ≠   「不知道有没有东西在跑」
 *   前者禁用是诚实的            后者禁用是把人关起来
 * ```
 *
 * ---
 *
 * # ⭐⭐⭐ **闸曾经挂在错的字段上**
 *
 * 原来这条判据写的是 `reported === 'disabled'` —— 拿 `status` 当「现在开着没有」。
 * **`status` 记的不是现在,是上一次应用动作的结局。** 两个字段回答两个不同的问题:
 *
 * | 字段 | 回答什么 | 生命周期 |
 * |:--|:--|:--|
 * | `status`  | 上一次**应用动作**的结局(成功 / 待定 / 目标组没了 / 回落) | **粘住** —— `settle_idempotent_disable` 明写「Preserve …recovery state」,任何「停止」都不清它 |
 * | `desired` | 盘上现在**有没有一条 `enabled` 的链** | 随 `chains` 派生 |
 *
 * 实测(真机 `proxy-chains.json`):`Juliett.yaml` = `status=needs_retarget` +
 * **`chains=0`** ⇒ 盘上一条链都没有、没有任何东西可停,而旧判据让「停止」一直亮着 ——
 * 并且因为 `status` 粘住,它会**永远**亮着且永远没用。
 *
 * ⭐⭐ **后端自己用的是对的那个** ——
 * `proxy_chain.rs` 的 `settle_idempotent_disable` 判「有没有东西可停」用的是
 * `state.desired` + `state.chains`,不是 `status`。
 * **本文件是那条后端判据的镜像,不是它的近似。**
 *
 * ⛔⛔ 逃生口**没有被收窄成「没有」,只是被划准了**:真正「说不准」的是
 * {@link UNCERTAIN} 那三个状态,`needs_retarget` 不在其中 ——
 * 它说的是「上次那个目标组没了」,**不是**「不知道现在有没有东西在跑」。
 *
 * @module ui/chain-action-gates
 */

/**
 * 后端**明确**说链是关着的那个状态名。
 * 与 `chainStatus.status` 的取值域对齐(契约)。
 */
export const REPORTED_OFF = 'disabled';

/**
 * ⛔⛔ **逃生口的完整定义** —— 后端处于这三个状态时,「现在有没有东西在跑」**说不准**,
 * 停止与清除一律留着,哪怕 `desired` 说盘上没有链。
 *
 * - `pending`        事务提交了,但没能对着内核验证(多半是核没起来)
 * - `needs_reconcile` durable 与运行时不一致
 * - `runtime_unknown` 读不到运行时
 *
 * ⭐ `needs_retarget` **不在这里**:它是一个关于**上一次**的判词,不是关于现在的。
 * 这正是之前修的那一条。
 */
export const UNCERTAIN = Object.freeze(['pending', 'needs_reconcile', 'runtime_unknown']);

/**
 * @typedef {object} ChainActionState
 * @property {boolean} connected      前端判定的「屏幕上这条链就是内核正在跑的那条」(改了端点就为假)
 * @property {boolean} [running]      链此刻真的在跑,不管草稿(缺省按 connected)
 * @property {string}  reported       后端报告的状态字符串(`chainStatus.status`)
 * @property {string}  [desired]      后端的权威字段 chainStatus.desired.state:
 *                                    'enabled' = 盘上有一条要生效的链(见文件头 N1)
 * @property {boolean} blocked        还缺必要条件(缺端点 / 模式不对 / 核没起来)
 * @property {boolean} hasAnyEndpoint 入口或出口至少选了一个
 * @property {boolean} failed         上一次动作报错了(用户需要能重试)
 */

/**
 * @param {ChainActionState} s
 * @returns {{start:boolean, stop:boolean, clear:boolean, stopIsPrimary:boolean,
 *   clearWillStop:boolean, clearBlockedByRunning:boolean}} 前三个 `true` = 可用。
 *   ⚠ 后三个**不是启用位**:`stopIsPrimary` 是视觉主次位,`clearWillStop` 是文案位,
 *   `clearBlockedByRunning` 是「为什么灰」位 —— 各自的理由见下方注释。
 *   ⛔ 加字段必须同步改这里:2026-08-11 加后两个时漏了,`pnpm typecheck` 当场三条红
 *   (而单元判据全绿 —— 类型面与行为面是两条独立的腿)。
 */
export function chainActionGates(s) {
    const reported = String(s?.reported || REPORTED_OFF);
    const connected = Boolean(s?.connected);
    // ⭐ 权威:盘上有没有一条 enabled 的链。镜像 `settle_idempotent_disable` 的 `state.desired`。
    const installed = s?.desired === 'enabled';
    // ⛔ 逃生口:这三个状态下「有没有东西在跑」说不准,不许判成「确定没有」。
    const uncertain = UNCERTAIN.includes(reported);
    // 「确定关着」三个条件都要满足,少一个就是「说不准」。
    const definitelyOff = !connected && !installed && !uncertain;
    // ⭐⭐⭐ **「确定在跑」是 `definitelyOff` 的对偶,不是它的补集。**
    //
    // 两者之间隔着一整档「说不准」(`pending` / `needs_reconcile` / `runtime_unknown`,
    // 以及上一次动作失败之后)。**这一点是本条判据的全部要害**:
    // 用 `!definitelyOff` 当「在跑」,会把那一整档也算进去 —— 而那一档恰恰是
    // 用户**停不掉、却必须能清掉**的处境,把清除关掉就是关掉逃生口。
    //
    // ⇒ 四个条件缺一不可,少任何一个都会误伤中间那一档。
    // ⚠ 写 `!s?.failed` 而不是 `!Boolean(s?.failed)`:`!` 本身就在布尔上下文里,
    //   多套一层 `Boolean()` 是 `no-extra-boolean-cast`(语义完全相同,`undefined` 两者都取真)。
    // ⭐⭐⭐ 「确定在跑」看的是**运行**,不是「屏幕与内核一致」。
    // ⛔ 原来用 `connected` ⇒ 链在跑时改一格端点,`connected` 变假 ⇒「清除」可点 ⇒ 清除又不切回
    //   原订阅 ⇒ 链档案被撤成空壳(C-H1 最常见的触发)。`start` 仍看 `connected`:改了端点要能重新启动。
    const running = s?.running ?? connected;
    const definitelyOn = running && installed && !uncertain && !s?.failed;

    // 缺条件不能启;**已经在跑也不能再启**(这是「启动以后……」那条的对偶)。
    // ⚠ `needs_*` / `runtime_unknown` 时 `connected` 为假 ⇒ 启动**保持可用**,那是重试路径。
    const start = !s?.blocked && !connected;
    // 确定没东西可停才禁用;其余一律留着 —— 包括说不清的那些状态。
    const stop = !definitelyOff || Boolean(s?.failed);

    return {
        start,
        stop,
        // 同上,外加「连端点都没选过」也没东西可清;
        // ⭐⭐⭐ 以及 **链确定在跑时不许清**(定案,理由见下)。
        //
        // # 为什么这道闸是对的,而「必须先停止」这个说法曾经被否掉过
        //
        // 上一轮的结论是「不加闸」,理由是「加了会在说不准的状态里把逃生口关掉」。
        // 那个理由**用错了补集**:它成立于 `!definitelyOff`,而这里用的是
        // `definitelyOn` —— 两者之间隔着一整档「说不准」,那一档**照常可清**。
        //
        // # 真正的理由:一个按钮不该有两种语义
        //
        // 不加闸时,「清除」在链跑着 = **停止 + 丢弃**,链停了 = **丢弃**。
        // ⭐ 而 2026-08-11 真机报的那个缺陷(链已停,弹窗却说「会先停止链」)
        //   **就是这个语义漂移的第一个产物** —— 当时只修了文案,没修「语义会变」。
        // 加上这道闸之后:停止 = 停止,清除 = 丢弃配置。**每个按钮只做一件事**,
        // 这一类缺陷从结构上不再产生。
        //
        // ⚠ 硬要求:灰掉必须**说明为什么**(`clearBlockedByRunning` → tooltip),
        //   只灰不解释是把人关在门外。
        clear: (!definitelyOff || s?.hasAnyEndpoint === true || Boolean(s?.failed))
            && !definitelyOn,
        // ⭐⭐ **视觉主次,不是启用位**:链跑起来之后「停止」是现在唯一的
        // 前进动作,而它当时长得像三个按钮里最不起眼的一个 —— 反倒是**破坏性**的「清除」
        // 最响。主次跟着**闸**走,不另立一个 `connected` 判据:
        //   · 另立判据 = 第二份真相,两处迟早分家(本仓最贵的一类缺陷);
        //   · 跟着闸走则每一种状态都自动正确 —— 包括 `needs_*` / `runtime_unknown` 这些
        //     「说不准」的格子,那里「启动」是重试路径 ⇒ 它才是主动作 ⇒ 停止不抢主位。
        stopIsPrimary: !start && stop,
        // ⭐⭐⭐ **文案位,不是启用位**(第二问)。
        //
        // 「清除」的确认框原本写死一句「**会先停止链**,再丢弃入口、出口与已保存的凭据」。
        // 而链**已经停了**的时候那句话与事实不符 —— 截图报的就是它:
        // 徽标写着「未应用」、「停止」是灰的,弹窗却说要去停止它。
        //
        // ⭐ 修法与 `stopIsPrimary` **同一条原则**:跟着闸走,**不另立一个 `connected` 判据**。
        //   另立 = 第二份真相,两处迟早分家(本仓最贵的一类缺陷);
        //   跟着 `definitelyOff` 走则每一种状态都自动正确 —— 包括 `needs_*` /
        //   `runtime_unknown` 这些「说不准」的格子:那里**确实**可能有东西在跑,
        //   所以文案该说「会先停止」,而这正是 `!definitelyOff` 给出的答案。
        clearWillStop: !definitelyOff,
        // ⭐ **「为什么灰」也是判据的一部分。** `clear` 变假有两个完全不同的原因:
        //   ① 压根没东西可清(确定关着 + 一个端点都没选过);
        //   ② 链正在跑 —— 用户**有**东西可清,只是要先停。
        // 两者给用户的下一步动作不同,所以必须可区分;UI 据此挂 tooltip。
        clearBlockedByRunning: definitelyOn,
    };
}
