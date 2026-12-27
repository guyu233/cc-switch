import { useTranslation } from "react-i18next";
import { Loader2, Zap } from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Switch } from "@/components/ui/switch";
import {
  SettingsCard,
  SettingsRow,
} from "@/components/settings/SettingsLayout";
import {
  AccountSimulationCard,
  FeatureRoutingCard,
} from "@/components/cursor-gateway/CursorGatewayPage";
import {
  useCursorGatewayStatus,
  useCursorSelfCheck,
  useForceDisableCursorGateway,
  useSetCursorGatewayEnabled,
} from "@/hooks/useCursorGateway";

/**
 * 设置 → 应用配置 → Cursor：放置本地接管开关、状态检查、账号模拟与功能路由设置。
 * 主页面只保留与 OpenCode 一致的供应商/模型管理模板。
 */
export function CursorGatewaySettingsSection() {
  const { t } = useTranslation();
  const statusQuery = useCursorGatewayStatus();
  const setEnabled = useSetCursorGatewayEnabled();
  const forceDisable = useForceDisableCursorGateway();
  const selfCheck = useCursorSelfCheck();
  const status = statusQuery.data;
  const takeoverOn = Boolean(
    status?.proxyRunning && status?.settings === "applied",
  );
  const busy =
    setEnabled.isPending || forceDisable.isPending || statusQuery.isFetching;
  const lifecycle = status?.lifecycle ?? "not_installed";
  return (
    <div className="space-y-3">
      <SettingsCard>
        <SettingsRow
          label={t("cursorGateway.gateway.title")}
          description={
            <span className="flex flex-wrap items-center gap-2">
              {status && (
                <Badge variant="outline" className="h-6 px-2 text-badge">
                  {t(`cursorGateway.lifecycle.${lifecycle}`)}
                </Badge>
              )}
              {status?.proxyUrl && (
                <span className="font-mono text-xs">{status.proxyUrl}</span>
              )}
              {status?.conflicts && status.conflicts.length > 0 && (
                <span className="text-warning-text">
                  {t("cursorGateway.gateway.conflicts", {
                    keys: status.conflicts.join(", "),
                  })}
                </span>
              )}
            </span>
          }
          control={
            <div className="flex items-center gap-2">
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
              {status?.conflicts && status.conflicts.length > 0 && (
                <Button
                  variant="outline"
                  size="compact"
                  disabled={busy}
                  onClick={() => forceDisable.mutate()}
                >
                  {t("cursorGateway.actions.forceRestore")}
                </Button>
              )}
              <Switch
                checked={takeoverOn}
                disabled={busy || !status}
                aria-label={t("cursorGateway.gateway.title")}
                onCheckedChange={(checked) => setEnabled.mutate(checked)}
              />
            </div>
          }
        />
      </SettingsCard>
      <AccountSimulationCard />
      <FeatureRoutingCard />
    </div>
  );
}