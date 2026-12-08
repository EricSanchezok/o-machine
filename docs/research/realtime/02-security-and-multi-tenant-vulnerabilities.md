# 02 — 实时通道安全漏洞、SSRF、DoS 与多租户滥用避坑清单

> 文档类型：Reference（安全威胁模型与漏洞防护档案）。聚焦 WebRTC / TURN 已知高危 CVE、SSRF 与反射放大、Token 泄露面、Webhook 伪造与重放、DataChannel/SCTP 内存耗尽 DoS、E2EE 语义陷阱，以及吊销踢房竞态。

---

## 一、TURN 服务器 SSRF 与 UDP 反射放大漏洞（极高危）

### S-01：自托管 TURN 被武器化为内网代理，穿透访问云元数据 `169.254.169.254` 或内网 `oms:8080`

- **真实漏洞与 CVE 链**：
  - TURN 协议本质上允许客户端在 `Allocate` / `CreatePermission` / `ChannelBind` / TCP `Connect`（RFC 6062）请求中自主指定 `XOR-PEER-ADDRESS` 目标 IP 与端口。
  - **`CVE-2020-26262`（Coturn 回环绕过）**：虽然默认阻止了 `127.0.0.1` 与 `[::1]`，但攻击者传入 `0.0.0.0` 或 `[::]` 即可穿透回环保护，把流量打进宿主机本机端口。
  - **`CVE-2026-27624`（IPv4-Mapped IPv6 绕过 `denied-peer-ip`）**：攻击者在 `XOR-PEER-ADDRESS` 中传入 `::ffff:127.0.0.1` 或 `::ffff:169.254.169.254`（`::ffff:a9fe:a9fe`），部分地址校验逻辑仅分别匹配纯 IPv4/IPv6 表，导致私有网段与元数据黑名单被完整绕过。
  - **`CVE-2026-73212`（RFC 6062 TCP Relay 规范化绕过）**：经由 NAT64 / 6to4 等替代 IPv6 表达形式绕过 TCP 中继黑名单访问内网受限服务。
- **对 O-Machine 的具体致命风险**：
  - O-Machine 云部署中，`oms` 监听在私有网络 `http://oms:8080`（或宿主机 `127.0.0.1:8080`），且云主机存在 `169.254.169.254` IAM 元数据服务。如果自托管 LiveKit/TURN 与 `oms` 共享宿主机回环或同一 Docker 桥接网络，且未在**网络层**封死出向路由，任何拿到短期房间 Token 的参与者都可能借 TURN 探测内网端口、攻击 `oms` 或窃取云主机的临时凭证。
- **规避护栏（纵深防御，缺一不可）**：
  1. **应用层**：若使用外部 Coturn，显式封禁全部私有段、回环、链路本地、多播与 IPv4-mapped IPv6 段，并关闭非必要 TCP Relay（`no-tcp-relay`）；LiveKit 内置 TURN 必须保持最新镜像版本并绑定强制鉴权（绝不运行匿名 TURN）。
  2. **网络层（决定性防线）**：永远不信任单纯的应用层 IP 过滤。在云主机安全组 / 宿主机 `iptables`/`nftables` 规则中，禁止 LiveKit/TURN 进程向 `169.254.169.254`、`127.0.0.0/8`（除明确的白名单端口）及私有管理网段发起任意中继连接；`oms` 本身仍强制 Bearer Token 鉴权 + 最小权限。
  3. **云宿主选项**：对缺乏网络安全运维能力的个人自托管用户，优先推荐无内网可达面的 LiveKit Cloud。

### S-02：TURN / STUN UDP 反射放大 DDoS 滥用

- **现象**：公网暴露的 TURN UDP 端口（3478）被扫描器利用伪造源 IP 发送极小的未认证 `Allocate` 请求，服务器回复携带长 `REALM` + `NONCE` 的大体积 `401` 错包，形成 3x–10x 反射放大流量，导致云主机带宽打满或账号被云厂商封停。
- **规避护栏**：强制启用动态短期凭证认证（LiveKit 内置 TURN 默认与信令鉴权绑定）、配置端口级包速率限制（rate limit），并禁止在防火墙上无条件暴露未受控的匿名 STUN/TURN 代理。

---

## 二、Token 泄露、冒充与会话劫持坑

### S-03：LiveKit Access Token 通过 URL Query 参数（`?access_token=...`）写入明文日志与历史记录

- **现象**：客户端连接信令或自定义 Web Egress 页面把房间 JWT 拼在 URL 查询串里，导致 Caddy / Nginx / 负载均衡器访问日志、前端错误上报（Sentry）、浏览器历史以及第三方脚本的 `Referer` 请求头完整留存有效 JWT。
- **根因**：WebSocket 浏览器原生 API 无法自定义 `Authorization` HTTP 请求头，部分客户端传输层和 Web Egress 模板被迫回退到查询参数传 Token。
- **规避护栏**：
  - 服务端对服务端（`om-ext-realtime` → LiveKit RoomService）**100% 走 `Authorization: Bearer <jwt>` Header**，严禁拼进 URL。
  - 在 [deploy/Caddyfile](../../../deploy/Caddyfile) 反向代理 LiveKit 信令时，对日志明确配置查询参数脱敏（redaction），禁止明文记录 `access_token` / `token`；同时将客户端加入 Token 的初始 TTL 压短（60–300 秒）并最小化单房 Grant（严格绑定单个 `room` 名与最小 `canPublishSources`）。
  - `om-ext-realtime` 的所有结构化日志与错误回报严禁打印原始 JWT 或 `api_secret`。

### S-04：相同 `identity` 重入触发“后进踢前出”，被滥用于会话劫持

- **现象**：LiveKit 规定同一房间内 `identity` 唯一；后连入的同 `identity` 参与者会立刻把先连入的合法参与者踢掉（`DUPLICATE_IDENTITY`）。如果某个短期 Token 被窃取或同一用户在多标签页复用，不仅合法会话被顶掉，还可能配合客户端自动重连形成无限互踢死循环。
- **规避护栏**：
  - `om-ext-realtime` 为每次 `realtime.session.join` 签发绑定单次加入会话的唯一复合身份 `<source_id>#<join_id>`，并禁止客户端自定义 `identity`。
  - 对高敏感操作室（如机器人遥操作或浏览器登录接管室），由 `om-ext-realtime` 限制同时活跃的 `controller` 数量（严格互斥，最多 1 个），普通 `viewer` 只读不具备 `canPublishData` / `canPublish` 权限。

### S-05：Webhook 验签绕过与重放攻击（若后续开启 Webhook）

- **现象**：
  1. 后端框架中间件先解析 JSON 再重新序列化后校验 `sha256` 哈希，导致合法 Webhook 全部验签失败，开发者一怒之下关掉验签，门户大开。
  2. 只验签不防重放，攻击者抓取一条合法的 `room_finished` 或 `participant_left` POST 报文重复发送，反复触发业务清房或误记账。
- **规避护栏**：
  - 若 `om-ext-realtime` 未来提供可选 Webhook 入口，必须对 **HTTP 原始字节流（raw body bytes）** 计算 SHA-256，并使用**常量时间比较（constant-time compare）**校验 JWT 中的 `sha256` claim 与 HMAC-SHA256 签名。
  - 强制双层防重放：校验事件 `createdAt` 落在严格新鲜度窗口内（如 `±300s`），并用带 TTL 的内存/状态缓存按唯一 `event.id` 幂等去重。

---

## 三、DataChannel / SCTP 拒绝服务（DoS）与越权注入坑

### S-06：未闭合 SCTP 分片与超载载荷导致 SFU 或消费端 OOM 崩溃

- **现象**：某个故障或恶意客户端通过 DataChannel 发送远超 16 KiB 的大块二进制载荷、大量未发 `EOR`（End of Record）的残缺分片，或以 500+ msg/s 频率狂刷消息，导致接收方 `usrsctp` 重组缓冲区和异步消费队列内存持续暴涨，最终被 Linux OOM Killer 强杀（典型日志：`job process exceeded memory limit, killing it`）。
- **根因**：
  - WebRTC DataChannel 运行在用户态 SCTP（`usrsctp`）之上，必须保留所有分片直到收齐 `EOR` 才能交付完整消息；
  - LiveKit 仅负责转发数据，**SFU 不会替下游应用层背压保护**。LiveKit 协议硬边界建议：`reliable` 单包 **≤ 15 KiB**（16 KiB 帧上限扣除头部），`lossy` 单包 **≤ 1300 bytes**（低于路径 MTU 避免 IP/SCTP 分片）。
- **规避护栏**：
  - `om-ext-realtime` 的协议规范从第一天强制约束：`reliable` 单条消息上限 `15 KiB`，`lossy` 上限 `1200–1300 bytes`；大文件/截图/录屏片段**一律走 O-Machine `/v1/blobs`（或 LiveKit Data Tracks）**，严禁硬塞标准 DataChannel。
  - 凡只读观众（`viewer`），签发 JWT 时一律设 **`canPublishData: false`**，从 SFU 入口物理封死非授权注入面。
  - 所有扩展消费端（`browser`、`voice`、`device`、`robot`）读取 DataChannel 时必须使用**有界队列（bounded channel）+ 丢旧保新 + 每参与者应用层令牌桶限速**。

### S-07：DataChannel 控制指令缺少应用层身份与租约代际校验（Topic 伪造与过期指令）

- **现象**：房间里多个参与者都具有 `canPublishData: true`（例如语音通话里同时发字幕和交互卡片，或浏览器房间里多个协作者排队接管）；如果消费端只看 DataChannel 的 `topic` 名字就执行鼠标点击或机器人运动指令，任何拥有 `canPublishData` 的参与者都能伪造控制指令。
- **规避护栏**：
  - `om-ext-realtime` 颁发 Floor Control 租约时生成单调递增的 **`lease_epoch`（代际号）** 与当前持锁者 **`holder_participant_identity`**，并通过可靠控制通道 / 房间元数据同步给生产者（`browser`/`robot`）。
  - 生产者执行任何副作用控制指令前，必须**双重校验**：
    1. SFU 提供的不可伪造发送者 `participant.identity == holder_participant_identity`；
    2. 指令携带的 `lease_epoch == current_lease_epoch`（防止网络在途旧包在交接后生效）。

---

## 四、端到端加密（E2EE）与 AI Agent / 录制 / 身份归属冲突坑

### S-08：开启 E2EE 后服务端 Egress 录屏损坏、AI Agent 失聪，且出现 `sender_identity` 归属错乱

- **现象**：
  1. 在房间里盲目开启 LiveKit E2EE 后，服务端 Egress 录制出全黑/损坏密文文件，AI 语音/视觉 Agent 无法解码音频或画面。
  2. 更隐蔽的坑：当 AI Agent 加入 E2EE 房间并“代用户发布”转写字幕（`lk.transcription`）或中继消息时，客户端全部把用户的发言错误显示成了“AI 自己说的”。
- **根因**：
  - E2EE 将音视频帧与 DataChannel 载荷全部包裹在 `EncryptedPacket` 中，SFU 无密钥也无法读取内层头。
  - 非 E2EE 模式下，SFU 会校验权限并把外层 `sender_identity` 改写为代发目标用户；E2EE 模式下 SFU 看不到内层路由头，只能把实际加密发布者（AI Agent）的身份盖在外层信封上，导致客户端归属错乱。
- **规避护栏**：
  - 明确划清 O-Machine 的信任边界：**WebRTC 原生传输层已有强制 DTLS-SRTP 链路加密**（防公网窃听与中间人）；对于自托管 LiveKit（用户自有服务器），常规语音/浏览器/机器人场景**默认不强制开启应用层 E2EE**，避免破坏 AI 参与者与黑匣子录制。
  - 未来若在第三方云 SFU（如 LiveKit Cloud）上为极高敏场景提供可选 E2EE 模式，必须明确告知约束：① 所有需读取媒体的 AI Agent 与录制器必须作为受信任参与者拿到房间密钥；② DataChannel 应用层消息必须在**密文内部载荷**自带签名/归属字段，绝不依赖外层 SFU 身份覆盖。

---

## 五、设备吊销（`TokenRevoked`）与踢房重连竞态坑

### S-09：手机丢失执行 `om token revoke` 后，实时通道仍滞留数分钟或客户端反复重连

- **现象**：
  1. 管理员执行 `om token revoke` 后，`oms` 毫秒级切断了该设备的 WS 连接，但设备浏览器里已建立的 LiveKit WebRTC 视频流还在继续观看摄像头/浏览器画面。
  2. `om-ext-realtime` 调用 `RemoveParticipant` 踢人后，如果业务层未同步拒绝该设备签发新票据，或客户端 SDK 配置了激进的“断线立即向后端重新 `join`”逻辑，会出现反复重连尝试。
- **根因**：SFU 不会感知 O-Machine 的令牌库变更；此外，对开源 `livekit/livekit-server v1.13.11` 的真机二进制与实时 E2E 实测证实：
  - `RemoveParticipant` 的 `revoke_token_ts` 字段单位为 **Unix 秒**（非毫秒），在 **LiveKit Cloud** 上可于握手层 0ms 拦截该时间戳之前签发的未过期 JWT；
  - 但在 **开源自托管 `livekit-server v1.13.11`** 上，服务端仅解析该 protobuf 字段，并未内置持久化 JWT 黑名单，因此未过期的缓存 JWT 在被踢后仍可能于短 TTL 窗口内重新握手入房。
- **规避护栏**（与 O-Machine [ADR 0018](../../decisions/0018-passive-event-append-and-token-revocation-signals.md) 完美咬合的四层纵深防御）：
  1. `om-ext-realtime` 在 `extension.toml` 声明 `upcalls = ["control", "signal"]`，启动后立即订阅 `SignalTopic::Auth`（仅需 `UpcallKind::Signal`，零隐私越权）。
  2. 收到 `Signal::TokenRevoked { source_id, reason, has_other_active_tokens, .. }` 时：
     - 若 `reason in (Rotated, Expired)` 且 `has_other_active_tokens == true`：**跳过踢人**，实现零中断密钥轮换；
     - 其余情况（`Revoked` / `Replaced` 或已无其他活跃 Token）：立刻回收该 `source_id` 持有的所有 Floor Control 租约，遍历索引中 `<source_id>#*` 全部参与者并发调用 `RemoveParticipant`（携带 `revoke_token_ts = floor(now_ms / 1000) + 1` Unix 秒，并对瞬态网络错误做有限指数退避重试，防 SFU 短抖漏踢）。
  3. **自托管 OSS 缓存 JWT 快速复踢护栏（`revoked_joins` Fast-Guard）**：踢出参与者时同步在会话状态中写入 `revoked_joins` 墓碑（覆盖至 `MAX_TOKEN_TTL_SECS = 600s`），立刻拒绝该 `participant_identity` 的 `session.refresh_token`，并将 `SessionReconciler` 自动加速至 `2s` 巡检窗口——一旦检测到已吊销身份持缓存 JWT 重新出现在自托管 OSS `livekit-server` 房间中，立刻再次调用 `RemoveParticipant` 强踢并自动清退（实测首次踢出 ~35ms，缓存 JWT 恶意重连 ~1.7s 自动复踢），同时关闭房间（`DeleteRoom`）叠加 `room.auto_create: false` 彻底阻断所有历史 JWT。
  4. 后续任何已吊销 Token 的 `realtime.session.join` 请求会被 `oms` 网关直接 `401` 拦截，彻底封死重连获取新 JWT 的路径；同时所有 O-Machine 客户端监听 LiveKit `DisconnectReason::PARTICIPANT_REMOVED` 后必须**立刻终止自动重连循环**。
- **附：开源 `livekit-server` 隐私默认项实测（`room.enable_remote_unmute: false`）**：
  - 实测证实 `livekit-server v1.13.11` 默认关闭服务端远程取消静音（`MutePublishedTrack(muted = false)` 返回 `FAILED_PRECONDITION: remote unmute not enabled`），而 `muted = true`（服务端强制静音/闭麦）开箱即用。该默认策略保护用户隐私，只有明确需要中控远程开麦/开画的受控场景（如无人值守机房/机器人）才应在 `livekit.yaml` 显式设置 `room.enable_remote_unmute: true`。
