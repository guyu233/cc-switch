import { QueryClientProvider } from "@tanstack/react-query";
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeAll, describe, expect, it, vi } from "vitest";
import { AddProviderDialog } from "@/components/providers/AddProviderDialog";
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

describe("Cursor AddProviderDialog template flow", () => {
  it("shows the shared preset picker first, then the preset-filled provider form", async () => {
    const user = userEvent.setup();
    const onSubmit = vi.fn();
    render(
      <QueryClientProvider client={createTestQueryClient()}>
        <AddProviderDialog
          open
          appId="cursor"
          onOpenChange={vi.fn()}
          onSubmit={onSubmit}
        />
      </QueryClientProvider>,
    );

    expect(
      await screen.findByPlaceholderText("providerPreset.searchPlaceholder"),
    ).toBeInTheDocument();
    expect(screen.getByLabelText("provider.name")).toHaveValue("");

    await user.click(screen.getByRole("button", { name: /OpenAI API/ }));

    expect(await screen.findByLabelText("provider.name")).toHaveValue(
      "OpenAI API",
    );
    expect(
      screen.queryByPlaceholderText("providerPreset.searchPlaceholder"),
    ).not.toBeInTheDocument();
    expect(screen.getAllByLabelText("cursor.gateway.form.modelId")).toHaveLength(3);

    await user.type(screen.getByLabelText("API Key"), "sk-openai");
    await user.click(screen.getByRole("button", { name: "common.add" }));
    await waitFor(() => expect(onSubmit).toHaveBeenCalledTimes(1));
    expect(onSubmit.mock.calls[0][0].category).toBe("cn_official");
    expect(onSubmit.mock.calls[0][0].settingsConfig.protocol).toBe(
      "openai_responses",
    );
  });
});