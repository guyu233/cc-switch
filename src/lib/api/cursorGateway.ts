/**
 * Cursor 接管（cursor_gateway）API
 *
 * 对接后端 `cursor_gateway::commands`：接管状态 / CA / 启停 / 自检 / 诊断 / 迁移，
 * 以及 Cursor 独立供应商与模型目录（版本化设置、稳定模型条目、修订号并发校验）。
 */

import { invoke } from "@tauri-apps/api/core";

export type CursorGatewaySettingsState =
  | "disabled"
  | "applied"
  | "pending_restore"
  | "conflict";

export type CursorLifecycle =
  | "not_installed"
  | "installed"
  | "config_only"
  | "providers_configured"
  | "takeover_enabled"
  | "runtime_error"
  | "pending_restore"
  | "restored";

export interface CursorGatewayStatus {
  caExists: boolean;
  caTrusted: boolean;
  settings: CursorGatewaySettingsState;
  settingsExists: boolean;
  conflicts: string[];
  pendingRestore: boolean;
  legacyHttp2Managed: boolean;
  proxyRunning: boolean;
  proxyUrl: string | null;
  modelCount: number;
  lifecycle: CursorLifecycle;
  cursorInstalled: boolean;
  lastRestoredAt: string | null;
  networkPreference: string;
  runtimeCounters?: {
    accountInterceptHits: number;
    accountLocalTokenHits: number;
    accountFreeCacheHits: number;
    accountStripeFreeHits: number;
    accountFallbackHits: number;
    agentV1RunRequests: number;
    agentV1RunWsUpgrades: number;
    ws404Responses: number;
  };
  cursorSettingsPath: string;
  manualRecovery: string;
}

export type CursorProtocol =
  | "openai_chat"
  | "openai_responses"
  | "anthropic_messages"
  | "gemini_native";

export interface CursorModelCapabilities {
  images?: boolean | null;
  thinking?: boolean | null;
  tools?: boolean | null;
  [key: string]: unknown;
}

export interface CursorDiscoveredModel {
  id: string;
  displayName?: string | null;
}

export interface CursorProviderDiscovery {
  baseUrl: string;
  credentialFingerprint: string;
  fetchedAt: string;
  lastSuccessAt?: string | null;
  models: CursorDiscoveredModel[];
  error?: string | null;
  stale: boolean;
}

export interface CatalogModelView {
  providerId: string;
  providerName: string;
  entryId: string;
  id: string;
  clientModelId: string | null;
  displayName: string;
  upstreamModel: string;
  enabled: boolean;
  order: number;
  notes: string;
  contextWindow: number | null;
  maxOutputTokens: number | null;
  reasoningEffort: string | null;
  capabilities: CursorModelCapabilities;
  discovered: boolean;
  availability: string;
  effective: boolean;
  excludedReason: string | null;
}

export interface CatalogProviderView {
  id: string;
  name: string;
  protocol: CursorProtocol;
  baseUrl: string;
  fullUrl: boolean;
  enabled: boolean;
  preset: string;
  revision: number;
  hasApiKey: boolean;
  lastSyncStatus: string;
  lastSyncError: string | null;
  models: CatalogModelView[];
  effectiveModelCount: number;
  excludedReason: string | null;
  discovery: CursorProviderDiscovery | null;
}

export interface ResolvedAlias {
  providerId: string;
  entryId: string;
  clientModelId: string;
}

export interface AliasConflict {
  alias: string;
  sources: string[];
  resolved: ResolvedAlias[];
}

export interface ExcludedEntry {
  providerId: string;
  providerName: string;
  modelId: string | null;
  reason: string;
}

export interface ProtocolPreset {
  key: string;
  protocol: CursorProtocol;
  baseUrl: string;
  fullUrl: boolean;
}

export interface CatalogView {
  revision: string;
  providers: CatalogProviderView[];
  selectedCount: number;
  aliasConflicts: AliasConflict[];
  excluded: ExcludedEntry[];
  migrationNeeded: boolean;
  legacyHttp2Managed: boolean;
  presets: ProtocolPreset[];
}

export interface DiagnosticRecord {
  id: string;
  timestamp: string;
  kind: string;
  platform: string;
  cursorVersion: string | null;
  windowKind: string;
  accountState: string;
  providerId: string | null;
  providerName: string | null;
  protocol: string | null;
  modelId: string | null;
  upstreamModel: string | null;
  networkPreference: string;
  upstreamProtocol: string;
  clientProtocol: string;
  requestSource: string;
  result: string;
  errorKind: string | null;
  httpStatus: number | null;
  inputTokens: number | null;
  outputTokens: number | null;
  cacheReadTokens: number | null;
  cacheCreationTokens: number | null;
  reasoningTokens: number | null;
  durationMs: number | null;
  detail: string | null;
}

export interface CursorBatchTestResult {
  results: CursorTestResult[];
  total: number;
  passed: number;
  failed: number;
}

export interface CursorTabProbeResult {
  url: string;
  ok: boolean;
  status: number | null;
  latencyMs: number;
  error: string | null;
}

export interface CursorTestResult {
  ok: boolean;
  result: string;
  errorKind: string | null;
  message: string | null;
  httpStatus: number | null;
  durationMs: number;
  inputTokens: number | null;
  outputTokens: number | null;
  cacheReadTokens: number | null;
  cacheCreationTokens: number | null;
  reasoningTokens: number | null;
  upstreamProtocol: string;
  providerId: string;
  providerName: string;
  protocol: string;
  modelId: string;
  upstreamModel: string;
  testedAt: string;
}

export interface MigrationChange {
  providerId: string;
  providerName: string;
  modelCount: number;
  selectedModels: string[];
  unselectedModels: string[];
  protocol: string;
  note: string;
}

export interface MigrationPreview {
  needed: boolean;
  legacyProviders: MigrationChange[];
  currentProviderId: string | null;
  currentProviderValid: boolean;
  aliasConflicts: AliasConflict[];
  legacyProjectionOrphans: string[];
  takeoverEnabled: boolean;
  rollbackPointExists: boolean;
  canApply: boolean;
  notes: string[];
}

export interface MigrationResult {
  migratedProviders: number;
  revision: string;
  rollbackPointCreated: boolean;
  selectedModels: string[];
}

export interface CursorProviderPayload {
  id?: string;
  name: string;
  protocol?: CursorProtocol;
  baseUrl?: string;
  fullUrl?: boolean;
  enabled?: boolean;
  preset?: string;
  apiKey?: string;
  clearApiKey?: boolean;
  expectedRevision?: number;
}

export interface CursorModelUpsertPayload {
  providerId: string;
  entryId?: string;
  expectedRevision?: number;
  id?: string;
  displayName?: string;
  upstreamModel?: string;
  enabled?: boolean;
  notes?: string;
  contextWindow?: number | null;
  maxOutputTokens?: number | null;
  reasoningEffort?: string | null;
  capabilities?: {
    images?: boolean | null;
    thinking?: boolean | null;
    tools?: boolean | null;
  };
  discovered?: boolean;
}

/** 账号状态层（Q11 B）：本地模拟 Ultra，不写用量/账单、不改官方额度。 */
export interface CursorAccountState {
  enabled: boolean;
  dbPath: string;
  dbExists: boolean;
  injected: boolean;
  localTokenPresent: boolean;
  realAccountPresent: boolean;
  journalPending: boolean;
  journalConflicts: string[];
}

export interface CursorAccountRestoreReport {
  restored: boolean;
  note: string | null;
  conflicts: string[];
  restoredKeys: string[];
}

export type CursorTabMode =
  | { mode: "official" }
  | { mode: "public_pool"; nodes: string[]; sticky?: string | null }
  | { mode: "custom"; url: string };

export interface CursorCommitConfig {
  provider_id: string;
  model_id: string;
  prompt_language: string;
}

export interface CursorFeatureSettings {
  tab: CursorTabMode;
  commit: CursorCommitConfig | null;
  molten: {
    remote_url: string | null;
    max_concurrency: number;
    timeout_ms: number;
  };
  auto_update: boolean | null;
}

export interface CursorTestRequest {
  clientModelId?: string;
  providerId?: string;
  entryId?: string;
}

function normalizeError(error: unknown): Error {
  return error instanceof Error ? error : new Error(String(error));
}

async function call<T>(
  command: string,
  args?: Record<string, unknown>,
): Promise<T> {
  try {
    return await invoke<T>(command, args);
  } catch (error) {
    throw normalizeError(error);
  }
}

export const cursorGatewayApi = {
  // 接管与诊断
  status: () => call<CursorGatewayStatus>("cursor_gateway_status"),
  installCa: () => call<void>("cursor_gateway_install_ca"),
  regenerateCa: () => call<void>("cursor_gateway_regenerate_ca"),
  removeCa: () => call<void>("cursor_gateway_remove_ca"),
  exportCa: () => call<string>("cursor_gateway_export_ca"),
  cursorRunning: () => call<boolean>("cursor_gateway_cursor_running"),
  restartCursor: () => call<void>("cursor_gateway_restart_cursor"),
  enable: () => call<CursorGatewayStatus>("cursor_gateway_enable"),
  disable: () => call<CursorGatewayStatus>("cursor_gateway_disable"),
  disableForce: () => call<CursorGatewayStatus>("cursor_gateway_disable_force"),
  selfCheck: () => call<DiagnosticRecord>("cursor_gateway_self_check"),
  diagnostics: (limit?: number) =>
    call<DiagnosticRecord[]>("cursor_gateway_diagnostics", { limit }),
  clearDiagnostics: () => call<void>("cursor_gateway_clear_diagnostics"),
  exportReport: () => call<string>("cursor_gateway_export_report"),

  // 目录
  catalogView: () => call<CatalogView>("cursor_catalog_view"),
  protocolPresets: () =>
    call<ProtocolPreset[]>("cursor_catalog_protocol_presets"),
  saveProvider: (payload: CursorProviderPayload) =>
    call<CatalogView>("cursor_catalog_save_provider", { payload }),
  setProviderEnabled: (payload: {
    providerId: string;
    enabled: boolean;
    expectedRevision?: number;
  }) => call<CatalogView>("cursor_catalog_set_provider_enabled", { payload }),
  deleteProvider: (providerId: string) =>
    call<CatalogView>("cursor_catalog_delete_provider", { providerId }),
  upsertModel: (payload: CursorModelUpsertPayload) =>
    call<CatalogView>("cursor_catalog_upsert_model", { payload }),
  setModelEnabled: (payload: {
    providerId: string;
    entryId?: string;
    enabled: boolean;
    expectedRevision?: number;
  }) => call<CatalogView>("cursor_catalog_set_model_enabled", { payload }),
  deleteModel: (payload: {
    providerId: string;
    entryId: string;
    expectedRevision?: number;
  }) => call<CatalogView>("cursor_catalog_delete_model", { payload }),
  discover: (providerId: string) =>
    call<CursorProviderDiscovery>("cursor_catalog_discover", {
      payload: { providerId },
    }),
  testModel: (request: CursorTestRequest) =>
    call<CursorTestResult>("cursor_catalog_test_model", { request }),
  batchTest: (providerId?: string) =>
    call<CursorBatchTestResult>("cursor_catalog_batch_test", {
      request: providerId ? { providerId } : {},
    }),
  probeTabNodes: () =>
    call<CursorTabProbeResult[]>("cursor_tab_probe"),

  // 功能路由设置（TAB / Commit / Molten / 自动更新保留值）
  featureSettings: () =>
    call<CursorFeatureSettings>("cursor_gateway_feature_settings"),
  saveFeatureSettings: (settings: CursorFeatureSettings) =>
    call<CursorFeatureSettings>("cursor_gateway_save_feature_settings", {
      settings,
    }),

  // 旧原型迁移
  migrationPreview: () =>
    call<MigrationPreview>("cursor_gateway_migration_preview"),
  migrationApply: (confirm: boolean) =>
    call<MigrationResult>("cursor_gateway_migration_apply", { confirm }),
  migrationRollback: () => call<number>("cursor_gateway_migration_rollback"),

  // 账号状态层（Q11 B，默认关闭，界面标注「本地模拟」）
  accountStatus: () =>
    call<CursorAccountState>("cursor_gateway_account_status"),
  setAccountSimulation: (enabled: boolean) =>
    call<CursorAccountState>("cursor_gateway_set_account_simulation", {
      enabled,
    }),
  forceRestoreAccount: () =>
    call<CursorAccountRestoreReport>("cursor_gateway_force_restore_account"),
};
