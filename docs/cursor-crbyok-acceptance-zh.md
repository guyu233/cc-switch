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
