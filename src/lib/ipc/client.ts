import { Channel, invoke, isTauri } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type {
  UpdateInfo,
  UpdateProgress,
  AppInfo,
  BizErrorRule,
  EndpointStatsReport,
  PrefetchBodiesReport,
  ProjectLink,
  Imported,
  RecoveryStatus,
  BodyView,
  Filter,
  ImportProgress,
  QueryPage,
  SessionSummary,
  EntryRow,
  RemoteSnapshot,
  DiagnosticPage,
  ReviewQuery,
  ReviewPage,
  Scope,
  TimelinePage,
  StreamQuery,
  StreamPage,
  StreamMatches,
  SnippetFormat,
  ReplayBatchReport,
  ReplayBatchRequest,
  ReplayRequest,
  ReplayResponse,
  RequestSortField,
  RequestStatusFilter,
  SortDirection,
  DiagnosticRef,
  TimeRange,
  PluginListSnapshot,
  SymbolicatorPlugin,
  ParsedPluginPreview,
  ExportedPluginBundle,
  PluginTestResult,
  SymbolicateRequest,
  SymbolicateResponse,
  WindowDockListResponse,
  WindowDockMode,
  WindowDockStatus,
  AndroidMirrorEnvironment,
  AndroidMirrorSession,
  AndroidMirrorSetupProgress,
  SavedScreenshotInfo,
  WirelessActionResult,
  WirelessMdnsDevice,
  WirelessQrProgress,
  WirelessQrSession,
  CaptureSnapshot,
  CaptureStartConfig,
  CaptureRuntimeRules,
  MobileCaptureGuides,
  AndroidCaptureDeviceStatus,
  MobileActionResult,
  IosCaptureEnvironment,
} from "./types";

export const desktop = isTauri();
export const emptyRemote: RemoteSnapshot = {
  listening: false,
  host: "",
  port: 9741,
  addresses: [],
  mdns: "off",
  revision: 0,
  pairing: null,
  sessions: [],
  diagnosticRuns: [],
};
export const api = {
  checkUpdates: () => invoke<UpdateInfo>("check_updates"),
  installUpdate: (onProgress: (progress: UpdateProgress) => void) => {
    const progress = new Channel<UpdateProgress>();
    progress.onmessage = onProgress;
    return invoke<void>("install_update", { progress }).finally(() => {
      progress.onmessage = () => {};
    });
  },
  cancelUpdate: () => invoke<boolean>("cancel_update"),
  openReleaseLink: (url: string) => invoke<void>("open_release_link", { url }),
  appInfo: () => invoke<AppInfo>("app_info"),
  legalText: (document: "license" | "notices") =>
    invoke<string>("legal_text", { document }),
  openProjectLink: (link: ProjectLink) =>
    invoke<void>("open_project_link", { link }),
  recoveryStatus: () => invoke<RecoveryStatus>("recovery_status"),
  setRecoveryEnabled: (enabled: boolean) =>
    invoke<RecoveryStatus>("set_recovery_enabled", { enabled }),
  saveRecovery: () => invoke<RecoveryStatus>("save_recovery"),
  restoreRecovery: () => invoke<Imported>("restore_recovery"),
  startNewRecovery: () => invoke<RecoveryStatus>("start_new_recovery"),
  exportScope: (scope: Scope, kind: "har" | "jsonl" | "text") =>
    invoke<boolean>("export_scope", { scope, kind }),
  copyCurl: (sessionId: string, entryId: string) =>
    invoke<string>("copy_curl", { sessionId, entryId }),
  copySnippet: (sessionId: string, entryId: string, format: SnippetFormat) =>
    invoke<string>("copy_snippet", { sessionId, entryId, format }),
  replay: (request: ReplayRequest) =>
    invoke<ReplayResponse>("replay_request", { request }),
  replayBatch: (request: ReplayBatchRequest) =>
    invoke<ReplayBatchReport>("replay_request_batch", { request }),
  togglePin: (sessionId: string, entryId: string) =>
    invoke<boolean>("toggle_entry_pin", { sessionId, entryId }),
  popupContextMenu: (rid: number, x: number, y: number) =>
    invoke<void>("popup_context_menu", { rid, x, y }),
  writeClipboard: (text: string) => invoke<void>("write_clipboard", { text }),
  review: (runId: string, query: ReviewQuery) =>
    invoke<ReviewPage>("review_diagnostics", { runId, query }),
  timeline: (scope: Scope, query: ReviewQuery) =>
    invoke<TimelinePage>("query_timeline", { scope, query }),
  stream: (scope: Scope, query: StreamQuery) =>
    invoke<StreamPage>("query_stream", { scope, query }),
  findStreamMatches: (scope: Scope, query: StreamQuery) =>
    invoke<StreamMatches>("find_stream_matches", { scope, query }),
  locateStreamEntry: (
    scope: Scope,
    query: StreamQuery,
    entryId: string,
    preferredKind?: string | null,
  ) =>
    invoke<number | null>("locate_stream_entry", {
      scope,
      query,
      entryId,
      preferredKind: preferredKind ?? null,
    }),
  copyStreamBlock: (scope: Scope, query: StreamQuery, blockId: string) =>
    invoke<string>("copy_stream_block", { scope, query, blockId }),
  exportStreamText: (scope: Scope, query: StreamQuery) =>
    invoke<boolean>("export_stream_text", { scope, query }),
  copyDiagnostics: (
    selection: DiagnosticRef[],
    kind: "message" | "stack" | "raw",
  ) => invoke<string>("copy_diagnostics", { selection, kind }),
  exportDiagnostics: (selection: DiagnosticRef[]) =>
    invoke<boolean>("export_diagnostics", { selection }),
  localAddresses: () => invoke<string[]>("local_addresses"),
  remote: () =>
    desktop
      ? invoke<RemoteSnapshot>("remote_snapshot")
      : Promise.resolve(emptyRemote),
  start: (host: string, port: number, advertise: boolean) =>
    invoke<RemoteSnapshot>("start_listener", { host, port, advertise }),
  stop: () => invoke<void>("stop_listener"),
  pair: (diagnostics: boolean) =>
    invoke<RemoteSnapshot>("issue_pairing_code", { diagnostics }),
  revoke: (deviceId: string, diagnostics?: boolean) =>
    invoke<void>("revoke_device", {
      deviceId,
      diagnostics: diagnostics ?? null,
    }),
  entryInfo: (sessionId: string, entryId: string) =>
    invoke<EntryRow>("get_entry_info", { sessionId, entryId }),
  diagnostics: (
    runId: string,
    search: string,
    level: string,
    exceptions: boolean,
    offset: number,
    revision: number,
  ) =>
    invoke<DiagnosticPage>("query_diagnostics", {
      runId,
      search,
      level,
      exceptions,
      offset,
      limit: 300,
      revision,
    }),
  diagnostic: (runId: string, eventId: string) =>
    invoke<string>("get_diagnostic", { runId, eventId }),
  closeDiagnostic: (runId: string) =>
    invoke<void>("close_diagnostic", { runId }),
  watch: (onUpdate: (revision: number) => Promise<void>) => {
    const id = crypto.randomUUID();
    const updates = new Channel<{ revision: number }>();
    updates.onmessage = ({ revision }) => {
      void onUpdate(revision)
        .finally(() =>
          invoke("acknowledge_remote", { subscriptionId: id, revision }),
        )
        .catch(() => {});
    };
    const ready = invoke<void>("subscribe_remote", {
      subscriptionId: id,
      updates,
    });
    return {
      ready,
      stop: async () => {
        await ready.catch(() => {});
        await invoke("unsubscribe_remote", { subscriptionId: id });
      },
    };
  },
  sessions: () =>
    desktop ? invoke<SessionSummary[]>("list_sessions") : Promise.resolve([]),
  open: (onProgress: (progress: ImportProgress) => void) => {
    const progress = new Channel<ImportProgress>();
    progress.onmessage = onProgress;
    return invoke<Imported | null>("open_peek", { progress });
  },
  openPath: (path: string, onProgress: (progress: ImportProgress) => void) => {
    const progress = new Channel<ImportProgress>();
    progress.onmessage = onProgress;
    return invoke<Imported | null>("open_file_path", { path, progress });
  },
  watchFiles: (onFiles: () => void) => listen("peek-open-files", onFiles),
  hasPendingFiles: () => invoke<boolean>("has_pending_files"),
  openPending: (onProgress: (progress: ImportProgress) => void) => {
    const progress = new Channel<ImportProgress>();
    progress.onmessage = onProgress;
    return invoke<Imported | null>("open_pending_file", { progress });
  },
  cancel: () => invoke<void>("cancel_import"),
  close: (sessionId: string) => invoke<void>("close_session", { sessionId }),
  archive: (scope: Scope) => invoke<boolean>("save_bundle", { scope }),
  save: (sessionId: string, includeSpill = true) =>
    invoke<boolean>("save_peek", { sessionId, includeSpill }),
  endpointStats: (
    sessionId: string,
    range: TimeRange = {},
    afterSeq?: number | null,
    bizErrorRule?: BizErrorRule | null,
  ) =>
    invoke<EndpointStatsReport>("query_endpoint_stats", {
      sessionId,
      range,
      ...(afterSeq != null ? { afterSeq } : {}),
      ...(bizErrorRule?.enabled ? { bizErrorRule } : {}),
    }),
  prefetchBodies: (sessionId: string, maxBytes = 256 * 1024, maxCount = 60) =>
    invoke<PrefetchBodiesReport>("prefetch_remote_bodies", {
      sessionId,
      maxBytes,
      maxCount,
    }),
  query: (
    sessionId: string,
    search: string,
    filter: Filter,
    offset: number,
    revision: number,
    limit = 300,
    range: TimeRange = {},
    hostFilter?: string | null,
    excludePatterns?: string[],
    sortBy?: RequestSortField | null,
    sortDir?: SortDirection | null,
    afterSeq?: number | null,
    methodFilter?: string | null,
    statusFilter?: RequestStatusFilter | null,
    searchBody?: boolean,
    minDurationMs?: number | null,
    bizErrorRule?: BizErrorRule | null,
  ) =>
    invoke<QueryPage>("query_entries", {
      sessionId,
      search,
      filter,
      offset,
      limit,
      revision,
      range,
      ...(hostFilter ? { hostFilter } : {}),
      ...(excludePatterns?.length ? { excludePatterns } : {}),
      ...(sortBy ? { sortBy, sortDir: sortDir ?? "desc" } : {}),
      ...(afterSeq != null ? { afterSeq } : {}),
      ...(methodFilter ? { methodFilter } : {}),
      ...(statusFilter ? { statusFilter } : {}),
      ...(searchBody ? { searchBody: true } : {}),
      ...(minDurationMs != null && minDurationMs > 0 ? { minDurationMs } : {}),
      ...(bizErrorRule?.enabled ? { bizErrorRule } : {}),
    }),
  metadata: (sessionId: string, entryId: string) =>
    invoke<string>("get_entry_metadata", { sessionId, entryId }),
  body: (sessionId: string, entryId: string, side: "request" | "response") =>
    invoke<BodyView>("get_body", { sessionId, entryId, side }),
  listPlugins: () =>
    desktop
      ? invoke<PluginListSnapshot>("list_plugins")
      : Promise.resolve({
          defaultPluginId: null,
          discoveryDir: null,
          plugins: [],
        }),
  upsertPlugin: (
    plugin: SymbolicatorPlugin,
    keepExistingSecret = true,
    setAsDefault = false,
  ) =>
    invoke<PluginListSnapshot>("upsert_plugin", {
      plugin,
      keepExistingSecret,
      setAsDefault,
    }),
  removePlugin: (pluginId: string) =>
    invoke<PluginListSnapshot>("remove_plugin", { pluginId }),
  setPluginEnabled: (pluginId: string, enabled: boolean) =>
    invoke<PluginListSnapshot>("set_plugin_enabled", { pluginId, enabled }),
  setDefaultPlugin: (pluginId: string) =>
    invoke<PluginListSnapshot>("set_default_plugin", { pluginId }),
  parsePluginInput: (rawText: string) =>
    invoke<ParsedPluginPreview>("parse_plugin_input", { rawText }),
  parsePluginFilePath: (path: string) =>
    invoke<ParsedPluginPreview>("parse_plugin_file_path", { path }),
  fetchPluginFromUrl: (url: string, token?: string | null) =>
    invoke<ParsedPluginPreview>("fetch_plugin_from_url", {
      url,
      token: token?.trim() || null,
    }),
  pickPluginFile: () => invoke<ParsedPluginPreview | null>("pick_plugin_file"),
  pickSymbolsDirectory: () => invoke<string | null>("pick_symbols_directory"),
  exportPluginConfig: (pluginId: string, includeSecrets = false) =>
    invoke<ExportedPluginBundle>("export_plugin_config", {
      pluginId,
      includeSecrets,
    }),
  savePluginFile: (pluginId: string, includeSecrets = false) =>
    invoke<boolean>("save_plugin_file", { pluginId, includeSecrets }),
  testPlugin: (pluginId: string) =>
    invoke<PluginTestResult>("test_symbolicator_plugin", { pluginId }),
  symbolicateStack: (request: SymbolicateRequest) =>
    invoke<SymbolicateResponse>("symbolicate_stack", { request }),
  clearSymbolicateCache: () => invoke<void>("clear_symbolicate_cache"),
  listExternalWindows: () =>
    desktop
      ? invoke<WindowDockListResponse>("list_external_windows")
      : Promise.resolve({
          supported: false,
          platform: "web",
          permissionGranted: false,
          windows: [],
        }),
  requestWindowDockPermission: () =>
    invoke<boolean>("request_window_dock_permission"),
  attachExternalWindow: (windowId: string, mode: WindowDockMode) =>
    invoke<WindowDockStatus>("attach_external_window", {
      windowId,
      mode,
    }),
  syncExternalWindow: (mode: WindowDockMode, raiseTarget = false) =>
    invoke<WindowDockStatus>("sync_external_window", {
      mode,
      raiseTarget,
    }),
  detachExternalWindow: (restoreBounds = true) =>
    invoke<WindowDockStatus>("detach_external_window", { restoreBounds }),
  windowDockStatus: () =>
    desktop
      ? invoke<WindowDockStatus>("window_dock_status")
      : Promise.resolve({
          supported: false,
          attached: false,
          mode: "sideLeft",
          window: null,
          actualRect: null,
          permissionGranted: false,
          lost: false,
          message: null,
        }),
  listAndroidDevices: (customPort?: number | null) =>
    desktop
      ? invoke<AndroidMirrorEnvironment>("list_android_devices", {
          customPort: customPort ?? null,
        })
      : Promise.resolve({
          adbAvailable: false,
          adbPath: null,
          adbManaged: false,
          adbPort: 5037,
          serverReady: false,
          devices: [],
        }),
  prepareAndroidMirrorEnv: (
    onProgress: (progress: AndroidMirrorSetupProgress) => void,
    customPort?: number | null,
  ) => {
    const progress = new Channel<AndroidMirrorSetupProgress>();
    progress.onmessage = onProgress;
    return invoke<AndroidMirrorEnvironment>("prepare_android_mirror_env", {
      customPort: customPort ?? null,
      progress,
    }).finally(() => {
      progress.onmessage = () => {};
    });
  },
  startAndroidMirror: (
    serial: string,
    options?: {
      adbPort?: number | null;
      maxSize?: number;
      maxFps?: number;
      bitRate?: number;
    },
  ) =>
    invoke<AndroidMirrorSession>("start_android_mirror", {
      serial,
      adbPort: options?.adbPort ?? null,
      maxSize: options?.maxSize ?? null,
      maxFps: options?.maxFps ?? null,
      bitRate: options?.bitRate ?? null,
    }),
  stopAndroidMirror: () => invoke<void>("stop_android_mirror"),
  startAndroidWirelessQr: (
    onProgress: (progress: WirelessQrProgress) => void,
    customPort?: number | null,
  ) => {
    const progress = new Channel<WirelessQrProgress>();
    progress.onmessage = onProgress;
    return invoke<WirelessQrSession>("start_android_wireless_qr", {
      customPort: customPort ?? null,
      progress,
    });
  },
  stopAndroidWirelessQr: () =>
    desktop ? invoke<void>("stop_android_wireless_qr") : Promise.resolve(),
  pairAndroidWireless: (
    pairingEndpoint: string,
    pairingCode: string,
    options?: {
      connectEndpoint?: string | null;
      customPort?: number | null;
    },
  ) =>
    invoke<WirelessActionResult>("pair_android_wireless", {
      pairingEndpoint,
      pairingCode,
      connectEndpoint: options?.connectEndpoint ?? null,
      customPort: options?.customPort ?? null,
    }),
  connectAndroidWireless: (endpoint: string, customPort?: number | null) =>
    invoke<WirelessActionResult>("connect_android_wireless", {
      endpoint,
      customPort: customPort ?? null,
    }),
  disconnectAndroidWireless: (
    serial: string,
    options?: { devicePort?: number | null; customPort?: number | null },
  ) =>
    invoke<AndroidMirrorEnvironment>("disconnect_android_wireless", {
      serial,
      devicePort: options?.devicePort ?? null,
      customPort: options?.customPort ?? null,
    }),
  switchAndroidUsbToWireless: (
    serial: string,
    options?: {
      adbPort?: number | null;
      customPort?: number | null;
      tcpPort?: number;
    },
  ) =>
    invoke<WirelessActionResult>("switch_android_usb_to_wireless", {
      serial,
      adbPort: options?.adbPort ?? null,
      customPort: options?.customPort ?? null,
      tcpPort: options?.tcpPort ?? null,
    }),
  discoverAndroidWirelessServices: (customPort?: number | null) =>
    desktop
      ? invoke<WirelessMdnsDevice[]>("discover_android_wireless_services", {
          customPort: customPort ?? null,
        })
      : Promise.resolve([]),
  restartAndroidAdbServer: (customPort?: number | null) =>
    invoke<AndroidMirrorEnvironment>("restart_android_adb_server", {
      customPort: customPort ?? null,
    }),
  openLocalNetworkSettings: () =>
    desktop
      ? invoke<boolean>("open_local_network_settings")
      : Promise.resolve(false),
  defaultAndroidScreenshotDir: () =>
    desktop
      ? invoke<string>("default_android_screenshot_dir")
      : Promise.resolve(""),
  pickDirectory: (title?: string, defaultPath?: string) =>
    desktop
      ? invoke<string | null>("pick_directory", {
          title: title ?? null,
          defaultPath: defaultPath ?? null,
        })
      : Promise.resolve(null),
  saveAndroidScreenshot: (
    pngBase64: string,
    deviceName?: string,
    directory?: string | null,
  ) =>
    invoke<SavedScreenshotInfo>("save_android_screenshot", {
      pngBase64,
      deviceName: deviceName ?? null,
      directory: directory ?? null,
    }),
  revealPathInFolder: (path: string) =>
    invoke<void>("reveal_path_in_folder", { path }),
  captureSnapshot: () =>
    desktop
      ? invoke<CaptureSnapshot>("capture_snapshot")
      : Promise.resolve({
          running: false,
          host: "0.0.0.0",
          port: 8889,
          lanAddresses: [],
          sessionId: null,
          rules: {
            mode: "passthrough",
            includeHosts: [],
            excludeHosts: [
              "*.apple.com",
              "*.icloud.com",
              "*.googleapis.com",
              "*.gstatic.com",
              "dns.google",
              "cloudflare-dns.com",
              "doh.pub",
              "dns.alidns.com",
            ],
            recordPassthrough: true,
            insecureUpstream: false,
          },
          stats: {
            totalRequests: 0,
            mitmSessions: 0,
            passthroughTunnels: 0,
            ingestedRequests: 0,
            activeConnections: 0,
          },
          ca: null,
        } satisfies CaptureSnapshot),
  startCaptureProxy: (config: CaptureStartConfig) =>
    invoke<CaptureSnapshot>("start_capture_proxy", { config }),
  stopCaptureProxy: () => invoke<CaptureSnapshot>("stop_capture_proxy"),
  updateCaptureRules: (rules: CaptureRuntimeRules) =>
    invoke<CaptureSnapshot>("update_capture_rules", { rules }),
  regenerateCaptureCa: () => invoke<CaptureSnapshot>("regenerate_capture_ca"),
  exportCaptureCa: (format: "cer" | "pem" | "mobileconfig" | "android") =>
    invoke<string | null>("export_capture_ca", { format }),
  captureMobileGuides: (preferredHost?: string | null) =>
    invoke<MobileCaptureGuides>("capture_mobile_guides", {
      preferredHost: preferredHost ?? null,
    }),
  inspectAndroidCapture: (serial: string, adbPort?: number | null) =>
    invoke<AndroidCaptureDeviceStatus>("inspect_android_capture", {
      serial,
      adbPort: adbPort ?? null,
    }),
  enableAndroidUsbProxy: (serial: string, adbPort?: number | null) =>
    invoke<MobileActionResult>("enable_android_usb_proxy", {
      serial,
      adbPort: adbPort ?? null,
    }),
  disableAndroidUsbProxy: (serial: string, adbPort?: number | null) =>
    invoke<MobileActionResult>("disable_android_usb_proxy", {
      serial,
      adbPort: adbPort ?? null,
    }),
  toggleAndroidVpnTunnel: (
    serial: string,
    enable: boolean,
    adbPort?: number | null,
  ) =>
    invoke<MobileActionResult>("toggle_android_vpn_tunnel", {
      serial,
      enable,
      adbPort: adbPort ?? null,
    }),
  installAndroidRootCa: (serial: string, adbPort?: number | null) =>
    invoke<MobileActionResult>("install_android_root_ca", {
      serial,
      adbPort: adbPort ?? null,
    }),
  uninstallAndroidRootCa: (serial: string, adbPort?: number | null) =>
    invoke<MobileActionResult>("uninstall_android_root_ca", {
      serial,
      adbPort: adbPort ?? null,
    }),
  inspectIosCapture: () =>
    desktop
      ? invoke<IosCaptureEnvironment>("inspect_ios_capture")
      : Promise.resolve({
          isMacos: false,
          simctlAvailable: false,
          rvictlAvailable: false,
          bootedSimulators: [],
        } satisfies IosCaptureEnvironment),
  installIosSimulatorCa: (udid: string) =>
    invoke<MobileActionResult>("install_ios_simulator_ca", { udid }),
};
