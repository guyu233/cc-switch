# Cursor 接入实现 · 对照 crbyok 源码验收记录

- 对照对象：`https://github.com/chuzhongyun/crbyok`（取证提交 `0da7d40617e3232a89cc639e5db53adacaf06717`，2026-12-26，clone 到本机临时目录只读检查）
- 被验收实现：本仓库分支 `添加cursor/grokbuild客户端`（基线 `505ce9569` / `fb6de9a77`，2026-12-28 收口提交见 git log）
- 日期：2026-12-27
- 说明：本记录只陈述源码级事实（精确到 crbyok 文件路径或本仓库文件），不把源码对齐当作真机通过。

## 1. 结论摘要

- **核心接管链路与 crbyok 对齐**：受管 Cursor 设置键、本地 CA + HTTPS MITM、GetServerConfig / IsConnected / 模型目录合并 / Statsig 门控 / BidiAppend→RunSSE 基本骨架一致。
- **⚠️ 2026-12-28 更正**：以下“对齐 / 代码就绪”结论已在 §9 撤回；实测接管链路存在 4 个根因（`account_intercept` 死代码从未接入分发链、`/auth/full_stripe_profile` 被透传导致 Free 模型锁定、`/agent/v1/run` WebSocket 未处理、客户端私有目录覆盖模型列表），修复前不得宣称可用。请先读 §9 与 [`cursor-takeover-root-cause-zh.md`](./cursor-takeover-root-cause-zh.md)。
- **有一处有意的策略差异（高风险）**：crbyok 开源版默认强制 HTTP/1.1（写 `cursor.general.disableHttp2: true`，`http2_config = 1`）；本实现按已批准方案默认保留 HTTP/2（不写 `disableHttp2`，`http2_config = 0`）。该差异只能在 Windows 真机确认。
- **相对 crbyok 完整实现，本实现属于第一阶段子集**：crbyok 还实现了 Cursor 工具调用 codec 与本地工具执行、checkpoint / 会话历史、TAB 补全、提交信息、知识库、官方模型显示范围、丰富模型元数据等；本实现只覆盖文本/图片流式对话、四类上游协议与用量记录（工具链在方案 §7.2 明确列为第二阶段）。
- **真机验收在本机未完成**：本机装有 Cursor 3.36.4，但 CC Switch 数据库里没有 Cursor 供应商与可用第三方 API Key，无法完成真实 Free 账号 + 自有模型对话；详见 §4。

## 2. 逐项对照表

| 主题 | crbyok 源码证据 | 本实现证据 | 判定 |
| --- | --- | --- | --- |
| 受管设置键 | `server/src/local_app/settings.rs:16-23`：6 个键（`http.proxy`、`http.proxyKerberosServicePrincipal`、`http.proxySupport`、`cursor.general.disableHttp2`、`http.experimental.systemCertificatesV2`、`cursorAgentHost.remoteInferenceRoute`） | `src-tauri/src/cursor_gateway/settings.rs`：前 5 个受管键，**不含** `cursor.general.disableHttp2`；`http.noProxy` 不碰 | 对齐（HTTP/2 策略不同，见下） |
| 托管写入值 | `settings.rs:44-56`：proxy/SDK 均写 `proxy_url`、`proxySupport="on"`、`disableHttp2=true`、`systemCertificatesV2=true`、`remoteInferenceRoute="always"` | `settings.rs` apply：`http.proxy`、`http.proxyKerberosServicePrincipal`、`http.proxySupport="on"`、`systemCertificatesV2=true`、`remoteInferenceRoute="always"` | 对齐（除 `disableHttp2`） |
| 设置写入/还原 | `settings.rs`：JSONC 保留注释的局部编辑 + 写前 journal（pending/applied/original_text/before） | `settings.rs`：journal v2（含 original_digest、`legacy_disable_http2`、conflicts）+ 三路比较选择性还原；冲突时保留用户值并报告 | 本实现更严格（三路比较/冲突强制恢复为方案要求） |
| GetServerConfig | `server/src/cursor/services/server_config.rs:10,36`：固定返回 `http2_config = HTTP2_CONFIG_FORCE_ALL_DISABLED(1)` | `server.rs:284-293`：返回 `http2_config = 0`（不下发禁用 HTTP/2） | **有意差异**；真机需确认默认 h2 经本地 MITM 是否可用 |
| 拦截路由范围 | `crates/cursor-wire/src/routes.rs:109-141`：31 条 AlwaysLocal（模型目录、ServerConfig、IsConnected、默认模型、Auth/Dashboard 查询、知识库、Statsig、提交信息、Stripe）+ 16 条 TAB 路由 | `server.rs:210-258`：IsConnected、两种 GetServerConfig、AvailableModels、两种 GetUsableModels、两种 GetDefaultModelForCli、GetDefaultModel、GetDefaultModelNudgeData、BootstrapStatsig、BidiAppend、RunSSE；其余走 `forward` 透传官方 | 子集对齐：登录/用量/市场等透传官方符合方案；提交信息/TAB/知识库仍走官方 |
| 模型目录合并 | `server/src/cursor/services/model_catalog.rs:273,302,413-432`：先请求上游官方目录，失败或非 2xx 时退回仅本地目录；成功则在同一 unary 帧后追加本地 addition | `server.rs:359-433`：`merge_with_upstream` + `merge_unary` 采用同样策略（上游失败时只返回本地） | 对齐 |
| 模型条目字段 | `model_catalog.rs:19-110,462-740`：AvailableModel 含 `supports_agent`、`supports_plan_mode`、`parameter_definitions`（推理强度等参数）、`variants`、`legacy_slugs`、`vendor_name`、`tooltip` 等；官方模型可由用户选择显示范围 | `server.rs:314-346`：name/default_on/supports_agent/degradation_status/tooltip/supports_thinking/supports_images/client_display_name/server_model_name/supports_plan_mode/inputbox_short_model_name；能力未知保持 None；无官方模型显示范围控制 | **部分对齐**：基础字段一致，缺高级参数/变体/官方模型显示范围 |
| 默认模型接口 | `model_catalog.rs:363-411`：本地构造 default model / nudge 响应 | `server.rs:435-491`：取本地目录第一个生效模型构造响应 | 对齐（简化） |
| IsConnected | `crates/cursor-wire/src/proto.rs:59-65`：始终返回已连接，避免慢请求被误判断网 | `server.rs:280-282`：返回空 `IsConnectedResponse` | 对齐 |
| Statsig 门控 | README + `server/src/cursor/services/...`：改写 statsig 让本地 agent host / 本地 loop 生效 | `server.rs:495+` `bootstrap_statsig`/`patch_statsig`：关闭 `agent_host_local_loop`、开启本地相关门控；单测 `statsig_overrides_disable_local_loop_and_keep_both_key_forms` | 对齐 |
| 工具调用 | `server/src/cursor/tools/**`（codec/request/response/render、edit/search/exec/interaction 派发、tool_call_result gate）完整实现 Cursor 本地工具协议 | `adapters.rs` 四协议适配器只解析文本/思考/用量/图片 part，不把上游 `tool_calls` 转成 Cursor 工具调用更新 | **未覆盖（第二阶段范围）**：带工具调用的 Agent 会话不可用 |
| 会话/checkpoint | `server/src/cursor/checkpoint/**`、`conversation/**`、`prompting/**`：会话历史编译、checkpoint 同步、压缩、错误本地化 | `run.rs`：从 `BidiAppend` 取 `conversation_history`（文本+图片）与当前用户消息构造上游请求；无 checkpoint/压缩 | 部分对齐：基础多轮上下文拼接有，长期会话恢复未验证 |
| 本地 CA / MITM | `server/src/local_app/`（含 `molten_relay.rs` 处理 remote 探针）+ 系统信任库安装 | `ca.rs`/`proxy.rs`：按主机签发叶子证书、hudsucker MITM、仅解密 `*.cursor.sh` 主机，其余透传；Windows 信任库往返单测通过 | 对齐（核心） |

## 3. 真机前发现并修复的测试污染

- 现象：运行 `cargo test --lib services::provider` 后，真实用户目录 `~/.cc-switch/cursor-gateway/catalog.json` 被写成测试夹具数据（Alpha/Beta、`api.example.com`）。
- 原因：`services::provider` 的 Cursor 分支测试调用 `cursor_direct::rebuild_catalog(db)`，其实现固定写入 `config::get_app_config_dir()`。
- 修复：`cursor_direct::rebuild_catalog` 在测试构建下只重建内存凭据表、不写真实磁盘；生产与显式 `rebuild_catalog_to(temp)` 行为不变。复测：`cursor_gateway` 54 passed，`services::provider` 292 passed，跑完后真实 `catalog.json` 不再被创建/覆盖。已删除被测试污染的旧快照（数据库里没有 Cursor 供应商，应用启动会按空目录重建）。

## 4. Windows 真机就绪检查与阻塞项（2026-12-27）

已确认的本机事实（只读检查）：

| 项 | 结果 |
| --- | --- |
| Cursor 安装 | 已安装，版本 `3.36.4`（`%LOCALAPPDATA%\Programs\cursor\Cursor.exe`） |
| Cursor 用户设置 | `%APPDATA%\Cursor\User\settings.json` 存在；当前仍带着早期原型写入的代理值（`http.proxy = http://127.0.0.1:38471` 等 5 个键，`cursor.general.disableHttp2 = false`），并留有旧版 `settings-journal.json` |
| CC Switch 数据 | `~/.cc-switch/cc-switch.db` 中 Cursor 供应商 **0 家**；无任何 Cursor 模型/API Key |
| 可用的第三方凭据 | 数据库中没有可复用的通用供应商 Key；环境变量中也没有第三方模型 API Key |

因此以下真机项**未执行、未通过**：

1. 真实 Free 账号在普通 IDE 与 Agents Window 双窗口使用自有模型（P0 最小可行性、P4 §7 的 6 项 × 2 窗口）。
2. 四种上游协议 × 两个窗口 8 组真实对话、流式、取消、重试、用量核对。
3. 六项高级能力真实模型验证（图片、多轮、推理强度、上下文窗口、最大输出 Token、缓存统计）。
4. 默认 HTTP/2 经本地 MITM 代理的客户端实际协议确认（crbyok 开源版直接强制 HTTP/1.1，说明这是需要真机实证的风险点）。
5. 首次启用、退出恢复、重启 Cursor、外部修改冲突、强制恢复的端到端 UI 流程。

要继续真机验收，需要用户提供/确认：

- 在 CC Switch 的 Cursor 页面里至少配置一家**可调用的第三方供应商与 API Key**（或提供一个仅用于验收的测试 Key），并说明其中一款可用于图片/推理强度等能力验证的模型；
- 确认当前 Cursor 登录的是 **Free 账号**；
- 确认允许我操作本机 Cursor（会改写/还原 `Cursor/User/settings.json` 的上述受管键并信任本地根证书）。

## 5. 账号状态层对照（2026-12-27 补记）

- **crbyok v2.0.7 存在、本仓库当前不存在**：`server/src/local_app/account.rs`（条件注入 `state.vscdb`）与 `server/src/cursor/services/account.rs`（响应层伪造 ultra/active）。本仓库 `src-tauri/src/cursor_gateway` 下 `stripe_profile`、`stripeMembership`、`state.vscdb`、`ItemTable`、`cursorAuth/`、`current_period_usage`、`usage_limit_status` 命中数均为 0。
- **完整事实、能力边界与工程约束**见 [`cursor-account-state-injection-zh.md`](./cursor-account-state-injection-zh.md)。
- **结论**：该能力是决策项 Q11，**已确认选项 B（完整实现）并纳入第一阶段施工**；须作为独立可回滚提交，满足专项文档第 8 节八项工程约束与第 9 节验收清单。

| 主题 | crbyok 源码证据 | 本实现证据 | 判定 |
| --- | --- | --- | --- |
| 账号状态本地写入 | `server/src/local_app/account.rs`：`state.vscdb` 的 7 个 `cursorAuth/*` 键；仅在 accessToken 缺失、空白或等于虚拟 token 时注入 | 无对应模块 | 待实现（Q11 选 B，纳入施工） |
| 虚拟 token | 确定性假 JWT，三段式，第三段为字面量 `cursor-local-user`，无签名，exp 2099 年 | 无 | 待实现（Q11 选 B） |
| 响应层 Ultra 伪装 | `server/src/cursor/services/account.rs` + `entitlement.rs`：仅对真实 Free 账号，按 token 哈希缓存 5 分钟，pro/ultra/business 透传 | 无拦截账号/用量/Stripe 接口的逻辑 | 待实现（Q11 选 B） |
| 关闭接管还原 | 上游不还原 `state.vscdb`（`stop_proxy` 只还原 settings 与中继文件） | 不适用 | 上游缺口，不可照搬 |

## 6. 对照 cursor-byok / crbyok 的复查（2026-12-27 补记）

> 注：以下是 2026-12-27 时点的复查快照；其中多数缺口已在 §7 与 §8（2026-12-28 收口）补齐，最终状态以 §8 为准。

- 参考对象补上 `leookun/cursor-byok`（commit `31e9f5c`，clone 到 `%TEMP%\cursor-byok` 只读核对），与 `crbyok`（`0da7d40617`）逐目录比对。
- **结论：本文 §1 的「核心接管链路对齐」只适用于最小文本/图片流式对话；计划第一阶段列出的完整 Agent 能力大部分尚未落地，不能算第一阶段完成。** 之前把策略模块/占位处理器当成已实现，表述过头。

### 已落地（有本仓库代码与单测）

| 项 | 证据 | 状态 |
| --- | --- | --- |
| 受管设置键/journal/三路还原/冲突保护/强制停用 | `settings.rs`、`takeover.rs`、`commands.rs` | 已落地并有单测 |
| 本地 CA + HTTPS MITM + 系统信任回调 | `ca.rs`、`proxy.rs` | 已落地（Windows 单测；真机待验） |
| 账号状态层（Q11 B：条件注入、journal 还原、响应层模拟） | `account.rs`、`account_response.rs` | 已落地（默认关闭、界面标注本地模拟） |
| 多供应商存储/无密钥目录/双层启用/别名冲突/旧原型迁移 | `catalog.rs`、`services/provider/cursor_direct.rs`、`migration.rs` | 已落地主体；模型高级参数表单未暴露 |
| 四协议适配器（OpenAI Chat/Responses、Anthropic、Gemini）文本/图片/思考/流式/用量/取消 | `adapters.rs`、`run.rs` | 文本流主链路已落地 |
| Cursor 主页原生供应商模板、弹窗表单、设置单卡片 | `App.tsx`、`CursorProviderForm.tsx`、`CursorGatewaySettingsSection.tsx` | 已落地 |
| 顶栏「接管 Cursor」按钮（与 Grok Build 模式栏同位） | `CursorTakeoverBar.tsx` | 已落地（2 个组件测试） |
| 请求日志元数据/统一用量/测试隔离 | `usage.rs`、`services/usage_stats.rs`、`RequestDetailPanel.tsx` | 已落地 |
| TAB 多节点失败转移与流式转发 | `runtime.rs::relay_tab` | 本轮补：保留鉴权头、5xx/401/403/404/429 换节点、流式回传 |
| Commit 原生 proto | `runtime.rs::handle_commit`、`proto.rs::WriteGitCommitMessage*` | 本轮修：解码 `WriteGitCommitMessageRequest`、并发排空帧提取文本、返回 `WriteGitCommitMessageResponse` proto |

### 仍缺失或仅占位（对照 cursor-byok / crbyok 源码）

| 计划项 | 参考实现 | 本仓库现状 | 判定 |
| --- | --- | --- | --- |
| Cursor 系统提示词/工具定义编译 | cursor-byok `server/src/cursor/compile/*`、`prompting/*`；crbyok `cursor/conversation/*`、`tools/codec/*` | `run.rs::build_messages` 只拼 `SYSTEM_PROMPT` + 历史文本/图片，完全忽略 Cursor 下发的 system prompt、工具 schema、rules、MCP 定义 | **未实现（核心缺口）** |
| 上游 tool_calls → Cursor 工具更新帧 | cursor-byok `tools/codec/*`、`tools/tool_call_dispatch/*`；crbyok `cursor/tools/tool_call_result/*` | 四协议适配器只解析文本/思考/用量/图片，不解析 tool_calls，也不发编辑/终端/搜索等工具调用更新 | **未实现（Agent 带工具不可用）** |
| 工具本地执行与结果回灌 | cursor-byok `run/tool_round.rs`、`cursor/tools/runtime.rs`；crbyok `tools/tool_call_dispatch/*` | 无编辑/终端/搜索执行器，只有 `session.rs` 里的内存工具注册表 | **未实现** |
| Checkpoint / 会话恢复 | cursor-byok `cursor/checkpoint/**`、`store/checkpoints.rs`；crbyok `cursor/checkpoint/**` | `session.rs` 只有内存摘要/检查点/压缩且未接 Cursor checkpoint proto；HTTP `checkpoint`/`mcp` 之前伪造空 proto 200，本轮改为官方透传并记录分类 | **未实现**（假成功已移除） |
| MCP 动态工具协议 | cursor-byok `tools/tool_call_result/mcp*.rs`；crbyok `cursor/tools/tool_call_result/mcp*.rs` | 无 MCP 状态机/结果拼装；工具注册表未被协议调用 | **未实现** |
| 长会话压缩/恢复/错误本地化 | cursor-byok `run/compaction.rs`、`cursor/conversation/*`；crbyok `cursor/conversation/**` | 仅 120 轮后内存切 checkpoint/压缩元数据，无真实上下文压缩与恢复链路 | **占位** |
| 远程 Agent relay / Molten Connect 帧 | crbyok `crbyok` Molten relay（SSH/WSL/Connect 帧、请求 ID、取消级联） | `runtime.rs::handle_molten` 仅 HTTP POST 转发，支持并发/超时，无 Connect 帧、请求 ID 关联、取消级联、重连退避接线 | **部分/占位** |
| 远程 Agent Host 请求 ID 关联/取消级联 | crbyok `server/src/api/cursor/proxy.rs` 等 | 无 | **未实现** |
| 官方模型高级字段（variants/参数定义/官方模型显示范围） | cursor-byok `cursor/services/model_catalog.rs`；crbyok 同路径 | `server.rs` 只输出基础字段，无 parameter_definitions/variants/legacy_slugs/官方模型显示范围 | **部分** |
| 模型行高级参数表单 | cursor-byok 模型设置页；crbyok `ProviderModelSettingsModal.tsx` | 原生 Cursor 表单当前只有 id/displayName/upstreamModel，未暴露上下文窗口/最大输出/推理强度/协议/Headers | **部分** |
| 供应商/单模型/批量测试 | cursor-byok 批量测试；crbyok 测试面板 | 有 `test_request`/部分页面按钮；不是计划要求的完整测试矩阵 | **部分** |
| TAB 健康探测/公共池鉴权与真机验证 | crbyok `services/tab.rs`、`api/cursor/proxy.rs` | 本轮补齐多节点失败转移与流式，但仍未做主动健康探测，公共节点需手工配置 | **部分** |
| Free 账号双窗口 8 组真机验证 | 计划 §7 | 本机无第三方 Key/Free 账号验收记录，全部未测 | **未验证** |

### 本轮修正的「假实现」

1. `handle_commit` 之前把原始 protobuf 字节按可打印字符拼成 prompt，并把 `drive_local_run` 发出的 Cursor 帧当提交信息返回 JSON；现已按原生 `WriteGitCommitMessageRequest/Response` 编解码，且并发消费帧避免通道满死锁。
2. `handle_local` 之前对任何路径含 checkpoint/mcp 的请求直接返回空 proto 200；现已删除该占位，改为官方透传并正确记录功能分类（真正的本地 checkpoint/MCP 仍未实现）。
3. `relay_tab` 之前只尝试一个节点、只转发 Content-Type、整包缓冲响应；现已保留请求鉴权头、按 crbyok 失败状态切换节点、流式回传响应体。

## 7. 2026-12-27 第二批补齐（工具循环与账号自动注入）

### 7.1 设置页与账号状态（对照 crbyok `server/src/local_app/{actor.rs,account.rs}`）

- 删除「设置 → 应用配置 → Cursor」里的「本地代理」行与「账号状态（本地模拟）」开关行，只保留 TAB / Commit / Molten / 自动更新 / 保存。
- 接管开启时由 `takeover.rs::enable()` 自动调用 `account::inject_if_missing`（经 `inject_account_for_takeover`）：`state.vscdb` 的 `cursorAuth/accessToken` 缺失/空白/等于本地 mock token 时注入本地账号；已有真实非空 token 时跳过、不覆盖。同时强制 `account::set_enabled(true)` 打开响应层账号/Ultra 模拟，注入或设置写入失败会回滚。
- 关闭接管/退出时仍保留 CCS 自己的 journal 还原与 `set_enabled(false)`（crbyok 上游不还原，CCS 不照搬该缺口）。隔离测试模式（无 `state_db_override`）跳过真实目录注入。

### 7.2 Cursor 提示词/上下文编译（部分对齐）

- `proto.rs` 扩展 `AgentRunRequest { conversation_state=1, mcp_tools=4, custom_system_prompt=8 }`、`UserMessageAction { request_context=2, prepend_user_messages=4 }`、`RequestContext { rules=2, env=4, file_contents=20 }`、`RequestContextEnv { workspace_paths=2, project_folder=11, process_working_directory=21 }`、`CursorRule`、`McpTools/McpToolDefinition`。
- `run.rs` 组装 system 提示词时纳入 `custom_system_prompt`、项目 `rules`（截断预算 24k 字符）、工作区根目录提示，并按序插入 `prepend_user_messages`。
- 未照搬 crbyok 的嵌入 prompt 资产与完整模式（agent/ask/plan/debug/multitask/subagent/compaction）；`file_contents`、MCP instructions/agent skills 尚未注入，工具策略仍为 CCS 自写简洁版本。许可证与 prompt 资产来源需另行确认。

### 7.3 工具调用与本地工具循环

- `adapters.rs`：
  - `AdapterRequest` 增加 `tools: &[ToolDefinition]`；四协议请求体均映射工具定义（OpenAI Chat `tools/tool_choice`、Responses `tools`、Anthropic `input_schema/tool_use/tool_result` 且合并连续 tool_result 到同一 user 消息、Gemini `functionDeclarations/functionCall/functionResponse`），并支持 assistant `tool_calls` 与 `role=tool` 历史回灌。
  - 四个 SSE 解析器分别累计流式工具调用并导出 `ToolCall`（Chat/Responses/Anthropic 增量拼接 JSON 参数，Gemini `functionCall`）。
  - 新增 `stream_tool_turn()`：边把文本/思考帧实时写给 Cursor，边收集完整文本、`tool_calls` 与用量。
- 新建 `tools.rs`：`read_file`、`write_file`、`edit_file`、`list_dir`、`grep` 五个工作区内文件工具；路径限定在工作区根目录内并解析符号链接防逃逸；嵌套新目录的写入会先校验最近存在祖先再创建。**不暴露 shell `run_command`**，避免无审批命令执行。
- `run.rs::drive_local_run` 改为最多 8 轮工具循环：上游返回 `tool_calls` → 在 Cursor 请求提供的工作区根目录内本地执行 → `ChatMessage::tool_result` 回灌 → 再次请求上游；无工作区根目录时不暴露工具；合并多轮用量后发 `thinking_completed/turn_ended/end_stream`。超过轮数或以工具请求收尾时报错结束帧，不假报成功。
- 局限（未实现，不能算完整对齐 CRBYOK）：没有向 Cursor 客户端发送原生 `ToolCallStarted/Completed` 工具卡片/审批帧；没有 MCP 工具执行、checkpoint/压缩恢复、shell/终端工具、编辑冲突 diff 审批；Free 账号双窗口真机与真实 Cursor Agent 工具链端到端尚未验证。

### 7.4 本轮验证

- 后端：`cargo test --lib cursor_gateway -- --test-threads=8` → **87 passed / 0 failed / 1 ignored**（新增工具执行、四协议工具请求/解析、提示词编译相关单测）。
- 前端：`pnpm typecheck` 通过；`vitest` Cursor 三组组件测试 **12 passed**（CursorProviderForm 3、CursorGatewayPage 7、CursorTakeoverBar 2）。

## 8. 2026-12-28 收口补齐（对照 crbyok / cursor-byok 源码）

### 8.1 原生 Cursor 工具帧与 checkpoint 状态帧

- `proto.rs` 按 CRBYOK `protocols/cursor/agent_v1.proto` 字段号补齐：`ToolCall`（Read/Edit/Ls/Grep/Mcp 变体）及各 args/result、`ToolCallStartedUpdate`/`ToolCallCompletedUpdate`、`InteractionUpdate` tag 2/3、`AgentServerMessage` tag 2/5；并核对 `ConversationStateStructure` 字段 tag 1/3/4/5/6/8/10/13/17/18 与 CRBYOK 完全一致。
- 新增 `tool_frames.rs`：本地文件工具输出转为 Cursor 原生结构化 ToolCall 开始/完成帧；MCP 工具使用原生 MCP 帧；含 2 个单测。
- `run.rs::drive_local_run` 在工具执行前后发原生帧；回合结束通过 `proto::encode_raw_checkpoint_frame` 回传原始 `ConversationStateStructure` bytes，避免缩小 proto 重编码丢失 Cursor 未建模字段。

### 8.2 MCP ExecServer 桥与长会话

- `proto.rs` 手写 `ProtoValue/ProtoStruct/ProtoList`（google.protobuf.Value）、`ExecServerMessage`（McpArgs）/`ExecClientMessage`（McpResult）/`ExecServerControlMessage`；`AgentClientMessage` 增加 ExecClientMessage tag 2。
- `server.rs::RunHub` 增加 followups 通道：`route_bidi` 将后续 BidiAppend 中的 ExecClientMessage 转给活跃本地会话；`run.rs::execute_mcp_tool` 发 ExecServerMessage 并等待客户端结果（180s 超时发 abort），把 success/error/rejected/permission_denied/not_found 转文本回灌模型。
- `run.rs::tool_definitions_for` 合并本地文件工具（仅工作区存在时）与 Cursor 下发的 MCP 工具（解析 input_schema_json）。
- 长会话：内存 `SessionStore` 记录真实最后一条用户文本与最终回复（截断），120 turns 自动 checkpoint + compact(40)；仍只在内存，不落盘/不写日志。

### 8.3 模型高级参数与官方目录高级字段

- `server.rs`：`AvailableModel` 增加 `parameter_definitions`（context 枚举 200k/356k/500k/800k/1m + 自定义、reasoning low/medium/high/xhigh/max、fast 布尔）、`variants`（context × effort(thinking 时) × fast 网格，含 display_name/default/legacy_slug/tooltip）、`legacy_slugs`、`model_picker_badges`、`context_token_limit`、`supports_max_mode/supports_non_max_mode`、`is_user_added`、`supports_sandboxing`、`vendor_name`、`named_model_section_index` 等。
- `RequestedModel.parameters`（id/value，tag 3）在 `route_bidi` 应用：`reasoning` → `ModelConfig.reasoning_effort`，`context` → `model.context_window`。
- `CursorProviderForm.tsx`：高级连接字段折叠（已有 protocol/fullUrl 时自动展开）；protocol 四选一、fullUrl 勾选；每模型“高级参数”折叠区（notes、reasoningEffort、contextWindow、maxOutputTokens、images/thinking/tools 三态）；保存时保留 raw 顶层与模型未知字段/entryId，默认 openai_chat/fullUrl=false 且原配置无对应字段时省略以保持旧 JSON 契约。
- 8 个语言资源补齐 `cursor.gateway.form.*`、批量测试与 TAB 探测文案（缺失 features 块的语种回退英文文案）。

### 8.4 单模型/批量测试与 TAB 主动健康探测

- 后端 `cursor_catalog_batch_test`：按供应商或全部 Cursor 供应商遍历启用模型，逐个调用 `run_test_for_target` 写 `DiagnosticRecord("model_test")`（不进生产用量），返回 total/passed/failed；单模型 `cursor_catalog_test_model` 改为复用同一 helper。
- `policy.rs`：内置公共 TAB 白名单 `PUBLIC_TAB_SERVICE_URLS`（3 个节点，对照 CRBYOK）；`TabRelay::public_pool` 仅接受内置白名单与用户节点交集；`TabState`（`cursor-gateway/tab-state.json`，只存健康状态）支持 sticky、失败计数、1s→60s 指数冷却、`order_nodes` 排序与探测写回。
- `runtime.rs::handle_tab/relay_tab` 接入 TabState 与白名单；`probe_tab_nodes` 探测 `/health`（3s 超时）；`spawn_tab_health_probe` 接管期间每 300s 主动探测 PublicPool 节点；新增 Tauri 命令 `cursor_tab_probe`，设置页 TAB 区域提供“探测公共节点”按钮与逐节点可达/延迟显示。
- 前端新增批量测试按钮（当前供应商/全部）与 `useBatchTestCursorModels`、`useProbeCursorTabNodes`。

### 8.5 Molten Connect 帧级 relay

- 新增 `molten.rs`（对照 CRBYOK `molten_relay.js` 的 Connect 帧处理，适配为 CCS 网关侧实现）：
  - Connect 帧增量解码/编码 `[flags:u8][len:u32 BE][payload]`，拒绝压缩帧/保留位/超长/截断；解析 end-stream JSON `error`。
  - 请求 ID 提取：`RunSSE/BidiStream/RunPoll` 取 BidiRequestId(1)；`BidiAppend` 取 BidiAppendRequest.request_id(2)→BidiRequestId(1)。
  - `MoltenCallRegistry`：RunSSE/BidiStream 为 owner、BidiAppend 等为 follower；owner 断开或同 ID 新 owner 建立时通过 watch 通道级联取消同 ID 在途流，并拒绝后续 follower（499 `molten_canceled`）。
- `runtime.rs::handle_molten`：远端配置时校验请求 Connect 帧（400 `molten_bad_frame`），按帧流式转发上游 Connect 响应（跨 chunk 拼帧并转发完整帧、检测 end-stream error）、一元响应限时读完；支持并发上限/白名单（沿用 MoltenRelay）、响应头超时、最多 3 次连接/429/5xx 重连退避、客户端断流即取消上游并记最终状态；默认不透传 authorization/cookie/host；日志仍走统一 usage 表。
- **适配说明**：CCS 不修改 Molten 本地引擎包，因此没有 CRBYOK 的 `engine.cjs` 补丁安装/还原步骤；`MoltenRelay::verify_patch` 保留给远端版本握手语义，关闭接管无需还原引擎文件。失败时返回结构化错误，不会悄悄回退远端直连。

### 8.6 本轮验证

- 后端：`cargo test --lib cursor_gateway -- --test-threads=8` → **99 passed / 0 failed / 1 ignored**（新增 molten 协议/取消级联/帧流式 relay/TAB 状态与白名单/目录高级参数等单测）。
- 前端：`pnpm typecheck` 通过；`vitest` Cursor 三组组件测试 **14 passed**（CursorProviderForm 5、CursorGatewayPage 7、CursorTakeoverBar 2），包含高级参数/未知字段保留/protocol+fullUrl 用例。

### 8.7 真机验收项（本轮无代码待办）

1. Windows 真实 Free 账号 + 第三方供应商 Key，在普通 IDE 与 Agents Window 双窗口完成四协议 8 组对话（流式/取消/重试/用量）。
2. 六项高级能力真机验证：图片输入、多轮、推理强度、上下文窗口、最大输出 Token、缓存统计。
3. 模型高级参数表单在真实 Cursor 中的参数切换效果（context/reasoning/fast 变体与 RequestedModel 回传）。
4. 原生 Cursor 工具卡片（本地文件工具 + MCP ExecServer 桥）与原始 checkpoint 帧在多轮/长会话中的真实客户端表现。
5. 默认 HTTP/2 经本地 MITM、首次启用/退出恢复/重启 Cursor/外部修改冲突/强制恢复端到端 UI 流程。
6. TAB 公共节点探测与失败转移、Molten 远端 Agent Host relay 的真实环境验证（需要可用的公共/自定义 TAB 与远端 Agent Host 配置）。

### 8.8 有意安全边界（非待办缺口）

- 不提供无审批的 shell/终端执行工具：本地工具只开放工作区内 5 个文件工具；MCP 工具经 Cursor 客户端 ExecServer 通道由客户端执行与审批。
- 不照搬 CRBYOK 的内嵌 prompt 资产/许可证受限内容；系统提示词由 CCS 自写并编译 custom_system_prompt + 项目 rules + 工作区信息。
- 不将对话/checkpoint/工具正文/原始请求响应体落盘；仅存内存会话与统一用量元数据。

### 8.9 2026-12-28 供应商添加表单对齐 CCS 模板

- 新增 `src/config/cursorProviderPresets.ts`：以 Pi/OpenCode 预设目录为底映射出 106 个 Cursor 预设（厂商、分类、图标、API Key 链接、四协议、模型窗口/推理/图片元数据），并补充 OpenAI API、Anthropic API、Google Gemini 三个官方接口预设。
- `CursorProviderForm` 重写为与 OpenCode / Pi / Hermes / DSH 同层的 CCS 表单：
  - 第 1 层：`ProviderPresetSelector` 两步选择器（搜索 + 分类 + 两列预设），选中后在表单顶部保留预设条，可随时「更换」；
  - 第 2 层：`BasicFormFields` 基础信息；
  - 第 3 层：协议 `Select` → `ApiKeySection`（含获取 Key 链接/推广位）→ `EndpointField` Base URL；
  - 第 4 层：模型列表（拉取模型/添加模型、折叠箭头行、`FetchedModelPicker` + 行内 `ModelDropdown`、`TokenLimitInput`、能力三态选择）；
  - 第 5 层：`Collapsible` 高级选项（完整接口地址开关）；
  - 第 6 层：底部可编辑、带 JSON 校验的配置编辑器；非法 JSON 时禁用结构化字段并拦截保存，保留未知字段与模型原始字段。
- 移除旧 `advancedConnection` 折叠及原始 i18n key；修复界面显示 `cursor.gateway.form.advancedConnection` 的问题。
- 新增 `CursorAddProviderDialog.test.tsx`，验证新增 Cursor 供应商先出现共享预设选择器，选中 OpenAI API 后进入带预设条的表单并提交；`CursorProviderForm.test.tsx` 扩展为 7 个用例。前端 `pnpm typecheck` 通过，Cursor 四组组件测试 **17 passed**。

## 9. 2026-12-28 真机取证后的更正（撤回“代码就绪”结论）

- 现象：在 Windows 上点击「接管 Cursor」后，Cursor 仍显示真实 Free 账号、模型选择器仍锁定、CCS 配置的本地模型不出现在可选列表、无常驻本地对话记录；用户质疑 Q11 响应层和接管实际未生效。
- 复查结论：**§1/§8 中“核心接管链路与 crbyok 对齐 / 代码就绪”的表述不成立**。实测定位到 4 个根因：
  1. `server.rs::forward()` / `account_intercept` 无任何路由或函数引用（死代码）；`router()` fallback → `runtime::dispatch` → `forward_response` 绕过了账号响应层，Q11(B) 的 Ultra 模拟、Stripe 档案、Free 权益缓存与 7 个账号/用量 RPC 全部不可达。
  2. Cursor 3.36.4 在 Free 用户打开模型选择器时调用 `refreshMembership() → fetchFullStripeProfile(/auth/full_stripe_profile) → storeMembershipType(响应.membershipType)`；该请求被原样透传官方 `free`，使选择器进入 `confirmed-free / locked_picker`（`Upgrade to unlock more models`）。
  3. 客户端新版 Agent 使用 WebSocket `GET /agent/v1/run`（`rpc:"agent-run"`、`featureGate:"nal_websocket_client"`）；本机代理日志 66 次升级后出现 68 条 `Failed to handle WebSocket error=HTTP error: 404 Not Found`，`BidiAppend`/`RunSSE` 为 0；网关无此路由且 `axum 0.7` 未启用 `ws` feature。
  4. 客户端 `computeAvailableDefaultModels()` 优先使用 `privateInferenceCatalog` / `llmGatewayHelperCatalog`，可完全绕过 `AvailableModels` 的本地合并；模型目录字段号（`model_names=1`、`models=2`）本身已对齐。
- 补充事实：CA 根证书已在当前用户 Root 信任库（`CC Switch Cursor Takeover CA`，到期 2036-12-24），`CursorGatewayPage` 顶栏在未信任时显示安装按钮、诊断抽屉也有安装/移除/复制入口，**CA 不是缺失项**；`takeover.rs::start_runtime()` 构造 `AppState::new` 后未 `.with_db(...)`，若 `state.db=None` 将导致 Cursor 请求日志不落 `proxy_request_logs`（待施工确认）。
- 处理：本轮按用户要求**只做根因分析与文档修订，不修改代码**。详细证据、修复项 F1–F6 与验收门禁见 [`cursor-takeover-root-cause-zh.md`](./cursor-takeover-root-cause-zh.md) 及方案 §9.13、§9.11 提示词；自动验证基线仍为 `cargo +stable test --lib cursor_gateway` 99 passed / 0 failed / 1 ignored、`pnpm typecheck` 通过（基线不代表功能生效）。

