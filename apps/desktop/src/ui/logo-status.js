// @ts-check
/**
 * Brand paw logo — live connection-status indicator (方案 27 · A 克制).
 *
 * The look is derived purely from the connection state (websocket.js, via the
 * `Events.CONNECTION_STATE_CHANGED` Bus event fanned out from `setState`):
 *   - DISCONNECTED / retries exhausted → `.paw-offline`   (grey + red glow)
 *   - CONNECTING / RECONNECTING        → `.paw-connecting` (amber, breathe)
 *   - CONNECTED                        → `.paw-idle`       (pink, static)
 *
 * The former throughput-driven green toe chase (`.paw-active`) was
 * removed — the green read poorly at 28px and the logo is now a pure connection
 * indicator, matching its `<desc>Connection status</desc>`. Data flow remains
 * visible in the dashboard's DOWN/UP figures and the 12s traffic equalizer, so
 * this module no longer subscribes to traffic ticks.
 *
 * Anti-flicker: red only on genuine DISCONNECTED (RECONNECTING stays amber).
 * `prefers-reduced-motion` is handled in CSS.
 */
import { Bus, Events } from './events.js';
import { ConnectionState } from '../websocket.js';

export function initLogoStatus() {
    const logo = document.getElementById('paw-logo');
    if (!logo) return;

    /** @param {string} cls */
    const setStatus = (cls) => {
        logo.classList.remove('paw-offline', 'paw-connecting', 'paw-idle');
        logo.classList.add(cls);
    };

    /** @param {number} state */
    const applyConnState = (state) => {
        if (state === ConnectionState.DISCONNECTED) {
            setStatus('paw-offline');
        } else if (
            state === ConnectionState.CONNECTING ||
            state === ConnectionState.RECONNECTING
        ) {
            setStatus('paw-connecting');
        } else {
            setStatus('paw-idle');
        }
    };

    // Do NOT seed from getConnectionState() here: at startup it is DISCONNECTED
    // (before the stream opens) and would flash red. The HTML defaults to
    // `.paw-connecting`; the first real state event takes over from there.
    Bus.on(Events.CONNECTION_STATE_CHANGED, (/** @type {number} */ state) =>
        applyConnState(state),
    );
}
