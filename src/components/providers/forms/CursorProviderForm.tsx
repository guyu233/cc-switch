import { useEffect, useMemo, useRef, useState } from "react";
import { useForm } from "react-hook-form";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { Form, FormLabel } from "@/components/ui/form";
import JsonEditor from "@/components/JsonEditor";
import { useDarkMode } from "@/hooks/useDarkMode";
import { toast } from "@/lib/toast";
import type { ProviderFormData } from "@/lib/schemas/provider";
import {
  fetchModelsForConfig,
  showFetchModelsError,
  type FetchedModel,
} from "@/lib/api/model-fetch";
import type { ProviderCategory } from "@/types";
import type { ProviderFormProps } from "./ProviderForm";
import { ProviderPresetSelector, type PresetEntry } from "./ProviderPresetSelector";
import {
  CursorFormFields,
  CURSOR_ADD_MODEL_BUTTON,
  CURSOR_API_KEY_FIELD,
  CURSOR_BASE_URL_FIELD,
  CURSOR_JSON_FIELD,
  cursorModelField,
  type CursorModelRow,
} from "./CursorFormFields";
import { FieldError } from "./shared";
import { NAME_FIELD, isHttpUrl, type FormIssue } from "./helpers/formIssues";
import { useFormIssues } from "./hooks/useFormIssues";
import {
  CURSOR_PROTOCOLS,
  cursorProviderPresets,
  type CursorProtocol,
} from "@/config/cursorProviderPresets";
import { cn } from "@/lib/utils";

interface CursorSettings {
  baseUrl: string;
  apiKey: string;
  protocol: CursorProtocol;
  fullUrl: boolean;
  models: CursorModelRow[];
  raw: Record<string, unknown>;
}

const cursorPresetEntries: PresetEntry[] = cursorProviderPresets.map(
  (preset, index) => ({
    id: `cursor-${index}`,
    preset,
  }),
);

const presetById = (id: string) => {
  if (!id.startsWith("cursor-")) return undefined;
  const index = Number(id.slice("cursor-".length));
  return Number.isInteger(index) ? cursorProviderPresets[index] : undefined;
};

let rowSequence = 0;
const nextRowKey = () => `cursor-row-${rowSequence++}`;

function emptyRow(): CursorModelRow {
  return {
    rowKey: nextRowKey(),
    id: "",
    displayName: "",
    upstreamModel: "",
    notes: "",
    contextWindow: "",
    maxOutputTokens: "",
    reasoningEffort: "",
    images: "",
    thinking: "",
    tools: "",
    raw: {},
  };
}

function textOf(value: unknown): string {
  return typeof value === "string"
    ? value
    : typeof value === "number"
      ? String(value)
      : "";
}

function capabilityOf(
  capabilities: Record<string, unknown> | undefined,
  key: string,
): string {
  const value = capabilities?.[key];
  return typeof value === "boolean" ? String(value) : "";
}

function isPlainObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function isCursorProtocol(value: string): value is CursorProtocol {
  return (CURSOR_PROTOCOLS as readonly string[]).includes(value);
}

/**
 * 把供应商行的 `settingsConfig` 读成 Cursor 表单状态。模型 ID 是 Cursor 里看到的
 * 名字（全局唯一），上游模型名是发给供应商的真实模型名；未知字段保存在 raw 里原样写回。
 */
function readSettings(
  settings: Record<string, unknown> | undefined,
): CursorSettings {
  const raw = isPlainObject(settings) ? settings : {};
  const models = Array.isArray(raw.models)
    ? (raw.models as Array<Record<string, unknown>>).map((model) => {
        const value = isPlainObject(model) ? model : {};
        const capabilities = isPlainObject(value.capabilities)
          ? value.capabilities
          : undefined;
        return {
          ...emptyRow(),
          id: textOf(value.id),
          displayName: textOf(value.displayName),
          upstreamModel: textOf(value.upstreamModel),
          notes: textOf(value.notes),
          contextWindow: textOf(value.contextWindow),
          maxOutputTokens: textOf(value.maxOutputTokens),
          reasoningEffort: textOf(value.reasoningEffort),
          images: capabilityOf(capabilities, "images"),
          thinking: capabilityOf(capabilities, "thinking"),
          tools: capabilityOf(capabilities, "tools"),
          raw: value,
        };
      })
    : [];
  const rawProtocol = textOf(raw.protocol);
  return {
    baseUrl: textOf(raw.baseUrl),
    apiKey: textOf(raw.apiKey),
    protocol: isCursorProtocol(rawProtocol) ? rawProtocol : "openai_chat",
    fullUrl: raw.fullUrl === true,
    models: models.length > 0 ? models : [emptyRow()],
    raw,
  };
}

function positiveIntegerOrError(
  value: string,
  errorMessage: string,
): { value?: number; error?: string } {
  const trimmed = value.trim();
  if (!trimmed) return {};
  if (!/^\d+$/.test(trimmed) || Number(trimmed) <= 0) {
    return { error: errorMessage };
  }
  return { value: Number(trimmed) };
}

function buildSettingsPayload(input: {
  rawSettings: Record<string, unknown>;
  baseUrl: string;
  apiKey: string;
  protocol: CursorProtocol;
  fullUrl: boolean;
  models: CursorModelRow[];
}): Record<string, unknown> {
  const { rawSettings, baseUrl, apiKey, protocol, fullUrl, models } = input;
  const settings: Record<string, unknown> = { ...rawSettings };
  delete settings.models;
  settings.baseUrl = baseUrl.trim();
  settings.apiKey = apiKey.trim();
  if (rawSettings.protocol !== undefined || protocol !== "openai_chat") {
    settings.protocol = protocol;
  }
  if (rawSettings.fullUrl !== undefined || fullUrl) {
    settings.fullUrl = fullUrl;
  }
  if (
    rawSettings.schemaVersion !== undefined ||
    protocol !== "openai_chat" ||
    fullUrl
  ) {
    settings.schemaVersion = 2;
  }
  settings.models = models.map((row) => {
    const out: Record<string, unknown> = { ...row.raw };
    out.id = row.id.trim();
    out.displayName = row.displayName.trim() || row.id.trim();
    out.upstreamModel = row.upstreamModel.trim();

    const syncString = (key: string, value: string) => {
      if (value.trim()) out[key] = value.trim();
      else delete out[key];
    };
    syncString("notes", row.notes);
    syncString("reasoningEffort", row.reasoningEffort);

    const contextWindow = row.contextWindow.trim();
    if (contextWindow) out.contextWindow = Number(contextWindow);
    else delete out.contextWindow;
    const maxOutputTokens = row.maxOutputTokens.trim();
    if (maxOutputTokens) out.maxOutputTokens = Number(maxOutputTokens);
    else delete out.maxOutputTokens;

    const rawCapabilities = isPlainObject(row.raw.capabilities)
      ? row.raw.capabilities
      : {};
    const capabilities: Record<string, unknown> = { ...rawCapabilities };
    for (const [key, value] of [
      ["images", row.images],
      ["thinking", row.thinking],
      ["tools", row.tools],
    ] as const) {
      if (value === "true") capabilities[key] = true;
      else if (value === "false") capabilities[key] = false;
      else delete capabilities[key];
    }
    if (Object.keys(capabilities).length > 0) {
      out.capabilities = capabilities;
    } else {
      delete out.capabilities;
    }
    return out;
  });
  return settings;
}

function isEmptyRow(row: CursorModelRow): boolean {
  return !row.id.trim() && !row.displayName.trim() && !row.upstreamModel.trim();
}

/**
 * Cursor 的供应商表单：沿用 OpenCode / Pi / Hermes / DSH 的 CCS 表单模板。
 * 新增时先选预设，再在同一张表单里配置接口、Key、Base URL、模型列表和高级选项，
 * 底部是可编辑并校验的配置 JSON；保存后由后端 `cursor_direct` 投影进本地代理。
 */
export function CursorProviderForm({
  providerId,
  submitLabel,
  onSubmit,
  onCancel,
  onSubmittingChange,
  initialData,
  showButtons = true,
}: ProviderFormProps) {
  const { t } = useTranslation();
  const isDarkMode = useDarkMode();
  const initial = readSettings(initialData?.settingsConfig);

  const [presetId, setPresetId] = useState("custom");
  const [category, setCategory] = useState<ProviderCategory>(
    initialData?.category ?? "custom",
  );
  const [baseUrl, setBaseUrl] = useState(initial.baseUrl);
  const [apiKey, setApiKey] = useState(initial.apiKey);
  const [protocol, setProtocol] = useState<CursorProtocol>(initial.protocol);
  const [fullUrl, setFullUrl] = useState(initial.fullUrl);
  const [rawSettings, setRawSettings] = useState<Record<string, unknown>>(
    initial.raw,
  );
  const [models, setModels] = useState<CursorModelRow[]>(initial.models);
  const [expandedModels, setExpandedModels] = useState<Set<string>>(
    () => new Set(),
  );
  const [fetchedModels, setFetchedModels] = useState<FetchedModel[]>([]);
  const [isFetchingModels, setIsFetchingModels] = useState(false);
  const [busy, setBusy] = useState(false);
  const [submitError, setSubmitError] = useState("");
  const [jsonValid, setJsonValid] = useState(true);
  const [jsonText, setJsonText] = useState(() =>
    JSON.stringify(
      buildSettingsPayload({
        rawSettings: initial.raw,
        baseUrl: initial.baseUrl,
        apiKey: initial.apiKey,
        protocol: initial.protocol,
        fullUrl: initial.fullUrl,
        models: initial.models.filter((row) => !isEmptyRow(row)),
      }),
      null,
      2,
    ),
  );

  const form = useForm<ProviderFormData>({
    defaultValues: {
      name: initialData?.name ?? "",
      notes: initialData?.notes ?? "",
      websiteUrl: initialData?.websiteUrl ?? "",
      icon: initialData?.icon ?? "",
      iconColor: initialData?.iconColor ?? "",
      settingsConfig: JSON.stringify(initialData?.settingsConfig ?? {}),
    },
  });
  const name = form.watch("name");

  const filledModels = useMemo(
    () => models.filter((row) => !isEmptyRow(row)),
    [models],
  );

  const settingsPreview = useMemo(
    () =>
      buildSettingsPayload({
        rawSettings,
        baseUrl,
        apiKey,
        protocol,
        fullUrl,
        models: filledModels,
      }),
    [rawSettings, baseUrl, apiKey, protocol, fullUrl, filledModels],
  );

  // Keep the JSON editor in sync with structured fields. Edits coming from the
  // JSON editor itself are left exactly as typed until a structured field changes.
  const jsonSourceRef = useRef<"editor" | "structured" | null>("structured");

  useEffect(() => {
    if (!jsonValid) return;
    if (jsonSourceRef.current === "editor") {
      jsonSourceRef.current = null;
      return;
    }
    const next = JSON.stringify(settingsPreview, null, 2);
    setJsonText((current) => (current === next ? current : next));
  }, [settingsPreview, jsonValid]);

  const issueList: FormIssue[] = [];
  if (!name.trim()) {
    issueList.push({
      field: NAME_FIELD,
      message: t("providerForm.fillSupplierName"),
    });
  }
  if (!apiKey.trim()) {
    issueList.push({
      field: CURSOR_API_KEY_FIELD,
      message: t("cursor.gateway.form.apiKeyRequired"),
    });
  }
  if (!isHttpUrl(baseUrl)) {
    issueList.push({
      field: CURSOR_BASE_URL_FIELD,
      message: t("cursor.gateway.form.baseUrlInvalid"),
    });
  }
  if (!jsonValid) {
    issueList.push({
      field: CURSOR_JSON_FIELD,
      message: t("providerForm.configJsonError"),
      live: true,
    });
  }

  const idCounts = new Map<string, number>();
  for (const row of filledModels) {
    const id = row.id.trim();
    if (id) idCounts.set(id, (idCounts.get(id) ?? 0) + 1);
  }

  if (filledModels.length === 0) {
    issueList.push({
      field: CURSOR_ADD_MODEL_BUTTON,
      message: t("cursor.gateway.form.modelsRequired"),
    });
  } else {
    for (const row of filledModels) {
      const reveal = () => {
        setExpandedModels((current) => {
          if (current.has(row.rowKey)) return current;
          const next = new Set(current);
          next.add(row.rowKey);
          return next;
        });
      };
      const idField = cursorModelField(row.rowKey, "id");
      const upstreamField = cursorModelField(row.rowKey, "upstreamModel");
      const contextField = cursorModelField(row.rowKey, "contextWindow");
      const outputField = cursorModelField(row.rowKey, "maxOutputTokens");
      const id = row.id.trim();
      if (!id) {
        issueList.push({
          field: idField,
          message: t("cursor.gateway.form.modelIdRequired"),
          reveal,
        });
      } else if ((idCounts.get(id) ?? 0) > 1) {
        issueList.push({
          field: idField,
          message: t("cursor.gateway.form.modelIdDuplicate"),
          live: true,
          reveal,
        });
      }
      if (!row.upstreamModel.trim()) {
        issueList.push({
          field: upstreamField,
          message: t("cursor.gateway.form.upstreamModelRequired"),
          reveal,
        });
      }
      if (
        positiveIntegerOrError(
          row.contextWindow,
          t("cursor.gateway.form.positiveInteger"),
        ).error
      ) {
        issueList.push({
          field: contextField,
          message: t("cursor.gateway.form.positiveInteger"),
          reveal,
        });
      }
      if (
        positiveIntegerOrError(
          row.maxOutputTokens,
          t("cursor.gateway.form.positiveInteger"),
        ).error
      ) {
        issueList.push({
          field: outputField,
          message: t("cursor.gateway.form.positiveInteger"),
          reveal,
        });
      }
    }
  }

  const { errorFor: issueErrorFor, blockSave } = useFormIssues(
    issueList,
    `${presetId}:${providerId ?? "new"}`,
  );

  const handleJsonChange = (text: string) => {
    jsonSourceRef.current = "editor";
    setJsonText(text);
    try {
      const parsed: unknown = JSON.parse(text);
      if (!isPlainObject(parsed)) throw new Error("settings must be an object");
      const next = readSettings(parsed);
      setRawSettings(next.raw);
      setBaseUrl(next.baseUrl);
      setApiKey(next.apiKey);
      setProtocol(next.protocol);
      setFullUrl(next.fullUrl);
      setModels(next.models);
      setJsonValid(true);
    } catch {
      setJsonValid(false);
    }
  };

  const selectPreset = (id: string) => {
    setPresetId(id);
    const preset = id === "custom" ? undefined : presetById(id);
    const settings = preset?.settingsConfig ?? {};
    const next = readSettings(settings);
    jsonSourceRef.current = "structured";
    setJsonValid(true);
    setExpandedModels(new Set());
    setFetchedModels([]);
    setRawSettings(next.raw);
    setBaseUrl(next.baseUrl);
    setApiKey(next.apiKey);
    setProtocol(next.protocol);
    setFullUrl(next.fullUrl);
    setModels(next.models);
    setCategory(preset?.category ?? "custom");
    form.reset({
      name: preset?.nameKey ? t(preset.nameKey) : (preset?.name ?? ""),
      notes: "",
      websiteUrl: preset?.websiteUrl ?? "",
      icon: preset?.icon ?? "",
      iconColor: preset?.iconColor ?? "",
      settingsConfig: JSON.stringify(settings),
    });
  };

  const handleFetchModels = () => {
    if (!baseUrl.trim() || !apiKey.trim()) {
      showFetchModelsError(null, t, {
        hasApiKey: Boolean(apiKey.trim()),
        hasBaseUrl: Boolean(baseUrl.trim()),
      });
      return;
    }
    setIsFetchingModels(true);
    fetchModelsForConfig(baseUrl.trim(), apiKey.trim())
      .then((result) => {
        const list = [...new Map(result.map((m) => [m.id, m])).values()];
        setFetchedModels(list);
        if (list.length === 0) toast.info(t("providerForm.fetchModelsEmpty"));
      })
      .catch((err) => {
        console.warn("[ModelFetch] Failed:", err);
        showFetchModelsError(err, t);
      })
      .finally(() => setIsFetchingModels(false));
  };

  const handleApplyFetchedModels = ({
    add,
    remove,
  }: {
    add: string[];
    remove: string[];
  }) => {
    setModels((rows) => {
      const kept = remove.length
        ? rows.filter((row) => !remove.includes(row.id.trim()))
        : rows;
      const existing = new Set(kept.map((row) => row.id.trim()));
      const additions = add
        .filter((id) => !existing.has(id))
        .map((id) => ({
          ...emptyRow(),
          id,
          displayName: id,
          upstreamModel: id,
        }));
      return [...kept, ...additions];
    });
  };

  const toggleModelExpanded = (rowKey: string) => {
    setExpandedModels((current) => {
      const next = new Set(current);
      if (next.has(rowKey)) next.delete(rowKey);
      else next.add(rowKey);
      return next;
    });
  };

  const selectedPreset = presetId === "custom" ? undefined : presetById(presetId);

  return (
    <Form {...form}>
      <form
        id="provider-form"
        className="space-y-6"
        noValidate
        onSubmit={form.handleSubmit(async (identity) => {
          setSubmitError("");
          if (busy) return;
          if (blockSave()) return;
          setBusy(true);
          onSubmittingChange?.(true);
          try {
            const settings = buildSettingsPayload({
              rawSettings,
              baseUrl,
              apiKey,
              protocol,
              fullUrl,
              models: filledModels,
            });
            await onSubmit({
              ...identity,
              name: identity.name.trim(),
              settingsConfig: JSON.stringify(settings),
              presetId: presetId === "custom" ? undefined : presetId,
              presetCategory: category,
              providerKey: providerId,
            });
          } catch (error) {
            setSubmitError(
              error instanceof Error ? error.message : String(error),
            );
          } finally {
            setBusy(false);
            onSubmittingChange?.(false);
          }
        })}
      >
        {!initialData && (
          <ProviderPresetSelector
            selectedPresetId={presetId}
            presetEntries={cursorPresetEntries}
            onPresetChange={selectPreset}
            category={category}
          />
        )}

        {submitError && (
          <p role="alert" className="text-sm text-destructive">
            {submitError}
          </p>
        )}

        {!jsonValid && (
          <p
            role="status"
            className="rounded-lg border border-transparent bg-warning-soft px-4 py-3 text-sm text-warning-text"
          >
            {t("providerForm.configJsonError")}
          </p>
        )}

        <fieldset
          disabled={busy || !jsonValid}
          className={cn(
            "min-w-0 space-y-6 border-0 p-0",
            (busy || !jsonValid) && "opacity-50",
          )}
        >
          <CursorFormFields
            form={form}
            nameError={issueErrorFor(NAME_FIELD)}
            category={category}
            shouldShowApiKeyLink={Boolean(selectedPreset?.apiKeyUrl)}
            apiKeyUrl={selectedPreset?.apiKeyUrl ?? ""}
            isPartner={selectedPreset?.isPartner}
            partnerPromotionKey={selectedPreset?.partnerPromotionKey}
            protocol={protocol}
            onProtocolChange={setProtocol}
            apiKey={apiKey}
            onApiKeyChange={setApiKey}
            baseUrl={baseUrl}
            onBaseUrlChange={setBaseUrl}
            fullUrl={fullUrl}
            onFullUrlChange={setFullUrl}
            models={models}
            onModelsChange={setModels}
            expandedModels={expandedModels}
            onToggleModelExpanded={toggleModelExpanded}
            fetchedModels={fetchedModels}
            onFetchModels={handleFetchModels}
            isFetchingModels={isFetchingModels}
            onApplyFetchedModels={handleApplyFetchedModels}
            errorFor={issueErrorFor}
          />
        </fieldset>

        <div className="space-y-2">
          <FormLabel htmlFor={CURSOR_JSON_FIELD}>
            {t("provider.configJson")}
          </FormLabel>
          <JsonEditor
            id={CURSOR_JSON_FIELD}
            ariaLabel={t("provider.configJson")}
            value={jsonText}
            onChange={handleJsonChange}
            height={Math.max(
              160,
              Math.min(420, jsonText.split("\n").length * 20 + 20),
            )}
            showValidation
            language="json"
            darkMode={isDarkMode}
          />
          <FieldError
            field={CURSOR_JSON_FIELD}
            message={issueErrorFor(CURSOR_JSON_FIELD)}
          />
        </div>

        {showButtons && (
          <div className="flex justify-end gap-2">
            <Button
              type="button"
              variant="outline"
              onClick={onCancel}
              disabled={busy}
            >
              {t("common.cancel")}
            </Button>
            <Button type="submit" disabled={busy}>
              {submitLabel}
            </Button>
          </div>
        )}
      </form>
    </Form>
  );
}