# Cursor 账号状态注入（Q11）专项说明

**状态：Q11 已确认选择 B（完整实现），纳入第一阶段施工范围。** 本文记录源码事实、能力边界、工程约束与验收清单，作为施工依据；不是已实现功能，也不是验收报告。能力本身默认关闭、需用户显式开启，并必须可完整还原。

- 事实来源：`https://github.com/chuzhongyun/crbyok` 标签 `v2.0.7` 的源码归档（下载解压到本机临时目录逐文件核对，2026-12-27）。
- 取证方式：完整读取 `server/src/local_app/account.rs`、`server/src/cursor/services/account.rs`、`server/src/cursor/services/entitlement.rs`、`server/src/cursor/services/analytics.rs`、`server/src/local_app/actor.rs`、`server/src/api/cursor/handlers.rs`、`crates/cursor-wire/src/routes.rs`，并在整包内全文检索 `cursorAuth/`、`stripeMembership`、`state.vscdb`、`local_token` 等标识。
- 许可与实现边界：crbyok 自 v2.0.5 起为 PolyForm Noncommercial 1.0.0。本文只写行为需求和独立测试，不复制其代码、文案或图标；CC Switch 若实现，必须独立编写。

## 1. 结论摘要

1. 该机制由**两个同名文件**分担两条互不重叠的路径：`local_app/account.rs` 写入 **Cursor 本地 SQLite**；`cursor/services/account.rs` **不写库**，只在本地 MITM 代理上对账号/用量/Stripe 接口返回伪造的 `ultra`/`active` 响应。
2. 本地写入是**条件注入**：仅在 `cursorAuth/accessToken` 缺失、为空或等于虚拟 token 时才写；真实账号登录时**完全不碰数据库**。
3. 对**真实 Free 账号**的 Ultra 伪装发生在**响应层**，不改变数据库，因此 Cursor 服务端看到的仍是 Free 账号。
4. **不改官方额度**：官方模型请求由代理原样转发并携带真实 `Authorization`，额度仍由官方服务端按真实套餐判定。
5. 上游实现**在关闭接管时不还原**注入状态，属明确缺口；CC Switch 若实现必须补齐。

## 2. 本地数据库写入

### 2.1 目标文件

| 平台 | 路径 |
| --- | --- |
| Windows | `%APPDATA%\Cursor\User\globalStorage\state.vscdb` |
| macOS | `~/Library/Application Support/Cursor/User/globalStorage/state.vscdb` |
| Linux | `$XDG_CONFIG_HOME/Cursor/User/globalStorage/state.vscdb`，未设置时回落 `~/.config/Cursor/User/globalStorage/state.vscdb` |

写入前会创建父目录；数据库不存在时以 `create_if_missing` 新建；表结构为 VSCode 风格的键值表（`ItemTable`，`key` 唯一，`value` 为 BLOB）。写入在**单个事务**内以「插入或替换」完成。

### 2.2 写入内容

| 键 | 值 | 用途 |
| --- | --- | --- |
| `cursorAuth/accessToken` | 虚拟 token（见第 3 节） | 客户端视为已登录 |
| `cursorAuth/refreshToken` | 与 accessToken 相同的值 | 占位；官方刷新会失败 |
| `cursorAuth/cachedEmail` | `cursor@ai.com` | 设置页显示的身份 |
| `cursorAuth/cachedSignUpType` | `Google` | 注册来源显示 |
| `cursorAuth/stripeMembershipAuthId` | `cursor-local-user` | 会员归属标识 |
| `cursorAuth/stripeMembershipType` | `ultra` | 客户端套餐类型 |
| `cursorAuth/stripeSubscriptionStatus` | `active` | 客户端订阅状态 |

### 2.3 条件判定（关键约束）

注入前读取 `cursorAuth/accessToken` 的文本值，仅当以下任一成立才继续写入：

- 该键**不存在**（本机从未登录，即虚拟账号场景）；
- 该值**为空或纯空白**；
- 该值**恰好等于虚拟 token**（重复启用时修复被改写过的会员字段）。

否则（存在非空且不等于虚拟 token 的真实登录态）**立即返回，一个字节都不修改**。这是「与官方账号并存」的技术底线，也是任何独立实现必须复刻的行为要求。

> 因此该函数**不做**「有真实账号时改 ultra」。真账号的 Ultra 伪装走第 4 节的响应层路径。

## 3. 虚拟 token 形态

- 结构为三段式 `header.payload.subject`：header 为固定 JSON 的 base64url；payload 为固定 JSON 的 base64url（`sub`、`email`、`type=session`、`iss=cursor-client`、`scope=openid profile email`、`exp=4070908800`，即 2099-01-01）；第三段直接写字面量 `cursor-local-user`。
- **确定性**：无随机数、无时间戳、无密钥，每次生成结果完全相同。因此本地代理可直接用字符串相等判断「这是本地虚拟 token」并据此分流。
- **不是合法签名 JWT**：第三段不是 HMAC 值。它只在本机代理的比对中有意义；发到 Cursor 官方服务器必然鉴权失败。
- `exp` 实际不设过期；`refreshToken` 同样是假值，客户端若真去官方刷新会失败并退回登录流程。

## 4. 响应层：对真实 Free 账号的 Ultra 伪装

本地代理拦截以下 Cursor 接口，按请求头 `Authorization` 分两支：

- `AuthService/GetEmail`、`AuthService/GetUserMeta`
- `DashboardService/GetMe`、`GetTeams`、`GetUserProfile`
- `DashboardService/GetCurrentPeriodUsage`、`GetUsageLimitStatusAndActiveGrants`
- `GET /auth/stripe_profile`、`GET /auth/full_stripe_profile`

**分支 A：`Authorization` 等于虚拟 token。** 全部本地伪造，不转发。身份返回 `cursor-local-user` / `cursor@ai.com` / 非企业用户；套餐返回 `membershipType=ultra`、`individualMembershipType=ultra`、`subscriptionStatus=active`、`lastPaymentFailed=false`；用量返回 `included/remaining/limit = 20000`（分，即 $200）、`total_spend=0`、`display_message` 为「Ultra plan active」、计费周期为过去 30 天至 10 年后；限额状态返回 `is_in_slow_pool=false`、`can_configure_spend_limit=true`、`allowed_model_ids/tags` 为空（不做模型白名单）。

**分支 B：真实官方 token。** 身份类接口原样转发官方，因此真实账号的邮箱与身份保持真实。三个接口另有逻辑：

1. 先转发官方 Stripe 档案接口；
2. 若成功且响应 `membershipType` 恰为 `free`，记入**免费权益缓存**（按 token 的 SHA-256 记录，TTL 5 分钟，明确排除虚拟 token），并**丢弃官方 free 响应**，改返回本地 `ultra` 档案；
3. 缓存有效期内，周期用量与用量限额两个接口也直接返回本地 Ultra 数据；
4. 官方此刻网络失败或返回 5xx 且该 token 已确认 free 时，同样回退本地 Ultra；4xx/401 **不**兜底；
5. 若会员类型为 `pro`/`ultra`/`business` 等非 free，则清除缓存并**原样透传**官方响应。

**重要边界**：分支 B 的伪装只存在于本地代理的响应里。数据库未被修改，官方服务端记录的账号仍是 Free。客户端界面显示 Ultra（或 $200 额度）属于本地显示，不构成账号升级。

## 5. 触发时机与清理缺口

- **触发**：写入代理设置前调用一次条件注入；「启用接管」和「启动后自动恢复」都会走到这里，即每次开启或恢复都会重新检查并修复本地账号状态。
- **缺口**：关闭接管只还原 `settings.json` 与中继文件，**没有任何还原 `state.vscdb` 的逻辑**（与 `settings.json` 有 journal 还原形成对比）。注入过的 `ultra`/`active` 与虚拟 token 会留在库里，直到用户重新登录或手工清理。
- **CC Switch 的要求**：若实现该能力，必须同时实现写入前快照、journal、三路比较还原和「关闭接管/卸载/崩溃恢复」时的状态回落，不允许出现上游这种不可回收的残留。

## 6. 能力边界（必须写进任何对外说明）

1. **不改变官方额度**。官方模型（含 Auto、未知模型）由代理原样转发并携带真实 `Authorization`；额度与限流由官方服务端按真实套餐判定。第三方模型走本地 BYOK，与官方额度无关。
2. **真实账号额度耗尽时，官方模型仍然报无额度**，即使界面显示 Ultra。这是预期行为，不得宣传为「解除额度限制」。
3. **虚拟 token 无法通过官方鉴权**。任何未被拦截、最终落到通用转发的官方路由都会收到 401。虚拟账号模式只对本地 BYOK 链路与被拦截的账号/用量/功能接口有意义。
4. **不适用于官方直连 TAB、依赖官方鉴权的功能**。这些功能在无真实账号时不可用。

## 7. Q11 决策：已选 B（完整实现）

用户于 2026-12-27 书面确认选择 **B（完整实现）**，即同时实现：

1. **条件注入** Cursor 本地 `state.vscdb`（虚拟账号场景，真实登录态不覆盖）；
2. **响应层 Ultra 伪装**（对真实 Free 账号，按 token 哈希缓存，非 free 透传）；
3. **免费权益缓存**（SHA-256 + 5 分钟 TTL + 5xx 兜底 + 非 free 清缓存）；
4. **可完整还原**（关闭接管、切回官方、卸载、崩溃恢复均回落，上游没有此能力，为本项目新增要求）。

选项 C（仅虚拟账号）不采用，因为用户要求同时覆盖「无账号可用」与「真实 Free 账号界面显示 Ultra」两种场景。下表中 A/C 保留作为背景；当前执行口径为 B。

| 选项 | 内容 | 后果 | 当前状态 |
| --- | --- | --- | --- |
| A | 不实现账号状态注入，只做真实账号下的本地路由与自有模型。 | 未登录用户无法使用对话；真实 Free 账号界面仍显示 Free。 | 未采用 |
| **B** | 完整机制：条件注入 + 响应层伪装 + 免费权益缓存 + 关闭时还原。 | 无账号可用（本地 BYOK）；真实 Free 账号界面显示 Ultra；**官方额度不变**。 | **已确认，纳入施工** |
| C | 只实现虚拟账号，不对真实 Free 账号做响应层伪装。 | 解决「没有账号也能用自有模型」，不改真实账号显示。 | 未采用 |

### 7.1 选择 B 后的三项前置确认（随施工并行完成，不阻塞编码）

1. **条款核实**：该行为是否违反目标产品当前有效的服务条款，以官方条款原文为准，不由本仓库代为判断；结论记入发布说明。
2. **分发合规**：不捆绑 crbyok 二进制、受限代码或受限资源；本能力**默认关闭**，不作为发行版默认开启项；代码独立编写。
3. **用户告知**：开启前一次性说明「这是本地显示修改，不增加任何官方额度」，界面持续标注「本地模拟」，关闭即还原。

### 7.2 不可越界的红线（选择 B 后依然成立）

- **不得**修改、代充或绕过官方计费与额度判定；官方模型一律携带真实 `Authorization` 转发。
- **不得**把本地伪造读数写入用量页、账单页、调用明细、日汇总、导出报表或遥测。
- **不得**在真实登录态下改写 `state.vscdb`（逐键零改动是硬性验收项）。
- **不得**宣称「解除额度限制」「免费获得 Ultra 权益」等表述；对外文案只能描述为「客户端本地面板模拟」。

## 8. 选择 B 后的工程约束（最低要求）

1. **隔离与备份**：所有实验与测试使用临时配置目录；禁止在测试构建中解析真实用户路径（参照本仓库已发生的 `catalog.json` 测试污染事件，见 `docs/cursor-crbyok-acceptance-zh.md` 第 3 节）。写入真实库前必须做文件级快照。
2. **条件注入**：必须完整复刻第 2.3 节的三种写入条件与「真实 token 不覆盖」判定，且判定在**同一事务**内读取与写入，避免与客户端并发写冲突（设置 busy timeout）。
3. **可还原**：写入内容与原始值写入 journal（键、原值、写入值、时间、目标文件摘要）；关闭接管、切换回官方直连、应用卸载和崩溃恢复都必须走还原路径；三路比较（原值 / 最后写入值 / 现值）冲突时保留用户值并报告。
4. **默认关闭 + 显式开启**：能力必须有独立开关，默认关闭；开启时给出一次性说明；关闭时立即还原。
5. **界面标注**：显示套餐来源为「本地模拟」，与官方真实套餐分开；不得把本地伪造读数写入用量页、账单页或任何对外报表。
6. **日志与诊断**：只记录键名与变更结果，不记录 token 值；诊断导出不含任何账号标识。
7. **测试**：单元测试用临时 SQLite；至少覆盖「不存在 / 空 / 等于虚拟 token / 真实 token」四种判定、还原冲突、崩溃后恢复、并发写入。集成测试不得触碰真实 `%APPDATA%\Cursor`。
8. **回滚**：作为独立提交，可单独回滚；回滚时执行一次还原再删除代码。

## 9. 选择 B 后的验收清单

| 场景 | 必须观察到的结果 |
| --- | --- |
| 本机从未登录 Cursor | 注入后客户端显示已登录；第三方模型对话可用；官方模型报鉴权失败 |
| 本机已登录真实 Free 账号 | `state.vscdb` 未被修改（逐键比对）；界面显示 Ultra；官方模型按真实额度计费 |
| 本机已登录 Pro/Ultra 账号 | 完全透传官方响应，无任何改写 |
| 关闭接管 | `state.vscdb` 与受管设置均还原；三路比较冲突时保留用户值并报告 |
| 崩溃/强制结束 | 下次启动先处理遗留状态，不重复写入、不丢原始值 |
| 官方接口 5xx / 断网 | Free 账号在缓存有效期内回退本地 Ultra；过期后按官方结果处理 |

## 10. 与现有文档的关系

- `docs/cursor-integration-plan-zh.md`：第 2.1 节引用本文事实；第 9.1 节记录 Q11 决策（B）；第 9.10 节增加验收行；第 9.11 节提示词增加执行约束。
- `docs/cursor-crbyok-acceptance-zh.md`：第 5 节记录账号层的对照结论（CC Switch 当前未实现，Q11 选 B 后进入施工）。
- 本文不改变「不把本地显示当作账号升级」「不新增第二套用量系统」等既有原则；它界定选择 B 后「做到什么程度、边界在哪」。
