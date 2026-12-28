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

function renderBar(
  status: CursorGatewayStatus,
  options: { cursorRunning?: boolean } = {},
) {
  const client = createTestQueryClient();
  vi.mocked(invoke).mockImplementation(async (command: string) => {
    if (command === "cursor_gateway_status") return status;
    if (command === "cursor_gateway_cursor_running")
      return options.cursorRunning ?? false;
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

it("shows CA state under the takeover button and reinstalls the existing CA", async () => {
  renderBar(baseStatus);
  await waitFor(() =>
    expect(screen.getByTestId("cursor-topbar-ca-state")).toHaveTextContent(
      "cursorGateway.status.caTrusted",
    ),
  );
  expect(screen.getByTestId("cursor-topbar-ca-row")).toHaveTextContent(
    "cursorGateway.ca.cardTitle",
  );
  expect(screen.getByTestId("cursor-topbar-ca-row")).toHaveTextContent(
    "cursorGateway.ca.httpsTitle",
  );
  const reinstall = await screen.findByTestId("cursor-topbar-reinstall-ca");
  expect(reinstall).toHaveTextContent("cursorGateway.ca.reinstall");

  await userEvent.click(reinstall);
  const confirm = await screen.findByTestId("cursor-topbar-ca-confirm");
  expect(confirm).toHaveTextContent("cursorGateway.ca.reinstallConfirm");
  await userEvent.click(confirm);
  await waitFor(() =>
    expect(vi.mocked(invoke).mock.calls.map(([command]) => command)).toContain(
      "cursor_gateway_install_ca",
    ),
  );
  expect(vi.mocked(invoke).mock.calls.map(([command]) => command)).not.toContain(
    "cursor_gateway_regenerate_ca",
  );
});

it("can regenerate a new CA from the topbar when takeover is stopped", async () => {
  renderBar({
    ...baseStatus,
    caExists: false,
    caTrusted: false,
  });
  await waitFor(() =>
    expect(screen.getByTestId("cursor-topbar-ca-state")).toHaveTextContent(
      "cursorGateway.status.caMissing",
    ),
  );

  const toggle = await screen.findByRole("switch", {
    name: "cursorGateway.topbar.label",
  });
  await waitFor(() => expect(toggle).not.toBeDisabled());
  await userEvent.click(toggle);
  expect(vi.mocked(invoke).mock.calls.map(([command]) => command)).not.toContain(
    "cursor_gateway_enable",
  );

  await userEvent.click(await screen.findByTestId("cursor-topbar-reinstall-ca"));
  const checkbox = await screen.findByTestId(
    "cursor-topbar-regenerate-ca-checkbox",
  );
  expect(checkbox).not.toBeDisabled();
  await userEvent.click(checkbox);
  const confirm = await screen.findByTestId("cursor-topbar-ca-confirm");
  expect(confirm).toHaveTextContent("cursorGateway.ca.regenerateConfirm");
  await userEvent.click(confirm);
  await waitFor(() =>
    expect(vi.mocked(invoke).mock.calls.map(([command]) => command)).toContain(
      "cursor_gateway_regenerate_ca",
    ),
  );
});

it("regenerates the CA while takeover is running and warns about the proxy restart", async () => {
  renderBar({
    ...baseStatus,
    settings: "applied",
    proxyRunning: true,
    lifecycle: "takeover_enabled",
  });
  await userEvent.click(await screen.findByTestId("cursor-topbar-reinstall-ca"));
  const checkbox = await screen.findByTestId(
    "cursor-topbar-regenerate-ca-checkbox",
  );
  expect(checkbox).not.toBeDisabled();
  expect(
    screen.queryByText("cursorGateway.ca.regenerateWhileRunning"),
  ).not.toBeInTheDocument();
  await userEvent.click(checkbox);
  expect(
    screen.getByText("cursorGateway.ca.regenerateWhileRunning"),
  ).toBeInTheDocument();
  await userEvent.click(await screen.findByTestId("cursor-topbar-ca-confirm"));
  await waitFor(() =>
    expect(vi.mocked(invoke).mock.calls.map(([command]) => command)).toContain(
      "cursor_gateway_regenerate_ca",
    ),
  );
});

it("prompts to restart Cursor after enabling takeover and restarts on consent", async () => {
  renderBar(baseStatus, { cursorRunning: true });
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
  const dialog = await screen.findByTestId("cursor-restart-dialog");
  expect(dialog).toHaveTextContent("cursorGateway.restart.titleEnabled");
  await userEvent.click(screen.getByTestId("cursor-restart-confirm"));
  await waitFor(() =>
    expect(vi.mocked(invoke).mock.calls.map(([command]) => command)).toContain(
      "cursor_gateway_restart_cursor",
    ),
  );
});

it("does not restart Cursor when the user chooses to restart later", async () => {
  renderBar(baseStatus, { cursorRunning: true });
  const toggle = await screen.findByRole("switch", {
    name: "cursorGateway.topbar.label",
  });
  await waitFor(() => expect(toggle).not.toBeDisabled());
  await userEvent.click(toggle);
  await screen.findByTestId("cursor-restart-dialog");
  await userEvent.click(screen.getByTestId("cursor-restart-later"));
  expect(
    vi.mocked(invoke).mock.calls.map(([command]) => command),
  ).not.toContain("cursor_gateway_restart_cursor");
});

it("does not prompt to restart Cursor when Cursor is not running", async () => {
  renderBar(baseStatus, { cursorRunning: false });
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
  expect(screen.queryByTestId("cursor-restart-dialog")).not.toBeInTheDocument();
});

it("prompts to restart Cursor after regenerating the CA", async () => {
  renderBar(
    {
      ...baseStatus,
      settings: "applied",
      proxyRunning: true,
      lifecycle: "takeover_enabled",
    },
    { cursorRunning: true },
  );
  await userEvent.click(await screen.findByTestId("cursor-topbar-reinstall-ca"));
  await userEvent.click(
    await screen.findByTestId("cursor-topbar-regenerate-ca-checkbox"),
  );
  await userEvent.click(await screen.findByTestId("cursor-topbar-ca-confirm"));
  const dialog = await screen.findByTestId("cursor-restart-dialog");
  expect(dialog).toHaveTextContent("cursorGateway.restart.titleCaRegenerated");
  await userEvent.click(screen.getByTestId("cursor-restart-confirm"));
  await waitFor(() =>
    expect(vi.mocked(invoke).mock.calls.map(([command]) => command)).toContain(
      "cursor_gateway_restart_cursor",
    ),
  );
});

it("manually restarts Cursor from the topbar button", async () => {
  renderBar(baseStatus);
  const restart = await screen.findByTestId("cursor-topbar-restart-cursor");
  expect(restart).toHaveTextContent("cursorGateway.restart.manual");
  await userEvent.click(restart);
  await waitFor(() =>
    expect(vi.mocked(invoke).mock.calls.map(([command]) => command)).toContain(
      "cursor_gateway_restart_cursor",
    ),
  );
});