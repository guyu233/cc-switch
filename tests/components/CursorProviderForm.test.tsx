import { QueryClientProvider } from "@tanstack/react-query";
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { CursorProviderForm } from "@/components/providers/forms/CursorProviderForm";
import { createTestQueryClient } from "../utils/testQueryClient";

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
    await user.selectOptions(
      screen.getByLabelText("cursor.gateway.form.reasoningEffort"),
      "high",
    );
    await user.type(
      screen.getByLabelText("cursor.gateway.form.contextWindow"),
      "200000",
    );
    await user.type(
      screen.getByLabelText("cursor.gateway.form.maxOutputTokens"),
      "8192",
    );
    await user.selectOptions(
      screen.getByLabelText("cursor.gateway.form.cap.images"),
      "false",
    );
    await user.selectOptions(
      screen.getByLabelText("cursor.gateway.form.cap.thinking"),
      "true",
    );
    await user.selectOptions(
      screen.getByLabelText("cursor.gateway.form.cap.tools"),
      "false",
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
    await user.click(
      screen.getByRole("button", {
        name: "cursor.gateway.form.advancedConnection",
      }),
    );
    await user.selectOptions(
      screen.getByLabelText("cursor.gateway.form.protocol"),
      "openai_responses",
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
});
