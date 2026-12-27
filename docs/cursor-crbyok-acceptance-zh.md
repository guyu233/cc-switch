# Cursor 接入实现 · 对照 crbyok 源码验收记录

- 对照对象：`https://github.com/chuzhongyun/crbyok`（取证提交 `0da7d40617e3232a89cc639e5db53adacaf06717`，2026-12-26，clone 到本机临时目录只读检查）
- 被验收实现：本仓库分支 `添加cursor/grokbuild客户端`，实现提交 `505ce9569`
- 日期：2026-12-27
- 说明：本记录只陈述源码级事实（精确到 crbyok 文件路径或本仓库文件），不把源码对齐当作真机通过。

## 1. 结论摘要

- **核心接管链路与 crbyok 对齐**：受管 Cursor 设置键、本地 CA + HTTPS MITM、GetServerConfig / IsConnected / 模型目录合并 / Statsig 门控 / BidiAppend→RunSSE 基本骨架一致。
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
