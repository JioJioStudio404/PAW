/**
 * 连接断开后,详情面板不许每 2 秒抛一次 TypeError,也不许再留着「关闭此连接」。
 *
 * 连接消失时轮询先删掉它的累加器,再照常调 `refreshDetailPanel(id, 'active')`;旧代码判空只包住了
 * 四个数值,紧接着的时长那一行照读 `acc.seenAt`。异常被 fetch 的 catch 吞进 console(打包版看不到),
 * 用户只见时长停走 —— 而「关闭此连接」还能点,会给已归档的连接再归档一条零流量记录。
 */
import { beforeEach, describe, expect, it } from 'vitest';
import { refreshDetailPanel } from './connections.js';

describe('connection detail panel after the connection ends', () => {
    beforeEach(() => {
        document.body.innerHTML = `
            <span id="detail-dl-speed">1 KB/s</span><span id="detail-dl-total">1 KB</span>
            <span id="detail-ul-speed">1 KB/s</span><span id="detail-ul-total">1 KB</span>
            <span id="detail-duration">5s</span>
            <button id="detail-close-btn">Close</button>`;
    });

    it('does not throw for a connection whose accumulator is gone', () => {
        expect(() => refreshDetailPanel('vanished-connection', 'active')).not.toThrow();
    });

    it('turns into the closed state: the close button is withdrawn, the values stay put', () => {
        refreshDetailPanel('vanished-connection', 'active');
        expect(document.getElementById('detail-close-btn')).toBeNull();
        expect(document.getElementById('detail-duration')?.textContent).toBe('5s');
    });
});
