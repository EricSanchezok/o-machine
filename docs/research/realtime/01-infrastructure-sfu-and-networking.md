# 01 — WebRTC SFU 基础设施、网络穿透与运维踩坑清单

> 文档类型：Reference（基础设施与传输层避坑档案）。聚焦 LiveKit 自托管与云端部署、Docker 网络、NAT/TURN、Caddy 反向代理、单口复用 vs 端口段、Redis 边界、房间生命周期、JWT/API 语义，以及 WebTransport / MoQ 长期演进对比。

---

## 一、Docker 网络、1:1 NAT 与黑屏无声坑

### N-01：Docker Bridge 映射大段 UDP 端口打爆 CPU，或云主机 1:1 NAT 吐私网 IP 导致全员黑屏

- **现象**：信令 WebSocket（`wss://`）200 连接成功，客户端进房无报错，但音视频 100% 黑屏无声，浏览器报 `IceConnectionState: failed`；或者在并发上升时容器宿主机 CPU 飙升、UDP 严重丢包。
- **根因**：
  1. 在 Docker 默认 bridge 网络下配置 `-p 50000-60000:50000-60000/udp` 会触发 `docker-proxy`（userland proxy）为每个端口创建大量转发映射与 iptables/NAT 状态条目，在高频 RTP UDP 包下产生巨大内存与 CPU 开销。
  2. 云主机（AWS EC2 / 阿里云 ECS / GCP）宿主机网卡只有私网 IP（`10.x` / `172.x`），经过云厂商 1:1 NAT 映射公网 IP。若 `livekit.yaml` 未开启 `rtc.use_external_ip: true` 或未显式设置 `node_ip`，LiveKit 在 ICE Candidate 中会返回容器 IP（`172.17.x.x`）或私网 IP，公网客户端发往私网 IP 的媒体包全部丢弃。
- **规避护栏**：
  - Linux 生产环境自托管 LiveKit **强制使用 `network_mode: host`**，彻底绕过 Docker NAT 与 userland proxy。
  - 在 `livekit.yaml` 中显式配置 `rtc.use_external_ip: true`（或在固定公网 EIP 场景下显式声明 `rtc.node_ip`），并验证云安全组放行对应端口。
  - 在 `deploy/` 模板中提供一键连通性自检指引（如 LiveKit Connection Test），验证 UDP/TCP/TURN 三路候选均可达。

### N-02：单端口 UDP 复用（`rtc.udp_port: 7882`）的 Linux SoftIRQ 单核锁竞争陷阱

- **现象**：仅开放单口 `7882/UDP` 在 1v1 语音或开发测试期表现良好，但一旦进入多摄像头机器人监控、多人观战或高码率视频并发，即使宿主机多核空闲，网络吞吐仍卡死、频繁出现丢包与花屏（PLI 风暴）。
- **根因**：
  1. `rtc.udp_port` 将所有参与者的 RTP/RTCP/STUN 流量汇聚到**同一个 UDP Socket 文件描述符**。Linux 内核无法利用硬件网卡的 RSS（Receive Side Scaling）将不同四元组流量自然哈希分散到多个 CPU 核心的软中断队列，导致单个核心的 `siSoftIRQ` 饱和与 socket 锁争用。
  2. 底层 Pion WebRTC 栈必须在用户态对每个进站包逐一解复用（demux）并查表路由到对应 `PeerConnection`，额外消耗每包 CPU。
- **规避护栏**：
  - **分级推荐策略**：
    - 个人单机轻量测试/严苛防火墙环境：可用 `rtc.udp_port`（或小端口段如 `7882-7892` 恢复部分多核分流能力）。
    - 生产多路视频 / 多摄像头 / 团队共享环境：**放弃单口复用**，改用 `rtc.port_range_start: 50000` + `rtc.port_range_end: 60000` 释放内核 RSS 多核扩展能力。
  - 同步调优 Linux 宿主机内核 UDP 缓冲，防止突发视频关键帧打穿默认 212 KiB 接收队列：
    ```ini
    net.core.rmem_max = 16777216
    net.core.wmem_max = 16777216
    net.core.rmem_default = 262144
    net.core.wmem_default = 262144
    net.core.netdev_max_backlog = 16384
    net.core.default_qdisc = fq
    ```
  - 宿主机文件描述符上限调高至 `ulimit -n 65535`。

---

## 二、443 端口冲突、Caddy 反向代理与企业网穿透坑

### N-03：普通 L7 Caddy 无法代理 TURN-over-TLS（443），强行共享端口必挂

- **现象**：咖啡馆、酒店或企业内网封锁全部 UDP 及非 80/443 端口时，客户端回退至 `turns://turn.example.com:443`。若直接把 `turn.example.com` 配进 O-Machine 现有的标准 L7 [deploy/Caddyfile](../../../deploy/Caddyfile)，客户端 TLS 握手后立即断开。
- **根因**：TURN-over-TLS 虽然外层是标准 TLS，但内层承载的是 **STUN/TURN 二进制报文而非 HTTP/1.1 或 HTTP/2**。标准 L7 HTTP 反向代理在终结 TLS 后会尝试按 HTTP 协议解析载荷，直接报错切断。
- **规避护栏**：
  - 方案 A（推荐极简）：域名拆分为 `lk.example.com`（走标准 Caddy 443 反代到 `127.0.0.1:7880`）+ `turn.example.com`（LiveKit 内置 TURN 直接监听 `3478/UDP+TCP` 与 `5349/TLS`）；对企业防火墙严格场景，由独立 IP 或 **LiveKit Cloud** 提供 443 TURN/TLS。
  - 方案 B（单 IP 复用 443）：使用集成 `caddy-l4` 模块的自定义 Caddy，在 Layer 4 按 TLS **SNI** 分流——`turn.example.com` 终结 TLS 后转发原始流至 LiveKit `turn.tls_port: 5349`（LiveKit 侧必须设 `turn.external_tls: true`），`lk.example.com` 与 `om.example.com` 转发给 L7 HTTP/WS。
  - **关键设计原则**：`om-ext-realtime` 对接层只认标准三元组（`url` / `api_key` / `api_secret`），让自托管单机与 **LiveKit Cloud** 对上层 100% 同构；个人用户在复杂 NAT/企业网环境下可零代码切到 LiveKit Cloud 规避运维泥潭。

### N-04：内置 TURN 域名反射与回环失败（Hairpinning）

- **现象**：公网手机能连，但和服务器在同一内网或通过特定移动热点测试时报 `failed to get external ip` 或 TURN 分配拒绝。
- **根因**：`turn.domain` 指向公网 IP 时，部分路由器不支持 NAT Hairpinning（内网访问公网 IP 再折回内网），或 `turn.enabled: true` 但未同步配置合法公开可解析域名及证书/外部 TLS 标志。
- **规避护栏**：显式配置 `turn.domain`、`turn.udp_port`、`turn.tls_port` 及 `turn.external_tls`；同时打开 `rtc.tcp_port: 7881` 作为 ICE-TCP 兜底通道（许多网络禁 UDP 但允许高位 TCP）。

---

## 三、房间生命周期、僵尸房间、Webhook 与 Redis 坑

### N-05：依赖客户端自动建房 + 只信 Webhook 维护状态导致永久僵尸房与状态错乱

- **现象**：
  1. `om-ext-realtime` 状态表里大量房间长期显示 `Active`，但实际上已空无一人，或反之 SFU 里还挂着空耗带宽/计费的房间。
  2. 移动网络闪断重连瞬间，后台把刚重连成功的用户会话误删。
- **根因**：
  1. **客户端懒建房陷阱**：LiveKit 默认 `room.auto_create: true`。若允许客户端直接凭 Token 进房建房，房间会退化为服务端全局默认配置，绕过你为不同业务设定的 `empty_timeout` / `departure_timeout` / `max_participants`。
  2. **自定义 Worker 阻断回收**：LiveKit 只有 `kind: AGENT`（及 Recorder）的参与者不计入房间保活；如果自研扩展或 Bot 拿普通 `STANDARD` Token 进房后卡死未退，`departure_timeout` 永远不会倒计时，形成永久僵尸房。
  3. **Webhook 天生不可靠且可能乱序**：
     - LiveKit 滚动升级或收到 `SIGTERM` 停机时，内存队列里未发出的 `room_finished` Webhook 历史上存在丢失风险；
     - 接收端若未识别 `Content-Type: application/webhook+json` 会直接返回 `415 Unsupported Media Type`；
     - 若接收端同步做重逻辑导致超时，LiveKit 重试机制会产生重复或乱序事件——典型故障是用户闪断重连时，`participant_disconnected` 晚于新连接的 `participant_joined` 到达，错误清空在线状态。
- **规避护栏**：
  - 自托管 `livekit.yaml` 强制设 **`room.auto_create: false`**，客户端 Token 绝不授予 `roomCreate`，全部房间必须由 `om-ext-realtime` 经 `RoomService.CreateRoom` 显式创建并注入紧凑超时（例如 `empty_timeout: 60`、`departure_timeout: 15`）。
  - 后台自动化参与者（语音桥、AI 观察者、浏览器推流器）在签发 Token 时必须明确区分人类参与者与 `agent` / 托管角色，并配合 `om-ext-realtime` 的租约心跳回收机制。
  - **绝不把 Webhook 当唯一真相源**：`om-ext-realtime` 以内部周期对账器（定期调用 `RoomService.ListRooms` / `ListParticipants` 对比 `StateStore` 会话表，超时强制 `DeleteRoom`）作为最终一致性兜底；即便未来可选接入 Webhook，也必须异步入队秒回 `200 OK` 并按 `event.id` + `participant.sid` 幂等防乱序。

### N-06：单节点误配 Redis 反而放大 CPU 抖动，且单房间无法跨节点水平拆分

- **现象**：单台 VPS 顺手把 Redis 也配进 `livekit.yaml`，高并发重连时房间 API 延迟飙升甚至级联超时；或者以为加多台 LiveKit 就能把同一个 500 人大房间拆到多台机器。
- **根因**：
  1. 单节点纯 SFU 模式下 LiveKit **完全不需要 Redis**（全内存运行极快）；一旦配置 `redis:`，所有进出房、发轨、ICE 重连都会频繁同步走单线程 Redis（`HSET`/`PUBLISH`），若 Redis 开启了 RDB/AOF 磁盘落盘（默认 `save`）且与 LiveKit 同机竞争 CPU/IO，会在网络抖动引发 ICE 重连风暴时形成正反馈雪崩。
  2. LiveKit 的多节点集群通过 Redis 路由“不同房间到不同节点”，但**单个房间必须完整落在单台节点内**，其 CPU 开销随发布者 $N \times$ 订阅者 $M$ 的逐路 RTP 加密转发呈 $O(N \times M)$ 增长。
- **规避护栏**：
  - O-Machine 默认单机部署模板**不捆绑 Redis**（除非用户显式启用分布式 Egress / Ingress / 多节点集群）；若启用单机 Redis，强制禁用磁盘快照（`save ""`）并设明确 `maxmemory-policy`。
  - 在 `livekit.yaml` 中显式设定节点保护阀（`limit.num_tracks`、`limit.bytes_per_sec`），并在客户端强制开启 `adaptiveStream` + `dynacast`，防止不可见画面空耗 SFU 转发 CPU。

---

## 四、JWT 生命周期、`UpdateParticipant` 与密钥轮换坑

### N-07：误把 JWT `exp` 当成通话最大时长，或过短 TTL 撞上弱网重连

- **现象**：给用户发了 2 分钟 TTL 的房间 Token，以为 2 分钟后会自动断线，结果用户连着看了一小时监控；反过来给 5 秒 TTL，弱网握手慢半拍直接 `401` 进不去房。
- **根因**：
  - LiveKit 只在**建连握手**时校验初始 JWT 的 `exp`；连接建立后，LiveKit 服务端会主动向客户端下发自动刷新的重连 Token（有效期通常为 `max(10 分钟, 原剩余 TTL)`），因此 `exp` **绝不是**在线连接的最大存活时长限制。
  - 短暂断网重连由 LiveKit Client SDK 自动消费刷新 Token 完成，后端不应在每次 2 秒网络抖动时强行重建整个会话。
- **规避护栏**：
  - 初始加入 Token 采用合理短 TTL（例如 **60–300 秒**，覆盖慢网建连与时钟容差），同时由 `om-ext-realtime` 维护应用层会话 TTL 与租约到期定时强关（`DeleteRoom` / `RemoveParticipant`）。

### N-08：`UpdateParticipant` 是全量覆写而非字段合并

- **现象**：只想把某人的 `canPublishData` 从 `true` 降级为 `false`（收回接管权），调用 `UpdateParticipant` 只传了 `canPublishData: false`，结果该用户连视频画面都看不见了（`canSubscribe` 被意外重置为 `false`）。
- **根因**：LiveKit `RoomService.UpdateParticipant` 中的 `permission` 对象按**原子整体替换**语义处理，未显式传入的布尔字段按 Protobuf 零值（`false`）覆盖。
- **规避护栏**：`om-ext-realtime` 每次调用 `UpdateParticipant` 修改任何权限（如 Floor Control 升级/降级）时，必须始终从权威会话状态构造**完整的 `ParticipantPermission` 结构体**（显式列出 `can_subscribe`、`can_publish`、`can_publish_data`、`can_publish_sources`、`hidden` 等全部字段）。

### N-09：单 Key 硬切导致所有活跃会话与刷新 Token 瞬间雪崩

- **现象**：轮换 LiveKit `api_secret` 时直接替换 `livekit.yaml` 里的唯一 Key 并重启，正在进行的通话与新签发请求出现大规模鉴权失败。
- **根因**：`livekit.yaml` 的 `keys:` 支持同时挂载多组 `api_key: api_secret` 映射，但运维脚本常忽略双 Key 宽限期，或 `om-ext-realtime` 热切换配置时未处理过渡期。
- **规避护栏**：在部署运维手册中约定**双 Key 平滑轮换步骤**（先在 `livekit.yaml` 增加新 Key → 热更新 `om ext config realtime set` 切到新 Key → 等待旧 Token 过期后下线旧 Key）。

---

## 五、传输协议选型评估：WebRTC（LiveKit） vs Media over QUIC（MoQ / WebTransport）

在 2025–2026 年，IETF **Media over QUIC（MoQ）** 与浏览器 **WebTransport**（Safari/iOS 已跟进支持）进入早期生产阶段。调研结论如下：

| 维度 | WebRTC + LiveKit SFU（当前选择） | MoQ / WebTransport（未来演进槽位） |
| :--- | :--- | :--- |
| **核心优势** | 十余年打磨的弱网抗抖动与拥塞控制（GCC）、全平台原生回声消除（AEC）、双向多方交互、成熟 AI 语音/视频生态 | 0-RTT 建连、原生消除队头阻塞、CDN 边缘 Pub/Sub 级联，适合 1 对十万级超低延迟直播 |
| **当前短板** | 超大规模 1 对十万直播需复杂 SFU 级联 | 交互式多方会议拥塞控制、端侧 AEC 封装与跨厂商生态仍在快速演进，尚未取代 WebRTC 在双向交互中的统治地位 |
| **对 O-Machine 的启示** | **首选且唯一首发后端**：O-Machine 属于 1v1 / 小组交互（人 + Agent + 浏览器 + 机器人），正中 WebRTC + LiveKit 甜蜜区 | `om-ext-realtime` 的 RPC 返回结构保留 `transport: "livekit"` 判别字段与内部 `RealtimeProvider` Trait，**不向调用方泄漏 LiveKit 专属名词**，未来若引入 Cloudflare Realtime 或 MoQ Relay 可零破坏平滑扩展 |
