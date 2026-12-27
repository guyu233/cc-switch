import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { Loader2, Zap } from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Input, fieldClass } from "@/components/ui/input";
import {
  SettingsRow,
  SettingsSwitchRow,
} from "@/components/settings/SettingsLayout";
import {
  useCursorAccountState,
  useCursorFeatureSettings,
  useCursorGatewayStatus,
  useCursorSelfCheck,
  useForceDisableCursorGateway,
  useForceRestoreCursorAccount,
  useSaveCursorFeatureSettings,
  useSetCursorAccountSimulation,
  useSetCursorGatewayEnabled,
} from "@/hooks/useCursorGateway";
import type { CursorFeatureSettings } from "@/lib/api/cursorGateway";

/**
 * 设置 → 应用配置 → Cursor：所有 Cursor 配置作为同一个 SettingsCard 内的行，
 * 版式与 Codex 区块一致（不再拆成多个独立边框卡片）。
 */
export function CursorGatewaySettingsRows() {
  const { t } = useTranslation();
  const statusQuery = useCursorGatewayStatus();
  const setEnabled = useSetCursorGatewayEnabled();
  const forceDisable = useForceDisableCursorGateway();
  const selfCheck = useCursorSelfCheck();
  const accountQuery = useCursorAccountState();
  const setSimulation = useSetCursorAccountSimulation();
  const forceRestore = useForceRestoreCursorAccount();
  const featureQuery = useCursorFeatureSettings();
  const saveFeatures = useSaveCursorFeatureSettings();
  const [draft, setDraft] = useState<CursorFeatureSettings | null>(null);
  useEffect(() => {
    if (featureQuery.data) setDraft(featureQuery.data);
  }, [featureQuery.data]);

  const status = statusQuery.data;
  const account = accountQuery.data;
  const takeoverOn = Boolean(
    status?.proxyRunning && status?.settings === "applied",
  );
  const busy =
    setEnabled.isPending || forceDisable.isPending || statusQuery.isFetching;
  const lifecycle = status?.lifecycle ?? "not_installed";
  const commit = draft?.commit;
  const dirty =
    !!draft && JSON.stringify(draft) !== JSON.stringify(featureQuery.data);

  return (
    <>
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
            <span onClick={(e) => e.stopPropagation()}>
              <Button
                variant="quiet"
                size="compact"
                disabled={busy || !status}
                onClick={() => setEnabled.mutate(!takeoverOn)}
              >
                {takeoverOn
                  ? t("cursorGateway.actions.restoreDirect")
                  : t("cursorGateway.actions.enable")}
              </Button>
            </span>
          </div>
        }
      />

      {account && (
        <SettingsSwitchRow
          label={t("cursorGateway.account.title")}
          description={
            <div className="space-y-1">
              <p className="text-xs text-fg-3">
                {t("cursorGateway.account.description")}
              </p>
              <div className="flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-fg-3">
                <span>
                  {account.enabled
                    ? t("cursorGateway.account.stateEnabled")
                    : t("cursorGateway.account.stateDisabled")}
                </span>
                {account.injected && (
                  <span>{t("cursorGateway.account.injected")}</span>
                )}
                {account.realAccountPresent && (
                  <span>{t("cursorGateway.account.realAccount")}</span>
                )}
                {account.journalPending && (
                  <>
                    <span>{t("cursorGateway.account.journalPending")}</span>
                    <Button
                      variant="outline"
                      size="compact"
                      disabled={forceRestore.isPending}
                      onClick={() => forceRestore.mutate()}
                    >
                      {t("cursorGateway.account.forceRestore")}
                    </Button>
                  </>
                )}
              </div>
            </div>
          }
          checked={account.enabled}
          disabled={setSimulation.isPending || accountQuery.isFetching}
          onCheckedChange={(checked) => setSimulation.mutate(checked)}
        />
      )}

      {draft && (
        <>
          <SettingsRow
            label={t("cursorGateway.features.tabMode")}
            control={
              <select
                className={`${fieldClass} w-56`}
                value={draft.tab.mode}
                onChange={(e) => {
                  const mode = e.target.value;
                  if (mode === "official")
                    setDraft({ ...draft, tab: { mode: "official" } });
                  else if (mode === "public_pool")
                    setDraft({
                      ...draft,
                      tab: { mode: "public_pool", nodes: [], sticky: null },
                    });
                  else setDraft({ ...draft, tab: { mode: "custom", url: "" } });
                }}
              >
                <option value="official">
                  {t("cursorGateway.features.tabOfficial")}
                </option>
                <option value="public_pool">
                  {t("cursorGateway.features.tabPublicPool")}
                </option>
                <option value="custom">
                  {t("cursorGateway.features.tabCustom")}
                </option>
              </select>
            }
          >
            {draft.tab.mode === "public_pool" && (
              <Input
                className="mt-2"
                value={draft.tab.nodes.join(", ")}
                placeholder={t("cursorGateway.features.nodesPlaceholder")}
                onChange={(e) =>
                  setDraft({
                    ...draft,
                    tab: {
                      mode: "public_pool",
                      nodes: e.target.value
                        .split(",")
                        .map((s) => s.trim())
                        .filter(Boolean),
                      sticky: null,
                    },
                  })
                }
              />
            )}
            {draft.tab.mode === "custom" && (
              <Input
                className="mt-2"
                value={draft.tab.url}
                placeholder="https://"
                onChange={(e) =>
                  setDraft({
                    ...draft,
                    tab: { mode: "custom", url: e.target.value },
                  })
                }
              />
            )}
          </SettingsRow>

          <SettingsRow
            label={t("cursorGateway.features.commitEnable")}
            control={
              <Checkbox
                checked={!!commit}
                aria-label={t("cursorGateway.features.commitEnable")}
                onCheckedChange={(checked) =>
                  setDraft({
                    ...draft,
                    commit: checked
                      ? { provider_id: "", model_id: "", prompt_language: "zh-CN" }
                      : null,
                  })
                }
              />
            }
          >
            {commit && (
              <div className="mt-2 grid gap-2 sm:grid-cols-3">
                <Input
                  value={commit.provider_id}
                  placeholder={t("cursorGateway.features.commitProvider")}
                  onChange={(e) =>
                    setDraft({
                      ...draft,
                      commit: { ...commit, provider_id: e.target.value },
                    })
                  }
                />
                <Input
                  value={commit.model_id}
                  placeholder={t("cursorGateway.features.commitModel")}
                  onChange={(e) =>
                    setDraft({
                      ...draft,
                      commit: { ...commit, model_id: e.target.value },
                    })
                  }
                />
                <Input
                  value={commit.prompt_language}
                  placeholder="zh-CN / en"
                  onChange={(e) =>
                    setDraft({
                      ...draft,
                      commit: { ...commit, prompt_language: e.target.value },
                    })
                  }
                />
              </div>
            )}
          </SettingsRow>

          <SettingsRow label={t("cursorGateway.features.moltenRemote")}>
            <div className="mt-2 grid gap-2 sm:grid-cols-[2fr_1fr_1fr]">
              <Input
                value={draft.molten.remote_url ?? ""}
                placeholder="http://127.0.0.1:port"
                onChange={(e) =>
                  setDraft({
                    ...draft,
                    molten: {
                      ...draft.molten,
                      remote_url: e.target.value.trim() || null,
                    },
                  })
                }
              />
              <Input
                type="number"
                min={1}
                value={draft.molten.max_concurrency}
                aria-label={t("cursorGateway.features.maxConcurrency")}
                placeholder={t("cursorGateway.features.maxConcurrency")}
                onChange={(e) =>
                  setDraft({
                    ...draft,
                    molten: {
                      ...draft.molten,
                      max_concurrency: Math.max(1, Number(e.target.value) || 1),
                    },
                  })
                }
              />
              <Input
                type="number"
                min={1000}
                value={draft.molten.timeout_ms}
                aria-label={t("cursorGateway.features.timeoutMs")}
                placeholder={t("cursorGateway.features.timeoutMs")}
                onChange={(e) =>
                  setDraft({
                    ...draft,
                    molten: {
                      ...draft.molten,
                      timeout_ms: Math.max(1000, Number(e.target.value) || 1000),
                    },
                  })
                }
              />
            </div>
          </SettingsRow>

          <SettingsSwitchRow
            label={t("cursorGateway.features.autoUpdate")}
            checked={draft.auto_update !== false}
            onCheckedChange={(checked) =>
              setDraft({ ...draft, auto_update: checked })
            }
          />

          <SettingsRow
            label={t("cursorGateway.features.title")}
            description={t("cursorGateway.features.description")}
            control={
              <Button
                size="compact"
                disabled={!dirty || saveFeatures.isPending}
                onClick={() => saveFeatures.mutate(draft)}
              >
                {t("cursorGateway.features.save")}
              </Button>
            }
          />
        </>
      )}
    </>
  );
}