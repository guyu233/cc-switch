import { useState } from "react";
import { useForm } from "react-hook-form";
import { useTranslation } from "react-i18next";
import { ChevronDown, ChevronUp, Plus, Trash2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Form, FormLabel } from "@/components/ui/form";
import { ImeSafeInput } from "@/components/ui/ime-safe-input";
import { HoverTip } from "@/components/ui/hover-tip";
import JsonEditor from "@/components/JsonEditor";
import { useDarkMode } from "@/hooks/useDarkMode";
import { toast } from "@/lib/toast";
import type { ProviderFormData } from "@/lib/schemas/provider";
import {
  fetchModelsForConfig,
  showFetchModelsError,
  type FetchedModel,
} from "@/lib/api/model-fetch";
import type { ProviderFormProps } from "./ProviderForm";
import { BasicFormFields, REQUIRED_LABEL } from "./BasicFormFields";
import { FetchedModelPicker } from "./FetchedModelPicker";
import { ApiKeySection } from "./shared/ApiKeySection";
import { FieldError, fieldErrorProps } from "./shared/FieldError";

interface CursorModelRow {
  id: string;
  displayName: string;
  upstreamModel: string;
  notes: string;
  contextWindow: string;
  maxOutputTokens: string;
  reasoningEffort: string;
  images: string;
  thinking: string;
  tools: string;
  raw: Record<string, unknown>;
}

interface CursorSettings {
  baseUrl: string;
  apiKey: string;
  protocol: string;
  fullUrl: boolean;
  models: CursorModelRow[];
  raw: Record<string, unknown>;
}

const PROTOCOL_OPTIONS = [
  "openai_chat",
  "openai_responses",
  "anthropic_messages",
  "gemini_native",
] as const;

const REASONING_OPTIONS = ["", "low", "medium", "high", "xhigh", "max"];

const BASE_URL_FIELD = "cursor-base-url";
const API_KEY_FIELD = "cursor-api-key";
const PROTOCOL_FIELD = "cursor-protocol";
const FULL_URL_FIELD = "cursor-full-url";
const MODELS_FIELD = "cursor-models";
const modelField = (index: number, key: keyof CursorModelRow) =>
  `cursor-model-${index}-${key}`;

function emptyRow(): CursorModelRow {
  return {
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
  return {
    baseUrl: textOf(raw.baseUrl),
    apiKey: textOf(raw.apiKey),
    protocol: textOf(raw.protocol) || "openai_chat",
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
  protocol: string;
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

function isHttpUrl(value: string): boolean {
  const trimmed = value.trim();
  return trimmed.startsWith("https://") || trimmed.startsWith("http://");
}

function isEmptyRow(row: CursorModelRow): boolean {
  return !row.id.trim() && !row.displayName.trim() && !row.upstreamModel.trim();
}

/**
 * Cursor 的供应商表单：一个 OpenAI 兼容的接口地址 + API Key，加一组模型映射。
 * 保存后由后端 `cursor_direct` 把当前这一家投影进 `cursor_gateway/config.json`。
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
  const [baseUrl, setBaseUrl] = useState(initial.baseUrl);
  const [apiKey, setApiKey] = useState(initial.apiKey);
  const [protocol, setProtocol] = useState(initial.protocol);
  const [fullUrl, setFullUrl] = useState(initial.fullUrl);
  const [rawSettings] = useState<Record<string, unknown>>(initial.raw);
  const [advancedConnectionOpen, setAdvancedConnectionOpen] = useState(
    rawSettings.protocol !== undefined || rawSettings.fullUrl !== undefined,
  );
  const [models, setModels] = useState<CursorModelRow[]>(initial.models);
  const [expandedModels, setExpandedModels] = useState<Set<number>>(
    () => new Set(),
  );
  const [busy, setBusy] = useState(false);
  const [submitError, setSubmitError] = useState("");
  const [attempted, setAttempted] = useState(false);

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

  const filledModels = models.filter((row) => !isEmptyRow(row));
  const trimmedIds = filledModels.map((row) => row.id.trim());
  const duplicateIds = new Set(
    trimmedIds.filter(
      (id, index) => id !== "" && trimmedIds.indexOf(id) !== index,
    ),
  );

  const nameError = !name.trim()
    ? t("providerForm.fillSupplierName")
    : undefined;
  const baseUrlError = !isHttpUrl(baseUrl)
    ? t("cursor.gateway.form.baseUrlInvalid")
    : undefined;
  const apiKeyError = !apiKey.trim()
    ? t("cursor.gateway.form.apiKeyRequired")
    : undefined;
  const modelsError =
    filledModels.length === 0
      ? t("cursor.gateway.form.modelsRequired")
      : undefined;
  const rowError = (row: CursorModelRow): string | undefined => {
    if (isEmptyRow(row)) return undefined;
    if (!row.id.trim()) return t("cursor.gateway.form.modelIdRequired");
    if (!row.upstreamModel.trim())
      return t("cursor.gateway.form.upstreamModelRequired");
    if (duplicateIds.has(row.id.trim()))
      return t("cursor.gateway.form.modelIdDuplicate");
    if (
      positiveIntegerOrError(
        row.contextWindow,
        t("cursor.gateway.form.positiveInteger"),
      ).error ||
      positiveIntegerOrError(
        row.maxOutputTokens,
        t("cursor.gateway.form.positiveInteger"),
      ).error
    ) {
      return t("cursor.gateway.form.positiveInteger");
    }
    return undefined;
  };
  const hasErrors = Boolean(
    nameError ||
      baseUrlError ||
      apiKeyError ||
      modelsError ||
      models.some((row) => rowError(row)),
  );
  const show = (error: string | undefined) => (attempted ? error : undefined);

  const updateModel = (
    index: number,
    key: keyof CursorModelRow,
    value: string,
  ) => {
    setModels((rows) =>
      rows.map((row, i) => (i === index ? { ...row, [key]: value } : row)),
    );
  };

  const [fetchedModels, setFetchedModels] = useState<FetchedModel[]>([]);
  const [isFetchingModels, setIsFetchingModels] = useState(false);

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
        .map((id) => ({ ...emptyRow(), id, displayName: id, upstreamModel: id }));
      const next = [...kept, ...additions];
      return next.length > 0 ? next : [emptyRow()];
    });
  };

  const toggleAdvanced = (index: number) => {
    setExpandedModels((current) => {
      const next = new Set(current);
      if (next.has(index)) next.delete(index);
      else next.add(index);
      return next;
    });
  };

  const settingsPreview = buildSettingsPayload({
    rawSettings,
    baseUrl,
    apiKey,
    protocol,
    fullUrl,
    models: filledModels,
  });

  return (
    <Form {...form}>
      <form
        id="provider-form"
        className="space-y-6"
        noValidate
        onSubmit={form.handleSubmit(async (identity) => {
          setAttempted(true);
          if (busy || hasErrors) return;
          setBusy(true);
          onSubmittingChange?.(true);
          setSubmitError("");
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
              presetCategory: "custom",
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
        {submitError && (
          <p role="alert" className="text-sm text-destructive">
            {submitError}
          </p>
        )}
        <fieldset disabled={busy} className="min-w-0 space-y-6 border-0 p-0">
          <BasicFormFields form={form} nameError={show(nameError)} />

          <ApiKeySection
            id={API_KEY_FIELD}
            value={apiKey}
            onChange={setApiKey}
            shouldShowLink={false}
            websiteUrl={initialData?.websiteUrl ?? ""}
            required
            error={show(apiKeyError)}
          />

          <div className="space-y-2">
            <FormLabel htmlFor={BASE_URL_FIELD} className={REQUIRED_LABEL}>
              {t("cursor.gateway.form.baseUrl")}
            </FormLabel>
            <ImeSafeInput
              id={BASE_URL_FIELD}
              value={baseUrl}
              onValueChange={setBaseUrl}
              placeholder="https://api.example.com/v1"
              aria-required="true"
              {...fieldErrorProps(BASE_URL_FIELD, show(baseUrlError))}
            />
            <FieldError field={BASE_URL_FIELD} message={show(baseUrlError)} />
            <p className="text-xs text-fg-2">
              {t("cursor.gateway.form.baseUrlHint")}
            </p>
          </div>

          <div className="space-y-2">
            <Button
              type="button"
              variant="ghost"
              size="sm"
              className="h-7 gap-1 px-1.5 text-xs text-fg-2"
              aria-label={t("cursor.gateway.form.advancedConnection")}
              aria-expanded={advancedConnectionOpen}
              onClick={() => setAdvancedConnectionOpen((open) => !open)}
            >
              {advancedConnectionOpen ? (
                <ChevronUp className="h-3.5 w-3.5" />
              ) : (
                <ChevronDown className="h-3.5 w-3.5" />
              )}
              {t("cursor.gateway.form.advancedConnection")}
            </Button>
            {advancedConnectionOpen && (
              <div className="space-y-2">
                <p className="text-xs text-fg-2">
                  {t("cursor.gateway.form.advancedConnectionHint")}
                </p>
                <div className="grid gap-3 sm:grid-cols-2">
                  <div className="space-y-2">
                    <FormLabel htmlFor={PROTOCOL_FIELD}>
                      {t("cursor.gateway.form.protocol")}
                    </FormLabel>
                    <select
                      id={PROTOCOL_FIELD}
                      value={protocol}
                      onChange={(event) => setProtocol(event.target.value)}
                      className="h-9 w-full rounded-md border border-border bg-background px-3 text-sm"
                    >
                      {PROTOCOL_OPTIONS.map((option) => (
                        <option key={option} value={option}>
                          {t(`cursor.gateway.form.protocolOptions.${option}`)}
                        </option>
                      ))}
                    </select>
                    <p className="text-xs text-fg-2">
                      {t("cursor.gateway.form.protocolHint")}
                    </p>
                  </div>
                  <label
                    htmlFor={FULL_URL_FIELD}
                    className="flex cursor-pointer items-start gap-2 self-start rounded-md border border-border px-3 py-2.5 text-sm"
                  >
                    <input
                      id={FULL_URL_FIELD}
                      type="checkbox"
                      checked={fullUrl}
                      onChange={(event) => setFullUrl(event.target.checked)}
                      className="mt-0.5"
                    />
                    <span>
                      <span className="block font-medium">
                        {t("cursor.gateway.form.fullUrl")}
                      </span>
                      <span className="block text-xs text-fg-2">
                        {t("cursor.gateway.form.fullUrlHint")}
                      </span>
                    </span>
                  </label>
                </div>
              </div>
            )}
          </div>

          <div className="space-y-3 border-l border-border pl-3">
            <div className="flex items-center justify-between gap-2">
              <FormLabel className={REQUIRED_LABEL}>
                {t("cursor.gateway.form.models")}
              </FormLabel>
              <div className="flex gap-1">
                <FetchedModelPicker
                  models={fetchedModels}
                  configuredModelIds={filledModels.map((row) => row.id.trim())}
                  onApply={handleApplyFetchedModels}
                  onFetch={handleFetchModels}
                  isFetching={isFetchingModels}
                />
                <Button
                  type="button"
                  variant="outline"
                  size="sm"
                  onClick={() => setModels((rows) => [...rows, emptyRow()])}
                  className="h-7 gap-1"
                >
                  <Plus className="h-3.5 w-3.5" />
                  {t("cursor.gateway.form.addModel")}
                </Button>
              </div>
            </div>
            <p className="text-xs text-fg-2">
              {t("cursor.gateway.form.modelsHint")}
            </p>

            <div className="hidden grid-cols-[1fr_1fr_1fr_auto] gap-2 px-1 text-xs text-fg-2 sm:grid">
              <span>{t("cursor.gateway.form.modelId")}</span>
              <span>{t("cursor.gateway.form.displayName")}</span>
              <span>{t("cursor.gateway.form.upstreamModel")}</span>
              <span className="w-9" />
            </div>
            <div className="space-y-2">
              {models.map((row, index) => {
                const error = rowError(row);
                const firstErrorField = !row.id.trim()
                  ? modelField(index, "id")
                  : !row.upstreamModel.trim()
                    ? modelField(index, "upstreamModel")
                    : modelField(index, "id");
                return (
                  <div key={index} className="space-y-1">
                    <div className="flex items-start gap-2">
                      <div className="flex-1 space-y-1">
                        <ImeSafeInput
                          aria-label={t("cursor.gateway.form.modelId")}
                          value={row.id}
                          placeholder="ccswitch-deepseek"
                          onValueChange={(value) =>
                            updateModel(index, "id", value)
                          }
                          {...fieldErrorProps(firstErrorField, show(error))}
                        />
                      </div>
                      <ImeSafeInput
                        aria-label={t("cursor.gateway.form.displayName")}
                        value={row.displayName}
                        placeholder={t(
                          "cursor.gateway.form.displayNamePlaceholder",
                        )}
                        onValueChange={(value) =>
                          updateModel(index, "displayName", value)
                        }
                        className="flex-1"
                      />
                      <ImeSafeInput
                        aria-label={t("cursor.gateway.form.upstreamModel")}
                        value={row.upstreamModel}
                        placeholder="deepseek-chat"
                        onValueChange={(value) =>
                          updateModel(index, "upstreamModel", value)
                        }
                        className="flex-1"
                      />
                      <HoverTip content={t("common.delete")}>
                        <Button
                          type="button"
                          variant="ghost"
                          size="icon"
                          aria-label={t("cursor.gateway.form.removeModel")}
                          className="h-9 w-9 shrink-0 text-fg-2 hover:text-destructive"
                          disabled={models.length <= 1}
                          onClick={() =>
                            setModels((rows) =>
                              rows.length <= 1
                                ? rows
                                : rows.filter((_, i) => i !== index),
                            )
                          }
                        >
                          <Trash2 className="h-4 w-4" />
                        </Button>
                      </HoverTip>
                    </div>
                    <FieldError
                      field={firstErrorField}
                      message={show(error)}
                    />
                    <div className="flex items-center justify-between gap-2">
                      <Button
                        type="button"
                        variant="ghost"
                        size="sm"
                        className="h-7 gap-1 px-1.5 text-xs text-fg-2"
                        aria-label={t("cursor.gateway.form.advanced")}
                        aria-expanded={expandedModels.has(index)}
                        onClick={() => toggleAdvanced(index)}
                      >
                        {expandedModels.has(index) ? (
                          <ChevronUp className="h-3.5 w-3.5" />
                        ) : (
                          <ChevronDown className="h-3.5 w-3.5" />
                        )}
                        {t("cursor.gateway.form.advanced")}
                      </Button>
                      {expandedModels.has(index) && (
                        <span className="text-xs text-fg-2">
                          {t("cursor.gateway.form.advancedHint")}
                        </span>
                      )}
                    </div>
                    {expandedModels.has(index) && (
                      <div className="grid gap-3 rounded-md border border-border bg-muted/30 p-3 sm:grid-cols-2">
                        <label className="space-y-1 text-xs text-fg-2">
                          <span>{t("cursor.gateway.form.notes")}</span>
                          <ImeSafeInput
                            aria-label={t("cursor.gateway.form.notes")}
                            value={row.notes}
                            onValueChange={(value) =>
                              updateModel(index, "notes", value)
                            }
                          />
                        </label>
                        <label className="space-y-1 text-xs text-fg-2">
                          <span>{t("cursor.gateway.form.reasoningEffort")}</span>
                          <select
                            aria-label={t("cursor.gateway.form.reasoningEffort")}
                            value={row.reasoningEffort}
                            onChange={(event) =>
                              updateModel(
                                index,
                                "reasoningEffort",
                                event.target.value,
                              )
                            }
                            className="h-9 w-full rounded-md border border-border bg-background px-2 text-sm text-foreground"
                          >
                            {REASONING_OPTIONS.map((option) => (
                              <option key={option} value={option}>
                                {option
                                  ? t(
                                      `cursor.gateway.form.reasoningOptions.${option}`,
                                    )
                                  : t("cursor.gateway.form.inherit")}
                              </option>
                            ))}
                          </select>
                        </label>
                        <label className="space-y-1 text-xs text-fg-2">
                          <span>{t("cursor.gateway.form.contextWindow")}</span>
                          <ImeSafeInput
                            aria-label={t("cursor.gateway.form.contextWindow")}
                            value={row.contextWindow}
                            placeholder="200000"
                            onValueChange={(value) =>
                              updateModel(index, "contextWindow", value)
                            }
                          />
                        </label>
                        <label className="space-y-1 text-xs text-fg-2">
                          <span>{t("cursor.gateway.form.maxOutputTokens")}</span>
                          <ImeSafeInput
                            aria-label={t("cursor.gateway.form.maxOutputTokens")}
                            value={row.maxOutputTokens}
                            placeholder="8192"
                            onValueChange={(value) =>
                              updateModel(index, "maxOutputTokens", value)
                            }
                          />
                        </label>
                        {(
                          [
                            ["images", "images"],
                            ["thinking", "thinking"],
                            ["tools", "tools"],
                          ] as const
                        ).map(([key, labelKey]) => (
                          <label key={key} className="space-y-1 text-xs text-fg-2">
                            <span>{t(`cursor.gateway.form.cap.${labelKey}`)}</span>
                            <select
                              aria-label={t(`cursor.gateway.form.cap.${labelKey}`)}
                              value={row[key]}
                              onChange={(event) =>
                                updateModel(index, key, event.target.value)
                              }
                              className="h-9 w-full rounded-md border border-border bg-background px-2 text-sm text-foreground"
                            >
                              <option value="">
                                {t("cursor.gateway.form.inherit")}
                              </option>
                              <option value="true">
                                {t("cursor.gateway.form.supported")}
                              </option>
                              <option value="false">
                                {t("cursor.gateway.form.unsupported")}
                              </option>
                            </select>
                          </label>
                        ))}
                      </div>
                    )}
                  </div>
                );
              })}
            </div>
            <FieldError field={MODELS_FIELD} message={show(modelsError)} />
          </div>

          <div className="space-y-2">
            <FormLabel>{t("provider.configJson")}</FormLabel>
            <JsonEditor
              value={JSON.stringify(settingsPreview, null, 2)}
              onChange={() => {}}
              rows={3}
              showValidation={false}
              language="json"
              darkMode={isDarkMode}
            />
          </div>
        </fieldset>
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
