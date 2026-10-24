import { describe, expect, it } from 'vitest';

import { isWindowsTunServiceActive, shouldUseServiceForTun, shouldUseWindowsServiceForTun } from './tun.js';

describe('macOS TUN service routing', () => {
    const usable = { installed: true, running: true, compatible: true };

    it.each([true, false])('stays in the service in both directions when it is usable (enable=%s)', (enable) => {
        expect(shouldUseServiceForTun({
            isWindows: false,
            isMac: true,
            enable,
            apiMode: 'sidecar',
            serviceStatus: usable,
        })).toBe(true);
    });

    it('keeps an active service path while disabling TUN', () => {
        expect(shouldUseServiceForTun({
            isWindows: false,
            isMac: true,
            enable: false,
            apiMode: 'service',
            serviceStatus: null,
        })).toBe(true);
    });

    it.each([
        { installed: false, running: false, compatible: null },
        { installed: true, running: false, compatible: null },
        { installed: true, running: true, compatible: false },
        null,
    ])('falls back to the osascript path when no usable service exists', (serviceStatus) => {
        expect(shouldUseServiceForTun({
            isWindows: false,
            isMac: true,
            enable: true,
            apiMode: 'sidecar',
            serviceStatus,
        })).toBe(false);
    });

    it('never routes Linux through a service', () => {
        expect(shouldUseServiceForTun({
            isWindows: false,
            isMac: false,
            enable: true,
            apiMode: 'service',
            serviceStatus: usable,
        })).toBe(false);
    });

    it('Windows still leaves the service when TUN is turned off from a sidecar', () => {
        expect(shouldUseServiceForTun({
            isWindows: true,
            isMac: false,
            enable: false,
            apiMode: 'sidecar',
            serviceStatus: usable,
        })).toBe(false);
    });
});

describe('Windows TUN service transition', () => {
    it('allows TUN-off sidecar to enter an installed compatible service', () => {
        expect(shouldUseWindowsServiceForTun({
            isWindows: true,
            enable: true,
            apiMode: 'sidecar',
            serviceStatus: { installed: true, running: true, compatible: true },
        })).toBe(true);
    });

    it.each([
        { installed: false, running: false, compatible: null },
        { installed: true, running: false, compatible: null },
        { installed: true, running: true, compatible: false },
        null,
    ])('keeps the elevation gate for unavailable or incompatible services', (serviceStatus) => {
        expect(shouldUseWindowsServiceForTun({
            isWindows: true,
            enable: true,
            apiMode: 'sidecar',
            serviceStatus,
        })).toBe(false);
    });

    it('keeps an active service path while disabling TUN', () => {
        expect(shouldUseWindowsServiceForTun({
            isWindows: true,
            enable: false,
            apiMode: 'service',
            serviceStatus: null,
        })).toBe(true);
    });

    it('accepts success only after the service reports a running TUN core', () => {
        expect(isWindowsTunServiceActive(
            { api_mode: 'service' },
            { available: true, status: { core_state: 'running', tun_active: true } },
        )).toBe(true);
    });

    it.each([
        [{ api_mode: 'sidecar' }, { available: true, status: { core_state: 'running', tun_active: true } }],
        [{ api_mode: 'service' }, { available: false, status: null }],
        [{ api_mode: 'service' }, { available: true, status: { core_state: 'stopped', tun_active: false } }],
    ])('rejects UI success when the service TUN postcondition is false', (coreResult, probe) => {
        expect(isWindowsTunServiceActive(coreResult, probe)).toBe(false);
    });
});