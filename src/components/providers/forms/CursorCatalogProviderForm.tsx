/**
 * Cursor 供应商表单（CCS 原生表单样式，直接对接 cursor_gateway 目录契约）。
 *
 * - 连接只填一次：名称、协议（OpenAI Chat / OpenAI Responses / Anthropic
 *   Messages / Gemini 原生）、Base URL、完整 URL 开关、预设与 API Key；
 * - 编辑时 API Key 留空表示保持原值，清除需显式勾选；
 * - 提交走 cursor_catalog_save_provider，携带 expectedRevision 做并发冲突校验。
 */

import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Loader2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Input, fieldClass } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import type {
  CatalogProviderView,
  CursorProtocol,
  CursorProviderPayload,
  ProtocolPreset,
} from "@/lib/api/cursorGateway";

const PROTOCOLS: CursorProtocol[] = [
  "openai_chat",
  "openai_responses",
  "anthropic_messages",
  "gemini_native",
];

export interface CursorCatalogProviderFormProps {
  provider?: CatalogProviderView;
  presets: ProtocolPreset[];
  submitLabel: string;
  onCancel: () => void;
  onSubmit: (payload: CursorProviderPayload) => Promise<void>;
}

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

export function CursorCatalogProviderForm({
  provider,
  presets,
  submitLabel,
  onCancel,
  onSubmit,
}: CursorCatalogProviderFormProps) {
  const { t } = useTranslation();
  const [name, setName] = useState(provider?.name ?? "");
  const [protocol, setProtocol] = useState<CursorProtocol>(
    provider?.protocol ?? "openai_chat",
  );
  const [baseUrl, setBaseUrl] = useState(provider?.baseUrl ?? "");
  const [fullUrl, setFullUrl] = useState(provider?.fullUrl ?? false);
  const [apiKey, setApiKey] = useState("");
  const [clearApiKey, setClearApiKey] = useState(false);
  const [preset, setPreset] = useState(provider?.preset ?? "custom");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);

  const applyPreset = (key: string) => {
    setPreset(key);
    const found = presets.find((item) => item.key === key);
    if (found) {
      setProtocol(found.protocol);
      setBaseUrl(found.baseUrl);
      setFullUrl(found.fullUrl);
    }
  };

  const submit = async () => {
    setError("");
    if (!name.trim()) {
      setError(t("cursorGateway.providerDialog.nameRequired"));
      return;
    }
    if (baseUrl.trim() && !/^https?:\/\//.test(baseUrl.trim())) {
      setError(t("cursorGateway.providerDialog.baseUrlInvalid"));
      return;
    }
    setBusy(true);
    try {
      await onSubmit({
        id: provider?.id,
        name: name.trim(),
        protocol,
        baseUrl: baseUrl.trim(),
        fullUrl,
        preset,
        apiKey: apiKey.trim() ? apiKey.trim() : undefined,
        clearApiKey: clearApiKey || undefined,
        expectedRevision: provider?.revision,
      });
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusy(false);
    }
  };

  return (
    <form
      id="cursor-provider-form"
      className="space-y-3"
      noValidate
      onSubmit={(event) => {
        event.preventDefault();
        void submit();
      }}
    >
      {error && (
        <p role="alert" className="text-sm text-destructive">
          {error}
        </p>
      )}
      <fieldset disabled={busy} className="min-w-0 space-y-3 border-0 p-0">
        <div className="space-y-1.5">
          <Label htmlFor="cursor-provider-name">
            {t("cursorGateway.providerDialog.name")}
          </Label>
          <Input
            id="cursor-provider-name"
            value={name}
            onChange={(event) => setName(event.target.value)}
          />
        </div>
        <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
          <div className="space-y-1.5">
            <Label htmlFor="cursor-provider-preset">
              {t("cursorGateway.providerDialog.preset")}
            </Label>
            <select
              id="cursor-provider-preset"
              className={fieldClass}
              value={preset}
              onChange={(event) => applyPreset(event.target.value)}
            >
              <option value="custom">
                {t("cursorGateway.providerDialog.presetCustom")}
              </option>
              {presets.map((item) => (
                <option key={item.key} value={item.key}>
                  {item.key}
                </option>
              ))}
            </select>
          </div>
          <div className="space-y-1.5">
            <Label htmlFor="cursor-provider-protocol">
              {t("cursorGateway.providerDialog.protocol")}
            </Label>
            <select
              id="cursor-provider-protocol"
              className={fieldClass}
              value={protocol}
              onChange={(event) =>
                setProtocol(event.target.value as CursorProtocol)
              }
            >
              {PROTOCOLS.map((item) => (
                <option key={item} value={item}>
                  {t(`cursorGateway.protocol.${item}`)}
                </option>
              ))}
            </select>
          </div>
        </div>
        <div className="space-y-1.5">
          <Label htmlFor="cursor-provider-base-url">
            {t("cursorGateway.providerDialog.baseUrl")}
          </Label>
          <Input
            id="cursor-provider-base-url"
            value={baseUrl}
            placeholder="https://api.example.com/v1"
            onChange={(event) => setBaseUrl(event.target.value)}
          />
          <label className="mt-1 inline-flex items-center gap-2 text-xs text-fg-2">
            <Checkbox
              checked={fullUrl}
              onCheckedChange={(checked) => setFullUrl(checked === true)}
            />
            {t("cursorGateway.providerDialog.fullUrl")}
          </label>
        </div>
        <div className="space-y-1.5">
          <Label htmlFor="cursor-provider-api-key">
            {t("cursorGateway.providerDialog.apiKey")}
          </Label>
          <Input
            id="cursor-provider-api-key"
            type="password"
            value={apiKey}
            placeholder={
              provider?.hasApiKey
                ? t("cursorGateway.providerDialog.apiKeyKeep")
                : "sk-..."
            }
            onChange={(event) => {
              setApiKey(event.target.value);
              if (event.target.value) setClearApiKey(false);
            }}
          />
          {provider?.hasApiKey && (
            <label className="mt-1 inline-flex items-center gap-2 text-xs text-fg-2">
              <Checkbox
                checked={clearApiKey}
                onCheckedChange={(checked) => {
                  setClearApiKey(checked === true);
                  if (checked === true) setApiKey("");
                }}
              />
              {t("cursorGateway.providerDialog.clearApiKey")}
            </label>
          )}
          <p className="text-xs text-fg-3">
            {t("cursorGateway.providerDialog.apiKeyHint")}
          </p>
        </div>
      </fieldset>
      <div className="flex justify-end gap-2">
        <Button
          type="button"
          variant="outline"
          onClick={onCancel}
          disabled={busy}
        >
          {t("common.cancel")}
        </Button>
        <Button type="submit" variant="solid" disabled={busy}>
          {busy && <Loader2 className="h-3.5 w-3.5 animate-spin" />}
          {submitLabel}
        </Button>
      </div>
    </form>
  );
}
