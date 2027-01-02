# TokenOwl 多维度代码审计报告（2026-11-01）

审查技能：`code-review`、`security-audit`（guidance 模式，聚焦安全面）、`frontend-product-ux-audit`、`better-*` 系列（上一批次已加载并沿用其标准）。
审查范围：全仓库。证据等级区分 **Observed**（实机/运行时验证）、**Code-confirmed**（源码确认）、**Likely**（推断，标注验证方式）。安全审计为 guidance 模式的聚焦审查，非完整六阶段渗透审计。

---

## 1. 总评

架构骨架健康：Rust 独占持久化/凭据/网络，IPC 只传语义命令与 DTO；传输层集中唯一（拒绝重定向、显式禁代理、流式大小上限、敏感头脱色）；凭据走 OS keyring + `Zeroizing`；测试覆盖（vitest 164 / e2e 110 / cargo 322）真实且分层。**主要短板不在已建成的部分，而在"长跑场景"与"失败长尾"**：密钥失效后的恢复路径缺失、无额度能力供应商的预期管理、结构化错误缺失导致的可操作性上限，以及企业代理用户被完全锁死。

## 2. 供应商配置的 UX 障碍与死路（用户目标重点）

### P1-1 无密钥更新/重授权路径 —— 密钥失效即死路
- **Evidence (Code-confirmed)**: `commands/mod.rs` 仅有 `accounts_create` / `accounts_delete` / `accounts_refresh`；全仓无 `update_credential` / reauth 路径。密钥被吊销或过期后，适配器持续报 `AuthExpired`，账户行停留在错误态。
- **用户后果**: 唯一恢复方式 = 删除账户重建 —— `history_points` 级联清空，30 天用量统计与耗尽预测基线全部丢失。
- **方向**: 新增 `accounts_update_credential` 命令（复用 `persist_new_account` 的 keyring 写入 + 校验 + 回滚模式），行错误态提供"更新密钥"动作；重建不删户。

### P1-2 无额度能力供应商的预期管理缺失
- **Evidence (Observed + Code-confirmed)**: OpenAI 纠正为 L2（仅模型目录）、Qwen 为 L1 后，用户添加账户会**永远**得到空数据，行内只显示"该账户已连接，但接口没有返回可识别的额度字段"。用户无法区分"故障等待恢复"与"该供应商本来就不提供"。
- **方向**: 选择器中对 L1/L2 供应商显示"仅模型目录，无额度查询"说明徽标；该类账户的空态文案按供应商固定为"此供应商不提供密钥级额度查询"而非通用失败措辞。

### P2-3 LAN 同意框不记忆目标
- **Evidence (Code-confirmed)**: `lan_consent_begin` 每次创建都会为该 URL 签发一次性 token；多网关用户每建一个本机账户都要重新确认。
- **方向**: 设置级"已信任的本机地址"列表（显式管理、可撤销），保持一次性令牌的安全语义。

### P2-4 每次首刷失败的原因在设置流程中不可见
- **Evidence (Observed)**: 创建时的首刷失败只进 tracing 与行错误态；表单侧"已连接"提示后用户需自行去概览看错误。
- **方向**: 创建结果内联携带首刷结果摘要（成功/失败原因类别）。

## 3. 后端接口设计与前后端通信

- **正面**: 16 个语义命令、camelCase↔snake_case 由契约测试钉住（`bridge-contract.test.ts`）；`ProviderResponse` 故意不实现 serde，杜绝原始 payload 跨 IPC。
- **P1-4 IPC 错误契约是裸 `String`**: `Result<T, String>` 让 UI 无法按错误类别分支（如 `AuthExpired` → "更新密钥"、`RateLimited` → 显示重试时间）。内部已有 `CommandError` 枚举与稳定 code，只差序列化。
  - **方向**: 错误 DTO 增加 `code` 字段（保持文本面向人），前端按 code 分支。
- **P2-5 `accounts_refresh` 返回全量列表**: 负载随账户数线性增长；>50 账户时可观测。方向：返回 `{ refreshedId, results }` 增量或让前端以事件驱动更新（`quota:updated` 已存在）。
- **P3-6 事件通道缺少类型契约**: `quota:updated`/`notification:enqueue`/morph 事件的 payload 由约定维护，`bridge-contract` 已覆盖名称与 MorphAnchor 字段；后续可把事件 payload 类型集中到 `lib/morph.ts` 式的单一来源。

## 4. 数据流与状态管理

- **正面**: 每视图独立 useState（无全局 store，符合 AGENTS.md）；偏好乐观更新 + 失败回滚；快照集原子替换 + 历史保留窗口清理；双 webview（Bubble/Dashboard）经 `quota:updated` 同步（本会话 F17 修复后实测双向）。
- **P2-7 通知相对时间的全局 tick**: `NotificationSection` 每 30s 更新 `now` state，通知列表整体重渲染。方向：`now` 下推到行组件或把相对时间改为低频 Intl 格式。
- **P3-8 设置面板 `validateInput` 读取 `document.getElementById`**: `SetupForm.tsx:202-207` 绕过 React 受控状态读 DOM。方向：端点值已在 state 中，直接校验 state。
- **P3-9 通知去重与清理队列**（`notifications/mod.rs`）与 `credential_cleanup_pending` 持久队列设计良好（正面确认）。

## 5. 网络安全（聚焦审查）

- **正面（全部 Code-confirmed）**: 传输层单点收口（`HttpClient::send_capped`：Content-Length 预检 + 流式逐块计数上限）；重定向全局拒绝（凭据头不泄漏到第二跳）；显式禁用环境代理（行为确定可测）；敏感头（authorization/x-api-key/cookie/set-cookie）请求日志脱色 + 响应映射直接丢弃；错误文本恒定、不回显 URL；凭据 `Zeroizing` + keyring 原生后端；CSP `default-src 'self'; script-src 'self'`（仅 style unsafe-inline、img data:）；窗口能力最小化；LAN 目标 fail-closed 分类 + 一次性同意令牌。
- **P2-10 企业代理用户被锁死**: `proxy: None` 显式忽略 `HTTP_PROXY`（`networking/mod.rs:27-32`）。这是刻意的确定性设计，但副作用是内网代理用户**完全无法使用**。
  - **方向**: 设置页显式代理输入（用户主动 opt-in 即保留确定性；值仅存内存或 keyring）。
- **info-11**: `style-src 'unsafe-inline'` 为 motion/react 内联样式所需，属常见取舍；如要收紧需迁移到 CSS 变量方案，收益有限。
- **info-12**: 更新器已签名（release 工作流），密钥轮换有密码保护。

## 6. 性能效率

- **正面**: SQLite WAL；每账户单飞 `RefreshLease` 防并发重刷；刷新按 wave 分批；退避 cap 15min + 抖动 + `Retry-After` 优先；响应大小上限流式执行（不缓存全量）。
- **P3-13**: `upsert_snapshot_set` 每次刷新全删全插快照（按账户），快照集小（个位数指标）无碍；若未来指标数增长，可改 diff-upsert。
- **info-14**: 前端 recharts 面积图仅在有数据的 30 天趋势渲染，懒加载于详情页——无感知性能问题。

## 7. 供应商网络请求与接入架构

- **正面**: 三协议适配器（OpenAI 兼容/Anthropic/Gemini）统一 `ProviderAdapter` trait；账户配置经 `FetchContext.config` 传递修正了占位符构造的目标错误（有注释与测试）；Anthropic 限流响应头 → 窗口化快照（官方字段、未知跨度不发明）。
- **P2-15 适配器选择按 `provider_id` 前缀字符串路由**: `refresh_account` 以 `starts_with("anthropic:")` / `"gemini:"` 分派。新增第四协议时需改两处（路由 + 注册），易漂移。方向：在 providers 表的 config 里落 `api_format` 字段并按其路由。
- **info-16**: `FieldMappings.role/metrics` 已支持单响应多指标；manifest 模型与 `to_config` 边界有注册校验兜底。

## 8. UI/UX 品味与最佳实践方向（better-* + frontend-product-ux-audit）

- **正面**: 通知设置披露头（chevron + 状态摘要）与分组（上一批次重构）；QuotaMetric 额度类型自适应卡片；供应商品类胶囊 + 变体列表（popover 语义、外点关闭）；错误聚焦与内联校验（opt-out 原生气泡的取舍有注释）。
- **P2-17 `criticalOnlyHelp` 硬编码"额度低于 10%"**: 阈值可配置（`lowQuotaThreshold`），文案必然漂移。方向：模板化引用当前阈值。
- **P2-18 能力矩阵行数与设置页供应商数双入口**: 矩阵（14 行 mock/31 native）与选择器列表并存，用户在两处看到不同供应商集合（矩阵含"规划中"行）。方向：矩阵作为选择器的"能力说明"折叠视图而非平行列表。
- **P3-19 历史页 30 天趋势在空数据下只显示 `noData`**：可与耗尽预测 hint 合并为"从今天开始积累"的正向空态（已有部分文案）。
- **P3-20 Bubble 尺寸 56×56 对高 DPI 多显示器场景的坐标换算已处理（`persist_bubble_position` snap-to-edge）**，多显示器运行时验证仍受硬件限制（沿用既有边界记录）。

## 9. 路线图（按影响排序）

| 优先级 | 事项 | 涉及 | 验收 |
|---|---|---|---|
| P1 | 密钥更新命令 + 行内"更新密钥"动作 | `commands/mod.rs`、`AccountRow` | 失效密钥不删户即可恢复；历史保留 |
| P1 | IPC 错误 DTO 携带 `code` | commands + tauri.ts + UI 分支 | AuthExpired 可编程识别 |
| P1 | L1/L2 供应商预期文案（选择器 + 空态） | SetupForm、copy、AccountRow | OpenAI 账户空数据不再像故障 |
| P2 | 显式代理设置 | settings 表 + HttpClientConfig | 代理用户可用且默认行为不变 |
| P2 | LAN 目标信任列表 | settings + consent 流程 | 二次创建不再弹窗且可撤销 |
| P2 | `criticalOnlyHelp` 阈值模板化 | copy | 改阈值后文案同步 |
| P3 | api_format 入库替代前缀路由 | storage + scheduler | 新协议零改路由 |
| P3 | 通知 now 下推 / 受控校验 | NotificationSection / SetupForm | 减少重渲染与 DOM 读取 |

## 10. 验证矩阵与诚实边界

| 维度 | 状态 |
|---|---|
| 代码质量/接口/数据流/状态 | Code-confirmed（逐文件阅读 + 会话内实机操作） |
| 网络安全 | Code-confirmed（聚焦审查，非完整渗透审计；未做模糊测试/依赖 CVE 扫描） |
| 供应商配置 UX | Observed（本会话多次原生驱动该流程）+ Code-confirmed |
| UI/UX 方向 | 部分渲染验证（原生截图），窄窗/200% 缩放由 e2e 覆盖 |
| macOS/多显示器 | 维持既有未验证边界 |

## 11. 依赖审计记录（2026-11-05）

每周 `Dependency Audit` 工作流在 v1.5.0 上报出两个失败：Rust 侧 `zip 4.6.1`
高危（RUSTSEC-2026-0429，`ZipArchive::extract` 对大尺寸符号链接条目中止进程）
与前端侧 `decode-uri-component <=0.5.0` 高危（GHSA-qr28-fpjm-wq7f，百分号解码
二次复杂度 DoS）。

### 已修复

| 项 | 修复 | 说明 |
|---|---|---|
| zip 高危 + 三条旧忽略 | `tauri-plugin-updater` 2.12.0→2.14.1（首个依赖 `zip ^9` 的 2.x），连带 tauri 全家 2.11.6→2.12.5，zip →9.2.2 | `.cargo/audit.toml` 三条 zip 忽略按其自述复评策略移除；quick-xml 两条保留（plist 仍钉 quick-xml 0.38） |
| MSRV | `rust-version` 1.88→1.90（README 同步） | tauri 2.12 全家声明 1.90；v1.4.0 为 `time` 链提 1.88 已有先例 |
| decode-uri-component | 0.5.0→0.5.1 | `query-string@9.5.1` 本就允许 `^0.5.0`，范围内浮动 |
| `@tauri-apps/api` | 2.11.1→2.12.4 | tauri 2.12.5 升级时漏掉的配套项：dev 启动时报主/次版本不匹配警告 |
| `@lobehub/icons` | 5.23.0→5.23.1 | 5.x 线内末版 |
| katex 低危（GHSA-238p-pmpm-9mq7） | `pnpm-workspace.yaml` overrides 统一到 `^0.18.10` | `micromark-extension-math@3.1.0`（上游最新）仍钉 `katex ^0.16.0`，范围外 override 是唯一路径；katex 从不进入打包产物（`dist/assets` 检查为空），override 后树中只余单份 0.18.10 |
| async-executor yanked | 1.14.0→1.14.1 | 锁文件引用已撤回版本，补丁版一条命令可达 |
| dev 启动间歇挂起 | `tauri.conf.json` devUrl/beforeDevCommand 对齐 `127.0.0.1` | Node 17+ 对 `localhost` 的双栈解析顺序不定，vite 可能只绑 `[::1]` 而 tauri 侧连 IPv4（SYN_SENT 挂起）；e2e 一直显式用 `127.0.0.1` 所以从未触发 |
| 本地 e2e 间歇挂/败 | 无代码问题（干净 HEAD 复现） | 多次 `pnpm install` 使 vite optimizeDeps 缓存失效后，Windows 冷优化首载会拖过 global-setup 的 `networkidle` 30s 或拖慢 dock 点击用例；预热一次真实加载即恢复。CI 干净环境不受影响。遇到时先预热再怀疑代码 |

### 留存（明确留到下一阶段或上游）

| 项 | 去留判定 | 理由 |
|---|---|---|
| 6 条 warning（proc-macro-error、unsafe-libyaml、zbus_names/zvariant/zvariant_derive、glib unsound） | 留 | `cargo audit` 退出码 0，不失败；全部是 Linux 目标或构建工具链传递依赖，修复需要 notify-rust / tauri / GTK 绑定上游发版；Windows 构建不编译这些目标 |
| `@lobehub/icons` 6.x（自含 `katex ^0.18` 且不再依赖 ui） | 留到下一阶段 | 主版本跳跃；31 个内置供应商品牌图标经它渲染，需要逐图标视觉回归后才可升级，不宜混入依赖安全热修 |
| 悬浮球展开/折叠实机复验 | 本轮完成 | wry 0.55→0.57、window-vibrancy 0.6→0.8、tray-icon 0.24→0.25 全部是窗口栈，恰是 morph 路径触碰的层，属"应验尽验" |

### 验证

`cargo audit` 0 漏洞退出（仅余 6 条上游阻断的 allowed warning）/ `pnpm audit --prod --audit-level high` 静默退出；
cargo fmt --check 干净、cargo test 402 passed（14 个套件）、clippy `--all-targets --all-features -D warnings` 0 错误；
pnpm typecheck 0、vitest 194 passed（23 文件）、`pnpm build` 成功、Playwright 127 个用例按 CI 配置（retries=1）运行 126 passed + 1 flaky（dock 键盘用例，重试即过，属 §11 记录的 Windows 冷启动抖动）。
真实桌面冒烟仍按 §10 清单执行；本轮新增功能只经 webview e2e 与 loopback 集成测试验证。

## 12. 功能闭环修复与能力升级（2026-11-16）

依据《TokenOwl_Agent_Development_Plan.md》执行的一轮完整实现。审计基准为本轮开始时的 main；所有结论以当前代码为准。

### 已实现（按提交）

| 提交 | 内容 |
|---|---|
| 1e8c793 | model-only L2 供应商经 models 探测给出健康结论（OpenAI-compatible 适配器 + UI 文案 + 11 个 mock-server 集成测试） |
| 3f7af51 | reset endpoint 真实请求/解析/合并：rfc3339 / unix_seconds / unix_millis 三种声明格式，窗口绑定或账户级独立卡片，失败不抹除兄弟数据 |
| 1a4848a / 022fbf7 | 候选 Key 先验证后提交（一次性候选引用 + 三协议 probe + 四态结果 + UI 仅验证成功才关对话框）；Windows 测试二进制补挂 Common-Controls 清单（comctl32 TaskDialogIndirect 入口点问题根因） |
| 3218193 | 历史保留期 90→365 天，与 26 周热力图对齐；保留边界精确测试 |
| 92d7888 | RefreshDiagnostics DTO（稳定码/HTTP 状态/端点归属/时间戳）；首刷区分“已保存/已验证”；错误类别逐类文案 |
| 952cbb1 / 632152d | README 供应商表由清单生成 + 漂移测试；修正 29→31、OpenAI L2 / OpenRouter L3；capability 增加 lastVerifiedAt 字段 |
| bb7316c | 后台刷新节奏遵循各供应商 default_refresh（60 秒下限、全局节奏上限） |
| （并发提交） | 独立端点每账户最多 3 路并发、按声明顺序合并；400ms×2 延迟夹具证明总耗时 ≈ 单端点而非串行 |
| 8a3ceb4 | 本地 Agent 使用量（Claude Code 已实测 schema；Codex 按文档格式实现并标注未核验）：opt-in、只读、限定目录、幂等去重（migration 0005）、与远端额度分域 |
| 561a411 / da3b906 | 历史导出 CSV/JSON 到应用数据 exports 目录（RFC 4180 转义；不含凭据；目录只保留最近 20 个导出文件，从不删除非导出文件） |
| 30bedb8 | rusqlite 0.32→0.43（libsqlite3-sys 0.40）修复 RUSTSEC-2026-0459 捆绑 SQLite CVE；u64 绑定/读取点改为 i64 转换；rustix 1.1.6 清除其 soundness 警告 |
| 97d23f3 | Codex 解析改为 `last_token_usage` 逐轮增量（累计 total 会重复计数），支持 cumulative-only 差分与 `turn_context` 模型；两来源增加文件级增量 cursor（路径哈希 + head/anchor 指纹，路径不入库），半行等待换行后再读 |
| 328f306 | 每账户刷新计划：provider 默认间隔、用户 1/5/10/15/30 分钟上限、失败退避与可选自适应（低额度/临近重置最多减半，2 小时空闲最多加倍）；账户行/详情显示下次计划刷新 |
| a48e886 | 社区清单 `schemaVersion`（缺省=1，未来版本拒绝）、仅 `api_key`、未知字段与映射边界硬校验；选择器显示来源文件/schema/最近请求状态；内置与社区共享 conformance；新增离线 Manifest 实验台 |
| 310ba74 | 账户配置备份（仅 Provider/名称/地址/协议/端点，不含 Key 或 credential ref）；导入预览不创建，逐条重输 Key 走正常创建/验证；导出目录改为跨类型统一按时间裁剪 |
| 43ff3ad | 每账户端点测试（按路径去重、有界并发、稳定 outcome/HTTP/延迟、无响应正文）；本地脱敏诊断包先预览后导出，token 只覆盖时间戳之外的稳定内容，自定义端点 host/路径/查询一律不出现 |
| （本轮收尾） | `lastVerifiedAt` 格式/未来日期校验；README 增加“API 核验 / 契约覆盖”两列；Provider 详情显示本地最近成功时间；dock 键盘 e2e 等待偏好加载以消除冷启动抖动 |

### 已知限制（如实记录）

- Codex 解析器仍未在真实安装上核验（本机未安装 Codex CLI）。本轮按公开 rollout 格式修正了逐轮增量、模型归属与断点续扫，并以 fixture 覆盖；UI 来源卡片继续标注“尚未核验”。
- `lastVerifiedAt` 只表示一次真实 API 核验，本轮没有可用密钥对 31 家供应商逐一核验，因此没有回填日期。README 用“API 核验 = 未声明”与“契约覆盖 = 已覆盖”两列如实区分；Provider 详情的“最近成功更新”来自本机刷新，不冒充供应商核验。
- OAuth / device flow 与浏览器会话来源仍未实现。为避免能力冒充，社区/内置清单的 `auth` 现在只接受 `api_key`，未知认证方式在加载时拒绝；UI 没有不可执行的登录入口。
- 本轮未做真实供应商联调（不引入真实密钥到 CI）；models probe / reset / key rotation / endpoint diagnostics 均以 loopback mock server 按线协议验证。
- e2e 只覆盖 webview 层；托盘、浮球、keyring、通知权限的原生行为仍按 AGENTS.md 的手动清单验证。macOS 仍未在真实硬件验证。

### 本轮验证（2026-11-16，Windows）

| 门禁 | 命令 | 结果 |
|---|---|---|
| Rust 测试 | `cargo test`（来自 `apps/desktop/src-tauri`） | **441 passed**（382 lib + 59 integration），0 failed |
| Rust lint | `cargo +1.100.0 clippy --all-targets --all-features -- -D warnings` | 0 错误、0 警告 |
| Rust 格式 | `cargo +1.100.0 fmt --all -- --check` | 干净 |
| MSRV | `cargo +1.90 check --all-targets` | 通过 |
| 前端类型 | `pnpm typecheck` | 0 错误 |
| 前端单测 | `pnpm test` | **211 passed / 28 files** |
| 前端构建 | `pnpm build` | 成功（仅有既存的 >500 kB chunk 提示） |
| E2E | `pnpm e2e`（本地 retries=0） | **132 passed**，无 flaky（10.4 min） |
| Rust 依赖审计 | `cargo audit` | 0 vulnerability，6 条 allowed warning（均已在 §11 记录） |
| 前端依赖审计 | `pnpm audit --prod --audit-level high` | No known vulnerabilities |

说明：E2E 为 webview/mock 层，不等同于原生壳验证；本轮未新增 macOS 实机结论。`lastVerifiedAt` 没有填造日期；真实供应商联调仍需可用密钥，不在本轮自动化范围内。

## 13. 实机端到端联调与可用性修复（2026-11-16）

在 §12 的能力闭环基础上，补齐“真实进程 + 真实 IPC/存储/凭据/网络 + 真实窗口”的自动化实机层，并按实机截图与可访问性审计修复产品问题。实机层不进入 CI（需要 GUI 与 WebView2），作为发版前 Windows 验证使用。

### 新增测试资产

| 文件 | 内容 |
|---|---|
| `playwright.native.config.ts` + `e2e-native/native-app.ts` | 启动真实 debug 二进制，经 WebView2 CDP 连接主窗口与 Bubble 窗口；独立 app-data/keyring/home，Win32 窗口枚举与缩放 |
| `e2e-native/fixture-provider.ts` | 可切换 windowed/low/balance/auth/5xx/429/非 JSON 的 loopback 供应商，记录实际请求路径与 Key |
| `e2e-native/*.spec.ts`（11 文件 / 13 用例） | 创建/刷新/端点测试、密钥轮换、降级、备份/导入、诊断、通知、本地用量、社区清单、重启持久化、窗口交接、可访问性、视觉取证 |
| `e2e/flows.spec.ts`（10 用例） | CI 内覆盖密钥轮换三态、LAN 信任移除、本地用量 opt-in、代理保存/清除、诊断 token 过期、部分账户导出、视图滚动复位 |
| `src-tauri/tests/proxy_transport.rs` | 显式代理确实收到绝对 URI，源站未被直连 |
| `src-tauri/src/commands/mod.rs` reset 解析测试 | 清单声明的 reset 端点通过账户解析，不再中途丢弃 |
| `e2e-native/README.md` | 运行方式、隔离变量、覆盖边界与清理策略 |

### 修复

| # | 修复 |
|---|---|
| F20 | 单账户刷新失败后重新读取账户列表，保留后端持久化的错误码/诊断，恢复“更新密钥”入口 |
| F21 | `AccountEndpoints`/创建持久化贯通清单 `reset` 端点 |
| F22 | 主按钮改用满足 4.5:1 的专用底色（含深色主题值） |
| F23 | Dock 收起/展开控制高度 18→24px |
| F24 | 首跑空态标题 h3→h2 |
| F25 | 视图切换时内容滚动区回到顶部 |
| F26 | 历史热力图加载后滚到最新（最右）端 |
| F27 | Bubble 供应商标记加浅色底片，三环时收紧内边距 |
| F28 | Vitest 排除 e2e-native；新增 debug-only `TOKENOWL_TEST_HOME`；修复两个高负载竞态单测 |
| F29 | 更新检查脱离刷新循环：独立任务启动后 ~30s 首查、之后每 24h；守卫测试钉住“不得低于 6h、不得骑刷新循环” |
| F30 | updater 插件仅 release 注册（`updater_runtime_enabled`）；debug 无插件且命令显式报错；新增实机断言“检查更新 → 不可用提示” |
| F31 | reset/models 集成夹具改用一次性 `com.tokenowl.test.*` 服务并 drop 清理，真实命名空间不再被测试触碰 |

### 验证（2026-11-16，Windows 11 22631，150% DPI）

| 门禁 | 命令 | 结果 |
|---|---|---|
| Rust 测试 | `cargo test` | **445 passed**（385 lib + 60 integration），0 failed |
| Rust lint | `cargo +1.100.0 clippy --all-targets --all-features -- -D warnings` | 0 错误、0 警告 |
| Rust 格式 | `cargo +1.100.0 fmt --all -- --check` | 干净 |
| MSRV | `cargo +1.90 check --all-targets` | 通过 |
| 前端类型 | `pnpm typecheck` | 0 错误 |
| 前端单测 | `pnpm test` | **211 passed / 28 files** |
| 前端构建 | `pnpm build` | 成功 |
| 浏览器 E2E | `pnpm e2e`（retries=0） | **142 passed**（16.0 min），0 flaky |
| 实机 E2E | `pnpm e2e:native` | **13 passed**（2.7 min） |
| 依赖审计 | `cargo audit` / `pnpm audit --prod --audit-level high` | 0 vulnerability；6 条既有 allowed warning |

实机断言覆盖四个已填充视图的 landmark、标题层级、按钮/控件名称、重复 id、24px 目标、可对比背景的对比度、焦点环、对话框 Tab 陷阱与 560×480 reflow；截图位于 `verify-shots/native-e2e-2026-11/`（未跟踪，供人工复核）。

### 边界

- 托盘点击、物理全局热键、OS 通知横幅、更新器下载/安装、多显示器、macOS 仍未自动化或未验证。
- Codex 解析器仍未在真实安装上核验。
- 实机套件使用 debug 构建；release 安装包仍按发版冒烟清单单独验证。

## 14. 全仓审计、依赖修复与防护加固（2026-12-11）

审查对象：本地 `main`（HEAD `4bf4132`），起始工作区仅有未跟踪的 `CLAUDE.md`，无用户改动。先读取 `AGENTS.md`、`VERSIONING.md`、`CONTRIBUTING.md`、`SECURITY.md`、本文件、`e2e/SCENARIOS.md`、`Cargo.toml`、`package.json`、`.github/workflows/` 与 `.cargo/audit.toml`，再按安全、Rust、存储、Provider、前端、依赖与 CI 分层审查。`docs/` 在本机不存在，未引用。

Skills 与工具：读取并遵循 `security-audit`、`code-review-skill`、`frontend-code-review` 的 guidance（未启动其完整六阶段/子 Agent 工作流），并参考 `rust-router`、`m15-anti-pattern`、`better-*` 的检查清单。实际执行：`cargo test`、`cargo clippy`（1.94 与 CI 固定的 1.100.0）、`cargo fmt`、`cargo +1.90.0 check`、`cargo audit`、`pnpm typecheck`、`pnpm test`、`pnpm build`、`pnpm e2e`、`pnpm audit --prod --audit-level high`、`node --test scripts/version-policy.test.mjs`、PyYAML 解析 workflow。未安装且未使用：cargo-deny、semgrep、gitleaks、trivy、osv-scanner；项目无 ESLint 配置。

范围：54 个 Rust 源文件（26,808 行）、95 个 TS/TSX 文件（18,967 行）、31 个内置 provider YAML、5 个 SQL migration、2 个 Tauri capability、5 个 workflow、锁文件与脚本。逐文件审查了传输层、凭据、命令层、存储/迁移、usage 扫描器、provider 适配器/清单、domain 状态与历史、窗口/托盘/更新器，以及前端 hooks、IPC 契约与关键组件。未逐行审查图片、图标、生成产物与 `node_modules`/`target`/`dist`。

### 新发现问题与修复

| ID | 等级 | 置信度 | 位置 | 问题 | 修复 | 回归 |
|---|---|---|---|---|---|---|
| A1 | P1 | Confirmed | `Cargo.lock` | 5 条 RustSec 漏洞：`serde_json 1.0.151`（RUSTSEC-2026-0649/0650/0659，含不可信 `Value` 解析栈溢出）、`url 2.5.8`（RUSTSEC-2026-0592）、`cookie 0.18.2`（RUSTSEC-2026-0594） | `serde_json→1.0.157`、`url→2.5.9`、`cookie→0.18.3`；同时把已 yanked 的 `serde 1.0.229→1.0.230`、`pin-project-lite 0.2.17→0.2.19` | `cargo audit`：0 vulnerability，退出码 0 |
| A2 | P2 | Confirmed | `providers/builtin/anthropic.rs` `ratelimit_snapshots` | 响应头值直接 `parse::<f64>()`，接受 `NaN`/`inf`/`1e300`；快照会写入 SQLite 并进入 IPC/历史聚合，非有限值可破坏 JSON 契约 | 复用 domain 的 `bounded_number`，并要求 `limit > 0`、`remaining >= 0`；坏值跳过而不是猜测 | `non_finite_or_absurd_header_values_are_rejected` |
| A3 | P3 | Confirmed | `commands/accounts.rs` `resolve_new_account`、`commands/backup.rs` | 创建路径不限制 label 长度，而导入预览限制 1–64；手写 IPC 或超长粘贴可持久化超限标签 | 共享 `MAX_ACCOUNT_LABEL_CHARS = 64`（按字符计数）；前端输入同步 `maxLength=64` | `account_labels_are_bounded_at_create_like_the_import_preview` |
| A4 | P3 | Confirmed | `commands/accounts.rs` `InFlightGate`、`commands/lan.rs` `LanConsentLedger` | 持锁 panic 后 `.expect` 会让之后每次刷新/建号再次 panic | 改用 `PoisonError::into_inner` 恢复；两处数据结构没有会被半更新破坏的不变量 | `a_poisoned_refresh_gate_still_acquires_and_releases`、`a_poisoned_consent_ledger_still_authorizes` |
| A5 | P3 | Confirmed | `commands/lan.rs` `is_loopback_host` | `::ffff:127.0.0.1` 未被识别为 loopback，明文 HTTP 的本地例外被误拒，与 `ip_is_lan` 的分类不一致 | 先按 `to_ipv4_mapped()` 分类再回退 `is_loopback()` | `mapped_ipv4_loopback_hosts_are_loopback` |
| A6 | P3 | Confirmed | `usage/mod.rs` `scan_jsonl_file` | 只读扫描会跟随 `.jsonl` 文件符号链接，可能读到已知目录之外 | `symlink_metadata` + `is_file()`；非普通文件跳过并记录原因 | `symlinked_files_are_refused_not_followed`（无法创建链接的环境自动跳过） |
| A7 | P3 | Confirmed | `tests/models_probe.rs` 并发用例 | 用总耗时 `< 750 ms` 证明两个 400 ms 端点并发；机器繁忙时同一代码耗时 1.67 s，造成假失败 | 改为读取 mock server 的请求到达/响应发送时间线，断言第二个请求在第一个响应发出前到达；保留 10 s 防挂死上限 | `independent_endpoints_run_concurrently_and_keep_their_order`（独立与全量均通过） |

### 历史问题复核

- §2 P1-1 密钥失效死路：`accounts_update_credential` 的 validate-then-commit 轮换与行内“更新密钥”仍在，已解决。
- §3 P1-4 错误契约裸 `String`：`CommandError` 序列化为 `{code, message}`，前端 `bridgeErrorCode` 分支，已解决。
- §7 P2-15 前缀字符串路由：`effective_wire_format` + 持久化 `api_format`，已解决。
- §5 P2-10 企业代理锁死：`ProxyState` 三路由 + 设置页显式代理，已解决。
- §8 P2-17 `criticalOnlyHelp` 硬编码 10%：已改为 `criticalOnlyHelp(threshold)` 模板化，已解决。
- §11 依赖忽略项：`audit.toml` 仅保留 quick-xml 两条（plist/tauri 上游阻断）；本轮 0 漏洞，7 条 allowed warning 与 §11 记录一致。

### 复查确认不构成问题

- CSP、`capabilities/main.json` 与 `bubble.json`（仅 core + drag）、webview 无网络权限：未扩大。
- 传输层：重定向拒绝、流式大小上限、敏感头脱色、错误文本不回显 URL、三路代理分离：确认。
- 凭据：`CredentialValue` 不可序列化、Debug 脱敏、仅 keyring 持久化、候选引用清理队列：确认。
- SQLite：WAL、`busy_timeout`、外键、逐条事务迁移 + 备份/完整性校验：确认。
- CSV 导出：`= + - @` 前缀中和；JSON 导出不含凭据：确认。
- 社区清单：未知字段拒绝、`schemaVersion` 上限、https-only、符号链接/大小/数量上限：确认。
- `serde_yaml`/`quick-xml` 等 unmaintained/unsound warning：上游阻断，Windows 构建不编译 GTK/zbus 目标，不视为可修复漏洞。

### 延期事项

| ID | 风险 | 延期原因 | 建议 |
|---|---|---|---|
| D1 | 二次启动会创建第二个托盘与调度器并共享 SQLite | 需要新增 `tauri-plugin-single-instance` 依赖并做原生验证 | 独立 PR，纳入 release 冒烟 |
| D2 | `create_account` 在同步 IPC 线程执行 DNS 分类，可能阻塞其他命令 | 需改为 async + `spawn_blocking` 并调整调用与测试 | 与 D1 一起做桌面生命周期专项 |
| D3 | DNS rebinding 只靠创建时分类，连接目标未固定 | 属传输层既有设计取舍，文档已声明 best-effort | 如需强保证，增加连接前解析校验 |

### 本轮验证（Windows 11 22631）

| 门禁 | 命令 | 结果 |
|---|---|---|
| Rust 测试 | `cargo test` | **463 passed / 0 failed**（16 个套件） |
| Rust lint（CI 固定） | `cargo +1.100.0 clippy --all-targets --all-features -- -D warnings` | 0 错误 |
| Rust 格式（CI 固定） | `cargo +1.100.0 fmt --all -- --check` | 干净 |
| MSRV | `cargo +1.90.0 check --all-targets` | 通过 |
| Rust 依赖 | `cargo audit` | 0 vulnerability；7 条 allowed warning |
| 前端类型 | `pnpm typecheck` | 0 错误 |
| 前端单测 | `pnpm test` | **214 passed / 27 files** |
| 前端构建 | `pnpm build` | 成功 |
| 浏览器 E2E | `pnpm e2e`（retries=0） | **138 passed**（11.5 min，干净运行）；首次全量运行在并发 cargo 编译负载下有 1 个既有焦点用例假失败（24.9 min），该用例单独重跑与本次干净全量均通过 |
| 前端依赖 | `pnpm audit --prod --audit-level high` | No known vulnerabilities |
| 版本策略 | `node --test scripts/version-policy.test.mjs`；`node scripts/version-policy.mjs check` | 48 passed；mirrors 1.5.0 |

未执行：`pnpm e2e:native`（需要 GUI 会话与真实 debug 构建，本轮未运行）；macOS 实机；真实供应商联调。浏览器 E2E 为 webview/mock 层，不等同原生壳验证。

## 15. 遗留风险处理：单实例、DNS 分类与 rebinding、工具链补强（2026-12-11）

### 已处理

| 项 | 处理 | 验证 |
|---|---|---|
| 单实例缺失 | 注册 `tauri-plugin-single-instance` 为第一个插件；二次启动把 argv 转发给运行中的实例、聚焦已有 Dashboard 后自身退出，进程内只有一个托盘/调度器/SQLite writer | `e2e-native/single-instance.spec.ts`：二次启动退出码 0、首进程存活、Dashboard 仍可见；原生套件 14 passed |
| 同步 IPC 中的 DNS 分类 | `create_account` 改为 async；目标分类与信任列表读取经 `spawn_blocking`；`authorize_lan_target` 返回该目标是否获得 LAN 批准 | 编译、单测与原生创建流程通过 |
| DNS rebinding | 创建时的批准结果写入 `OpenAiCompatibleConfig.allow_private_network`（随 `config_json` 持久化，无需迁移）；刷新、密钥轮换探测、端点测试前经 `ensure_host_policy` 解析主机，未批准的 DNS 名解析到私有/回环/链路本地地址时拒绝；字面 IP 不参与（无法 rebind），持久化信任列表等价于批准 | `rebinding_guard_rejects_unapproved_dns_hosts_that_resolve_inward`；既有 loopback fixture 不受影响 |
| 工具边界 | `gitleaks 8.30.1` 扫描工作树：no leaks；`semgrep 1.189.0`（238 rules / 86 files）：37 条 INFO（33 个测试临时目录、4 个已审计的 Win32 FFI），无安全相关命中；`cargo-deny 0.21.0 check advisories`：advisories ok（忽略项与 `.cargo/audit.toml` / §11 一致） | 见下表 |

新增依赖说明：`tauri-plugin-single-instance 2.5.5`。Cargo 在重解析时把少数传递依赖提升到其版本范围内更新的版本（`syn 3`、`windows-sys 0.61`），均为 semver 兼容；`cargo test`、clippy 与原生套件全部通过。

### 仍未闭合的验证边界

- **Codex 解析器**：本机仍未安装 Codex CLI，只有 fixture 覆盖；本轮不声称已核验。
- **托盘点击、物理全局热键、OS 通知横幅、多显示器、macOS**：原生套件仍不自动化；本轮新增验证的是单实例与既有原生流程。
- **DNS rebinding 残余窗口**：guard 在请求前解析一次，reqwest 随后独立解析；两次解析之间 DNS 翻转仍理论可行。完整固定需要自定义 resolver/连接层，记录为后续安全加固。
- **语义扫描覆盖**：semgrep 公共规则集对 Rust/Tauri 的覆盖有限，不等同完整渗透测试。

### 验证（2026-12-11）

| 门禁 | 结果 |
|---|---|
| `cargo test` | **464 passed / 0 failed** |
| `cargo +1.100.0 clippy --all-targets --all-features -- -D warnings` | 0 错误 |
| `cargo +1.100.0 fmt --all -- --check` | 干净 |
| `cargo deny check advisories`（带文档化忽略项） | advisories ok |
| `gitleaks dir`（全部跟踪文件） | no leaks |
| `semgrep`（p/rust + p/typescript + p/owasp-top-ten） | 37 INFO，0 actionable |
| `pnpm e2e:native` | **14 passed**（2.3 min，含单实例用例） |
| `pnpm typecheck` / `pnpm test` | 0 错误；**214 passed / 27 files** |

## 16. 系统代理路线：真实解析与本机验证（2027-01-01）

### 问题

「系统代理」路线此前完全交给 HTTP 库的平台探测。它在 Windows 上只读环境变量与 Internet Settings 里的手动代理，而且只在构建客户端时读一次，于是：

- 自动配置脚本（PAC）被忽略。Clash Verge 等工具默认的「系统代理 + PAC」模式下，选择「系统代理」的请求实际在直连——开发机上实测即如此。
- 系统代理开关或代理端口变化后要重启应用才生效，而设置页文案写的是「切换后下一次请求即生效」。

### 处理

| 项 | 处理 | 验证 |
|---|---|---|
| 自行解析系统代理 | 新增 `networking/system_proxy.rs`，按 Windows 的优先级：环境变量（curl 规则，CGI 下忽略大写 `HTTP_PROXY`）→ 设置脚本 → 手动代理。`ProxyServer` 支持单地址与 `http=` / `https=` / `socks=` 分协议写法；`ProxyOverride` 与 `NO_PROXY` 合并为同一份绕过规则（通配、`<local>`、地址、网段，`192.168.*` 按 IPv4 网段识别）；不是地址的条目丢弃而不猜。回环地址（localhost、127.0.0.0/8、::1）始终绕过任何系统代理 | 13 个单元测试 |
| PAC 不执行 | 脚本只按文本读取字符串字面量（跳过注释）；仅当其中出现的所有代理都指向同一台服务器时采用，多个服务器或运行时拼装的地址一律报告原因。下载直连、不跟随重定向、2 s 连接 / 5 s 总超时、1 MiB 上限，5 分钟内复用缓存 | `a_setup_script_is_downloaded_once_and_its_single_proxy_used` 等集成测试 |
| 变更即时生效 | `ProxyState` 记录最近一次解析；系统客户端按快照构建，快照变化即重建，连接池一并更换，不会复用经旧代理建立的连接。后台任务启动即解析，之后每 10 s 重读注册表；首轮账户刷新最多等待首次解析 6 s，避免抢在它之前直连 | `a_changed_system_proxy_is_used_by_the_very_next_request` 等 3 项 |
| 可见性 | 新增 `proxy_system_get` 与 `system-proxy:updated` 事件；设置页「网络代理」显示系统路线当前使用的代理、来源与直连例外数，无法读取或无法判定脚本时给出原因与出路。只回传 `scheme://host:port`，环境变量里的账号密码不进入界面与 Debug 输出 | `ProxySection.test.tsx` 3 项、预览 e2e 1 项、真实二进制截图核对 |
| 文案 | 「切换后下一次请求即生效」改为如实描述：跟随系统设置（手动代理与自动配置脚本），变化后最多 10 秒自动跟上 | — |

依赖说明：`windows-registry 0.6` 作为 Windows 目标的直接依赖——此前已经由 HTTP 库的系统代理探测引入，版本不变，锁文件只多出 `tokenowl` 包依赖列表里的一行；reqwest 启用 `socks` feature——该 feature 不引入任何 crate，只是编译 reqwest 自带的 SOCKS 客户端，用于 `socks=` 与脚本中的 `SOCKS5`。未新增 crate，未变更任何版本。

### 本机真实验证

`tests/proxy_transport.rs` 中带 `#[ignore]` 的 `the_real_system_proxy_is_reached_and_really_proxies`（手动运行，不进 CI）：读取本机真实的 Internet Settings 与设置脚本，经「系统代理」路线请求国际端点，并用操作系统的连接表核对证据。

- 解析结果：`auto_config`（PAC）→ `127.0.0.1:7897`，即此前被忽略的那条路径。
- 直连请求前后，本进程到代理端口的已建立连接数不变；系统路线请求后新增 1 条到该端口的连接，端点返回 200（0.5–2.1 s）。连续 10 次运行结果一致。
- 真实二进制（`pnpm e2e:native`）在本机的 PAC 系统代理下 14 项全部通过：回环夹具供应商在系统路线上照常直连；设置页状态行与 `proxy_system_get` 一致显示上述端点。

### 仍未闭合的验证边界

- **出口地址无法区分路线**：本机运行 Clash Verge 的 TUN 模式（存在 `Meta Tunnel` 网卡），「直连」流量同样被代理工具接管，两条路线出口相同。上面的证据取自连接表而非出口地址；无 TUN 的机器上出口是否不同未验证。
- **一次未能复现的异常**：该测试最早的一次运行中，直连请求之后即观察到一条到代理端口的连接（断言失败）；随后 10 次均正常，未能定位。测试已改为相对请求前基线比较。
- **WPAD 不支持**：「自动检测设置」既不发现也不报告，此时系统路线直连。
- **脚本只做静态读取**：多代理 PAC、依赖 `dnsResolve` 或运行时逻辑的 PAC 不求值，只在唯一服务器时采用。
- **静态代理未经真机**：手动代理（`ProxyEnable=1`）与 `socks=` 写法只有单元 / 集成测试覆盖——本轮不改动本机的系统代理设置。
- **非 Windows 平台未改动**：系统代理仍由 HTTP 库探测，界面不显示该状态行；macOS / Linux 未验证。

### 验证（2027-01-01，Windows 11）

| 门禁 | 结果 |
|---|---|
| `cargo test -j 2` | 单元 **464 passed**；集成 **68 passed / 1 ignored**（忽略项即上述真实验证） |
| `cargo +1.100.0 clippy --all-targets --all-features -- -D warnings` | 0 错误 |
| `cargo +1.100.0 fmt --all -- --check` | 干净 |
| `pnpm typecheck` / `pnpm test` | 0 错误；**231 passed / 29 files** |
| `pnpm build` | 成功 |
| `pnpm e2e`（预览） | **139 passed**（12.1 min） |
| `pnpm e2e:native`（真实二进制） | **14 passed**（2.7 min） |

## 17. 供应商事实核对：SiliconFlow 余额端点停服（2027-01-02）

### 问题

`providers/builtin/siliconflow.yaml` 把 `/user/info` 声明为余额端点并映射三组余额字段，等级 L3。该接口已于 2026-08-14 停止服务：此后每一次刷新都在请求一个不存在的端点，余额指标持续失败，而 README 与供应商选择器仍把它列为 L3。内置供应商的端点在建号时从清单拷贝进 SQLite 的 `config_json`，所以只改清单修不好已经创建的账户——它们每次刷新仍会请求旧端点。

### 官方信源核实（2027-01-02）

| 供应商 | 信源 | 结论 | 置信度 |
|---|---|---|---|
| SiliconFlow | <https://docs.siliconflow.cn/docs/release-notes/overview> | 2026.08.11 公告「【接口服务调整】/user/info 接口将停止服务」：该接口于 2026-08-14 正式停止服务，账户层面的替代 API「将适时提供…另行通知」。逐条核对此后至 2026.12.28 的 21 条公告，没有替代接口上线 | Observed（公告原文） |
| DeepSeek | <https://api-docs.deepseek.com/api/get-user-balance/> | `GET /user/balance` 返回 `balance_infos[]` 的 `currency` / `total_balance` / `granted_balance` / `topped_up_balance`，与清单的余额端点一致 | Observed；无改动 |
| Kimi | <https://platform.kimi.com/docs/api/balance> | `GET /v1/users/me/balance` 返回 `data.available_balance`、`data.voucher_balance`、`data.cash_balance`，与清单的余额映射及两项指标一致 | Observed；无改动 |
| OpenRouter | 清单的用量端点为 `/key` | 当日未取到该端点的参考页（文档站请求超时，`llms.txt` 索引中也没有对应条目）；清单未改动 | **Not verified**（沿用 2026-11-01 的核对记录） |

以上均为文档核对，没有用真实密钥请求任何供应商。

### 处理

| 层 | 处理 | 验证 |
|---|---|---|
| 清单 | `siliconflow.yaml` 移除 `balance` 端点与整个 `mapping` 块；等级 L3→L2；`targetWindows` 改为 `provider-defined`。模型探测（`/models`）成为该供应商刷新的全部答案，与其它仅模型目录的供应商一致 | `siliconflow_declares_no_retired_balance_surface`；`matrix_lists_full_catalog_with_implemented_levels`；`embedded_manifest_capability_matches_matrix` |
| 已有账户 | 新增迁移 0009：`siliconflow:*` 且 `balanceEndpoint` 仍为 `/user/info` 的行，移除 `balanceEndpoint` 与读取它的 `fieldMappings`，`capabilities.balance` 置假。其它供应商、其它端点值与非 JSON 的行一律不动，重复执行不改变任何行 | `retiring_the_siliconflow_balance_endpoint_rewrites_only_affected_rows`（按真实升级路径从版本 8 升到当前） |
| 不再发请求 | OpenAI 兼容适配器的端点列表由持久化配置生成，`balanceEndpoint` 缺失即不产生余额请求（`providers/builtin/openai.rs` 的 `probe_endpoints` 与刷新路径） | Code-confirmed |
| 历史数据 | 余额历史点保留（只按 182 天保留期裁剪）；老账户迁移后的下一次成功刷新把快照集换成模型探测结果（`storage/mod.rs` 每次刷新替换该账户的快照） | Code-confirmed |
| README | 供应商表由 `tests/readme_sync.rs` 再生成：等级分布 L1×5、L2×23、L3×3，SiliconFlow 行为「L2 / 模型 / 未声明 / 已覆盖」 | `readme_provider_table_matches_the_manifests` |
| 前端 | 预览夹具 `src/lib/mock.ts` 的 SiliconFlow 档案改为 L2、仅模型端点。界面沿用既有的 L1/L2 说明（「该供应商未公开密钥级额度查询接口……这不是故障」） | `pnpm test` |
| 文档 | `AGENTS.md`「Capability levels」补充端点退役规则（清单降级 + 老账户迁移，不为保等级保留失效端点）；`e2e/SCENARIOS.md` §11 | — |

### 仍未闭合的验证边界

- **没有在真实 SiliconFlow 账户上观察停服后的响应**：本机没有用真实密钥请求 `/user/info`，停服事实取自官方公告。迁移后老账户不再请求该端点，所以不再依赖它的实际行为。
- **替代接口**：官方称「另行通知」。若日后上线账户级替代 API，再按官方文档恢复 L3 余额面并同样为老账户补迁移。
- **`descriptor_json`**：建号时写入、从不读取，迁移未改动它；其中的余额能力标记是陈旧数据但不参与任何判断。

### 验证（2027-01-02，Windows 11）

| 门禁 | 结果 |
|---|---|
| `cargo +1.100.0 clippy --all-targets --all-features -- -D warnings` | 0 错误 |
| `cargo +1.100.0 fmt --all -- --check` | 干净 |
| `cargo test -j 2 -- --test-threads=1` | 单元 **495 passed**；集成 **68 passed / 1 ignored**（忽略项为 §16 的手动真实验证） |
| `pnpm typecheck` | 0 错误 |
| `pnpm test` | **239 passed / 30 files**（单独运行）。与 cargo 编译并行的那一次有 7 个工作进程启动超时（`Timeout waiting for worker to respond`），对应 7 个文件未执行、152 passed——属机器负载，不是断言失败；随后单独重跑即得上表结果 |

Rust 套件以串行测试线程取结果：默认并行执行时，`tests/models_probe.rs` 与 `tests/reset_endpoint.rs` 的凭据夹具在多线程并发写入 Windows 凭据管理器时行为不稳定（刚写入的条目读不到、删除被静默丢失），这是既有的测试夹具缺陷，与本次改动无关，另行修复并记录于 §18。
