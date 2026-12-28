import { QueryClientProvider } from "@tanstack/react-query";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeAll, describe, expect, it, vi } from "vitest";
import { CursorProviderForm } from "@/components/providers/forms/CursorProviderForm";
import { createTestQueryClient } from "../utils/testQueryClient";

vi.mock("@/components/JsonEditor", () => ({
  default: ({
    id,
    value,
    onChange,
    ariaLabel,
  }: {
    id?: string;
    value: string;
    onChange: (value: string) => void;
    ariaLabel?: string;
  }) => (
    <textarea
      id={id}
      aria-label={ariaLabel ?? "provider.configJson"}
      value={value}
      onChange={(event) => onChange(event.target.value)}
    />
  ),
}));

beforeAll(() => {
  Element.prototype.scrollIntoView ??= vi.fn();
  window.matchMedia ??= vi.fn().mockReturnValue({
    matches: false,
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
  });
});

function setup(
  onSubmit = vi.fn(),
  initialData?: {
    name: string;
    settingsConfig: Record<string, unknown>;
  },
) {
  render(
    <QueryClientProvider client={createTestQueryClient()}>
      <CursorProviderForm
        appId="cursor"
        submitLabel="Save"
        onSubmit={onSubmit}
        onCancel={() => {}}
        initialData={initialData}
      />
    </QueryClientProvider>,
  );
  return onSubmit;
}

async function pickOption(
  user: ReturnType<typeof userEvent.setup>,
  comboboxName: string,
  optionName: string,
) {
  await user.click(screen.getByRole("combobox", { name: comboboxName }));
  await user.click(await screen.findByRole("option", { name: optionName }));
}

describe("CursorProviderForm", () => {
  it("submits baseUrl, apiKey and the model mapping as Cursor settings", async () => {
    const user = userEvent.setup();
    const onSubmit = setup();

    await user.type(
      screen.getByLabelText("cursor.gateway.form.modelId"),
      "ccswitch-demo",
    );
    await user.type(
      screen.getByLabelText("cursor.gateway.form.displayName"),
      "Demo Model",
    );
    await user.type(
      screen.getByLabelText("cursor.gateway.form.upstreamModel"),
      "demo-upstream",
    );

    const nameInput = screen.getByLabelText("provider.name");
    await user.type(nameInput, "My Provider");
    await user.type(
      screen.getByLabelText("cursor.gateway.form.baseUrl"),
      "https://api.example.com/v1",
    );
    await user.type(screen.getByLabelText("API Key"), "sk-secret-key-0001");
    await user.click(screen.getByRole("button", { name: "Save" }));

    await waitFor(() => expect(onSubmit).toHaveBeenCalledTimes(1));
    const values = onSubmit.mock.calls[0][0];
    expect(values.name).toBe("My Provider");
    expect(values.presetCategory).toBe("custom");
    expect(JSON.parse(values.settingsConfig)).toEqual({
      baseUrl: "https://api.example.com/v1",
      apiKey: "sk-secret-key-0001",
      models: [
        {
          id: "ccswitch-demo",
          displayName: "Demo Model",
          upstreamModel: "demo-upstream",
        },
      ],
    });
  });

  it("fills from a Cursor provider preset like OpenCode/Pi/Hermes add flow", async () => {
    const user = userEvent.setup();
    const onSubmit = setup();

    await user.click(screen.getByRole("button", { name: /OpenAI API/ }));

    expect(screen.getByLabelText("provider.name")).toHaveValue("OpenAI API");
    expect(screen.getByLabelText("cursor.gateway.form.baseUrl")).toHaveValue(
      "https://api.openai.com/v1",
    );
    expect(
      screen.getByRole("combobox", { name: "cursor.gateway.form.protocol" }),
    ).toHaveTextContent("cursor.gateway.form.protocolOptions.openai_responses");
    expect(screen.getAllByLabelText("cursor.gateway.form.modelId")).toHaveLength(3);

    await user.type(screen.getByLabelText("API Key"), "sk-openai");
    await user.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(onSubmit).toHaveBeenCalledTimes(1));
    const payload = JSON.parse(onSubmit.mock.calls[0][0].settingsConfig);
    expect(payload).toMatchObject({
      schemaVersion: 2,
      baseUrl: "https://api.openai.com/v1",
      apiKey: "sk-openai",
      protocol: "openai_responses",
      fullUrl: false,
      enabled: true,
      preset: "cc-switch-openai-api",
    });
    expect(payload.models).toEqual(
      expect.arrayContaining([
        expect.objectContaining({
          id: "gpt-6.2-sol",
          upstreamModel: "gpt-6.2-sol",
        }),
      ]),
    );
    expect(onSubmit.mock.calls[0][0].presetCategory).toBe("cn_official");
  });

  it("blocks submit until baseUrl, apiKey and at least one complete model are filled", async () => {
    const user = userEvent.setup();
    const onSubmit = setup();

    await user.type(screen.getByLabelText("provider.name"), "My Provider");
    await user.click(screen.getByRole("button", { name: "Save" }));

    expect(
      await screen.findByText("cursor.gateway.form.baseUrlInvalid"),
    ).toBeInTheDocument();
    expect(
      screen.getByText("cursor.gateway.form.apiKeyRequired"),
    ).toBeInTheDocument();
    // 空行被忽略，没有任何完整模型
    expect(
      screen.getByText("cursor.gateway.form.modelsRequired"),
    ).toBeInTheDocument();
    expect(onSubmit).not.toHaveBeenCalled();
  });

  it("rejects duplicate model IDs before submit", async () => {
    const user = userEvent.setup();
    const onSubmit = setup();

    await user.type(screen.getByLabelText("provider.name"), "My Provider");
    await user.type(
      screen.getByLabelText("cursor.gateway.form.baseUrl"),
      "https://api.example.com/v1",
    );
    await user.type(screen.getByLabelText("API Key"), "sk-secret-key-0001");

    await user.type(
      screen.getByLabelText("cursor.gateway.form.modelId"),
      "same-id",
    );
    await user.type(
      screen.getByLabelText("cursor.gateway.form.upstreamModel"),
      "up-1",
    );
    await user.click(
      screen.getByRole("button", { name: "cursor.gateway.form.addModel" }),
    );
    const ids = screen.getAllByLabelText("cursor.gateway.form.modelId");
    const upstreams = screen.getAllByLabelText(
      "cursor.gateway.form.upstreamModel",
    );
    await user.type(ids[1], "same-id");
    await user.type(upstreams[1], "up-2");
    await user.click(screen.getByRole("button", { name: "Save" }));

    expect(
      await screen.findAllByText("cursor.gateway.form.modelIdDuplicate"),
    ).toHaveLength(2);
    expect(onSubmit).not.toHaveBeenCalled();
  });

  it("saves advanced model parameters and preserves unknown fields", async () => {
    const user = userEvent.setup();
    const onSubmit = setup(vi.fn(), {
      name: "Existing",
      settingsConfig: {
        schemaVersion: 2,
        baseUrl: "https://api.example.com/v1",
        apiKey: "sk-existing",
        protocol: "anthropic_messages",
        fullUrl: true,
        enabled: true,
        unknownTop: "keep-me",
        models: [
          {
            id: "m1",
            entryId: "entry-1",
            displayName: "Model One",
            upstreamModel: "up-1",
            notes: "old",
            customField: { nested: 1 },
            capabilities: { images: true, extraCap: true },
          },
        ],
      },
    });
    await user.click(
      screen.getByRole("button", { name: "cursor.gateway.form.advanced" }),
    );
    const notes = screen.getByLabelText("cursor.gateway.form.notes");
    await user.clear(notes);
    await user.type(notes, "new note");
    await pickOption(
      user,
      "cursor.gateway.form.reasoningEffort",
      "cursor.gateway.form.reasoningOptions.high",
    );
    await user.type(
      screen.getByLabelText("cursor.gateway.form.contextWindow"),
      "200000",
    );
    await user.type(
      screen.getByLabelText("cursor.gateway.form.maxOutputTokens"),
      "8192",
    );
    await pickOption(
      user,
      "cursor.gateway.form.cap.images",
      "cursor.gateway.form.unsupported",
    );
    await pickOption(
      user,
      "cursor.gateway.form.cap.thinking",
      "cursor.gateway.form.supported",
    );
    await pickOption(
      user,
      "cursor.gateway.form.cap.tools",
      "cursor.gateway.form.unsupported",
    );
    await user.click(screen.getByRole("button", { name: "Save" }));

    await waitFor(() => expect(onSubmit).toHaveBeenCalledTimes(1));
    const payload = JSON.parse(onSubmit.mock.calls[0][0].settingsConfig);
    expect(payload).toEqual({
      schemaVersion: 2,
      baseUrl: "https://api.example.com/v1",
      apiKey: "sk-existing",
      protocol: "anthropic_messages",
      fullUrl: true,
      enabled: true,
      unknownTop: "keep-me",
      models: [
        {
          id: "m1",
          entryId: "entry-1",
          displayName: "Model One",
          upstreamModel: "up-1",
          notes: "new note",
          reasoningEffort: "high",
          contextWindow: 200000,
          maxOutputTokens: 8192,
          customField: { nested: 1 },
          capabilities: { images: false, extraCap: true, thinking: true, tools: false },
        },
      ],
    });
  });

  it("writes protocol and fullUrl only when the user changes them", async () => {
    const user = userEvent.setup();
    const onSubmit = setup();
    await user.type(screen.getByLabelText("provider.name"), "Protocols");
    await user.type(
      screen.getByLabelText("cursor.gateway.form.baseUrl"),
      "https://api.example.com/v1",
    );
    await user.type(screen.getByLabelText("API Key"), "sk-secret-key-0001");
    await user.type(
      screen.getByLabelText("cursor.gateway.form.modelId"),
      "m1",
    );
    await user.type(
      screen.getByLabelText("cursor.gateway.form.upstreamModel"),
      "up-1",
    );
    await pickOption(
      user,
      "cursor.gateway.form.protocol",
      "cursor.gateway.form.protocolOptions.openai_responses",
    );
    await user.click(
      screen.getByRole("button", { name: "providerForm.advancedOptionsToggle" }),
    );
    await user.click(
      screen.getByRole("checkbox", { name: /fullUrl/i }),
    );
    await user.click(screen.getByRole("button", { name: "Save" }));

    await waitFor(() => expect(onSubmit).toHaveBeenCalledTimes(1));
    const payload = JSON.parse(onSubmit.mock.calls[0][0].settingsConfig);
    expect(payload.protocol).toBe("openai_responses");
    expect(payload.fullUrl).toBe(true);
    expect(payload.schemaVersion).toBe(2);
  });

  it("edits the settings JSON and blocks invalid JSON like OpenCode/Pi", async () => {
    const user = userEvent.setup();
    const onSubmit = setup();
    await user.type(screen.getByLabelText("provider.name"), "JSON Provider");
    const editor = screen.getByLabelText("provider.configJson");

    fireEvent.change(editor, { target: { value: "{not-json" } });
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(onSubmit).not.toHaveBeenCalled();
    expect(
      screen.getAllByText("providerForm.configJsonError").length,
    ).toBeGreaterThan(0);

    const next = {
      schemaVersion: 2,
      baseUrl: "https://api.edited.example/v1",
      apiKey: "sk-edited",
      protocol: "anthropic_messages",
      fullUrl: false,
      enabled: true,
      unknownTop: { keep: true },
      models: [
        {
          id: "claude-alias",
          displayName: "Claude Alias",
          upstreamModel: "claude-real",
          customField: 7,
        },
      ],
    };
    fireEvent.change(editor, { target: { value: JSON.stringify(next) } });
    await user.click(screen.getByRole("button", { name: "Save" }));

    await waitFor(() => expect(onSubmit).toHaveBeenCalledTimes(1));
    expect(JSON.parse(onSubmit.mock.calls[0][0].settingsConfig)).toEqual(next);
  });
});