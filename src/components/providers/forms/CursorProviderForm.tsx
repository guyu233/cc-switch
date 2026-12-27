import { useState } from "react";
import { useForm } from "react-hook-form";
import { useTranslation } from "react-i18next";
import { Plus, Trash2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Form } from "@/components/ui/form";
import { ImeSafeInput } from "@/components/ui/ime-safe-input";
import { Label } from "@/components/ui/label";
import type { ProviderFormData } from "@/lib/schemas/provider";
import type { ProviderFormProps } from "./ProviderForm";
import { BasicFormFields, REQUIRED_LABEL } from "./BasicFormFields";
import ApiKeyInput from "./ApiKeyInput";
import { FieldError, fieldErrorProps } from "./shared/FieldError";

interface CursorModelRow {
  id: string;
  displayName: string;
  upstreamModel: string;
}

interface CursorSettings {
  baseUrl: string;
  apiKey: string;
  models: CursorModelRow[];
}

const BASE_URL_FIELD = "cursor-base-url";
const API_KEY_FIELD = "cursor-api-key";
const MODELS_FIELD = "cursor-models";
const modelField = (index: number, key: keyof CursorModelRow) =>
  `cursor-model-${index}-${key}`;

function emptyRow(): CursorModelRow {
  return { id: "", displayName: "", upstreamModel: "" };
}

/**
 * 把供应商行的 `settingsConfig` 读成 Cursor 表单状态。模型 ID 是 Cursor 里看到的
 * 名字（全局唯一），上游模型名是发给供应商的真实模型名。
 */
function readSettings(
  settings: Record<string, unknown> | undefined,
): CursorSettings {
  const text = (value: unknown) => (typeof value === "string" ? value : "");
  const models = Array.isArray(settings?.models)
    ? (settings.models as Array<Record<string, unknown>>).map((model) => ({
        id: text(model?.id),
        displayName: text(model?.displayName),
        upstreamModel: text(model?.upstreamModel),
      }))
    : [];
  return {
    baseUrl: text(settings?.baseUrl),
    apiKey: text(settings?.apiKey),
    models: models.length > 0 ? models : [emptyRow()],
  };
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
  const initial = readSettings(initialData?.settingsConfig);
  const [baseUrl, setBaseUrl] = useState(initial.baseUrl);
  const [apiKey, setApiKey] = useState(initial.apiKey);
  const [models, setModels] = useState<CursorModelRow[]>(initial.models);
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
            const settings = {
              baseUrl: baseUrl.trim(),
              apiKey: apiKey.trim(),
              models: filledModels.map((row) => ({
                id: row.id.trim(),
                displayName: row.displayName.trim() || row.id.trim(),
                upstreamModel: row.upstreamModel.trim(),
              })),
            };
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

          <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
            <div className="space-y-2">
              <Label htmlFor={BASE_URL_FIELD} className={REQUIRED_LABEL}>
                {t("cursor.gateway.form.baseUrl")}
              </Label>
              <Input
                id={BASE_URL_FIELD}
                value={baseUrl}
                onChange={(event) => setBaseUrl(event.target.value)}
                placeholder="https://api.example.com/v1"
                aria-required="true"
                {...fieldErrorProps(BASE_URL_FIELD, show(baseUrlError))}
              />
              <FieldError field={BASE_URL_FIELD} message={show(baseUrlError)} />
              <p className="text-xs text-fg-3">
                {t("cursor.gateway.form.baseUrlHint")}
              </p>
            </div>
            <div className="space-y-2">
              <ApiKeyInput
                id={API_KEY_FIELD}
                value={apiKey}
                onChange={setApiKey}
                required
                placeholder="sk-..."
                error={show(apiKeyError)}
              />
            </div>
          </div>

          <div className="space-y-3">
            <div className="flex items-center justify-between gap-2">
              <div>
                <h3 className="text-sm font-medium text-fg-1">
                  {t("cursor.gateway.form.models")}
                </h3>
                <p className="mt-0.5 text-xs text-fg-3">
                  {t("cursor.gateway.form.modelsHint")}
                </p>
              </div>
              <Button
                type="button"
                variant="neutral"
                size="compact"
                onClick={() => setModels((rows) => [...rows, emptyRow()])}
              >
                <Plus className="h-3.5 w-3.5" />
                {t("cursor.gateway.form.addModel")}
              </Button>
            </div>

            <div className="hidden grid-cols-[1fr_1fr_1fr_auto] gap-2 px-0.5 text-xs text-fg-3 sm:grid">
              <span>{t("cursor.gateway.form.modelId")}</span>
              <span>{t("cursor.gateway.form.displayName")}</span>
              <span>{t("cursor.gateway.form.upstreamModel")}</span>
              <span className="w-8" />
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
                    <div className="grid grid-cols-1 gap-2 sm:grid-cols-[1fr_1fr_1fr_auto]">
                      <Input
                        aria-label={t("cursor.gateway.form.modelId")}
                        value={row.id}
                        placeholder="ccswitch-deepseek"
                        onChange={(event) =>
                          updateModel(index, "id", event.target.value)
                        }
                        {...fieldErrorProps(firstErrorField, show(error))}
                      />
                      <Input
                        aria-label={t("cursor.gateway.form.displayName")}
                        value={row.displayName}
                        placeholder={t(
                          "cursor.gateway.form.displayNamePlaceholder",
                        )}
                        onChange={(event) =>
                          updateModel(index, "displayName", event.target.value)
                        }
                      />
                      <ImeSafeInput
                        aria-label={t("cursor.gateway.form.upstreamModel")}
                        value={row.upstreamModel}
                        placeholder="deepseek-chat"
                        onValueChange={(value) =>
                          updateModel(index, "upstreamModel", value)
                        }
                      />
                      <Button
                        type="button"
                        variant="ghost"
                        size="icon-compact"
                        aria-label={t("cursor.gateway.form.removeModel")}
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
                    </div>
                    <FieldError field={firstErrorField} message={show(error)} />
                  </div>
                );
              })}
            </div>
            <FieldError field={MODELS_FIELD} message={show(modelsError)} />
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
