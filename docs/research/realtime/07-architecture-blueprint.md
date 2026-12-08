# 07 — `om-ext-realtime` 系统架构蓝图与核心消息链路（v2 定稿）

> 文档类型：Reference（v2 定稿架构蓝图，已同步采用官方纯 Rust `livekit-api 0.12.1`、5 组 18 个通用 `realtime.*` 接口、LiveKit 原生 Room Metadata 迟到者同步与 `revoke_token_ts` 原子废票；正式契约见 [0022-realtime-extension.md](../../specs/0022-realtime-extension.md) 与 [ADR 0021](../../decisions/0021-realtime-extension-architecture.md)）。

## 1. 全景拓扑：四平面解耦与“信令走内核、媒体走高速”

核心架构铁律：**`oms` 微内核与 `om-ext-realtime` 永远不经手任何音视频字节，永远零 C++/`libwebrtc` 依赖。** `om-ext-realtime` 作为纯 Rust 控制经纪人运行在 `Extension Plane` 上，底层直接复用 LiveKit 官方纯 Rust 服务端 SDK（`livekit-api 0.12.1` + `livekit-protocol 0.11.0`，包裹在厂商中立的 `RealtimeProvider` Trait 之后），统一编排自托管 `livekit-server` 或 LiveKit Cloud，为所有内部扩展与第三方开发者提供完备、通用、开箱即用的实时基础设施契约。

```mermaid
flowchart TB
    subgraph Clients["客户端表面层 (Web / Desktop / Mobile / LiveKit Meet)"]
        UI["Paired Client UI & 第三方 SDK<br/>(官方 LiveKit Client SDK)"]
    end

    subgraph Kernel["O-Machine 权威控制面 (oms — 零音视频字节 · 零核心改动)"]
        GW["Gateway<br/>(Data / Control / Blob / Extension)"]
        SB["SignalBus<br/>(Fact · Auth · Custom · Stream)"]
        ST["StateStore (CAS)<br/>& EventStore / BlobStore"]
        FG["Foreground & Specialist Bots"]
        GW --- SB
        GW --- ST
        GW --- FG
    end

    subgraph Broker["纯 Rust 实时经纪人 (extensions/realtime · om-ext-realtime)"]
        RT["oms-ext-realtime (零 libwebrtc)<br/>官方 livekit-api 0.12.1 (Binary Protobuf + Cloud Failover)<br/>18 个 realtime.* RPC · Floor Control CAS · resource_key 去重<br/>ListRooms 对账器 · TokenRevoked + revoke_token_ts 秒踢"]
        CLI["om-realtime CLI<br/>doctor (时钟偏移体检) · demo (30s 验通) · watch / inspect"]
    end

    subgraph SFU["外部 WebRTC SFU (独立 DMZ / LiveKit Cloud)"]
        LK["LiveKit Server / LiveKit Cloud<br/>UDP 音视频转发 · Simulcast/Dynacast · Playout Delay<br/>Room Metadata (om) · Participant Attributes (om.*)<br/>Dual DataChannel (om.ctrl.reliable / om.rt.lossy) · AgentDispatch"]
    end

    subgraph Ecosystem["内部扩展 & 第三方开发者生态 (全部复用 realtime.*)"]
        VOICE["apps/voice / 开源 livekit-agents"]
        BR["oms-browser (Live View + 人工接管)"]
        DEV["extensions/device (远程桌面 / CUA)"]
        BOT["extensions/robot / omn / 第三方扩展"]
    end

    UI -- "HTTPS Control RPC (realtime.*)" --> GW
    UI -. "WS /v1/signal (realtime.* 生命周期)" .-> SB
    CLI -- "RealtimeControlClient" --> GW
    GW -- "Upcall #5 Control + Upcall #4 Signal(Auth)" --> RT
    RT -- "Syscall: state.cas / signal.emit" --> GW
    RT -- "livekit-api (Binary Protobuf Twirp + rustls)<br/>RoomService & AgentDispatchService" --> LK

    VOICE & BR & DEV & BOT -- "control_call: realtime.*" --> GW
    VOICE -. "event.append 静默记账 · bot.spawn 异步重活" .-> GW
    BR & BOT -. "黑匣子片段 POST /v1/blobs" .-> GW

    UI == "WebRTC 音视频 + Dual DataChannel" ==> LK
    VOICE & BR & DEV & BOT == "WebRTC 音视频 + Dual DataChannel" ==> LK
```

## 2. 核心逻辑与消息时序链路

### 2.1 幂等建房、多窗口防互踢进房与长会话原地续票（避坑：N-05 / R-02 / R-06 / R-09）

```mermaid
sequenceDiagram
    autonumber
    participant Prod as 生产者扩展 / 第三方开发者
    participant OMS as oms Gateway / StateStore / SignalBus
    participant RT as om-ext-realtime (livekit-api 0.12.1)
    participant LK as LiveKit SFU (auto_create: false)
    participant UI as 人类客户端 (设备 source_id, 窗口 A/B)

    Prod->>OMS: control_call realtime.session.open { kind, resource_key: "tab:42", if_exists: "reuse", playout_delay?, agents? }
    OMS->>RT: Upcall Control (Actor::Extension { id })
    Note over RT: CAS 查 ext:realtime:resource:<owner>:tab:42 — 存在则直接复用防并发分裂
    RT->>LK: livekit-api CreateRoom (Binary Protobuf, metadata.om={machine_id,session_id}, timeouts, playout_delay)
    LK-->>RT: proto::Room
    RT->>OMS: state.cas 写入 SessionRecord + resource 索引 + signal.emit("realtime.session.opened")
    RT-->>Prod: JoinOffer { transport: "livekit", url, room, participant_identity: "ext:<id>#<j0>", token(allowed_sources) }

    OMS-->>UI: WS /v1/signal 推送 realtime.session.opened
    UI->>OMS: realtime.session.join { session_id, role: "viewer" }
    RT->>OMS: state.cas 登记 "<source_id>#<j1>" (窗口 A) / "<source_id>#<j2>" (窗口 B)
    RT-->>UI: JoinOffer { participant_identity: "<source_id>#<j1>", token(can_publish=Some(false), can_publish_data=Some(false), attributes: om.*) }
    UI->>LK: WebRTC 进房订阅 (多窗口互不踢断; 自动读取 Room Metadata 中最新状态)

    Note over UI,RT: 休眠 20 分钟后重连 (超过 LiveKit 10m 刷新窗)
    UI->>OMS: realtime.session.refresh_token { session_id, participant_identity: "<source_id>#<j1>" }
    RT-->>UI: 原地重签同一 identity 的短期 JWT (零幽灵 join 记录)
```

### 2.2 互斥人工接管（Floor Control + Room Metadata 迟到者同步，避坑：N-08 / S-07 / B-09 / R-08）

```mermaid
sequenceDiagram
    autonumber
    participant UI as 人类客户端 (窗口 A)
    participant OMS as oms Gateway / SignalBus
    participant RT as om-ext-realtime
    participant LK as LiveKit SFU
    participant Prod as 生产者 (browser / robot / 第三方)

    UI->>OMS: realtime.floor.acquire { session_id, participant_identity, lease_secs: 120 }
    OMS->>RT: Upcall Control (校验 Actor 拥有该 participant_identity)
    RT->>OMS: state.cas: AgentOwned -> HumanOwned (lease_epoch: E -> E+1)
    RT->>LK: UpdateParticipant (全量 ParticipantPermission: can_subscribe=true, can_publish_data=true + attributes)
    RT->>LK: UpdateRoomMetadata (同步写入 om.floor={state:"human_owned", epoch:E+1, holder} 供所有迟到者即时可见)
    RT->>OMS: signal.emit "realtime.floor.changed"
    OMS-->>Prod: 锁定 Bot 写操作, 校验 (sender.identity == holder && payload.lease_epoch == E+1)

    loop 人工接管期间 (定时 floor.renew 续租)
        UI->>LK: om.ctrl.reliable (<=15KiB, CJK Input.insertText / 点击, 带 lease_epoch=E+1)
        UI->>LK: om.rt.lossy (<=1300B, 50Hz 光标/摇杆, 带 seq & ts_ms, 监控 bufferedAmount 丢旧)
        LK->>Prod: 转发数据包 (附带不可伪造 sender.identity)
    end

    UI->>OMS: realtime.floor.release { session_id, lease_epoch: E+1 }
    RT->>OMS: state.cas: HumanOwned -> AgentOwned (lease_epoch: E+2)
    RT->>LK: UpdateParticipant (全量收回 can_publish_data=false) + UpdateRoomMetadata (同步新 epoch)
    RT->>OMS: signal.emit "realtime.floor.changed"
    OMS-->>Prod: 全修饰键复位 -> 刷新全量快照 -> 恢复 Agent 执行
```

### 2.3 无 WebRTC 扩展服务端注入 & 开源 `livekit-agents` 原生派发

```mermaid
sequenceDiagram
    autonumber
    participant Ext as 纯控制面扩展 / 后台 Bot (零 WebRTC 栈)
    participant OMS as oms Gateway
    participant RT as om-ext-realtime
    participant LK as LiveKit SFU
    participant Worker as 开源 livekit-agents Worker (Python / Node / Rust)

    Note over Ext,LK: 能力 1: 无需 WebRTC 客户端，直接往实时房间发 HUD 卡片 / 告警 / 指令
    Ext->>OMS: control_call realtime.session.send_data { session_id, delivery: "reliable", topic: "om.hud.card", payload(<=15KiB), destination_identities? }
    OMS->>RT: Upcall Control
    RT->>LK: RoomClient::send_data (服务端权威下发至房间内目标参与者)

    Note over Ext,Worker: 能力 2: 一行 RPC 派发开源 livekit-agents 进房协诊
    Ext->>OMS: control_call realtime.dispatch.create { session_id, agent_name: "vision-expert", metadata }
    OMS->>RT: Upcall Control
    RT->>LK: AgentDispatchClient::create_dispatch (LiveKit 原生调度 Worker 进房)
    LK-->>Worker: 分配 Job + 传入上下文 metadata -> Worker 以 kind=AGENT 进房
```

### 2.4 设备吊销原子废票秒踢 vs 密钥零中断轮换（避坑：S-09 / R-07）

```mermaid
sequenceDiagram
    autonumber
    participant Admin as 管理员 (om token revoke / rotate)
    participant OMS as oms Gateway (TokenStore + SignalBus)
    participant RT as om-ext-realtime (订阅 SignalTopic::Auth)
    participant LK as LiveKit SFU
    participant Dev as 目标设备客户端

    Admin->>OMS: om token revoke <token_id> (或 token rotate --grace-secs 300)
    OMS->>OMS: finalize_revoked_tokens_sync (毫秒级断开该设备全部 WS 连接)
    OMS->>RT: Signal::TokenRevoked { token_id, source_id, reason, has_other_active_tokens }

    alt reason in (Rotated, Expired) 且 has_other_active_tokens == true
        Note over RT: 零中断平滑轮换: 保留现有实时通话不踢人
    else reason == Revoked 或 has_other_active_tokens == false
        RT->>OMS: state.cas 立刻回收该 source_id 持有的全部 Floor Control 租约 + 同步 Room Metadata
        loop 遍历 source_id 下全部多窗口 join (<source_id>#<join_id>)
            RT->>LK: remove_participant_with_options(room, identity, revoke_token_ts = now_secs + 1)
            Note over LK: LiveKit Cloud 0ms 握手废票; 自托管 OSS 写入 revoked_joins 启用 2s Fast-Guard 自动复踢
        end
        LK-->>Dev: DisconnectReason::PARTICIPANT_REMOVED (客户端终止自动重连)
        RT->>OMS: signal.emit "realtime.participant.evicted"
    end
```

## 3. 核心状态机设计

### 3.1 实时会话生命周期（`SessionStatus`）

```mermaid
stateDiagram-v2
    [*] --> Opening : realtime.session.open
    Opening --> Active : CreateRoom 成功 & StateStore CAS 写入
    Opening --> Closed : CreateRoom 失败 (回滚不留脏状态)

    Active --> Draining : ConfigChanged 切换集群/凭据
    Active --> Closed : realtime.session.close -> DeleteRoom (not_found 幂等成功)
    Active --> Closed : 周期 ListRooms 对账发现 SFU 房间已消失或属主离开 (可选策略)
    Active --> Closed : 超过 session_max_secs 硬顶 -> 强制 DeleteRoom
    Draining --> Closed : 宽限到期或手动关闭 -> 旧 Provider DeleteRoom

    Closed --> [*]
```

### 3.2 互斥控制权状态机（`FloorState`）

```mermaid
stateDiagram-v2
    [*] --> AgentOwned : 浏览器/机器人默认由 Agent 持有
    [*] --> Released : 纯观察/语音/会议室默认无持锁人

    AgentOwned --> HumanOwned : realtime.floor.acquire (CAS, epoch+1, 全量 UpdateParticipant + Room Metadata)
    Released --> HumanOwned : realtime.floor.acquire (CAS, epoch+1)
    Released --> AgentOwned : realtime.floor.acquire (CAS, epoch+1)

    HumanOwned --> HumanOwned : realtime.floor.renew (续期 TTL, epoch 不变)
    HumanOwned --> AgentOwned : realtime.floor.release / TTL 超时 / TokenRevoked 强踢\n(CAS, epoch+1, SFU 全量收回写权 + 更新 Room Metadata)
    HumanOwned --> Released : 无默认 Agent 归属时释放 (CAS, epoch+1)
```

## 4. 完备接口总览（5 组 18 个正交 Control RPC + 4 个 Signal + 双信道契约）

### 4.1 最小权限清单（`extensions/realtime/extension.toml`）

- `upcalls = ["control", "signal"]`（纯基础设施底座，零 LLM 工具注入）
- `control_provide = ["realtime"]`
- `signal_emit = ["realtime"]`
- `syscalls = ["storage"]`（隔离在 `ext:realtime:*`；零 `timeline_read`、零 `bot_control`）
- `[config]`：`reload = "hot"`、`test_action = "realtime.test_config"`，含 `provider`、`server_url`、可选 `api_url`（本机回环 Twirp 地址）、`api_key`、`api_secret (type = "string", secret = true -> ext.vault)` 与超时/对账参数。

### 4.2 5 组 18 个 `realtime.*` Control RPC

| 分组 | Action | 核心职责 |
| :--- | :--- | :--- |
| **① 诊断探活 (2)** | `realtime.status`<br>`realtime.test_config` | 运行快照（配置版本、活跃会话/参与者数、上次对账时间）；连通性验签与**本机↔SFU 时钟偏移检测** |
| **② 会话生命周期 (7)** | `realtime.session.open`<br>`realtime.session.join`<br>`realtime.session.refresh_token`<br>`realtime.session.list`<br>`realtime.session.get`<br>`realtime.session.update`<br>`realtime.session.close` | 显式 `CreateRoom`（`resource_key` CAS 幂等复用、`playout_delay`、`agents`、`close_when_owner_leaves`）；多窗口复合身份最小权限签票（角色预设 + `allowed_sources` + `kind: "agent"` + `attributes`）；长会话原地续票；按条件筛选列房；按需合并 SFU 实时在线轨快照（`include_live: true`）；更新业务元数据并同步 `Room Metadata`；幂等 `DeleteRoom` |
| **③ 房间操控与注入 (3)** | `realtime.session.send_data`<br>`realtime.track.mute`<br>`realtime.participant.kick` | 无 WebRTC 栈的纯控制面扩展/Bot 权威推送 DataPacket（HUD/卡片/指令，≤ 15 KiB / ≤ 1300 B）；不踢人远程静音/关画；按 identity 或 `source_id` 带 `revoke_token_ts` 原子踢房废票 |
| **④ 互斥控制权 (3)** | `realtime.floor.acquire`<br>`realtime.floor.renew`<br>`realtime.floor.release` | CAS 递增 `lease_epoch` + 全量 `UpdateParticipant` + 同步写 `Room Metadata`（迟到者零失明）+ `SignalBus` 广播 |
| **⑤ 开源 Agent 派发 (3)** | `realtime.dispatch.create`<br>`realtime.dispatch.list`<br>`realtime.dispatch.delete` | 直接对接 `livekit-api::AgentDispatchClient`，一行 RPC 调度开源 `livekit-agents` Worker 进房 |

### 4.3 4 个 `SignalBus` 广播与双信道约定

- **自定义 Signal（`signal_emit = ["realtime"]`）**：`realtime.session.opened`、`realtime.session.closed`、`realtime.floor.changed`、`realtime.participant.evicted`（均带 JSON Schema 注册于 `signal.list`）。
- **LiveKit 房间原生元数据约定**：
  - `Room Metadata` 保留顶层 `"om"` 键：`{ schema: 1, machine_id, session_id, kind, resource_key?, floor: { state, epoch, holder?, expires_at_ms? }, app_meta? }`；
  - `Participant Attributes` 保留 `"om.*"` 前缀：`om.source_id`、`om.role`、`om.actor_kind`、`om.session_id`。
- **房间双 DataChannel 约定**（强类型 `ReliableEnvelope` / `LossyEnvelope` 导出于 `om-ext-realtime` `client` feature）：
  - `om.ctrl.reliable`（SCTP 可靠有序，**≤ 15 KiB**）：Floor 通知、CJK `Input.insertText`、交互卡片、实时字幕、软急停；
  - `om.rt.lossy`（`ordered: false, maxRetransmits: 0`，**≤ 1300 B**）：高频遥测、50Hz 光标/摇杆、AR HUD 标注、死人开关心跳（必带 `seq` + `ts_ms`，发送端监控 `bufferedAmount` 丢旧）。

### 4.4 纯 Rust Crate 目录与伴生 CLI（`extensions/realtime/`）

```text
extensions/realtime/
├── extension.toml          # 最小权限声明 + 热更新 [config] (api_secret -> ext.vault)
├── Cargo.toml              # host: livekit-api 0.12.1 (rustls-tls-webpki-roots, 零 libwebrtc); client: 轻量零 livekit-api
└── src/
    ├── lib.rs              # 公共契约导出 (`unsafe_code = "forbid"`)
    ├── contract.rs         # Session / JoinOffer / FloorLease / Envelope / 18 RPC & 4 Signal DTO + JSON Schema
    ├── config.rs           # RealtimeRuntimeConfig 声明式热配置快照与脱敏 Debug
    ├── env.rs              # OMACHINE_REALTIME_* 环境变量唯一归属
    ├── provider/
    │   ├── mod.rs          # 厂商中立 RealtimeProvider async trait
    │   └── livekit.rs      # 基于官方 livekit-api 0.12.1 的 LiveKitProvider (全显式 Grant + ring TLS + not_found 幂等)
    ├── state.rs            # StateStore CAS 会话库、resource_key 唯一索引、source_id 倒排索引与 revoked_joins 墓碑
    ├── floor.rs            # Floor Control CAS 状态机 + 租约过期回收器 + Room Metadata 同步
    ├── reconciler.rs       # 启动 + 周期 ListRooms 对账 + 2s revoked_joins Fast-Guard + session_max_secs 硬顶强关 + 属主离房收敛
    ├── revocation.rs       # SignalTopic::Auth (TokenRevoked) 区分轮换/急踢 + revoke_token_ts 退避重试队列
    ├── handler.rs          # ExtensionHandler 装配 + LiveExtensionConfig 原子热切与旧集群排水
    ├── client.rs           # 轻量类型化 RealtimeControlClient (feature = "client", 零 livekit-api)
    ├── cli/
    │   ├── mod.rs          # om-realtime: doctor (时钟偏移体检) · demo (30s 验通) · watch · inspect · session · floor · kick · mute · dispatch
    │   └── ui.rs           # 终端表格/状态渲染
    └── bin/
        ├── oms_ext_realtime.rs # 守护进程入口 (feature = "host")
        └── om_realtime.rs      # 伴生 CLI 入口 (feature = "client")
```
