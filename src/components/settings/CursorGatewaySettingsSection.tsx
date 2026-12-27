import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Input, fieldClass } from "@/components/ui/input";
import {
  SettingsRow,
  SettingsSwitchRow,
} from "@/components/settings/SettingsLayout";
import {
  useCursorFeatureSettings,
  useSaveCursorFeatureSettings,
} from "@/hooks/useCursorGateway";
import type { CursorFeatureSettings } from "@/lib/api/cursorGateway";

/**
 * 设置 → 应用配置 → Cursor：只保留功能路由配置（TAB / Commit / Molten / 自动更新），
 * 与 Codex 区块一样放在同一个 SettingsCard 内分行。
 * 接管开关在 Cursor 供应商页顶部；账号状态由接管自动管理（对齐 CRBYOK），不再在这里配置。
 */
export function CursorGatewaySettingsRows() {
  const { t } = useTranslation();
  const featureQuery = useCursorFeatureSettings();
  const saveFeatures = useSaveCursorFeatureSettings();
  const [draft, setDraft] = useState<CursorFeatureSettings | null>(null);
  useEffect(() => {
    if (featureQuery.data) setDraft(featureQuery.data);
  }, [featureQuery.data]);

  const commit = draft?.commit;
  const dirty =
    !!draft && JSON.stringify(draft) !== JSON.stringify(featureQuery.data);

  return (
    <>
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