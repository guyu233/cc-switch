import { useState } from "react";
import { useTranslation } from "react-i18next";
import { useQueryClient } from "@tanstack/react-query";
import { CircleHelp, Loader2, RotateCw, Route, ShieldCheck } from "lucide-react";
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
import { HoverTip } from "@/components/ui/hover-tip";
import {
  useCursorGatewayStatus,
  useInstallGatewayCa,
  useRegenerateGatewayCa,
  useSetCursorGatewayEnabled,
} from "@/hooks/useCursorGateway";
import { desktopAppApi } from "@/lib/api/desktopApp";
import { toast } from "@/lib/toast";
import { cn } from "@/lib/utils";
import { requestDesktopAppRestart } from "@/utils/desktopRestartToast";
import { extractErrorMessage } from "@/utils/errorUtils";

/**
 * Cursor 主页顶部的接管按钮：位置和高度对齐 Grok Build 等应用的 ModeTabs 模式行。
 * 打开 = 写入 Cursor 代理设置并启动本地路由网关；关闭 = 确认后恢复接管前的设置。
 */
export function CursorTakeoverBar() {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const statusQuery = useCursorGatewayStatus();
  const setEnabled = useSetCursorGatewayEnabled();
  const installCa = useInstallGatewayCa();
  const regenerateCa = useRegenerateGatewayCa();
  const [restartingCursor, setRestartingCursor] = useState(false);
  const [confirmDisable, setConfirmDisable] = useState(false);
  const [caDialogOpen, setCaDialogOpen] = useState(false);
  const [shouldRegenerate, setShouldRegenerate] = useState(false);

  const status = statusQuery.data;
  const takeoverOn = Boolean(
    status?.proxyRunning && status?.settings === "applied",
  );
  const busy = setEnabled.isPending || statusQuery.isPending;
  const caBusy = installCa.isPending || regenerateCa.isPending;
  const caStateLabel = !status
    ? ""
    : status.caTrusted
      ? t("cursorGateway.status.caTrusted")
      : status.caExists
        ? t("cursorGateway.status.caUntrusted")
        : t("cursorGateway.status.caMissing");

  const handleToggle = () => {
    if (takeoverOn) {
      setConfirmDisable(true);
      return;
    }
    if (!status) return;
    if (!status.caTrusted || status.modelCount === 0) {
      toast.info(t("cursorGateway.topbar.needSetup"));
      return;
    }
    setEnabled.mutate(true);
  };

  /** 走 CCS 统一的桌面应用重启流程：运行中先弹确认（可勾选不再提示），同意后再杀进程并拉起。 */
  const handleRestartCursor = async () => {
    if (restartingCursor) return;
    setRestartingCursor(true);
    try {
      const desktop = await desktopAppApi.getStatus("cursor", false);
      requestDesktopAppRestart({
        app: "cursor",
        displayName: desktop.displayName || "Cursor",
        running: Boolean(desktop.supported && desktop.installed && desktop.running),
        t,
        queryClient,
      });
    } catch (error) {
      toast.error(
        t("appPage.desktopApp.restartFailed", {
          name: "Cursor",
          error: extractErrorMessage(error),
        }),
      );
    } finally {
      setRestartingCursor(false);
    }
  };

  return (
    <>
      <div className="shrink-0 px-6 pt-3">
        <div className="flex min-h-9 items-center gap-3">
        <div
          role="group"
          aria-label={t("cursorGateway.topbar.label")}
          className="inline-flex h-9 shrink-0 items-center rounded-[10px] bg-subtle p-[3px]"
        >
          <button
            type="button"
            role="switch"
            aria-checked={takeoverOn}
            aria-label={t("cursorGateway.topbar.label")}
            disabled={busy}
            onClick={handleToggle}
            className={cn(
              "inline-flex h-[30px] min-w-[120px] items-center justify-center gap-1.5 rounded-[7px] px-4 text-body transition-colors duration-150 disabled:opacity-50",
              takeoverOn
                ? "bg-surface font-semibold text-route-text shadow-sm"
                : "font-medium text-fg-2 hover:text-fg-1",
            )}
          >
            {setEnabled.isPending ? (
              <Loader2 className="h-3.5 w-3.5 animate-spin" aria-hidden="true" />
            ) : (
              <Route
                className="h-3.5 w-3.5"
                strokeWidth={2}
                aria-hidden="true"
              />
            )}
            {t("cursorGateway.topbar.takeover")}
            {takeoverOn && (
              <span
                role="img"
                aria-label={t("mode.active")}
                className="h-1.5 w-1.5 rounded-full bg-route"
              />
            )}
          </button>
        </div>

        <span
          className={cn(
            "text-xs",
            takeoverOn ? "text-route-text" : "text-fg-3",
          )}
        >
          {takeoverOn
            ? t("cursorGateway.topbar.takenOver")
            : t("cursorGateway.topbar.notTakenOver")}
        </span>

        <HoverTip content={t("cursorGateway.topbar.help")}>
          <CircleHelp
            className="h-4 w-4 shrink-0 text-fg-3"
            strokeWidth={1.75}
            aria-hidden="true"
          />
        </HoverTip>

        <Button
          variant="quiet"
          size="compact"
          className="ms-auto"
          disabled={restartingCursor || setEnabled.isPending}
          data-testid="cursor-topbar-restart-cursor"
          onClick={() => void handleRestartCursor()}
        >
          {restartingCursor ? (
            <Loader2
              className="h-3.5 w-3.5 animate-spin"
              aria-hidden="true"
            />
          ) : (
            <RotateCw
              className="h-3.5 w-3.5"
              strokeWidth={1.75}
              aria-hidden="true"
            />
          )}
          {restartingCursor
            ? t("cursorGateway.restart.manualBusy")
            : t("cursorGateway.restart.manual")}
        </Button>

        </div>

        <div
          className="mt-3 overflow-hidden rounded-xl border border-border bg-surface"
          data-testid="cursor-topbar-ca-row"
        >
          <header className="flex min-h-10 items-center justify-between gap-3 border-b border-border px-4">
            <div className="text-sm font-semibold text-fg-1">
              {t("cursorGateway.ca.cardTitle")}
            </div>
            <Button
              variant="neutral"
              size="compact"
              disabled={caBusy}
              data-testid="cursor-topbar-reinstall-ca"
              onClick={() => {
                setShouldRegenerate(false);
                setCaDialogOpen(true);
              }}
            >
              {caBusy ? (
                <Loader2
                  className="h-3.5 w-3.5 animate-spin"
                  aria-hidden="true"
                />
              ) : (
                <ShieldCheck
                  className="h-3.5 w-3.5"
                  strokeWidth={1.75}
                  aria-hidden="true"
                />
              )}
              {caBusy
                ? t("cursorGateway.ca.installing")
                : t("cursorGateway.ca.reinstall")}
            </Button>
          </header>
          <div className="px-4">
            <div className="flex min-h-[46px] flex-col gap-2 py-3 sm:flex-row sm:items-center sm:justify-between sm:gap-5">
              <div className="grid min-w-0 gap-1">
                <strong className="text-sm font-medium text-fg-1">
                  {t("cursorGateway.ca.httpsTitle")}
                </strong>
                <small className="text-xs leading-relaxed text-fg-3">
                  {t("cursorGateway.ca.httpsDescription")}
                </small>
              </div>
              <div className="inline-flex shrink-0 items-center justify-end gap-2">
                <span
                  className={cn(
                    "whitespace-nowrap text-xs font-medium",
                    status?.caTrusted
                      ? "text-route-text"
                      : "text-warning-text",
                  )}
                  data-testid="cursor-topbar-ca-state"
                >
                  {status
                    ? caStateLabel
                    : t("cursorGateway.ca.checking")}
                </span>
              </div>
            </div>
          </div>
        </div>
      </div>

      <Dialog
        open={caDialogOpen}
        onOpenChange={(open) => {
          if (!caBusy) setCaDialogOpen(open);
        }}
      >
        <DialogContent>
          <DialogHeader>
            <DialogTitle>{t("cursorGateway.ca.reinstallTitle")}</DialogTitle>
            <DialogDescription>
              {t("cursorGateway.ca.reinstallDescription")}
            </DialogDescription>
          </DialogHeader>
          <label className="flex items-start gap-2 text-sm text-fg-1">
            <Checkbox
              className="mt-0.5"
              checked={shouldRegenerate}
              disabled={caBusy}
              data-testid="cursor-topbar-regenerate-ca-checkbox"
              onCheckedChange={setShouldRegenerate}
            />
            <span>{t("cursorGateway.ca.regenerateOption")}</span>
          </label>
          {status?.proxyRunning && shouldRegenerate && (
            <p className="text-xs text-fg-3">
              {t("cursorGateway.ca.regenerateWhileRunning")}
            </p>
          )}
          <DialogFooter>
            <Button
              variant="outline"
              disabled={caBusy}
              onClick={() => setCaDialogOpen(false)}
            >
              {t("common.cancel")}
            </Button>
            <Button
              variant="solid"
              disabled={caBusy}
              data-testid="cursor-topbar-ca-confirm"
              onClick={() => {
                const action = shouldRegenerate ? regenerateCa : installCa;
                action.mutate(undefined, {
                  onSettled: () => {
                    setCaDialogOpen(false);
                    setShouldRegenerate(false);
                  },
                });
              }}
            >
              {caBusy && (
                <Loader2 className="h-3.5 w-3.5 animate-spin" />
              )}
              {shouldRegenerate
                ? t("cursorGateway.ca.regenerateConfirm")
                : t("cursorGateway.ca.reinstallConfirm")}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      <Dialog
        open={confirmDisable}
        onOpenChange={(open) => {
          if (!open && !setEnabled.isPending) setConfirmDisable(false);
        }}
      >
        <DialogContent>
          <DialogHeader>
            <DialogTitle>{t("cursorGateway.topbar.disableTitle")}</DialogTitle>
            <DialogDescription>
              {t("cursorGateway.topbar.disableDescription")}
            </DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button
              variant="outline"
              disabled={setEnabled.isPending}
              onClick={() => setConfirmDisable(false)}
            >
              {t("common.cancel")}
            </Button>
            <Button
              variant="solid"
              disabled={setEnabled.isPending}
              onClick={() => {
                setEnabled.mutate(false, {
                  onSettled: () => setConfirmDisable(false),
                });
              }}
            >
              {setEnabled.isPending && (
                <Loader2 className="h-3.5 w-3.5 animate-spin" />
              )}
              {t("cursorGateway.topbar.disableConfirm")}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </>
  );
}