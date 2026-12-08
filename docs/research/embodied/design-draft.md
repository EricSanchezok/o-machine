# O-Machine 通用实时具身扩展（`extensions/embodied`）架构与双接口设计稿（v2）

> 状态：Draft（v2 底座定型讨论稿）｜基准核心：`main` (`e026502`)｜对应 Draft Spec：[draft-embodied-extension.md](../../specs/draft-embodied-extension.md)

本文档定义 O-Machine 第一方通用实时具身大小脑扩展（暂定包名 `om-ext-embodied`，守护进程 `oms-ext-embodied`，伴生 CLI `om-embodied`）的底座架构与两大核心通用接口：**小脑推理接口（Cerebellum Policy Interface）** 与 **本体接入协议（Body Protocol）**。

设计遵循两条铁律：
1. **零内核改动**：全部能力构建在 `om-ext/0-alpha` 扩展平面（`WS /v1/extension`）之上，不修改 `crates/*`、`apps/server` 或 `apps/cli`，不绕过 `Foreground` 唯一人类主线。
2. **只提供机制，不预设领域先验（Mechanism, Not Policy）**：扩展本体只提供清晰、正交的协同机制与开放协议，绝不替下游 Body（游戏 / 仿真 / 机械臂 / 人形机器人）做业务分类推导或硬编码领域规则；具体安全门槛、传感结构、动作维度与默认策略均由接入方在握手或配置中显式声明。

---

## 1. 设计前提与最新核心对齐

### 1.1 五项底座原则

1. **大脑 = 核心内置 `Bot` 模型（无需定制）**：大脑由 O-Machine 专职 `Bot` 承担，直接复用内核 `LiveConfig` 的 `bot_model`（未配时回退 `default_model`，见 [crates/kernel/src/runtime/config.rs](../../../crates/kernel/src/runtime/config.rs)），负责开放意图理解、长程规划、指令卡编写、低频精确事务与失败反思。
2. **人类对话 100% 归 `Foreground`（绝不另开聊天后门）**：所有主人与 AI 的对话与任务交办一律走 O-Machine 正常主线（CLI / 飞书 / `om-ext-realtime` 语音 / 独立渠道扩展 → `Foreground` → `talk` → `Embodied Bot`）。`om-ext-embodied` **不接管人类聊天**，因此连 `timeline_submit` 权限都不需要申请；Body 感知到的环境声音或公屏文字仅作为**只读环境感官线索（`cues`）**供小脑做物理反应，绝不冒充主人格回复。
3. **小脑 = 扩展内部多模型注册表，100% 远程 API 化**：扩展内部维护命名小脑配置表（支持增删改查、探活、按 Body 或任务动态切换与降级），**绝不内嵌本地模型权重或推理引擎**；全部通过网络协议（HTTP / WS）调用外部推理服务，面向现实的 **1–20 Hz** 频率与网络 RTT 设计异步控制流，并允许 Body 以 `cerebellum = none`（纯大脑模式）运行。
4. **“扩展的扩展”开放接入模型**：类似 `extensions/mcp`，本仓库只维护 `om-ext-embodied` 运行时与公开协议规范 `Body Protocol (om-body/0-alpha)`；外部游戏、仿真器、机械臂与人形机器人在各自独立仓库、用任意语言实现轻量 **Body Adapter** 接入，高频物理闭环（20–1000 Hz）与安全看门狗完全留在 Body 本地。
5. **底座先行，聚焦把扩展做扎实**：现阶段不把重心分散到具体游戏（如 Minecraft）或具体 VLA 的端到端训练/闭环上，优先把通用底座、双接口契约、安全隔离、背压容错与 Mock 联调验证打牢。

### 1.2 与最新 `main` (`e026502`) 核心能力的 1:1 对齐

| 主线新能力 | 对应文档 | 对 `om-ext-embodied` 的直接复用 |
| --- | --- | --- |
| **多模态媒体编译与 4 协议图结果对齐** | [ADR 0014](../../decisions/0014-multimodal-media-pipeline-and-context-lifecycle.md) | 视觉帧按需写入 `/v1/blobs` 并以 `Part::Blob` 返回或随 `bot.talk` 附带，OpenAI / Anthropic / Gemini 四协议自动压缩、去重、保 KV-Cache 冷回收并支持 `read_blob` 回读。 |
| **认知长期记忆扩展（`om-ext-memory`）** | [Spec 0016](../../specs/0016-memory-extension.md) | 本扩展**不维护长期偏好/记忆库**；跨局协作习惯与小脑措辞经验交由 Bot 时间线、`om-ext-memory` 与 `SkillRegistry` 承载。 |
| **浏览器扩展范式（`om-ext-browser`）** | [Spec 0017](../../specs/0017-browser-extension.md) | 复用 `< 1ms` 内存态 `BeforeInfer` 注入（仅对绑定 Bot 生效、Foreground 返回空）、HKDF+AEAD 隔离密钥库、不可信外部文本标签包裹防注入、`BotStatus::Closed` 自动释放资源、`host`/`client` 双 feature 拆分。 |
| **对称扩展鉴权与外部 Sidecar 平权** | [Spec 0018](../../specs/0018-symmetric-extension-authorization.md) | 无论 `oms-ext-embodied` 跑在云端 `oms` 托管模式还是玩家本机/机器人局域网 Sidecar（`[[extensions.external]]`），权限模型完全对称（`PlaneAccess::EXTENSION`）。 |
| **被动纸带追加与 Token 吊销信号** | [Spec 0019](../../specs/0019-passive-tape-append-and-auth-revocation-signals.md) | 订阅 `SignalTopic::Auth`（`Signal::TokenRevoked`）保障凭据吊销时即时清理关联会话；后续按需可扩展 `event.append` 写入黑匣子里程碑摘要。 |
| **语义化能力错误与内核 Schema 预校验** | [Spec 0020](../../specs/0020-semantic-capability-error-architecture.md) | `invoke_capability` 返回无损 `Result<CapabilityOutput, ExtensionHandlerError>`；所有通用工具及 Body 动态注册的领域工具均要求严格 JSON Schema（`"additionalProperties": false`），由内核预编译拦截。 |
| **自适应调度与自定义信号** | [Spec 0021](../../specs/0021-scheduler-extension.md) | 通过 `signal_emit = ["embodied"]` 发布具身生命周期与异常信号，供 `om-ext-scheduler` 的 `until_signal` 或外部 UI 订阅。 |
| **握手严格先于信号与 Upcall** | `e026502` | `ExtensionPlane` 保证 `Registered` 先于一切 `Signal` / `Upcall`，消除重连竞态。 |
| **同级设计：实时媒体代理（`om-ext-realtime`）** | `feat/realtime-extension` (`ADR 0021`) | 职责严格正交：`om-ext-realtime` 专注 WebRTC/LiveKit UDP 音视频与人工遥操作 Floor Control（零 LLM 工具）；`om-ext-embodied` 可消费其 Floor Control 信号自动进入 `PausedByHuman` 让权。 |

---

## 2. 核心设计一：大小脑协同架构与职责分配

### 2.1 四层时间尺度与系统拓扑

```mermaid
flowchart TB
    subgraph CLOUD["O-Machine Cloud Kernel (oms · 零改动)"]
        FG["L3 · Foreground（唯一人类主心智 · default_model）\n跨设备对话 · 长期记忆 · 任务指派"]
        BOT["L2 · Embodied Bot（慢大脑 S2 · core bot_model · 0.2–2 Hz）\n开放意图 · 长程规划 · Directive 编排 · 低频精确领域工具 · 失败反思"]
        FG <-->|"talk (异步协作)"| BOT
    end

    subgraph EXT["om-ext-embodied（通用大小脑运行时 · 100% 领域无关）"]
        REG["Cerebellum Registry\n多远程小脑注册表 · 隔离 Vault · 路由与降级"]
        COORD["Session Coordinator\n单写者租约 · 安全锁 · directive_rev · S1/S2 仲裁"]
        LOOP["Cerebellum Loop (1–20 Hz)\n单飞背压 · 滞回防抖 · 异步决策流水线"]
        GATE["Escalation Gate\n联合上报 · 置信度/熵门控 · 冷却去抖"]
        REC["Flight Recorder\n轻量环形黑匣子轨迹（排错与回放）"]
        COORD --> LOOP --> REG
        LOOP --> GATE
        LOOP --> REC
    end

    subgraph REMOTE_POLICY["远程小脑 API（外部独立部署，任意位置）"]
        P1["djev_evaluate\n(DiscreteChoice)"]
        P2["openai_structured\n(StructuredCommand)"]
        P3["vla_action_chunk\n(ActionChunk + RTC)"]
        P4["http_custom\n(规范信封直通)"]
    end

    subgraph BODIES["外部 Body Adapters（第三方独立仓库/任意语言 · L0 20–1000 Hz 本地执行）"]
        B1["Body A（如游戏客户端 Mod / 协议脚本）"]
        B2["Body B（如仿真器 / 视觉键鼠代理）"]
        B3["Body C（如 ROS2 人形机器人 / 机械臂）"]
    end

    BOT <-->|"WS /v1/extension\nCapability / BeforeInfer / bot.talk / Signal / Skill"| COORD
    GATE -->|"bot.talk (Urgent/High/Normal)"| BOT
    REG <-->|"HTTP / WS (Cerebellum Policy Interface)"| P1
    REG <-->|"HTTP / WS"| P2
    REG <-->|"HTTP / WS"| P3
    REG <-->|"HTTP / WS"| P4
    COORD <-->|"Body Protocol om-body/0-alpha\n(反向 WSS / 本机 stdio / 正向 WS)"| B1
    COORD -.->|"同一协议"| B2
    COORD -.->|"同一协议"| B3
```

### 2.2 职责边界与“工具归大脑 vs 动作归小脑”红线

| 层级 | 核心职责 | 严禁越界红线 |
| --- | --- | --- |
| **L3 `Foreground`** | 唯一人类对话入口与主线记忆；指派/回收 Embodied Bot；显式 `send` 对人发声。 | 不高频介入实时控制；不被细碎 tick 刷屏。 |
| **L2 慢大脑（`Bot`）** | 1. 编写与更新 `Directive` 指令卡；<br />2. 调用 Body 注册的**低频精确事务工具**（`domain_tools`，如合成配方、存取容器、发环境消息、设备回充/标定等需要复杂推理/精确参数的动作）；<br />3. 处理小脑上报的异常/阶段完成；<br />4. 按任务决定是否覆盖切换小脑。 | 严禁把高频物理微动作（如单步移动、逐帧转向、单次攻击、关节微调）暴露成大脑工具；严禁靠大脑轮询 `observe` 驱动实时循环。 |
| **L1 快小脑（扩展 + 远程 API）** | 1. 在 `Directive` 约束下，将 Body 推送的实时原子感知帧持续映射为当拍动作；<br />2. 消化常规局部权衡与临场环境线索；<br />3. 联合判定何时停止/上报大脑；<br />4. 维护执行滞回防止动作震荡。 | 严禁擅改长期目标；严禁持有跨天记忆；严禁代替 `Foreground` 与主人对话。 |
| **L0 脊髓与本体（`Body Adapter`）** | 1. 20–1000 Hz 连续运动控制（寻路/伺服/插值）；<br />2. **本地物理安全底线与断连 Watchdog**（不依赖云端或扩展存活）；<br />3. 原子化感知投影与物理合法候选生成；<br />4. 声明自身安全锁要求（`require_safety_unlock`）、动作/观测 Schema 与领域工具。 | 严禁在 Body 中写死高阶开放任务逻辑；严禁假设网络永不断连。 |

### 2.3 Body 会话状态机（含显式安全锁机制）

底座提供统一的 **安全锁（Safety Lock）机制**，但不替下游决定是否启用：Body 在 `body.handshake` 声明 `require_safety_unlock: bool`（Operator 亦可在配置中强制覆写为 `true`）。当 `require_safety_unlock == false` 时，`attach` 后直接进入 `ReadyIdle`；当 `require_safety_unlock == true` 时，必须经过人工/控制面显式 `embodied.body.unlock` 解锁后才允许启动小脑或运动类指令。

```mermaid
stateDiagram-v2
    [*] --> Detached: Body 握手上线
    Detached --> SafetyLocked: Bot attach (require_safety_unlock == true)
    Detached --> ReadyIdle: Bot attach (require_safety_unlock == false)
    SafetyLocked --> ReadyIdle: 人工/控制面显式 unlock 解锁
    ReadyIdle --> SafetyLocked: 人工/控制面 lock 上锁
    ReadyIdle --> CerebellumActive: Bot set_directive (且已绑定小脑)
    ReadyIdle --> BrainToolActive: Bot 调用 Body 领域工具
    CerebellumActive --> BrainToolActive: Bot 调用 Body 领域工具\n(暂挂 S1 普通输出，保留危险监测)
    BrainToolActive --> CerebellumActive: 工具完成且 Directive 仍有效
    BrainToolActive --> ReadyIdle: 工具完成且无有效 Directive
    CerebellumActive --> ReadyIdle: Bot stop / Directive 终止
    CerebellumActive --> EmergencyHold: Body 紧急事件或小脑 Urgent 停机
    BrainToolActive --> EmergencyHold: Body 紧急事件(取消在途工具 CancelToken)
    EmergencyHold --> SafetyLocked: 解除险情 (require_safety_unlock == true)
    EmergencyHold --> ReadyIdle: 解除险情 (require_safety_unlock == false)
    CerebellumActive --> PausedByHuman: 人工急停或 realtime Floor Control 接管
    BrainToolActive --> PausedByHuman: 人工接管
    PausedByHuman --> SafetyLocked: 人工交还 (require_safety_unlock == true)
    PausedByHuman --> ReadyIdle: 人工交还 (require_safety_unlock == false)
    SafetyLocked --> Detached: Bot detach / Bot Closed
    ReadyIdle --> Detached: Bot detach / Bot Closed
    Detached --> [*]: Body 离线并超出宽限期
```

关键仲裁不变量：
1. **单写者租约（`1 Body → 最多 1 Bot`，`1 Bot → N Bodies`）**：同一 Body 同时至多绑定一个 `BotId`（防止多大脑撕裂同一身体）；所有大脑工具显式带可选 `body_id`（该 Bot 仅绑定 1 个 Body 时可省略）。`Signal::BotStatusChanged { status: Closed }` 确定性执行 `body.stop(SoftPause)` 并释放租约。
2. **乐观版本防竞态（`directive_rev: u64`）**：每次 `set_directive` 或 `stop` 均严格单调递增 `directive_rev`；小脑网络回包若 `resp.directive_rev < current_rev`，无条件丢弃。
3. **无小脑直连模式（`cerebellum = none`）**：Body 若未绑定小脑（或显式指定 `none`），仍可正常 `attach`、享受 `BeforeInfer` 局势注入、调用 `observe` 与全部动态注册的 `domain_tools`，方便新 Body 零依赖联调或承载低频硬件。

### 2.4 六大通用协同机制（全部零领域先验）

#### 机制 1：零先验的通用 `Directive` 外壳
大脑下发的指令卡不包含任何游戏或特定机器人专有字段，仅保留通用外壳 + Body 自描述扩展参数：

```json
{
  "directive_rev": 7,
  "intent": "自然语言核心意图描述",
  "rules": [
    "约束或上报准则 1（自然语言，直接进入小脑 Prefix）",
    "约束或上报准则 2"
  ],
  "params": {},
  "cerebellum_override": null,
  "ttl_secs": 1800
}
```
- `params: Map<String, Value>` 是自由结构化扩展包，若 Body 在 `handshake` 中声明了 `directive_params_schema`，扩展按该 Schema 校验并透传给 Body 与小脑；底座自身不解析任何业务键名。
- `intent + rules + params` 在 `directive_rev` 不变期间字节级稳定，生成 `prefix_cache_key = sha256(body_id, directive_rev)` 供远程小脑复用前缀缓存。

#### 机制 2：执行承诺与切换滞回（防动作震荡 / Action Thrashing）
防止高频小脑在两个得分相近的动作间反复横跳导致长动作进度清零：
- Body 在每帧 `active_execution` 汇报 `{ action_id, elapsed_ms, progress?, interruptible }`；
- 离散模式下，协调器提供**可配置滞回旋钮**（默认可由 Body 建议、Operator 覆写，设为 `0` 即关闭）：
  - 当 `!active_execution.interruptible` 时，仅允许带 `preempt_hysteresis == true` 的候选（由 Body 自行标记，如紧迫避险选项）或 `Emergency` 硬事件打断；
  - 当 `interruptible == true` 且未超出 `min_commit_ms` 时，新候选需在置信度上领先当前持续动作至少 `switch_margin`（或显式带 `preempt_hysteresis == true`）才触发切换。

#### 机制 3：通用三道唤醒门控（Escalation Gate）
底座不硬编码“发现钻石”或“电量低”之类业务枚举，只定义调度层正交字段：
- `urgency: Normal | High | Urgent`（1:1 映射 O-Machine `bot.talk` 的 `Priority`，`Urgent` 触发单步抢占）
- `halt_cerebellum: bool`（是否同时停止小脑并等待大脑新指示）
- `code: String`（开放领域原因码，由 Body 或小脑自由命名，仅用于去抖键与审计）

三道可配置门控（参数均由配置驱动，不强加死常数）：
1. **Gate 1 — 小脑显式上报**：小脑回包 `escalation.code != null`，非 `Urgent` 级别经过 `confirm_ticks` 连续确认去抖后放行；
2. **Gate 2 — 置信度 / 熵 / 停滞兜底**：若配置启用且小脑返回概率分布，连续 `N` 拍 `top1_prob < min_confidence` 或归一化熵超阈值，或 Body 上报 `active_execution.stalled == true`，自动合成 `code = "uncertain_or_stuck"` 上报；
3. **Gate 3 — Body 硬事件直通**：Body 主动推送的 `Emergency` / `Alert` / `HumanTakeover` / `ExecutionStuck` 经去重冷却直接路由至 `bot.talk`。

#### 机制 4：单飞背压与自然频率自适应（零场景分类猜测）
- 底座不按“战斗/巡航”猜测频率，只执行 **单飞背压（每个 Body 最多 1 个在途小脑请求）+ Latest-Wins 最新帧覆盖 + `max_hz` 上限**；
- 真实推流节奏由 **Body 自己决定**（世界静止时 Body 降低推送频率，剧烈变化时按协商 `max_hz` 上限推流）；
- 远程小脑单次超 `timeout_ms` 立刻取消；连续失败达 `circuit_breaker_threshold` 自动切至 `fallback_id`；全部失败则执行 `body.stop(SoftPause)` 并上报大脑。

#### 机制 5：KV-Cache 安全的 `BeforeInfer` 注入与防 Prompt Injection 边界
- `Zone 0B`（Foreground `claim`）：仅展示在线 Body 概要（`body_id`、状态、一句话能力描述）；
- `Zone B0C`（Bot 静态 `instructions` + `UpcallKind::Skill`）：通用大小脑协作规范 + Body 握手声明的操作手册 Skill；
- `Zone 3A`（`BeforeInfer` Hook，`< 1ms` 内存查表，`<= 2 KiB`）：对 `Foreground` 和未绑定 Bot 返回空 `Vec::new()`；对已绑定 Bot 注入紧凑状态摘要。
- **第三方 Body 不可信防线**：所有来自外部 Body 的自由文本（`summary_text`、`options[].label`、`cues[].text`、`event.summary`）在注入 `Zone 3A`、工具返回值或小脑上下文前，强制执行**字节上限截断 + 显式不可信边界标签包裹**（`<untrusted_body_telemetry body="...">...</untrusted_body_telemetry>`），防止恶意或异常 Body 注入指令劫持 Bot 调用其他扩展。

#### 机制 6：内置轻量环形黑匣子（Flight Recorder）
每个 Body 会话在内存中维护固定容量（如最近 `512` 拍）的轻量环形轨迹缓冲，记录：`directive_rev`、`step_seq`、`perception.seq`、候选摘要、小脑 `cerebellum_id` / 概率分布 / `latency_ms`、滞回判定结果、最终下发动作与 `Escalation` 原因。通过 `embodied.session.trace` / `om-embodied session trace` 随时导出排查，不阻塞热路径、不写高频日志到 SQLite。

---

## 3. 核心设计二：通用小脑接口（Cerebellum Policy Interface）

### 3.1 扩展内多模型注册表（迷你 `OracleRouter`）

`om-ext-embodied` 内置 `CerebellumRegistry`，**100% 通过网络调用远程推理服务**：
- 支持注册任意数量命名小脑（`id`），凭据仅通过加密隔离 Vault 引用（`auth_secret_ref`，写入后不可明文读回）；
- **路由解析顺序**：`Directive.cerebellum_override` → `Body 默认绑定 (body_id -> cerebellum_id)` → `按 ActionMode 的全局默认` → `fallback_id` → 降级停机上报；
- **绑定期强契约校验**：校验 `action_mode`、`supports_vision` 与（连续模式下的）`action_space_id` / `observation_space_id` 是否与目标 Body 兼容，不兼容当场以语义错误拒绝绑定。

### 3.2 四类标准协议驱动与有状态会话支持

| 协议驱动（`protocol`） | 支持模式（`ActionMode`） | 典型外部服务 | 特性 |
| --- | --- | --- | --- |
| **`djev_evaluate`** | `discrete_choice` | `DJev-serve` (`POST /api/evaluate`)、NanoJev、TypeSafe Jev API | **数据驱动动态拼题**（按 Body 传入的 `options` + 任意 `decision_axes[]` + 可选 `escalate` 一次前向并行打分，零写死问题名），支持 Prefix Cache、多模态图像与完整概率分布。 |
| **`openai_structured`** | `structured_command`、`discrete_choice` | Groq / Cerebras / vLLM / SGLang / Gemini Flash-Lite 等 OpenAI-compat 极速端点 | 关推理（`reasoning_effort=none`）+ Strict JSON Schema，极短输出（<= 64 tokens）。 |
| **`vla_action_chunk`** | `action_chunk` | 远程 LeRobot / SmolVLA / π0.5 / GR00T / GameDojo / NitroGen / 商业 VLA API | 传多视角视觉帧 + 命名数值 `tensors` + `intent` + 可选 `rtc_frozen_prefix`（异步轨迹补全），返回 `horizon` 步动作块 + 可选 `stop_prob`（SparkVLA 联合停止感知）。 |
| **`http_custom`** | 任意声明模式 | 第三方或自研自定义远程策略服务 | 直接透传规范 JSON/WS `CerebellumStepRequest` / `CerebellumStepResponse`，零胶水适配新模型。 |

**可选有状态会话生命周期（兼容时序 VLA）**：
- 若小脑配置声明 `stateful_session = true`，`CerebellumDriver` 在 `attach` 时创建或分配 `session_id`，每拍仅发送增量单帧（服务端自行维护时序缓冲/KV-Cache），在 `detach`、`EmergencyHold` 或切换小脑时显式发送 `reset(session_id)`；
- 无状态端点（如 `djev_evaluate`、`openai_structured`）忽略 `session_id`，靠 `prefix_cache_key` 加速。

### 3.3 规范请求 / 响应信封（零领域假设）

#### `CerebellumStepRequest`

```json
{
  "request_id": "req_01j...",
  "session_id": "sess_01j...",
  "body_id": "body_alpha",
  "directive_rev": 7,
  "step_seq": 412,
  "prefix_cache_key": "sha256:9f3a...",
  "budget_ms": 400,

  "directive": {
    "intent": "自然语言核心意图",
    "rules": ["约束与上报准则..."],
    "params": {}
  },

  "perception": {
    "seq": 1028,
    "ts_ms": 1796738000120,
    "summary_text": "Body 投影的紧凑状态摘要",
    "state": {},
    "tensors": [
      { "name": "proprio", "shape": [8], "values": [0.1, -0.2, 0.0, 0.5, 0.0, 0.0, 0.0, 1.0] }
    ],
    "frames": [
      { "camera_id": "cam_0", "mime": "image/jpeg", "width": 512, "height": 288, "data_base64": "..." }
    ],
    "cues": [
      { "source": "env_audio", "text": "watch out left", "age_ms": 420 }
    ],
    "active_execution": {
      "action_id": "opt_1",
      "elapsed_ms": 650,
      "progress": 0.45,
      "interruptible": true,
      "stalled": false
    }
  },

  "action_request": {
    "mode": "discrete_choice",
    "options": [
      { "id": "opt_1", "label": "可执行合法候选 1", "tags": ["move"], "target_ref": "ref_a", "interruptible": true, "preempt_hysteresis": false },
      { "id": "opt_2", "label": "可执行合法候选 2", "tags": ["safety"], "target_ref": null, "interruptible": true, "preempt_hysteresis": true }
    ],
    "decision_axes": [
      { "name": "speed_mode", "instructions": "选择执行节奏", "choices": { "careful": "缓慢精确", "normal": "常规", "fast": "快速" } }
    ],
    "escalation_codes": ["goal_done", "blocked", "notable_event", "emergency"],
    "chunk_spec": null
  }
}
```

#### `CerebellumStepResponse`

```json
{
  "request_id": "req_01j...",
  "cerebellum_id": "policy_primary",
  "directive_rev": 7,
  "step_seq": 412,
  "latency_ms": 58,

  "decision": {
    "mode": "discrete_choice",
    "selected_option_id": "opt_2",
    "axis_choices": { "speed_mode": "fast" },
    "action_chunk": null,
    "stop_prob": 0.04
  },

  "confidence": {
    "top1_prob": 0.91,
    "normalized_entropy": 0.14,
    "candidate_mass": 0.99,
    "distribution": { "opt_2": 0.91, "opt_1": 0.09 }
  },

  "escalation": {
    "code": null,
    "urgency": "normal",
    "halt_cerebellum": false,
    "confidence": 0.96,
    "reason": null
  }
}
```

---

## 4. 核心设计三：通用本体协议（Body Protocol `om-body/0-alpha`）

### 4.1 传输拓扑与双帧编码

为满足第三方独立仓库（游戏客户端 Mod、仿真脚本、NAT 后的物理机器人）零障碍接入，支持三种传输形态跑同一套 `om-body/0-alpha` 协议：
1. **反向 WebSocket（主推默认）**：外部 Body 主动连接 `wss://<host>/v1/body`（携带 `om-embodied body token create` 颁发的每本体独立 Bearer Token），端侧无需公网 IP 或端口映射；
2. **本机 `stdio` 子进程托管**：类似本地 MCP Server，在配置中登记启动命令，由 `oms-ext-embodied` 自动托管启停（使用换行分隔 JSON 帧，可选内联媒体）；
3. **正向 WebSocket（可选补充）**：`oms-ext-embodied` 主动连接局域网固定地址的 Body 服务端。

**WebSocket 混合帧编码（JSON 控制 + Binary 视觉）**：
- **Text Frame（JSON-RPC 风格信封）**：承载全部控制消息、状态摘要、离散候选、动作执行指令、工具调用与事件；纯文本 Body 只需实现 Text Frame。
- **Binary Frame（零 Base64 膨胀媒体帧）**：采用极简固定头（`magic: [u8; 4] = b"OMBF"`, `version: u8`, `media_kind: u8`, `header_len: u16`, JSON 元信息 `{ frame_id, camera_id, seq, ts_ms, mime, width, height }` + 裸图像字节）。紧随其后的 `body.perception` 文本帧通过 `frame_id` 引用该图像（或直接按 `(camera_id, seq)` 关联），避免 33% Base64 膨胀与序列化抖动。

### 4.2 六个原子协议原语（彻底合并 `observe` + `options` 消除 TOCTOU）

| 原语 | 方向 | 语义与关键字段 |
| --- | --- | --- |
| **1. `body.handshake`** | Body ⇄ Ext | Body 声明自描述清单：`protocol_version: "om-body/0-alpha"`、`body_id`、`display_name`、`kind_label`（仅展示用，核心逻辑不分支）、`supported_action_modes`、`observation_schema?`、`action_space_spec?`（连续模式必填：各维名称/单位/范围/坐标系）、`directive_params_schema?`、`cameras[]`、`decision_axes[]`、`escalation_codes[]`、`domain_tools: Vec<CapabilitySpec>`（遵循 `additionalProperties: false`）、`skills[]`、**`require_safety_unlock: bool`**、**`watchdog_ms: Option<u64>`**、`hysteresis_hint?`、`max_hz`。Ext 回传协商结果：`negotiated_vision: bool`、`negotiated_max_hz`、`heartbeat_ms`。 |
| **2. `body.perception`（推流）/ `body.sense`（原子拉取）** | Body → Ext（推）<br />Ext → Body（按需拉） | **同 tick 原子快照**：`seq`、`ts_ms`、`summary_text`、`state`、`tensors[]`、`frames[]`（仅在 `negotiated_vision == true` 或 `sense(include_vision=true)` 时携带）、`cues[]`（只读环境感官线索）、`active_execution`、以及离散模式下的 **`options[]`（与 state 严格同 tick，彻底消除 TOCTOU 与双重 RTT！）**。高频推流严格 Latest-Wins，接收端丢弃 `seq <= last_seq`。 |
| **3. `body.execute`** | Ext → Body | 下发小脑决策：`directive_rev`、`seq`、`valid_until_ms`，负载为 `Discrete { option_id, axis_choices?, params? }` 或 `ActionChunk { chunk_id, dt_ms, action_space_id, steps }`。Body 校验 `seq` 单调、未超 `valid_until_ms` 且处于安全限幅后交本地 S0 执行，返回 `accepted \| stale_dropped \| safety_rejected`。 |
| **4. `body.stop`** | Ext → Body | `mode: SoftPause \| EmergencyHold`、`directive_rev`、`reason`。清空在途队列并令本体进入安全停机态。 |
| **5. `body.invoke_tool`** | Ext → Body | 透传大脑调用的 System-2 精确领域工具：`call_id`、`tool_name`、`args`、`timeout_ms`。支持双向 `body.tool_progress`（映射 O-Machine `CapabilityProgress`）与 `body.tool_cancel`（联动 `CancelToken`），返回无损 `CapabilityOutput { parts, is_error }`（支持引用 Binary 帧转存 `/v1/blobs`）。 |
| **6. `body.event`** | Body → Ext | 异步硬事件流：`Emergency { code, summary, frame_id? }`、`Alert { code, urgency, summary, frame_id? }`、`HumanTakeover { active, holder? }`、`SafetyLockChanged { locked, reason }`、`ExecutionStuck { action_id, elapsed_ms }`。 |

### 4.3 方案 A 领域工具挂载与防缓存抖动机制

- Body 握手携带的 `domain_tools` 由 `om-ext-embodied` 动态注册为独立 O-Machine `CapabilityGroup`（名称归一化为 `ext_embodied_b_<slug>`，满足内核 `<= 30` 字符与防碰撞约束，受每 Body 工具数上限保护），直接享受内核 Spec 0020 的编译期 `jsonschema` 预校验与 `BotPolicy` 细粒度隔离；
- **断连宽限期（Grace Window，可配置，默认 `300s`）**：Body 短暂网络抖动断连时，**保留其 `CapabilityGroup` 挂载不注销**（保护 Bot 的 Prompt KV-Cache），期间工具调用返回语义化 `[temporarily_unavailable] body offline, waiting for reconnect`；仅超出宽限期或 Operator 显式移除 Body 时才注销；
- 若某 Body 的 `domain_tools` 为空（如纯视觉无 API 的黑盒游戏或纯端到端 VLA 机械臂），则不注册额外组，完全由通用 `embodied` 组驱动。

---

## 5. O-Machine 接入契约、工具面与运维接口

### 5.1 最小权限清单（已移除 `timeline_submit`）

```toml
schema_version = 1

[extension]
id = "embodied"
version = "0.1.0"
name = "Embodied Dual-Brain Runtime"
description = "Domain-agnostic System-2/System-1 real-time embodiment orchestrator connecting O-Machine Bots with pluggable remote Cerebellum APIs and external Body Adapters"
protocol = "om-ext/0-alpha"

[runtime]
command = "bin/oms-ext-embodied"
args = []
cli_command = "bin/om-embodied"
pass_env = []

[permissions]
upcalls = ["capability", "hook", "control", "signal", "skill"]
hook_points = ["before_infer"]
control_provide = ["embodied"]
signal_emit = ["embodied"]
syscalls = ["storage", "secrets", "bot_control"]
```

- 严格最小权限：无 `timeline_submit`（绝不绕过 Foreground）、无 `timeline_read`（不读私聊）、无 `inference`（高频小脑直连独立远程端点）、无 `prompt`（不碰全局人格槽位）。

### 5.2 通用大脑工具面（`AgentExposure::Bot`，6 个正交原语）

全部工具声明 `"additionalProperties": false`，配合各 Body 动态注册的 `ext_embodied_b_<slug>__*`（方案 A）构成完整大脑操作面：

| 工具（`ext_embodied__*`） | 作用 | `InterruptPolicy` | 参数摘要 |
| --- | --- | --- | --- |
| `list_bodies` | 列出已注册/在线 Body、租约归属、使能锁状态与绑定小脑 | `Cancel` | `(include_offline?: bool)` |
| `attach` | 为当前 `ctx.bot_id()` 申请目标 Body 的独占控制租约 | `Cancel` | `(body_id, cerebellum_id?)` |
| `detach` | 停下小脑并释放租约 | `Atomic` | `(body_id?)` |
| `set_directive` | 下发或原子更新指令卡（递增 `directive_rev`），启动/切换 S1 闭环 | `Atomic` | `(body_id?, intent, rules?, params?, cerebellum_override?, ttl_secs?)` |
| `stop` | 立即停止小脑循环与本体动作，保留附身租约 | `Atomic` | `(body_id?, emergency?: bool, reason?)` |
| `observe` | 触发原子 `body.sense` 深度观测或抓拍视觉帧（常规状态已由 `BeforeInfer` 自动注入） | `Cancel` | `(body_id?, include_vision?: bool, cameras?: [string])` |

### 5.3 Control Plane (`embodied.*`) 与伴生 CLI (`om-embodied`)

- **小脑注册表**：`embodied.cerebellum.{list, upsert, remove, test}`（`om-embodied cerebellum add/list/test/remove`）
- **Body 管理与安全控制**：`embodied.body.{list, register, remove, bind_cerebellum, token_create, token_revoke, unlock, lock, detach}`（`om-embodied body list/bind/token/unlock/lock`）
- **运维、急停与黑匣子**：`embodied.status`、`embodied.session.inspect`、`embodied.session.trace`（读取环形黑匣子轨迹）、`embodied.session.emergency_stop`（人类最高优先级 Kill-Switch）
- **自定义信号（`signal_emit = ["embodied"]`）**：`embodied.body.online`、`embodied.body.offline`、`embodied.session.escalated`、`embodied.session.emergency`、`embodied.session.safety_lock_changed`

---

## 6. 底座实现与验证策略（聚焦 `om-ext-embodied` 本身）

在接入任何具体游戏或物理机器人之前，先用**纯 Rust 确定性 Mock 生态**把底座全部机制与边界条件打穿：

1. **核心模块划分**（对齐 `extensions/browser` / `extensions/scheduler` 风格，`[lib] test = false`、`unsafe_code = "forbid"`）：
   - `contract.rs`（`BodyProtocol`、`CerebellumRequest/Response`、Control RPC 与 Tool DTO）
   - `env.rs`（`OMACHINE_EMBODIED_*` 唯一环境变量注册表）
   - `vault.rs`（HKDF + AEAD 隔离密钥库：小脑 API Key 与 Body Token 哈希）
   - `cerebellum/{mod.rs, registry.rs, djev.rs, openai.rs, vla_chunk.rs, custom.rs}`
   - `body/{mod.rs, protocol.rs, ws_server.rs, stdio.rs, framing.rs}`
   - `coordinator/{mod.rs, session.rs, loop_runner.rs, hysteresis.rs, escalation.rs, recorder.rs}`
   - `handler.rs`、`client.rs`、`cli/{mod.rs, ui.rs}`、`bin/{oms_ext_embodied.rs, om_embodied.rs}`
2. **必须覆盖的底座回归测试场景（零外部 GPU / 零真实游戏依赖）**：
   - `directive_rev` 迟到响应丢弃（模拟慢网络回包晚于 `stop` / 新 `set_directive`）；
   - 单飞背压 + Latest-Wins（Body 20Hz 推流、小脑 200ms RTT 时不堆积队列、永远处理最新帧）；
   - 切换滞回防震荡与 `preempt_hysteresis` 瞬时抢占；
   - `require_safety_unlock = true/false` 安全锁、人工急停 `PausedByHuman` 与恢复行为；
   - 方案 A 动态 `CapabilityGroup` 注册、断连宽限期内保缓存返回 `[temporarily_unavailable]`、超时摘除与内核 `jsonschema` 校验；
   - S1/S2 仲裁：大脑调用 Body 领域工具期间 S1 挂起，Body 突发 `Emergency` 时立刻取消工具 `CancelToken` 并以 `Priority::Urgent` 唤醒 Bot；
   - 第三方 Body 恶意文本截断与 `<untrusted_body_telemetry>` 边界隔离；
   - 多小脑按 Body / `cerebellum_override` 动态切换、模式不兼容拦截、熔断切 `fallback_id`、以及 `cerebellum = none` 纯大脑降级模式；
   - `BotStatus::Closed` 与 `Signal::TokenRevoked` 确定性清理与停止。
