# Cursor 接管“点了没变化”的根因分析（2026-12-28）

- 分支：`添加cursor/grokbuild客户端`，基线 `2e796c0f6`
- 结论范围：只做根因取证与文档修订，**本轮不修改任何代码**；以下修复项交由后续施工代理执行。
- 证据来源：本仓库源码、本机 `%USERPROFILE%/.cc-switch/logs/cc-switch.log`（代理日志）、本机 Cursor 3.36.4 安装包内 `resources/app/out/vs/workbench/workbench.desktop.main.js` 与 `resources/app/extensions/cursor-agent-host/dist/main.js`、参考实现 `D:/references/crbyok/src`（只读对照）、本机 `%USERPROFILE%/.cc-switch/cursor-gateway/*` 状态文件。

## 1. 现象

在 CC Switch 点「接管 Cursor」后（本机 `~/.cc-switch/cursor-gateway/diagnostics.jsonl` 最近一条 `takeover ok`：`2026-12-28T01:02:14Z`，`settings.json` 代理 5 键已写、随后 `restore ok`），客户端侧仍表现为：

1. 账号仍显示真实 **Free**，没有出现 `ultra/active` 本地模拟；
2. 模型选择器「升级到 Premium」一类文案与锁定状态仍在，CCS 里配置的 `deepseek-v4.1-flash` 不出现在可选模型里；
3. 对话没有进入本地 BYOK 路由，`proxy_request_logs` 里没有 Cursor 记录。

本机当前事实：Cursor 3.36.4 已安装；`~/.cc-switch/cursor-gateway/catalog.json` 有 1 家 Cursor 供应商 `cursor-a09e882b`（`vanyo` / `openai_responses` / `deepseek-v4.1-flash`）；`state.vscdb` 中检测到真实账号 token，因此接管时的 `account_inject` 按设计 `skipped_real_account`；`account-settings.json` 当前 `enabled=false`（接管已还原）。

## 2. 根因（按因果顺序）

### RC-1（主因、代码级确定）：`account_intercept` 是死代码，从未接入分发链

- 网关路由表 `src-tauri/src/cursor_gateway/server.rs::router()` 只注册了 13 条显式路由（`IsConnected`、两种 `GetServerConfig`、`AvailableModels`、两种 `GetUsableModels`、`GetDefaultModelForCli`、`GetDefaultModel`、`GetDefaultModelNudgeData`、`BootstrapStatsig`、`BidiAppend`、`RunSSE`），其余全部落到 `.fallback(dispatch_fallback)`。
- `dispatch_fallback` → `super::runtime::dispatch(&state, request)`；`runtime::dispatch()`（`runtime.rs:131-158`）只按 `feature` 分 `tab` / `commit` / `molten` / `checkpoint|mcp`，`_` 分支直接调用 `forward_response(state, request)`。
- `forward()`（`server.rs:1320-1325`，唯一调用 `account_intercept` 的入口）**没有任何路由或函数引用**；全仓库搜索 `forward(` 除定义本身外无调用点。
- 后果：`account_intercept`（`server.rs:1328`）负责的 GET `/auth/stripe_profile`、`/auth/full_stripe_profile` → `stripe_profile_intercept`，以及账号/用量 RPC POST（`RpcKind::parse` 识别 `GetEmail`/`GetUserMeta`/`GetMe`/`GetTeams`/`GetUserProfile`/`GetCurrentPeriodUsage`/`GetUsageLimitStatusAndActiveGrants`）→ `local_rpc_bytes` 的本地响应全部不可达；`AccountCache::observe_membership`（Free 权益确认 + 5 分钟缓存）也永远不会被调用。
- 结论：Q11(B) 响应层「对真实 Free 账号模拟 Ultra」当前**完全未生效**，与 `account-settings` 开关值无关。

### RC-2（同一链路，模型被锁的直接触发点）：客户端“Free 锁定”依赖 `/auth/full_stripe_profile` 的真实返回

- 本机 Cursor 3.36.4 的 `workbench.desktop.main.js` 中，模型选择器组件对「可能是 Free 用户」的状态会调用 `t.cursorAuthenticationService.refreshMembership()`（`isPotentiallyFreeUserModelPickerLocked` 分支），再按 `NTm({membershipType, hasResolvedTeamMembership, teamId})` 判定：`membershipType === FREE && hasResolvedTeamMembership && teamId === undefined` → `confirmed-free`，选择器进入 `locked_picker`，提示 `Upgrade to unlock more models`。
- `refreshMembership` 的核心路径 `fetchStripeProfileCoalesced(fetchFullStripeProfile)` 请求 `GET {backend}/auth/full_stripe_profile`，拿到 `membershipType` 后 `storeMembershipType(Qe.membershipType)`；该请求经本地代理 `38471` 时**没有被拦截**（RC-1），命中的是 Cursor 官方响应 `membershipType: "free"`，因此客户端本地断言 `confirmed-free`，锁定选择器。
- 代理日志实测：`/auth/full_stripe_profile` 出现 23 次（`GET`，最晚 `09:23:22`），全部实际转发到 `api2.cursor.sh`；`GetCurrentPeriodUsage` 13 次、`GetUsageLimitStatusAndActiveGrants` 19 次，均为 HTTP/2。
- 因此「账号仍 Free、模型锁定」不是目录或模型配置问题，而是 RC-1 未接入 → 无法把 Free 的 stripe/usage 响应改写为本地 Ultra，也无法在首次看到官方 `free` 后写入 5 分钟缓存。

### RC-3（客户端 3.36.4 的传输形态）：新版 Agent 走 WebSocket `GET /agent/v1/run`，网关未处理

- 代理日志全文统计：`/agent/v1/run` 66 次（`2026-12-27 14:01–14:35`），每次都是 `HTTP/1.1 method=GET`（WebSocket 升级）；同窗口 `BidiAppend` 0 次、`RunSSE` 0 次、`GetUsableModels` 0 次。
- 每次 `/agent/v1/run` 后都有一个 `upgrade_websocket → websocket → handle_websocket` 链路，随后出现 `[ERROR][hudsucker::proxy::internal] Failed to handle WebSocket error=HTTP error: 404 Not Found`，共 **68 条** 404（说明代理的 `hudsucker` 0.25 会自动识别升级请求，并尝试把它转发到 `ws(s)://` 目标，但本地后端没有这条路由，404/无 WS handler）。
- 之后（`2026-12-27 17` / `22` / `2026-12-28 09`）日志中没有新的 `/agent/v1/run`，只有 `AvailableModels`、`GetServerConfig`、`BootstrapStatsig`、`WarmUp`、`ListLocalSubscriptionTools`、`GetCurrentPeriodUsage` 等普通 RPC；说明用户尝试对话时并未产生 BidiAppend/RunSSE，或客户端在激活失败后回退到官方模型/其他入口。需由后续施工按新传输补齐。
- 客户端代码证据（`cursor-agent-host/dist/main.js`）：`/agent/v1/run` 是 `wss://{api2.cursor.sh}/agent/v1/run` 的 `agent-run` WebSocket 传输，服务定义 `Pr = { service, method:"Run", rpc:"agent-run", featureGate:"nal_websocket_client", poolConfig:"nal_websocket_client_pool" }`；相关 Statsig 配置 `run_inference_websocket_client:{enabled:!1,...}`、`nal_websocket_client_pool:{maxConnections:1}`。当前网关 Statsig 覆盖（`server.rs::apply_statsig_overrides`）只写 6 个门：`nal_agent_retries=true`、`long_running_jobs=true`、`agent_store_sync_client=true`、`cursor_agent_host=true`、`agent_host_daemon_network_relay=true`、`agent_host_local_loop=false`，**没有** `nal_websocket_client`/`run_inference_websocket_client` 相关门控；即使不门控，网关 `router()` 也没有 `/agent/v1/run` 路由。
- 附带事实：`axum` 依赖声明为 `axum = "0.7"`（`src-tauri/Cargo.toml:66`），当前没有 `ws` feature；`hudsucker` 0.25 的 WebSocket 转发会连到上游（`handle_websocket` → `tokio_tungstenite`），而网关本地后端无 WS handler。

### RC-4（模型列表为何“本地模型不显示”不能只归因于目录合并）：Cargo 字段/合并协议已对齐，缺的是客户端覆盖链路

- 已核对网关 `AvailableModelsAddition`：`model_names=1`、`models=2`，`AvailableModel` 字段号与 Cursor 客户端 proto（`aiserver_v1.proto` 第 2500 行附近及 `workbench.desktop.main.js` 中 `AvailableModelsResponse` 定义）一致；`available_addition()` 已填 `default_on`、`supports_agent`、`degradation_status`、`supports_thinking/images`、`context_token_limit`、`client_display_name`、`server_model_name`、`parameter_definitions`、`variants`、`is_hidden=false`、`visible_in_routed_model_view=true`、`vendor_name`、`model_picker_badges`。
- 但 Cursor 3.36.4 客户端 `computeAvailableDefaultModels()` 的优先级是：`privateInferenceCatalog`（非 off 且 ready） → `getLlmGatewayHelperCatalog()` → 持久化的 `availableDefaultModels2`（即 `AvailableModels` 响应写入）→ 最后才回退内置 `VY`。若客户端处于 `private inference`（本地 Agent 目录）或 LLM Gateway helper 目录激活状态，会完全绕过 `AvailableModels` 的合并结果；`modelPickerDisplayConfiguration.lockedSelection` 也会覆盖显示。因此后续必须把“模型目录可见性”按客户端这一优先级链路验收，不能以网关自测返回 17002 字节含本地模型作为通过依据。
- 另：`GetUsableModels` 客户端调用数为 0，说明本机 3.36.4 面板实际用 `AvailableModels`；`GetUsableModels` 仍需保留但不应作为唯一验收点。

## 3. 次要事实与排除项

- CA：本地 `CC Switch Cursor Takeover CA` 已在 Windows 当前用户 `Root` 证书库（thumbprint `688BA08D7AD402215227DCDA76069AF5EED93640`，到期 2036-12-24）；`CursorGatewayPage.tsx` 顶栏在 `!status.caTrusted` 时显示 `<CaInstallButton small />`，诊断抽屉「本地根证书」提供安装/移除/复制 PEM；接管预览 `blockedByCa` 门禁存在。**CA 不是缺失项**；“CCS 里没有 CA 入口”是入口藏在诊断抽屉/条件显示，顶栏按钮 `needSetup` 只弹提示不直接打开安装，属于可用性改进项（见 §4 F5），不是根因。
- `BootstrapStatsig` 22 次、`GetServerConfig` 33 次、`AvailableModels` 22 次均经代理 HTTP/2 到达；说明代理链路本身工作正常（MITM、HTTP/2 都通过）。
- 本机没有 Cursor 供应商之外的密钥；真实 Free 双窗口验证仍未执行，不能把本次静态证据当成真机通过。

## 4. 后续施工要求（按 F1→F6 顺序；不照搬参考实现受限资产）

**F1（P0，修 RC-1）：把账号响应层接入真实分发链**
- 方案 A（推荐）：在 `runtime::dispatch()` 的 fallback 最前面（或 `forward_response` 的唯一统一入口）判断 `account_enabled()` → `account_intercept(&state, request)`；`account_intercept` 内部只对匹配的 RPC/路径拦截，其余仍走 `forward_response`，避免重复 body 读取。
- 方案 B：把 `forward` 直接挂到 `router()` 的 `.fallback(forward)`，`runtime::dispatch` 的默认分支也调用 `forward`；二选一，不要同时保留两套绕过入口。
- 必须覆盖：POST `GetEmail` / `GetUserMeta` / `GetMe` / `GetTeams` / `GetUserProfile` / `GetCurrentPeriodUsage` / `GetUsageLimitStatusAndActiveGrants`（本地虚拟 token 或 Free 已确认缓存时返回本地 Ultra）；GET `/auth/stripe_profile` 与 `/auth/full_stripe_profile`（本地 token 直接本地 Ultra；真实 token 透传后观察 `membershipType`，`free` 写缓存并改返回本地 Ultra；`pro`/`ultra`/`business` 原样透传并清缓存）；5xx + 已确认 Free 时用缓存兜底；4xx/401 不得兜底。
- 开关关闭时：账号响应层完全不生效，全部原样透传；删除死代码 `forward` 或确保唯一引用。
- 补单测（模拟上游 + mock）：开关开/关 × 本地 token/真实 free/真实 pro × stripe/用量接口 × 5xx/401；断言响应体、缓存 TTL、无伪造读数写入数据库。

**F2（P0，修 RC-2 的客户端链路）：验证并处理 Free 模型选择器锁定**
- 确认 F1 后 `/auth/full_stripe_profile` 在真实 Free token 下先透传一次观察 `free`，随后响应替换为本地 `membershipType=ultra`（保留 CORS 头与 `Origin`），让 `refreshMembership` → `storeMembershipType("ultra")`；若客户端此前已缓存 `availableDefaultModels` 或 `lockedModelPickerSelection`，在接管启动/停用时执行 Cursor 重启提示（现有 `takeover.restartHint`）并在诊断日志记录 `account_intercept` 命中次数。
- 不得为了解锁而修改官方额度；不得伪造 `active_grants`/账单；只做响应层模拟并在日志标注「本地模拟」。
- 必须在 Windows 真机 Cursor 3.36.4 复测：普通 IDE 与 Agents Window 各新建对话打开模型选择器，确认不再 `confirmed-free`、显示本地模型且能选中。

**F3（P0，修 RC-3）：补齐 `agent/v1/run` WebSocket 传输或让客户端禁用该门控**
- 先做静态/动态测量再改：确认 Cursor 3.36.4 在接管开启时是否发起 `GET /agent/v1/run` 升级；在代理日志记录 `upgrade_status`（不记录 payload）。
- 推荐实现：`router()` 增加 `/agent/v1/run` WebSocket 升级处理；为 `axum` 打开 `ws` feature 或改用 `axum::extract::ws::WebSocketUpgrade`，本地模型请求复用现有 `run::drive_local_run` 的事件流（按 ws 帧编解码，协议字段先以 Cursor 客户端包中 `agent-run` 的 proto 证据为准）；官方模型请求用上游 WS 透传或按 404 后回退原逻辑；断开清理 `RunHub`。
- 备选：在 Statsig 覆盖里关闭/调整 `run_inference_websocket_client.enabled` 与 `nal_websocket_client`，让客户端回退既有 `BidiAppend` + `RunSSE`；必须真机验证回退后本地 BYOK 进入 `local_run_streams_provider_text_back_to_cursor` 同类链路。
- 必须补：WS 握手/升级测试（本地 mock 上游）、与现有 Connect 流式路径并存不破坏 `BidiAppend`/`RunSSE` 单测；统计日志中 `Failed to handle WebSocket 404` 降为 0。

**F4（P1，修 RC-4 的可见性排查）**
- 真机抓到 `AvailableModels` 请求/响应与客户端 `availableDefaultModels2` 持久化值，确认 merge 结果包含本地条目且未被 `privateInferenceCatalog`/`llmGatewayHelperCatalog` 覆盖；必要时只为本地模型补充 `degradation_status`/`supports_*` 缺失字段。
- 排查 `is_hidden`、`visible_in_routed_model_view`、`named_model_section_index`、`variant` 枚举值；不要用“把官方模型隐藏”规避 Free 锁定。

**F5（P1，CA 可用性，非根因）**
- 顶栏「接管 Cursor」在 `!status.caTrusted` 时直接打开证书安装（或在 `needSetup` 旁给可点击的“去安装证书”），不要只弹 toast；设置页 `CursorGatewaySettingsSection` 目前只留 TAB/Commit/Molten/自动更新，可考虑在 Cursor 设置区同样提供只读 CA 状态与安装入口，文案用现有 `cursorGateway.ca.*`。
- 保留未 Ready 不启动网关的 `blockedByCa` 门禁。

**F6（P2，部署/可观测）**
- `start_runtime()` 当前用 `AppState::new(self.config())?`（`takeover.rs:563`）没有 `.with_db(...)`：真实运行时 `state.db` 可能为 `None`，导致 `record_official_passthrough` / 请求日志写入缺失。后续施工必须把 DB 句柄注入运行时并验证 `proxy_request_logs.app_type="cursor"` 出现真实记录（这是“接管后无用”的可观测性阻断项，需单独确认 `.db` 是否可用）。
- 统计/日志：`Failed to handle WebSocket`、`agent/v1/run`、`account_intercept` 命中应可在一个诊断计数器中观测。

## 5. 验收门禁（完成 F1–F4 前不得宣称接管可用）

1. 单元/集成：`cargo test --lib cursor_gateway` 全绿（当前 99 passed / 0 failed / 1 ignored，`+stable`），新增 account intercept 与 ws route 用例；`pnpm typecheck` 通过。
2. 日志：接管期间 `GET /auth/full_stripe_profile` 至少一次被网关命中并返回 `membershipType=ultra`（脱敏记录只记命中，不记 token）；`/auth/full_stripe_profile` 在真实 Free 上不再以官方 `free` 返回给客户端。
3. 日志：`/agent/v1/run` 不再出现 `Failed to handle WebSocket 404`；本地模型对话可在 `proxy_request_logs` 查到 `request_source=byok`，或 Statsig 关闭门控后出现 `BidiAppend`/`RunSSE` 并本地流式返回。
4. 真机：Free 账号普通 IDE 与 Agents Window 分别打开模型选择器不再显示升级锁定，选择 CCS 本地模型发起对话收到流式回复；关闭接管后 `state.vscdb` 与 `settings.json` 还原且官方 Free 状态恢复。
5. 副作用：不把任何模拟读数写入用量页/账单/日报；不额外修改 `http.noProxy`、不改 `disableHttp2`；未知/Auto/官方模型走官方透传且日志区分 `byok`/`cursor_official`。

## 6. 参考证据索引

- 死代码：`src-tauri/src/cursor_gateway/server.rs:287-338`（router）、`:1314-1347`（dispatch_fallback / forward / account_intercept）、`runtime.rs:131-158`。
- 账号响应实现：`src-tauri/src/cursor_gateway/account_response.rs`（`RpcKind::parse`、`AccountCache::observe_membership`、`local_rpc_bytes`、`local_stripe_response`）。
- 客户端锁定逻辑：Cursor 3.36.4 `workbench.desktop.main.js` 中 `isPotentiallyFreeUserModelPickerLocked` / `NTm` / `confirmed-free` / `locked_picker` / `Upgrade to unlock more models`；`refreshMembershipCore` → `fetchFullStripeProfile` → `storeMembershipType(Qe.membershipType)`。
- 客户端 WS 逻辑：`cursor-agent-host/dist/main.js` `/agent/v1/run`、`rpc:"agent-run"`、`featureGate:"nal_websocket_client"`、`run_inference_websocket_client:{enabled:!1}`。
- 目录合并：`src-tauri/src/cursor_gateway/server.rs:633-711`（`available_addition` / `usable_addition`）、`merge_with_upstream` / `merge_unary`；参考 `D:/references/crbyok/src/server/src/cursor/services/model_catalog.rs:249-308,413-433,462-504`。
- 本机日志统计：`/agent/v1/run` 66 次、`Failed to handle WebSocket` 68 次 404、`BidiAppend`/`RunSSE`/`GetUsableModels` 0 次、`/auth/full_stripe_profile` 23 次、`AvailableModels` 22 次（`~/.cc-switch/logs/cc-switch.log`，统计时间 2026-12-28 09:20 左右）。

## 7. 施工记录与复测数字

### F0 基线（2026-12-28，修改代码前）

- 仓库基线：分支 `添加cursor/grokbuild客户端`，HEAD `2e796c0f6`；工作区已有前人未提交文档改动（`docs/cursor-takeover-root-cause-zh.md` 未跟踪，`docs/cursor-integration-plan-zh.md`、`docs/cursor-crbyok-acceptance-zh.md` 已修改），施工期间保留不动。
- 代理日志：`C:\Users\xiaow\.cc-switch\logs\cc-switch.log`，857,581 bytes，9604 行，最后写入 `2026-12-28T09:24:20`；关键计数：`/agent/v1/run` **66**、`Failed to handle WebSocket ... 404` **68**、`BidiAppend` **0**、`RunSSE` **0**、`/auth/full_stripe_profile` **23**、`/auth/stripe_profile` **0**、`AvailableModels` **22**、`GetUsableModels` **0**、`GetCurrentPeriodUsage` **13**、`GetUsageLimitStatusAndActiveGrants` **19**、`account_intercept` **0**。
- 本机状态：`~/.cc-switch/cursor-gateway/account-settings.json` 为 `{"enabled":false}`；`diagnostics.jsonl` 最近 `takeover ok` 于 `2026-12-28T01:02:14Z`，最近 `restore ok` 于 `2026-12-28T01:24:20Z`；`catalog.json` 有 1 家 Cursor 供应商 `cursor-a09e882b`（`vanyo` / `openai_responses` / `deepseek-v4.1-flash`）。
- 基线测试：`cargo +stable test --lib cursor_gateway -- --test-threads=8` → **99 passed / 0 failed / 1 ignored**；`pnpm typecheck` → exit 0。

### F1–F6 复测记录

- **F1（已提交 `558cc5232`）**：`runtime::dispatch()` 的 `_` fallback 在 `account_enabled()` 时调用 `server::account_intercept`，删除无引用 `forward()`；新增 mock 上游测试覆盖开关 × 凭据类型 × 接口 × 状态码。`cargo +stable test --lib cursor_gateway -- --test-threads=8` → **105 passed / 0 failed / 1 ignored**（基线 99/0/1，+6）。
- **F4（静态核对 + 合并单测通过，真机抓包待验收）**：客户端 `computeAvailableDefaultModels()` 优先级为 `privateInferenceCatalog`（`kind!=="off"` 时独占）→ `llmGatewayHelperCatalog`（`!==undefined` 时独占）→ `availableDefaultModels2`（再追加硬编码 `VY`）；普通桌面两者默认关闭，持久化目录来自 `AvailableModelsResponse.models`。核对本机只读副本 `%APPDATA%/Cursor/User/globalStorage/state.vscdb`：`cursorAuth/stripeMembershipType=free`、`lockedModelPickerSelection=grok-4.7`、`availableDefaultModels2` 60 条全是官方模型（无本地别名）；`catalog.json` 本地别名 `deepseek-v4.1-flash`，说明上次 Cursor 刷新目录时网关目录尚未包含/未接管，需接管后重启刷新。新增 `available_models_merge_keeps_upstream_and_appends_visible_local_model`：模拟上游 `AvailableModelsResponse` 合并后保留官方模型、追加本地模型，并断言 `is_hidden=false`、`visible_in_routed_model_view=true`、`named_model_section_index=1`、`degradation_status=0`、`supports_agent=true`、`model_picker_badges[0].variant=1`(ACCENT)、`variants`/`parameter_definitions` 非空、上游请求 `Accept-Encoding=identity`；未隐藏任何官方模型。复测：该单测 1 passed（完整套件待统一复跑）。**未做**：真机接管重启后抓包 `AvailableModels` 与 `availableDefaultModels2` 出现本地模型并选中。
- **F4 展示对齐（模型来源徽章）**：对照 CRBYOK `model_catalog.rs` 的 `settings_display_name`/`model_variant`，将 `client_display_name` 从 `模型名 (供应商)` 改为转义后的 `模型名 <span ...>供应商</span>` 蓝色渠道徽章（经典 IDE 设置→可用模型与 Agents Window 同款渲染）；`variants[].display_name` 去掉 ` · 供应商` 并改为 CRBYOK 的灰色参数后缀 span，来源仅由 `model_picker_badges` + `vendor_name` 表达；输入框短名保持纯模型名。新增转义/省略空徽章单测并更新 `model_additions_encode_as_expected` 断言；`cargo +stable test --lib cursor_gateway` → **113 passed / 0 failed / 1 ignored**。**未做**：真机 Cursor 设置页/选择器视觉验收。
- **F5（顶栏 CA 安装入口已补，真机待验收）**：`CursorTakeoverBar` 在 `status && !status.caTrusted` 时渲染可点击的「安装证书」按钮（`data-testid=cursor-topbar-install-ca`），直接调用 `cursor_gateway_install_ca`；点击接管开关仍受 `caTrusted && modelCount > 0` 门禁阻断并保留提示（未 Ready 不调用 `cursor_gateway_enable`）。新增 Vitest 用例：未信任 CA 时按钮可见、点击安装命令触发、点击开关不触发 enable。回归：`pnpm typecheck` exit 0；`pnpm vitest run tests/components/CursorTakeoverBar.test.tsx` → **3 passed / 0 failed**（原 2 + 新增 1）。**未做**：真机点击安装并弹系统信任流程验收。
- **F5 追问补齐（CA 重新安装/重新生成）**：按用户反馈把 CA 状态与操作移到「接管 Cursor」正下方常驻行（无论是否已信任都显示），状态文案复用 `已安装并受信任 / 已生成，尚未信任 / 尚未生成`；点击「重新安装 CA」弹出确认框，可勾选「重新生成新证书（轮换 CA 密钥，完成后需重启 Cursor）」，默认保留现有证书重装信任；新增 `cursor_gateway_regenerate_ca` 命令与 `LocalCa::regenerate`（轮换密钥并原子覆盖落盘），对齐 CRBYOK：接管运行中重新生成会短暂停止运行时、轮换并安装新信任后按原状态重启本地代理。复测：`ca::tests::regenerate_rotates_certificate_and_persists_new_store` 1 passed；`CursorTakeoverBar.test.tsx` **5 passed / 0 failed**；`pnpm typecheck` exit 0。**未做**：真机点击重新安装/重新生成后的系统信任与重启 Cursor 验证。
- **F6（运行时数据库句柄已补，真机落库待验收）**：`takeover.rs` 新增 `runtime_state()`，`start_runtime()` 经它构造 `AppState` 并在 `self.db` 存在时调用 `.with_db(...)` 注入 CCS 数据库句柄；新增 `runtime_state_carries_database_handle` 单测断言注入/未注入两种状态；WS 本地流式测试已用内存库断言 `proxy_request_logs` 写入 `app_type="cursor"`、`request_source="byok"`、`feature="agent"`、`window_type="ide"`、`is_test=0`。复测：该单测 1 passed；完整 `cursor_gateway` 套件待 F4/F5 后统一复跑。**未做**：真机接管期间数据库落库计数核对。
- **F3（WS 后端路由已实现，代理链路与真机待验收）**：启用 axum `ws`；新增 `GET /agent/v1/run`（`cursor-agent-v1` / `cursor-agent-preconnect-v1` 子协议协商）与 `proto::agent_ws` 帧编解码（对齐客户端 `254.js` 字段号）：Hello→RunStart→ClientMessage(RunRequest)→RunAccepted→ServerMessage(sequence 从 0)→RunEnd；本地模型复用 `resolve_local_run`/`drive_local_run`/`RunHub`/`finalize_local_run`（与 HTTP 共用 byok 诊断与 `proxy_request_logs` 记录），后续客户端消息走 `hub.route_followup`，断开/取消清理 RunHub；未知/Auto/官方模型与缺凭据返回 `RunRejected` 让客户端自动回退 HTTP `BidiAppend`+`RunSSE` 透传；`agent_ws_upgrade` 诊断只记握手成功不记 payload。新增 2 个 WS 测试（本地流式 + 预连接子协议 + 官方模型拒绝回退，断言 `proxy_request_logs.app_type=cursor/request_source=byok`、计数 `agent_v1_run_requests=1`/`ws_404_responses=0`）。复测：`cargo +stable test --lib cursor_gateway -- --test-threads=8` → **108 passed / 0 failed / 1 ignored**（+2）。**未做**：经 MITM 代理的真实 Cursor 3.36.4 WS 握手与日志中 `Failed to handle WebSocket 404` 归零验证。
- **F2（后端诊断计数已实现，真机待验收）**：`diagnostics::GatewayCounters` 记录 `account_intercept_hits`/`account_local_token_hits`/`account_free_cache_hits`/`account_stripe_free_hits`/`account_fallback_hits`/`agent_v1_run_requests`/`agent_v1_run_ws_upgrades`/`ws_404_responses`；`AppState.counters` 在 `account_intercept` 与 `stripe_profile_intercept` 命中/兜底时累加并输出脱敏 `[CursorAccount]` 日志；`GatewayStatus.runtime_counters` 暴露快照，接管/停用/退出写入 `kind=runtime_counters` 诊断记录，`self_check` detail 附命中/WS/404 计数。复测：`cargo +stable test --lib cursor_gateway -- --test-threads=8` → **106 passed / 0 failed / 1 ignored**（+1 计数器诊断单测，F1 mock 测试追加计数断言）；`pnpm typecheck` → exit 0。**未做**：Cursor 3.36.4 真机双窗口选择器解锁验证（需 F1–F4 完成后真机复测，不能以单测替代）。
- **F2/F3 补漏（WebSocket 404 可观测）**：复查发现 `ws_404_responses` 只有读取/断言、无递增点；已在 `forward_impl` 对 `Upgrade: websocket` 且上游返回 404 的透传响应调用 `counters.record_ws_404()`（普通 404 不计数），新增 `websocket_upgrade_404_from_upstream_increments_diagnostic_counter` 单测通过。
- **F4 提交**：提交 `228a08f82`（F4 合并单测）；上述 WS 404 计数补漏随后单独提交。

### P0–P4 复核（代码级，真机矩阵仍待验收）

复核依据：`cargo +stable test --lib cursor_gateway -- --list` 共列出 112 个用例（111 执行 + 1 ignored），按模块分布如下；结合 `docs/cursor-crbyok-acceptance-zh.md` §8 与源码测试逐项确认：
- **P0 状态/隔离/CA/settings journal/恢复冲突**：`settings` 12、`takeover` 5、`ca` 4、`account` 7、`policy` 5、`migration` 3；覆盖 journal v2、三路比较、用户手改冲突保留、强制停用/冲突恢复、CA 信任库往返、条件 token 注入与 journal 还原、mock 隔离（不写真实状态）。
- **P1 数据契约/迁移/回滚**：`catalog` 8、`config` 2、`compat` 3、`migration` 3；覆盖别名冲突、禁用/启用双层、旧原型迁移、版本兼容范围与失败回退、自动更新开关只观察不改写。
- **P2 页面与表单**：Cursor 前端 4 个测试文件 **18 passed / 0 failed**（`CursorAddProviderDialog` 1、`CursorGatewayPage` 7、`CursorProviderForm` 7、`CursorTakeoverBar` 3）；`pnpm typecheck` exit 0（2026-12-28 复跑）。覆盖共享预设选择层、CCS 表单各层、模型高级参数/未知字段保留、设置单卡片、顶栏 CA 安装入口。
- **P3a 代理/CA/路由/四协议/HTTP2/流式取消**：`proxy` 1、`adapters` 13、`runtime` 6、`ca` 4、`compat` 3；覆盖 IsConnected、Connect 帧转发、四协议适配、MITM 证书签发、路由分类（byok/cursor_official）与取消路径单测。
- **P3b TAB/Commit/Agents Window/Molten/工具/MCP/checkpoint/长会话**：`molten` 6、`tool_frames` 2、`tools` 1、`session` 2、`run` 3、`proto` 3、`features` 2；覆盖 Molten Connect 帧级 relay/取消级联、原生工具帧、MCP ExecServer 控制帧、原始 checkpoint 帧直传、内存会话压缩、TAB 节点失败转移。
- **P3c 请求来源/用量/诊断/脱敏**：`usage` 2、`diagnostics` 2、`account_response` 6、`server` 15；覆盖 `proxy_request_logs` 的 `app_type=cursor`/`request_source=byok|cursor_official`、测试态 `is_test=1` 不进生产用量、counters 与脱敏诊断记录、WS 404 计数。
- **P4 自动更新/版本兼容/发布构建/回滚**：`compat` 覆盖版本区间分类、远程兼容缓存失败回退内置范围、自动更新开关只观察不修改；发布构建/回滚按 CCS 现有流程，无 Cursor 专项自动化真机证据。
- **门禁状态**：自动化闸门（Rust 全绿、typecheck、Cursor 组件测试）通过；**真机门禁尚未通过**：Free 双窗口模型选择器解锁与本地模型可见/选中、经 MITM 的 `/agent/v1/run` WS 握手/日志 404 归零、关闭接管还原 `state.vscdb`/`settings.json`、CA 安装系统流程、运行时 `proxy_request_logs.app_type="cursor"` 真机计数、8 组/双窗口/远程/工具/长会话矩阵。在这些真机项通过前不宣称本地路由可用。
- **F5 卡片视觉对齐（CRBYOK TitledCard 风格）**：按用户反馈「CA 行太简陋」对照 CRBYOK `CursorCaCard.tsx`、`HarnessPage.module.scss`、`TitledCard`，将 `CursorTakeoverBar` 的 CA 区域从单行文字改造成卡片：标题栏左侧「本地 CA 证书」+ 右侧「重新安装 CA」按钮（安装中显示 spinner），主体左侧粗体「HTTPS 接管证书」+ 说明、右侧彩色状态（已信任绿色/未信任警告色/加载中「检查中…」）；沿用现有重新安装/重新生成确认框与 Tauri 命令，不改变后端行为。8 个语言文件补齐 `ca.cardTitle/httpsTitle/httpsDescription/installing/checking`；测试补充卡片标题/说明断言并改用 `waitFor` 等 CA 状态加载完成。复测：`pnpm typecheck` exit 0；`pnpm vitest run tests/components/CursorTakeoverBar.test.tsx` → **5 passed / 0 failed**。**未做**：真机视觉验收。
- **重启 Cursor（用户同意后）**：新增 `cursor_gateway::process` 跨平台进程检测与重启（Windows 先请求正常退出、超时后 `taskkill /F /T`，再按运行路径/默认目录拉起；macOS AppleScript→SIGTERM→SIGKILL→`open -a Cursor`；Linux `pkill -TERM/-9`→`cursor`），Tauri 命令 `cursor_gateway_cursor_running` / `cursor_gateway_restart_cursor`，诊断只记 `restart_cursor` 成功/失败事件；前端新增全局重启确认弹窗 `CursorRestartDialog`：接管开启/关闭、CA 安装、CA 重新生成成功后，仅在探测到 Cursor 正在运行时弹「立即重启 / 稍后手动重启」，用户确认后才调用重启；顶栏新增手动「重启 Cursor」按钮；补齐 8 语言 `cursorGateway.restart` 文案并把 `ca.regenerated` 改为不再重复提示手动重启。复测：`cargo +stable test --lib cursor_gateway -- --test-threads=8` → **115 passed / 0 failed / 1 ignored**（+2 process 单测）；`pnpm typecheck` exit 0；Cursor 前端 4 文件 **25 passed / 0 failed**（`CursorTakeoverBar.test.tsx` **10 passed**）。**未做**：真机点击确认后的真实 Cursor 进程重启验收（未在测试中结束用户进程）。

### 重启流程改回复用 CCS 统一桌面应用体系（2026-12-28）

- 按用户要求「看看 CCS 里其他应用的重启逻辑和界面提示」实现，删除上一提交的 Cursor 专用 `cursor_gateway::process` / `cursor_gateway_cursor_running` / `cursor_gateway_restart_cursor`、前端 `CursorRestartDialog` + `cursorRestartPromptStore` + `useRestartCursor`，不再维护第二套进程实现。
- 后端：`app_config.rs` 与 `src/config/appSpecs.ts` 将 Cursor 的 `desktop_app/desktopApp` 置为 `true`；`services/desktop_app/windows.rs` 新增 `find_cursor_executable`（卸载注册表 + `%LOCALAPPDATA%/Programs/cursor/Cursor.exe` 等默认目录），`find_target`/`is_current` 支持 Cursor（不走通用 `is_vscode_ide` 过滤，避免 VS Code 衍生产品被误排）；`unix.rs` 补齐 macOS `/Applications/Cursor.app`、`~/Applications/Cursor.app` 与 Linux 包路径/desktop entry/AppImage/命令识别。重启行为复用现有 `DesktopApps::restart`：Windows 先 `WM_CLOSE` 优雅关闭 5s 再 `TerminateProcess`，再隐藏启动；macOS `osascript quit`→SIGTERM→SIGKILL→`open`；Linux `/proc` 跟踪→SIGTERM→SIGKILL→启动。
- 前端：`useCursorGateway.ts` 中接管开启/关闭、强制停用、CA 安装、CA 重新生成成功后改为 `showDesktopRestartableToast`——仅在 Cursor 正在运行时在成功 toast 上追加「重启应用」action，点击后由全局 `DesktopAppRestartHost` 复用现有 `ConfirmDialog`（「重启 Cursor？」+ 不再提示复选框）二次确认，同意后才调用 `restart_desktop_app`；顶栏保留手动「重启 Cursor」按钮（同样走全局确认）。8 语言补齐 `cursorGateway.restart.manual/manualBusy`，删除旧弹窗 12 个 key；顺带补齐 6 个语言缺失的 `usage.detail.*` 与 `cursorGateway.account.*/gateway.conflicts` 翻译，使 locale parity 通过。
- 复测：`cargo +stable test --lib cursor_gateway` → **113 passed / 0 failed / 1 ignored**；`cargo +stable test --lib desktop_app` → **35 passed / 0 failed**；`cargo +stable test --lib app_config` → **9 passed / 0 failed**；`pnpm typecheck` exit 0；相关前端 7 文件 **102 passed / 0 failed**（含 `CursorTakeoverBar.test.tsx` 10 passed、`localeParity.test.ts` 全绿）。**未做**：真机在 Cursor 运行中点击确认后实际关闭并重开进程的完整验收（未在测试中结束用户进程）。
