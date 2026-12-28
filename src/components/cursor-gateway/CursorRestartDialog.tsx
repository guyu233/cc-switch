import { useSyncExternalStore } from "react";
import { useTranslation } from "react-i18next";
import { Loader2, RotateCw } from "lucide-react";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { useRestartCursor } from "@/hooks/useCursorGateway";
import {
  cursorRestartPromptStore,
  type CursorRestartReason,
} from "@/lib/cursorRestartPrompt";

const TITLE_KEYS: Record<CursorRestartReason, string> = {
  takeoverEnabled: "cursorGateway.restart.titleEnabled",
  takeoverDisabled: "cursorGateway.restart.titleDisabled",
  caInstalled: "cursorGateway.restart.titleCaInstalled",
  caRegenerated: "cursorGateway.restart.titleCaRegenerated",
};

const DESCRIPTION_KEYS: Record<CursorRestartReason, string> = {
  takeoverEnabled: "cursorGateway.restart.descTakeover",
  takeoverDisabled: "cursorGateway.restart.descTakeover",
  caInstalled: "cursorGateway.restart.descCaInstalled",
  caRegenerated: "cursorGateway.restart.descCaRegenerated",
};

/**
 * 全局唯一的重启确认弹窗；由 Cursor 页面顶栏挂载。
 * 任何成功的接管开关 / CA 安装 / CA 重新生成操作都会通过 store 触发。
 */
export function CursorRestartDialog() {
  const { t } = useTranslation();
  const restartCursor = useRestartCursor();
  const state = useSyncExternalStore(
    cursorRestartPromptStore.subscribe,
    cursorRestartPromptStore.getSnapshot,
  );
  const reason = state.reason;
  const busy = restartCursor.isPending;

  const close = () => {
    if (!busy) cursorRestartPromptStore.close();
  };

  return (
    <Dialog
      open={reason !== null}
      onOpenChange={(open) => {
        if (!open) close();
      }}
    >
      <DialogContent data-testid="cursor-restart-dialog">
        <DialogHeader>
          <DialogTitle>
            {reason
              ? t(TITLE_KEYS[reason])
              : t("cursorGateway.restart.titleEnabled")}
          </DialogTitle>
          <DialogDescription>
            {reason
              ? t(DESCRIPTION_KEYS[reason])
              : t("cursorGateway.restart.descTakeover")}
          </DialogDescription>
        </DialogHeader>
        <DialogFooter>
          <Button
            variant="outline"
            disabled={busy}
            data-testid="cursor-restart-later"
            onClick={close}
          >
            {t("cursorGateway.restart.later")}
          </Button>
          <Button
            variant="solid"
            disabled={busy}
            data-testid="cursor-restart-confirm"
            onClick={() => {
              restartCursor.mutate(undefined, {
                onSettled: () => cursorRestartPromptStore.close(),
              });
            }}
          >
            {busy ? (
              <Loader2 className="h-3.5 w-3.5 animate-spin" aria-hidden="true" />
            ) : (
              <RotateCw className="h-3.5 w-3.5" aria-hidden="true" />
            )}
            {busy
              ? t("cursorGateway.restart.busy")
              : t("cursorGateway.restart.confirm")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}