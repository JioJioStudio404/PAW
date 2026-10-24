// @ts-check
/**
 * Mode selector logic - switch between Rule/Global/Direct modes.
 * Extracted from ui.js for modularity.
 */

// ⛔ 本模块**不得**再 import `closeAllConnections` / `requestProxySelection`
// / `resolveControlContext` —— 它们是「模式切换该怎么做」的能力,而那件事现在只有
// Rust 的 `run_mode_transition` 有权做。把能力拿掉,错误的写法就写不出来
// (最贵的一条教训:判据要落在**能力**上,不是名字上)。
import { showNotification } from './notifications.js';
import { withDetail } from '../utils/error-text.js';
import { translations, currentLang } from '../i18n.js';
import { Bus, Events } from './events.js';
import { appStore } from './state.js';
import { switchProxyMode } from './lifecycle.js';   // 唯一入口

/**
 * ⭐ **模式切换的坏结果该怎么说。**
 *
 * ⛔ 上一版三个入口都说「模式切换失败」—— 而模式**已经切成功了**,出问题的是出口。
 * 说「失败」会让用户再按一次,而再按一次什么都不会变。
 *
 * `receipt.readiness` 是 T3 为此加的字段(`ready` / `unobserved` / `unexpected_bypass`),
 * 而它此前**一处都没被读过** —— 我自己造的「零件在、没接上」。
 *
 * ⭐⭐ §35.1 W-1:改名 + 返回 `null`。
 *   · 原名 `describeModeDanger` 现在会说谎:它还要负责「切了但没能设定节点」
 *     (冷路径 `declined`),那不是 `danger`;
 *   · 返回 `null` 表示「没什么要警告的」⇒ 三个入口不再各自维护一个
 *     `receipt.danger || outcome === 'declined'` 的复合条件(那正是本轮在治的形状)。
 *
 * ⚠ 只在**模式确实切过去了**之后调用它。热路径「压根没切」由 `modeSwitched === false`
 * 提前拦掉,报的是「模式切换失败」—— 两者意思完全相反。
 *
 * @param {any} receipt
 * @param {Record<string, string>} t
 * @returns {string|null} 要警告的那句话;没什么可警告的就是 `null`
 */
export function describeModeSwitchWarning(receipt, t) {
    const detail = receipt?.reason ? `: ${receipt.reason}` : '';
    // ⭐ 冷路径:模式切了(冷重启就是为了应用它),但预写没落地 —— 与「出口不对」是两回事。
    if (receipt?.outcome === 'declined') {
        return `${t.modeSwitchedNotSettled || 'Switched, but no node could be selected'}${detail}`;
    }
    if (!receipt?.danger) return null;
    if (receipt?.readiness === 'unexpected_bypass') {
        return `${t.modeSwitchedNotProxied || 'Switched, but traffic is not going through a proxy'}${detail}`;
    }
    if (receipt?.readiness === 'unobserved') {
        return `${t.modeSwitchedUnverified || 'Switched, but the exit could not be verified'}${detail}`;
    }
    // 认不出来的取值 ⇒ 退回最保守的一句(不声称切换失败,也不声称一切正常)。
    return `${t.modeSwitchedUnverified || 'Switched, but the exit could not be verified'}${detail}`;
}

/**
 * ⭐⭐ **模式切换成功之后要做的全部事情 —— 只有这一份。**
 *
 * ⛔ 上一版是三个入口各写一份,而**没有一份是完整的**(§31.2 那张 8×3 的表里
 * 只有两行是全勾的):
 *   · 控制台 缺 `invalidateRuntimeReadModels` + `syncCoreConfig` + 托盘;
 *   · 托盘   缺 `renderProxies` + `MODE_CHANGED`;
 *   · 快捷键 缺 作废、`syncCoreConfig`、`renderProxies` —— 三样里缺了三样。
 *
 * 真机症状就是从这儿来的:控制台切完,仪表盘那行控制组停在旧模式的组
 * (`#current-node-group` 全仓**只有** `syncCoreConfig` 一个写入点)。
 *
 * ⭐ 与 §28.6 U5 恰好互为镜像:那次我发现「托盘缺了控制台有的」并补上了,
 * 却没有反过来看一眼「控制台缺了托盘有的」。收成一处之后,这个方向不存在了。
 *
 * ⚠ 顺序沿用 U5:**先作废,再重画** —— 反过来这一帧会先用旧值画一遍。
 * ⚠ 全部用动态 `import`:`tray.js` 已经反向 import 本模块,静态会成环。
 *
 * @param {string} mode 已经切成功的模式
 */
export async function afterModeSwitch(mode) {
    try {
        const { invalidateRuntimeReadModels } = await import('./lifecycle.js');
        invalidateRuntimeReadModels();
    } catch (_) {}
    updateModeUI(mode);
    try {
        const proxies = await import('./proxies.js');
        // 仪表盘三行(含控制组那一行)——**唯一**的写入点。
        await proxies.syncCoreConfig();
        // 代理页(分组头的模式相关状态)。
        proxies.renderProxies();
    } catch (_) {}
    // ⭐ §35.4 W-4:`syncCoreConfig` 会用 `/configs` 学到的 mode 再画一次模式条
    // (「唯一学习点」)。切换途中我们**知道**目标是哪个,
    // 所以让显式的那个赢 —— 否则 `/configs` 慢一拍就会把滑块弹回旧档。
    updateModeUI(mode);
    try {
        const tray = await import('./tray.js');
        await tray.updateTrayStatus();
        tray.updateTrayMenu().catch(() => {});
    } catch (_) {}
    Bus.emit(Events.MODE_CHANGED, mode);
}

export function initModeSelector() {
    const buttons = document.querySelectorAll('[data-mode]');
    buttons.forEach((btn) => {
        /** @type {HTMLElement} */ (btn).onclick = () => selectMode(/** @type {string} */ (btn.getAttribute('data-mode')));
    });
}

/**
 * 切换出站模式 —— 控制台三个模式按钮与「规则与分组」页的「切换到规则模式」(一期)共用这一份。
 * 正在做别的网络操作时什么都不做。
 * @param {string} mode
 */
export async function selectMode(mode) {
    const container = document.getElementById('mode-selector-container');
    if (appStore.get('isNetworkUpdating')) return;

    /** @type {Record<string, string>} */
    const t = /** @type {Record<string, string>} */ (/** @type {any} */ (translations)[currentLang]);

    appStore.set('isNetworkUpdating', true);
    if (container) container.classList.add('opacity-50', 'cursor-not-allowed');

    try {
        // ⭐⭐⭐ 整段「捕获 → 持久化 → 提交意图 → 清连接 → 继承」
        // 已经搬进 Rust 的**唯一执行者** `run_mode_transition`,三个入口共用。
        //
        // 旧写法在这里做了三件错事,而且**每一件在另外两个入口里都以不同的方式缺席**:
        //   ① 继承在应用**之后**才做,因此必须重读运行时 —— 而 `resolveControlContext`
        //      读的是缓存,热路径不再作废缓存 ⇒ 读到 7 秒内的旧 mode
        //      ⇒ 算出**旧模式**的治理组 ⇒ 继承写进旧组,`GLOBAL` 从头到尾没人写
        //      ⇒ 切全局 = 全量直连。**这就是本次发布阻断。**
        //   ② `closeAllConnections()` 在继承**之前**,此刻 GLOBAL 还是 DIRECT
        //      ⇒ 这一刀会推着所有应用立刻经直连重连。
        //   ③ 继承失败时模式已经切过去了,只能事后补偿回滚 —— 又一次断流。
        //
        // 新顺序:**在旧模式仍生效时先预写新治理组**,写成功才应用模式,清理放到最后。
        // 于是 ① 不需要读任何缓存(此刻的运行时就是要写的那个),
        // ② 没有直连窗口,③ 写失败时模式还没变,直接取消即可。
        const receipt = await switchProxyMode(mode);

        // ⭐ §19 第 ⑦ 条:**按 outcome 单一分支报结果。**
        // 上一版先按 `danger` 报错、紧接着又无条件报 `configSuccess` ——
        // 用户同时看到「失败」与「成功」,那比只报一条错更糟:它让人以为错的那条不算数。
        const outcome = receipt?.outcome;
        if (outcome === 'superseded') {
            // 更新的一次点击已经在路上,由它来更新界面。这一次什么都不说。
            appStore.set('isNetworkUpdating', false);
            if (container) container.classList.remove('opacity-50', 'cursor-not-allowed');
            return;
        }
        // ⭐⭐ §35.1 W-1:判据是 `modeSwitched`,**不是 outcome 的名字**。
        //
        // ⛔ 上一版按 `outcome === 'declined_no_compatible_member'` 分支,而同一个
        // outcome 在冷路径上意味着**模式已经切了、只是没能设定节点**
        // (冷重启就是为了应用它)⇒ 界面与托盘一致地说「切换失败」,
        // 用户再按一次,什么都不会变(§34.2)。
        //
        // ⚠ 这一条**就是**「切换失败」,与下面那条完全相反:
        // 那一条是「切成功了但出口/节点不对」。两个分支的正文一度**字节相同**,
        // 于是一次按文本的替换命中了错的那个,方向恰好反了(§28.6 U6)。
        if (receipt?.modeSwitched === false) {
            showNotification(
                withDetail(t.modeSwitchFailed || 'Mode switch failed', receipt?.reason),
                'error',
            );
            appStore.set('isNetworkUpdating', false);
            if (container) container.classList.remove('opacity-50', 'cursor-not-allowed');
            return;
        }
        // ⛔ 这里**不再**有 `closeAllConnections()`:事务已经在选择就位之后做完了
        // (`receipt.cleanupPerformed` 是观测值)。前端再补一刀 = 二次断流。
        // ⭐ §32.2 V-2:切后动作**只有一份**,三个入口共用。
        await afterModeSwitch(mode);
        // ⭐ 警告文案只有一处判定(§35.1):`null` = 没什么可警告的。
        // 三个入口不再各自维护 `danger || outcome === 'declined'` 这个复合条件。
        const warning = describeModeSwitchWarning(receipt, t);
        if (warning) {
            // 模式**已经切成功了**,出问题的是出口或节点。说「切换失败」会让用户
            // 再按一次,而再按一次什么都不会变。它**取代**成功提示,不是叠加。
            showNotification(warning, 'error');
        } else {
            showNotification(t.configSuccess, 'success');
        }

        appStore.set('isNetworkUpdating', false);
        if (container) container.classList.remove('opacity-50', 'cursor-not-allowed');
    } catch (err) {
        // 以前把 err 直接 toString ⇒「Error: …」原样进日志,没有前缀
        showNotification(withDetail(t.modeSwitchFailed || 'Mode switch failed', err), 'error');
        appStore.set('isNetworkUpdating', false);
        if (container) container.classList.remove('opacity-50', 'cursor-not-allowed');
    }
}

/**
 * @param {string} mode
 */
export function updateModeUI(mode) {
    const buttons = document.querySelectorAll('[data-mode]');
    const slider = document.getElementById('mode-slider');
    const modes = ['rule', 'global', 'direct'];
    const idx = modes.indexOf(mode.toLowerCase());

    if (idx !== -1 && slider) {
        slider.style.transform = `translateX(${idx * 100}%)`;
        buttons.forEach((b, i) => {
            if (i === idx) {
                // Active segment: white knockout text over the blue accent slider.
                b.classList.add('text-white');
                b.classList.remove('text-[var(--text-secondary)]', 'text-[var(--text-primary)]', 'hover:text-[var(--text-primary)]');
            } else {
                b.classList.remove('text-white', 'text-[var(--text-primary)]');
                b.classList.add('text-[var(--text-secondary)]', 'hover:text-[var(--text-primary)]');
            }
        });
    }
}
