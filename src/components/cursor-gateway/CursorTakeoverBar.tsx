import { useState } from "react";
import { useTranslation } from "react-i18next";
import { CircleHelp, Loader2, Route, ShieldAlert } from "lucide-react";
import { Button } from "@/components/ui/button";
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
  useSetCursorGatewayEnabled,
} from "@/hooks/useCursorGateway";
import { toast } from "@/lib/toast";
import { cn } from "@/lib/utils";

/**
 * Cursor 主页顶部的接管按钮：位置和高度对齐 Grok Build 等应用的 ModeTabs 模式行。
 * 打开 = 写入 Cursor 代理设置并启动本地路由网关；关闭 = 确认后恢复接管前的设置。
 */
export function CursorTakeoverBar() {
  const { t } = useTranslation();
  const statusQuery = useCursorGatewayStatus();
  const setEnabled = useSetCursorGatewayEnabled();
  const installCa = useInstallGatewayCa();
  const [confirmDisable, setConfirmDisable] = useState(false);

  const status = statusQuery.data;
  const takeoverOn = Boolean(
    status?.proxyRunning && status?.settings === "applied",
  );
  const busy = setEnabled.isPending || statusQuery.isPending;
  const needsCaTrust = Boolean(status && !status.caTrusted);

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

  return (
    <>
      <div className="flex min-h-12 shrink-0 items-center gap-3 px-6 pt-3">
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

        {needsCaTrust && (
          <Button
            variant="neutral"
            size="compact"
            className="ml-auto"
            disabled={installCa.isPending}
            data-testid="cursor-topbar-install-ca"
            onClick={() => installCa.mutate()}
          >
            {installCa.isPending ? (
              <Loader2
                className="h-3.5 w-3.5 animate-spin"
                aria-hidden="true"
              />
            ) : (
              <ShieldAlert
                className="h-3.5 w-3.5"
                strokeWidth={1.75}
                aria-hidden="true"
              />
            )}
            {t("cursorGateway.ca.install")}
          </Button>
        )}
      </div>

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