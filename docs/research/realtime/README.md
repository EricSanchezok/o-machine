# Realtime 扩展（`om-ext-realtime`）外部生态深度避坑调研总览

> 文档类型：Reference（设计前置调研档案，供后续编写 `om-ext-realtime` Spec / ADR 与下游实时消费者集成时直接查验，不构成最终产品契约）。
> 调研基线：O-Machine `main` 分支（已完成 [ADR 0017](../../decisions/0017-symmetric-extension-authorization-and-external-sidecars.md) 对称最小权限扩展授权与 [ADR 0018](../../decisions/0018-passive-event-append-and-token-revocation-signals.md) 静默磁带写入 `event.append` + `Signal::TokenRevoked` 认证事实广播）。

## 1. 调研范围与核心定位

O-Machine 现有四大通信面的职责边界如下：

- **Data Plane（`WS /v1/data`）**：人类 ↔ `Foreground` 的离散对话事实与思维流（TCP/WS）。
- **Control Plane（HTTP + `WS /v1/signal`）**：轻量 RPC、状态管理与低频事件总线（`Signal::Custom` 单条 ≤ 64 KiB、限流保护）。
- **Static Blob Plane（`/v1/blobs`）**：静态、不可丢、内容寻址的多模态大对象与产物存储。
- **Realtime Highway（待设计 `om-ext-realtime` + 外部可替换 WebRTC SFU）**：面向**低延迟、高帧率、可丢旧保新、多方同房**的瞬态连续流高速公路，统一承载四大下游场景：
  1. 全双工语音 / 视听对话（`apps/voice`，对接 OpenAI Realtime / Gemini Live 或级联 STT-LLM-TTS）；
  2. 云端浏览器 Live View 与人工接管（`extensions/browser` Phase 2）；
  3. 远程桌面与 CUA 实时观战 / 接管（`extensions/device`）；
  4. 物理机器人 / IoT 多摄像头监控、高频遥测、遥操作与感官黑匣子回写（`extensions/robot` / `omn`）。

本目录汇总了截至 2026 年业内在 **LiveKit / WebRTC 自托管、安全漏洞、实时语音多模态模型、浏览器接管、机器人多摄遥操作、以及 Rust 集成** 六大维度的真实生产故障与暗礁（共 **56 项核心坑点**），并逐条映射到 O-Machine 现有的微内核底座。

## 2. 目录索引

| 文档 | 覆盖领域 | 核心关注点 |
| :--- | :--- | :--- |
| [01-infrastructure-sfu-and-networking.md](01-infrastructure-sfu-and-networking.md) | SFU 基础设施、网络穿透与运维 | Docker `network_mode: host`、1:1 NAT 黑屏、单口 UDP `7882` SoftIRQ 瓶颈 vs 端口段 RSS、Caddy L4 SNI 与 443 冲突、单节点无 Redis 边界、僵尸房间与 Webhook 不可靠、JWT 续签与 `UpdateParticipant` 全量覆盖、MoQ/WebTransport 演进评估 |
| [02-security-and-multi-tenant-vulnerabilities.md](02-security-and-multi-tenant-vulnerabilities.md) | 安全漏洞与多租户滥用防护 | TURN SSRF 漏洞链（`CVE-2020-26262`、`CVE-2026-27624`、`CVE-2026-73212`）攻击 `169.254.169.254` / `oms:8080`、UDP 反射放大、URL `?access_token=` 日志泄露、Webhook 原始字节验签与重放攻击、DataChannel / SCTP 分片内存耗尽 DoS、E2EE 与 AI Agent/Egress/`sender_identity` 归属冲突、`RemoveParticipant` 重连绕过 |
| [03-voice-and-realtime-ai-models.md](03-voice-and-realtime-ai-models.md) | 全双工语音、Realtime 大模型与客户端音频 | OpenAI Realtime（`audio_end_ms=0` 报错、上下文滚雪球计费、`expires_in` 误解、VAD 误打断）、Gemini Live（10 分钟 `GoAway`、2 分钟音视频硬顶、`1011` 静默断网恢复）、LiveKit Agents / Pipecat（进程泄漏 OOM、冷启动、GIL 阻塞 VAD、云端 Turn Detector 超时）、工具调用死寂与 `epoch_id` 竞态、iOS Safari / 蓝牙 / Tauri 音频路由坑 |
| [04-browser-live-view-and-cua.md](04-browser-live-view-and-cua.md) | 云浏览器 Live View、人工接管与 CUA | CDP `Page.startScreencast`（`screencastFrameAck` 背压死锁、软件光栅化 CPU 爆炸、HiDPI/DPR 坐标错位、首帧竞态）、CJK/IME 候选框与组合事件丢失、幽灵修饰键（Sticky Keys）、异步剪贴板权限与回环、反爬行为指纹暴露、人机 Floor Control 竞态与 DOM 失步、Browserbase vs Selkies/Neko 取舍 |
| [05-robotics-multicam-and-teleop.md](05-robotics-multicam-and-teleop.md) | 机器人多摄像头、遥操作与感官黑匣子 | Jetson `NVENC` 硬编饱和与零拷贝内存瓶颈、H.264 B-frame 卡死与 `profile-level-id` 协商失败、多摄 Simulcast 乘数爆炸、Wi-Fi/5G 下 GCC 拥塞崩溃、16-bit 深度图有损量化伪影、多摄硬件时钟漂移、SCTP 队头阻塞与 `bufferedAmount` 积压延迟倒挂、4G/5G 切换 ICE 黑屏与独立死人开关、环形缓冲黑匣子 IDR/GOP 与音画对齐 |
| [06-rust-integration-and-omachine-seams.md](06-rust-integration-and-omachine-seams.md) | Rust 生态集成与 O-Machine 底座衔接 | 客户端 `livekit`（`libwebrtc`）vs 官方纯 Rust 服务端 **`livekit-api 0.12.1`**（零 `libwebrtc`/OpenSSL、Binary Protobuf、Cloud Failover、`revoke_token_ts`）及 4 项上游源码暗礁；多窗口 `DUPLICATE_IDENTITY` 互踢、`TokenRevoked` 轮换/急踢分流、`Room Metadata` 迟到者同步、`resource_key` 幂等与崩溃对账 |
| [07-architecture-blueprint.md](07-architecture-blueprint.md) | `om-ext-realtime` 架构蓝图与消息链路（v2 定稿） | 全景四平面拓扑、官方 `livekit-api` 底座、5 组 18 个 `realtime.*` RPC、Room Metadata/Attributes 同步、`send_data` 注入与 `AgentDispatch`、四大核心时序图、状态机与 `om-realtime {doctor, demo, watch}` 运维闭环 |

## 3. 全景高危风险热力图（Top 12 必须前置规避的 P0 坑）

| 优先级 | 编号 | 坑点摘要 | 触发后果 | 归属文档 | 对应 O-Machine 护栏 |
| :---: | :---: | :--- | :--- | :--- | :--- |
| **P0** | S-01 | **自托管 TURN SSRF 绕过内网隔离**（含 IPv4-mapped IPv6 `CVE-2026-27624` 与 RFC 6062 `CVE-2026-73212`） | 持有合法房间 Token 的攻击者借 TURN 穿透到 `169.254.169.254` 或内网 `oms:8080` | [02](02-security-and-multi-tenant-vulnerabilities.md) | LiveKit/TURN 独立 DMZ 网段 + 宿主机/VPC 出向封禁私有段与元数据 IP + 禁用非必要 TCP relay + 默认推荐 LiveKit Cloud 零运维选项 |
| **P0** | N-01 / N-02 | **Docker Bridge 映射大段 UDP 端口 + 1:1 NAT 黑屏 + 单口 `7882` SoftIRQ 瓶颈** | userland proxy 打爆 CPU、ICE 吐私网 IP 导致公网 100% 黑屏，或并发上升时单核软中断打满丢包 | [01](01-infrastructure-sfu-and-networking.md) | `deploy/docker-compose.livekit.yml` 强制 `network_mode: host` + 显式 `use_external_ip`/`node_ip` + 生产推荐端口段 RSS + 调优 `net.core.rmem_max` |
| **P0** | R-01 | **`om-ext-realtime` 误绑客户端 `livekit`（`libwebrtc` C++）或手搓弱版 Twirp** | 交叉编译崩溃、体积膨胀 150MB+、Arc 泄漏，或手搓丢掉 Binary Protobuf/Cloud Failover/`revoke_token_ts` | [06](06-rust-integration-and-omachine-seams.md) | `om-ext-realtime` 坚持 **100% 纯 Rust 零 `libwebrtc`**，直接基于官方 `livekit-api 0.12.1`（`rustls-tls-webpki-roots`）封装在 `RealtimeProvider` 之后 |
| **P0** | S-04 / R-06 | **LiveKit `identity = source_id` 导致同设备多窗口互相踢下线（`DUPLICATE_IDENTITY`）** | 用户同一台电脑开两个浏览器/监控标签页，新页瞬间把旧页踢断 | [02](02-security-and-multi-tenant-vulnerabilities.md) / [06](06-rust-integration-and-omachine-seams.md) | 每次 Join 生成唯一 `participant_identity = "<source_id>#<join_id>"`，长会话经 `refresh_token` 原地续票，`om-ext-realtime` 维护 `source_id -> active_joins` 索引 |
| **P0** | N-05 | **信任客户端自动建房 + 只信 Webhook 维护房间状态** | 房间退化为默认永不回收配置；`SIGTERM`/超时丢 Webhook 或乱序造成永久僵尸房与状态破坏 | [01](01-infrastructure-sfu-and-networking.md) | LiveKit 配 `room.auto_create: false`；`om-ext-realtime` 显式 `CreateRoom` + `resource_key` CAS 去重 + 定期 `ListRooms` 对账；Bot 必须设 `kind = "agent"` + `agent = true` |
| **P0** | N-07 / N-08 / S-09 / R-07 | **JWT 仅在建连时校验 + `UpdateParticipant` 全量覆写 + 踢房漏废票与密钥轮换竞态** | 撤销接管权或吊销设备后旧连接/缓存 JWT 仍存活、改单字段清零其余权限，或轮换密钥误杀正常通话 | [01](01-infrastructure-sfu-and-networking.md) / [02](02-security-and-multi-tenant-vulnerabilities.md) / [06](06-rust-integration-and-omachine-seams.md) | 订阅 `SignalTopic::Auth`（[ADR 0018](../../decisions/0018-passive-event-append-and-token-revocation-signals.md)），区分 `Rotated` 与 `Revoked`；全量传入 `ParticipantPermission`；踢人必带 `revoke_token_ts = now_ms` 原子废票 |
| **P0** | V-02 / V-03 / V-04 | **Realtime 模型硬时长上限（Gemini 10m / 音视频 2m；OpenAI 30–60m）与上下文滚雪球计费** | 长时间通话无征兆断连（`1011`/`1006`）或 10 分钟后单轮 token 费暴涨 | [03](03-voice-and-realtime-ai-models.md) | Realtime 模型定位为**无状态可热重建感官壳**，监控 `GoAway` + 应用侧硬超时 + 强制开启上下文压缩；长期状态沉淀在 O-Machine `EventStore` + `StaticSlot` + `om-ext-memory` |
| **P0** | V-01 / V-06 | **Barge-in 打断账本漂移（`audio_end_ms = 0` 报错）与工具调用 `epoch_id` 竞态** | 报错断流、AI 误以为说完了未播文本，或被中断的慢工具返回后突兀播报过期内容/产生脏写入 | [03](03-voice-and-realtime-ai-models.md) | 严格校验 `0 < audio_end_ms <= played_ms`；对话轮次引入单调 `epoch_id`；慢工具卸载给异步 `bot.spawn`/`bot.talk`；实际已播截断文本经 `event.append` 落盘 |
| **P0** | B-09 / R-08 | **人机并发输入竞争（Floor Control Race）与迟到者（Late-Joiner）状态失明** | AI 与人同时灌输入触发反爬风控，或晚进房/纯第三方参与者拿不到当前锁状态与 `lease_epoch` | [04](04-browser-live-view-and-cua.md) / [06](06-rust-integration-and-omachine-seams.md) | `om-ext-realtime` 原生内建 **Floor Control 租约机**，切换时 CAS 递增 `lease_epoch` + 全量 `UpdateParticipant` + **同步写 LiveKit `Room Metadata`（`om`）** 与 `SignalBus` |
| **P0** | T-06 / T-07 | **机器人遥操作走默认可靠有序 DataChannel（SCTP HoL）+ 无 `bufferedAmount` 丢旧 + 拿 WebRTC 断连当急停** | 4G/5G 单包丢失卡死控制流，恢复后过期速度指令砸向机器人，或 2–5 秒断连检测延迟导致撞毁 | [05](05-robotics-multicam-and-teleop.md) | 协议层强制拆分 `om.ctrl.reliable`（≤ 15 KiB）与 `om.rt.lossy`（≤ 1300 B、`ordered: false, maxRetransmits: 0`）两类信道，带单调 `seq` + 时间戳；发送端监控 `bufferedAmount` 丢旧，机器人端 150–200ms 独立死人开关停机 |
| **P0** | R-02 / R-03 / R-04 | **`livekit-api` 上游隐式默认 Grant、`nbf` 时钟漂移与 `rustls` Provider 冲突** | 留 `None` 导致只读观众拿到写权、跨机时钟漂移触发 `401` 或 TLS 初始化崩溃 | [06](06-rust-integration-and-omachine-seams.md) | 所有角色全量显式赋值 `VideoGrants`（绝不留 `None`）；`test_config`/`doctor` 主动检测并告警 `>5s` 时钟偏移；显式锁定 `rustls` `ring` provider |
| **P0** | S-06 | **WebRTC DataChannel 洪水 / 分片重组内存耗尽与无界异步队列 OOM** | 单个异常或恶意参与者发送未闭合大分片或高频消息，打爆 SFU 或 Agent 内存 | [02](02-security-and-multi-tenant-vulnerabilities.md) | 严守 15 KiB（reliable）/ 1300 B（lossy）载荷上限，`viewer` 禁用 `canPublishData`，所有消费端强制有界 Channel + 丢旧保新 + 限速；大二进制统一走 `/v1/blobs` 或 LiveKit Data Tracks |

## 4. O-Machine 既有内核底座核验结论

核对当前 `main` 分支代码后，确认 **`om-ext-realtime` 本体无需再修改 `crates/proto` 或 `crates/kernel` 任何一行代码**，可直接复用以下已落地底座：

1. **对称最小权限扩展模型（[ADR 0017](../../decisions/0017-symmetric-extension-authorization-and-external-sidecars.md)）**：本机托管进程、`oms-browser` / `oms-workspace` Docker Sidecar、以及未来 `apps/voice` 与机器人 `omn` 节点统一走 `TokenPolicy::extension(ExtensionPermissions)`，可直接声明 `control_call = ["realtime.*"]`、`signal_emit` 与精确 `syscalls`。
2. **认证撤销实时事实通道（[ADR 0018](../../decisions/0018-passive-event-append-and-token-revocation-signals.md)）**：`SignalTopic::Auth` 仅需 `UpcallKind::Signal`（零转录隐私泄露），携带 `Signal::TokenRevoked { token_id, source_id, reason, has_other_active_tokens }`，使 `om-ext-realtime` 既能在紧急 `Revoked` 时毫秒级强踢 SFU 参与者并收回 Floor Control，又能在平滑 `Rotated` 时零断流。
3. **静默磁带持久化原语（[ADR 0018](../../decisions/0018-passive-event-append-and-token-revocation-signals.md)）**：`event.append`（配 Turn 边界 `foreground_tape_lock` 与 `Signal::EventAppended { standalone: true }`）使原生全双工语音桥或人工接管实录能安全写入 `Timeline::Channel` 与 `Timeline::Foreground`，既触发 `om-ext-memory` 抽取又不重复唤醒 `Foreground` 推理。
4. **声明式热更新配置与加密金库（[ADR 0012](../../decisions/0012-declarative-extension-configuration-and-lifecycle.md)）**：`[config]` + `[[config.fields]]` + `ext.vault` + `ConfigChanged` 天然承载 LiveKit `url` / `api_key` / `api_secret` 与自托管/LiveKit Cloud 双模切换。
5. **跨扩展 Control RPC 与三通道 SignalBus（[ADR 0011](../../decisions/0011-unified-signal-bus-and-inter-extension-pubsub.md)）**：`control_provide = ["realtime"]` 自动获得不可伪造的 `Actor` 身份；`signal_emit = ["realtime"]` 负责广播低频房间/控制权生命周期大事（绝不承载高频媒体帧或摇杆流）。

## 5. 进入 `om-ext-realtime` 设计阶段的直接前置输入

在后续起草 `om-ext-realtime` Spec 与 ADR 时，建议将本目录中的结论转化为六条硬性设计约束：

1. **纯 Rust 零 WebRTC 经纪人**：`extensions/realtime`（`om-ext-realtime`）零 `libwebrtc` 依赖，面向 Provider Trait 抽象（首发 `LiveKitProvider`，未来可无痛扩展 Cloudflare Realtime 或 MoQ Relay）。
2. **房间与权限强一致性状态机**：显式 `CreateRoom` + `room.auto_create: false` + 周期 `ListRooms` 对账 + 复合参与者身份 `<source_id>#<join_id>` + `SignalTopic::Auth` 联动强踢。
3. **一等公民 Floor Control 租约**：内置 `AgentOwned` / `HumanOwned` / `Released` 互斥租约与 TTL 续约/超时回退，配合 `UpdateParticipant` 全量权限更新。
4. **双通道数据契约标准化**：在房间会话元数据与协议文档中固化 `reliable`（控制/字幕/Floor/卡片，≤ 15 KiB）与 `lossy`（高频遥测/遥操作，≤ 1300 B、带单调 `seq` + 毫秒时间戳）标准 Topic 约定，以及轨道角色/优先级元数据规范。
5. **默认安全的部署模板**：`deploy/docker-compose.livekit.yml` 强制 `network_mode: host`、内核 UDP 缓冲建议、TURN 内网禁行规则与 Caddy L4 分流指引，同时在 `extension.toml` 中将 LiveKit Cloud 与自托管设为完全同构配置。
6. **瞬态高速 vs 确定性磁带严守边界**：实时音视频与高频遥测留在 SFU；长耗时工具下放异步 `Bot`；已播截断对话经 `event.append` 写回；感官黑匣子仅在触发时将 IDR 对齐的封装片段写入 `/v1/blobs` 并锚定到 `EventStore`。
