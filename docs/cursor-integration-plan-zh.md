# Cursor 接入 CC Switch：从单供应商原型改为多供应商模型目录

**设计草案 · 2026-12-27**　基线：`添加cursor/grokbuild客户端`，`8bd49eb5993e`（v4.0.63）及当前工作区的未提交原型。本文是静态审阅和实施建议，不是已实现功能或真机验收报告。

> 施工状态（2026-12-28 更新）：**此前“代码就绪”结论已撤回**。真机取证发现接管链路存在 4 个根因（摘要：`account_intercept` 从未接入分发链、Free 审计依赖的 `/auth/full_stripe_profile` 实际被原样透传、Cursor 3.36.4 使用未处理的 `/agent/v1/run` WebSocket 传输、模型可见性受客户端 private inference/LLM Gateway 目录覆盖），详见 [`cursor-takeover-root-cause-zh.md`](./cursor-takeover-root-cause-zh.md)。在 §9.13 的 F1–F4 完成并满足 §9.13 验收门禁前，不得宣称接管可用；功能实现台账见 [`cursor-crbyok-acceptance-zh.md`](./cursor-crbyok-acceptance-zh.md) §8（仅作实现对照，不代表链路生效）。

## 1. 这次改什么

保留 Cursor 独立应用、CC Switch 供应商卡片、预设和模型获取、固定本地路由、用量统计及三平台首发目标。**不提供直连/路由切换，Cursor 页面始终表示本地路由状态。Windows 是第二阶段的硬性真机验收平台；macOS/Linux 按默认兼容目标发布，后续通过用户反馈补充验证记录。** 用户可以同时启用多家供应商和多个模型；不默认开启故障转移。

例如，A 和 B 都提供同一个上游型号，A 还提供另一款模型。用户只勾 A 的第一款及 B 的同名款。目录应有两条，分别带来源；修改 A 的显示名不影响 B。移除 A 后，引用 A 的旧选择要明确提示不可用，不能悄悄交给 B 计费。

### 第一阶段验收：B 加强版（范围已确认）

- **首要条件（Q4 前置问题，已确认 A）**：账号必须保持真实的 Cursor Free 套餐，无需付费升级或试用权益，就能在普通 IDE 和独立 Agents Window 中通过受支持的方式选择并使用自有 API Key 对应的第三方模型。任一窗口未满足，整个 Cursor 集成不算成功。
- **应用与页面**：独立的 Cursor 桌面应用；完全沿用 CC Switch 的 AppPageHeader、ProviderList、ProviderCard、Add/EditProviderDialog 和 CursorProviderForm。供应商独立添加，不导入、共享或联动其他应用的供应商记录与凭据。卡片显示模型摘要，完整模型管理在供应商表单内完成。
- **配置与执行**：模型发现、手填、多家同时选用、供应商/模型双层启用、模型行高级参数、供应商/单模型/批量测试、固定本地路由、CA/MITM、四类上游协议、TAB、Commit、Agents Window、远程 Agent relay、完整 Agent 工具链、checkpoint、长会话、诊断、恢复、统一调用记录与基础 Token 统计。
- **中间成果与验收**：目录预览、连通性测试、模拟请求、界面套餐标签和付费账号结果均不能替代 Free 双窗口真实对话、模型来源与用量核对、退出恢复。
- **网络体验**：参照 CR BYOK 2.0.9-beta.3。Cursor 保持默认 HTTP/2 即可完成验证，不要求切到 HTTP/1.1，也不代改网络偏好。已有手动禁用 HTTP/2 的设置仍然有效。
- **双窗口**：普通 IDE 和独立 Agents Window 均纳入第一阶段实现，第二阶段分别验证；本机与远程 Agent Host 分开记录，结果不互相替代。
- **上游与高级能力（Q4 已确认 C）**：四种上游协议在两个窗口逐一实测，共 8 组必测。图片输入、多轮对话、推理强度、上下文窗口、最大输出 Token、缓存统计按模型实际支持情况验收，见第 7 节。
- **阶段规则**：第一阶段完成全部功能实现；第二阶段只做真实可用性验证，不把功能开发推迟到第二阶段。Windows 在第二阶段完成硬性真机验收；macOS/Linux 按默认兼容目标发布，状态为“默认兼容，待用户反馈验证”。**账号状态注入（Q11）已确认选项 B（完整实现），纳入第一阶段施工范围；能力默认关闭、需用户显式开启、可完整还原，事实与约束见 [`cursor-account-state-injection-zh.md`](./cursor-account-state-injection-zh.md)。**

## 2. 参考项目：证据边界

- [CR BYOK v2.0.9-beta.3 发布说明](https://github.com/chuzhongyun/crbyok/releases/tag/v2.0.9-beta.3)明确说：本次只发布二进制，GitHub 源码归档是 v2.0.7 快照加后续许可、文档和图片更新。标签指向 `0da7d40617`，[桌面包版本](https://github.com/chuzhongyun/crbyok/blob/v2.0.9-beta.3/apps/desktop/src-tauri/tauri.conf.json#L1-L5)也仍为 2.0.7。不能把标签号当成实现版本。
- 测试版发布说明明确普通 IDE 和 Agents Window 中的 Agent 支持 HTTP/2 双向流，默认优先 HTTP/2，尊重客户端禁用设置，可选 HTTP/1.1，并能查看实际协议。它也提到官方模型四种显示范围、长会话与切换修复。Linux 此版无安装包。这些是发布方描述，不代表本项目已实现，亦不能据此断言所有 2.0.7 环境都必须降级。
- [项目说明](https://github.com/chuzhongyun/crbyok/blob/v2.0.9-beta.3/README-CN.md#L45-L57)把桌面端、Cursor CLI、Grok CLI 分开。CC Switch 保留 `cursor` 与 `grokbuild` 两条应用记录；桌面品牌名是展示信息，不是合并 CLI 配置的理由。
- [当前许可](https://github.com/chuzhongyun/crbyok/blob/v2.0.9-beta.3/LICENSE#L368-L376)要求分发构成衍生版本的整体沿用其许可；另有组织使用、商业复用和分发限制。[上游声明](https://github.com/chuzhongyun/crbyok/blob/v2.0.9-beta.3/NOTICE)保留了原始项目的 MIT 条款，并不意味着后续新增代码都是 MIT。CC Switch 本分支为 MIT，故只写行为需求和独立测试，独立实现，不复制受限代码、图标、文案，不捆绑发行包。若改用历史素材，逐文件核实来源和当时许可。
- [桌面端 BYOK 帮助](https://docs.grok.com/build/agents-window/help/models-and-usage/api-keys)及[模型可用性说明](https://docs.grok.com/build/agents-window/help/models-and-usage/available-models)本次仅能核对公开索引摘要，正文访问受限。不能据此确认某个套餐、版本、远端窗口或本机地址可用。开发前须用实际目标版本核对官方支持的配置方式、调用发生在哪一端、账户权限、数据路径与撤销方法。
- **账号状态写入是两条互不重叠的路径，不能用一句话概括**：`server/src/local_app/account.rs` 写 Cursor 本地 SQLite（`Cursor/User/globalStorage/state.vscdb` 的 `cursorAuth/*` 七个键，条件注入，真实 token 时完全不覆盖）；`server/src/cursor/services/account.rs` 不写库，只在本地 MITM 代理上对 `GetEmail`/`GetMe`/`GetUserProfile`/`GetCurrentPeriodUsage`/`GetUsageLimitStatusAndActiveGrants`/`auth/stripe_profile` 等接口返回伪造的 `ultra`/`active` 响应。逐项行号与判定条件见 [`cursor-account-state-injection-zh.md`](./cursor-account-state-injection-zh.md) 第 2–4 节。
- **对真实 Free 账号的 Ultra 伪装只发生在响应层**：`server/src/cursor/services/entitlement.rs` 按 token 的 SHA-256 缓存「已确认为 free」的事实（TTL 5 分钟，明确排除虚拟 token），命中后丢弃官方 free 响应并改返回本地 `ultra` 档案；`pro`/`ultra`/`business` 等非 free 账号原样透传并清缓存。数据库与官方账号记录都不变。
- **该机制不修改官方额度**：`server/src/api/cursor/handlers.rs` 仅当首包 `model_id` 命中本地配置模型或插件前缀时走本地 BYOK，其余一律带原始 `Authorization` 转发 `api2.cursor.sh`；`server/src/api/cursor/proxy.rs` 只删除 `x-server-upstream-url`、`host` 和 hop-by-hop 头，**不替换 Authorization**。真实账号额度耗尽时官方模型仍报无额度，这与界面显示 Ultra 并不矛盾；任何对外说明都不得写成「解除额度限制」。
- **上游实现在关闭接管时不还原注入状态**：`server/src/local_app/actor.rs` 的 `stop_proxy` 只还原 `settings.json` 与中继文件，没有 `state.vscdb` 还原路径；`settings.rs` 有 journal，账号库没有。这是上游缺口，不是可借鉴的设计；CC Switch 若实现必须补齐（见专项文档第 5、8 节）。

### 公开快照中值得借鉴的设计

| 主题 | 核实到的行为 | 对 CC Switch 的决定 |
| --- | --- | --- |
| 供应商 | [连接表单](https://github.com/chuzhongyun/crbyok/blob/v2.0.9-beta.3/apps/desktop/src/features/providers/ProviderConnectionPanel.tsx#L122-L190)把 API 地址、完整 URL 选项、密钥、协议和默认客户端范围放在供应商层。 | 连接只填一次。OpenAI Chat、OpenAI Responses、Anthropic Messages、Gemini 原生分开选；预设只填默认值，不根据模型名猜。 |
| 模型发现 | [模型面板](https://github.com/chuzhongyun/crbyok/blob/v2.0.9-beta.3/apps/desktop/src/features/providers/ProviderModelsPanel.tsx#L56-L88)合并服务商发现清单与手动配置，区分全部与已选。 | 刷新只更新候选，不自动上架；保留手填、已选和暂时消失的模型并显示来源。 |
| 双层持久化 | [存储实现](https://github.com/chuzhongyun/crbyok/blob/v2.0.9-beta.3/server/src/storage/models.rs#L398-L473)按供应商同步已选模型，取消选择是软停用，重新勾选沿用原记录和参数。 | 供应商开关不清空模型。取消选择、从列表隐藏、永久删除是不同动作。 |
| 分配范围 | [范围计算](https://github.com/chuzhongyun/crbyok/blob/v2.0.9-beta.3/apps/desktop/src/features/providers/ClientTargetPicker.tsx#L49-L56)把单模型范围限制在供应商允许范围内；[模型设置](https://github.com/chuzhongyun/crbyok/blob/v2.0.9-beta.3/apps/desktop/src/features/providers/ProviderModelSettingsModal.tsx#L153-L179)区分继承、显式隐藏和直调。 | 初版只处理 Cursor。先不改全局供应商库；隐藏不等于禁用，暂不需要隐藏时只提供「启用」一种开关。 |
| 并发编辑 | [写入接口](https://github.com/chuzhongyun/crbyok/blob/v2.0.9-beta.3/server/src/control/v2/providers.rs#L166-L195)基于读取版本检查更新冲突。 | 弹窗、列表、批量编辑共享版本校验。旧弹窗不得覆盖较新的选择。 |
| 凭据 | [管理数据结构](https://github.com/chuzhongyun/crbyok/blob/v2.0.9-beta.3/crates/control-api/src/providers.rs#L87-L134)以是否已设置表示密钥，[修改语义](https://github.com/chuzhongyun/crbyok/blob/v2.0.9-beta.3/crates/control-api/src/models.rs#L21-L33)区分保留、替换和清除。 | 列表和目录只用脱敏结果，不复制密钥；编辑留空保持原值，清除需显式操作。自定义请求头也可能是秘密。 |
| 客户端 | [应用面板](https://github.com/chuzhongyun/crbyok/blob/v2.0.9-beta.3/apps/desktop/src/features/harnesses/cursor/CursorHarnessPage.tsx#L289-L334)把功能和状态分区；[状态契约](https://github.com/chuzhongyun/crbyok/blob/v2.0.9-beta.3/crates/control-api/src/harness.rs#L42-L58)把开关过渡、降级及版本兼容分开。 | 主页只保留连接状态和入口，诊断进抽屉；版本未知不能显示绿色通过。 |
| 调用记录 | [调用筛选](https://github.com/chuzhongyun/crbyok/blob/v2.0.9-beta.3/apps/desktop/src/features/calls/CallsPage.tsx#L115-L140)区分模型测试和客户端请求；[调用摘要](https://github.com/chuzhongyun/crbyok/blob/v2.0.9-beta.3/crates/control-api/src/calls.rs#L52-L100)含用量、缓存和状态。[清理策略](https://github.com/chuzhongyun/crbyok/blob/v2.0.9-beta.3/server/src/storage/retention.rs#L1-L7)将诊断与运行数据纳入预算。 | 复用 CC Switch 用量页，不新建对话库；默认不保存正文、附件与完整请求头。 |
| 账号状态 | 两条路径：条件注入本地 `state.vscdb`（`local_app/account.rs`）+ 响应层伪造（`cursor/services/account.rs`、`entitlement.rs`）；虚拟 token 是确定性假 JWT，无真实签名。 | **Q11 已确认选项 B（完整实现），纳入第一阶段施工。** 独立开关、默认关闭、显式开启、可完整还原；不得把本地伪造读数写进用量页、账单页或对外报表。 |

**不要照搬**：参考项目是多客户端运行平台，CC Switch 已有应用导航、供应商库、调用记录和设置中心。不再新建全局「Cursor 网关」、第二个供应商库、第二套计费页或另一个守护程序。插件市场、手机遥控和独立会话数据库不在此次目标中；Cursor 自动更新开关按 Q9 接入 CCS 原生设置。

## 3. 当前分支的关键差距

下表行号是审阅时工作区快照；未跟踪的原型不在基线提交里。

| 当下行为 | 影响 | 建议动作 |
| --- | --- | --- |
| Cursor 已有应用 ID、图标、供应商表单、应用可见性和独立页签。 | 基础应用登记不需要推倒重来。 | 保留壳和标准增删改，重做选择语义与页面组织。 |
| 第一家供应商保存后自动切换；运行时投影固定只有一家，且另存一份含密钥的配置。 | 增加第二家不等于两家都可用；把数组改成多项还会扩大密钥副本。 | 分离保存、选入目录、启用连接三个动作。淘汰单家投影的权威地位，改用无密钥目录快照。 |
| 当前表单强制至少一个模型，提交时只重建地址、密钥和模型三字段。 | 新增高级参数后，旧编辑路径可能把它们丢掉。 | 保留未知字段；至少填写一个模型才可保存；空目录只作为未保存草稿，不发布到本地路由。 |
| 应用列表按配置是否存在显示「已接入」，网关页面用本地服务和设置状态判断开关；模型数量来自本地文件。 | 这三项都不能证明桌面端已实际使用指定模型。 | 分别展示安装、配置、运行、最近一次客户端验证。 |
| 原型是独立服务，默认端口 38471。通用模式及代理状态不含 Cursor，通用适配器返回空；原型只覆盖 Chat 文本流。 | 不能只打开 routeMode，也不能从有文本回复推断工具、长会话和多种原生协议都可用。 | 按应用声明能力，分离供应商协议支持和桌面端支持。 |
| 原有文件管理有预写日志和精确还原；但冲突后还原会遍历受管字段写回旧值，且还原失败时仍可停掉运行服务。 | 用户在此期间修改的同一字段可能丢失；也可能出现配置残留而服务已停。 | 先解决冲突保护及恢复入口，再考虑自动恢复。 |
| 用量明细已能显示 Cursor 短名，但筛选类型和白名单缺少 Cursor；原型提取用量不等于写入统一明细。 | 不能仅凭页面出现图标就宣称统计已打通。 | 打通一次真实请求从明细到日汇总的证据，明确统计范围。 |

```text
本地核查索引（相对仓库根目录）
应用入口        src/App.tsx:426–442,1681–1697；src/config/appSpecs.ts:10–18,135–152
应用能力        src-tauri/src/app_config.rs:415–435；src-tauri/src/proxy/types.rs:76–87
检测与标签      src/hooks/useAppDisplayOrder.ts:31–48；src/components/apps/AppsPage.tsx:668–685
桌面探测        src-tauri/src/commands/config.rs:57–65,196–200；src-tauri/src/desktop_app.rs:34–58
首家自动切换    src-tauri/src/services/provider/mod.rs:6645–6650,8279–8282
单家投影        src-tauri/src/services/provider/cursor_direct.rs:24–36,72–95
表单与校验      src/components/providers/forms/CursorProviderForm.tsx:103–132,165–180
模型校验        src-tauri/src/cursor_gateway/config.rs:87–131,200–218
已有拉取组件    src-tauri/src/services/model_fetch.rs:173–199；src/components/providers/forms/FetchedModelPicker.tsx:21–45
启用状态        src/components/cursor-gateway/CursorGatewayPage.tsx:60–66,212–225
恢复语义        src-tauri/src/cursor_gateway/settings.rs:224–243,309–353,460–478
关闭顺序        src-tauri/src/cursor_gateway/takeover.rs:188–198；src-tauri/src/lib.rs:2214–2231
模式过滤        src-tauri/src/mode/controller.rs:54–61,1200–1215,2081–2093；src-tauri/src/mode/stack.rs:1–17
适配与用量      src-tauri/src/proxy/providers/mod.rs:136–155；src-tauri/src/cursor_gateway/run.rs:1–6
数据表          src-tauri/src/database/schema.rs:58–74,178–191,259–274,337–358
统计筛选        src/types/usage.ts:231–268；src/components/usage/UsageDashboard.tsx:573–592
```

## 4. 页面怎么改

```text
Cursor                         本地路由运行中 · 未验证客户端连接
[搜索供应商] [刷新] [+ 添加供应商] [诊断]

已添加的供应商

┌─────────────────────────────────────────────────────┐
│ [图标] DeepSeek                              [⋯]    │
│        api.deepseek.com                             │
│        OpenAI Chat Completions · 3 个模型          │
│        已配置 · 最近测试成功                        │
└─────────────────────────────────────────────────────┘

┌─────────────────────────────────────────────────────┐
│ [图标] OpenRouter                            [⋯]    │
│        openrouter.ai · 5 个模型 · 需要检查         │
└─────────────────────────────────────────────────────┘
```

- 顶部复用 CCS 应用页的状态约定：页头显示本地路由运行状态，查看、保存、测试和编辑都不切换运行架构。诊断与恢复使用页头动作和弹窗。
- 供应商卡片纵向排列，卡片显示模型摘要；窄屏继续使用 CCS 原生卡片布局。首次为空时优先「添加供应商」；完整模型管理进入现有供应商表单，不新增 CR BYOK 固定双栏工作台。
- 供应商卡片只有「启用 / 停用此供应商」、编辑、测试、删除。启用供应商不等于启用应用连接；只在应用级按钮确认后才允许改变客户端。预览展示来源、可用数量、被排除原因、是否需重启。
- 仅从 Cursor 入口独立添加：支持预设和手填。可以复用表单组件及公共预设元数据，不复用其他应用的实际供应商记录或 API Key。新建、修改、停用或删除同名供应商均不影响其他应用。
- 「设置 → 应用配置 → Cursor」放安装位置、配置目录、版本、恢复与必要的本机信任管理。仅管理明确归属本应用的历史项，变更需单独说明范围并征得确认。诊断从主页也能打开，不必把技术状态常驻在列表上方。
- TAB 和 Commit 属于 Cursor 功能设置，不是新的供应商；第一阶段按 Q7/Q8 实现官方、公共、自定义 TAB 以及独立 Commit 模型。官方模型不改写、不伪造；本地目录只决定 CCS 可识别的 BYOK 模型。其他未确认功能按兼容性结果记录。

## 5. 数据与运行设计

### 5.1 一套数据，三个视图

1. **供应商数据**：沿用 `providers` 的 `(app_type, id)`，首期在 Cursor 行的 `settings_config` 中引入版本化结构。连接保存协议、地址模式、凭据引用或受控取用方式、供应商开关。已配置模型保存不可变条目 ID、上游型号、显示名、启用位、排序以及可选的上下文、最大输出和推理参数。客户端能力不支持的参数明确提示，不悄悄替换。
2. **发现缓存**：独立保存候选型号、来源、上次成功时间与刷新错误；不参与是否生效的判定。请求失败保留上次结果。换地址或凭据后旧结果标为待验证。刷新和手工输入按同一供应商内的上游型号合并；老数据中的多别名先保留，不自动去重。
3. **有效目录**：仅从已配置数据计算。供应商已启用 ∩ 模型已启用 ∩ 配置完整 ∩ 属于该应用 ∩ 接入方式支持。未验证项可在预览中标注，但不得显示「客户端已使用」。列表、预览、分发与诊断读同一版本的快照，不从第二份可编辑配置反向同步。

**标识规则**：内部引用使用 `(appId, providerId, entryId)`；`upstreamModel` 用于供应商请求，`displayName` 只管展示，客户端可见的稳定别名单独维护。迁移时优先保留旧别名；跨供应商同名允许，先追加供应商名，仍重名再附短标识。旧别名冲突不猜归属、不按列表顺序取第一条。停用后保留条目，删除后旧标识不可复用。参考现有 Stack 的稳定登记、失效即拒绝原则，不照抄其默认供应商回退。

**编辑边界**：同一份目录支持供应商详情和批量视图。保存携带预期修订号，后端在同一事务中比较并写入；冲突则提示重新加载差异。启用中修改先形成草稿并预览，再原子替换有效版本。正在进行的请求绑定开始时的来源；新请求按新版本处理。停用或删除最后一个可用模型前，要求补选或确认停止路由。

### 5.2 15721 是共享服务，不是客户端兼容性承诺

| 层次 | 职责 | 明确不做 |
| --- | --- | --- |
| 客户端能力 | 核实桌面产品、版本、运行环境、官方 BYOK 或明确支持的接口；区分 IDE 与 Agents Window。 | 不把 CLI 的配置能力套给桌面端，不以测试成功推断客户端已接入。 |
| 应用状态 | 管理意图、当前运行状态、最近验证、恢复记录。 | 不让选中供应商、文件存在或页签位置决定运行状态。 |
| 共享服务 | 从第一阶段就复用 CC Switch 的服务配置、协议适配、请求生命周期和统计；读取实际监听地址，15721 仅为默认值。 | 不把独立原型的端口直接改成 15721，不引入第二套重试、计费和日志，不对公网开放本机管理端。 |
| 模型执行 | 显式选择四类接口，按模型来源计量；先在可控客户端或模拟上游测协议，再做真实客户端验收。 | 不把拉到型号视为支持流式、工具和上下文；同名模型不跨供应商静默回退。 |

**关键验证**：桌面端是否允许指定目标地址？真正发出请求的是本机还是服务端？自定义型号、流式取消和工具使用分别是否受支持？若请求来自远端，其回环地址不是用户电脑；若仅支持厂商密钥，提供相应的配置引导和本地管理，不宣称本机统计覆盖该流量。没有受支持的接入能力时，保留目录与测试，停用本地路由启动动作并说明原因。Free 账号实际使用第三方模型是硬条件：未验证时标「未验证」，确认不支持时标「不满足」，两者都不得报通过。

不要直接把 `routeMode`、`localProxy`、`stack`、`desktopApp` 全部置真。先拆出可复用的应用状态展示和目录选择，再按能力接入模式生命周期。基础模式不必默认新增 `proxy_config` 行；若实现确实要求独立超时、熔断和定价配置，再同时修改建表约束、旧库迁移、默认行、DAO、状态类型、前端配置和一致性测试。不要让缺配置行触发其他应用的默认行为。

### 5.3 网络兼容、状态、恢复与诊断

- **偏好不等于实际协议**：分别显示用户偏好、客户端实际连接协议和供应商测试结果。必须从受支持的客户端诊断或授权测试环境取得证据；不可观测时显示「未知」。上游使用 HTTP/2 不能证明桌面请求使用了 HTTP/2。
- **默认设置不变**：用户未设置网络兼容选项时保持未设置，显式选择时保留原值。现有原型会写入禁用 HTTP/2 的偏好，不符合新目标。迁移只处理能证明属于旧版本且没有外部修改的值；来源不明时提示用户确认，不能一律重置。
- **账号与用量**：官方套餐、官方可用功能和自有供应商用量分开。**Q11 已确认选项 B（完整实现）**：账号状态改写仅在用户显式开启后生效，且必须可完整还原。模拟读数只能出现在标注「本地模拟」的账号状态区域，**不得**进入用量页、账单页、调用明细、日汇总或任何对外报表；官方套餐字段以官方返回为准，模拟值不得覆盖；不把本地显示或第三方成功调用认作账号升级。

| 观察结果 | 文案 | 允许动作 |
| --- | --- | --- |
| 找到客户端或配置文件 | 已安装 / 发现配置，或版本未知 | 选择安装位置、配置供应商，不显示已接入 |
| 路由未运行，已选模型 | 已配置 · 已选 N 个 | 编辑、测试、查看差异、启动本地路由 |
| 尚未确认客户端支持 | 此版本或环境未验证 | 查看原因；不写客户端设置 |
| 本地准备完成、待客户端加载 | 待重启或待验证 | 提供手动指引；重启需用户确认 |
| 指定版本、目录修订与实际客户端请求匹配 | 已验证 · 最近时间及来源 | 查看本次用量；更换环境或配置后重验 |
| 外部改动、恢复失败、服务异常 | 配置冲突 / 连接异常 / 待恢复 | 展示受影响项、重试、保留用户值或明确恢复；不把异常显示成路由正常 |

- 正常退出先恢复有归属证据的客户端改动，读回验证，再释放该应用对共享服务的使用。关闭 Cursor 不应让 Codex 等应用断连。退出、重启更新、系统关机和强制结束分开测试。异常退出不能承诺当场恢复。
- 恢复时逐项比较「原值、CC Switch 最后写入值、现在值」。现在值等于最后写入值才自动恢复；已经等于原值则无需动作；第三种值或用户主动删除都保留并报告冲突。保留注释、其他键、原文件不存在等语义。写入失败保留恢复日志和待恢复标记。
- 下次启动先处理遗留状态，再检查上次明确授权的意图和当前条件；版本、安装目标或权限变化时不自动重启本地路由。为应用关闭后无法联网的情况提供独立可读的手动恢复说明。
- 自检分为不产生模型费用的本机检测与需用户确认的上游测试，逐项区分通过、失败、跳过、未知。诊断报告只导出脱敏摘要。不能把「已执行的检查全通过」写成「真实客户端全功能可用」。

### 5.4 用量与数据保护

- 将 Cursor 加入用量筛选类型、白名单、导航和相关测试。复用 `proxy_request_logs` 与 `usage_daily_rollups`，区分 `request_model`（请求别名）、`model`（真实上游型号）、`pricing_model`（计价依据）及 `provider_id`。不与 Grok CLI 合并。
- 同一逻辑调用只结算一次；多次尝试单独关联，真实上游如已计费不能丢失。区分成功、取消、超时、限流、上游错误。缺失 Token 或缓存数据标未知，估算明确标注；现有零默认值不足时保留报告标记。未配置价格不等于免费。
- 测试与真实调用分来源。现有日汇总主键不含 `data_source`，不能只在明细页过滤。首版将测试记录独立于生产汇总入口，统计清楚写「仅含经 CC Switch 观察到的请求」，不估算官方直连消耗。
- 模型目录、日志、错误提示、剪贴板导出和普通备份不含密钥。优先用凭据引用；如果沿用通用供应商存储，先核实同步、导出和数据库备份边界，不承诺现有库自动加密。

## 6. 实施顺序与回滚

P0–P4 是第一阶段的实现批次，不是产品功能分期。P0 完成安全和可行性基础；P1 完成目录与迁移；P2 完成 CCS 原生界面；P3 完成路由、协议、TAB、Commit、Agents、Molten、工具链、checkpoint 和日志；P4 完成发布集成。第二阶段单独做 Windows、窗口、协议、能力和恢复验证。

| 批次 | 主要改动 | 通过条件 |
| --- | --- | --- |
| P0 保护与可行性 | 实现隔离配置、状态机、CA 只读检测、journal、冲突恢复和自检接口；真实 Free 双窗口验证归入第二阶段。 | P0 代码级安全门、模拟上游和恢复测试通过；第二阶段再记录真实客户端结果。 |
| P1 目录与原型迁移 | 复用标准供应商存储，增加版本化模型条目和无密钥目录；废除新增首家即改变生效状态。先让共享服务读取目录用于预览和受控测试。 | 两家同名模型同时可见、来源明确；旧数据可回读；多次迁移结果一致。 |
| P2 CCS 原生界面 | 实现 ProviderList、ProviderCard、Add/EditProviderDialog、CursorProviderForm、FetchedModelPicker、模型行参数、页头路由状态和诊断弹窗。 | 页面与其他 CCS 应用一致；保存、刷新、取消和编辑不改变本地路由意图。 |
| P3 共享执行与计量 | 复用实际路由服务和用量链路；按四类供应商协议做独立能力测试，补筛选、错误状态、测量范围和测试隔离。 | 模拟上游各通过一次成功、错误及取消；两家同名的明细与日汇总可对账，且不污染其他应用。 |
| P3 账号状态层（Q11 B） | 条件注入 `state.vscdb`、响应层 Ultra 伪装、免费权益缓存、独立开关、journal 还原与崩溃恢复；界面标注「本地模拟」。 | 账号状态模块、注入 journal、还原与恢复命令、单元与集成测试。 | 四种 token 状态判定通过；关闭接管与崩溃后逐键还原；模拟读数未进入用量与账单。 |
| P4 发布集成 | 完成发布构建、诊断、兼容性、迁移和回滚入口；不在此批次新增功能。 | 施工阶段交付完整实现；Windows 真机通过、8 组组合、高级能力和恢复检查属于第二阶段完成条件。 |

### 迁移规则

1. 先只读列出原型的 Cursor 供应商行、旧当前指针、有效目录差异及未完成恢复记录。迁移前通过受保护的本机备份机制保存回滚点，不把配置或密钥打进文档、日志和诊断包。
2. 旧当前供应商的原有模型作为**唯一默认勾选集合**；其他家只保留配置，用户明确选入后才参与。指针缺失、失效或与旧投影不一致时只提供预览和确认，不根据排序选第一家。绝不因为迁移自动启动本地路由。
3. 映射旧 `id / displayName / upstreamModel`，保留可用别名及未知字段；默认按原型的 OpenAI Chat 处理缺失协议，显式标注待验证。检测跨供应商别名冲突，按条列出，不覆盖已有记录。
4. 原型独立配置有数据而数据库没有时，不静默忽略或导入；提供差异预览。新目录验证并切换后才停止原投影写入，确认无需回滚后清理可明确归属的多余敏感副本。恢复日志与敏感投影分开管理。
5. 回滚先停用新写入方，恢复可安全还原的客户端设置并核验，再通过版本化备份恢复旧结构及原选择。迁移后产生的新改动单独保留供用户确认。不自动回到启用状态。

### 验收矩阵（所有条目均为计划，不代表已通过）

| 场景 | 必须观察到的结果 |
| --- | --- |
| 已安装但无配置 / 只有残留配置 | 不误报已接入。Windows 完成发布前检测；macOS 检查安装包，Linux 区分手动路径与配置推断，作为跨平台实现检查。 |
| 固定本地路由下独立添加、拉取、测试 | 本地路由状态不因浏览或保存改变；不读取、导入或修改其他应用的供应商记录与凭据。 |
| 默认 HTTP/2 / 用户已选 HTTP/1.1 | 默认场景无需调整网络选项，核对实际协议、基础流式响应和取消；用户原有低版本偏好不被覆盖。协商成 HTTP/1.1 或无法确认实际协议，不记为 HTTP/2 通过。 |
| 账号状态和费用 | 核实账号确为 Free 且不依赖付费试用或团队权益；本地测试、真实调用、官方调用和官方账单分开显示，自有供应商可能计费。按 Q11（B）执行时额外核对「真实登录态逐键未改动」「官方额度未受影响」「模拟读数未进入用量与账单」，并逐项完成专项文档第 9 节验收清单。 |
| 供应商 A、B 同名，切换排序、改名、停用和重加 | 原条目来源不变，禁用项不再接受新请求，已删除引用报错。 |
| 单模型取消再勾、拉取超时、模型下架、两个窗口同时保存 | 保留旧参数；失败可重试；明确冲突，不丢用户修改。 |
| 四种上游接口 | 第一阶段实现适配器；第二阶段分别验证拉取或手填、文本流、取消、错误、用量和来源。 |
| 普通 IDE 内的 Agent | 按第 7 节独立验收真实新会话，不用独立窗口的结果代替。 |
| 独立 Agents Window | 按第 7 节独立验收真实新会话，不用普通 IDE 的结果代替。 |
| 用户修改同一字段 / 其他字段、崩溃、关机、写保护、端口变化 | 不改外部值、不丢日志、可恢复、状态准确；其他已开启路由的应用继续工作。 |
| 跨日归档和导出 | 明细与日汇总一致，测试不混入生产，缺失用量不伪造，普通导出不含凭据及对话正文。 |

## 7. Free 账号双窗口验收标准（Q3、Q4 均已确认）

下表每项都要在两个窗口分别验证。先测哪个不影响判定；未测不算通过。每份记录注明平台、客户端版本、模型目录版本及测试时间，避免把不同环境的结果合并。

| 检查 | 普通 IDE | Agents Window | 通过依据 |
| --- | --- | --- | --- |
| Free 账号与自有模型 | 未测 | 未测 | 账号权益由官方账户信息确认。在各窗口实际选用自有模型，将该轮回复与第三方供应商的调用记录或用量对应；记录中不保留密钥。 |
| 默认 HTTP/2 | 未测 | 未测 | 无需修改网络兼容选项，实际客户端协议可确认为 HTTP/2。 |
| 基础对话 | 未测 | 未测 | 在该窗口新建对话，选中已配置模型，收到完整流式回复并核对供应商来源。 |
| 取消与重试 | 未测 | 未测 | 取消一轮回复后能重新发起对话，不重复计量。 |
| 调用记录与用量 | 未测 | 未测 | 每个窗口的实际调用都能对应到正确的明细和用量，不把连通性测试当作客户端请求。 |
| 恢复本地路由 | 未测 | 未测 | 停止本地路由或发生冲突后恢复原有客户端配置，保留用户网络偏好；不存在直连/接管切换。 |

### 7.1 四种上游协议 × 两个窗口（8 组必测）

每个纳入验收的平台与客户端版本单独填写下表。每格都要用真实 Free 账号在默认 HTTP/2 下，通过受支持的方式完成自有模型对话、流式回复、取消及用量核对。P0 的单模型验证只能证明初步可行，不能替代 8 组验收。

| 上游协议 | 普通 IDE | Agents Window |
| --- | --- | --- |
| OpenAI Chat Completions | 未测 | 未测 |
| OpenAI Responses | 未测 | 未测 |
| Anthropic Messages | 未测 | 未测 |
| Gemini 原生 API | 未测 | 未测 |

### 7.2 高级能力（按模型实际支持情况验收，Q5 已确认最低覆盖率）

每组注明供应商和模型版本，按下表逐项记录「通过 / 失败 / 不适用 / 未测」。只有确认模型或上游接口不支持才可记「不适用」，注明依据，不计入通过。支持情况未知记「未测」；若上游已支持但本集成未实现，不得记为「不适用」。

**最低覆盖率（Q5 已确认 A）**：六项能力中的每一项，至少指定一款有明确支持证据的真实模型，并在普通 IDE 和 Agents Window 各验证一次。不同能力可以使用不同模型；如果当前供应商集合没有可验证的支持模型，记录为「未覆盖」，不能宣称高级能力完整通过。明确不支持的模型或上游仍可记录为「不适用」，但不能用它替代支持模型的验证。

| 能力 | 验收依据 |
| --- | --- |
| 图片输入 | 用不含隐私的测试图核对回复能否识别图中信息，不能静默丢弃图片。 |
| 多轮对话 | 同一会话追问能正确引用前文，新会话不混入上一会话内容。 |
| 推理强度 | 选项与模型可用档位一致，通过受支持的接口或诊断确认所选档位生效，不凭回复长短判断。 |
| 上下文窗口 | 按模型上限校验配置；超限时给出明确提示，不静默丢失内容。 |
| 最大输出 Token | 验证设置的上限被执行，并区分触及上限与正常结束。 |
| 缓存统计 | 对照上游实际报告的读写用量，区分零命中和未报告，核对明细与汇总。 |

多轮对话、长会话恢复和完整 Agent 工具链均在第一阶段实现；第二阶段只验证它们在目标环境是否可用。六项高级能力最低覆盖率完成后，才可宣称高级能力验收完整。

## 8. 详细开工方案

### 8.1 开工边界与工作方式

- **先保护现有工作区**：当前分支包含未提交的 Cursor 原型。开工前只做基线盘点和隔离配置备份，不覆盖原型文件，不把原型的 38471 端口、单供应商投影或强制 HTTP/1.1 设定直接带入新实现。
- **按垂直切片推进**：每个切片都要能完成“配置 → 预览 → 测试 → 记录 → 恢复”的最小流程，再增加协议、模型能力和窗口覆盖。
- **供应商数据独立**：Cursor 页面只能从 Cursor 自己的入口添加供应商；不导入、共享或联动 Claude、Codex、Gemini 等其他应用的供应商记录和凭据。
- **发布判定**：第一阶段完成全部功能实现；第二阶段在 Windows 做硬性真机验收。macOS/Linux 按同一跨平台契约准备，首发状态显示“默认兼容，待用户反馈验证”。
- **停止条件**：真实 Free 账号无法在两个窗口使用自有模型时，停止宣称 Cursor 本地路由可用；可以继续完善目录、配置和连通性测试，但第二阶段不能通过。

### 8.2 P0–P4 工作包

| 工作包 | 主要任务 | 交付物 | 进入下一包的门槛 |
| --- | --- | --- | --- |
| P0 安全与可行性 | 修正连接状态误判；完善配置冲突、退出恢复和关停失败处理；实现 CA 状态检测和模拟上游安全门。真实 Free 双窗口属于第二阶段验证。 | 状态定义、诊断记录格式、恢复行为、Windows 验证入口。 | 代码级安全门、模拟上游和恢复测试通过；第二阶段再记录真实客户端结果。 |
| P1 供应商与模型目录 | 引入版本化 Cursor 配置；拆分供应商、已发现模型、已配置模型、已选模型；迁移旧原型数据并保留稳定 ID。 | 数据契约、迁移预览、回滚点、同名模型来源消歧。 | 两家同名供应商模型可同时保存、选择和读取，重复迁移不改变结果。 |
| P2 CCS 原生界面 | 实现 ProviderList、ProviderCard、Add/EditProviderDialog、CursorProviderForm、模型获取、模型行参数、页头路由状态和诊断入口。 | 页面与其他 CCS 应用一致；保存、刷新、取消和编辑不改变本地路由意图；模型来源和状态可见。 |
| P3 共享执行与计量 | 接入共享本地服务；实现四类上游协议、流式事件、取消、错误、请求记录、Token 和缓存字段。 | 统一路由、协议适配器、测试请求隔离、用量明细和汇总。 | 四类协议各有成功、错误、取消和用量记录；同名模型不会串到另一家供应商。 |
| P3 账号状态层（Q11 B） | 条件注入 `state.vscdb`、响应层 Ultra 伪装、免费权益缓存、独立开关、journal 还原与崩溃恢复；界面标注「本地模拟」，默认关闭。 | 账号状态模块、注入 journal、还原与恢复命令、单元与集成测试。 | 四种 token 状态判定通过；关闭接管与崩溃后逐键还原；模拟读数未进入用量与账单。 |
| P4 发布集成 | 完成发布构建、诊断、兼容性、迁移和回滚入口；不在此批次新增功能。 | 施工阶段交付完整实现；Windows 8 组、高级能力和恢复检查属于第二阶段验证。 |

### 8.3 P0：先做安全和可行性

1. **建立基线**：记录当前分支、Cursor 原型文件、应用状态、默认端口、配置文件位置和已有未提交文件。所有实验使用隔离配置目录，避免改写用户正在使用的 Cursor 设置。账号状态注入按 Q11 选项 B 实施：使用隔离配置目录内的临时库做注入与还原测试，禁止在测试构建中解析真实用户路径；真实用户库的写入必须有文件级快照与 journal。
2. **定义状态机**：至少区分“未安装、已安装、仅有配置、已配置供应商、路由未运行、路由运行中、运行异常、待恢复、已恢复”。配置文件存在不能直接推导为已接入或已连通。
3. **修复恢复边界**：启用本地路由前保存受管字段和原文摘要；停止路由时只还原仍由 CC Switch 管理且没有被用户外部修改的字段。检测到冲突时保留当前值、停止自动覆盖并给出恢复操作。
4. **建立诊断记录**：每次自检记录平台、Cursor 版本、窗口类型、账号状态、供应商、模型、用户网络偏好、实际协议、请求来源、结果和时间。密钥、完整对话正文和图片内容不写入诊断记录。
5. **做最小 Free 验证**：在普通 IDE 和 Agents Window 各用同一款自有模型完成一轮真实流式对话、取消后重试，并把客户端请求与第三方供应商记录对应起来。默认 HTTP/2 必须以客户端实际证据确认。

**P0 结论只有三种**：通过、受支持方式明确不可行、证据不足。证据不足不能标成通过；明确不可行时停用本地路由启动动作并保留可用的目录管理功能。

### 8.4 P1：供应商和模型数据契约

**供应商记录**至少包含：稳定供应商 ID、显示名、预设来源、协议、Base URL、完整 URL 选项、凭据引用、启用状态、发现时间和最后同步状态。凭据引用与模型目录分开保存。

**模型记录**至少包含：稳定模型记录 ID、供应商 ID、上游模型 ID、显示名、备注、排序、发现状态、启用状态、上下文窗口、最大输出 Token、推理强度、缓存能力和其他能力覆盖。未解析的能力保持未知，不用默认值伪装成支持。

**身份规则**：同名模型必须通过供应商 ID 和稳定模型记录 ID 区分；显示名可修改；取消勾选不删除记录；删除供应商后，旧模型引用显示不可用并报来源，不回落到另一家供应商。

**迁移顺序**：只读扫描旧原型 → 展示差异 → 用户确认 → 写入版本化 Cursor 结构 → 读取并校验 → 再停止旧投影写入。迁移失败恢复到迁移前结构，不能以排序或第一家供应商自动替用户选择。

### 8.5 P2：CCS 原生页面实现顺序

1. 先实现 Cursor 页头的本地路由状态徽标和实际状态标识；不提供直连/路由切换。
2. 实现纵向供应商卡片列表：添加、编辑、启用、停用、删除、测试和异常状态。供应商启用不等于本地路由运行状态。
3. 实现右侧模型列表：全部、已选、搜索、刷新、手动添加、批量选择、来源标签和稳定状态。
4. 实现模型高级设置：上下文窗口、最大输出 Token、推理强度、能力状态和自定义参数；不支持的能力显示依据。
5. 加入“预览已选”与差异面板，展示将要生效的供应商、模型、协议、地址模式、需要重启的项目和被排除原因。
6. 加入诊断抽屉和安全退出提示，保存与取消都不得静默切换客户端。

### 8.6 P3：共享服务与协议适配

统一请求路径为“稳定模型 ID → 供应商连接 → 协议适配器 → 上游请求”。路由只接受已启用且已选中的模型；模型被停用、删除或来源失效时明确报错，不自动切换到其他模型。

四类适配器分别实现 OpenAI Chat Completions、OpenAI Responses、Anthropic Messages 和 Gemini 原生 API。每个适配器都要定义输入消息、图片、流式事件、取消信号、错误映射、Token 字段、缓存字段和能力声明。

HTTP/2 处理遵循三条规则：默认保留 HTTP/2；尊重用户已经选择的 HTTP/1.1；诊断展示实际协商协议。上游供应商使用 HTTP/2 不能代替客户端实际协议证据。

测试请求与真实客户端请求分开标记。测试可以写入诊断记录，但不能混入生产用量；真实请求按应用、窗口、供应商、模型、请求别名和实际模型保持可追溯关系。

### 8.7 第二阶段：Windows 真实验收

**基础矩阵**：Windows 上使用真实 Free 账号，在普通 IDE 和 Agents Window 分别完成 OpenAI Chat Completions、OpenAI Responses、Anthropic Messages、Gemini 原生 API 四种组合，共 8 组。每组都记录模型来源、流式输出、取消、重试、请求记录、Token 和缓存字段。

**高级能力覆盖**：图片输入、多轮对话、推理强度、上下文窗口、最大输出 Token、缓存统计各指定至少一款有明确支持证据的模型，并在两个窗口各验证一次。不同能力可以使用不同模型；没有可验证支持模型的能力标记为未覆盖。

**恢复验收**：停止本地路由、重启 Cursor、模拟外部修改受管字段、再次启动本地路由和退出，确认用户改动不被覆盖，原有网络偏好保留，日志和状态不混乱。

**验证判定**：Windows 全部硬性条件通过后，记录为已验证并具备发布信心；macOS/Linux 显示“默认兼容，待用户反馈验证”，不伪造真机通过记录。

### 8.8 首批代码接触面

| 目标 | 首批检查和改动位置 |
| --- | --- |
| 应用登记与状态 | `src-tauri/src/app_config.rs`、`src/config/appSpecs.ts`、`src/components/apps/AppsPage.tsx`、`src/hooks/useAppDisplayOrder.ts` |
| Cursor 生命周期 | `src-tauri/src/cursor_gateway/config.rs`、`settings.rs`、`takeover.rs`、`run.rs`、`mod.rs` |
| 共享供应商和模型 | `src-tauri/src/services/provider/cursor_direct.rs`、`src-tauri/src/services/model_fetch.rs`、通用 provider API 和数据库 DAO |
| CCS 原生界面 | `src/components/providers/ProviderList.tsx`、`ProviderCard.tsx`、`AddProviderDialog.tsx`、`EditProviderDialog.tsx`、`CursorProviderForm.tsx`、`FetchedModelPicker.tsx`、`src/lib/api/cursorGateway.ts` |
| 用量和调用记录 | `src-tauri/src/database/schema.rs`、`src/types/usage.ts`、`src/components/usage/UsageDashboard.tsx`、`RequestLogTable.tsx` |
| 协议与诊断 | Cursor gateway 的协议编解码、共享 proxy provider、self-test 和诊断接口；先复用现有日志与用量链路，不另建统计系统。 |

### 8.9 开工后的提交顺序

1. **安全基线提交**：状态区分、恢复冲突、关停失败和隔离配置处理；账号状态注入的隔离目录、临时库测试夹具和 journal 骨架一并落地。
2. **账号状态层提交（Q11 选项 B，独立可回滚）**：条件注入 `state.vscdb`（真实登录态逐键零改动）、响应层 Ultra 伪装、免费权益缓存、独立开关、界面「本地模拟」标注、journal 还原与崩溃恢复。
3. **数据契约提交**：版本化供应商和模型结构、稳定 ID、迁移预览和回滚。
4. **页面提交**：CCS 原生供应商卡片、CursorProviderForm、模型目录、预览和诊断。
5. **执行提交**：共享服务路由、四类协议、流式取消和请求记录。
6. **用量提交**：Cursor 筛选、明细、汇总、Token、缓存和测试隔离。
7. **第二阶段验证提交**：8 组矩阵、六项高级能力覆盖、Agents/Molten、工具链、checkpoint、恢复记录和发布状态。

每个提交都要能单独回滚。任何提交都不能同时保留旧投影和新目录两套写入权威；切换写入权威时必须先完成迁移校验。

### 8.10 完成定义

第一阶段施工完成需要同时满足：全部功能代码、数据迁移、固定本地路由、四类协议、TAB、Commit、Agents/Molten、工具链、checkpoint、日志、诊断、兼容性和发布集成已交付。Windows 真机、8 组协议、高级能力和恢复通过属于第二阶段验证完成条件。

## 9. 最终决策与 DeepSeek v4.1 Flash 施工包

本节是当前讨论的最终执行说明，供 `deepseekv4.1flash` 按依赖顺序实施。第一阶段完成全部功能实现，第二阶段只做真实环境验证。当前文档仍是计划，不代表代码已经完成。

### 9.1 不可变产品决策

- Cursor 始终经过 CC Switch 本地路由；用户界面不提供直连/路由切换，不增加独立 Cursor 路由页面。
- 页面完全使用 CCS 原生 `AppPageHeader → ProviderList → ProviderCard → Add/EditProviderDialog → CursorProviderForm`；不采用 CR BYOK 固定双栏工作台。
- 供应商独立添加，不导入、共享或联动 Claude、Codex、Gemini 等其他应用的供应商记录和凭据。
- 供应商和模型分别启用；卡片只显示模型摘要，完整模型配置在供应商表单中。
- 四种上游协议在同一供应商表单选择：OpenAI Chat Completions、OpenAI Responses、Anthropic Messages、Gemini Native。
- 复用 CCS `FetchedModelPicker`；保留发现、选择、取消、缺失模型保留和手动添加行为。
- 高级连接字段折叠；已有值或校验错误时自动展开；模型参数在模型行内展开。
- Cursor 自定义供应商至少填写一个模型才能保存；不增加默认模型字段。
- 保留供应商连接测试、单模型测试和已启用模型批量测试；测试请求与真实请求分开记录。
- 本地 CA 使用 Missing、Invalid、Untrusted、Ready 状态；未 Ready 不启动 Cursor 本地路由；用户显式触发信任安装；配置写入有 journal 和冲突恢复。
- 已知本地模型和插件模型走 CCS；未知模型、Auto 和官方模型按 CR BYOK 行为回 Cursor 官方；调用记录必须区分 `byok` 与 `cursor_official`。
- Q7：TAB 采用 CR BYOK 的官方直连、公共 TAB 服务、自定义 TAB 服务三种模式；公共中继池属于第一阶段实现，但不保存 TAB 正文。
- Q8：Commit Message 保留独立模型和 prompt 语言设置，绑定稳定供应商 ID 与模型 ID，失效时提示，不静默替换。
- Q9：提供 Cursor 自动更新开关，默认保留用户现值，修改后提示重启，不因本地路由自动关闭更新。
- Q10：采用兼容性范围、缓存和刷新机制，以及脱敏诊断导出；不自动上传用户日志，未来上传必须显式确认。
- 复用 CCS 现有请求日志、用量、测试记录和全局入口；不新增 Cursor 专属会话数据库、checkpoint、CAS 附件、完整 Trace 或独立存储管理页。
- 第一阶段实现完整 Agent 工具链、checkpoint、长会话、TAB、Commit、本机/远程 Agents Window、Molten relay、存储元数据和诊断；第二阶段只验证。
- **Q11（账号状态注入）：已确认选项 B —— 完整实现，纳入第一阶段施工。** 源码事实与边界见 [`cursor-account-state-injection-zh.md`](./cursor-account-state-injection-zh.md)。实现范围：条件注入 `state.vscdb`（仅 accessToken 缺失/空/等于虚拟 token 时写，真实登录态逐键零改动）+ 响应层 Ultra 伪装（仅对真实 Free 账号，按 token 哈希缓存 5 分钟，非 free 透传）+ 免费权益缓存（5xx 兜底）+ 关闭/切回官方/卸载/崩溃恢复时的完整还原。能力默认关闭、需用户显式开启、可独立回滚，并满足专项文档第 8 节八项工程约束。
- **Q11 响应层必须可达（根因 RC-1/RC-2）**：`account_intercept` 必须挂在真实分发链（`router()` 的 fallback 或 `runtime::dispatch()` 的唯一转发入口），禁止保留无人引用的 `forward()`；开关开启时 `/auth/stripe_profile`、`/auth/full_stripe_profile` 与 `GetEmail`/`GetUserMeta`/`GetMe`/`GetTeams`/`GetUserProfile`/`GetCurrentPeriodUsage`/`GetUsageLimitStatusAndActiveGrants` 必须按 §9.13 的判定表命中本地响应或 Free 缓存；开关关闭时全部原样透传。

### 9.2 目标架构

```text
Cursor 普通 IDE / Agents Window / SSH-WLS Agent Host
                     │
              本地 CA + HTTPS 代理
                     │
              Cursor 路由分类器
       ┌─────────────┼────────────────────┐
       │             │                    │
  Agent BYOK     官方/未知模型        TAB/其他功能
       │             │                    │
  CCS Provider   Cursor 官方      官方/公共/自定义 TAB
       │             │
       │        ┌────┴──────────────────────────────┐
       │        │ 账号状态层（Q11 · 选项 B · 默认关）  │
       │        │ local_app 等价：条件注入 state.vscdb │
       │        │ 响应层：账号/用量/Stripe 本地 Ultra  │
       │        │ 免费权益缓存 + journal 完整还原      │
       │        └───────────────────────────────────┘
       │
  OpenAI Chat / Responses / Anthropic / Gemini
       │
  CCS 现有 proxy_request_logs + usage_daily_rollups
```

远程 Agent Host 通过第一阶段实现的受限 Molten relay 进入同一分类器。relay 只允许明确的 Cursor RPC 白名单，具备 request ID、超时、取消、并发上限、重连退避和关闭时还原。

### 9.3 P0：基线、隔离与安全门

**目标**：让后续开发可回滚、可诊断、不会覆盖用户配置。

1. 记录当前分支、未提交文件、Cursor 原型、配置文件位置、默认端口和当前服务状态；不得覆盖前人未提交原型。
2. 给 Cursor 集成增加隔离配置目录、配置快照和迁移前备份；所有实验先使用隔离 Cursor 配置。
3. 定义状态枚举：未安装、仅有配置、供应商已配置、模型已配置、路由未启动、CA 未就绪、路由运行中、需要重启、配置冲突、待恢复、异常。
4. 把配置存在与“已连接”分开；连接状态必须来自实际路由、CA 和健康检查。
5. 实现 settings journal：记录原始文本、受管键、应用值、pending/applied 状态；外部修改时只恢复未被用户改动的键。
6. 账号状态注入按 Q11（B）实现：条件注入 `Cursor/User/globalStorage/state.vscdb`（临时库单测与真实库文件级快照）、JSON journal 记录原值与写入值、三路比较还原、默认关闭独立开关；禁止在测试构建中解析真实用户路径，禁止记录 token 值。

**P0 交付物**：状态机、隔离配置、journal、冲突处理、恢复命令、只读 CA 状态检测、自检基础接口；以及账号状态层（Q11 选项 B）的条件注入、响应层伪装、免费权益缓存、独立开关与还原接口（默认关闭，P3 接入代理路由时启用）。P3 再实现 CA 生成、信任安装和 Ready 门禁。

### 9.4 P1：供应商和模型数据契约

**目标**：使用 CCS provider 体系扩展 Cursor，而不是继续维护单供应商投影。

供应商记录至少包含：稳定 provider ID、名称、预设、协议、请求格式、Base URL、完整 URL 选项、凭据引用、启用状态、发现时间、最后同步状态和测试摘要。

模型记录至少包含：稳定 model record ID、provider ID、上游模型 ID、显示名、发现状态、启用状态、上下文窗口、最大输出 Token、推理设置、图片能力、缓存能力和未知字段。

规则：
- 同名模型通过 provider ID + model record ID 区分；
- 取消勾选保留记录；
- 拉取模型不覆盖人工字段；
- 删除供应商后旧引用明确报错，不回落到其他供应商；
- Cursor 自定义供应商至少一个模型才可保存；
- 不添加默认模型字段；
- 迁移过程为只读扫描、差异预览、用户确认、版本化写入、读取校验、切换权威、可回滚。

**P1 交付物**：数据库迁移、serde/API 契约、稳定 ID、旧原型迁移器、差异预览和回滚测试。

### 9.5 P2：CCS 原生 Cursor 页面

**目标**：让 Cursor 和其他 CCS 应用使用同一页面语言。

1. 从 `CursorGatewayPage.tsx` 移除 direct/takeover view、固定双栏、启用接管/恢复直连动作。
2. Cursor 侧栏入口进入普通应用页；页头显示 Cursor、本地路由状态徽标、搜索、刷新、添加供应商和更多菜单。
3. 主页面使用 ProviderList/ProviderCard；卡片显示供应商、地址、协议、启用模型数量、模型摘要、测试状态和错误。
4. 编辑使用 AddProviderDialog/EditProviderDialog/CursorProviderForm；基础连接和模型区域常驻，高级连接折叠。
5. 模型获取直接复用 FetchedModelPicker；模型行支持测试、启用和参数展开。
6. 诊断使用 CCS 现有弹窗/Sheet，不新增独立 Cursor 控制台。
7. 用量继续使用全局 UsageDashboard 和 RequestLogTable，增加 Cursor、窗口、来源和协议筛选。

**P2 交付物**：页面组件拆分、状态徽标、供应商卡片、编辑表单、模型选择器接入、诊断弹窗、8 个语言资源。

### 9.6 P3：CA、代理和请求路由

**目标**：实现 Cursor 固定本地路由和功能分流。

1. CA：生成、状态检查、当前用户信任、Windows/macOS/Linux 适配、重新生成、手动命令、Ready 门禁。
2. 代理：只拦截 Cursor 域名；绑定本地回环；禁止代理自指；保留用户 `http.noProxy`；随机端口时向状态层报告实际地址。
3. settings：管理 http.proxy、proxySupport、系统证书和远程 Agent relay 所需键；所有写入 journal 化。
4. 路由表：明确 AlwaysLocal、TAB、官方透传和本地 BYOK 模型；不要把所有 Cursor 请求转换成 Agent 对话。
5. BidiAppend：首包 model_id 分流；本地模型走 provider router；未知/Auto/官方模型走官方上游；无模型返回协议错误。
6. 实现四类 provider adapter：OpenAI Chat Completions、OpenAI Responses、Anthropic Messages、Gemini Native。
7. 流式和取消：实现 Connect/SSE、END_STREAM、CancellationToken、流空闲超时、请求超时、取消后上游清理和一次逻辑调用一次计费。
8. HTTP/2：默认保留；尊重用户 HTTP/1.1 偏好；诊断记录实际协商协议；不得把 HTTP/2 失败伪装成模型错误。
9. TAB：实现官方直连、公共 TAB 中继、自定义地址；公共中继使用白名单、超时、节点切换、sticky 成功节点和不落盘正文。
10. Commit：实现独立 model ID/provider ID、prompt 语言、失效提示和 `cursor_commit` 日志标记。

**P3 交付物**：CA/代理/路由服务、四类适配器、TAB relay、Commit handler、请求来源字段、流式/取消集成测试。

### 9.7 P3：Agents Window、Molten 和完整工具链

**目标**：第一阶段实现，不把工具链推迟到第二阶段。

1. 本机 Agents Window 使用与普通 IDE 相同的本地路由；窗口类型写入请求元数据。
2. SSH/WSL Agent Host 实现 Molten relay：RPC 白名单、Connect 帧、request ID、SSE/Bidi 关联、取消级联、并发上限、重连退避、版本补丁校验和关闭还原。
3. 工具系统实现 registry、runtime、edit、stream、tool call dispatch/result、MCP 动态工具、权限/交互等待、超时和失败结果。
4. Agent 模式实现 Agent、Ask、Plan、Debug、Multitask 等已确认协议模式；模型和子代理选择绑定稳定模型记录。
5. checkpoint 实现上下文、消息、工具轮次、摘要、压缩、恢复和长会话状态；不把 checkpoint 内容写入 CCS 普通日志。
6. 图片输入、上下文注入、思考内容、最大输出、缓存统计保持协议字段，不落盘原始正文。
7. 远程 relay 失败时给出结构化错误，不悄悄回退到未授权的远端直连。

**P3 工具交付物**：工具协议实现、Molten relay、权限交互、checkpoint 状态机、长会话恢复接口、工具链单元和集成测试。

### 9.8 P3：日志、用量和诊断

1. 复用 `proxy_request_logs`、`usage_daily_rollups`、`stream_check_logs`，不得创建第二套普通调用统计。测试记录写入 `stream_check_logs` 或带 `data_source/is_test` 的明细，不进入生产日汇总。
2. 请求日志追加/确认字段：窗口类型、来源 `byok/cursor_official`、功能 `agent/tab/commit/index/other`、上游协议、实际 HTTP 协议、取消/超时分类、`data_source` 和 `is_test`。日汇总只消费真实请求，测试请求单独对账。
3. 默认不保存 Cursor 对话、checkpoint、CAS、原始请求体、响应体、工具正文和图片。
4. 详细调试日志只能用户主动开启，限定时间和字节数，自动关闭，脱敏后存储。
5. 诊断导出包含版本、CA、路由、兼容、模型数量、错误摘要和脱敏日志；不自动上传用户日志。
6. 如未来提供上传，必须预览内容、明确确认、可取消，且失败不影响本地功能。

**日志交付物**：字段迁移、请求来源/功能筛选、测试隔离、诊断导出、脱敏回归检查。

### 9.9 P4：设置、兼容和发布集成

1. TAB 设置、Commit 设置、自动更新开关和 Cursor 路由状态放入 CCS 原生应用设置/页头动作，不新增 CR BYOK 独立控制台。
2. 自动更新默认读取现值；用户修改后提示重启；不因本地路由自动关闭。
3. 兼容性使用内置版本范围、签名/校验的远程刷新、本地缓存和失败回退；版本过旧警告、版本较新待验证，不默认阻止。
4. macOS/Linux 首发标记“默认兼容，待用户反馈验证”；Windows 作为第二阶段唯一硬性真机平台。
5. 发布构建包含诊断、恢复、迁移、升级和回滚路径；不捆绑 CR BYOK 二进制、受限代码或受限资源。
6. 账号状态层（Q11 B）随发布交付：默认关闭、首次开启给出一次性说明、界面持续标注「本地模拟」、关闭即还原；发布说明记录条款核实、分发合规与用户告知三项结论；验收清单未通过时不得把该能力标为可用。

### 9.10 第二阶段验证矩阵

第二阶段只验证，不新增功能：

| 类别 | 必测场景 | 通过证据 |
| --- | --- | --- |
| Free 账号 | 真实 Free + 自有模型 | 账号仍为真实 Free；请求来源为自有供应商 |
| 账号状态（Q11 选项 B） | 虚拟账号可用性；真实 Free 逐键未改；Pro/Ultra 完全透传；关闭接管还原；模拟读数未进入用量/账单 | 每个场景都有逐键比对或官方响应透传证据；开关、还原、崩溃恢复逐项通过专项文档第 9 节清单 |
| CA | Missing/Invalid/Untrusted/Ready、用户信任安装、未 Ready 门禁 | 状态正确；未 Ready 不启动本地路由；用户取消或失败有明确恢复路径 |
| 路由分类 | AlwaysLocal、TAB、官方透传、首包 model_id 分流 | BYOK/官方来源准确；未知/Auto 不误记为 BYOK；IsConnected 防误取消 |
| 窗口 | 普通 IDE、本机 Agents Window、远程 SSH/WSL | 三类分别有会话、流式、取消、重试和来源记录；Molten 白名单/取消/重连有证据 |
| 协议 | 4 协议 × 本机 2 窗口 = 8 组 | 每组成功、错误、取消、Token、缓存和来源 |
| 远程协议 | SSH/WSL 至少 1 组代表性协议 + Molten relay | Agent Host 进入本地路由；断连、超时、并发和恢复有结果 |
| 网络 | 默认 HTTP/2、用户 HTTP/1.1 | 客户端实际协商协议可证明 |
| 工具 | 文件编辑、MCP、交互、失败、取消 | 工具事件和结果正确，权限行为明确 |
| 长会话 | 多轮、压缩、checkpoint、恢复 | 恢复上下文不丢失、不混会话 |
| TAB | 官方直连、公共中继、自定义 | 三种模式分别成功/失败原因和来源，不保存正文 |
| Commit | 独立模型、prompt 语言、模型失效 | 请求走正确 provider/model，失效提示不静默替换 |
| 自动更新 | 保留现值、显式切换、重启提示 | 设置不被本地路由改写，重启后状态一致 |
| 版本兼容 | 已验证、旧版本、新版本、远程配置失败 | 兼容状态正确；缓存回退；未知版本不误报通过 |
| 存储元数据 | 长时间使用、测试隔离、日汇总 | CCS 日志可对账；`data_source/is_test` 可区分；磁盘不复制 Cursor 会话库 |
| 恢复 | 外部改值、崩溃、关机、重启、升级 | 用户改动保留，journal 可恢复 |
| 诊断 | 本地导出、脱敏检查 | 无密钥/正文自动外发；上传能力如未来实现必须显式确认 |


### 9.11 DeepSeek v4.1 Flash 执行提示

把以下内容作为施工代理的任务上下文：

```text
你在 D:\cc-switch 所在仓库工作。开始前请读 docs/cursor-takeover-root-cause-zh.md（问题记录、证据与验收口径）、docs/cursor-integration-plan-zh.md §9.13（修复施工单）和现有源码，按 F1→F6 顺序处理。F1–F4 与 §9.13 验收门禁通过前，不得宣称本地路由可用，也禁止先做功能补强。禁止覆盖或清理前人改动。

已知工程问题（2026-12-28，具体证据、边界和判定表见根因文档）：
- P1：`server.rs::forward()` 与 `account_intercept` 没有任何路由引用，默认 fallback 经 `runtime::dispatch()` 直接走 `forward_response`，本地响应处理的入口不可达；
- P2：Cursor 3.36.4 模型选择器渲染时调用 `refreshMembership()`，其依赖的 `GET /auth/full_stripe_profile` 的 `membershipType` 当前来自上游透传；
- P3：客户端新版传输 `GET /agent/v1/run`（WebSocket）网关未处理，代理日志有 66 次请求与 68 条 404，`BidiAppend`/`RunSSE` 计数为 0；
- P4：客户端 `computeAvailableDefaultModels()` 的目录优先级可能覆盖 `AvailableModels` 的合并结果。

约束：
1. Cursor 固定走 CC Switch 本地路由；使用现有 ProviderList/ProviderCard/AddEditDialog/CursorProviderForm 组件，不新增独立控制台。
2. 按 docs/cursor-integration-plan-zh.md 的阶段范围实现，不推迟已列入第一期的工作。
3. 复用 CCS 现有 proxy_request_logs、usage_daily_rollups、stream_check_logs 与全局用量页面；不创建第二套日志/用量系统；不默认保存对话正文、checkpoint、CAS、Trace 或原始请求/响应。
4. 第 9.13 节和专项文档中涉及本地响应开关、状态还原、界面标注、日志脱敏的要求，必须严格按文档实现；测试态展示信息仅用于本地验证，不得进入用量页、账单页、调用明细、日汇总或对外报表，不得改动官方服务端数据或计费。
5. 所有外部设置写入必须有 journal、冲突检测、原值恢复与崩溃恢复。
6. 未知模型、Auto 和官方模型按明确路由策略回 Cursor 官方；日志区分 byok/cursor_official，禁止隐式换供应商。
7. 每个子任务先读文件、再改动；每次修改后运行最小验证并报告数字，不要连续盲改同一文件。
8. （F1）按 §9.13 接通本地响应分发：在 `runtime::dispatch()` fallback 顶部或 `router().fallback(forward)` 二选一，使根因文档列出的接口条件处理生效；边界与判定表以根因文档 §4 F1 为准；删除无引用的 `forward()`。补 mock 上游单测，覆盖开关 × 凭据类型 × 接口 × 状态码。
9. （F2）按根因文档与 §9.13 验证 F1 后模型选择器的展示与选择状态；保留 CORS 头与 `Origin`；诊断只记命中计数。
10. （F3）处理 `/agent/v1/run` WebSocket：先测量并记录连接状态；按 §9.13 实现 WS 路由（启用 axum `ws` feature 或 WebSocketUpgrade，本地模型复用 `drive_local_run` 事件流并按 `agent-run` 帧编解码，官方模型透传/回退，断开清理 `RunHub`），或在 Statsig 覆盖中调整对应门控让客户端回退 `BidiAppend`+`RunSSE` 并真机验证；补 WS 握手测试，确保 WebSocket 404 降为 0。
11. （F4）按客户端目录优先级核对 `AvailableModels` 合并结果，确认真机看到并选中本地模型。
12. （F5）顶栏 `!caTrusted` 时提供可点击的证书安装入口（不要只弹 toast）；保留未 Ready 不启动网关。
13. （F6）核对 `takeover.rs::start_runtime()` 的 `AppState::new` 是否缺少 `.with_db(...)`；若 `state.db=None` 导致 `proxy_request_logs` 无 Cursor 记录，必须补上数据库句柄并验证 `app_type="cursor"` 日志落库。
14. 每次提交附验证数字与日志证据：`cargo +stable test --lib cursor_gateway`（基线 99 passed / 0 failed / 1 ignored）、`pnpm typecheck`、关键日志计数。
15. 只做根因分析与文档修订时不得改代码；施工阶段按 §9.13 的完成标准验收，不得把静态证据当成真机通过。

请逐项执行 docs/cursor-takeover-root-cause-zh.md 第 4 节 F1–F6 与第 5 节验收门禁；先在文档中记录基线数字，再动手修改，修改后复测并更新数字。

执行顺序：
- F0：按根因文档复现现场并记录基线日志计数；
- F1：本地响应处理接入分发链；
- F2：模型选择器状态真机验证；
- F3：`/agent/v1/run` WebSocket 或 Statsig 回退；
- F4：模型目录可见性核对；
- F5：CA 入口可用性；
- F6：运行时数据库句柄与可观测性；
- 然后按既有 P0→P4 顺序复核剩余功能：P0 状态/隔离/CA 状态/settings journal/恢复冲突；P1 数据契约/迁移/回滚；P2 页面与表单；P3a 代理/CA/路由分类/四协议/HTTP2/流式取消；P3b TAB/Commit/Agents Window/Molten/工具/MCP/checkpoint/长会话；P3c 请求来源/用量/诊断/脱敏；P4 自动更新/版本兼容/发布构建/回滚；最后按 8 组/双窗口/远程/工具/长会话矩阵验证。

每个提交必须说明：改了什么、复用了什么 CCS 能力、如何验证、失败如何回滚、哪些结果仍未知。
```

### 9.12 完成定义

施工阶段完成：P0–P4 代码、数据、路由、工具、存储、诊断、设置和发布集成均已实现；账号状态注入按 Q11（B）一并交付（条件注入、响应层伪装、免费权益缓存、完整还原、默认关闭开关、隔离测试），并逐项满足专项文档第 8 节约束与第 9 节验收清单；**§9.13 的 F1–F4 已完成且验收门禁全部通过**（未通过前不得以“代码就绪”宣称接管可用）。验证阶段完成：Windows 真实 Free 双窗口、8 组协议、高级能力、TAB、Agents Window、远程 relay、工具链、checkpoint、恢复和诊断矩阵均有明确结果。macOS/Linux 以“默认兼容，待用户反馈验证”发布。


### 9.13 接管失效根因与修复施工单（2026-12-28 新增，先于一切功能补强）

> 事实与证据见 [`cursor-takeover-root-cause-zh.md`](./cursor-takeover-root-cause-zh.md)。本节只规定修复要求和验收门禁，不重复源码细节。施工代理必须先复读根因文档和现有源码，再按 F1→F6 顺序修改；每次改动后运行最小验证并更新台账数字。

**根因速览**：
- RC-1 `account_intercept` 是死代码：`router()` 只挂 13 条显式路由，其余进入 `dispatch_fallback → runtime::dispatch → forward_response`，而 `forward()` 无任何引用，Q11 响应层（Ultra 模拟、Stripe 档案、Free 缓存、账号/用量 RPC）全部不可达。
- RC-2 客户端模型锁定的直接触发点：Cursor 3.36.4 在 Free 用户打开模型选择器时执行 `refreshMembership() → fetchFullStripeProfile(/auth/full_stripe_profile) → storeMembershipType(响应.membershipType)`；该请求因 RC-1 被原样透传官方 `free`，使选择器进入 `confirmed-free / locked_picker`（`Upgrade to unlock more models`）。
- RC-3 Cursor 3.36.4 新版 Agent 使用 WebSocket `GET /agent/v1/run`（`rpc:"agent-run"`, `featureGate:"nal_websocket_client"`, `run_inference_websocket_client:{enabled:false}`）；代理日志 66 次升级后 68 条 `Failed to handle WebSocket error=HTTP error: 404 Not Found`，`BidiAppend`/`RunSSE` 为 0；网关 `router()` 无此路由且 `axum = "0.7"` 未启用 `ws` feature。
- RC-4 模型目录合并本身字段号已对齐（`model_names=1`/`models=2`，AvailableModel 各字段与客户端 proto 一致），但客户端 `computeAvailableDefaultModels()` 优先级为 `privateInferenceCatalog`（非 off 且 ready） → `llmGatewayHelperCatalog()` → 持久化的 `availableDefaultModels2`（AvailableModels 响应） → 内置默认；若前两者激活则完全绕过合并结果，且 `modelPickerDisplayConfiguration.lockedSelection` 会覆盖显示。

**修复项与完成标准**：
1. **F1（P0，Q11 可达）**：将账号响应层接入真实分发链（推荐：`runtime::dispatch()` 的 fallback 顶部统一判断 `account_enabled()` 后调用 `account_intercept`；或把 `router().fallback(forward)` 作为唯一入口并让 `runtime::dispatch` 默认分支也走 `forward`；不要保留两条并行绕过路径）。判定表必须逐项覆盖：POST `GetEmail`、`GetUserMeta`、`GetMe`、`GetTeams`、`GetUserProfile`、`GetCurrentPeriodUsage`、`GetUsageLimitStatusAndActiveGrants`（本地虚拟 token 直接本地 Ultra；真实 token 且 Free 已确认缓存 5 分钟内本地 Ultra）；GET `/auth/stripe_profile`、`/auth/full_stripe_profile`（本地 token 本地 Ultra；真实 token 先透传观察 `membershipType`，`free` 写缓存并替换为本地 Ultra，`pro`/`ultra`/`business` 原样透传并清缓存；5xx 且已确认 Free 用缓存兜底；401/4xx 不兜底）；开关关闭时全部原样透传。补 mock 上游单测覆盖开关 × token 类型 × 接口 × 5xx/401；移除或恒引用 `forward()` 死代码。
2. **F2（P0，Free 选择器解锁）**：F1 生效后验证 `refreshMembership` 拿到本地 `membershipType=ultra`；保留 CORS 头与 `Origin`；在接管/停用与诊断中记录 `account_intercept` 命中计数（脱敏，不记 token）；按现有 `restartHint` 提示重启 Cursor。真机两窗口复测：打开模型选择器不再显示 `confirmed-free` 锁定。不得修改官方额度/账单，不得把模拟读数写入用量页。
3. **F3（P0，`/agent/v1/run`）**：先测量（代理日志记录 `upgrade_status`，不记 payload），再二选一实现：A. 为 `router()` 增加 `/agent/v1/run` WebSocket 升级处理（开启 `axum` 的 `ws` feature 或 `axum::extract::ws::WebSocketUpgrade`，本地模型复用 `drive_local_run` 事件流并按 `agent-run` proto 帧编解码；官方模型透传或按原策略回退；断开清理 `RunHub`）；B. 在 Statsig 覆盖中关闭/调整 `run_inference_websocket_client` 与 `nal_websocket_client`，让客户端回退到既有 `BidiAppend`+`RunSSE` 并在真机验证本地流式。必须补 WS 握手/升级 mock 上游测试，并确保原 Connect 流测试不回归、日志中 WebSocket 404 归零。
4. **F4（P1，模型可见性）**：真机抓包核对 `AvailableModels` 响应与客户端 `availableDefaultModels2` 持久化值，确认合并条目未被 `privateInferenceCatalog`/`llmGatewayHelperCatalog` 覆盖；核对 `is_hidden`、`visible_in_routed_model_view`、`named_model_section_index`、`model_picker_badges[].variant` 等字段；不得通过隐藏官方模型绕过 Free 锁定。
5. **F5（P1，CA 可用性非根因）**：顶栏「接管 Cursor」在 `!status.caTrusted` 时直接进入证书安装或提供可点击的“去安装证书”，不能只弹 toast；设置 → 应用配置 → Cursor 可显示只读 CA 状态/安装入口；保留 `blockedByCa` 未 Ready 不启动网关门禁。
6. **F6（P2，运行时可观测性）**：确认 `takeover.rs::start_runtime()` 构造 `AppState::new` 时是否未 `.with_db(...)` 注入数据库；若 `state.db=None` 导致 `proxy_request_logs` 无 Cursor 记录，必须注入并验证 `app_type="cursor"` 真实日志落库。诊断中可观测 `account_intercept` 命中、`agent/v1/run`、WebSocket 404 计数。

**验收门禁（F1–F4 全部通过前不得宣称接管可用）**：
- `cargo +stable test --lib cursor_gateway` 全绿（当前基线 99 passed / 0 failed / 1 ignored），新增 F1/F3 用例；`pnpm typecheck` 通过。
- 日志：接管期间 `/auth/full_stripe_profile` 命中网关且对真实 Free 返回本地 `membershipType=ultra`（脱敏仅记命中）；真机 Free 账号普通 IDE 与 Agents Window 模型选择器不锁定、能看到并选中本地模型。
- 日志：`/agent/v1/run` 不再出现 `Failed to handle WebSocket 404`，或 Statsig 回退后出现 `BidiAppend`/`RunSSE` 本地流式并写入 `proxy_request_logs.app_type="cursor"`、`request_source=byok`。
- 副作用：关闭接管后 `state.vscdb` 与 `settings.json` 完整还原，官方 Free 状态恢复；未把模拟读数写入用量/账单/日报；未改 `http.noProxy`、未改 `disableHttp2`；未知/Auto/官方模型走官方透传并在日志区分 `byok`/`cursor_official`。

