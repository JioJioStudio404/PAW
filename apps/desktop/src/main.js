// @ts-check
// ═══════════════════════════════════════════════════════════════════════════════
//  main.js — Application Entry Point
// ═══════════════════════════════════════════════════════════════════════════════
//  Orchestrates initialization of all subsystems in the correct order.
//  All imports are from dedicated sub-modules — no legacy ui.js dependency.
// ═══════════════════════════════════════════════════════════════════════════════

import {
  invoke,
  listen,
  getConfig,
  setBaseUrl,
  setSecret,
  setCoreReachable,
  setApiMode,
} from './api.js';
import {
  setBaseUrl as setWsBaseUrl,
  setSecret as setWsSecret,
  connectTraffic,
  ConnectionState,
} from './websocket.js';
import {
  translations,
  applyTranslations,
  t as translate,
} from './i18n.js';
import { withDetail, registerKnownReasons } from './utils/error-text.js';
import {
  initChart,
  updateTrafficData,
  clearTrafficHistory,
  setTrafficConnectionState,
  cleanupChart,
} from './modules/traffic-chart.js';
import { initConnectionsPage } from './modules/connections.js';
import { initBackendEventListeners, cleanupBackendEventListeners, addAppMessage } from './modules/backend-events.js';
import { initProfileRegeneratedListener } from './ui/profile-regenerated.js';
import { initTooltips } from './ui/tooltip.js';
import { installImageFallbacks } from './utils/img-fallback.js';
import { apiLogger } from './utils/logger.js';
import { normalizeVersion } from './utils/format.js';
import { registerCleanup, runCleanup } from './utils/cleanup-registry.js';
import { COMMANDS } from '@jiojiopaw/shared';
import { applyRuntimeDrift } from './ui/runtime-drift.js';
import { hydrateLatencyTimeout } from './ui/latency-settings.js';

// --- UI module imports ---
import { showNotification } from './ui/notifications.js';
import { initSettings, initSettingsNav, initUwpExemption, initServiceMode, initLinuxTunPermission } from './ui/settings.js';
import { autoApplyIfNeeded } from './ui/network-optim.js';
import { initNavigation } from './ui/navigation.js';
import { initProxyControls, syncCoreConfig, renderProxies } from './ui/proxies.js';
import { initModeSelector } from './ui/modes.js';
import { initTunToggle } from './ui/tun.js';
import { initDnsRewriteToggle } from './ui/dns.js';
import { initCurrentSelection } from './ui/current-selection.js';
import { initNavVersion, initSidebarCollapse, initSidebarScroll } from './ui/sidebar.js';
import { initLogoStatus } from './ui/logo-status.js';
import {
  initTrayEventListeners,
  startUnifiedSync,
  stopUnifiedSync,
  cleanupTrayEventListeners,
  updateTrayStatus,
  updateTrayMenu,
} from './ui/tray.js';
import { initProxyToggle, updateSysProxyUI, initSysProxyBypassEditor } from './ui/sysproxy.js';
import { initWindowControls } from './ui/window-controls.js';
import { initDeepLink } from './ui/deep-link.js';
import { sendOSNotification } from './ui/os-notification.js';
import { initGlobalShortcut, registerDefaultShortcuts, initShortcutSettings, runPendingShortcutActions } from './ui/global-shortcut.js';
import { bind } from './ui/bind.js';
import { appStore } from './ui/state.js';
import { Bus, Events } from './ui/events.js';
import { invalidateIpInfoCache } from './utils/ip-info.js';

/** @type {any} */
const _win = /** @type {any} */ (window);

// ⭐ 上次卸载残留的系统组件(服务在跑、密钥文件没了)—— 后端原因换成能照着做的说明。
// 关键词与 `core_process.rs` 的 `LEFTOVER_SERVICE_REASON` 开头一致。
registerKnownReasons([
  { test: /leftover system component/i, text: () => translate('serviceLeftoverReason') },
]);

/** @type {{ close: Function, reconnect: Function, isMaxRetriesReached: Function } | null} */
let _trafficWsHandle = null;
/** @type {Function | null} */
let _configParseErrorListener = null;

/** @param {any} readModel */
function updateRuntimeReadModel(readModel) {
  if (!readModel) return;
  appStore.set('runtimeReadModel', readModel);
  // Reactively reflect effective value + drift markers on managed controls.
  applyRuntimeDrift(readModel);
}

// ═══════════════════════════════════════════════════════════════════
//  initReactiveBindings — Centralized Bus -> store -> DOM wiring
// ═══════════════════════════════════════════════════════════════════

/**
 * Wire Bus events to appStore and bind DOM elements reactively.
 * Called once during initApp after all UI modules are initialized.
 */
function initReactiveBindings() {
  // --- SysProxy toggle checkbox ---
  const sysProxyToggle = document.getElementById('sys-proxy-toggle');
  if (sysProxyToggle) {
    bind(appStore, sysProxyToggle, 'isSysProxyEnabled', 'checked');
  }

  // --- TUN toggle checkbox ---
  const tunToggle = document.getElementById('tun-proxy-toggle');
  if (tunToggle) {
    bind(appStore, tunToggle, 'isTunEnabled', 'checked');
  }

  // --- Tray auto-update on state changes ---
  appStore.subscribe('isSysProxyEnabled', () => { updateTrayStatus().catch(() => {}); updateTrayMenu().catch(() => {}); });
  appStore.subscribe('isTunEnabled', () => { updateTrayStatus().catch(() => {}); updateTrayMenu().catch(() => {}); });
  appStore.subscribe('currentOutboundMode', () => updateTrayMenu().catch(() => {}));
  // 托盘菜单与提示的文字也要跟着切换语言(以前要等下一次代理 / TUN / 模式变化才更新)。
  appStore.subscribe('currentLang', () => updateTrayMenu().catch(() => {}));
  // 后端要知道界面语言(macOS 安装 / 卸载系统组件的授权框提示语)。启动时报一次,切换时再报。
  const reportUiLanguage = () => invoke(COMMANDS.SET_UI_LANGUAGE, { lang: appStore.get('currentLang') }).catch(() => {});
  appStore.subscribe('currentLang', () => { void reportUiLanguage(); });
  void reportUiLanguage();

  // --- Bus event -> store wiring (for events from settings.js, i18n.js) ---
  Bus.on(Events.MODE_CHANGED, /** @param {string} mode */ (mode) => {
    appStore.set('currentOutboundMode', mode);
  });

  Bus.on(Events.LANGUAGE_CHANGED, /** @param {string} lang */ (lang) => {
    appStore.set('currentLang', lang);
  });

  // --- IP-info cache invalidation on egress change ---
  // This lives here, not in the card, because the card is lazy-loaded and unsubscribes when its
  // dialog closes: the cache still has to go stale while nobody is watching, or the next open
  // paints the previous exit IP. TUN_CHANGED is deliberately absent — it changes how traffic is
  // captured, not which node it leaves through.
  for (const event of [Events.PROXY_SWITCHED, Events.MODE_CHANGED, Events.CORE_RESTARTED, Events.CONFIG_UPDATED]) {
    Bus.on(event, () => { invalidateIpInfoCache(); });
  }
}

// ═══════════════════════════════════════════════════════════════════
//  initApp — Main initialization sequence
// ═══════════════════════════════════════════════════════════════════

/** 启动链上慢于这个值的一步写进运行日志(打包版没有开发者工具,只写控制台等于没写)。 */
const SLOW_STARTUP_STEP_MS = 2000;

/**
 * 跑一步启动初始化(同步或异步都行)。
 *
 * - 慢于 2 秒就在运行日志里留一条,「启动时卡住」能直接看到是哪一步;
 * - ⭐ **失败不再拖垮后面的步骤** —— 以前任何一步抛错,`initApp` 其后的系统组件行、快捷键、托盘同步、
 *   流量连接、`runtime-applied` 监听全部不再初始化,而错误只进控制台(打包版看不到)。现在写进运行日志并继续。
 *
 * @template T
 * @param {string} name
 * @param {() => T | Promise<T>} step
 * @returns {Promise<T | undefined>}
 */
async function startupStep(name, step) {
  const started = performance.now();
  try {
    return await step();
  } catch (err) {
    addAppMessage('error', withDetail(translate('startupStepFailed', { name }), err));
    apiLogger.error(`[PAW] startup step ${name} failed`, err);
    return undefined;
  } finally {
    const elapsed = performance.now() - started;
    if (elapsed >= SLOW_STARTUP_STEP_MS) {
      addAppMessage('info', translate('startupStepSlow', { name, seconds: (elapsed / 1000).toFixed(1) }));
    }
  }
}

async function initApp() {
  const t0 = performance.now();
  apiLogger.info(`[PAW] initApp started at ${new Date().toLocaleTimeString()}`);

  // 1. Disable context menu globally (except on draggable titlebar)
  document.addEventListener('contextmenu', (e) => {
    const target = /** @type {Element} */ (e.target);
    if (
      target.hasAttribute('data-tauri-drag-region') ||
      target.closest('[data-tauri-drag-region]')
    ) {
      return;
    }
    e.preventDefault();
  });

  // 2. Apply translations
  applyTranslations();

  // 3. Initialize window controls
  initWindowControls();

  // 4. Show window
  setTimeout(async () => {
    try {
      await invoke(COMMANDS.SHOW_MAIN_WINDOW);
    } catch (e) {
      apiLogger.warn('Failed to show window', e);
    }
  }, 50);

  // 5. Start core and configure endpoints
  /** @type {string|null} */
  let secret = null;
  try {
    const tGetSettings = performance.now();
    const settings = await invoke(COMMANDS.GET_SETTINGS);
    apiLogger.info(`[PAW] get_settings: +${(performance.now() - tGetSettings).toFixed(0)}ms`);

    const tStartCore = performance.now();
    const configPath = settings.last_config || 'config.yaml';
    const customArgs = settings.custom_args || [];
    apiLogger.info(`[PAW] calling start_core (config=${configPath})`);
    const coreResult = await invoke(COMMANDS.START_CORE, {
      configPath,
      test: false,
      customArgs,
      secret: null,
    });
    apiLogger.info(`[PAW] start_core: +${(performance.now() - tStartCore).toFixed(0)}ms`);

    // 如果 start_core 发生了静默回退（请求的配置文件不存在），
    // 用实际加载的配置名纠正 last_config，避免下次冷启动仍然指向已不存在的文件。
    if (coreResult.active_config && coreResult.active_config !== configPath) {
      apiLogger.info(`[PAW] config fallback detected: requested "${configPath}" but loaded "${coreResult.active_config}", updating last_config`);
      try {
        await invoke(COMMANDS.UPDATE_LAST_CONFIG, { configName: coreResult.active_config });
      } catch (e) {
        apiLogger.warn(`[PAW] failed to update last_config after fallback: ${e}`);
      }
    }

    // Service mode (Path B): the Windows service owns the core (spawned as SYSTEM);
    // the GUI reaches it over the external-controller-pipe — no port/secret. Data-plane
    // calls route through the pipe bridge (api.js). See Docs/客户端/62 §十六.
    if (coreResult.api_mode === 'service') {
      setApiMode('service');
      setCoreReachable(true);
    } else {
      secret = coreResult.secret;
      const port = coreResult.port;

      setApiMode('sidecar');
      setBaseUrl(`http://127.0.0.1:${port}`);
      setWsBaseUrl(`ws://127.0.0.1:${port}`);
      setSecret(secret || '');
      setWsSecret(secret || '');
      setCoreReachable(true);
    }

    // start_core assembles Prism + JS + DNS + protected preferences before
    // spawning Mihomo, so cold start writes the final candidate exactly once.
  } catch (err) {
    const message = withDetail(translate('coreStartFailed'), err);
    apiLogger.error('Failed to start core', err);
    setCoreReachable(false);
    sendOSNotification('PAW', message).catch(() => {});
    // In-app error toast too — the OS notification is best-effort (and swallowed on
    // failure), so without this the most critical startup failure is invisible when
    // system notifications are disabled/unavailable. (Docs/客户端/29 · H5)
    showNotification(message, 'error');
    // Do NOT abort UI initialization when the core fails to start (e.g. the core
    // binary is missing in a source build, or no subscription/config exists yet).
    // Continue to render the full UI (navigation, theme, settings, all pages) so the
    // user can open Settings, download the core, or import a subscription. Core-dependent
    // views (proxies / connections / traffic) degrade gracefully until the core is running.
  }

  // 6. Initialize all UI modules
  const tUI = performance.now();

  // 6a. Initialize backend event listeners (before other UI, so events aren't missed)
  initBackendEventListeners().catch((err) => {
    apiLogger.warn('Failed to init backend event listeners', err);
  });
  registerCleanup(cleanupBackendEventListeners);
  // ⭐ 全项目统一提示框 —— 接管所有 `title` 的悬停显示,调用方不用改。
  initTooltips();
  // 图片读不出时的兜底(CSP 不许 HTML 里的 onerror)。
  installImageFallbacks();
  // ⭐ 「当前节点变了」的记账(解锁检测页据此把旧结果画成灰环)。启动就注册 —— 解锁页不在前台时
  // 换节点 / 换订阅也要记下来。
  import('./ui/selection-stale.js')
    .then((m) => m.initSelectionStale({ listen, onConfigUpdated: (cb) => { const off = Bus.on(Events.CONFIG_UPDATED, cb); return () => { off(); }; } }))
    .then((unlisten) => { if (typeof unlisten === 'function') registerCleanup(unlisten); })
    .catch((err) => { apiLogger.warn('Failed to init the selection-change listener', err); });
  // ⭐ 组合订阅跟着来源重新生成后,正在用的那份由这唯一的监听让内核重载。
  initProfileRegeneratedListener()
    .then((unlisten) => { if (typeof unlisten === 'function') registerCleanup(unlisten); })
    .catch((err) => { apiLogger.warn('Failed to init the profile-regenerated listener', err); });

  initNavigation({
    onProxies: () => { renderProxies(); },
    onAdvanced: () => { import('./ui/advanced.js').then(m => m.renderAdvancedSettings?.()).catch(() => {}); },
    onHome: () => {
      updateSysProxyUI();
      // 「当前节点」的取样跟着控制台走
      import('./ui/observed-group.js').then(m => m.syncObservedGroupWatcher()).catch(() => {});
    },
    onConnections: () => { initConnectionsPage(); },
    onLogs: () => { import('./ui/logs.js').then(m => m.initLogsPage()).catch(() => {}); },
    onNodes: () => { import('./ui/settings/nodes.js').then(m => m.renderNodesPage?.()).catch(() => {}); },
    onProxychain: () => { import('./ui/proxy-chain.js').then(m => m.renderProxyChainPage?.()).catch(() => {}); },
    onUnlock: () => { import('./ui/unlock.js').then(m => m.renderUnlockPage?.()).catch(() => {}); },
    // 「IP 优选」页。
    onIpOptimize: () => { import('./ui/ip-optimize.js').then(m => m.renderIpOptimizePage?.()).catch(() => {}); },
    // 「分组规则」页(按节点分组 / 组合订阅挑每个分组的节点、建服务子分组;规则不让改)。
    onRules: () => { import('./ui/rules/group-rules-page.js').then(m => m.renderGroupRulesPage?.()).catch(() => {}); },
    // 进入订阅页就重画(以前只切 hidden,页面停在启动时画的那一版)。
    onSubscriptions: () => { import('./ui/settings/subscriptions.js').then(m => m.refreshSubscriptionList(true)).catch(() => {}); },
    onLeaveLogs: () => { import('./ui/logs.js').then(m => m.destroyLogsPage()).catch(() => {}); },
    onLeaveHome: () => { import('./ui/observed-group.js').then(m => m.stopObservedGroupWatcher()).catch(() => {}); },
    onLeaveNodes: () => { import('./ui/settings/nodes.js').then(m => m.destroyNodesPage?.()).catch(() => {}); },
    onLeaveProxychain: () => { import('./ui/proxy-chain.js').then(m => m.destroyProxyChainPage?.()).catch(() => {}); },
  });
  // ⭐ 设置页子页按钮与侧边栏一起、在下面任何 `await` 之前接线。以前它在 `initSettings()`
  //   里,要等 `initProxyToggle()` 等几步跑完 ⇒ 启动时侧边栏能点、设置页子页点不动。
  initSettingsNav();
  // 同理 —— 测速热路径同步读超时值(`getLatencyTimeoutMs()`),
  // 必须在任何一次测速可能发生之前把镜像填好。幂等。
  await startupStep('hydrateLatencyTimeout', hydrateLatencyTimeout);
  // ⭐ 设置页先于「恢复系统代理」初始化 —— 后者启动时要经 HTTP 取内核端口(最长 10 秒),以前设置页
  //   里的开关、下拉在这段时间都没接线(原生开关能拨动但不保存,随后被回填覆盖,看起来像「自己弹回去」)。
  //   设置页与它不共享状态。
  await startupStep('initSettings', initSettings);
  // 以下以前都是不 await 的同步调用:用 `void startupStep` 保持原来的时序(同步部分立即执行、不等其异步尾巴),
  // 只多一层隔离 —— 一步抛错不再拖垮后面的步骤。
  void startupStep('initUwpExemption', initUwpExemption);
  void startupStep('initServiceMode', initServiceMode);
  void startupStep('initLinuxTunPermission', initLinuxTunPermission);
  // ⛔ 测速地址不再可配 ⇒ 没有镜像要 hydrate。
  void startupStep('initChart', initChart);
  void startupStep('initTrayEventListeners', initTrayEventListeners);
  await startupStep('initProxyToggle', initProxyToggle);
  void startupStep('initSysProxyBypassEditor', initSysProxyBypassEditor);
  void startupStep('initDnsRewriteToggle', initDnsRewriteToggle);
  void startupStep('initModeSelector', initModeSelector);
  void startupStep('initTunToggle', initTunToggle);
  void startupStep('initProxyControls', initProxyControls);
  autoApplyIfNeeded().catch(() => {}); // Non-blocking: avoid freezing UI on admin password prompt
  void startupStep('initCurrentSelection', initCurrentSelection);
  void startupStep('initSidebarCollapse', initSidebarCollapse);
  void startupStep('initSidebarScroll', initSidebarScroll);   // 矮窗口里导航中间那段滚动
  initNavVersion().catch(() => {}); // non-blocking: a missing version line must not stall boot
  void startupStep('initLogoStatus', initLogoStatus);
  void startupStep('initShortcutSettings', initShortcutSettings);

  // 6b. Initialize reactive bindings (Bus -> store -> DOM)
  void startupStep('initReactiveBindings', initReactiveBindings);

  // 7b. Initialize deep link and global shortcut listeners
  initDeepLink().then((unlisten) => {
    registerCleanup(() => { unlisten(); });
  }).catch((err) => {
    apiLogger.warn('Failed to init deep link listener', err);
  });

  initGlobalShortcut().then((unlisten) => {
    registerCleanup(() => { unlisten(); });
  }).catch((err) => {
    apiLogger.warn('Failed to init global shortcut listener', err);
  });

  registerDefaultShortcuts().catch((err) => {
    apiLogger.warn('Failed to register default shortcuts', err);
  });

  apiLogger.info(`[PAW] UI modules: +${(performance.now() - tUI).toFixed(0)}ms`);

  // 7. Initial config sync and tray (parallel — no dependencies)
  //
  // 这里曾经有一步「检查加密密钥是否持久化」。生产路径不再产生密文，
  // 也不再创建密钥文件，那个告警已经无物可指，对应的 tauri 命令也已删除。
  try {
    // 顺序有依赖，不能再并行 —— `syncCoreConfig()` 是「内核当前是什么模式」的
    // 唯一学习点，它写 `currentOutboundMode`；托盘菜单据此渲染模式勾选。并行的话托盘会先读到
    // `null`（三个模式都不勾），要等 store 订阅回调再重建一次菜单 —— 白闪一下。
    await syncCoreConfig();
    await Promise.all([updateTrayStatus(), updateTrayMenu()]);
  } catch (err) {
    apiLogger.warn('Initial sync failed', err);
  }
  // ⭐ 定期同步(每 10 秒的系统代理真实状态、限频自动恢复、崩溃恢复、托盘纠正)不依赖内核,
  //   每一项各自容错。以前放在上面那个 try 里 —— 内核起不来时 `syncCoreConfig()` 抛错,整场会话都没有它。
  try {
    startUnifiedSync();
  } catch (err) {
    apiLogger.warn('Failed to start periodic sync', err);
  }
  // 轻量模式下窗口不在时按的快捷键 —— 页面与状态都起来之后再执行。
  void startupStep('runPendingShortcutActions', runPendingShortcutActions);

  // 8b. 启动时**自动检查版本**(内核 + Geo 数据库)。
  //
  // ⭐ 只查、只提示,**永不自动更新** —— 更新一律由用户在设置页点「立即更新」。
  // 这里原来被 `settings.auto_update` 这个开关 gate 着,而它默认关,所以这段从来没跑过;
  // 那个开关本身也名不副实(标着「自动检查内核更新」,gate 的其实是这条提示)。开关已删,
  // 检查改为无条件执行 —— 这正是「自动查版本、手动才更新」要的形状。
  //
  // 提示走安静 UI:进「应用日志」+ 导航栏红点,不打断用户;设置页的两行状态文字
  // 才是详情面(`[当前 … · 最新 … · 可更新]`)。
  //
  // 客户端自更新不在此列:本 fork 不拉上游 release(会覆盖定制),见设置页「客户端更新未接入」。
  setTimeout(async () => {
    const lang = localStorage.getItem('lang') || 'en';
    /** @type {Record<string, string>} */
    const t = /** @type {Record<string, string>} */ (/** @type {any} */ (translations)[lang] || {});

    try {
      const latest = /** @type {any} */ (await invoke(COMMANDS.GET_LATEST_VERSION));
      const currentVersion = await invoke(COMMANDS.GET_CORE_VERSION);
      // 归一化后再比:后端一边回 GitHub tag(`v1.19.28`)、一边回 `mihomo -v`(`1.19.28`),
      // 裸 `!==` 会把同一个版本判成「有更新」,天天误报。
      if (latest?.version && normalizeVersion(latest.version) !== normalizeVersion(currentVersion)) {
        showNotification(t.coreUpdateAvailable || 'A core update is available', 'warning');
      }
    } catch (e) {
      apiLogger.warn('Core version check failed', e);
    }

    try {
      const geo = /** @type {any} */ (await invoke(COMMANDS.GET_GEO_STATUS));
      if (geo?.has_update) {
        showNotification(t.geoUpdateAvailable || 'A Geo database update is available', 'warning');
      }
    } catch (e) {
      apiLogger.warn('Geo version check failed', e);
    }
  }, 5000);

  // 9. Traffic stream (real core by default; explicit URL flag enables visual demo data)
  const onTrafficData = (/** @type {any} */ data) => {
    updateTrafficData(data);
  };
  const _unsubTrafficConnectionState = Bus.on(Events.CONNECTION_STATE_CHANGED, (/** @type {number} */ state) => {
    if (state === ConnectionState.CONNECTED) setTrafficConnectionState('connected');
    else if (state === ConnectionState.DISCONNECTED) setTrafficConnectionState('disconnected');
    else if (state === ConnectionState.RECONNECTING) setTrafficConnectionState('reconnecting');
    else setTrafficConnectionState('connecting');
  });
  const trafficDemoRequested = new URLSearchParams(window.location.search).get('traffic-demo') === '1';
  if (trafficDemoRequested) {
    const { startTrafficDemo } = await import('./modules/traffic-demo.js');
    _trafficWsHandle = startTrafficDemo(onTrafficData);
    apiLogger.info('[traffic-demo] Visual demo enabled: idle → download → upload → dual-10x → burst → gap-stale → return-idle');
  } else {
    _trafficWsHandle = connectTraffic(onTrafficData);
  }

  // 9b. Reconnect traffic stream when core restarts without retaining stale rates.
  const _unsubCoreRestarted = Bus.on(Events.CORE_RESTARTED, () => {
    clearTrafficHistory();
    setTrafficConnectionState('reconnecting');
    if (_trafficWsHandle) {
      _trafficWsHandle.reconnect();
    }
  });

  const initialRuntimeReadModel = await invoke(COMMANDS.GET_RUNTIME_READ_MODEL).catch(() => null);
  updateRuntimeReadModel(initialRuntimeReadModel);
  const unlistenRuntimeReadModel = await listen('runtime-read-model-updated', (event) => {
    updateRuntimeReadModel(event.payload);
  });
  // ⭐⭐ **运行时归位:后端说了算,前端只消费。**
  //
  // 这里取代了前端自己发的 `CONFIG_RELOADED`（零监听者，已删）。差别不是换个名字：
  //   ① 前端宣告只覆盖**前端发起**的那一半 —— scheduler / watcher 触发的后端自动重建
  //      根本不经过前端，于是自动路径上缓存永远不会被作废；
  //   ② 缓存不作废 ⇒ `resolveControlContext` 读到 7 秒内的旧 `mode` ⇒ 算出旧模式的治理组。
  //      **那正是本次发布阻断的成因**。
  const unlistenRuntimeSettled = await listen('runtime-applied', async (event) => {
    const { invalidateConfigCache, invalidateProxiesCache, invalidateSettingsCache } =
      await import('./ui/cache.js');
    const { invalidateRunConfigCache } = await import('./ui/run-config-cache.js');
    invalidateConfigCache();
    invalidateProxiesCache();
    invalidateSettingsCache();
    invalidateRunConfigCache();
    Bus.emit(Events.CONFIG_UPDATED, event.payload);
  });

  // 11. Cleanup handlers
  registerCleanup(() => {
    unlistenRuntimeSettled();
    if (_configParseErrorListener) {
      _configParseErrorListener();
      _configParseErrorListener = null;
    }
  });
  registerCleanup(() => {
    _unsubCoreRestarted();
    _unsubTrafficConnectionState();
  });
  registerCleanup(() => {
    unlistenRuntimeReadModel();
  });
  registerCleanup(() => {
    if (_trafficWsHandle) {
      _trafficWsHandle.close();
    }
  });
  registerCleanup(() => { cleanupChart(); });
  registerCleanup(() => { stopUnifiedSync(); });
  registerCleanup(() => { cleanupTrayEventListeners(); });

  window.addEventListener('beforeunload', () => runCleanup());

  apiLogger.info(`[PAW] ✅ App ready! Total: ${(performance.now() - t0).toFixed(0)}ms`);

  // 12. 端口占用自检:另一个代理程序(如 Clash for Windows)抢占同一端口时,内核 HTTP
  //     代理会静默绑定失败(port:0),这里主动检测并以安静 UI(应用日志 + 导航红点)告警。
  checkProxyPortConflict();
}

/**
 * 检测代理端口是否被其它程序占用而未能监听。
 * 对比 `run_config.yaml` 请求的 HTTP/混合端口 与 运行中内核 `/configs` 的实际端口:
 * 请求了非 0 端口、但内核实际为 0(未绑定)→ 判定端口冲突,走应用日志 + 导航红点(安静 UI)。
 * 纯只读探测,任一步失败即静默跳过(绝不影响启动)。
 */
async function checkProxyPortConflict() {
  try {
    const [live, requested] = await Promise.all([
      getConfig().catch(() => null),
      invoke(COMMANDS.READ_CONFIG).catch(() => null),
    ]);
    if (!live || !requested) return;
    const req = /** @type {Record<string, any>} */ (requested);
    const cur = /** @type {Record<string, any>} */ (live);
    // 只看 HTTP-capable 端口(混合 / HTTP);SOCKS 口不参与系统代理判断
    const wantedPort = Number(req['mixed-port']) || Number(req['port']) || 0;
    const effectivePort = Number(cur['mixed-port']) || Number(cur['port']) || 0;
    if (wantedPort > 0 && effectivePort === 0) {
      const lang = localStorage.getItem('lang') || 'en';
      /** @type {Record<string, string>} */
      const t = /** @type {Record<string, string>} */ (/** @type {any} */ (translations)[lang]);
      const tmpl = t.proxyPortConflict || 'Proxy port {port} could not start — it may be in use by another program.';
      showNotification(tmpl.replace('{port}', String(wantedPort)), 'warning');
    }
  } catch (e) {
    apiLogger.warn('proxy port conflict check failed', e);
  }
}

// ═══════════════════════════════════════════════════════════════════
//  Bootstrap
// ═══════════════════════════════════════════════════════════════════

window.addEventListener('DOMContentLoaded', () => {
  initApp().catch((err) => {
    apiLogger.error('Fatal: initApp threw an unhandled error', err);
  });
});
