import { QueryClientProvider } from "@tanstack/react-query";
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { invoke } from "@tauri-apps/api/core";
import { beforeEach, expect, it, vi } from "vitest";
import { CursorGatewayPage } from "@/components/cursor-gateway/CursorGatewayPage";
import type {
  CatalogModelView,
  CatalogProviderView,
  CatalogView,
  CursorGatewayStatus,
  DiagnosticRecord,
} from "@/lib/api/cursorGateway";
import { createTestQueryClient } from "../utils/testQueryClient";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@/lib/toast", () => ({
  toast: { success: vi.fn(), error: vi.fn() },
}));
vi.mock("react-i18next", () => ({
  useTranslation: () => ({
    t: (key: string, params?: Record<string, unknown>) =>
      params ? `${key} ${JSON.stringify(params)}` : key,
  }),
}));

const baseStatus: CursorGatewayStatus = {
  caExists: true,
  caTrusted: true,
  settings: "disabled",
  settingsExists: false,
  conflicts: [],
  pendingRestore: false,
  legacyHttp2Managed: false,
  proxyRunning: false,
  proxyUrl: null,
  modelCount: 0,
  lifecycle: "providers_configured",
  cursorInstalled: true,
  lastRestoredAt: null,
  networkPreference: "http2_default",
  cursorSettingsPath: "/tmp/cursor/settings.json",
  manualRecovery: "manual recovery",
};

function model(
  overrides: Partial<CatalogModelView> & { entryId: string; id: string },
): CatalogModelView {
  return {
    providerId: "prov-a",
    providerName: "Alpha",
    clientModelId: overrides.id,
    displayName: overrides.id,
    upstreamModel: `${overrides.id}-upstream`,
    enabled: true,
    order: 0,
    notes: "",
    contextWindow: null,
    maxOutputTokens: null,
    reasoningEffort: null,
    capabilities: {},
    discovered: false,
    availability: "available",
    effective: true,
    excludedReason: null,
    ...overrides,
  };
}

function provider(
  overrides: Partial<CatalogProviderView> = {},
): CatalogProviderView {
  const models = overrides.models ?? [
    model({ entryId: "entry-1", id: "alpha-one" }),
    model({
      entryId: "entry-2",
      id: "alpha-two",
      enabled: false,
      effective: false,
      excludedReason: "model_disabled",
    }),
  ];
  return {
    id: "prov-a",
    name: "Alpha",
    protocol: "openai_chat",
    baseUrl: "https://api.alpha.test/v1",
    fullUrl: false,
    enabled: true,
    preset: "custom",
    revision: 3,
    hasApiKey: true,
    lastSyncStatus: "never",
    lastSyncError: null,
    models,
    effectiveModelCount: models.filter((m) => m.effective).length,
    excludedReason: null,
    discovery: null,
    ...overrides,
  };
}

function catalog(overrides: Partial<CatalogView> = {}): CatalogView {
  const providers = overrides.providers ?? [provider()];
  const selectedCount =
    overrides.selectedCount ??
    providers.reduce(
      (total, p) => total + p.models.filter((m) => m.effective).length,
      0,
    );
  return {
    revision: "rev-1",
    providers,
    selectedCount,
    aliasConflicts: [],
    excluded: [],
    migrationNeeded: false,
    legacyHttp2Managed: false,
    presets: [],
    ...overrides,
  };
}

const diagnosticsRecord: DiagnosticRecord = {
  id: "d-1",
  timestamp: "2026-12-27T08:00:00Z",
  kind: "client_request",
  platform: "windows",
  cursorVersion: null,
  windowKind: "unknown",
  accountState: "unknown",
  providerId: "prov-a",
  providerName: "Alpha",
  protocol: "openai_chat",
  modelId: "alpha-one",
  upstreamModel: "alpha-one-upstream",
  networkPreference: "http2_default",
  upstreamProtocol: "http/2",
  clientProtocol: "h2",
  requestSource: "local_gateway",
  result: "ok",
  errorKind: null,
  httpStatus: 200,
  inputTokens: 12,
  outputTokens: 4,
  cacheReadTokens: 8,
  cacheCreationTokens: null,
  reasoningTokens: null,
  durationMs: 120,
  detail: null,
};

interface BackendOptions {
  status?: CursorGatewayStatus;
  catalog?: CatalogView;
  diagnostics?: DiagnosticRecord[];
  migrationPreview?: Record<string, unknown>;
}

function mockBackend(options: BackendOptions = {}) {
  let currentStatus = options.status ?? baseStatus;
  let currentCatalog = options.catalog ?? catalog();
  const invoked: Array<{ command: string; args?: unknown }> = [];

  vi.mocked(invoke).mockImplementation(
    async (command: string, args?: unknown) => {
      invoked.push({ command, args });
      switch (command) {
        case "cursor_gateway_status":
          return currentStatus;
        case "cursor_gateway_account_status":
          return {
            enabled: false,
            dbPath: "",
            dbExists: false,
            injected: false,
            localTokenPresent: false,
            realAccountPresent: false,
            journalPending: false,
            journalConflicts: [],
          };
        case "cursor_gateway_feature_settings":
          return {
            tab: { mode: "official" },
            commit: null,
            molten: { remote_url: null, max_concurrency: 4, timeout_ms: 30000 },
            auto_update: null,
          };
        case "cursor_gateway_save_feature_settings":
          return (args as { settings: unknown }).settings;
        case "cursor_gateway_set_account_simulation":
          return {
            enabled: Boolean((args as { enabled?: boolean })?.enabled),
            dbPath: "",
            dbExists: false,
            injected: false,
            localTokenPresent: false,
            realAccountPresent: false,
            journalPending: false,
            journalConflicts: [],
          };
        case "cursor_catalog_view":
          return currentCatalog;
        case "cursor_gateway_diagnostics":
          return options.diagnostics ?? [];
        case "cursor_gateway_migration_preview":
          return (
            options.migrationPreview ?? {
              needed: false,
              legacyProviders: [],
              currentProviderId: null,
              currentProviderValid: false,
              aliasConflicts: [],
              legacyProjectionOrphans: [],
              takeoverEnabled: false,
              rollbackPointExists: false,
              canApply: false,
              notes: [],
            }
          );
        case "cursor_gateway_enable":
          currentStatus = {
            ...currentStatus,
            settings: "applied",
            proxyRunning: true,
            proxyUrl: "http://127.0.0.1:38471",
            lifecycle: "takeover_enabled",
            modelCount: currentCatalog.selectedCount,
          };
          return currentStatus;
        case "cursor_gateway_disable":
        case "cursor_gateway_disable_force":
          currentStatus = {
            ...currentStatus,
            settings: "disabled",
            conflicts: [],
            pendingRestore: false,
            proxyRunning: false,
            proxyUrl: null,
            lifecycle: "restored",
            lastRestoredAt: "2026-12-27T08:30:00Z",
          };
          return currentStatus;
        case "cursor_catalog_set_model_enabled": {
          const payload = (
            args as { payload: { entryId: string; enabled: boolean } }
          ).payload;
          currentCatalog = {
            ...currentCatalog,
            providers: currentCatalog.providers.map((p) => ({
              ...p,
              models: p.models.map((m) =>
                m.entryId === payload.entryId
                  ? {
                      ...m,
                      enabled: payload.enabled,
                      effective: payload.enabled,
                      clientModelId: payload.enabled ? m.id : null,
                      excludedReason: payload.enabled ? null : "model_disabled",
                    }
                  : m,
              ),
              revision: p.revision + 1,
            })),
            selectedCount: currentCatalog.selectedCount === 1 ? 2 : 1,
          };
          return currentCatalog;
        }
        case "cursor_gateway_migration_apply":
          return {
            migratedProviders: 2,
            revision: "rev-2",
            rollbackPointCreated: true,
            selectedModels: ["alpha-one"],
          };
        default:
          return undefined;
      }
    },
  );
  return { invoked };
}

function renderPage() {
  const client = createTestQueryClient();
  return render(
    <QueryClientProvider client={client}>
      <CursorGatewayPage />
    </QueryClientProvider>,
  );
}

beforeEach(() => {
  window.localStorage.clear();
  vi.clearAllMocks();
});

it("shows lifecycle state on the single provider surface without a direct/takeover switch", async () => {
  const { invoked } = mockBackend();
  renderPage();
  await waitFor(() =>
    expect(
      screen.getByText("cursorGateway.lifecycle.providers_configured"),
    ).toBeInTheDocument(),
  );
  // 页面固定走 CCS 本地路由：不再有直连/接管视图切换，也不在浏览时写客户端配置。
  expect(screen.queryByRole("tab")).not.toBeInTheDocument();
  await waitFor(() => expect(screen.getByText("Alpha")).toBeInTheDocument());
  expect(invoked.some((call) => call.command === "cursor_gateway_enable")).toBe(
    false,
  );
  expect(
    invoked.some((call) => call.command === "cursor_gateway_disable"),
  ).toBe(false);
  expect(
    screen.getByText("cursorGateway.mode.takeoverDescription"),
  ).toBeInTheDocument();
});

it("converts a config file only into a distinct state", async () => {
  mockBackend({
    status: {
      ...baseStatus,
      lifecycle: "config_only",
      settingsExists: true,
    },
    catalog: catalog({ providers: [], selectedCount: 0 }),
  });
  renderPage();
  await waitFor(() =>
    expect(
      screen.getByText("cursorGateway.lifecycle.config_only"),
    ).toBeInTheDocument(),
  );
  expect(
    screen.queryByText("cursorGateway.lifecycle.takeover_enabled"),
  ).not.toBeInTheDocument();
});

it("toggles a model through the versioned catalog command", async () => {
  const { invoked } = mockBackend();
  renderPage();
  const user = userEvent.setup();
  await waitFor(() => expect(screen.getByText("Alpha")).toBeInTheDocument());
  await user.click(screen.getByRole("button", { name: /Alpha/ }));

  const boxes = await screen.findAllByRole("checkbox", {
    name: /cursorGateway\.models\.toggleAria/,
  });
  expect(boxes[0]).toBeChecked();
  await user.click(boxes[1]);
  await waitFor(() =>
    expect(
      invoked.find(
        (call) => call.command === "cursor_catalog_set_model_enabled",
      ),
    ).toBeDefined(),
  );
  const call = invoked.find(
    (item) => item.command === "cursor_catalog_set_model_enabled",
  );
  expect((call?.args as { payload: unknown }).payload).toMatchObject({
    providerId: "prov-a",
    entryId: "entry-2",
    enabled: true,
  });
});

it("previews selected models and enables takeover only after confirmation", async () => {
  const { invoked } = mockBackend();
  renderPage();
  const user = userEvent.setup();
  await waitFor(() =>
    expect(
      screen.getByText(/cursorGateway\.actions\.previewSelected/),
    ).toBeInTheDocument(),
  );
  await user.click(
    screen.getByRole("button", {
      name: /cursorGateway\.actions\.previewSelected/,
    }),
  );
  await waitFor(() =>
    expect(screen.getByText("cursorGateway.preview.title")).toBeInTheDocument(),
  );
  expect(
    screen.getByText("cursorGateway.preview.willPublish"),
  ).toBeInTheDocument();
  expect(invoked.some((call) => call.command === "cursor_gateway_enable")).toBe(
    false,
  );

  await user.click(
    screen.getByRole("button", { name: "cursorGateway.preview.confirmEnable" }),
  );
  await waitFor(() =>
    expect(
      invoked.some((call) => call.command === "cursor_gateway_enable"),
    ).toBe(true),
  );
  await waitFor(() =>
    expect(
      screen.getByText("cursorGateway.lifecycle.takeover_enabled"),
    ).toBeInTheDocument(),
  );
});

it("shows conflict keys and offers force restore without overwriting silently", async () => {
  const { invoked } = mockBackend({
    status: {
      ...baseStatus,
      settings: "conflict",
      conflicts: ["http.proxy", "http.proxySupport"],
      pendingRestore: true,
      lifecycle: "pending_restore",
      proxyRunning: true,
      proxyUrl: "http://127.0.0.1:38471",
      settingsExists: true,
    },
  });
  renderPage();
  const user = userEvent.setup();
  await waitFor(() =>
    expect(
      screen.getAllByText(/pendingRestore.*http\.proxy, http\.proxySupport/)
        .length,
    ).toBeGreaterThan(0),
  );
  const forceButtons = screen.getAllByRole("button", {
    name: "cursorGateway.actions.forceRestore",
  });
  expect(
    invoked.some((call) => call.command === "cursor_gateway_disable_force"),
  ).toBe(false);
  await user.click(forceButtons[0]);
  await waitFor(() =>
    expect(
      invoked.some((call) => call.command === "cursor_gateway_disable_force"),
    ).toBe(true),
  );
});

it("shows redacted diagnostics with client and upstream protocol evidence", async () => {
  mockBackend({ diagnostics: [diagnosticsRecord] });
  renderPage();
  const user = userEvent.setup();
  await waitFor(() =>
    expect(
      screen.getByText("cursorGateway.lifecycle.providers_configured"),
    ).toBeInTheDocument(),
  );
  // 状态卡与头部各有一个入口，任一都能打开诊断抽屉。
  await user.click(
    screen.getAllByRole("button", {
      name: "cursorGateway.actions.diagnostics",
    })[0],
  );
  await waitFor(() =>
    expect(
      screen.getByText("cursorGateway.diagnostics.title"),
    ).toBeInTheDocument(),
  );
  await waitFor(() =>
    expect(
      screen.getByText("alpha-one → alpha-one-upstream"),
    ).toBeInTheDocument(),
  );
  expect(
    screen.getByText(/cursorGateway\.diagnostics\.clientProtocol.*"h2"/),
  ).toBeInTheDocument();
  expect(
    screen.getByText(/cursorGateway\.diagnostics\.upstreamProtocol.*http\/2/),
  ).toBeInTheDocument();
  // 网络偏好与协议说明（上游 HTTP/2 不能代替客户端证据）。
  expect(
    screen.getByText("cursorGateway.diagnostics.protocolHint"),
  ).toBeInTheDocument();
});

it("previews legacy migration and applies only with explicit confirmation", async () => {
  const { invoked } = mockBackend({
    status: { ...baseStatus, legacyHttp2Managed: true },
    catalog: catalog({ migrationNeeded: true }),
    migrationPreview: {
      needed: true,
      legacyProviders: [
        {
          providerId: "legacy-a",
          providerName: "Legacy Alpha",
          modelCount: 2,
          selectedModels: ["old-one"],
          unselectedModels: ["old-two"],
          protocol: "openai_chat",
          note: "legacy row",
        },
      ],
      currentProviderId: "legacy-a",
      currentProviderValid: true,
      aliasConflicts: [],
      legacyProjectionOrphans: [],
      takeoverEnabled: false,
      rollbackPointExists: false,
      canApply: true,
      notes: [],
    },
  });
  renderPage();
  const user = userEvent.setup();
  await waitFor(() =>
    expect(
      screen.getByText("cursorGateway.banners.migrationNeeded"),
    ).toBeInTheDocument(),
  );
  await user.click(
    screen.getByRole("button", { name: "cursorGateway.migration.open" }),
  );
  await waitFor(() =>
    expect(screen.getByText("Legacy Alpha")).toBeInTheDocument(),
  );
  expect(screen.getByText(/old-one/)).toBeInTheDocument();
  await user.click(
    screen.getByRole("button", { name: "cursorGateway.migration.apply" }),
  );
  await waitFor(() => {
    const call = invoked.find(
      (item) => item.command === "cursor_gateway_migration_apply",
    );
    expect(call).toBeDefined();
    expect((call?.args as { confirm: boolean }).confirm).toBe(true);
  });
});
