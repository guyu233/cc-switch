/**
 * Cursor 接管 / 模型目录页
 *
 * - 顶部「直连 / 接管」是视图切换，不是生效开关：浏览、保存、取消都不会改变当前连接，
 *   只有「预览已选 → 启用接管」或「恢复直连」才会写 Cursor 的 settings.json。
 * - 左列：供应商（含「所有已选模型」跨供应商视图）；右列：模型目录（全部 / 已选、搜索、
 *   刷新候选、手动添加、勾选、测试、高级设置）。
 * - 诊断抽屉：实际状态、CA、网络偏好与实际协议、冲突键、手动恢复说明、脱敏诊断记录。
 * - 旧原型数据：只读扫描 → 差异预览 → 用户确认 → 写入 → 校验；提供回滚。
 */

import { useEffect, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  AlertTriangle,
  Check,
  Copy,
  Eye,
  Loader2,
  Pencil,
  Plus,
  RefreshCw,
  Search,
  Settings2,
  ShieldAlert,
  ShieldCheck,
  Trash2,
  Zap,
} from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Input, fieldClass } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import {
  Sheet,
  SheetBody,
  SheetContent,
  SheetDescription,
  SheetHeader,
  SheetTitle,
} from "@/components/ui/sheet";
import { Switch } from "@/components/ui/switch";
import {
  useClearCursorDiagnostics,
  useCursorAccountState,
  useCursorCatalogView,
  useCursorExportReport,
  useCursorGatewayDiagnostics,
  useCursorGatewayStatus,
  useCursorMigrationApply,
  useCursorMigrationPreview,
  useCursorMigrationRollback,
  useCursorSelfCheck,
  useDeleteCursorModel,
  useDeleteCursorProvider,
  useDiscoverCursorModels,
  useExportGatewayCa,
  useForceDisableCursorGateway,
  useForceRestoreCursorAccount,
  useInstallGatewayCa,
  useRemoveGatewayCa,
  useSaveCursorProvider,
  useSetCursorAccountSimulation,
  useSetCursorGatewayEnabled,
  useSetCursorModelEnabled,
  useSetCursorProviderEnabled,
  useTestCursorModel,
  useUpsertCursorModel,
} from "@/hooks/useCursorGateway";
import type {
  CatalogModelView,
  CatalogProviderView,
  CatalogView,
  CursorGatewayStatus,
  CursorModelCapabilities,
  CursorProtocol,
} from "@/lib/api/cursorGateway";
import { isWindows } from "@/lib/platform";

const VIEW_STORAGE_KEY = "ccswitch.cursor.view";
const CARD_CLASS = "rounded-xl border border-border bg-surface p-4";

type ViewMode = "direct" | "takeover";
type ModelFilter = "all" | "selected";

const PROTOCOLS: CursorProtocol[] = [
  "openai_chat",
  "openai_responses",
  "anthropic_messages",
  "gemini_native",
];

const REASON_LABELS: Record<string, string> = {
  model_disabled: "cursorGateway.modelStatus.model_disabled",
  provider_disabled: "cursorGateway.modelStatus.provider_disabled",
  missing_base_url: "cursorGateway.modelStatus.missing_base_url",
  invalid_base_url: "cursorGateway.modelStatus.invalid_base_url",
  missing_credentials: "cursorGateway.modelStatus.missing_credentials",
  no_models: "cursorGateway.modelStatus.no_models",
  missing_upstream_model: "cursorGateway.modelStatus.missing_upstream_model",
  missing_alias: "cursorGateway.modelStatus.missing_alias",
  invalid_settings: "cursorGateway.modelStatus.invalid_settings",
  provider_missing: "cursorGateway.modelStatus.provider_missing",
  excluded: "cursorGateway.modelStatus.excluded",
};

function readInitialView(): ViewMode {
  try {
    const saved = window.localStorage.getItem(VIEW_STORAGE_KEY);
    if (saved === "direct" || saved === "takeover") return saved;
  } catch {
    // 忽略存储不可用
  }
  return "direct";
}

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function lifecycleTone(lifecycle: CursorGatewayStatus["lifecycle"]): string {
  switch (lifecycle) {
    case "takeover_enabled":
      return "text-success-text";
    case "runtime_error":
    case "pending_restore":
      return "text-warning-text";
    default:
      return "text-fg-2";
  }
}

export function CursorGatewayPage() {
  const { t } = useTranslation();
  const statusQuery = useCursorGatewayStatus();
  const catalogQuery = useCursorCatalogView();
  const status = statusQuery.data;
  const catalog = catalogQuery.data;
  const [view, setView] = useState<ViewMode>(readInitialView);
  const [selectedProviderId, setSelectedProviderId] = useState<string | null>(
    null,
  );
  const [filter, setFilter] = useState<ModelFilter>("all");
  const [search, setSearch] = useState("");
  const [providerDialog, setProviderDialog] = useState<{
    open: boolean;
    provider?: CatalogProviderView;
  }>({ open: false });
  const [modelDialog, setModelDialog] = useState<{
    open: boolean;
    providerId: string;
    model?: CatalogModelView;
  } | null>(null);
  const [previewOpen, setPreviewOpen] = useState(false);
  const [diagnosticsOpen, setDiagnosticsOpen] = useState(false);
  const [migrationOpen, setMigrationOpen] = useState(false);

  const setEnabled = useSetCursorGatewayEnabled();
  const forceDisable = useForceDisableCursorGateway();
  const testModel = useTestCursorModel();

  useEffect(() => {
    try {
      window.localStorage.setItem(VIEW_STORAGE_KEY, view);
    } catch {
      // ignore
    }
  }, [view]);

  // 首次拿到状态且没有任何供应商数据时，优先停在接管视图的「添加供应商」入口。
  useEffect(() => {
    if (!catalog || !status) return;
    if (catalog.providers.length === 0 && view === "direct") {
      try {
        if (!window.localStorage.getItem(VIEW_STORAGE_KEY)) {
          setView("takeover");
        }
      } catch {
        // ignore
      }
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [catalog?.providers.length, status !== undefined]);

  const providers = useMemo(() => catalog?.providers ?? [], [catalog]);
  const selectedCount = catalog?.selectedCount ?? 0;
  const currentProvider = useMemo(
    () => providers.find((provider) => provider.id === selectedProviderId),
    [providers, selectedProviderId],
  );
  useEffect(() => {
    if (selectedProviderId && !currentProvider) {
      setSelectedProviderId(null);
    }
  }, [selectedProviderId, currentProvider]);

  const takeoverOn = Boolean(
    status?.proxyRunning && status?.settings === "applied",
  );
  const pendingRestore =
    status?.settings === "conflict" ||
    status?.settings === "pending_restore" ||
    (status?.proxyRunning && status?.settings !== "applied");
  const lifecycle = status?.lifecycle ?? "not_installed";
  const busy =
    setEnabled.isPending || forceDisable.isPending || statusQuery.isFetching;

  const refreshAll = () => {
    void statusQuery.refetch();
    void catalogQuery.refetch();
  };

  const allModels = useMemo(() => {
    const rows: Array<{
      provider: CatalogProviderView;
      model: CatalogModelView;
    }> = [];
    for (const provider of providers) {
      for (const model of provider.models) rows.push({ provider, model });
    }
    return rows;
  }, [providers]);

  const visibleModels = useMemo(() => {
    const needle = search.trim().toLowerCase();
    const matches = (model: CatalogModelView) => {
      if (!needle) return true;
      return (
        model.id.toLowerCase().includes(needle) ||
        model.displayName.toLowerCase().includes(needle) ||
        model.upstreamModel.toLowerCase().includes(needle) ||
        model.providerName.toLowerCase().includes(needle)
      );
    };
    if (currentProvider) {
      return currentProvider.models.filter((model) => {
        if (filter === "selected" && !model.enabled) return false;
        return matches(model);
      });
    }
    return allModels
      .filter(({ model }) => {
        if (filter === "selected" && !model.effective) return false;
        return matches(model);
      })
      .map(({ model }) => model);
  }, [allModels, currentProvider, filter, search]);

  const selectedModels = useMemo(
    () => allModels.filter(({ model }) => model.effective),
    [allModels],
  );

  return (
    <div
      id="main-content"
      className="min-h-0 flex-1 overflow-y-auto scroll-stable px-6 pb-12 pt-4"
    >
      <div className="mx-auto max-w-6xl space-y-4">
        {/* 顶部：视图（查看 ≠ 生效） */}
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div className="flex flex-wrap items-center gap-3">
            <div
              role="tablist"
              aria-label={t("cursorGateway.mode.switcherAria")}
              className="inline-flex rounded-lg border border-border bg-subtle p-0.5"
            >
              {(["direct", "takeover"] as const).map((item) => (
                <button
                  key={item}
                  type="button"
                  role="tab"
                  aria-selected={view === item}
                  className={`rounded-md px-3 py-1 text-sm font-medium transition-colors ${
                    view === item
                      ? "bg-surface text-fg-1 shadow-sm"
                      : "text-fg-3 hover:text-fg-1"
                  }`}
                  onClick={() => setView(item)}
                >
                  {t(`cursorGateway.mode.${item}`)}
                </button>
              ))}
            </div>
            {status && (
              <Badge
                variant="outline"
                className="h-6 px-2 text-badge font-medium"
              >
                <span className={lifecycleTone(lifecycle)}>
                  {t(`cursorGateway.lifecycle.${lifecycle}`)}
                </span>
              </Badge>
            )}
            {status?.proxyRunning && status.proxyUrl && (
              <span className="font-mono text-xs text-fg-3">
                {status.proxyUrl}
              </span>
            )}
          </div>
          <div className="flex flex-wrap items-center gap-2">
            <SelfCheckButton />
            <Button
              variant="neutral"
              size="compact"
              onClick={() => setDiagnosticsOpen(true)}
            >
              <ShieldCheck className="h-3.5 w-3.5" />
              {t("cursorGateway.actions.diagnostics")}
            </Button>
            <Button
              variant="quiet"
              size="icon-compact"
              aria-label={t("common.refresh")}
              disabled={statusQuery.isFetching || catalogQuery.isFetching}
              onClick={refreshAll}
            >
              <RefreshCw
                className={
                  statusQuery.isFetching || catalogQuery.isFetching
                    ? "h-4 w-4 animate-spin"
                    : "h-4 w-4"
                }
              />
            </Button>
          </div>
        </div>

        {status?.lifecycle === "not_installed" && (
          <Banner tone="off" text={t("cursorGateway.banners.notInstalled")} />
        )}
        {status?.lifecycle === "runtime_error" && (
          <Banner
            tone="warn"
            text={t("cursorGateway.banners.runtimeError")}
            action={
              <Button
                variant="neutral"
                size="compact"
                disabled={busy}
                onClick={() => setEnabled.mutate(false)}
              >
                {t("cursorGateway.actions.restoreDirect")}
              </Button>
            }
          />
        )}
        {pendingRestore && (
          <Banner
            tone="warn"
            text={t("cursorGateway.banners.pendingRestore", {
              keys: (status?.conflicts ?? []).join(", ") || "—",
            })}
            action={
              <div className="flex gap-2">
                <Button
                  variant="neutral"
                  size="compact"
                  disabled={busy}
                  onClick={() => setEnabled.mutate(false)}
                >
                  {t("cursorGateway.actions.retryRestore")}
                </Button>
                <Button
                  variant="outline"
                  size="compact"
                  disabled={busy}
                  onClick={() => forceDisable.mutate()}
                >
                  {t("cursorGateway.actions.forceRestore")}
                </Button>
              </div>
            }
          />
        )}
        {catalog?.migrationNeeded && (
          <Banner
            tone="warn"
            text={t("cursorGateway.banners.migrationNeeded")}
            action={
              <Button
                variant="neutral"
                size="compact"
                onClick={() => setMigrationOpen(true)}
              >
                {t("cursorGateway.migration.open")}
              </Button>
            }
          />
        )}

        <AccountSimulationCard />

        {view === "direct" ? (
          <DirectView
            status={status}
            busy={busy}
            onRestore={() => setEnabled.mutate(false)}
            onOpenDiagnostics={() => setDiagnosticsOpen(true)}
          />
        ) : (
          <div className="space-y-3">
            <p className="text-sm text-fg-2">
              {t("cursorGateway.mode.takeoverDescription")}
            </p>
            <div className="grid grid-cols-1 gap-4 lg:grid-cols-[220px_minmax(0,1fr)]">
              {/* 左列：供应商列表 */}
              <aside
                className="space-y-2"
                aria-label={t("cursorGateway.providers.title")}
              >
                <button
                  type="button"
                  aria-pressed={selectedProviderId === null}
                  onClick={() => setSelectedProviderId(null)}
                  className={`flex w-full items-center justify-between rounded-lg border px-3 py-2 text-start text-sm ${
                    selectedProviderId === null
                      ? "border-ring bg-subtle"
                      : "border-border bg-surface hover:bg-subtle"
                  }`}
                >
                  <span className="truncate font-medium text-fg-1">
                    {t("cursorGateway.providers.allSelected")}
                  </span>
                  <span className="text-xs text-fg-3">{selectedCount}</span>
                </button>
                {providers.map((provider) => {
                  const selectedInProvider = provider.models.filter(
                    (model) => model.effective,
                  ).length;
                  return (
                    <button
                      key={provider.id}
                      type="button"
                      aria-pressed={selectedProviderId === provider.id}
                      onClick={() => setSelectedProviderId(provider.id)}
                      className={`flex w-full items-center justify-between gap-2 rounded-lg border px-3 py-2 text-start text-sm ${
                        selectedProviderId === provider.id
                          ? "border-ring bg-subtle"
                          : "border-border bg-surface hover:bg-subtle"
                      }`}
                    >
                      <span className="min-w-0">
                        <span className="block truncate font-medium text-fg-1">
                          {provider.name}
                        </span>
                        <span className="block truncate text-xs text-fg-3">
                          {provider.enabled
                            ? `${selectedInProvider} / ${provider.models.length}`
                            : t("cursorGateway.providers.disabled")}
                        </span>
                      </span>
                    </button>
                  );
                })}
                {providers.length === 0 && (
                  <p className="rounded-lg border border-dashed border-border px-3 py-2 text-xs text-fg-3">
                    {t("cursorGateway.providers.noProvidersHint")}
                  </p>
                )}
                <Button
                  variant="neutral"
                  size="compact"
                  className="w-full justify-center"
                  onClick={() => setProviderDialog({ open: true })}
                >
                  <Plus className="h-3.5 w-3.5" />
                  {t("cursorGateway.actions.addProvider")}
                </Button>
              </aside>

              {/* 右列：模型目录 */}
              <section
                className={`${CARD_CLASS} min-w-0 space-y-3`}
                aria-label={t("cursorGateway.models.title")}
              >
                {currentProvider ? (
                  <ProviderDetail
                    provider={currentProvider}
                    filter={filter}
                    onFilterChange={setFilter}
                    search={search}
                    onSearchChange={setSearch}
                    visibleModels={visibleModels}
                    onEditProvider={() =>
                      setProviderDialog({
                        open: true,
                        provider: currentProvider,
                      })
                    }
                    onAddModel={() =>
                      setModelDialog({
                        open: true,
                        providerId: currentProvider.id,
                      })
                    }
                    onEditModel={(model) =>
                      setModelDialog({
                        open: true,
                        providerId: currentProvider.id,
                        model,
                      })
                    }
                    onTestModel={(model) =>
                      testModel.mutate(
                        model.effective && model.clientModelId
                          ? { clientModelId: model.clientModelId }
                          : {
                              providerId: model.providerId,
                              entryId: model.entryId,
                            },
                      )
                    }
                    testing={
                      testModel.isPending ? (testModel.variables ?? null) : null
                    }
                  />
                ) : (
                  <AllSelectedDetail
                    selectedModels={selectedModels}
                    filter={filter}
                    onFilterChange={setFilter}
                    search={search}
                    onSearchChange={setSearch}
                    visibleModels={visibleModels}
                    onEditModel={(model) =>
                      setModelDialog({
                        open: true,
                        providerId: model.providerId,
                        model,
                      })
                    }
                    onTestModel={(model) =>
                      testModel.mutate(
                        model.effective && model.clientModelId
                          ? { clientModelId: model.clientModelId }
                          : {
                              providerId: model.providerId,
                              entryId: model.entryId,
                            },
                      )
                    }
                    testing={
                      testModel.isPending ? (testModel.variables ?? null) : null
                    }
                  />
                )}
              </section>
            </div>

            {/* 底部动作：预览已选 / 启用接管 / 恢复直连 */}
            <div className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-border bg-surface px-4 py-3">
              <div className="text-xs text-fg-3">
                {catalog?.revision
                  ? t("cursorGateway.preview.revision", {
                      revision: catalog.revision,
                    })
                  : ""}
                {catalog && catalog.aliasConflicts.length > 0 && (
                  <span className="ms-2 inline-flex items-center gap-1 text-warning-text">
                    <AlertTriangle className="h-3.5 w-3.5" />
                    {t("cursorGateway.models.aliasConflicts", {
                      count: catalog.aliasConflicts.length,
                    })}
                  </span>
                )}
              </div>
              <div className="flex flex-wrap items-center gap-2">
                <Button
                  variant="neutral"
                  size="compact"
                  disabled={selectedCount === 0 && !takeoverOn}
                  onClick={() => setPreviewOpen(true)}
                >
                  <Eye className="h-3.5 w-3.5" />
                  {t("cursorGateway.actions.previewSelected", {
                    count: selectedCount,
                  })}
                </Button>
                {takeoverOn ? (
                  <Button
                    variant="outline"
                    size="compact"
                    disabled={busy}
                    onClick={() => setEnabled.mutate(false)}
                  >
                    {t("cursorGateway.actions.restoreDirect")}
                  </Button>
                ) : (
                  <Button
                    variant="solid"
                    size="compact"
                    disabled={busy || selectedCount === 0}
                    onClick={() => setPreviewOpen(true)}
                  >
                    <Zap className="h-3.5 w-3.5" />
                    {t("cursorGateway.actions.enableTakeover")}
                  </Button>
                )}
              </div>
            </div>
          </div>
        )}
      </div>

      {providerDialog.open && (
        <ProviderDialog
          provider={providerDialog.provider}
          presets={catalog?.presets ?? []}
          onClose={() => setProviderDialog({ open: false })}
        />
      )}
      {modelDialog?.open && (
        <ModelDialog
          provider={providers.find((p) => p.id === modelDialog.providerId)}
          model={modelDialog.model}
          onClose={() => setModelDialog(null)}
        />
      )}
      {previewOpen && (
        <PreviewDialog
          catalog={catalog ?? null}
          takeoverOn={takeoverOn}
          caTrusted={status?.caTrusted ?? false}
          onClose={() => setPreviewOpen(false)}
          onConfirm={(onDone) => {
            setEnabled.mutate(true, {
              onSuccess: () => {
                setPreviewOpen(false);
                onDone?.();
              },
            });
          }}
        />
      )}
      <DiagnosticsSheet
        open={diagnosticsOpen}
        onOpenChange={setDiagnosticsOpen}
      />
      {migrationOpen && (
        <MigrationDialog onClose={() => setMigrationOpen(false)} />
      )}
    </div>
  );
}

function Banner({
  tone,
  text,
  action,
}: {
  tone: "warn" | "off";
  text: string;
  action?: React.ReactNode;
}) {
  const toneClass =
    tone === "warn"
      ? "border-warning-border bg-warning-bg text-warning-text"
      : "border-border bg-subtle text-fg-2";
  return (
    <div
      className={`flex flex-wrap items-center justify-between gap-3 rounded-lg border px-3 py-2 text-sm ${toneClass}`}
    >
      <span className="inline-flex items-start gap-2">
        {tone === "warn" && (
          <AlertTriangle className="mt-0.5 h-4 w-4 shrink-0" />
        )}
        {text}
      </span>
      {action}
    </div>
  );
}

function SelfCheckButton() {
  const { t } = useTranslation();
  const selfCheck = useCursorSelfCheck();
  return (
    <Button
      variant="neutral"
      size="compact"
      disabled={selfCheck.isPending}
      onClick={() => selfCheck.mutate()}
    >
      {selfCheck.isPending ? (
        <Loader2 className="h-3.5 w-3.5 animate-spin" />
      ) : (
        <Zap className="h-3.5 w-3.5" />
      )}
      {t("cursorGateway.actions.checkStatus")}
    </Button>
  );
}

/**
 * 账号状态层（Q11 B）：默认关闭，界面明确标注「本地模拟」。
 * 只模拟 Cursor 客户端的本地账号状态与账号/用量查询响应，
 * 不写入用量页/账单页，也不改写官方额度。
 */
function AccountSimulationCard() {
  const { t } = useTranslation();
  const accountQuery = useCursorAccountState();
  const setSimulation = useSetCursorAccountSimulation();
  const forceRestore = useForceRestoreCursorAccount();
  const state = accountQuery.data;
  if (!state) return null;
  return (
    <section
      className={CARD_CLASS}
      aria-label={t("cursorGateway.account.title")}
    >
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div className="min-w-0 space-y-1">
          <div className="flex flex-wrap items-center gap-2">
            <h2 className="text-sm font-medium text-fg-1">
              {t("cursorGateway.account.title")}
            </h2>
            <Badge
              variant="outline"
              className="h-6 px-2 text-badge font-medium"
            >
              {t("cursorGateway.account.label")}
            </Badge>
          </div>
          <p className="text-xs text-fg-3">
            {t("cursorGateway.account.description")}
          </p>
        </div>
        <div className="flex shrink-0 items-center gap-3">
          {state.journalPending && (
            <Button
              variant="outline"
              size="compact"
              disabled={forceRestore.isPending}
              onClick={() => forceRestore.mutate()}
            >
              {t("cursorGateway.account.forceRestore")}
            </Button>
          )}
          <Switch
            checked={state.enabled}
            disabled={setSimulation.isPending || accountQuery.isFetching}
            aria-label={t("cursorGateway.account.title")}
            onCheckedChange={(checked) => setSimulation.mutate(checked)}
          />
        </div>
      </div>
      <div className="mt-3 flex flex-wrap gap-x-4 gap-y-1 text-xs text-fg-3">
        <span>
          {state.enabled
            ? t("cursorGateway.account.stateEnabled")
            : t("cursorGateway.account.stateDisabled")}
        </span>
        {state.injected && <span>{t("cursorGateway.account.injected")}</span>}
        {state.realAccountPresent && (
          <span>{t("cursorGateway.account.realAccount")}</span>
        )}
        {state.journalPending && (
          <span>{t("cursorGateway.account.journalPending")}</span>
        )}
      </div>
    </section>
  );
}

function DirectView({
  status,
  busy,
  onRestore,
  onOpenDiagnostics,
}: {
  status?: CursorGatewayStatus;
  busy: boolean;
  onRestore: () => void;
  onOpenDiagnostics: () => void;
}) {
  const { t } = useTranslation();
  const applied = status?.settings === "applied";
  return (
    <div className="space-y-3">
      <section className={CARD_CLASS}>
        <div className="flex flex-wrap items-start justify-between gap-3">
          <div className="space-y-1">
            <h2 className="text-heading-sm font-semibold text-fg-1">
              {t("cursorGateway.mode.directTitle")}
            </h2>
            <p className="text-sm text-fg-2">
              {t("cursorGateway.mode.directDescription")}
            </p>
          </div>
          <div className="flex flex-wrap gap-2">
            {status?.caTrusted ? null : <CaInstallButton small />}
            {applied || status?.proxyRunning ? (
              <Button
                variant="outline"
                size="compact"
                disabled={busy}
                onClick={onRestore}
              >
                {t("cursorGateway.actions.restoreDirect")}
              </Button>
            ) : null}
          </div>
        </div>

        <dl className="mt-4 grid grid-cols-1 gap-3 text-sm sm:grid-cols-3">
          <InfoCell
            label={t("cursorGateway.status.connection")}
            value={
              applied
                ? t("cursorGateway.lifecycle.takeover_enabled")
                : status?.proxyRunning
                  ? t("cursorGateway.lifecycle.runtime_error")
                  : t("cursorGateway.mode.direct")
            }
          />
          <InfoCell
            label={t("cursorGateway.status.networkPreference")}
            value={t(
              `cursorGateway.networkPreference.${status?.networkPreference ?? "unknown"}`,
              { defaultValue: status?.networkPreference ?? "unknown" },
            )}
          />
          <InfoCell
            label={t("cursorGateway.status.publishedModels")}
            value={t("cursorGateway.status.modelCount", {
              count: status?.modelCount ?? 0,
            })}
          />
        </dl>

        <div className="mt-4 flex flex-wrap items-center gap-2">
          <Button variant="quiet" size="compact" onClick={onOpenDiagnostics}>
            {t("cursorGateway.actions.diagnostics")}
          </Button>
          {status?.lastRestoredAt && (
            <span className="text-xs text-fg-3">
              {t("cursorGateway.status.lastRestoredAt", {
                time: status.lastRestoredAt,
              })}
            </span>
          )}
        </div>
      </section>
      <p className="text-xs text-fg-3">{t("cursorGateway.footnote")}</p>
      {!isWindows() && (
        <p className="text-xs text-fg-3" data-testid="cursor-platform-note">
          {t("cursorGateway.platformNote")}
        </p>
      )}
    </div>
  );
}

function InfoCell({ label, value }: { label: string; value: string }) {
  return (
    <div className="flex flex-col gap-1 rounded-lg border border-border px-3 py-2">
      <dt className="text-xs text-fg-3">{label}</dt>
      <dd className="text-fg-1">{value}</dd>
    </div>
  );
}

function CaInstallButton({ small = false }: { small?: boolean }) {
  const { t } = useTranslation();
  const installCa = useInstallGatewayCa();
  return (
    <Button
      variant="neutral"
      size={small ? "compact" : "regular"}
      disabled={installCa.isPending}
      onClick={() => installCa.mutate()}
    >
      {installCa.isPending ? (
        <Loader2 className="h-3.5 w-3.5 animate-spin" />
      ) : (
        <ShieldAlert className="h-3.5 w-3.5" />
      )}
      {t("cursorGateway.ca.install")}
    </Button>
  );
}

function ProtocolBadge({ protocol }: { protocol: CursorProtocol }) {
  const { t } = useTranslation();
  return (
    <Badge variant="outline" className="h-5 px-1.5 text-badge font-medium">
      {t(`cursorGateway.protocol.${protocol}`)}
    </Badge>
  );
}

function ModelRow({
  model,
  showProvider,
  onEdit,
  onTest,
  testing,
}: {
  model: CatalogModelView;
  showProvider: boolean;
  onEdit: () => void;
  onTest: () => void;
  testing: boolean;
}) {
  const { t } = useTranslation();
  const setModelEnabled = useSetCursorModelEnabled();
  const alias = model.clientModelId ?? model.id;
  const reasonKey = model.excludedReason
    ? (REASON_LABELS[model.excludedReason] ??
      "cursorGateway.modelStatus.excluded")
    : null;
  return (
    <div className="flex items-center gap-3 rounded-lg border border-border px-3 py-2">
      <Checkbox
        aria-label={t("cursorGateway.models.toggleAria", { name: alias })}
        checked={model.enabled}
        disabled={setModelEnabled.isPending}
        onCheckedChange={(checked) =>
          setModelEnabled.mutate({
            providerId: model.providerId,
            entryId: model.entryId,
            enabled: checked,
          })
        }
      />
      <div className="min-w-0 flex-1">
        <div className="flex flex-wrap items-center gap-2">
          <span className="truncate text-sm font-medium text-fg-1">
            {alias}
          </span>
          {model.displayName && model.displayName !== alias && (
            <span className="truncate text-xs text-fg-3">
              {model.displayName}
            </span>
          )}
          {showProvider && (
            <span className="text-xs text-fg-3">· {model.providerName}</span>
          )}
        </div>
        <div className="flex flex-wrap items-center gap-2 text-xs text-fg-3">
          <span className="font-mono">{model.upstreamModel || "—"}</span>
          {model.contextWindow != null && (
            <span>
              {t("cursorGateway.models.contextShort", {
                value: model.contextWindow,
              })}
            </span>
          )}
          {model.reasoningEffort && <span>{model.reasoningEffort}</span>}
        </div>
      </div>
      <Badge
        variant="outline"
        className={`h-5 shrink-0 px-1.5 text-badge font-medium ${
          model.effective ? "text-success-text" : "text-warning-text"
        }`}
      >
        {model.effective
          ? model.availability === "pending_validation"
            ? t("cursorGateway.models.pendingValidation")
            : t("cursorGateway.models.available")
          : t(reasonKey ?? "cursorGateway.modelStatus.excluded")}
      </Badge>
      <Button
        variant="quiet"
        size="compact"
        disabled={testing}
        onClick={onTest}
      >
        {testing ? (
          <Loader2 className="h-3.5 w-3.5 animate-spin" />
        ) : (
          <Zap className="h-3.5 w-3.5" />
        )}
        {t("cursorGateway.models.test")}
      </Button>
      <Button
        variant="quiet"
        size="icon-compact"
        aria-label={t("cursorGateway.models.settings")}
        onClick={onEdit}
      >
        <Settings2 className="h-4 w-4" />
      </Button>
    </div>
  );
}

function ProviderDetail({
  provider,
  filter,
  onFilterChange,
  search,
  onSearchChange,
  visibleModels,
  onEditProvider,
  onAddModel,
  onEditModel,
  onTestModel,
  testing,
}: {
  provider: CatalogProviderView;
  filter: ModelFilter;
  onFilterChange: (filter: ModelFilter) => void;
  search: string;
  onSearchChange: (value: string) => void;
  visibleModels: CatalogModelView[];
  onEditProvider: () => void;
  onAddModel: () => void;
  onEditModel: (model: CatalogModelView) => void;
  onTestModel: (model: CatalogModelView) => void;
  testing: {
    clientModelId?: string;
    providerId?: string;
    entryId?: string;
  } | null;
}) {
  const { t } = useTranslation();
  const setProviderEnabled = useSetCursorProviderEnabled();
  const deleteProvider = useDeleteCursorProvider();
  const discover = useDiscoverCursorModels();
  const upsertModel = useUpsertCursorModel();
  const setModelEnabled = useSetCursorModelEnabled();
  const discovery = provider.discovery;
  const configuredAliases = new Set(
    provider.models.map((m) => m.upstreamModel),
  );
  const candidates =
    discovery?.models.filter((model) => !configuredAliases.has(model.id)) ?? [];

  return (
    <>
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div className="min-w-0 space-y-1">
          <div className="flex flex-wrap items-center gap-2">
            <h2 className="truncate text-heading-sm font-semibold text-fg-1">
              {provider.name}
            </h2>
            <ProtocolBadge protocol={provider.protocol} />
            {!provider.enabled && (
              <Badge variant="outline" className="h-5 px-1.5 text-badge">
                {t("cursorGateway.providers.disabled")}
              </Badge>
            )}
          </div>
          <p className="truncate font-mono text-xs text-fg-3">
            {provider.baseUrl || "—"}
            {provider.fullUrl ? " · full URL" : ""}
          </p>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <label className="inline-flex items-center gap-2 text-xs text-fg-2">
            <Switch
              checked={provider.enabled}
              disabled={setProviderEnabled.isPending}
              aria-label={t("cursorGateway.providers.enableAria", {
                name: provider.name,
              })}
              onCheckedChange={(checked) =>
                setProviderEnabled.mutate({
                  providerId: provider.id,
                  enabled: checked,
                  expectedRevision: provider.revision,
                })
              }
            />
            {provider.enabled
              ? t("cursorGateway.providers.enabled")
              : t("cursorGateway.providers.disabled")}
          </label>
          <Button variant="neutral" size="compact" onClick={onEditProvider}>
            <Pencil className="h-3.5 w-3.5" />
            {t("cursorGateway.actions.editConnection")}
          </Button>
        </div>
      </div>

      {provider.excludedReason && (
        <p className="rounded-lg border border-warning-border bg-warning-bg px-3 py-2 text-xs text-warning-text">
          {t(
            REASON_LABELS[provider.excludedReason] ??
              "cursorGateway.modelStatus.excluded",
          )}
        </p>
      )}

      <div className="flex flex-wrap items-center gap-2">
        <div className="relative min-w-[180px] flex-1">
          <Search className="pointer-events-none absolute start-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-fg-3" />
          <Input
            aria-label={t("cursorGateway.models.searchPlaceholder")}
            placeholder={t("cursorGateway.models.searchPlaceholder")}
            value={search}
            className="ps-8"
            onChange={(event) => onSearchChange(event.target.value)}
          />
        </div>
        <div className="inline-flex rounded-lg border border-border p-0.5 text-xs">
          {(["all", "selected"] as const).map((item) => (
            <button
              key={item}
              type="button"
              aria-pressed={filter === item}
              className={`rounded-md px-2.5 py-1 ${
                filter === item ? "bg-subtle text-fg-1" : "text-fg-3"
              }`}
              onClick={() => onFilterChange(item)}
            >
              {t(`cursorGateway.models.${item}`)}
            </button>
          ))}
        </div>
        <Button
          variant="neutral"
          size="compact"
          disabled={discover.isPending}
          onClick={() => discover.mutate(provider.id)}
        >
          {discover.isPending ? (
            <Loader2 className="h-3.5 w-3.5 animate-spin" />
          ) : (
            <RefreshCw className="h-3.5 w-3.5" />
          )}
          {t("cursorGateway.actions.refreshCandidates")}
        </Button>
        <Button variant="neutral" size="compact" onClick={onAddModel}>
          <Plus className="h-3.5 w-3.5" />
          {t("cursorGateway.actions.manualAdd")}
        </Button>
        <Button
          variant="quiet"
          size="compact"
          aria-label={t("cursorGateway.models.selectAll")}
          disabled={setModelEnabled.isPending || provider.models.length === 0}
          onClick={() =>
            setModelEnabled.mutate({
              providerId: provider.id,
              enabled: true,
              expectedRevision: provider.revision,
            })
          }
        >
          {t("cursorGateway.models.selectAll")}
        </Button>
        <Button
          variant="quiet"
          size="compact"
          disabled={setModelEnabled.isPending || provider.models.length === 0}
          onClick={() =>
            setModelEnabled.mutate({
              providerId: provider.id,
              enabled: false,
              expectedRevision: provider.revision,
            })
          }
        >
          {t("cursorGateway.models.clearAll")}
        </Button>
      </div>

      {(discovery?.stale || discovery?.error) && (
        <p className="text-xs text-warning-text">
          {discovery?.error
            ? t("cursorGateway.models.discoveryError", {
                error: discovery.error,
              })
            : t("cursorGateway.models.discoveryStale")}
        </p>
      )}

      <div className="space-y-2">
        {visibleModels.length === 0 ? (
          <p className="rounded-lg border border-dashed border-border px-3 py-6 text-center text-sm text-fg-3">
            {provider.models.length === 0
              ? t("cursorGateway.models.emptyHint")
              : t("cursorGateway.models.noMatch")}
          </p>
        ) : (
          visibleModels.map((model) => (
            <ModelRow
              key={model.entryId}
              model={model}
              showProvider={false}
              onEdit={() => onEditModel(model)}
              onTest={() => onTestModel(model)}
              testing={
                testing?.providerId === model.providerId &&
                testing?.entryId === model.entryId
              }
            />
          ))
        )}
      </div>

      {candidates.length > 0 && (
        <div className="space-y-2 rounded-lg border border-border bg-subtle p-3">
          <div className="flex items-center justify-between">
            <h3 className="text-sm font-medium text-fg-1">
              {t("cursorGateway.models.candidates", {
                count: candidates.length,
              })}
            </h3>
            {discovery?.fetchedAt && (
              <span className="text-xs text-fg-3">
                {t("cursorGateway.models.fetchedAt", {
                  time: discovery.fetchedAt,
                })}
              </span>
            )}
          </div>
          <p className="text-xs text-fg-3">
            {t("cursorGateway.models.candidatesHint")}
          </p>
          <div className="flex flex-wrap gap-2">
            {candidates.slice(0, 40).map((candidate) => (
              <Button
                key={candidate.id}
                variant="outline"
                size="compact"
                disabled={upsertModel.isPending}
                onClick={() =>
                  upsertModel.mutate({
                    providerId: provider.id,
                    expectedRevision: provider.revision,
                    id: candidate.id,
                    displayName: candidate.displayName ?? candidate.id,
                    upstreamModel: candidate.id,
                    enabled: true,
                    discovered: true,
                  })
                }
              >
                <Plus className="h-3 w-3" />
                {candidate.displayName ?? candidate.id}
              </Button>
            ))}
          </div>
        </div>
      )}

      <div className="flex flex-wrap items-center justify-between gap-2 border-t border-border pt-3">
        <span className="text-xs text-fg-3">
          {t("cursorGateway.providers.revision", {
            revision: provider.revision,
          })}
        </span>
        <Button
          variant="quiet"
          size="compact"
          className="text-destructive"
          disabled={deleteProvider.isPending}
          onClick={() => deleteProvider.mutate(provider.id)}
        >
          <Trash2 className="h-3.5 w-3.5" />
          {t("cursorGateway.actions.deleteProvider")}
        </Button>
      </div>
    </>
  );
}

function AllSelectedDetail({
  selectedModels,
  filter,
  onFilterChange,
  search,
  onSearchChange,
  visibleModels,
  onEditModel,
  onTestModel,
  testing,
}: {
  selectedModels: Array<{
    provider: CatalogProviderView;
    model: CatalogModelView;
  }>;
  filter: ModelFilter;
  onFilterChange: (filter: ModelFilter) => void;
  search: string;
  onSearchChange: (value: string) => void;
  visibleModels: CatalogModelView[];
  onEditModel: (model: CatalogModelView) => void;
  onTestModel: (model: CatalogModelView) => void;
  testing: {
    clientModelId?: string;
    providerId?: string;
    entryId?: string;
  } | null;
}) {
  const { t } = useTranslation();
  return (
    <>
      <div className="space-y-1">
        <h2 className="text-heading-sm font-semibold text-fg-1">
          {t("cursorGateway.providers.allSelected")}
        </h2>
        <p className="text-xs text-fg-3">
          {t("cursorGateway.models.allSelectedHint", {
            count: selectedModels.length,
          })}
        </p>
      </div>
      <div className="flex flex-wrap items-center gap-2">
        <div className="relative min-w-[180px] flex-1">
          <Search className="pointer-events-none absolute start-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-fg-3" />
          <Input
            aria-label={t("cursorGateway.models.searchPlaceholder")}
            placeholder={t("cursorGateway.models.searchPlaceholder")}
            value={search}
            className="ps-8"
            onChange={(event) => onSearchChange(event.target.value)}
          />
        </div>
        <div className="inline-flex rounded-lg border border-border p-0.5 text-xs">
          {(["all", "selected"] as const).map((item) => (
            <button
              key={item}
              type="button"
              aria-pressed={filter === item}
              className={`rounded-md px-2.5 py-1 ${
                filter === item ? "bg-subtle text-fg-1" : "text-fg-3"
              }`}
              onClick={() => onFilterChange(item)}
            >
              {t(`cursorGateway.models.${item}`)}
            </button>
          ))}
        </div>
      </div>
      <div className="space-y-2">
        {visibleModels.length === 0 ? (
          <p className="rounded-lg border border-dashed border-border px-3 py-6 text-center text-sm text-fg-3">
            {t("cursorGateway.models.emptyHint")}
          </p>
        ) : (
          visibleModels.map((model) => (
            <ModelRow
              key={`${model.providerId}:${model.entryId}`}
              model={model}
              showProvider
              onEdit={() => onEditModel(model)}
              onTest={() => onTestModel(model)}
              testing={
                testing?.clientModelId === (model.clientModelId ?? model.id) ||
                (testing?.providerId === model.providerId &&
                  testing?.entryId === model.entryId)
              }
            />
          ))
        )}
      </div>
    </>
  );
}

function ProviderDialog({
  provider,
  presets,
  onClose,
}: {
  provider?: CatalogProviderView;
  presets: CatalogView["presets"];
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const saveProvider = useSaveCursorProvider();
  const [name, setName] = useState(provider?.name ?? "");
  const [protocol, setProtocol] = useState<CursorProtocol>(
    provider?.protocol ?? "openai_chat",
  );
  const [baseUrl, setBaseUrl] = useState(provider?.baseUrl ?? "");
  const [fullUrl, setFullUrl] = useState(provider?.fullUrl ?? false);
  const [apiKey, setApiKey] = useState("");
  const [clearApiKey, setClearApiKey] = useState(false);
  const [preset, setPreset] = useState(provider?.preset ?? "custom");
  const [error, setError] = useState("");

  const applyPreset = (key: string) => {
    setPreset(key);
    const found = presets.find((item) => item.key === key);
    if (found) {
      setProtocol(found.protocol);
      setBaseUrl(found.baseUrl);
      setFullUrl(found.fullUrl);
    }
  };

  const submit = async () => {
    setError("");
    if (!name.trim()) {
      setError(t("cursorGateway.providerDialog.nameRequired"));
      return;
    }
    if (baseUrl.trim() && !/^https?:\/\//.test(baseUrl.trim())) {
      setError(t("cursorGateway.providerDialog.baseUrlInvalid"));
      return;
    }
    try {
      await saveProvider.mutateAsync({
        id: provider?.id,
        name: name.trim(),
        protocol,
        baseUrl: baseUrl.trim(),
        fullUrl,
        preset,
        apiKey: apiKey.trim() ? apiKey.trim() : undefined,
        clearApiKey: clearApiKey || undefined,
        expectedRevision: provider?.revision,
      });
      onClose();
    } catch (err) {
      setError(errorText(err));
    }
  };

  return (
    <Dialog open onOpenChange={(open) => !open && onClose()}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>
            {provider
              ? t("cursorGateway.providerDialog.editTitle")
              : t("cursorGateway.providerDialog.addTitle")}
          </DialogTitle>
          <DialogDescription>
            {t("cursorGateway.providerDialog.description")}
          </DialogDescription>
        </DialogHeader>
        <div className="space-y-3">
          {error && (
            <p role="alert" className="text-sm text-destructive">
              {error}
            </p>
          )}
          <div className="space-y-1.5">
            <Label htmlFor="cursor-provider-name">
              {t("cursorGateway.providerDialog.name")}
            </Label>
            <Input
              id="cursor-provider-name"
              value={name}
              onChange={(event) => setName(event.target.value)}
            />
          </div>
          <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
            <div className="space-y-1.5">
              <Label htmlFor="cursor-provider-preset">
                {t("cursorGateway.providerDialog.preset")}
              </Label>
              <select
                id="cursor-provider-preset"
                className={fieldClass}
                value={preset}
                onChange={(event) => applyPreset(event.target.value)}
              >
                <option value="custom">
                  {t("cursorGateway.providerDialog.presetCustom")}
                </option>
                {presets.map((item) => (
                  <option key={item.key} value={item.key}>
                    {item.key}
                  </option>
                ))}
              </select>
            </div>
            <div className="space-y-1.5">
              <Label htmlFor="cursor-provider-protocol">
                {t("cursorGateway.providerDialog.protocol")}
              </Label>
              <select
                id="cursor-provider-protocol"
                className={fieldClass}
                value={protocol}
                onChange={(event) =>
                  setProtocol(event.target.value as CursorProtocol)
                }
              >
                {PROTOCOLS.map((item) => (
                  <option key={item} value={item}>
                    {t(`cursorGateway.protocol.${item}`)}
                  </option>
                ))}
              </select>
            </div>
          </div>
          <div className="space-y-1.5">
            <Label htmlFor="cursor-provider-base-url">
              {t("cursorGateway.providerDialog.baseUrl")}
            </Label>
            <Input
              id="cursor-provider-base-url"
              value={baseUrl}
              placeholder="https://api.example.com/v1"
              onChange={(event) => setBaseUrl(event.target.value)}
            />
            <label className="mt-1 inline-flex items-center gap-2 text-xs text-fg-2">
              <Checkbox
                checked={fullUrl}
                onCheckedChange={(checked) => setFullUrl(checked)}
              />
              {t("cursorGateway.providerDialog.fullUrl")}
            </label>
          </div>
          <div className="space-y-1.5">
            <Label htmlFor="cursor-provider-api-key">
              {t("cursorGateway.providerDialog.apiKey")}
            </Label>
            <Input
              id="cursor-provider-api-key"
              type="password"
              value={apiKey}
              placeholder={
                provider?.hasApiKey
                  ? t("cursorGateway.providerDialog.apiKeyKeep")
                  : "sk-..."
              }
              onChange={(event) => {
                setApiKey(event.target.value);
                if (event.target.value) setClearApiKey(false);
              }}
            />
            {provider?.hasApiKey && (
              <label className="mt-1 inline-flex items-center gap-2 text-xs text-fg-2">
                <Checkbox
                  checked={clearApiKey}
                  onCheckedChange={(checked) => {
                    setClearApiKey(checked);
                    if (checked) setApiKey("");
                  }}
                />
                {t("cursorGateway.providerDialog.clearApiKey")}
              </label>
            )}
            <p className="text-xs text-fg-3">
              {t("cursorGateway.providerDialog.apiKeyHint")}
            </p>
          </div>
        </div>
        <DialogFooter>
          <Button variant="outline" onClick={onClose}>
            {t("common.cancel")}
          </Button>
          <Button
            variant="solid"
            disabled={saveProvider.isPending}
            onClick={() => void submit()}
          >
            {saveProvider.isPending && (
              <Loader2 className="h-3.5 w-3.5 animate-spin" />
            )}
            {t("cursorGateway.providerDialog.save")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

function triStateOptions(
  value: boolean | null | undefined,
): "unknown" | "yes" | "no" {
  if (value === true) return "yes";
  if (value === false) return "no";
  return "unknown";
}

function ModelDialog({
  provider,
  model,
  onClose,
}: {
  provider?: CatalogProviderView;
  model?: CatalogModelView;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const upsertModel = useUpsertCursorModel();
  const deleteModel = useDeleteCursorModel();
  const [alias, setAlias] = useState(model?.id ?? "");
  const [displayName, setDisplayName] = useState(model?.displayName ?? "");
  const [upstreamModel, setUpstreamModel] = useState(
    model?.upstreamModel ?? "",
  );
  const [notes, setNotes] = useState(model?.notes ?? "");
  const [contextWindow, setContextWindow] = useState(
    model?.contextWindow != null ? String(model.contextWindow) : "",
  );
  const [maxOutputTokens, setMaxOutputTokens] = useState(
    model?.maxOutputTokens != null ? String(model.maxOutputTokens) : "",
  );
  const [reasoningEffort, setReasoningEffort] = useState(
    model?.reasoningEffort ?? "",
  );
  const [images, setImages] = useState(
    triStateOptions(model?.capabilities.images),
  );
  const [thinking, setThinking] = useState(
    triStateOptions(model?.capabilities.thinking),
  );
  const [tools, setTools] = useState(
    triStateOptions(model?.capabilities.tools),
  );
  const [error, setError] = useState("");

  const parseNumber = (value: string): number | null => {
    const trimmed = value.trim();
    if (!trimmed) return null;
    const parsed = Number(trimmed);
    return Number.isFinite(parsed) && parsed > 0 ? Math.floor(parsed) : null;
  };

  const toCapability = (value: "unknown" | "yes" | "no"): boolean | null =>
    value === "yes" ? true : value === "no" ? false : null;

  const submit = async () => {
    setError("");
    if (!provider) return;
    if (!alias.trim() || !upstreamModel.trim()) {
      setError(t("cursorGateway.modelDialog.required"));
      return;
    }
    if (contextWindow.trim() && parseNumber(contextWindow) === null) {
      setError(t("cursorGateway.modelDialog.numberInvalid"));
      return;
    }
    if (maxOutputTokens.trim() && parseNumber(maxOutputTokens) === null) {
      setError(t("cursorGateway.modelDialog.numberInvalid"));
      return;
    }
    const capabilities: CursorModelCapabilities = {
      images: toCapability(images),
      thinking: toCapability(thinking),
      tools: toCapability(tools),
    };
    try {
      await upsertModel.mutateAsync({
        providerId: provider.id,
        entryId: model?.entryId,
        expectedRevision: provider.revision,
        id: alias.trim(),
        displayName: displayName.trim() || alias.trim(),
        upstreamModel: upstreamModel.trim(),
        notes: notes.trim(),
        contextWindow: parseNumber(contextWindow),
        maxOutputTokens: parseNumber(maxOutputTokens),
        reasoningEffort: reasoningEffort.trim() ? reasoningEffort.trim() : null,
        capabilities,
        discovered: model?.discovered,
      });
      onClose();
    } catch (err) {
      setError(errorText(err));
    }
  };

  const capabilitySelect = (
    id: string,
    label: string,
    value: "unknown" | "yes" | "no",
    onChange: (value: "unknown" | "yes" | "no") => void,
  ) => (
    <div className="space-y-1">
      <Label htmlFor={id}>{label}</Label>
      <select
        id={id}
        className={fieldClass}
        value={value}
        onChange={(event) =>
          onChange(event.target.value as "unknown" | "yes" | "no")
        }
      >
        <option value="unknown">
          {t("cursorGateway.modelDialog.capUnknown")}
        </option>
        <option value="yes">{t("cursorGateway.modelDialog.capYes")}</option>
        <option value="no">{t("cursorGateway.modelDialog.capNo")}</option>
      </select>
    </div>
  );

  return (
    <Dialog open onOpenChange={(open) => !open && onClose()}>
      <DialogContent className="max-w-xl">
        <DialogHeader>
          <DialogTitle>
            {model
              ? t("cursorGateway.modelDialog.editTitle")
              : t("cursorGateway.modelDialog.addTitle")}
          </DialogTitle>
          <DialogDescription>
            {t("cursorGateway.modelDialog.description")}
          </DialogDescription>
        </DialogHeader>
        <div className="space-y-3">
          {error && (
            <p role="alert" className="text-sm text-destructive">
              {error}
            </p>
          )}
          <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
            <div className="space-y-1.5">
              <Label htmlFor="cursor-model-alias">
                {t("cursorGateway.modelDialog.alias")}
              </Label>
              <Input
                id="cursor-model-alias"
                value={alias}
                placeholder="ccswitch-deepseek"
                onChange={(event) => setAlias(event.target.value)}
              />
              <p className="text-xs text-fg-3">
                {t("cursorGateway.modelDialog.aliasHint")}
              </p>
            </div>
            <div className="space-y-1.5">
              <Label htmlFor="cursor-model-display">
                {t("cursorGateway.modelDialog.displayName")}
              </Label>
              <Input
                id="cursor-model-display"
                value={displayName}
                onChange={(event) => setDisplayName(event.target.value)}
              />
            </div>
          </div>
          <div className="space-y-1.5">
            <Label htmlFor="cursor-model-upstream">
              {t("cursorGateway.modelDialog.upstreamModel")}
            </Label>
            <Input
              id="cursor-model-upstream"
              value={upstreamModel}
              placeholder="deepseek-chat"
              onChange={(event) => setUpstreamModel(event.target.value)}
            />
          </div>
          <div className="grid grid-cols-1 gap-3 sm:grid-cols-3">
            <div className="space-y-1.5">
              <Label htmlFor="cursor-model-context">
                {t("cursorGateway.modelDialog.contextWindow")}
              </Label>
              <Input
                id="cursor-model-context"
                inputMode="numeric"
                value={contextWindow}
                placeholder="128000"
                onChange={(event) => setContextWindow(event.target.value)}
              />
            </div>
            <div className="space-y-1.5">
              <Label htmlFor="cursor-model-max-output">
                {t("cursorGateway.modelDialog.maxOutputTokens")}
              </Label>
              <Input
                id="cursor-model-max-output"
                inputMode="numeric"
                value={maxOutputTokens}
                placeholder="8192"
                onChange={(event) => setMaxOutputTokens(event.target.value)}
              />
            </div>
            <div className="space-y-1.5">
              <Label htmlFor="cursor-model-effort">
                {t("cursorGateway.modelDialog.reasoningEffort")}
              </Label>
              <select
                id="cursor-model-effort"
                className={fieldClass}
                value={reasoningEffort}
                onChange={(event) => setReasoningEffort(event.target.value)}
              >
                <option value="">
                  {t("cursorGateway.modelDialog.effortDefault")}
                </option>
                <option value="low">
                  {t("cursorGateway.modelDialog.effortLow")}
                </option>
                <option value="medium">
                  {t("cursorGateway.modelDialog.effortMedium")}
                </option>
                <option value="high">
                  {t("cursorGateway.modelDialog.effortHigh")}
                </option>
              </select>
            </div>
          </div>
          <div className="grid grid-cols-1 gap-3 sm:grid-cols-3">
            {capabilitySelect(
              "cursor-model-cap-images",
              t("cursorGateway.modelDialog.capImages"),
              images,
              setImages,
            )}
            {capabilitySelect(
              "cursor-model-cap-thinking",
              t("cursorGateway.modelDialog.capThinking"),
              thinking,
              setThinking,
            )}
            {capabilitySelect(
              "cursor-model-cap-tools",
              t("cursorGateway.modelDialog.capTools"),
              tools,
              setTools,
            )}
          </div>
          <p className="text-xs text-fg-3">
            {t("cursorGateway.modelDialog.capabilitiesHint")}
          </p>
          <div className="space-y-1.5">
            <Label htmlFor="cursor-model-notes">
              {t("cursorGateway.modelDialog.notes")}
            </Label>
            <Input
              id="cursor-model-notes"
              value={notes}
              onChange={(event) => setNotes(event.target.value)}
            />
          </div>
        </div>
        <DialogFooter className="justify-between">
          {model ? (
            <Button
              variant="quiet"
              size="compact"
              className="text-destructive"
              disabled={deleteModel.isPending || !provider}
              onClick={() => {
                if (!provider || !model) return;
                deleteModel.mutate(
                  {
                    providerId: provider.id,
                    entryId: model.entryId,
                    expectedRevision: provider.revision,
                  },
                  { onSuccess: onClose },
                );
              }}
            >
              <Trash2 className="h-3.5 w-3.5" />
              {t("cursorGateway.modelDialog.remove")}
            </Button>
          ) : (
            <span />
          )}
          <div className="flex gap-2">
            <Button variant="outline" onClick={onClose}>
              {t("common.cancel")}
            </Button>
            <Button
              variant="solid"
              disabled={upsertModel.isPending}
              onClick={() => void submit()}
            >
              {upsertModel.isPending && (
                <Loader2 className="h-3.5 w-3.5 animate-spin" />
              )}
              {t("cursorGateway.modelDialog.save")}
            </Button>
          </div>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

function PreviewDialog({
  catalog,
  takeoverOn,
  caTrusted,
  onClose,
  onConfirm,
}: {
  catalog: CatalogView | null;
  takeoverOn: boolean;
  caTrusted: boolean;
  onClose: () => void;
  onConfirm: (onDone?: () => void) => void;
}) {
  const { t } = useTranslation();
  const installCa = useInstallGatewayCa();
  const setEnabled = useSetCursorGatewayEnabled();
  const effective = useMemo(() => {
    if (!catalog) return [];
    return catalog.providers.flatMap((provider) =>
      provider.models
        .filter((model) => model.effective)
        .map((model) => ({ provider, model })),
    );
  }, [catalog]);
  const blockedByCa = !caTrusted;

  return (
    <Dialog open onOpenChange={(open) => !open && onClose()}>
      <DialogContent className="max-w-2xl">
        <DialogHeader>
          <DialogTitle>{t("cursorGateway.preview.title")}</DialogTitle>
          <DialogDescription>
            {t("cursorGateway.preview.description")}
          </DialogDescription>
        </DialogHeader>
        <div className="max-h-[55vh] space-y-3 overflow-y-auto">
          {effective.length === 0 ? (
            <p className="rounded-lg border border-dashed border-border px-3 py-6 text-center text-sm text-fg-3">
              {t("cursorGateway.preview.noModels")}
            </p>
          ) : (
            <ul className="space-y-2">
              {effective.map(({ provider, model }) => (
                <li
                  key={`${provider.id}:${model.entryId}`}
                  className="flex items-center justify-between gap-3 rounded-lg border border-border px-3 py-2 text-sm"
                >
                  <div className="min-w-0">
                    <div className="truncate font-medium text-fg-1">
                      {model.clientModelId ?? model.id}
                    </div>
                    <div className="truncate text-xs text-fg-3">
                      {model.upstreamModel} · {provider.name} ·{" "}
                      {t(`cursorGateway.protocol.${provider.protocol}`)}
                    </div>
                  </div>
                  <Badge
                    variant="outline"
                    className="h-5 shrink-0 px-1.5 text-badge"
                  >
                    {t("cursorGateway.preview.willPublish")}
                  </Badge>
                </li>
              ))}
            </ul>
          )}

          {(catalog?.excluded.length ?? 0) > 0 && (
            <div className="space-y-1">
              <h3 className="text-sm font-medium text-fg-1">
                {t("cursorGateway.preview.excludedTitle")}
              </h3>
              <ul className="space-y-1 text-xs text-fg-3">
                {catalog?.excluded.map((entry, index) => (
                  <li key={`${entry.providerId}:${entry.modelId ?? index}`}>
                    {entry.providerName}
                    {entry.modelId ? ` · ${entry.modelId}` : ""} —{" "}
                    {t(
                      REASON_LABELS[entry.reason] ??
                        "cursorGateway.modelStatus.excluded",
                    )}
                  </li>
                ))}
              </ul>
            </div>
          )}

          {(catalog?.aliasConflicts.length ?? 0) > 0 && (
            <div className="space-y-1 rounded-lg border border-warning-border bg-warning-bg p-3 text-xs text-warning-text">
              <p className="font-medium">
                {t("cursorGateway.preview.aliasConflictTitle")}
              </p>
              <ul className="space-y-1">
                {catalog?.aliasConflicts.map((conflict) => (
                  <li key={conflict.alias}>
                    {conflict.alias} →{" "}
                    {conflict.resolved
                      .map((item) => item.clientModelId)
                      .join(" / ")}
                  </li>
                ))}
              </ul>
            </div>
          )}

          <ul className="space-y-1 text-xs text-fg-3">
            <li>• {t("cursorGateway.preview.restartNote")}</li>
            <li>• {t("cursorGateway.preview.http2Note")}</li>
            <li>• {t("cursorGateway.preview.usageNote")}</li>
            <li>
              •{" "}
              {t("cursorGateway.preview.revision", {
                revision: catalog?.revision ?? "—",
              })}
            </li>
          </ul>
        </div>
        <DialogFooter className="justify-between">
          <span className="text-xs text-fg-3">
            {catalog?.selectedCount
              ? t("cursorGateway.preview.count", {
                  count: catalog.selectedCount,
                })
              : ""}
          </span>
          <div className="flex flex-wrap gap-2">
            <Button variant="outline" onClick={onClose}>
              {t("common.cancel")}
            </Button>
            {blockedByCa && !takeoverOn && (
              <Button
                variant="neutral"
                disabled={installCa.isPending}
                onClick={() => installCa.mutate()}
              >
                {t("cursorGateway.ca.install")}
              </Button>
            )}
            {takeoverOn ? (
              <Button
                variant="outline"
                disabled={setEnabled.isPending}
                onClick={() => setEnabled.mutate(false, { onSuccess: onClose })}
              >
                {t("cursorGateway.actions.restoreDirect")}
              </Button>
            ) : (
              <Button
                variant="solid"
                disabled={
                  blockedByCa ||
                  setEnabled.isPending ||
                  (catalog?.selectedCount ?? 0) === 0
                }
                onClick={() => onConfirm()}
              >
                {setEnabled.isPending && (
                  <Loader2 className="h-3.5 w-3.5 animate-spin" />
                )}
                {t("cursorGateway.preview.confirmEnable")}
              </Button>
            )}
          </div>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

function DiagnosticsSheet({
  open,
  onOpenChange,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
}) {
  const { t } = useTranslation();
  const statusQuery = useCursorGatewayStatus();
  const diagnostics = useCursorGatewayDiagnostics(100);
  const installCa = useInstallGatewayCa();
  const removeCa = useRemoveGatewayCa();
  const exportCa = useExportGatewayCa();
  const exportReport = useCursorExportReport();
  const clearDiagnostics = useClearCursorDiagnostics();
  const status = statusQuery.data;
  const caBusy = installCa.isPending || removeCa.isPending;

  return (
    <Sheet open={open} onOpenChange={onOpenChange}>
      <SheetContent width={480} closeLabel={t("common.close")}>
        <SheetHeader>
          <SheetTitle>{t("cursorGateway.diagnostics.title")}</SheetTitle>
          <SheetDescription>
            {t("cursorGateway.diagnostics.description")}
          </SheetDescription>
        </SheetHeader>
        <SheetBody className="space-y-4">
          {!status ? (
            <p className="text-sm text-fg-3">
              {t("cursorGateway.diagnostics.loading")}
            </p>
          ) : (
            <>
              <section className="space-y-2">
                <h3 className="text-sm font-medium text-fg-1">
                  {t("cursorGateway.diagnostics.statusTitle")}
                </h3>
                <dl className="grid grid-cols-1 gap-2 text-sm">
                  <DiagRow
                    label={t("cursorGateway.diagnostics.lifecycle")}
                    value={t(`cursorGateway.lifecycle.${status.lifecycle}`)}
                  />
                  <DiagRow
                    label={t("cursorGateway.diagnostics.settingsState")}
                    value={`${status.settings}${
                      status.conflicts.length
                        ? ` · ${status.conflicts.join(", ")}`
                        : ""
                    }`}
                  />
                  <DiagRow
                    label={t("cursorGateway.status.ca")}
                    value={
                      status.caTrusted
                        ? t("cursorGateway.status.caTrusted")
                        : status.caExists
                          ? t("cursorGateway.status.caUntrusted")
                          : t("cursorGateway.status.caMissing")
                    }
                  />
                  <DiagRow
                    label={t("cursorGateway.diagnostics.proxy")}
                    value={
                      status.proxyRunning
                        ? (status.proxyUrl ?? "—")
                        : t("cursorGateway.status.proxyStopped")
                    }
                  />
                  <DiagRow
                    label={t("cursorGateway.status.networkPreference")}
                    value={t(
                      `cursorGateway.networkPreference.${status.networkPreference}`,
                      { defaultValue: status.networkPreference },
                    )}
                  />
                  <DiagRow
                    label={t("cursorGateway.diagnostics.settingsPath")}
                    value={status.cursorSettingsPath}
                    mono
                  />
                  {status.lastRestoredAt && (
                    <DiagRow
                      label={t("cursorGateway.diagnostics.lastRestoredAt")}
                      value={status.lastRestoredAt}
                    />
                  )}
                </dl>
                <p className="rounded-lg border border-border bg-subtle px-3 py-2 text-xs text-fg-2">
                  {t("cursorGateway.diagnostics.protocolHint")}
                </p>
                <p className="rounded-lg border border-border bg-subtle px-3 py-2 text-xs text-fg-2">
                  {status.manualRecovery}
                </p>
              </section>

              <section className="space-y-2">
                <h3 className="text-sm font-medium text-fg-1">
                  {t("cursorGateway.diagnostics.caTitle")}
                </h3>
                <div className="flex flex-wrap gap-2">
                  {status.caTrusted ? (
                    <Button
                      variant="neutral"
                      size="compact"
                      disabled={caBusy || status.proxyRunning}
                      onClick={() => removeCa.mutate()}
                    >
                      {t("cursorGateway.ca.remove")}
                    </Button>
                  ) : (
                    <Button
                      variant="neutral"
                      size="compact"
                      disabled={caBusy}
                      onClick={() => installCa.mutate()}
                    >
                      {installCa.isPending ? (
                        <Loader2 className="h-3.5 w-3.5 animate-spin" />
                      ) : (
                        <ShieldCheck className="h-3.5 w-3.5" />
                      )}
                      {t("cursorGateway.ca.install")}
                    </Button>
                  )}
                  <Button
                    variant="neutral"
                    size="compact"
                    disabled={exportCa.isPending}
                    onClick={() => exportCa.mutate()}
                  >
                    <Copy className="h-3.5 w-3.5" />
                    {t("cursorGateway.ca.export")}
                  </Button>
                </div>
              </section>

              <section className="space-y-2">
                <div className="flex items-center justify-between gap-2">
                  <h3 className="text-sm font-medium text-fg-1">
                    {t("cursorGateway.diagnostics.recordsTitle")}
                  </h3>
                  <div className="flex gap-2">
                    <Button
                      variant="quiet"
                      size="compact"
                      disabled={exportReport.isPending}
                      onClick={() => exportReport.mutate()}
                    >
                      <Copy className="h-3.5 w-3.5" />
                      {t("cursorGateway.diagnostics.copyReport")}
                    </Button>
                    <Button
                      variant="quiet"
                      size="compact"
                      disabled={clearDiagnostics.isPending}
                      onClick={() => clearDiagnostics.mutate()}
                    >
                      {t("cursorGateway.diagnostics.clear")}
                    </Button>
                  </div>
                </div>
                {(diagnostics.data ?? []).length === 0 ? (
                  <p className="text-xs text-fg-3">
                    {t("cursorGateway.diagnostics.empty")}
                  </p>
                ) : (
                  <ul className="space-y-2">
                    {[...(diagnostics.data ?? [])].reverse().map((record) => (
                      <li
                        key={record.id}
                        className="rounded-lg border border-border px-3 py-2 text-xs"
                      >
                        <div className="flex flex-wrap items-center gap-2">
                          <Badge
                            variant="outline"
                            className={`h-5 px-1.5 text-badge ${
                              record.result === "ok"
                                ? "text-success-text"
                                : record.result === "skipped"
                                  ? "text-fg-3"
                                  : "text-warning-text"
                            }`}
                          >
                            {record.result}
                          </Badge>
                          <span className="font-medium text-fg-1">
                            {record.kind}
                          </span>
                          <span className="font-mono text-fg-3">
                            {record.timestamp}
                          </span>
                        </div>
                        <div className="mt-1 flex flex-wrap gap-x-3 gap-y-0.5 text-fg-3">
                          {record.modelId && (
                            <span>
                              {record.modelId} → {record.upstreamModel}
                            </span>
                          )}
                          {record.providerName && (
                            <span>{record.providerName}</span>
                          )}
                          {record.clientProtocol !== "unknown" && (
                            <span>
                              {t("cursorGateway.diagnostics.clientProtocol", {
                                value: record.clientProtocol,
                              })}
                            </span>
                          )}
                          <span>
                            {t("cursorGateway.diagnostics.upstreamProtocol", {
                              value: record.upstreamProtocol,
                            })}
                          </span>
                          <span>{record.requestSource}</span>
                          {record.httpStatus != null && (
                            <span>HTTP {record.httpStatus}</span>
                          )}
                          {record.inputTokens != null && (
                            <span>
                              in {record.inputTokens} / out{" "}
                              {record.outputTokens ?? 0}
                            </span>
                          )}
                          {record.cacheReadTokens != null && (
                            <span>cache {record.cacheReadTokens}</span>
                          )}
                          {record.durationMs != null && (
                            <span>{record.durationMs}ms</span>
                          )}
                        </div>
                        {record.errorKind && (
                          <div className="mt-1 text-warning-text">
                            {record.errorKind}
                          </div>
                        )}
                        {record.detail && (
                          <div className="mt-1 break-all font-mono text-fg-3">
                            {record.detail}
                          </div>
                        )}
                      </li>
                    ))}
                  </ul>
                )}
              </section>
            </>
          )}
        </SheetBody>
      </SheetContent>
    </Sheet>
  );
}

function DiagRow({
  label,
  value,
  mono = false,
}: {
  label: string;
  value: string;
  mono?: boolean;
}) {
  return (
    <div className="flex items-start justify-between gap-3">
      <dt className="shrink-0 text-xs text-fg-3">{label}</dt>
      <dd
        className={`min-w-0 break-all text-end text-xs text-fg-1 ${
          mono ? "font-mono" : ""
        }`}
      >
        {value}
      </dd>
    </div>
  );
}

function MigrationDialog({ onClose }: { onClose: () => void }) {
  const { t } = useTranslation();
  const preview = useCursorMigrationPreview(true);
  const apply = useCursorMigrationApply();
  const rollback = useCursorMigrationRollback();
  const data = preview.data;

  return (
    <Dialog open onOpenChange={(open) => !open && onClose()}>
      <DialogContent className="max-w-2xl">
        <DialogHeader>
          <DialogTitle>{t("cursorGateway.migration.title")}</DialogTitle>
          <DialogDescription>
            {t("cursorGateway.migration.description")}
          </DialogDescription>
        </DialogHeader>
        <div className="max-h-[55vh] space-y-3 overflow-y-auto">
          {preview.isLoading && (
            <p className="text-sm text-fg-3">
              {t("cursorGateway.migration.scanning")}
            </p>
          )}
          {data && (
            <>
              {!data.needed && (
                <p className="rounded-lg border border-border bg-subtle px-3 py-2 text-sm text-fg-2">
                  {t("cursorGateway.migration.notNeeded")}
                </p>
              )}
              {data.legacyProviders.map((change) => (
                <div
                  key={change.providerId}
                  className="space-y-1 rounded-lg border border-border px-3 py-2 text-sm"
                >
                  <div className="flex items-center justify-between gap-2">
                    <span className="font-medium text-fg-1">
                      {change.providerName}
                    </span>
                    <span className="text-xs text-fg-3">
                      {change.modelCount} · {change.protocol}
                    </span>
                  </div>
                  <p className="text-xs text-fg-3">{change.note}</p>
                  {change.selectedModels.length > 0 && (
                    <p className="text-xs text-fg-2">
                      {t("cursorGateway.migration.selected")}:{" "}
                      {change.selectedModels.join(", ")}
                    </p>
                  )}
                  {change.unselectedModels.length > 0 && (
                    <p className="text-xs text-fg-3">
                      {t("cursorGateway.migration.unselected")}:{" "}
                      {change.unselectedModels.join(", ")}
                    </p>
                  )}
                </div>
              ))}
              {data.aliasConflicts.length > 0 && (
                <div className="rounded-lg border border-warning-border bg-warning-bg p-3 text-xs text-warning-text">
                  <p className="font-medium">
                    {t("cursorGateway.preview.aliasConflictTitle")}
                  </p>
                  <ul>
                    {data.aliasConflicts.map((conflict) => (
                      <li key={conflict.alias}>
                        {conflict.alias} →{" "}
                        {conflict.resolved
                          .map((item) => item.clientModelId)
                          .join(" / ")}
                      </li>
                    ))}
                  </ul>
                </div>
              )}
              {data.legacyProjectionOrphans.length > 0 && (
                <p className="text-xs text-warning-text">
                  {t("cursorGateway.migration.orphans", {
                    list: data.legacyProjectionOrphans.join(", "),
                  })}
                </p>
              )}
              {data.notes.map((note, index) => (
                <p key={index} className="text-xs text-fg-3">
                  • {note}
                </p>
              ))}
              <p className="text-xs text-fg-3">
                {t("cursorGateway.migration.takeoverNote")}
              </p>
            </>
          )}
        </div>
        <DialogFooter className="justify-between">
          <span className="text-xs text-fg-3">
            {data?.currentProviderId
              ? t("cursorGateway.migration.currentProvider", {
                  id: data.currentProviderId,
                })
              : ""}
          </span>
          <div className="flex flex-wrap gap-2">
            <Button variant="outline" onClick={onClose}>
              {t("common.cancel")}
            </Button>
            {data?.rollbackPointExists && (
              <Button
                variant="neutral"
                disabled={rollback.isPending}
                onClick={() => rollback.mutate()}
              >
                {t("cursorGateway.migration.rollback")}
              </Button>
            )}
            {data?.needed && (
              <Button
                variant="solid"
                disabled={apply.isPending || !data.canApply}
                onClick={() =>
                  apply.mutate(true, {
                    onSuccess: () => onClose(),
                  })
                }
              >
                {apply.isPending && (
                  <Loader2 className="h-3.5 w-3.5 animate-spin" />
                )}
                <Check className="h-3.5 w-3.5" />
                {t("cursorGateway.migration.apply")}
              </Button>
            )}
          </div>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
