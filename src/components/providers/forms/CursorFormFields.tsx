import { useState } from "react";
import { useTranslation } from "react-i18next";
import { ChevronRight, Plus, Trash2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import { FormLabel } from "@/components/ui/form";
import { ImeSafeInput } from "@/components/ui/ime-safe-input";
import { Label } from "@/components/ui/label";
import { HoverTip } from "@/components/ui/hover-tip";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import {
  Collapsible,
  CollapsibleContent,
  CollapsibleTrigger,
} from "@/components/ui/collapsible";
import { cn } from "@/lib/utils";
import type { FetchedModel } from "@/lib/api/model-fetch";
import type { ProviderCategory } from "@/types";
import { BasicFormFields, REQUIRED_LABEL } from "./BasicFormFields";
import { FetchedModelPicker, type FetchedModelSelection } from "./FetchedModelPicker";
import {
  ApiKeySection,
  EndpointField,
  FieldError,
  ModelDropdown,
  NoModels,
  TokenLimitInput,
  fieldErrorProps,
} from "./shared";
import { CURSOR_PROTOCOLS, type CursorProtocol } from "@/config/cursorProviderPresets";
import type { UseFormReturn } from "react-hook-form";
import type { ProviderFormData } from "@/lib/schemas/provider";

export interface CursorModelRow {
  rowKey: string;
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

export const CURSOR_REASONING_OPTIONS = [
  "",
  "low",
  "medium",
  "high",
  "xhigh",
  "max",
] as const;

export const CURSOR_PROTOCOL_FIELD = "cursor-protocol";
export const CURSOR_API_KEY_FIELD = "cursor-api-key";
export const CURSOR_BASE_URL_FIELD = "cursor-base-url";
export const CURSOR_FULL_URL_FIELD = "cursor-full-url";
export const CURSOR_ADD_MODEL_BUTTON = "cursor-add-model";
export const CURSOR_JSON_FIELD = "cursor-settings-config";

export const cursorModelField = (
  rowKey: string,
  key: keyof Omit<CursorModelRow, "rowKey" | "raw">,
) => `cursor-model-${rowKey}-${key}`;

interface CursorFormFieldsProps {
  form: UseFormReturn<ProviderFormData>;
  nameError?: string;
  category?: ProviderCategory;
  shouldShowApiKeyLink: boolean;
  apiKeyUrl: string;
  isPartner?: boolean;
  partnerPromotionKey?: string;
  protocol: CursorProtocol;
  onProtocolChange: (protocol: CursorProtocol) => void;
  apiKey: string;
  onApiKeyChange: (value: string) => void;
  baseUrl: string;
  onBaseUrlChange: (value: string) => void;
  fullUrl: boolean;
  onFullUrlChange: (value: boolean) => void;
  models: CursorModelRow[];
  onModelsChange: React.Dispatch<React.SetStateAction<CursorModelRow[]>>;
  expandedModels: Set<string>;
  onToggleModelExpanded: (rowKey: string) => void;
  fetchedModels: FetchedModel[];
  onFetchModels: () => void;
  isFetchingModels: boolean;
  onApplyFetchedModels: (selection: FetchedModelSelection) => void;
  errorFor: (field: string) => string | undefined;
}

export function CursorFormFields({
  form,
  nameError,
  category,
  shouldShowApiKeyLink,
  apiKeyUrl,
  isPartner,
  partnerPromotionKey,
  protocol,
  onProtocolChange,
  apiKey,
  onApiKeyChange,
  baseUrl,
  onBaseUrlChange,
  fullUrl,
  onFullUrlChange,
  models,
  onModelsChange,
  expandedModels,
  onToggleModelExpanded,
  fetchedModels,
  onFetchModels,
  isFetchingModels,
  onApplyFetchedModels,
  errorFor,
}: CursorFormFieldsProps) {
  const { t } = useTranslation();
  const [advancedOpen, setAdvancedOpen] = useState(fullUrl);

  const updateModel = (
    rowKey: string,
    key: keyof Omit<CursorModelRow, "rowKey" | "raw">,
    value: string,
  ) => {
    onModelsChange((rows) =>
      rows.map((row) => (row.rowKey === rowKey ? { ...row, [key]: value } : row)),
    );
  };

  const pickFetchedModel = (rowKey: string, modelId: string) => {
    onModelsChange((rows) =>
      rows.map((row) =>
        row.rowKey === rowKey
          ? {
              ...row,
              id: modelId,
              displayName: row.displayName.trim() || modelId,
              upstreamModel: modelId,
            }
          : row,
      ),
    );
  };

  return (
    <>
      <BasicFormFields form={form} nameError={nameError} />

      <div className="space-y-2">
        <Label htmlFor={CURSOR_PROTOCOL_FIELD} className={REQUIRED_LABEL}>
          {t("cursor.gateway.form.protocol")}
        </Label>
        <Select
          value={protocol}
          onValueChange={(value) => onProtocolChange(value as CursorProtocol)}
        >
          <SelectTrigger
            id={CURSOR_PROTOCOL_FIELD}
            aria-label={t("cursor.gateway.form.protocol")}
            className="w-full"
          >
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            {CURSOR_PROTOCOLS.map((option) => (
              <SelectItem key={option} value={option}>
                {t(`cursor.gateway.form.protocolOptions.${option}`)}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
        <p className="text-caption text-fg-2">
          {t("cursor.gateway.form.protocolHint")}
        </p>
      </div>

      <ApiKeySection
        id={CURSOR_API_KEY_FIELD}
        value={apiKey}
        onChange={onApiKeyChange}
        category={
          category === "official" || category === "cloud_provider"
            ? undefined
            : category
        }
        shouldShowLink={shouldShowApiKeyLink}
        websiteUrl={apiKeyUrl}
        isPartner={isPartner}
        partnerPromotionKey={partnerPromotionKey}
        required
        error={errorFor(CURSOR_API_KEY_FIELD)}
      />

      <EndpointField
        id={CURSOR_BASE_URL_FIELD}
        label={t("cursor.gateway.form.baseUrl")}
        value={baseUrl}
        onChange={onBaseUrlChange}
        placeholder="https://api.example.com/v1"
        hint={t("cursor.gateway.form.baseUrlHint")}
        error={errorFor(CURSOR_BASE_URL_FIELD)}
        required
      />

      <div className="space-y-3 border-l border-border pl-3">
        <div className="flex items-center justify-between gap-3">
          <FormLabel className={REQUIRED_LABEL}>
            {t("cursor.gateway.form.models")}
          </FormLabel>
          <div className="flex gap-1">
            <FetchedModelPicker
              models={fetchedModels}
              configuredModelIds={models.map((row) => row.id.trim()).filter(Boolean)}
              onApply={onApplyFetchedModels}
              onFetch={onFetchModels}
              isFetching={isFetchingModels}
            />
            <Button
              id={CURSOR_ADD_MODEL_BUTTON}
              type="button"
              variant="outline"
              size="sm"
              onClick={() =>
                onModelsChange((rows) => [
                  ...rows,
                  {
                    rowKey: crypto.randomUUID(),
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
                  },
                ])
              }
              className="h-7 gap-1"
            >
              <Plus className="h-3.5 w-3.5" />
              {t("cursor.gateway.form.addModel")}
            </Button>
          </div>
        </div>
        <p className="text-caption text-fg-2">
          {t("cursor.gateway.form.modelsHint")}
        </p>

        {models.length === 0 ? (
          <NoModels
            addButton={CURSOR_ADD_MODEL_BUTTON}
            error={errorFor(CURSOR_ADD_MODEL_BUTTON)}
          />
        ) : (
          <>
            <div className="hidden grid-cols-[2.25rem_minmax(0,1fr)_minmax(0,1fr)_minmax(0,1fr)_2.25rem] gap-2 px-1 text-xs text-fg-2 sm:grid">
              <span />
              <span>{t("cursor.gateway.form.modelId")}</span>
              <span>{t("cursor.gateway.form.displayName")}</span>
              <span>{t("cursor.gateway.form.upstreamModel")}</span>
              <span />
            </div>
            <div className="space-y-2">
              {models.map((row) => {
                const idField = cursorModelField(row.rowKey, "id");
                const displayNameField = cursorModelField(row.rowKey, "displayName");
                const upstreamField = cursorModelField(row.rowKey, "upstreamModel");
                const notesField = cursorModelField(row.rowKey, "notes");
                const reasoningField = cursorModelField(
                  row.rowKey,
                  "reasoningEffort",
                );
                const contextField = cursorModelField(row.rowKey, "contextWindow");
                const outputField = cursorModelField(row.rowKey, "maxOutputTokens");
                const rowExpanded = expandedModels.has(row.rowKey);
                const rowError = errorFor(idField) || errorFor(upstreamField);

                return (
                  <div key={row.rowKey} className="space-y-2">
                    <div className="flex items-start gap-2">
                      <Button
                        type="button"
                        variant="ghost"
                        size="icon"
                        aria-label={t("cursor.gateway.form.advanced")}
                        aria-expanded={rowExpanded}
                        className="h-9 w-9 shrink-0 text-fg-2"
                        onClick={() => onToggleModelExpanded(row.rowKey)}
                      >
                        <ChevronRight
                          className={cn(
                            "h-4 w-4 transition-transform motion-reduce:transition-none",
                            rowExpanded && "rotate-90",
                          )}
                        />
                      </Button>
                      <div className="flex min-w-0 flex-1 gap-1">
                        <ImeSafeInput
                          id={idField}
                          aria-label={t("cursor.gateway.form.modelId")}
                          value={row.id}
                          placeholder="ccswitch-deepseek"
                          onValueChange={(value) =>
                            updateModel(row.rowKey, "id", value)
                          }
                          {...fieldErrorProps(idField, errorFor(idField))}
                        />
                        {fetchedModels.length > 0 && (
                          <ModelDropdown
                            models={fetchedModels}
                            onSelect={(modelId) =>
                              pickFetchedModel(row.rowKey, modelId)
                            }
                          />
                        )}
                      </div>
                      <ImeSafeInput
                        id={displayNameField}
                        aria-label={t("cursor.gateway.form.displayName")}
                        value={row.displayName}
                        placeholder={t(
                          "cursor.gateway.form.displayNamePlaceholder",
                        )}
                        onValueChange={(value) =>
                          updateModel(row.rowKey, "displayName", value)
                        }
                        className="min-w-0 flex-1"
                      />
                      <ImeSafeInput
                        id={upstreamField}
                        aria-label={t("cursor.gateway.form.upstreamModel")}
                        value={row.upstreamModel}
                        placeholder="deepseek-chat"
                        onValueChange={(value) =>
                          updateModel(row.rowKey, "upstreamModel", value)
                        }
                        className="min-w-0 flex-1"
                        {...fieldErrorProps(upstreamField, errorFor(upstreamField))}
                      />
                      <HoverTip content={t("common.delete")}>
                        <Button
                          type="button"
                          variant="ghost"
                          size="icon"
                          aria-label={t("cursor.gateway.form.removeModel")}
                          className="h-9 w-9 shrink-0 text-fg-2 hover:text-destructive"
                          onClick={() =>
                            onModelsChange((rows) =>
                              rows.filter((item) => item.rowKey !== row.rowKey),
                            )
                          }
                        >
                          <Trash2 className="h-4 w-4" />
                        </Button>
                      </HoverTip>
                    </div>
                    <FieldError field={idField} message={rowError} className="ml-11" />

                    {rowExpanded && (
                      <div className="ml-9 grid gap-3 border-l-2 border-muted pl-4 sm:grid-cols-2">
                        <div className="space-y-1">
                          <Label htmlFor={notesField} className="text-xs text-fg-2">
                            {t("cursor.gateway.form.notes")}
                          </Label>
                          <ImeSafeInput
                            id={notesField}
                            value={row.notes}
                            onValueChange={(value) =>
                              updateModel(row.rowKey, "notes", value)
                            }
                          />
                        </div>

                        <div className="space-y-1">
                          <Label
                            htmlFor={reasoningField}
                            className="text-xs text-fg-2"
                          >
                            {t("cursor.gateway.form.reasoningEffort")}
                          </Label>
                          <Select
                            value={row.reasoningEffort || "inherit"}
                            onValueChange={(value) =>
                              updateModel(
                                row.rowKey,
                                "reasoningEffort",
                                value === "inherit" ? "" : value,
                              )
                            }
                          >
                            <SelectTrigger
                              id={reasoningField}
                              aria-label={t("cursor.gateway.form.reasoningEffort")}
                              className="w-full"
                            >
                              <SelectValue />
                            </SelectTrigger>
                            <SelectContent>
                              {CURSOR_REASONING_OPTIONS.map((option) => (
                                <SelectItem
                                  key={option || "inherit"}
                                  value={option || "inherit"}
                                >
                                  {option
                                    ? t(
                                        `cursor.gateway.form.reasoningOptions.${option}`,
                                      )
                                    : t("cursor.gateway.form.inherit")}
                                </SelectItem>
                              ))}
                            </SelectContent>
                          </Select>
                        </div>

                        <div className="space-y-1">
                          <Label htmlFor={contextField} className="text-xs text-fg-2">
                            {t("cursor.gateway.form.contextWindow")}
                          </Label>
                          <TokenLimitInput
                            kind="context"
                            id={contextField}
                            ariaLabel={t("cursor.gateway.form.contextWindow")}
                            value={row.contextWindow}
                            onChange={(value) =>
                              updateModel(row.rowKey, "contextWindow", value)
                            }
                            error={errorFor(contextField)}
                          />
                        </div>

                        <div className="space-y-1">
                          <Label htmlFor={outputField} className="text-xs text-fg-2">
                            {t("cursor.gateway.form.maxOutputTokens")}
                          </Label>
                          <TokenLimitInput
                            kind="output"
                            id={outputField}
                            ariaLabel={t("cursor.gateway.form.maxOutputTokens")}
                            value={row.maxOutputTokens}
                            onChange={(value) =>
                              updateModel(row.rowKey, "maxOutputTokens", value)
                            }
                            error={errorFor(outputField)}
                          />
                        </div>

                        {(
                          [
                            ["images", "images"],
                            ["thinking", "thinking"],
                            ["tools", "tools"],
                          ] as const
                        ).map(([key, labelKey]) => {
                          const field = cursorModelField(row.rowKey, key);
                          const label = t(`cursor.gateway.form.cap.${labelKey}`);
                          return (
                            <div key={key} className="space-y-1">
                              <Label htmlFor={field} className="text-xs text-fg-2">
                                {label}
                              </Label>
                              <Select
                                value={row[key] || "inherit"}
                                onValueChange={(value) =>
                                  updateModel(
                                    row.rowKey,
                                    key,
                                    value === "inherit" ? "" : value,
                                  )
                                }
                              >
                                <SelectTrigger
                                  id={field}
                                  aria-label={label}
                                  className="w-full"
                                >
                                  <SelectValue />
                                </SelectTrigger>
                                <SelectContent>
                                  <SelectItem value="inherit">
                                    {t("cursor.gateway.form.inherit")}
                                  </SelectItem>
                                  <SelectItem value="true">
                                    {t("cursor.gateway.form.supported")}
                                  </SelectItem>
                                  <SelectItem value="false">
                                    {t("cursor.gateway.form.unsupported")}
                                  </SelectItem>
                                </SelectContent>
                              </Select>
                            </div>
                          );
                        })}
                      </div>
                    )}
                  </div>
                );
              })}
            </div>
            {models.length > 0 && (
              <FieldError
                field={CURSOR_ADD_MODEL_BUTTON}
                message={errorFor(CURSOR_ADD_MODEL_BUTTON)}
              />
            )}
          </>
        )}
      </div>

      <Collapsible open={advancedOpen} onOpenChange={setAdvancedOpen}>
        <CollapsibleTrigger asChild>
          <Button
            type="button"
            variant="ghost"
            size="sm"
            aria-label={t("providerForm.advancedOptionsToggle")}
            className="-ml-2 h-8 gap-1.5 px-2 text-fg-1"
          >
            <ChevronRight
              className={cn(
                "h-4 w-4 transition-transform motion-reduce:transition-none",
                advancedOpen && "rotate-90",
              )}
            />
            {t("providerForm.advancedOptionsToggle")}
          </Button>
        </CollapsibleTrigger>
        <CollapsibleContent className="mt-2">
          <div className="space-y-4 rounded-lg border border-border p-4">
            <label
              htmlFor={CURSOR_FULL_URL_FIELD}
              className="flex cursor-pointer items-start gap-2 text-sm"
            >
              <input
                id={CURSOR_FULL_URL_FIELD}
                type="checkbox"
                checked={fullUrl}
                onChange={(event) => onFullUrlChange(event.target.checked)}
                className="mt-0.5"
              />
              <span>
                <span className="block font-medium">
                  {t("cursor.gateway.form.fullUrl")}
                </span>
                <span className="block text-caption text-fg-2">
                  {t("cursor.gateway.form.fullUrlHint")}
                </span>
              </span>
            </label>
          </div>
        </CollapsibleContent>
      </Collapsible>
    </>
  );
}