import {
  piProviderPresets,
  type PiApiFormat,
  type PiProviderPreset,
} from "./piProviderPresets";
import { piModel } from "./piModelCatalog";

export const CURSOR_PROTOCOLS = [
  "openai_chat",
  "openai_responses",
  "anthropic_messages",
  "gemini_native",
] as const;

export type CursorProtocol = (typeof CURSOR_PROTOCOLS)[number];

export interface CursorPresetModel {
  id: string;
  displayName: string;
  upstreamModel: string;
  contextWindow?: number;
  maxOutputTokens?: number;
  capabilities?: {
    images?: boolean;
    thinking?: boolean;
  };
}

export interface CursorProviderPreset
  extends Omit<PiProviderPreset, "settingsConfig"> {
  settingsConfig: {
    schemaVersion: 2;
    baseUrl: string;
    apiKey: string;
    protocol: CursorProtocol;
    fullUrl: boolean;
    enabled: boolean;
    preset: string;
    models: CursorPresetModel[];
  };
}

const PROTOCOL_BY_PI_API: Partial<Record<PiApiFormat, CursorProtocol>> = {
  "openai-completions": "openai_chat",
  "openai-responses": "openai_responses",
  "anthropic-messages": "anthropic_messages",
  "google-generative-ai": "gemini_native",
};

// Pi's preset list omits providers Pi ships natively. Cursor uses its own
// upstream protocol adapters, so expose the official APIs explicitly too.
const cursorOnlyPiPresets: PiProviderPreset[] = [
  {
    name: "OpenAI API",
    providerKey: "cc-switch-openai-api",
    websiteUrl: "https://platform.openai.com",
    apiKeyUrl: "https://platform.openai.com/api-keys",
    settingsConfig: {
      name: "OpenAI API",
      baseUrl: "https://api.openai.com/v1",
      api: "openai-responses",
      apiKey: "",
      models: [
        piModel("openai/gpt-6.2-sol", { id: "gpt-6.2-sol" }),
        piModel("openai/gpt-6.3-astra", { id: "gpt-6.3-astra" }),
        piModel("openai/gpt-6-luna", { id: "gpt-6-luna" }),
      ],
    },
    category: "cn_official",
    icon: "openai",
    iconColor: "#00A67E",
  },
  {
    name: "Anthropic API",
    providerKey: "cc-switch-anthropic-api",
    websiteUrl: "https://www.anthropic.com",
    apiKeyUrl: "https://console.anthropic.com/settings/keys",
    settingsConfig: {
      name: "Anthropic API",
      baseUrl: "https://api.anthropic.com",
      api: "anthropic-messages",
      apiKey: "",
      models: [
        piModel("anthropic/claude-sonnet-5.5", { id: "claude-sonnet-5-5" }),
        piModel("anthropic/claude-opus-5.5", { id: "claude-opus-5-5" }),
        piModel("anthropic/claude-haiku-5.5", { id: "claude-haiku-5-5" }),
        piModel("anthropic/claude-fable-5.1", { id: "claude-fable-5-1" }),
      ],
    },
    category: "cn_official",
    icon: "anthropic",
    iconColor: "#D97757",
  },
  {
    name: "Google Gemini",
    providerKey: "cc-switch-google-gemini",
    websiteUrl: "https://ai.google.dev",
    apiKeyUrl: "https://aistudio.google.com/apikey",
    settingsConfig: {
      name: "Google Gemini",
      baseUrl: "https://generativelanguage.googleapis.com",
      api: "google-generative-ai",
      apiKey: "",
      models: [
        piModel("google/gemini-3.8-flash", { id: "gemini-3.8-flash" }),
        piModel("google/gemini-3.6-flash", { id: "gemini-3.6-flash" }),
        piModel("google/gemini-2.5-pro", { id: "gemini-2.5-pro" }),
      ],
    },
    category: "cn_official",
    icon: "gemini",
    iconColor: "#4285F4",
  },
];

const cursorSourcePresets = [...piProviderPresets, ...cursorOnlyPiPresets];

/**
 * Cursor 的添加供应商预设：沿用 Pi / OpenCode 的厂商、分类、图标和模型目录，
 * 只转换成 Cursor 本地代理的四协议 + 模型映射契约。
 */
export const cursorProviderPresets: CursorProviderPreset[] =
  cursorSourcePresets.flatMap((preset) => {
    const config = preset.settingsConfig;
    const protocol = PROTOCOL_BY_PI_API[config.api];
    if (!protocol) return [];

    const seen = new Set<string>();
    const models = config.models.flatMap((model): CursorPresetModel[] => {
      const upstreamModel = model.id.trim();
      if (!upstreamModel || seen.has(upstreamModel)) return [];
      seen.add(upstreamModel);

      const capabilities: CursorPresetModel["capabilities"] = {
        images: model.input.includes("image"),
        thinking: model.reasoning === true,
      };
      return [
        {
          id: upstreamModel,
          displayName: model.name?.trim() || upstreamModel,
          upstreamModel,
          ...(model.contextWindow > 0
            ? { contextWindow: model.contextWindow }
            : {}),
          ...(model.maxTokens > 0 ? { maxOutputTokens: model.maxTokens } : {}),
          ...(capabilities.images !== undefined ||
          capabilities.thinking !== undefined
            ? { capabilities }
            : {}),
        },
      ];
    });
    if (models.length === 0) return [];

    return [
      {
        ...preset,
        settingsConfig: {
          schemaVersion: 2,
          baseUrl: config.baseUrl,
          apiKey: "",
          protocol,
          fullUrl: false,
          enabled: true,
          preset: preset.providerKey,
          models,
        },
      },
    ];
  });