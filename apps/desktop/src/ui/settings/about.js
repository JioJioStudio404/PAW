// @ts-check
/**
 * 系统设置「关于」子标签 —— 纯文字五项:一句话描述、项目功能、支持的协议、支持的终端、使用的内核。
 *
 * 静态的几项在 index.html 里走 `data-i18n`(切语言由 applyTranslations 更新)。这里只填两处会变的:
 *  - 支持的协议 = 随包内核的节点类型表(后端 `app_about_info`,表由内核源码生成)。
 *    **本文件不写任何协议名**(about.test.js 守着):前端另写一份清单,迟早像 README 那样与实际能力脱节。
 *  - 内核版本 = `get_core_version`,与「核心与更新」子标签同源。
 * 面板里没有按钮、开关,也没有任何改状态的调用。
 */

import { COMMANDS } from '@jiojiopaw/shared';
import { invoke } from '../../api.js';
import { translations } from '../../i18n.js';
import { appStore } from '../state.js';
import { Bus, Events } from '../events.js';

/**
 * @param {{ protocolsEl: HTMLElement | null, coreEl: HTMLElement | null }} els
 * @returns {{ load: () => Promise<void>, paint: () => void }}
 */
export function initAboutPanel({ protocolsEl, coreEl }) {
    /** @type {string[]} */
    let protocols = [];
    let version = '';

    const paint = () => {
        const all = /** @type {any} */ (translations);
        const t = all[appStore.get('currentLang')] || all.en;
        if (protocolsEl) protocolsEl.textContent = protocols.join(t.aboutListSeparator || ', ');
        if (coreEl) {
            coreEl.textContent = (t.aboutCore || 'Mihomo (Clash Meta) {version}')
                .split('{version}')
                .join(version)
                .trim();
        }
    };
    appStore.subscribe('currentLang', paint);

    // ⭐ 以前每点一次「关于」都起一次 `mihomo -v`(无缓存、无在途合并)。现在取到一次就缓存,
    //   内核重启(含更新内核后的重启)时作废;同一时刻只有一个在途请求。取失败不缓存,下次再试。
    let fresh = false;
    /** @type {Promise<void> | null} */
    let inflight = null;
    Bus.on(Events.CORE_RESTARTED, () => { fresh = false; });

    const load = async () => {
        if (fresh) {
            paint();
            return;
        }
        if (inflight) return inflight;
        inflight = (async () => {
            const [info, v] = await Promise.all([
                invoke(COMMANDS.APP_ABOUT_INFO).catch(() => null),
                invoke(COMMANDS.GET_CORE_VERSION).catch(() => ''),
            ]);
            const list = /** @type {any} */ (info)?.protocols;
            protocols = Array.isArray(list) ? list.map(String) : [];
            version = typeof v === 'string' ? v : '';
            fresh = protocols.length > 0 && version !== '';
            paint();
        })();
        try {
            await inflight;
        } finally {
            inflight = null;
        }
    };

    return { load, paint };
}
