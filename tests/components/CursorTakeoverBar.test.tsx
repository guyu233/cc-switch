import { QueryClientProvider } from "@tanstack/react-query";
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { invoke } from "@tauri-apps/api/core";
import { beforeEach, expect, it, vi } from "vitest";
import { CursorTakeoverBar } from "@/components/cursor-gateway/CursorTakeoverBar";
import type { CursorGatewayStatus } from "@/lib/api/cursorGateway";
import { createTestQueryClient } from "../utils/testQueryClient";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@/lib/toast", () => ({
  toast: { success: vi.fn(), error: vi.fn(), info: vi.fn() },
}));
vi.mock("react-i18next", () => ({
  useTranslation: () => ({
    t: (key: string, params?: Record<string, unknown>) =>
      params ? `${key} ${JSON.stringify(params)}` : key,
  }),
}));

const baseStatus: CursorGatewayStatus = {
  caExists: true,
  caTrusted: true,
  settings: "disabled",
  settingsExists: false,
  conflicts: [],
  pendingRestore: false,
  legacyHttp2Managed: false,
  proxyRunning: false,
  proxyUrl: null,
  modelCount: 2,
  lifecycle: "providers_configured",
  cursorInstalled: true,
  lastRestoredAt: null,
  networkPreference: "http2_default",
  cursorSettingsPath: "/tmp/cursor/settings.json",
  manualRecovery: "manual recovery",
};

function renderBar(status: CursorGatewayStatus) {
  const client = createTestQueryClient();
  vi.mocked(invoke).mockImplementation(async (command: string) => {
    if (command === "cursor_gateway_status") return status;
    if (command === "cursor_gateway_enable")
      return {
        ...status,
        settings: "applied",
        proxyRunning: true,
        lifecycle: "takeover_enabled",
      };
    if (command === "cursor_gateway_disable")
      return { ...status, settings: "disabled", proxyRunning: false };
    return null;
  });
  render(
    <QueryClientProvider client={client}>
      <CursorTakeoverBar />
    </QueryClientProvider>,
  );
}

beforeEach(() => {
  vi.clearAllMocks();
});

it("enables route takeover when the switch is turned on", async () => {
  renderBar(baseStatus);
  const toggle = await screen.findByRole("switch", {
    name: "cursorGateway.topbar.label",
  });
  await waitFor(() => expect(toggle).not.toBeDisabled());
  await userEvent.click(toggle);
  await waitFor(() =>
    expect(vi.mocked(invoke).mock.calls.map(([command]) => command)).toContain(
      "cursor_gateway_enable",
    ),
  );
});

it("confirms before stopping an active takeover", async () => {
  renderBar({
    ...baseStatus,
    settings: "applied",
    proxyRunning: true,
    lifecycle: "takeover_enabled",
  });
  const toggle = await screen.findByRole("switch", {
    name: "cursorGateway.topbar.label",
  });
  await waitFor(() => expect(toggle).not.toBeDisabled());
  await userEvent.click(toggle);
  expect(vi.mocked(invoke).mock.calls.map(([command]) => command)).not.toContain(
    "cursor_gateway_disable",
  );
  const confirm = await screen.findByRole("button", {
    name: "cursorGateway.topbar.disableConfirm",
  });
  await userEvent.click(confirm);
  await waitFor(() =>
    expect(vi.mocked(invoke).mock.calls.map(([command]) => command)).toContain(
      "cursor_gateway_disable",
    ),
  );
});

it("offers a clickable CA install entry in the topbar when the CA is not trusted", async () => {
  renderBar({
    ...baseStatus,
    caExists: false,
    caTrusted: false,
  });
  const install = await screen.findByTestId("cursor-topbar-install-ca");
  expect(install).toHaveTextContent("cursorGateway.ca.install");

  const toggle = await screen.findByRole("switch", {
    name: "cursorGateway.topbar.label",
  });
  await waitFor(() => expect(toggle).not.toBeDisabled());
  await userEvent.click(toggle);
  expect(vi.mocked(invoke).mock.calls.map(([command]) => command)).not.toContain(
    "cursor_gateway_enable",
  );

  await userEvent.click(install);
  await waitFor(() =>
    expect(vi.mocked(invoke).mock.calls.map(([command]) => command)).toContain(
      "cursor_gateway_install_ca",
    ),
  );
});