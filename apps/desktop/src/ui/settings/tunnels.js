// @ts-check
/**
 * Tunnel management submodule for settings.
 *
 * Handles rendering the tunnel list, adding new tunnels via modal,
 * and deleting existing tunnels.
 *
 * @module ui/settings/tunnels
 */

import { appStore } from '../state.js';
import { showNotification } from '../notifications.js';
import * as dialog from '../overlay/dialog.js';
import { SVG_ICONS } from '../icons.js';
import { translations } from '../../i18n.js';

/**
 * Validate an address string (IPv4:port, [IPv6]:port, hostname:port).
 * @param {string} addr
 * @returns {boolean}
 */
function isValidAddress(addr) {
    // IPv6 with port: [ipv6]:port
    const ipv6Match = addr.match(/^\[([0-9a-fA-F:]+)\]:(\d+)$/);
    if (ipv6Match) {
        const port = parseInt(ipv6Match[2], 10);
        const ipv6 = ipv6Match[1];
        const isValid = ipv6.split(':').every(seg => seg.length <= 4 && /^[0-9a-fA-F]*$/.test(seg));
        return isValid && port > 0 && port <= 65535;
    }
    // IPv4 with port
    const ipv4Match = addr.match(/^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3}):(\d+)$/);
    if (ipv4Match) {
        const octets = [ipv4Match[1], ipv4Match[2], ipv4Match[3], ipv4Match[4]];
        const validOctets = octets.every(o => {
            const num = parseInt(o, 10);
            return num >= 0 && num <= 255;
        });
        const port = parseInt(ipv4Match[5], 10);
        return validOctets && port > 0 && port <= 65535;
    }
    // Hostname with port
    const hostMatch = addr.match(/^([a-zA-Z0-9][-a-zA-Z0-9.]*):(\d+)$/);
    if (hostMatch) {
        const port = parseInt(hostMatch[2], 10);
        return port > 0 && port <= 65535;
    }
    return false;
}

/**
 * ⭐ mihomo 的 `tunnels` 有两种写法 —— 对象(`{ network: [tcp, udp], address, target, proxy }`)与
 * 一行字符串(`tcp/udp,127.0.0.1:6553,114.114.114.114:53,proxy`)。以前只认对象:遇到字符串时
 * `tunnel.network.join` 抛错,列表只画到那一条为止。这里只做**显示用**的归一,保存时原样写回(不改用户的写法)。
 * @param {unknown} entry
 * @returns {{ network: string, address: string, target: string, proxy: string }}
 */
export function describeTunnel(entry) {
    if (typeof entry === 'string') {
        const [network = '', address = '', target = '', proxy = ''] = entry.split(',').map((part) => part.trim());
        return { network: network.split('/').filter(Boolean).join(', '), address, target, proxy };
    }
    const obj = /** @type {any} */ (entry && typeof entry === 'object' ? entry : {});
    const network = Array.isArray(obj.network) ? obj.network.join(', ') : String(obj.network ?? '');
    return {
        network,
        address: String(obj.address ?? ''),
        target: String(obj.target ?? ''),
        proxy: obj.proxy == null ? '' : String(obj.proxy),
    };
}

/**
 * Initialize tunnel management controls.
 *
 * @param {object} opts
 * @param {HTMLElement|null} opts.addTunnelBtn - The "Add Tunnel" button.
 * @param {HTMLElement|null} [opts.tunnelsCount] - Optional compact rules count display.
 * @param {HTMLElement|null} opts.tunnelsList - The tunnel list container.
 * @param {HTMLElement|null} opts.tunnelsEmpty - The empty state element.
 * @param {any[]} opts.initialTunnels - The initial tunnel list from core config.
 * @param {(patch: Record<string, any>) => Promise<boolean>} opts.saveConfigToCore - Callback to save config patch to core.
 */
export function initTunnelSettings({
    addTunnelBtn,
    tunnelsCount,
    tunnelsList,
    tunnelsEmpty,
    initialTunnels,
    saveConfigToCore,
}) {
    /** @type {any[]} */
    let currentTunnels = initialTunnels;
    /** 删除正在保存时,其它删除按钮不响应(以前连点会按过期的下标删掉另一条)。 */
    let deleting = false;

    function updateCount() {
        if (tunnelsCount) tunnelsCount.textContent = String(Array.isArray(currentTunnels) ? currentTunnels.length : 0);
    }

    function renderTunnels() {
        updateCount();
        if (!tunnelsList) return;

        if (!currentTunnels || currentTunnels.length === 0) {
            tunnelsList.innerHTML = '';
            if (tunnelsEmpty) tunnelsList.appendChild(tunnelsEmpty);
            if (tunnelsEmpty) tunnelsEmpty.style.display = 'block';
            return;
        }

        if (tunnelsEmpty) tunnelsEmpty.style.display = 'none';
        tunnelsList.innerHTML = '';

        currentTunnels.forEach((tunnel) => {
            const view = describeTunnel(tunnel);
            const item = document.createElement('div');
            item.className = 'flex items-center justify-between bg-[var(--jiojiopaw-bg-input)] border border-[var(--jiojiopaw-border-subtle)] rounded-lg p-3 hover:border-[var(--jiojiopaw-border-strong)] transition-[border-color]';

            const info = document.createElement('div');
            info.className = 'flex flex-col gap-1';

            const topRow = document.createElement('div');
            topRow.className = 'flex items-center gap-2';

            const protocolBadge = document.createElement('span');
            protocolBadge.className = 'type-badge text-[var(--text-secondary)]';
            protocolBadge.textContent = view.network;

            const target = document.createElement('span');
            target.className = 'text-xs font-normal text-[var(--text-primary)]';
            target.textContent = view.target;

            topRow.appendChild(protocolBadge);
            topRow.appendChild(target);

            const listenEl = document.createElement('span');
            listenEl.className = 'text-2xs text-[var(--text-muted)] font-mono';
            /** @type {any} */
            const t = /** @type {any} */ (translations)[appStore.get('currentLang')];
            listenEl.textContent = `${t.listen || 'Listen'}: ${view.address}${view.proxy ? ` · ${view.proxy}` : ''}`;

            info.appendChild(topRow);
            info.appendChild(listenEl);

            const delBtn = document.createElement('button');
            delBtn.className = 'btn-delete-icon';
            // eslint-disable-next-line no-unsanitized/property -- static SVG constant
            delBtn.innerHTML = SVG_ICONS.trash;
            delBtn.onclick = async () => {
                if (deleting) return;
                // 按条目本身定位,不用渲染时的下标(保存期间列表可能已变)。
                const index = currentTunnels.indexOf(tunnel);
                if (index < 0) return;
                deleting = true;
                delBtn.disabled = true;
                try {
                    currentTunnels.splice(index, 1);
                    const ok = await saveConfigToCore({ tunnels: currentTunnels });
                    if (!ok) { currentTunnels.splice(index, 0, tunnel); return; }
                    renderTunnels();
                } finally {
                    deleting = false;
                    delBtn.disabled = false;
                }
            };

            item.appendChild(info);
            item.appendChild(delBtn);
            tunnelsList.appendChild(item);
        });
    }

    addTunnelBtn?.addEventListener('click', async () => {
        /** @type {any} */
        const t = /** @type {any} */ (translations)[appStore.get('currentLang')];
        const cancelText = t.cancel || 'Cancel';
        const confirmText = t.confirm || 'Confirm';
        // P2:直迁 dialog.open —— DOM 构建 3 输入 + footer actions;确认动作内做校验/保存,成功才 close。
        /** @type {HTMLInputElement|null} */ let protocolInput = null;
        /** @type {HTMLInputElement|null} */ let addressInput = null;
        /** @type {HTMLInputElement|null} */ let targetInput = null;
        /** @type {HTMLElement|null} 校验错误内联行(.dialog-field-error) */ let tunnelErrorEl = null;
        const setTunnelError = (/** @type {string} */ message) => {
            if (!tunnelErrorEl) return;
            tunnelErrorEl.textContent = message;
            tunnelErrorEl.hidden = !message;
        };
        await dialog.open({
            title: t.addPortForwarding || 'Add Port Forwarding',
            trackChanges: true, // 有「保存」的表单 —— 改了之后点外面 / Esc 不关
            size: 'md',
            body: (bodyEl) => {
                bodyEl.classList.add('space-y-4');
                /** @param {string} labelText @param {string} ph @param {string} [val] @returns {HTMLInputElement} */
                const mk = (labelText, ph, val = '') => {
                    const wrap = document.createElement('div');
                    const label = document.createElement('label');
                    label.className = 'block text-2xs text-[var(--text-muted)] mb-1.5';
                    label.textContent = labelText;
                    const input = document.createElement('input');
                    input.type = 'text';
                    input.placeholder = ph;
                    input.value = val;
                    input.className = 'input-mono';
                    wrap.append(label, input);
                    bodyEl.appendChild(wrap);
                    return input;
                };
                protocolInput = mk(t.tunnelProtocol || 'Protocol', 'tcp, udp, or tcp,udp', 'tcp,udp');
                addressInput = mk(t.tunnelNetwork || 'Listen Network', 'e.g., 127.0.0.1:6553');
                targetInput = mk(t.tunnelTarget || 'Target Address', 'e.g., 8.8.8.8:53');
                tunnelErrorEl = document.createElement('div');
                tunnelErrorEl.className = 'dialog-field-error';
                tunnelErrorEl.setAttribute('aria-live', 'polite');
                tunnelErrorEl.hidden = true;
                bodyEl.appendChild(tunnelErrorEl);
                [protocolInput, addressInput, targetInput].forEach((el) => el?.addEventListener('input', () => setTunnelError('')));
            },
            actions: [
                { label: cancelText, variant: 'ghost', value: null },
                {
                    label: confirmText, variant: 'primary', closeOnClick: false,
                    onClick: async (ctx, btn) => {
                        if (btn.disabled) return;
                        btn.disabled = true;

                        const protocolStr = protocolInput?.value?.trim() || '';
                        const address = addressInput?.value?.trim() || '';
                        const target = targetInput?.value?.trim() || '';

                        // 校验(内联 .dialog-field-error,聚焦问题字段,保持弹窗打开)。
                        if (!protocolStr || !address || !target) {
                            setTunnelError(t.valueEmpty || 'Value cannot be empty');
                            (!protocolStr ? protocolInput : !address ? addressInput : targetInput)?.focus();
                            btn.disabled = false;
                            return;
                        }

                        const protocols = protocolStr.split(',').map(s => s.trim().toLowerCase()).filter(s => s);
                        const validProtocols = ['tcp', 'udp'];
                        const invalidProtocols = protocols.filter(p => !validProtocols.includes(p));

                        if (protocols.length === 0 || invalidProtocols.length > 0) {
                            setTunnelError(t.invalidProtocol || 'Invalid protocol. Use tcp, udp, or both.');
                            protocolInput?.focus();
                            btn.disabled = false;
                            return;
                        }

                        if (!isValidAddress(address)) {
                            setTunnelError(t.invalidAddressFormat || 'Invalid listen address format. Use host:port');
                            addressInput?.focus();
                            btn.disabled = false;
                            return;
                        }

                        if (!isValidAddress(target)) {
                            setTunnelError(t.invalidTargetFormat || 'Invalid target address format. Use host:port');
                            targetInput?.focus();
                            btn.disabled = false;
                            return;
                        }
                        setTunnelError('');

                        const newTunnel = { network: protocols, address, target };
                        currentTunnels.push(newTunnel);
                        try {
                            const ok = await saveConfigToCore({ tunnels: currentTunnels });
                            if (!ok) { currentTunnels.pop(); btn.disabled = false; return; }
                            ctx.close(null);
                            renderTunnels();
                        } catch (_err) {
                            currentTunnels.pop();
                            btn.disabled = false;
                            showNotification(t.saveFailed || 'Failed to save configuration', 'error');
                        }
                    },
                },
            ],
        });
    });

    // Initial render
    renderTunnels();

    return {
        renderTunnels,
        /** Reset tunnels to empty and re-render */
        resetTunnels() {
            currentTunnels = [];
            renderTunnels();
        },
        /** Update tunnels from external source and re-render */
        setTunnels(/** @type {Array<object>} */ tunnels) {
            currentTunnels = tunnels;
            renderTunnels();
        },
    };
}
