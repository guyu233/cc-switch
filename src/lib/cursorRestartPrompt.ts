/**
 * 操作完成后的「是否重启 Cursor」确认流程：先探测 Cursor 是否正在运行，
 * 运行中才弹确认；用户同意后才调用后端重启。与 CRBYOK 的交互保持一致。
 */

import { cursorGatewayApi } from "@/lib/api/cursorGateway";

export type CursorRestartReason =
  | "takeoverEnabled"
  | "takeoverDisabled"
  | "caInstalled"
  | "caRegenerated";

export interface CursorRestartPromptState {
  reason: CursorRestartReason | null;
}

let state: CursorRestartPromptState = { reason: null };
const listeners = new Set<() => void>();

function emit() {
  for (const listener of listeners) listener();
}

export const cursorRestartPromptStore = {
  subscribe(listener: () => void) {
    listeners.add(listener);
    return () => {
      listeners.delete(listener);
    };
  },
  getSnapshot(): CursorRestartPromptState {
    return state;
  },
  open(reason: CursorRestartReason) {
    state = { reason };
    emit();
  },
  close() {
    if (state.reason !== null) {
      state = { reason: null };
      emit();
    }
  },
};

/**
 * 操作成功后调用：只有 Cursor 正在运行才弹出重启确认。
 * 探测失败不阻塞主操作，也不自动重启。
 */
export async function promptCursorRestartIfRunning(
  reason: CursorRestartReason,
): Promise<void> {
  try {
    const running = await cursorGatewayApi.cursorRunning();
    if (running) cursorRestartPromptStore.open(reason);
  } catch {
    // 进程探测失败：保持静默，用户仍可手动重启。
  }
}