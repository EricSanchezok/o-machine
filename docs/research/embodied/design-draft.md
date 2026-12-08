# O-Machine 通用实时具身扩展（`extensions/embodied`）架构与双接口设计稿

> 状态：Draft（设计讨论底稿）｜基准核心：`main` (`e026502`)｜对应 Draft Spec：[draft-embodied-extension.md](../../specs/draft-embodied-extension.md)

本文档用于讨论 O-Machine 第一方通用实时具身大小脑扩展（暂定包名 `om-ext-embodied`，守护进程 `oms-ext-embodied`，伴生 CLI `om-embodied`）的核心架构与两个最关键的通用接口：**小脑推理接口（Cerebellum Policy Interface）** 与 **本体接入协议（Body Protocol）**。设计严格遵守 O-Machine 微内核边界——**零内核改动**，全部能力构建于 `om-ext/0-alpha` 扩展平面之上。

---

## 1. 设计前提与最新核心对齐

### 1.1 已确认的四项顶层约束

1. **大脑 = 核心内置 `Bot` 模型（无需定制或微调）**：大脑由 O-Machine 专职 `Bot` 承担，直接复用内核 `LiveConfig` 的 `bot_model`（未配时回退 `default_model`，见 [crates/kernel/src/runtime/config.rs](../../../crates/kernel/src/runtime/config.rs)）。通用前沿大模型负责长程规划、社交理解、任务拆解与失败反思，不引入专用具身大脑训练。
2. **小脑 = 扩展内部多模型注册表，100% 远程 API 接口化**：小脑模型迭代极快且按本体/任务高度分化，必须支持在扩展内部配置、增删、探活与热切换多个小脑模型，并按 Body 或具体任务动态路由。扩展本身**绝不内嵌本地模型推理引擎或权重**；所有小脑统一通过网络协议接口（HTTP / WebSocket）调用外部推理服务（可部署在第三方云 API、按需云 GPU、实验室机器或局域网主机），以 **1–20 Hz** 现实频率运行，将网络 RTT（30–250 ms）作为一等公民纳入异步控制设计，而 50–1000 Hz 物理闭环与安全底线永远留在 Body 本地。
3. **两个核心接口彻底领域无关**：扩展本体（`om-ext-embodied`）中**不得出现任何 Minecraft 或单一机器人型号的硬编码词汇**。今天接 Minecraft（Body #1），未来换泰拉瑞亚、异星工厂、桌面桌宠、机械臂或 ROS2 移动机器人，只需编写或接入对应的 **Body Adapter** 并绑定合适的小脑配置，上层编排与 O-Machine 接入层零改动。
4. **零 O-Machine 内核改动**：完全基于现有 `WS /v1/extension`（5 Upcalls × 10 Syscalls）落地，并严格对齐最新 `main` (`e026502`) 的全部新契约。

### 1.2 最新 `main` 核心改动核对（`9c177e7..e026502`）

近期主线落地了多项直接利好本扩展的新基础设施，设计上全部原生复用、不重复造轮子：

| 主线新能力 | 对应文档 | 对 `om-ext-embodied` 的直接影响 |
| --- | --- | --- |
| **多模态媒体编译与 4 协议图结果对齐** | [ADR 0014](../../decisions/0014-multimodal-media-pipeline-and-context-lifecycle.md) | 视觉帧/截图只需流式写入 `/v1/blobs` 并以 `Part::Blob` 返回或随 `bot.talk` 发送，OpenAI / Anthropic / Gemini 四协议自动压缩、去重、保 KV-Cache 冷回收，且支持 `read_blob` 回读。 |
| **认知长期记忆扩展（`om-ext-memory`）** | [Spec 0016](../../specs/0016-memory-extension.md) | 扩展自身**不建长期偏好/记忆库**；跨局陪玩默契与“小脑易懂措辞”等长期经验统一交由 Bot 时间线、`om-ext-memory` 与 `SkillRegistry` 承载。 |
| **浏览器扩展范式（`om-ext-browser`）** | [Spec 0017](../../specs/0017-browser-extension.md) | 确立了外部状态世界的标准扩展模板：`< 1ms` 内存态 `BeforeInfer` 注入（仅对绑定 Bot 生效、Foreground 返回空）、HKDF 派生 AEAD 本地密钥库、`BotStatus::Closed` 自动清理资源、`host`/`client` 双 feature 拆分。 |
| **对称扩展鉴权与外部 Sidecar 平权** | [Spec 0018](../../specs/0018-symmetric-extension-authorization.md) | 无论 `oms-ext-embodied` 运行在云端 `oms` 托管模式还是玩家本地/机器人伴随计算节点（`[[extensions.external]]` / `om pair create --extension-manifest`），均享有完全对称的 `PlaneAccess::EXTENSION` 最小权限集合。 |
| **被动纸带追加与 Token 吊销信号** | [Spec 0019](../../specs/0019-passive-tape-append-and-auth-revocation-signals.md) | `event.append`（`SyscallScope::TimelineAppend`）可在不触发 Foreground LLM 推理的前提下，把已完成的具身里程碑或黑匣子摘要被动写入 `Timeline::Foreground` / `Timeline::Channel`（自动触发 `om-ext-memory` 提炼）；`Signal::TokenRevoked` 保障凭据吊销时毫秒级驱逐外部会话。 |
| **语义化能力错误与内核 Schema 预校验** | [Spec 0020](../../specs/0020-semantic-capability-error-architecture.md) | `invoke_capability` 返回无损 `Result<CapabilityOutput, ExtensionHandlerError>`；所有工具 JSON Schema 必须声明 `"additionalProperties": false`，内核注册时预编译校验，扩展侧只需返回结构化语义错误码（`invalid_argument` / `conflict` / `temporarily_unavailable` / `timeout`）。 |
| **自适应调度与自定义信号触发** | [Spec 0021](../../specs/0021-scheduler-extension.md) | 扩展可通过 `signal_emit = ["embodied"]` 发布关键具身事件（如到达、状态切换、异常告警），天然与 `om-ext-scheduler` 的 `until_signal` 协作。 |
| **握手严格先于信号与 Upcall** | `e026502` | `ExtensionPlane` 保证 `Registered` 先于一切 `Signal` / `Upcall`，消除扩展重连时 `SignalTopic::Bots` 订阅竞态。 |
| **同级设计：实时媒体代理（`om-ext-realtime`）** | `feat/realtime-extension` (`ADR 0021`) | 职责严格正交：`om-ext-realtime` 专注 WebRTC/LiveKit UDP 音视频与人工遥操作 Floor Control（零 LLM 工具）；`om-ext-embodied` 专注大小脑认知闭环与 Body 控制。人工接管 Floor Control 时，`om-ext-embodied` 可自动挂起小脑（`PausedByHuman`）避免人机抢控制权。 |

---

## 2. 核心设计一：大小脑协同架构与职责分配

### 2.1 四层时间尺度与系统拓扑

整个系统按**延迟量级**与**认知职责**严格划分为四层，每一层只解决本时间尺度内的问题，绝不越界：

```mermaid
flowchart TB
    subgraph CLOUD["O-Machine Cloud Kernel (oms · 零改动)"]
        FG["L3 · Foreground（统一伴侣主线）\n跨设备连续记忆 · 人类对话 · 多 Bot 编排"]
        BOT["L2 · Embodied Bot（慢大脑 S2 · core bot_model · 0.2–2 Hz）\n开放意图理解 · 长程任务规划 · 复杂精确操作 · 失败诊断与反思"]
        FG <-->|"talk (异步协作)"| BOT
    end

    subgraph EXT["om-ext-embodied（通用大小脑运行时 · 100% 领域无关）"]
        REG["Cerebellum Registry\n多小脑配置 · 凭据隔离 · 路由与降级"]
        COORD["Session Coordinator\nBody↔Bot 租约 · directive_rev · S1/S2 仲裁"]
        LOOP["Cerebellum Loop (1–20 Hz)\n状态投影 · 异步单飞推理 · 话语快通路"]
        GATE["Escalation Gate\n联合上报 · 置信度/熵门控 · 冷却去抖"]
        COORD --> LOOP --> REG
        LOOP --> GATE
    end

    subgraph REMOTE_POLICY["远程小脑推理服务（独立部署，任意位置）"]
        P1["DiscreteChoice API\n如 DJev / NanoJev / Jev API"]
        P2["StructuredCommand API\n如 OpenAI-compat 极速小模型"]
        P3["ActionChunk VLA API\n如远程 π0 / GR00T / LeRobot / GameDojo"]
    end

    subgraph BODIES["Body Adapters（L0 脊髓与物理本体 · 20–1000 Hz 本地执行）"]
        B1["Body #1: Minecraft\nMod 或 Mineflayer + 本地寻路/防溺水防岩浆"]
        B2["Body #2: 其他游戏\nTerraria / Factorio / 视觉键鼠"]
        B3["Body #3: 物理机器人\nROS2 / 机械臂 / 桌宠 + 硬件急停与 Watchdog"]
    end

    BOT <-->|"WS /v1/extension\nCapability / BeforeInfer / bot.talk / Signal / Skill"| COORD
    GATE -->|"bot.talk (Urgent/High/Normal)\n或被动 event.append"| BOT
    REG <-->|"HTTP / WS (Cerebellum Policy Interface)"| P1
    REG <-->|"HTTP / WS"| P2
    REG <-->|"HTTP / WS"| P3
    COORD <-->|"Body Protocol (WS / IPC)"| B1
    COORD -.->|"同一协议"| B2
    COORD -.->|"同一协议"| B3
```

### 2.2 四层职责划分与“禁止越界”红线

| 层级 | 运行载体与频率 | 核心职责 | 严禁越界的红线 |
| --- | --- | --- | --- |
| **L3 统一伴侣主线** | `Foreground`（`default_model`） | 维持跨设备、跨任务的唯一人类主线；决定何时指派/唤醒哪个 Embodied Bot；对外显式 `send` 汇报有叙事价值的进展。 | 严禁直接高频干预游戏/机器人动作；严禁被小脑的细碎 tick 事件刷屏。 |
| **L2 慢大脑（S2）** | `Bot`（`bot_model`，建议开 Thinking） | 1. 理解人类模糊、社交与长程意图；<br />2. 给小脑下发/更新 **自然语言战术指令卡（`Directive`）** 与约束/唤醒条件；<br />3. 直接执行**低频精确、多步计划式**的 Body 领域工具（如 MC 合成链/箱子整理/蓝图建造，机器人对接充电桩）；<br />4. 处理小脑上报的异常、卡死、阶段完成与战略改向；<br />5. 按需决定切换哪一个小脑配置。 | 严禁把大模型放进高频主循环（如每 200ms 调一次 `observe` 再做决定）；严禁靠 `Bot` 维持物理安全。 |
| **L1 快小脑（S1）** | `om-ext-embodied` + 远程小脑 API（1–20 Hz） | 1. 在大脑下发的 `Directive` 约束下，将高频实时态势（及可选视觉帧）翻译为当拍最合适的**临场动作**与**姿态**；<br />2. 消化局部常规权衡（跟随节奏、避让队友、临场战斗、避障微调）；<br />3. **联合判定是否停止/上报大脑**（吸收 SparkVLA / HiSTEVE 结论）；<br />4. 执行现场人类短话语的**百毫秒级快通路本能反应**（吸收 HLA）。 | 严禁擅自更改长期战略目标；严禁持有跨天长期记忆状态；严禁在无确认门控下每拍唤醒大脑。 |
| **L0 脊髓与本体（S0）** | `Body Adapter` 本地（20–1000 Hz） | 1. 连续运动控制（寻路、平滑转向、关节伺服、轨迹插值）；<br />2. **不经过任何模型的物理安全硬底线**（MC 溺水浮起/岩浆脱困/苦力怕硬闪避，机器人碰撞急停/限力/Dead-Man Watchdog 断连刹车）；<br />3. 将真实世界压缩为结构化状态投影（`observe`）与物理合法候选池（`options`）。 | 严禁在 Body 侧硬编码高阶业务玩法（如“火把永远插左墙且挖矿给 Eric”）；严禁假定网络永不断连。 |

### 2.3 Body 会话状态机与控制权仲裁

每个在线 Body 在 `om-ext-embodied` 内维护一个确定性的单所有权状态机，根除大脑、小脑、人工接管三方抢控制权的竞态：

```mermaid
stateDiagram-v2
    [*] --> Detached: Body 上线注册
    Detached --> AttachedIdle: Bot attach 获取独占租约
    AttachedIdle --> CerebellumActive: Bot 下发 set_directive
    AttachedIdle --> BrainToolActive: Bot 调用精确领域工具
    CerebellumActive --> BrainToolActive: Bot 调用精确领域工具\n(挂起 S1 普通输出，保留危险监控)
    BrainToolActive --> CerebellumActive: 工具完成且原 Directive 仍有效\n(自动恢复小脑循环)
    BrainToolActive --> AttachedIdle: 工具完成且无有效 Directive
    CerebellumActive --> AttachedIdle: Bot stop / Directive 达成停止
    CerebellumActive --> EmergencyHold: S0 硬安全触发或 S1 emergency
    BrainToolActive --> EmergencyHold: S0 硬安全触发(抢占中止工具)
    EmergencyHold --> AttachedIdle: 脱离险境并已通知 Bot
    CerebellumActive --> PausedByHuman: 人工急停或 realtime Floor Control 接管
    BrainToolActive --> PausedByHuman: 人工接管
    PausedByHuman --> AttachedIdle: 人工交还控制权(绝不未经大脑静默续跑)
    AttachedIdle --> Detached: Bot detach / Bot Closed / 租约超时
    Detached --> [*]: Body 离线
```

关键仲裁不变量：
1. **单写者本体租约**：同一时刻一个 Body 最多绑定给一个 `BotId`（防止两个 Bot 同时指挥同一具身体打架）；当该 `Bot` 收到 `Signal::BotStatusChanged { status: Closed }` 时，自动 `body.stop(SoftPause)` 并释放租约。
2. **乐观版本防竞态（`directive_rev`）**：大脑每次调用 `set_directive` 或 `stop` 均严格单调递增 `directive_rev: u64`。小脑每拍网络推理请求携带发包时的 `directive_rev`；网络回包抵达时若 `resp.directive_rev < current_rev`，**无条件丢弃该迟到决策**，彻底消灭“你刚喊停，半秒前在途的推理回来又挥了一镐”的幽灵动作。
3. **S1 / S2 协作挂起与安全穿透**：大脑执行精确领域工具（例如“合成 16 支火把”或“打开箱子取铁”）期间，Coordinator 暂停向 Body 下发小脑普通动作，但**继续消费 Body 的硬事件与 S0 安全保护**；一旦触发紧急危险（如苦力怕嘶嘶声或机器人碰撞告警），立即取消在途工具的 `CancelToken`、进入 `EmergencyHold` 并以 `Priority::Urgent` 唤醒大脑。
4. **人工接管硬优先**：无论是通过 `om-embodied stop` 急停，还是监听到 `om-ext-realtime` 的 Floor Control 人工接管信号，Coordinator 立即进入 `PausedByHuman` 并执行 `body.stop(SoftPause)`；人工交还后回到 `AttachedIdle` 并通知大脑，绝不自作主张继续执行过期的旧 Directive。

### 2.4 五大核心协同机制

#### 机制 A：大脑 → 小脑的 `Directive`（自然语言 + 软硬约束 + 唤醒准则）

大脑给小脑下发的不是硬编码场景 enum，而是一份领域无关的结构化指令卡：

```json
{
  "directive_rev": 7,
  "intent": "跟随玩家 Eric 探索矿洞；他挖矿时你保持在侧后方 3–5 格照明并清怪，火把优先插在左墙。",
  "constraints": {
    "forbidden_targets": ["diamond_ore"],
    "preferred_categories": ["follow", "lighting", "combat", "self_care"],
    "max_distance_from_anchor": 12.0,
    "anchor_ref": "player:Eric"
  },
  "spatial_anchors": [
    { "id": "cave_entry", "label": "洞口集合点", "coords": [104.0, 62.0, -38.0], "frame": "world" }
  ],
  "escalation_rules": [
    "发现 diamond_ore 时立刻停手不要挖，并以 notable_discovery 上报大脑",
    "火把数量降为 0 或与 Eric 失联超过 15 秒时以 blocked 上报大脑",
    "血量低于 35% 或陷入无法脱困地形时以 emergency 上报大脑"
  ],
  "cerebellum_override": null,
  "ttl_secs": 1800
}
```

- **Prefix 缓存友好**：`intent + constraints + spatial_anchors + escalation_rules` 在 `directive_rev` 不变期间保持字节级稳定，作为小脑请求的静态 `prefix`（由 `prefix_cache_key = hash(body_id, directive_rev)` 标识），在 DJev-serve 或支持前缀缓存的推理端点上获得极高 KV-Cache 命中率。
- **支持 `cerebellum_override`**：同一具 Body 默认绑定一个主力小脑（如 `djev-mc-survival`），当大脑判断当前进入高强度 PvP 或需要视觉精细操作时，可在 `Directive` 里显式指定切换到另一个已注册小脑（如 `djev-mc-pvp` 或 `vla-vision-mc`），任务结束后自动回切默认小脑。

#### 机制 B：三道门控精准唤醒（Escalation Gate）

小脑每秒可能跑 5–10 拍，但唤醒大脑（消耗强模型 Token）必须克制且精准，统一经过三道门控：

1. **Gate 1 — 小脑显式联合上报**：小脑每拍与动作选择并行评估 `escalation.kind ∈ { none, goal_done, blocked, notable_discovery, emergency }`。非 `emergency` 级别需满足去抖（默认连续 `confirm_ticks = 2` 拍命中或置信度 `>= 0.75`）才放行，过滤单帧抖动。
2. **Gate 2 — 置信度 / 熵异常兜底**：当小脑返回概率分布（如 DJev）且连续 `N` 拍（默认 5 拍）出现 `top1_prob < min_confidence`（如 `0.35`）或归一化熵超阈值，或者 Body 连续 `M` 秒上报同一动作无物理位移/进度停滞（Stuck Detection），Gate 自动合成 `escalation(kind = "uncertain_or_stuck")` 叫醒大脑诊断。
3. **Gate 3 — Body 硬事件直通**：Body 推送的 `Emergency`（死亡/残血/硬件故障/急停）、`HumanUtterance`（慢通路副本）与 `BrainToolFinished` 不经小脑投票，直接进入 Gate 路由。

**唤醒路由与冷却**：
- 按 `(body_id, escalation_kind)` 施加冷却窗口（普通类默认 `5s`，`emergency` 无冷却但按 `idempotency_key` 幂等去重）；
- 统一通过 `SyscallScope::BotControl` 调用 `bot.talk(bot_id, parts, priority, idempotency_key)` 唤醒绑定的 Embodied Bot（`emergency` 用 `Priority::Urgent` 抢占当前步，`notable_discovery`/`blocked`/`HumanUtterance` 用 `Priority::High`，常规完成用 `Priority::Normal`），必要时附带最新截图 `Part::Blob`；
- 对于不需要唤醒 Foreground 思考、但值得记入主线/记忆的重大外部完成事实（例如人工接管结束、长程具身任务阶段摘要），后续可选配合 `event.append`（`SyscallScope::TimelineAppend`）被动落盘，避免无谓触发 Foreground 对话。

#### 机制 C：人类现场话语的“快慢双通路”（HLA 范式）

当人类在游戏内聊天框发言、或通过伴随语音（含未来 `om-ext-realtime` 转写）对具身伙伴喊话时：
1. **快通路（0 额外大脑等待，100–300 ms 生效）**：Body Adapter 发出 `HumanUtterance { speaker, text, ts_ms, is_urgent_hint }`，Coordinator 立刻将其写入小脑循环的短期环形队列 `recent_utterances`（保留近 10 秒），下一拍小脑即可立刻本能反应（如听到“停！退后！”当拍切 `hold`/`retreat`）。
2. **慢通路（异步语义收敛）**：同时按通道配置送入 O-Machine（直通 Embodied Bot 的 `bot.talk(priority=High)`，或在“统一通道模式”下经 `timeline.submit` 进 Foreground）。大脑结合完整对话上下文判断是否要修改 `Directive`、调用工具或口头回复；新 `directive_rev` 生效后自动清空已被消费的 `recent_utterances`，无缝接管。

#### 机制 D：KV-Cache 友好的四区上下文投影（对齐 `om-ext-browser`）

- **`Zone 0B`（Foreground 静态 `claim`）**：仅声明当前在线的 Body 清单与一句话能力摘要（如 `embodied: control attached real-time bodies (minecraft-survival [online], ros2-rover [offline]) via dual-brain directives`），不污染前台工具 Schema。
- **`Zone B0C`（Bot 静态 `instructions` + `UpcallKind::Skill`）**：说明通用大小脑协作协议（何时改 `Directive`、何时直接调精确工具、严禁循环轮询 `observe`），并挂载各 Body 声明的操作手册 Skill。
- **`Zone 3A`（`BeforeInfer` Hook，`< 1ms` 内存组装，`<= 2 KiB`）**：
  - `Foreground` 与未绑定任何 Body 的普通 `Bot`：**直接返回空 `Vec::new()`**；
  - 已绑定 Body 的 `Embodied Bot`：每次推理前自动注入紧凑的结构化文本快照（吸收 2026 Hi-VLA Study 结论——结构化描述显著防止复杂任务下 VLM 忽视画面）：
    ```text
    [Embodied Body: mc-survival (kind=game, state=cerebellum_active)]
    cerebellum=djev-mc-main (discrete_choice, avg_rtt=58ms) | directive_rev=7
    intent="跟随 Eric 探索矿洞；侧后方照明插左墙；不挖钻石"
    pose=(118.4, 59.0, -42.1) yaw=135 | vitals={hp:18/20, food:19/20, torches:9}
    nearby=[player:Eric@2.8m, block:iron_ore@3.1m, mob:zombie@11.5m]
    active_s0=follow(player:Eric) | recent_s1=[place_torch@left(ok), follow(Eric)]
    ```
- **按需视觉帧**：大脑仅在需要审视美学/复杂几何或排查异常时调用 `embodied__observe(body, include_vision=true)`，或者在 Escalation 附带 `Part::Blob`，由 ADR 0014 统一负责压缩与冷缓存回收。

#### 机制 E：高频网络延迟下的异步执行模型

由于小脑走远程 API（典型 RTT 30–250 ms），小脑循环必须遵循三条严格实时工程原则：
1. **单飞不积压（In-Flight = 1）**：每个 Body 最多允许 1 个在途小脑网络请求；若上一个请求尚未返回，绝不按固定定时器盲目堆叠并发请求，拿到响应并执行后再以**最新世界状态**发起下一拍（避免请求排队雪崩）。
2. **动态节流（Adaptive Cadence）**：允许按场景调节目标间隔（如警戒/战斗 `100ms`、常规巡航 `250–500ms`、静态等待 `1000ms`），节省远程 API 费用同时保持敏捷响应。
3. **超时与退化（Circuit Breaker）**：单次请求超过 `timeout_ms`（如 `600ms`）立即取消；连续失败达阈值（默认 `3` 次）自动切到配置的 `fallback` 小脑；若全部小脑不可用，发送 `body.stop(SoftPause)` 并以 `temporarily_unavailable` 上报大脑，绝不让本体失控。

---

## 3. 核心设计二：通用小脑接口（Cerebellum Policy Interface）

### 3.1 设计哲学：像 `crates/oracle` 一样管理小脑模型

正如 O-Machine 用 `crates/oracle` 统一驱动 OpenAI / Anthropic / Gemini 四种云端大脑协议，`om-ext-embodied` 在扩展内部构建 **小脑注册表（Cerebellum Registry）+ 协议驱动层（`CerebellumDriver`）**：

- **100% 外部 API 化**：每个小脑只是一个命名配置（`id` + `protocol` + `endpoint` + `model` + `auth_secret_ref` + `capabilities` + `limits`），通过 `embodied.cerebellum.*` Control RPC 和 `om-embodied cerebellum` CLI 热增删改查，**密钥存入加密隔离 Vault（绝不明文暴露给大模型或配置文件）**。
- **多小脑按 Body / 任务路由**：
  - 路由解析优先级：`Directive.cerebellum_override` → `Body 默认绑定表 (body_id -> cerebellum_id)` → `全局按模式默认 (discrete_choice / structured_command / action_chunk)` → `fallback_id`。
  - 每次切换前自动校验**模式兼容性**（例如某 Body 仅支持 `action_chunk`，禁止绑定仅支持 `discrete_choice` 的小脑，并在绑定或调用时立即返回清晰的语义化错误）。

### 3.2 统一覆盖三大范式的接口抽象

为了确保未来接入任意游戏模型或具身机器人 VLA API 都无需重构，`CerebellumDriver` 定义一个统一请求/响应信封，按 `ActionMode` 分成三种标准负载：

| 协议驱动（`protocol`） | 对应模式（`ActionMode`） | 典型外部服务 | 核心机制 |
| --- | --- | --- | --- |
| **`djev_evaluate`** | `DiscreteChoice` | UCSD `DJev-serve` (`POST /api/evaluate`)、NanoJev、TypeSafe Jev API | 单次前向并行评估 `action`、`posture`、`escalate`（支持多模态图像与 Prefix KV-Cache），直接返回**完整概率分布与置信度**。 |
| **`openai_structured`** | `StructuredCommand` | Groq / Cerebras / vLLM / SGLang / Gemini Flash-Lite / Qwen-Turbo 等任意 OpenAI-compatible 极速端点 | 关闭思考（`reasoning_effort=none` / `max_tokens <= 64`）+ Structured Outputs JSON Schema，从 `options[]` 或原子指令集中输出极短决策。 |
| **`vla_action_chunk`** | `ActionChunk` | LeRobot Async Policy Server、SmolVLA、π0/π0.5、GR00T、GameDojo / NitroGen 封装服务、未来商业 VLA API | 发送多视角视觉帧 + `proprioception` + 自然语言 `intent` + 可选 `rtc_frozen_prefix`（支持 Physical Intelligence RTC 异步补全），返回 `horizon` 步连续/键鼠动作块 + 可选 `stop_prob`（支持 SparkVLA 联合停止判定）。 |
| **`http_custom`** | 任意声明模式 | 自研或第三方自定义 HTTP/WS 策略服务 | 直接透传本协议定义的规范 JSON `CerebellumStepRequest` / `CerebellumStepResponse`，零胶水接入任意新模型。 |

### 3.3 规范请求与响应契约（Wire Contract）

#### 1. `CerebellumStepRequest`（`om-ext-embodied` → 远程小脑驱动）

```json
{
  "request_id": "req_01j...",
  "body_id": "mc-survival",
  "body_kind": "game",
  "directive_rev": 7,
  "step_seq": 412,
  "prefix_cache_key": "sha256:9f3a...",
  "budget_ms": 400,

  "directive": {
    "intent": "跟随 Eric 探索矿洞；侧后方照明插左墙；发现钻石不要挖立刻上报。",
    "constraints": { "forbidden_targets": ["diamond_ore"], "anchor_ref": "player:Eric" },
    "spatial_anchors": [
      { "id": "cave_entry", "label": "洞口集合点", "coords": [104.0, 62.0, -38.0], "frame": "world" }
    ],
    "escalation_rules": [
      "发现 diamond_ore 时上报 notable_discovery",
      "火把耗尽或与 Eric 失联超 15s 上报 blocked"
    ]
  },

  "observation": {
    "ts_ms": 1796738000120,
    "summary_text": "pose=(118.4,59.0,-42.1); hp=18/20; torches=9; Eric@2.8m ahead; dark_left_wall@(117,60,-43)",
    "structured_state": { "vitals": { "hp": 18, "max_hp": 20 }, "light_level": 4 },
    "proprioception": { "position": [118.4, 59.0, -42.1], "orientation": [0.0, 135.0, 0.0], "joints": [] },
    "frames": [
      { "camera_id": "first_person", "mime": "image/jpeg", "width": 512, "height": 288, "data_base64": "..." }
    ],
    "recent_actions": [
      { "step_seq": 410, "action_label": "follow(player:Eric)", "outcome": "running" }
    ],
    "recent_utterances": [
      { "speaker": "Eric", "text": "前面有点黑", "age_ms": 620 }
    ]
  },

  "action_request": {
    "mode": "discrete_choice",
    "options": [
      { "id": "opt_follow_eric", "category": "move", "label": "跟随 Eric 保持 3 格距离", "target_ref": "player:Eric" },
      { "id": "opt_torch_left", "category": "interact", "label": "在左墙 (117,60,-43) 放置火把", "target_ref": "block:117,60,-43" },
      { "id": "opt_mine_iron", "category": "gather", "label": "采集附近铁矿 (120,59,-40)", "target_ref": "block:120,59,-40" },
      { "id": "opt_hold", "category": "idle", "label": "原地待命并观察", "target_ref": null }
    ],
    "postures": ["normal", "cautious", "sprint", "defensive"],
    "chunk_spec": null
  }
}
```

> 当 `mode == "action_chunk"` 时，`options` 为空，改由 `chunk_spec` 描述动作维度与实时补全前缀：
> ```json
> {
>   "action_schema_id": "gamepad_12d_v1",
>   "horizon": 16,
>   "dt_ms": 50,
>   "rtc_frozen_prefix": [[0.2, 0.0, ...], [0.25, 0.0, ...]]
> }
> ```

#### 2. `CerebellumStepResponse`（远程小脑驱动 → `om-ext-embodied`）

```json
{
  "request_id": "req_01j...",
  "cerebellum_id": "djev-mc-main",
  "directive_rev": 7,
  "step_seq": 412,
  "latency_ms": 62,

  "decision": {
    "mode": "discrete_choice",
    "selected_option_id": "opt_torch_left",
    "posture": "normal",
    "action_chunk": null
  },

  "confidence": {
    "top1_prob": 0.89,
    "normalized_entropy": 0.18,
    "candidate_mass": 0.99,
    "distribution": {
      "opt_torch_left": 0.89,
      "opt_follow_eric": 0.09,
      "opt_mine_iron": 0.01,
      "opt_hold": 0.01
    }
  },

  "escalation": {
    "kind": "none",
    "confidence": 0.97,
    "reason": null
  }
}
```

#### 3. 协议驱动翻译示意（以 `djev_evaluate` 为例）

`djev_evaluate` 驱动将上述通用 `CerebellumStepRequest` 无损映射为 DJev-serve 的 `POST /api/evaluate`：
- `state` = `prefix(directive.intent + constraints + spatial_anchors + escalation_rules)` + `suffix(observation.summary_text + recent_actions + recent_utterances)` + 可选 `images`；
- `questions` 固定打包 3 道并行题（单次前向完成，零 token 生成）：
  - `action`（`type: "choice"`, `criteria` 动态来自 `options[]`）
  - `posture`（`type: "choice"`, `criteria` 来自 `postures[]`）
  - `escalate`（`type: "choice"`, `criteria: { none, goal_done, blocked, notable_discovery, emergency }`）
- 回包天然自带 `probabilities` 与 `candidate_mass`，零成本喂给 `Escalation Gate` 的置信度/熵兜底机制。

### 3.4 小脑注册表配置模型（扩展内持久化 + 隔离凭据）

```toml
# 逻辑模型（通过 om-embodied cerebellum add / embodied.cerebellum.upsert 持久化至扩展数据目录）
# API Key 仅存编号，密文保存在扩展隔离 Vault（0600，HKDF+XChaCha20-Poly1305 或 host ext.vault）
[[cerebellums]]
id = "djev-mc-main"
protocol = "djev_evaluate"
endpoint = "https://djev.example.com/api/evaluate"
auth_secret_ref = "djev_main_key"
supported_modes = ["discrete_choice"]
supports_vision = true
timeout_ms = 500
target_hz = 6.0
fallback_id = "groq-fast-fallback"

[[cerebellums]]
id = "groq-fast-fallback"
protocol = "openai_structured"
endpoint = "https://api.groq.com/openai/v1/chat/completions"
model = "llama-3.3-70b-versatile"
auth_secret_ref = "groq_api_key"
supported_modes = ["structured_command", "discrete_choice"]
supports_vision = false
timeout_ms = 800
target_hz = 2.5

[[cerebellums]]
id = "pi05-arm-remote"
protocol = "vla_action_chunk"
endpoint = "https://gpu-lab.example.com/vla/pi05/predict"
auth_secret_ref = "lab_vla_key"
supported_modes = ["action_chunk"]
supports_vision = true
timeout_ms = 350
target_hz = 10.0
```

---

## 4. 核心设计三：通用本体协议（Body Protocol v0）

### 4.1 设计目标：一份协议通吃游戏与物理机器人

Body Protocol 是 **`om-ext-embodied`（大脑+小脑协调器）与外部任意 Body Adapter（MC Mod / Mineflayer / 泰拉瑞亚 / ROS2 / 桌面机器人）之间的边界协议**，定位类似 MCP 之于工具服务器。

核心设计约束：
1. **反向连接优先（Outbound WS）+ 本地直连兼容**：类似 O-Machine 自身的 Extension Plane，Body Adapter（无论跑在玩家游戏 PC 还是机器人机载电脑上）可主动通过 `WSS` 反向连接 `om-ext-embodied`（带每本体独立 Bearer Token 鉴权），也支持本机 `ws://127.0.0.1` 或 `stdio` 托管子进程启动——无需在玩家电脑或机器人上暴露公网端口。
2. **双信道语义（防延迟倒挂）**：
   - **可靠消息（Control / Tool / Event）**：`handshake`、`invoke_tool`、`stop`、硬 `events`，严格有序不丢包；
   - **最新值覆盖（Latest-Wins Telemetry & Command）**：高频 `observe` 与 `execute` 均携带单调 `seq` 与 `ts_ms`，接收端永远只取最新 `seq`、直接丢弃陈旧帧，且 `execute` 携带 `valid_until_ms`（过期自动失效）。
3. **强制本地安全看门狗（Dead-Man Watchdog）**：`handshake` 声明 `safety_watchdog_ms`（例如游戏 `1500ms`，物理机器人 `200ms`）。若超过该时间未收到协调器心跳或新控制帧，Body 必须本地自动进入安全停机态，**安全环永不依赖云端或扩展进程存活**。
4. **零领域硬编码**：协议中只存在通用概念——`pose / vitals / resources / entities / frames`、`CandidateOption`、`ActionChunk`、`DomainToolSpec`、`BodyEvent`。

### 4.2 七个标准协议原语

| 原语 | 方向 | 语义与关键字段 |
| --- | --- | --- |
| **1. `body.handshake`** | Body → Ext | 声明 `protocol_version: "om-body/0-alpha"`、`body_id`、`display_name`、`kind: game \| robot \| sim \| virtual`、`supported_action_modes`、`action_chunk_schema?`、`cameras[]`、`domain_tools: Vec<CapabilitySpec>`（遵循 JSON Schema + `additionalProperties: false`）、`skills[]`、`safety_watchdog_ms`、`recommended_cerebellum_tags[]`。 |
| **2. `body.observe`** | Ext ⇄ Body（支持按需拉取或 Body 定频推流） | 返回 `seq`、`ts_ms`、`summary_text`（供小脑和 `BeforeInfer` 使用的紧凑文本，<= 1.5 KiB）、`structured_state`（通用 JSON：位置、血量/电量、手持/背包、周边关键对象）、`proprioception`（可选位姿/速度/关节向量）、`active_execution`（当前 S0 正在干什么、已持续多久、是否卡滞）、`frames[]`（仅在 `include_vision=true` 或订阅视觉流时附带，支持二进制帧避免 Base64 开销）。 |
| **3. `body.options`** | Ext → Body（`DiscreteChoice` 模式） | Body 基于当前真实环境动态返回 `seq` + `options: Vec<CandidateOption>`（建议 4–16 项）与可选 `postures[]`。每项 `CandidateOption` 包含 `id`、`category`（如 `move` / `interact` / `gather` / `combat` / `self_care` / `social` / `idle`）、`label`（自然语言描述）、`target_ref?`（稳定实体/坐标锚点）、`interruptible: bool`、`est_duration_ms?`。**物理非法动作在 Body 侧直接过滤，小脑只做合法选择。** |
| **4. `body.execute`** | Ext → Body | 下发本拍小脑决策：`directive_rev`、`seq`、`valid_until_ms`，以及 `payload`:<br />• `Discrete { option_id, posture?, params? }`<br />• `Chunk { chunk_id, dt_ms, steps: Vec<Vec<f32>> }`（或命名键值动作序列）。<br />Body 校验 `seq > last_seq` 且未过期后交给本地 S0 执行器，返回 `accepted \| stale_dropped \| safety_rejected`。 |
| **5. `body.stop`** | Ext → Body | `mode: SoftPause \| EmergencyHold`，`directive_rev`，`reason`。立即清空待执行队列、停止当前动作并保持安全姿态。 |
| **6. `body.invoke_tool`** | Ext → Body | 透传大脑调用的 System-2 精确领域工具：`call_id`、`tool_name`、`args`、`timeout_ms`。执行中支持流式回传 `body.tool_progress`（映射为 O-Machine `CapabilityProgress` 刷新滑动心跳）与 `body.tool_cancel`（联动 `CancelToken`），完成后返回标准 `CapabilityOutput { parts, is_error }`（支持返回图片二进制转 `/v1/blobs`）。 |
| **7. `body.event`** | Body → Ext（异步推送） | 强类型事件：`Emergency { code, severity, summary, frame? }`、`HumanUtterance { speaker, text, channel_hint? }`、`StateAlert { code, summary }`、`HumanTakeover { active, holder? }`、`ExecutionStuck { action_id, elapsed_ms }`。 |

### 4.3 跨本体泛化压力测试：三类完全异构本体如何映射到同一协议

下面用三个截然不同的世界检验 Body Protocol v0 是否真正“零泄露、零特化”：

| 协议元素 | Body #1：Minecraft（Mod / Mineflayer） | Body #2：泰拉瑞亚 / 纯视觉单机游戏 | Body #3：ROS2 移动操作机器人 / 机械臂 |
| --- | --- | --- | --- |
| **`kind` & 动作模式** | `game`；主力 `discrete_choice`（可选并存 `action_chunk`） | `game`；`action_chunk`（200ms 键鼠动作块） | `robot`；导航用 `discrete_choice`（航点/语义动作），灵巧操作用 `action_chunk`（关节/末端增量） |
| **`observe` 感知投影** | 坐标/血量/饥饿/背包摘要/周边方块与实体 + 可选第一人称截图（Mod 模式） | 游戏窗口 RGB 截图 + 可选 OCR/HUD 数值 | 多视角 RGB-D 图像 + SLAM 位姿 + 关节角/夹爪力矩/电量 |
| **`options`（若启用离散模式）** | 动态扫描视野内合法动作：`follow(Eric)`、`place_torch(左墙坐标)`、`mine(铁矿坐标)`、`attack(僵尸ID)`、`eat(面包)` | 不使用（空） | 动态枚举语义导航/操作候选：`goto(厨房)`、`approach(红杯子)`、`yield_to_human`、`hold` |
| **本地 S0 脊髓与安全底线** | 20Hz Pathfinder/Baritone 寻路、游泳防溺水、岩浆脱困、苦力怕硬闪避、1.5s Watchdog | 键鼠平滑回放、切出窗口自动松开全部按键、1s Watchdog | 200–1000Hz 伺服/全身平衡、激光雷达防碰撞联锁、力矩限幅、**200ms Dead-Man Watchdog 自动刹停** |
| **`domain_tools`（大脑精确工具）** | `craft`、`transfer_container`、`give_item`、`build_blueprint`、`ingame_chat`、`scan_area` | `open_menu_macro`、`save_game`（若有） | `dock_charger`、`calibrate_gripper`、`set_map_zone`、`speak_tts` |
| **推荐绑定的远程小脑** | `djev-mc-main`（`djev_evaluate`）或 `groq-fast` | 远程视觉 VLA API（`vla_action_chunk`） | 导航：`djev` / `openai_structured`；抓取：`pi05` / `groot` 远程 VLA（`vla_action_chunk` + RTC） |

> **关键验证结论**：三个横跨“符号沙盒游戏 → 闭源视觉游戏 → 真实物理机器人”的本体，**100% 落在同一套 7 原语协议之内**，没有任何一个字段需要为 Minecraft 开特例。

---

## 5. O-Machine 接入契约、工具面与生态协作

### 5.1 清单与最小权限（对齐 Spec 0015 & Spec 0018）

```toml
schema_version = 1

[extension]
id = "embodied"
version = "0.1.0"
name = "Embodied Dual-Brain Runtime"
description = "Domain-agnostic System-2/System-1 real-time embodiment orchestrator connecting O-Machine Bots with pluggable remote Cerebellum APIs and external Body Adapters (games, simulations, robots)"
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
syscalls = ["storage", "secrets", "bot_control", "timeline_submit"]
```

- 严格遵守最小权限：不需要 `timeline_read`（不偷看用户私有对话）、不需要 `inference`（高频小脑直连独立远程推理端点，慢大脑由内核自己调 `bot_model`）、不需要 `prompt`（不碰全局 `Zone 0` 人格槽位）。
- 若未来需要“静默向 Foreground 追加黑匣子摘要”，再增量开启 `timeline_append`（Spec 0019）。

### 5.2 大脑工具面（极简、正交、全部 `"additionalProperties": false`）

主能力组 `embodied`（`AgentExposure::Bot`，内核命名空间 `ext_embodied__*`）保持极简 **7 个正交工具**：

| 工具 | 作用 | `InterruptPolicy` | 关键参数与语义 |
| --- | --- | --- | --- |
| `list_bodies` | 列出在线/离线 Body、租约归属与当前绑定小脑 | `Cancel` | 只读查询，供 Bot 确认目标 `body_id` |
| `attach` | 为当前 `ctx.bot_id()` 申请独占某个 Body 的控制租约 | `Cancel` | `(body_id, cerebellum_id?)`；已被其他 Bot 占用时返回 `[conflict]` |
| `detach` | 停下小脑并释放当前 Bot 持有的 Body 租约 | `Atomic` | `(body_id)`；内部先执行 `body.stop(SoftPause)` |
| `set_directive` | 下发或原子更新小脑战术指令卡，启动/切换 S1 自主闭环 | `Atomic` | `(body_id, intent, constraints?, spatial_anchors?, escalation_rules?, cerebellum_override?, ttl_secs?)` → 返回 `{ directive_rev, active_cerebellum, mode }` |
| `stop` | 立即停止小脑循环与 Body 运动，保持附身待命 | `Atomic` | `(body_id, emergency?: bool, reason?)` |
| `observe` | 按需拉取深度现场状态或视觉帧（常规态已由 `BeforeInfer` 自动注入） | `Cancel` | `(body_id, include_vision?: bool, cameras?: [string])`；视觉帧上传 `/v1/blobs` 返回 `Part::Blob` |
| `body_tool` *(待定，见第 6 节议题 1)* | 调用目标 Body 声明的 System-2 精确领域工具 | `Cancel` | `(body_id, tool, args)`；执行期间自动挂起 S1 普通输出并保留 S0 危险抢占 |

### 5.3 Control Plane (`embodied.*`) 与伴生 CLI (`om-embodied`)

参照 `om-mcp`、`om-browser` 与 `om-scheduler` 的统一体验，提供完整运维与调试闭环：
- **小脑模型管理**：`embodied.cerebellum.{list, upsert, remove, test}`（`om-embodied cerebellum add / list / test / remove`），密钥只写不读，`list` 仅返回脱敏摘要与健康/延迟统计；
- **Body 管理与绑定**：`embodied.body.{list, bind_cerebellum, issue_token, revoke_token, detach}`（`om-embodied body list / bind / token create`）；
- **实时观测与人工急停**：`embodied.status`、`embodied.session.inspect`（查看当前 `directive_rev`、小脑近 20 拍决策分布与 RTT）、`embodied.session.emergency_stop`（**人类最高优先级 Kill-Switch**）；
- **自定义信号目录（`signal_emit = ["embodied"]`）**：发布 `embodied.body.online`、`embodied.body.offline`、`embodied.session.escalated`、`embodied.session.emergency`，天然可被 `om-ext-scheduler` 与未来 Desktop/Mobile UI 订阅。

### 5.4 与 O-Machine 兄弟扩展的清晰协作边界

- **与 `om-ext-memory`**：零重复。Embodied Bot 的关键协作经历、跨局分工默契由 `om-ext-memory` 正常沉淀与召回。
- **与 `om-ext-realtime`**：零重叠。`om-ext-realtime` 承载玩家语音通话、视频监控与人工遥操作 Floor Control；`om-ext-embodied` 消费其 Floor Control 信号实现自动人机让权，未来也可以把 `realtime` 的语音转写事件注入快慢双通路。
- **与 `om-ext-scheduler`**：Embodied Bot 可以挂起长程等待（例如“等天亮再出发”或“等机器人充满电”），借助 `scheduler` 的 `until_signal` 监听 `embodied.*` 信号按需自唤醒，待命期零 Token 消耗。

---

## 6. 待讨论与拍板的 5 个关键架构议题

在进入正式 Approved Spec 与代码实施之前，以下 5 个接口与架构权衡点值得我们先逐一对齐：

1. **议题 1｜Body 领域精确工具的暴露形态（静态稳定 Schema vs 动态多组注册）**
   - **方案 A（推荐）**：动态把每个已连接 Body 的 `domain_tools` 注册为独立 `CapabilityGroup`（如 `ext_embodied_mc__*`），由内核自动做 `jsonschema` 预校验（Spec 0020）和精准语义报错，且 `BotPolicy` 可以精细授权某个 Bot 只访问特定 Body 的工具；代价是 Body 上下线会触发 `CapabilitiesSync`（仅对挂载了该组的 Bot 刷新一次，不影响 Foreground 缓存）。
   - **方案 B**：只暴露一个统一 `embodied__body_tool(body_id, tool, args)` 入口，工具列表始终不变；代价是失去了内核对 `args` 的编译期 Schema 预校验，必须靠扩展自己在文档里写参数说明并在运行时校验。
2. **议题 2｜Body Protocol 传输层编码（纯 JSON vs 二进制混合帧）**
   - **方案 A（推荐首期）**：WebSocket 控制面用 JSON-RPC 文本帧，视觉图像帧支持 **WebSocket Binary Frame**（16 字节固定头 `[magic, frame_id, camera_idx, ts_ms]` + 裸 JPEG/PNG 字节），避免视觉帧 33% Base64 膨胀与 GC 抖动，同时小体积纯文本 Body（如 Mineflayer）可完全只发 JSON 文本帧。
   - **方案 B**：首期全部纯 JSON + Base64（实现最简单，但未来接多摄像头机器人 10Hz 视觉流时带宽和序列化开销偏高）。
3. **议题 3｜现场人类话语的慢通路归宿（直达 Embodied Bot vs 经由 Foreground Channel）**
   - **方案 A（混合路由，推荐）**：允许每个 Body 在配置里选定话语路由策略：
     - `bot_direct`（游戏内快速战术交流默认）：快通路喂小脑 + 慢通路直发 `bot.talk(priority=High)` 给 Embodied Bot（单跳低延迟，不打断你在 CLI/飞书上的其他事务），仅在 Bot 判断涉及全局主线时自行 `talk("foreground", ...)`；
     - `foreground_channel`（把游戏聊天框/机器人语音当成 O-Machine 正式人类通道）：走 `timeline.submit`，由 Foreground 统一回复并派活。
   - **方案 B**：全部固定走 Foreground Channel（主线绝对统一，但存在“两跳延迟”问题）。
4. **议题 4｜一个 Bot 是否允许同时绑定多个 Body（如未来“多开 MC 分身”或“多机器人编队”）**
   - **方案 A（推荐）**：协议层所有工具均显式携带 `body_id`（天然支持 `1 Bot -> N Bodies`，单 Body 时可省略 `body_id` 自动指向当前唯一绑定），同时保持 **`1 Body -> 最多 1 Bot`** 的独占写锁（避免多大脑撕裂同一身体）。这样既不增加单 Body 复杂度，又不封死未来多机器人编队。
5. **议题 5｜Body #1（Minecraft Adapter）首期技术栈拍板**
   - **路线 5A — Fabric / NeoForge 客户端 Mod（+ Baritone 寻路）**：原生支持高版本与 Mod 服，且能直接吐出真实第一人称视觉帧（吃满 DiffusionGemma 多模态与未来视觉 VLA 能力），适合作为独立外置 Body Adapter 跑在本地游戏机上连回 `om-ext-embodied`；代价是需要编写独立 Java/Kotlin Mod 工程。
   - **路线 5B — Mineflayer（Node.js）或 Rust `azalea` 无头协议客户端**：无需渲染实例、起手验证最快、可直接跑在云端 CPU 上；代价是基本无法兼容 Mod 服、版本跟进滞后、无真实第一人称画面。
