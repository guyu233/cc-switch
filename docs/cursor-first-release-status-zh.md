# Cursor 接入第一阶段发布状态与验收记录

- 记录日期：2026-12-27
- 分支：`添加cursor/grokbuild客户端`
- 基线提交：`8bd49eb59`（v4.0.63）
- 方案来源：`docs/cursor-integration-plan-zh.md`

## 1. 结论

- **代码侧（P0–P3）已完成**：安全基线与恢复冲突、版本化供应商/模型目录与迁移、双栏管理页面、四类上游协议适配与用量落库，均已通过下方自动化检查。
- **P4 的 Windows 真机验收尚未执行**：需要真实 Free 账号在真实 Cursor 客户端（普通 IDE 与 Agents Window）中手工操作，本记录不伪造任何真机通过结果。按方案 §8.10 完成定义，第一阶段**尚不具备发布条件**，当前状态为「代码就绪，等待 Windows 真机验收」。
- **macOS / Linux 首发状态：默认兼容，待用户反馈验证**。Cursor 页面在非 Windows 平台会显示该提示（`cursorGateway.platformNote`）。

## 2. 自动化验证记录

运行环境：Windows 本机（2026-12-27），Rust `stable` 工具链，pnpm workspace。

| 检查 | 命令 | 结果 |
| --- | --- | --- |
| Cursor 网关 Rust 单元测试 | `cargo test --lib cursor_gateway -- --test-threads=8` | **54 passed / 0 failed / 1 ignored**，连续多轮稳定 |
| Windows 本地 CA 信任往返 | `cargo test --lib cursor_gateway::ca::tests::platform_trust_roundtrip -- --ignored` | **通过**：在系统信任库中临时信任测试根证书并移除（2026-12-27 在 Windows 测试机显式运行） |
| 共享供应商服务 Rust 测试 | `cargo test --lib services::provider -- --test-threads=4` | **292 passed / 0 failed** |
| Rust 编译检查 | `cargo check` | 通过，无警告 |
| 前端类型检查 | `pnpm typecheck` | 通过 |
| Cursor 页面组件测试 | `pnpm exec vitest run tests/components/CursorGatewayPage.test.tsx` | **7 passed** |
| 关联前端测试（9 个文件，277 用例） | `pnpm exec vitest run tests/integration/App.test.tsx tests/components/UsageDashboard.test.tsx tests/components/AppsPage.test.tsx tests/components/CursorProviderForm.test.tsx tests/components/JsonEditor.test.tsx tests/components/SessionManagerPage.test.tsx tests/components/SettingsDialog.test.tsx tests/hooks/useDirectorySettings.test.tsx tests/components/UsageTrendChart.test.ts` | 274 passed，3 failed（均在 `tests/integration/App.test.tsx`，见下） |

说明：

- 默认被忽略的 1 个测试是 `cursor_gateway::ca::tests::platform_trust_roundtrip`（会修改操作系统信任库）；本次已在 Windows 测试机上显式加 `--ignored` 运行并通过，测试结束后会把临时测试证书从信任库移除。
- 测试机环境（只读观察，未进行真机验收）：已安装 Cursor `3.36.4`；`%APPDATA%\Cursor\User\settings.json` 存在。账号权益、窗口行为与模型调用均未在本机验证。
- `tests/integration/App.test.tsx` 的 3 个失败与 Cursor 改动无关，属分支已有的测试债：
  - `covers basic provider flows via real hooks`、`opens the shared add-provider dialog from Qoder's standard header`：在干净 `HEAD`（`8bd49eb59`）的临时 worktree 上用同一命令运行也是 **2 failed / 28 passed**。
  - `keeps the unsaved guard when re-clicking the current page`：在基线 `HEAD` 单独运行同一用例同样 10 秒超时（顺序/计时敏感的不稳定用例），并非本次引入。
- 本次没有运行 Windows 发布包（安装器）构建与签名验证。

## 3. 已实现内容（P0–P3）

### P0 安全基线与恢复冲突

- 受管键收敛为 5 个：`http.proxy`、`http.proxyKerberosServicePrincipal`、`http.proxySupport`、`http.experimental.systemCertificatesV2`、`cursorAgentHost.remoteInferenceRoute`；**不再写入 `cursor.general.disableHttp2`**，默认保留 HTTP/2，也不覆盖用户已选的 HTTP/1.1 偏好。
- 写入前记录 journal v2（受管值原文摘要、旧原型强制 HTTP/2 标记、冲突键），恢复时三路比较：仅还原仍由本应用托管且未被外部修改的键；检测到冲突时保留用户当前值、上报冲突键且**不停止本地服务**，提供「重试恢复」与需用户显式触发的「强制恢复直连」。
- 生命周期 8 态：`not_installed`、`installed`、`config_only`、`providers_configured`、`takeover_enabled`、`runtime_error`、`pending_restore`、`restored`；「仅有配置文件」不再被误判为已接入。
- 应用退出时执行受控关停与还原；启动时执行启动自检；支持自检、导出脱敏报告。
- 脱敏诊断日志 `cursor-gateway/diagnostics.jsonl`（上限 500 条，不含密钥、完整对话与图片）。
- 服务端不再下发禁用 HTTP/2 的客户端配置；代理转发时把客户端 ↔ 网关的实际连接协议写入 `x-ccswitch-client-protocol` 头（`h2` / `http/1.1`），供诊断记录实际客户端协议。

### P1 供应商与模型数据契约

- 供应商行 `settingsConfig` 升级为版本化 v2（`schemaVersion: 2`，兼容读取 v1）：稳定供应商 ID、预设来源、协议（`openai_chat` / `openai_responses` / `anthropic_messages` / `gemini_native`）、Base URL、完整 URL 选项、启用状态、发现时间与最后同步状态。
- 模型条目带稳定 `entryId`、上游模型 ID、显示名、备注、排序、发现状态、勾选状态、上下文窗口、最大输出 Token、推理强度与能力覆盖；**未知能力保持 `None`，不伪装成支持**。
- API Key 只保存在供应商行与内存凭据表中；目录快照 `<data_dir>/cursor-gateway/catalog.json` 不含任何密钥。
- 跨供应商同名模型自动消歧（`alias ~ providerName ~ shortTag`），冲突按条列出，不覆盖已有记录；取消勾选不删除记录；新增第一家供应商不再自动切换当前供应商。
- 旧原型迁移：`preview`（只读扫描、差异与孤儿登记）→ `apply(confirm)`（写回滚点 `cursor-gateway/migration-rollback.json`，0600）→ 校验；幂等，支持 `rollback`；绝不因为迁移自动启用接管；缺失当前指针时不替用户勾选任何模型。
- 所有变更（新增 / 编辑 / 删除 / 启停 / 启动同步）统一走 `rebuild_catalog` 重建目录快照与内存凭据表。

### P2 双栏管理界面

- Cursor 改为单页：「直连 / 接管」是**视图切换**，浏览、保存、取消都不会写客户端设置；只有「预览已选 → 启用接管」或「恢复直连」才写 Cursor 的 `settings.json`。
- 左列供应商（添加、编辑连接、启用/停用、删除、测试、异常状态），右列模型目录（全部 / 已选、搜索、刷新候选、手动添加、勾选、单项测试、高级设置）。
- 「预览已选」弹窗展示将发布的供应商、模型、协议、地址模式、被排除项及原因、重启提示；诊断抽屉展示实际状态、生命周期、CA、网络偏好、客户端 / 上游实际协议、冲突键与脱敏记录。
- 旧原型数据迁移弹窗（差异预览 → 确认 → 回滚），冲突横幅与强制恢复入口，非 Windows 平台显示「默认兼容，待用户反馈验证」提示。
- 8 个语种（zh / zh-TW / en / ja / ko / de / ru / tr）的 `cursorGateway` 文案补齐。

### P3 共享执行、四类协议与计量

- 四类协议适配器：OpenAI Chat Completions、OpenAI Responses、Anthropic Messages、Gemini 原生 API，各自实现请求体构造、SSE 事件解析、错误映射、取消与用量字段（含缓存读写）；支持多模态图片输入。
- 路由只接受已启用且已选中的模型；模型被停用、删除或来源失效时明确报错，不自动切换到其他模型。
- 真实客户端请求写入统一 `proxy_request_logs`：`app_type = "cursor"`、`provider_id` 为 Cursor 供应商行 ID、`request_model` 为客户端别名（稳定模型 ID）、`model` 为真实上游型号；未配置价格时 `pricing_model` 为空且成本为 0，不伪造成免费。
- 测试请求只写入诊断记录，不写入生产用量与日汇总。

## 4. Windows 真机验收清单（待执行）

> 所有条目当前均为「未测」。验收时请注明平台、Cursor 版本、模型目录版本与测试时间；每项还需填写证据（第三方调用记录或诊断记录、用量明细）。

### 4.1 账号、协议与基础对话（普通 IDE 与 Agents Window 分别验证）

| 检查 | 普通 IDE | Agents Window | 通过依据 |
| --- | --- | --- | --- |
| Free 账号与自有模型 | 未测 | 未测 | 官方账户信息确认账号权益；各窗口实际选用自有模型，并把该轮回复与第三方供应商调用记录或用量对应 |
| 默认 HTTP/2 | 未测 | 未测 | 不修改网络兼容选项，诊断记录中客户端协议可确认为 `h2`；显示 `unknown` 不算通过 |
| 基础对话 | 未测 | 未测 | 在该窗口新建对话，选中已配置模型，收到完整流式回复并核对供应商来源 |
| 取消与重试 | 未测 | 未测 | 取消一轮回复后能重新发起对话，不重复计量 |
| 调用记录与用量 | 未测 | 未测 | 实际调用对应到正确的明细与用量；连通性测试不混入生产用量 |
| 恢复直连 | 未测 | 未测 | 关闭接管后确认两个窗口恢复原有连接，且保留用户网络偏好 |

### 4.2 四种上游协议 × 两个窗口（8 组必测）

| 上游协议 | 普通 IDE | Agents Window |
| --- | --- | --- |
| OpenAI Chat Completions | 未测 | 未测 |
| OpenAI Responses | 未测 | 未测 |
| Anthropic Messages | 未测 | 未测 |
| Gemini 原生 API | 未测 | 未测 |

每格需在真实 Free 账号、默认 HTTP/2 下完成自有模型的对话、流式回复、取消与用量核对。

### 4.3 高级能力最低覆盖率（六项能力各至少一款有明确支持证据的模型，并在两个窗口各验证一次）

| 能力 | 普通 IDE | Agents Window | 备注 |
| --- | --- | --- | --- |
| 图片输入 | 未测 | 未测 | 用不含隐私的测试图，不能静默丢弃图片 |
| 多轮对话 | 未测 | 未测 | 同一会话追问能引用前文，新会话不混入上一会话 |
| 推理强度 | 未测 | 未测 | 选项与模型档位一致，用接口或诊断确认生效 |
| 上下文窗口 | 未测 | 未测 | 按模型上限校验，超限明确提示 |
| 最大输出 Token | 未测 | 未测 | 验证上限被执行，并区分触及上限与正常结束 |
| 缓存统计 | 未测 | 未测 | 对照上游读写用量，区分零命中与未报告 |

没有可验证支持模型的能力记「未覆盖」，不能用「不适用」替代支持模型的验证。

### 4.4 恢复与鲁棒性检查

- 分别关闭接管、重启 Cursor、模拟外部修改受管字段后再次启用 / 退出：确认用户改动不被覆盖、原有网络偏好保留、日志与状态不混乱。当前：未测。
- 写保护、端口变化、崩溃 / 关机后的恢复：当前未测。
- 其他已开启路由的应用在 Cursor 接管开启 / 关闭后继续正常工作：当前未测。

## 5. 已知限制与风险

1. **真实 Cursor 客户端未验证**：默认 HTTP/2、客户端实际连接协议、Agents Window 行为均无真机证据；诊断中的客户端协议来自代理连接观察，上游 HTTP/2 不能代替客户端证据。
2. **四类协议仅有无真实上游的单测与模拟上游测试**（请求体、SSE 解析、错误映射、取消、图片 part），未对真实供应商逐家联调。
3. **高级能力未真实验证**：图片输入、多轮对话、推理强度、上下文窗口、最大输出 Token、缓存统计只有代码路径与单测级覆盖。
4. **macOS / Linux 无真机验收记录**：按「默认兼容，待用户反馈验证」发布，不宣称已通过。
5. **CA 信任往返测试默认忽略**：需要显式运行 `cargo test --lib cursor_gateway::ca::tests::platform_trust_roundtrip -- --ignored`（会改动操作系统信任库）；本次已在 Windows 测试机显式运行并通过，但未验证所有平台。
6. **未构建 Windows 安装包**，未验证安装 / 升级 / 卸载路径与发布反馈入口。
7. **分支已有前端测试债**：`tests/integration/App.test.tsx` 的 3 个失败与本次改动无关（见 §2），未在本次修复。
8. **提交未按 P0–P4 拆分**：方案 §8.9 建议的 6 个分段提交无法落地——原有未提交的 Cursor 原型与本次重写文件交织在同一批文件中，拆开会得到无法独立编译的提交。本次以整体实现提交 + 文档提交交付，回滚以整体 `git revert` 为单位。

## 6. 提交与回滚

- 代码提交：覆盖 P0–P3 实现、Cursor 原型基线、前端页面与 8 语种文案、组件测试。
- 文档提交：本发布状态记录与方案文档 `docs/cursor-integration-plan-zh.md`。
- 回滚方式：
  - 代码：`git revert` 对应提交（整体回滚，见 §5 第 8 条）。
  - 数据：迁移弹窗内「回滚迁移」，回滚点 `<data_dir>/cursor-gateway/migration-rollback.json`（0600）；回滚不会自动重新启用接管。
  - 客户端：正常「恢复直连」只还原未被外部修改的托管键；有冲突时默认保留用户值，需用户显式「强制恢复直连」。

## 7. 下一步（人工验收顺序）

1. 在 Windows 上运行当前分支（构建/启动应用），打开 Cursor 页面，确认「直连」视图能正确显示未安装 / 已安装 / 仅有配置文件 / 已配置供应商等状态。
2. 在「接管」视图添加四家供应商各一个可用模型（填好 API Key），刷新候选或手动添加模型并保存；确认浏览、保存、取消不改变 Cursor 当前连接。
3. 点击「预览已选」核对将发布的模型与排除原因，确认后「启用接管」，重启 Cursor。
4. 在普通 IDE 与 Agents Window 分别完成 §4.2 的 8 组组合，记录诊断抽屉中的客户端 / 上游协议与用量页明细，确认测试请求不进入生产用量。
5. 执行 §4.4 的恢复与冲突检查：关闭接管并重启 Cursor，确认恢复直连与网络偏好；外部修改受管键后再恢复，确认冲突提示与「强制恢复直连」。
6. 将结果填入 §4 各表，并把本文件 §1 结论更新为「具备发布条件」——只有全部硬性项通过后才能修改。