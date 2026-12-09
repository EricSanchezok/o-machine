# 06 — Rust WebRTC 生态集成与 O-Machine 微内核衔接避坑清单

> 文档类型：Reference（Rust 工程与 O-Machine 架构衔接避坑档案）。聚焦 `livekit` vs `livekit-api` / `str0m` / `webrtc-rs` 选型与源码级陷阱、纯 Rust 控制经纪人边界、以及 `om-ext-realtime` 与 O-Machine 现有底座（ADR 0011/0012/0017/0018）的精确协同防坑设计。

---

## 一、Rust 生态选型：严禁混淆客户端 `livekit` 与官方纯 Rust 服务端 `livekit-api`

### R-01：误把客户端 `livekit`（绑定 C++ `libwebrtc`）引入经纪人，或误以为服务端也必须手搓轮子

- **调研实测对比（截至 2026 年 crates.io 实测版本）**：

| 技术栈 | 底层本质 | 生产优势 | 典型生产坑点 |
| :--- | :--- | :--- | :--- |
| **`livekit`（客户端媒体 SDK）** | Rust FFI 封装庞大的 C++ `libwebrtc` 静态库 | 官方房间媒体客户端语义完整，适合真需要推拉音视频流的 Rust 边缘节点 | ① 依赖预编译或源码构建 C++ `libwebrtc`，**Alpine/musl + ARM64 交叉编译极痛苦**；② 单二进制膨胀至 **100–200 MB+**；③ 异步闭包/事件监听中极易产生 `Arc<Mutex<T>>` 循环引用，调用 `room.disconnect()` 后 C++ PeerConnection 仍泄漏内存 |
| **`webrtc-rs`** | Go `pion/webrtc` 的 Tokio 异步 Rust 移植 | 纯 Rust、API 贴近浏览器 `PeerConnection` | 依赖树庞大、编译慢；大量内部 `Arc<Mutex<T>>` 在高并发媒体负载下锁争用明显，跨越 `.await` 持锁易死锁 |
| **`str0m`** | 纯 Rust Sans-I/O 确定性状态机 | 零 C++、极轻、内存与延迟极其可控 | 需调用方自写全部 UDP Socket 循环、定时器与房间信令协议，开发门槛高 |
| **手搓 HTTP/ProtoJSON Twirp 客户端** | 基于 `reqwest` + `hmac` 手写 REST/JSON | 依赖极少 | **容易踩 ProtoJSON `int64` 字符串化、`{}` 空体、缺少 LiveKit Cloud 跨区 Failover、缺少新字段同步**，违背“能用成熟开源不重复造轮子”原则 |
| **官方 `livekit-api` (`v0.12.1`) + `livekit-token` (`v0.6.1`) + `livekit-protocol` (`v0.11.0`)（首选！）** | **100% 纯 Rust 服务端 SDK**（Apache-2.0，零 `libwebrtc`、零 OpenSSL，支持 `rustls-tls-webpki-roots`） | ① **原生 Binary Protobuf over Twirp**（根除 ProtoJSON 解析坑）；② 内置 LiveKit Cloud 跨区自动 Failover + 共享 HTTP 连接池；③ 原生 `RemoveParticipantOptions { revoke_token_ts }` 原子废票；④ 原生 `create_room_with_playout_delay`、`SendData`、`MutePublishedTrack`、`UpdateSubscriptions`、`UpdateRoomMetadata`、`AgentDispatchClient`、`EgressClient`/`IngressClient`；⑤ 依赖版本（`reqwest 0.13`、`tokio 1`、`http 1`、`thiserror 2`）与 O-Machine 工作区无缝对齐 | 需提前规避源码中已验证的 4 个上游小坑（见 R-02 至 R-05） |

- **决定性架构结论**：
  - **`extensions/realtime`（`om-ext-realtime`）坚持 100% 纯 Rust、零 `libwebrtc` 依赖，并直接复用官方纯 Rust `livekit-api 0.12.1`（包裹在内部 `RealtimeProvider` Trait 之后）！**
  - 这样既彻底避免了 C++ 交叉编译与 150MB 体积灾难，又 100% 吃满 LiveKit 官方在 Binary Protobuf、跨区 Failover、原子踢房废票、播放延迟调优与 `AgentDispatch` 上的工程优化。
  - 若未来确实需要写 Rust 媒体参与者（如边缘机器人 `omn` 推流插件）：严禁在 Tokio async 线程中执行重算（音频重采样/视频编码/加密必须下沉至独立 OS 线程或 `spawn_blocking`），所有指向 `Room` 的后台任务一律持 `Weak<Room>` 防 `Arc` 循环泄漏，且所有帧队列强制有界丢旧。

---

## 二、官方 `livekit-api 0.12.1` 源码审计发现的 4 个必防上游暗礁

直接审查 `livekit-api 0.12.1` 与 `livekit-token 0.6.1` 源码后，确认以下 4 处细节必须在封装层 `LiveKitProvider` 中硬性兜底：

### R-02：`VideoGrants.can_publish_data` 为 `None` 时默认继承 `can_publish`（隐式越权陷阱）

- **源码证据**：`livekit-token-0.6.1/src/access_token.rs` 中 `can_publish()` 默认 `unwrap_or(true)`，`can_publish_data()` 默认 `unwrap_or_else(|| self.can_publish())`。
- **坑点**：如果签发只读角色（`viewer`）时忘记显式填充 `can_publish: Some(false)` 和 `can_publish_data: Some(false)` 而留了 `None`，LiveKit 会按默认全放行处理，导致只读观众也能发音视频或往 DataChannel 灌指令。
- **规避护栏**：`LiveKitProvider::mint_join_token` 绝不留 `None` 依赖默认值，对每个角色都**全量显式赋值** `can_subscribe: Some(...)`、`can_publish: Some(...)`、`can_publish_data: Some(...)`、`can_update_own_metadata: Some(...)`、`can_publish_sources` 与 `agent` / `kind`。

### R-03：`AccessToken` 默认 `nbf = now` 无负向容差，宿主机时钟偏移易引发 `401`

- **源码证据**：`livekit-token-0.6.1` 的 `AccessToken::with_api_key` 将 `nbf` 固定设为本机当前 Unix 秒，且未暴露 `with_nbf` 负向偏移构造器。虽然 LiveKit Go 服务端对 `nbf` 存在一定时钟容差，但若宿主机比 LiveKit 服务器快出较多秒数（容器/虚拟机 NTP 未同步），依然会触发 `401 token not valid yet`。
- **规避护栏**：
  - 在 `realtime.test_config` 与 `om realtime doctor` 中，主动对比 LiveKit HTTP 响应 `Date` Header 与本机 UTC 时钟，**偏差 `> 5s` 直接输出告警**，把时钟漂移暴露在配置阶段而非线上故障时；
  - 若未来需要强制自定义 `nbf` 回拨，可通过 `livekit-token` 上游 PR 或测试期告警及时发现。

### R-04：`reqwest 0.13` 默认 `aws-lc-rs` 与 `livekit-api` `rustls` `ring` Provider 冲突风险

- **源码证据**：`livekit-api-0.12.1/src/http_client.rs` 明确注释指出 `reqwest 0.13` 默认可能激活 `aws-lc-rs`，而 `livekit-api` 的 `rustls-tls-webpki-roots` 特性显式使用 `rustls::crypto::ring::default_provider()`；若进程内同时编译两个 provider 且未通过预配置客户端注入，TLS 初始化可能失败。
- **规避护栏**：依赖声明精确锁定 `livekit-api = { version = "0.12", default-features = false, features = ["services", "access-token", "webhooks", "rustls-tls-webpki-roots"] }`，并通过 `LiveKitApi::with_api_key_and_client` 注入统一配置的 HTTP 客户端（带紧凑连接/请求超时与清晰的 `ring` TLS 配置），同时保留 `cargo clippy` 与集成测试验证。

### R-05：`mute_published_track` 内部 `unwrap()` 与 `webhooks.rs` 非常量时间哈希/无防重放

- **源码证据**：
  - `livekit-api-0.12.1/src/services/room.rs:410` 在解析 `MuteRoomTrackResponse` 时直接执行 `Ok(resp.track.unwrap())`，若异常或非标服务端返回空 `track` 字段会触发 panic；
  - `livekit-api-0.12.1/src/webhooks.rs:56` 用 `claim_hash[..] != hash[..]`（非常量时间比较），且不检查 `created_at` 新鲜度窗口或 `event.id` 重放去重。
- **规避护栏**：
  - 所有上游调用均受 `ExtensionClient` 的 panic 隔离保护，并对 `mute_published_track` 前置校验非空 `room`/`identity`/`track_sid`；
  - `om-ext-realtime` 默认以 **显式建房 + 周期 `ListRooms` 对账 + `TokenRevoked` 事实推送** 为权威真相源，不强依赖公网 Webhook；若未来可选开启 Webhook 入口，必须在外层补足常量时间比较、时间窗校验与 `event.id` 幂等缓存。
  - 在幂等清理路径（`delete_room`、`remove_participant`）中，显式匹配 `ServiceError::Twirp(ServerError::Twirp(code))` 且 `code.code == ServerErrorCode::NOT_FOUND`，将其视作**已达终态（成功）**。

---

## 三、O-Machine 微内核衔接专属坑点（结合当前 `main` 代码审计）

对照当前仓库已实现的 [crates/proto/src/actor.rs](../../../crates/proto/src/actor.rs)、[crates/proto/src/signal.rs](../../../crates/proto/src/signal.rs)、[ADR 0012](../../decisions/0012-declarative-extension-configuration-and-lifecycle.md)、[ADR 0017](../../decisions/0017-symmetric-extension-authorization-and-external-sidecars.md) 和 [ADR 0018](../../decisions/0018-passive-event-append-and-token-revocation-signals.md)，提前标出 **7 个 O-Machine 专属衔接坑**：

### R-06：多窗口客户端同 `source_id` 触发 LiveKit `DUPLICATE_IDENTITY` 互相踢断

- **现象**：O-Machine 设计上明确支持同一已配对设备（相同 `SourceId`）打开多个窗口/标签页同时订阅 `WS /v1/signal` 与调用 Control RPC；若 `om-ext-realtime` 直接把 `Actor::Control { source_id }`（或 `ext:<id>`）当作 LiveKit `identity`，用户同一台电脑开两个浏览器窗口看监控，第二个窗口会把第一个窗口瞬间踢下线。
- **规避护栏**：
  - 每次 `realtime.session.join` 生成独立 `join_id`，签发 LiveKit 复合身份 **`<owner_source_id>#<join_id>`**；
  - 移动端/桌面端长时间休眠重连时，调用 `realtime.session.refresh_token` 原地续签同一个 `participant_identity`，避免产生冗余幽灵 join 记录；
  - `om-ext-realtime` 持久化维护 `source_id -> active_joins` 索引，支持在 `TokenRevoked { source_id }` 到达时一次性清踢该 `source_id` 下的全部窗口。

### R-07：混淆 `TokenRevocationReason::Rotated` 与紧急 `Revoked`，且踢房漏传 `revoke_token_ts`

- **现象**：
  1. 管理员执行 `om token rotate --grace-secs 300` 做零停机轮换，旧 Token 过期触发 `Signal::TokenRevoked { reason: Expired | Rotated, has_other_active_tokens: true }`；若一刀切踢人会误杀正常通话；
  2. 紧急吊销时如果只调用无参 `remove_participant`，被踢设备若刚在 1 秒前缓存了尚余 119 秒有效期的合法 JWT，仍可能瞬间闪连回房。
- **规避护栏**：严格按 [ADR 0018](../../decisions/0018-passive-event-append-and-token-revocation-signals.md) 语义分流：
  - `reason in (Rotated, Expired) && has_other_active_tokens`：**保留活跃实时连接**；
  - `reason == Revoked` 或 `!has_other_active_tokens`：**毫秒级回收该 `source_id` 持有的全部 Floor Control 租约，并调用 `remove_participant_with_options(room, identity, RemoveParticipantOptions { revoke_token_ts: now_ms })` 原子废票清踢**（网络瞬态错误有限退避重试）。

### R-08：只发 `SignalBus` 不写 LiveKit Room Metadata，导致迟到者（Late-Joiner）与纯第三方参与者失明

- **现象**：Floor Control 切换或房间业务信息更新时，如果只发 `signal.emit("realtime.floor.changed")`，晚 10 秒进房的客户端或未接入 O-Machine `WS /v1/signal` 的开源 Python `livekit-agents` Worker 完全不知道当前持锁人与 `lease_epoch`。
- **规避护栏**：将权威低频状态**双路同步**——`StateStore` CAS 提交后，既发 `SignalBus` 广播，又调用 LiveKit 原生 `update_room_metadata` 写入精简的 `om` 命名空间 JSON（`session_id`、`machine_id`、`kind`、`floor: { state, epoch, holder, expires_at_ms }`、`app_meta`），并在签发 Token / 变更角色时写入 `Participant Attributes`（`om.source_id`、`om.role`、`om.actor_kind`）。绝不在 Room Metadata 中写入高频抖动数据。

### R-09：`om-ext-realtime` 重启崩溃后的 `StateStore` 幽灵会话与并发重复建房

- **现象**：
  1. 手机与电脑同时点击打开同一个浏览器 Tab 42 或机器人监控，无去重保护会建出两个撞车房间；
  2. `oms-ext-realtime` 重启期间有房间在 LiveKit 侧关闭，或生产扩展崩溃离开后房间无人清理。
- **规避护栏**：
  - `realtime.session.open` 支持 `resource_key` + `if_exists: "reuse" | "error"`，通过 `StateStore` CAS 索引 `ext:realtime:resource:<owner>:<resource_key>` 原子防并发分裂；
  - 房间元数据强制打标 `machine_id`，**启动即全量对账 + 周期低频 `ListRooms` 对账**，只清理归属本 `machine_id` 的过期/超 `session_max_secs` 房间（支持可选 `close_when_owner_leaves` 快速收敛），绝不误删共享 LiveKit Cloud 项目下的其他应用房间；
  - 所有 `StateStore` 写操作（尤其是 Floor Control 租约抢占/续约/释放）强制使用 `state.cas` 防止并发双持锁。

### R-10：`ConfigChanged` 热更新 LiveKit 凭据时，误拿新密钥踢旧集群，或明文泄露 `api_secret`

- **现象**：用户热切换 LiveKit Cloud 账号或自托管地址后，旧集群残留会话无法关闭或疯狂报 `401`；或者将 `api_secret` 定义为普通字符串导致终端/UI 明文回显。
- **规避护栏**：
  - `extension.toml` 中 `api_secret` 严格声明为 **`type = "secret"`**（自动存入 `oms` 隔离 AEAD `ext.vault`）；
  - `LiveExtensionConfig` 热更新原子替换带 `config_revision` 的 `Arc<dyn RealtimeProvider>`；旧集群活跃会话标记 `Draining` 并保留旧客户端句柄完成优雅关房清理，绝不拿新凭据调旧集群。

### R-11：跨扩展 `control_call` 级联超时阻塞与 `CancelToken` 穿透

- **现象**：远端 SFU 偶发不通时若未设紧凑超时或未响应上游取消，会一路拖垮调用方扩展或 Bot 步骤。
- **规避护栏**：`LiveKitApi::with_request_timeout` 设为紧凑超时（默认 `8s`），所有 provider 异步调用通过 `tokio::select!` 绑定 `ctx.cancel()` 取消令牌；绝不形成 `realtime <-> browser` 环形同步 `control_call`（通知下游统一走异步 `signal.emit`）。

### R-12：原生语音 `event.append` 的 Turn 锁等待与重入死锁边界

- **现象**：在同步 `Foreground` 工具或 `BeforeInfer` Hook 内调用 `event.append("foreground", ...)` 会触发内核防重入拒绝；在语音主循环中同步等待 `foreground_tape_lock` 会造成音频卡顿。
- **规避护栏**：遵循 [ADR 0018](../../decisions/0018-passive-event-append-and-token-revocation-signals.md) 契约，所有实时消费者必须将 `event.append` 放入独立异步后台队列并携带幂等键；逐句写 `Timeline::Channel`，停顿/挂断后异步将精炼事实摘要写 `Timeline::Foreground`。
