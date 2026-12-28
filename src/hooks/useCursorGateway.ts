/**
 * Cursor 接管 / 目录 React Query hooks
 */

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useTranslation } from "react-i18next";
import { toast } from "@/lib/toast";
import { showDesktopRestartableToast } from "@/utils/desktopRestartToast";
import {
  cursorGatewayApi,
  type CatalogView,
  type CursorGatewayStatus,
  type CursorModelUpsertPayload,
  type CursorProviderPayload,
  type CursorTestRequest,
} from "@/lib/api/cursorGateway";

export const CURSOR_STATUS_KEY = ["cursorGatewayStatus"] as const;
export const CURSOR_CATALOG_KEY = ["cursorCatalogView"] as const;
export const CURSOR_DIAGNOSTICS_KEY = ["cursorGatewayDiagnostics"] as const;
export const CURSOR_MIGRATION_KEY = ["cursorGatewayMigrationPreview"] as const;
export const CURSOR_ACCOUNT_KEY = ["cursorGatewayAccountState"] as const;

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

export function useCursorGatewayStatus() {
  return useQuery({
    queryKey: CURSOR_STATUS_KEY,
    queryFn: cursorGatewayApi.status,
  });
}

export function useCursorCatalogView() {
  return useQuery({
    queryKey: CURSOR_CATALOG_KEY,
    queryFn: cursorGatewayApi.catalogView,
  });
}

export function useCursorGatewayDiagnostics(limit = 100) {
  return useQuery({
    queryKey: [...CURSOR_DIAGNOSTICS_KEY, limit],
    queryFn: () => cursorGatewayApi.diagnostics(limit),
  });
}

export function useCursorMigrationPreview(enabled = true) {
  return useQuery({
    queryKey: CURSOR_MIGRATION_KEY,
    queryFn: cursorGatewayApi.migrationPreview,
    enabled,
  });
}

export function useCursorAccountState() {
  return useQuery({
    queryKey: CURSOR_ACCOUNT_KEY,
    queryFn: cursorGatewayApi.accountStatus,
  });
}

export function useSetCursorAccountSimulation() {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const invalidate = useInvalidateCursor();
  return useMutation({
    mutationFn: cursorGatewayApi.setAccountSimulation,
    onSuccess: (state) => {
      queryClient.setQueryData(CURSOR_ACCOUNT_KEY, state);
      invalidate();
      void queryClient.invalidateQueries({ queryKey: CURSOR_ACCOUNT_KEY });
    },
    onError: (error: unknown) => {
      toast.error(
        t("cursorGateway.account.toggleFailed", {
          error: errorMessage(error),
        }),
      );
    },
  });
}

export function useForceRestoreCursorAccount() {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const invalidate = useInvalidateCursor();
  return useMutation({
    mutationFn: cursorGatewayApi.forceRestoreAccount,
    onSuccess: () => {
      void queryClient.invalidateQueries({ queryKey: CURSOR_ACCOUNT_KEY });
      invalidate();
      toast.success(t("cursorGateway.account.restoreDone"));
    },
    onError: (error: unknown) => {
      toast.error(errorMessage(error));
    },
  });
}

function useInvalidateCursor() {
  const queryClient = useQueryClient();
  return () => {
    void queryClient.invalidateQueries({ queryKey: CURSOR_STATUS_KEY });
    void queryClient.invalidateQueries({ queryKey: CURSOR_CATALOG_KEY });
    void queryClient.invalidateQueries({ queryKey: CURSOR_DIAGNOSTICS_KEY });
    void queryClient.invalidateQueries({ queryKey: CURSOR_MIGRATION_KEY });
  };
}

function useCatalogMutation<TArg>(
  mutationFn: (arg: TArg) => Promise<CatalogView>,
  successMessage?: string,
) {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const invalidate = useInvalidateCursor();
  return useMutation({
    mutationFn,
    onSuccess: (view) => {
      queryClient.setQueryData(CURSOR_CATALOG_KEY, view);
      invalidate();
      if (successMessage) {
        toast.success(t(successMessage));
      }
    },
    onError: (error: unknown) => {
      toast.error(errorMessage(error));
    },
  });
}

export function useSaveCursorProvider() {
  return useCatalogMutation<CursorProviderPayload>(
    cursorGatewayApi.saveProvider,
    "cursorGateway.toast.saved",
  );
}

export function useSetCursorProviderEnabled() {
  return useCatalogMutation<
    Parameters<typeof cursorGatewayApi.setProviderEnabled>[0]
  >(cursorGatewayApi.setProviderEnabled, "cursorGateway.toast.saved");
}

export function useDeleteCursorProvider() {
  return useCatalogMutation<string>(
    cursorGatewayApi.deleteProvider,
    "cursorGateway.toast.deleted",
  );
}

export function useUpsertCursorModel() {
  return useCatalogMutation<CursorModelUpsertPayload>(
    cursorGatewayApi.upsertModel,
    "cursorGateway.toast.saved",
  );
}

export function useSetCursorModelEnabled() {
  return useCatalogMutation<
    Parameters<typeof cursorGatewayApi.setModelEnabled>[0]
  >(cursorGatewayApi.setModelEnabled);
}

export function useDeleteCursorModel() {
  return useCatalogMutation<Parameters<typeof cursorGatewayApi.deleteModel>[0]>(
    cursorGatewayApi.deleteModel,
    "cursorGateway.toast.deleted",
  );
}

export function useDiscoverCursorModels() {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const invalidate = useInvalidateCursor();
  return useMutation({
    mutationFn: (providerId: string) => cursorGatewayApi.discover(providerId),
    onSuccess: (discovery) => {
      invalidate();
      void queryClient.invalidateQueries({ queryKey: CURSOR_CATALOG_KEY });
      toast.success(
        t("cursorGateway.toast.discovered", { count: discovery.models.length }),
      );
    },
    onError: (error: unknown) => {
      // 刷新失败保留上次候选，只提示错误。
      invalidate();
      toast.error(
        t("cursorGateway.toast.discoverFailed", { error: errorMessage(error) }),
      );
    },
  });
}

export function useTestCursorModel() {
  const { t } = useTranslation();
  const invalidate = useInvalidateCursor();
  return useMutation({
    mutationFn: (request: CursorTestRequest) =>
      cursorGatewayApi.testModel(request),
    onSuccess: (result) => {
      invalidate();
      if (result.ok) {
        toast.success(
          t("cursorGateway.toast.testOk", {
            ms: result.durationMs,
            protocol: result.upstreamProtocol,
          }),
        );
      } else {
        toast.error(
          t("cursorGateway.toast.testFailed", {
            error: result.message ?? result.errorKind ?? "",
          }),
        );
      }
    },
    onError: (error: unknown) => {
      toast.error(errorMessage(error));
    },
  });
}

export function useBatchTestCursorModels() {
  const { t } = useTranslation();
  const invalidate = useInvalidateCursor();
  return useMutation({
    mutationFn: (providerId?: string) => cursorGatewayApi.batchTest(providerId),
    onSuccess: (batch) => {
      invalidate();
      if (batch.total === 0) {
        toast.info(t("cursorGateway.toast.batchEmpty"));
      } else if (batch.failed === 0) {
        toast.success(
          t("cursorGateway.toast.batchOk", {
            passed: batch.passed,
            total: batch.total,
          }),
        );
      } else {
        toast.error(
          t("cursorGateway.toast.batchPartial", {
            passed: batch.passed,
            failed: batch.failed,
            total: batch.total,
          }),
        );
      }
    },
    onError: (error: unknown) => {
      toast.error(errorMessage(error));
    },
  });
}

export function useProbeCursorTabNodes() {
  const { t } = useTranslation();
  return useMutation({
    mutationFn: () => cursorGatewayApi.probeTabNodes(),
    onSuccess: (results) => {
      const ok = results.filter((item) => item.ok).length;
      if (results.length === 0) {
        toast.info(t("cursorGateway.toast.probeEmpty"));
      } else {
        toast.success(
          t("cursorGateway.toast.probeDone", { ok, total: results.length }),
        );
      }
    },
    onError: (error: unknown) => {
      toast.error(errorMessage(error));
    },
  });
}

export function useInstallGatewayCa() {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const invalidate = useInvalidateCursor();
  return useMutation({
    mutationFn: cursorGatewayApi.installCa,
    onSuccess: () => {
      invalidate();
      showDesktopRestartableToast({
        app: "cursor",
        message: t("cursorGateway.ca.installed"),
        t,
        options: { closeButton: true },
        queryClient,
        requireRunning: true,
        appendRestartHint: true,
      });
    },
    onError: (error: unknown) => {
      toast.error(
        t("cursorGateway.ca.installFailed", { error: errorMessage(error) }),
      );
    },
  });
}

export function useRegenerateGatewayCa() {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const invalidate = useInvalidateCursor();
  return useMutation({
    mutationFn: cursorGatewayApi.regenerateCa,
    onSuccess: () => {
      invalidate();
      showDesktopRestartableToast({
        app: "cursor",
        message: t("cursorGateway.ca.regenerated"),
        t,
        options: { closeButton: true },
        queryClient,
        requireRunning: true,
        appendRestartHint: true,
      });
    },
    onError: (error: unknown) => {
      toast.error(
        t("cursorGateway.ca.regenerateFailed", {
          error: errorMessage(error),
        }),
      );
    },
  });
}

export function useRemoveGatewayCa() {
  const { t } = useTranslation();
  const invalidate = useInvalidateCursor();
  return useMutation({
    mutationFn: cursorGatewayApi.removeCa,
    onSuccess: () => {
      toast.success(t("cursorGateway.ca.removed"));
      invalidate();
    },
    onError: (error: unknown) => {
      toast.error(
        t("cursorGateway.ca.removeFailed", { error: errorMessage(error) }),
      );
    },
  });
}

export function useExportGatewayCa() {
  const { t } = useTranslation();
  return useMutation({
    mutationFn: cursorGatewayApi.exportCa,
    onSuccess: (pem: string) => {
      void navigator.clipboard?.writeText(pem).then(
        () => toast.success(t("cursorGateway.ca.copied")),
        () => toast.error(t("cursorGateway.ca.copyFailed")),
      );
    },
    onError: (error: unknown) => {
      toast.error(
        t("cursorGateway.ca.exportFailed", { error: errorMessage(error) }),
      );
    },
  });
}

export function useSetCursorGatewayEnabled() {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const invalidate = useInvalidateCursor();
  return useMutation({
    mutationFn: (enabled: boolean): Promise<CursorGatewayStatus> =>
      enabled ? cursorGatewayApi.enable() : cursorGatewayApi.disable(),
    onSuccess: (status, enabled) => {
      queryClient.setQueryData(CURSOR_STATUS_KEY, status);
      invalidate();
      showDesktopRestartableToast({
        app: "cursor",
        message: t(
          enabled
            ? "cursorGateway.takeover.enabled"
            : "cursorGateway.takeover.disabled",
        ),
        t,
        options: { closeButton: true },
        queryClient,
        requireRunning: true,
        appendRestartHint: true,
      });
    },
    onError: (error: unknown, enabled) => {
      invalidate();
      toast.error(
        t(
          enabled
            ? "cursorGateway.takeover.enableFailed"
            : "cursorGateway.takeover.disableFailed",
          { error: errorMessage(error) },
        ),
      );
    },
  });
}

export function useForceDisableCursorGateway() {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const invalidate = useInvalidateCursor();
  return useMutation({
    mutationFn: cursorGatewayApi.disableForce,
    onSuccess: (status) => {
      queryClient.setQueryData(CURSOR_STATUS_KEY, status);
      invalidate();
      showDesktopRestartableToast({
        app: "cursor",
        message: t("cursorGateway.takeover.forceDisabled"),
        t,
        options: { closeButton: true },
        queryClient,
        requireRunning: true,
        appendRestartHint: true,
      });
    },
    onError: (error: unknown) => {
      toast.error(errorMessage(error));
    },
  });
}

export function useCursorSelfCheck() {
  const { t } = useTranslation();
  const invalidate = useInvalidateCursor();
  return useMutation({
    mutationFn: cursorGatewayApi.selfCheck,
    onSuccess: (record) => {
      invalidate();
      if (record.result === "ok") {
        toast.success(t("cursorGateway.toast.selfCheckOk"));
      } else {
        toast.error(t("cursorGateway.toast.selfCheckIssues"));
      }
    },
    onError: (error: unknown) => {
      toast.error(errorMessage(error));
    },
  });
}

export function useCursorExportReport() {
  const { t } = useTranslation();
  return useMutation({
    mutationFn: cursorGatewayApi.exportReport,
    onSuccess: (report: string) => {
      void navigator.clipboard?.writeText(report).then(
        () => toast.success(t("cursorGateway.diagnostics.reportCopied")),
        () => toast.error(t("cursorGateway.diagnostics.reportCopyFailed")),
      );
    },
    onError: (error: unknown) => {
      toast.error(errorMessage(error));
    },
  });
}

export function useClearCursorDiagnostics() {
  const { t } = useTranslation();
  const invalidate = useInvalidateCursor();
  return useMutation({
    mutationFn: cursorGatewayApi.clearDiagnostics,
    onSuccess: () => {
      invalidate();
      toast.success(t("cursorGateway.diagnostics.cleared"));
    },
    onError: (error: unknown) => {
      toast.error(errorMessage(error));
    },
  });
}

export function useCursorMigrationApply() {
  const { t } = useTranslation();
  const invalidate = useInvalidateCursor();
  return useMutation({
    mutationFn: (confirm: boolean) => cursorGatewayApi.migrationApply(confirm),
    onSuccess: (result) => {
      invalidate();
      toast.success(
        t("cursorGateway.migration.applied", {
          count: result.migratedProviders,
        }),
      );
    },
    onError: (error: unknown) => {
      toast.error(errorMessage(error));
    },
  });
}

export function useCursorMigrationRollback() {
  const { t } = useTranslation();
  const invalidate = useInvalidateCursor();
  return useMutation({
    mutationFn: cursorGatewayApi.migrationRollback,
    onSuccess: (count) => {
      invalidate();
      toast.success(t("cursorGateway.migration.rolledBack", { count }));
    },
    onError: (error: unknown) => {
      toast.error(errorMessage(error));
    },
  });
}

export const CURSOR_FEATURES_KEY = ["cursorGatewayFeatures"] as const;

export function useCursorFeatureSettings() {
  return useQuery({
    queryKey: CURSOR_FEATURES_KEY,
    queryFn: cursorGatewayApi.featureSettings,
  });
}

export function useSaveCursorFeatureSettings() {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const invalidate = useInvalidateCursor();
  return useMutation({
    mutationFn: cursorGatewayApi.saveFeatureSettings,
    onSuccess: (settings) => {
      queryClient.setQueryData(CURSOR_FEATURES_KEY, settings);
      invalidate();
      toast.success(t("cursorGateway.features.saved"));
    },
    onError: (error) => toast.error(errorMessage(error)),
  });
}
