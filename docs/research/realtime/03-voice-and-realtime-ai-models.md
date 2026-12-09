# 03 — 全双工语音、Realtime 多模态大模型与客户端音频避坑清单

> 文档类型：Reference（语音/视听 Agent 架构避坑档案）。聚焦 OpenAI Realtime API、Gemini Live API、LiveKit Agents / Pipecat 编排框架、工具调用与打断竞态、以及 iOS Safari / 蓝牙 / Tauri / Electron 客户端音频暗礁。

---

## 一、OpenAI Realtime API 生产踩坑

### V-01：`conversation.item.truncate` 的 `audio_end_ms = 0` 硬报错与“已生成 vs 实际听见”账本漂移

- **现象**：
  1. 用户在模型刚发出 `response.created`、但端侧扬声器尚未真正播放出第 1 毫秒音频的极窄窗口内插话，客户端向服务端发送 `conversation.item.truncate(audio_end_ms: 0)`，OpenAI 直接返回 `invalid_request_error`（`"Only model output audio messages can be truncated"`），打断整条会话同步流。
  2. 服务端生成音频的速度远超 1x 实时播放速度。模型已吐出 5 秒语音，端侧缓冲区刚播到第 1.8 秒就被用户打断；若客户端未按真实播放进度截断历史，下一轮 AI 会误以为自己把第 2–5 秒的内容全都告诉用户了，对话彻底错乱（Conversational Gaslighting）。
- **规避护栏**：
  - **WebSocket 接入**：客户端必须精确计量真实送出扬声器的已播毫秒数 `played_ms`（扣除未播队列和 Jitter Buffer），仅当 `played_ms > 0` 且处于该 item 已生成音频长度范围内时才发送 `conversation.item.truncate`；若 `played_ms == 0`，只发 `response.cancel` + 清理本地队列，不发 `truncate`。
  - **WebRTC 接入优先**：OpenAI Realtime 的 WebRTC/SIP 通道可在服务端原生感知未播音频并自动截断，大幅减轻客户端手动记账负担。
  - **O-Machine 磁带回写规则**：`apps/voice` 调用 `event.append` 向 `Timeline::Channel` / `Timeline::Foreground` 写入 `Assistant` 发言时，**只写入实际已播放截断后的文本，并显式标 `interrupted: true`**。

### V-02：上下文“滚雪球”引发的音频 Token 成本爆炸

- **现象**：一通 15 分钟的语音通话，前 3 分钟费用很低，后 10 分钟单轮成本呈线性递增、整通总成本呈二次方（$O(T^2)$）飙升。
- **根因**：Realtime API 按音频/文本 Token 计费而非按分钟包干。每一轮的原始音频输入、音频输出与工具返回都会留在服务端会话状态中，第 $k$ 轮推理都要重新吞吐前 $k-1$ 轮全部历史；一旦中途修改 system prompt 或粗暴删除头部导致 Prompt Cache 失效，缓存命中率归零，账单直接翻数倍。
- **规避护栏**：
  - 实时监控每轮 `usage`（区分 cached vs uncached audio/text tokens），上报至 O-Machine Telemetry。
  - 利用服务端上下文保留比例或受控摘要/会话重建策略，避免无限累积原始音频历史；**绝不将 Realtime 模型上下文当作长期记忆库**（长期记忆归 O-Machine `EventStore` + `om-ext-memory`）。

### V-03：混淆 `expires_in` 与最大通话时长 + Server VAD 高误打断率

- **现象**：
  1. 以为签发 `expires_in: 60` 的临时会话密钥就能限制通话不超过 60 秒，结果连接建立后用户可以持续聊 30–60 分钟直到触碰平台硬上限，造成费用失控。
  2. 在办公环境、免提外放或有键盘声/咳嗽/叹气时，默认能量型 `server_vad` 触发高达 **30%–50%** 的误打断，AI 频繁自我闭嘴或对着环境噪音胡言乱语。
- **规避护栏**：
  - 在 `apps/voice` 应用层强制维护硬会话时长计时器与静默空闲超时，超时平滑提示或主动断开。
  - 开启端侧 AEC + 远场降噪（`noise_reduction: { type: "far_field" }`），调高 VAD 阈值或采用语义轮次检测（`semantic_vad` / 300ms 最小持续语音确认窗），嘈杂环境提供 Push-to-Talk 降级模式。

---

## 二、Gemini Live API（`BidiGenerateContent`）生产踩坑

### V-04：10 分钟连接硬上限（`GoAway`）、2 分钟音视频硬顶与 `1011` 静默断网恢复失败

- **现象**：
  1. 通话进行到约 10 分钟时 WebSocket 突然以关闭码 `1011` 或 `1006` 断开。
  2. 边开摄像头/共享屏幕边聊时，仅 **2 分钟**就被强行切断（纯音频为 15 分钟）。
  3. 手机从 Wi-Fi 切到 5G 发生静默断网（未发 TCP FIN），立刻拿缓存的 `sessionResumption` handle 重连却直接被拒报 `1011 Internal Error`。
- **根因**：
  - Gemini Live 底层 WebSocket 连接存在约 **10 分钟**基础设施硬寿命，断开前约 **60 秒**会下发 `GoAway` 预告；
  - 128k 上下文窗口下，1 FPS 实时视频帧消耗极快，未开启上下文压缩时音视频会话 2 分钟即打满溢出；
  - 静默断网时服务端旧连接尚未感知超时释放，立即复用同一个 resumption handle 会触发状态冲突。
- **规避护栏**：
  - **强制默认开启 `ContextWindowCompressionConfig`（`SlidingWindow`）**，解除 2 分钟 / 15 分钟硬溢出断连。
  - 客户端循环必须监听 `sessionResumptionUpdate`（缓存最新 `resumable: true` 的 `handle`，有效期约 2 小时）和 `go_away` 事件，收到 `GoAway` 时**在旧连接关闭前预建新连接无缝切流**。
  - 遭遇 `1011` / `1006` 意外断开时，执行短指数退避后再尝试 `handle` 恢复；若 `handle` 失效，则降级为**无状态热重建**：从 O-Machine `slot.list`（人设 + 记忆心智模型）与近期 `event.list` 摘要重新注入 `send_client_content`，把模型彻底降维为**随时可抛弃重建的瞬态感官壳**。

---

## 三、语音编排框架（LiveKit Agents / Pipecat）运行与性能坑

### V-05：长驻进程内存泄漏 OOM、重型 ML 冷启动与 Python GIL 拖垮实时 VAD

- **现象**：
  1. 语音 Worker 容器运行数小时后内存一路上涨，最终被 OOM Killer 强杀。
  2. 首位用户拨入时要傻等 3–5 秒才接通。
  3. 日志狂刷 `VAD inference is slower than realtime`，随后识别与打断延迟集体漂移。
  4. 云端语义 Turn Detector 网络抖动超时（`eot prediction timed out`），导致 AI 呆等 3–4 秒才开口。
- **根因**：
  - 单个长驻 Python 进程内混跑多个语音房间时，回调闭包循环引用及底层 C/C++ WebRTC/音频绑定的未释放资源会持续累积；
  - 接单时才 `import torch` / `onnxruntime` 或拉权重引发多秒冷启动；
  - 云主机使用突发积分型 CPU（如 AWS T 系列积分耗尽被限频）或 asyncio 主循环里夹杂同步阻塞 IO / Python GIL 竞争，导致 20–32ms 音频帧的 Silero VAD 推理跑不进实时窗口；
  - 实测 4 vCPU / 8 GB RAM 节点运行本地 VAD + 降噪 + 轮次检测仅能稳扛约 **10–25 路并发语音 Agent**。
- **规避护栏**：
  - **一房一进程隔离 + 预热进程池**：采用进程级隔离（每个会话独立子进程，结束即完整归还全部 C/C++ 内存），并保持少量预加载好 ONNX 权重的空转进程池消除冷启动；设 RSS 内存告警阈值（如 600–800 MB）自动排水回收。
  - **纯 ONNX 量化轻量推理 + 独享 CPU**：避免在音频热路径引入完整 PyTorch；禁止在突发限频实例上跑实时语音 Worker；将 Worker 与 LiveKit SFU 及上游模型 API 部署在同一云区域以压缩 RTT。
  - **混合 Turn Detection 降级**：云端语义断句超时立刻无感回退本地 VAD 端点检测（`min_endpointing_delay` 建议 `0.3s–0.5s`）。
  - **端到端瀑布指标观测**：记录每轮 `VAD -> STT -> LLM TTFT -> TTS TTFB -> 首帧出声` 五段延迟瀑布，精准定位瓶颈。

---

## 四、工具调用死寂（Dead Air）、`response.cancel` 竞态与并发工具副作用坑

### V-06：同步慢工具触发“死亡静默”，以及打断瞬间过期工具返回污染状态

- **现象**：
  1. 用户语音问“帮我查下刚才那个 PR 的 CI 并顺便改下配置”，工具耗时 2 秒以上，电话那头陷入死寂，用户以为掉线反复追问“喂？在吗？”。
  2. 工具执行到一半用户插话改主意（“算了不用查了，帮我订明天机票”），VAD 发出 `response.cancel`，但 1 秒后旧工具返回结果被喂回模型，模型突兀地开始播报刚才取消的 PR 状态，甚至把已经被用户喊停的**写操作**提交进了数据库。
- **规避护栏**：
  - **快读 vs 慢做彻底分层（与 O-Machine 架构天作之合）**：
    - `< 400ms` 的纯读快查（如查本地缓存/轻量内存状态）可就地执行，同时用**预合成低延迟过渡语音频池**（如“我帮你看一下…”）立刻填补空白，绕开 TTS 首字延迟；
    - 任何 `> 500ms` 或多步重任务（浏览器操作、代码执行、深度搜索）一律通过 O-Machine 现成的**非阻塞 `bot.spawn` / `bot.talk`** 派给后台专家 Bot，语音前台 0ms 确认并继续自然聊天，Bot 完成后通过 `SignalBus` 回调房间主动播报。
  - **单调对话代际号（`epoch_id`）防竞态**：
    - 每次有效用户新发言或 Barge-in 打断时递增会话 `epoch_id`；
    - 所有发出的工具调用携带生成时的 `epoch_id`；返回时若 `call_epoch < current_epoch_id`，**严禁强制触发语音播报**（只读结果丢弃或静默降级为背景上下文）。
  - **读写分离与幂等保护**：所有写操作工具强制要求显式语音二次确认或标记不可中途静默提交，后端必须携带幂等键防并发重放。

### V-07：级联模式下 `Foreground` 显式 `send` 的非流式首字延迟陷阱

- **背景与坑点**：O-Machine 规定 `Foreground` 必须通过 `send(target, parts)` 显式对人说话，而目前 `StreamFrame::CapabilityCall` 要等 LLM 生成完整 `send(...)` JSON 参数后才触发一次下发。若有人试图做“STT → `Foreground` → TTS”级联语音，会遭遇 **2–4 秒 TTFA（首字出声延迟）**。
- **规避护栏**：O-Machine 语音首选 **原生全双工 Realtime 模型（`apps/voice` 作为瞬态前端分身 + `event.append` 同步磁带）**，或派发流式吐 `StreamFrame::Text` 的语音专用 Bot；不建议为了级联语音污染微内核 `send` 契约，除非未来确有强需求再独立评估增量工具参数流。

---

## 五、客户端音频硬件、iOS Safari 与桌面容器（Tauri / Electron）坑

### V-08：iOS Safari 自动播放锁、强制全屏与开麦瞬间音频路由掉回底部扬声器

- **现象**：
  1. 页面自动进房拉流，iOS Safari 直接静音黑屏（`NotAllowedError`），或 `<video>` 弹出原生全屏播放器破坏 UI。
  2. 用户戴着 AirPods 听得清清楚楚，一旦点“开麦说话”调用 `getUserMedia()`，WebKit 瞬间把声音强行切回手机底部扬声器，或进入低采样单声道蓝牙 SCO 电话模式产生机械音与回声；静音再取消静音也会触发路由漂移。
  3. 切后台或锁屏后，WebKit 迅速挂起 WebRTC 音频采集与播放。
- **规避护栏**：
  - 所有 Web/移动端 UI 必须将 `Room.connect()` 与音频播放绑定在**显式用户手势事件（点击按钮）**内部；所有 `<video>` 强制带 `playsInline` 属性；对 `.play()` 捕获 `NotAllowedError` 并弹“点击恢复音频”兜底按钮。
  - 使用标准精简约束 `{ echoCancellation: true, noiseSuppression: true, autoGainControl: true }`（避免传递 WebKit 误处理的旧式 `goog*` 私有约束），并暴露基于 `room.switchActiveDevice()` 的音频设备手动切换出口。
  - 需后台持续语音通话的移动场景，最终必须走原生 App（Swift / Kotlin LiveKit SDK + CallKit / AudioSession），Web/PWA 无法突破 iOS 后台挂起限制。

### V-09：Tauri / Electron 桌面壳的权限空枚举与混合内容限制

- **现象**：
  - Electron 未配置 `session.defaultSession.setPermissionRequestHandler` 时，`enumerateDevices()` 返回空标签列表，无法选择外接麦克风/耳机；
  - Tauri iOS/macOS `WKWebView` 漏配 `Info.plist` 的 `NSMicrophoneUsageDescription` / `NSCameraUsageDescription` 会静默拿不到轨；本地非 HTTPS 源（`http://tauri.localhost`）连非加密 `ws://` 信令易撞 ATS / Secure Context 限制导致 `navigator.mediaDevices` 为 `undefined`。
- **规避护栏**：桌面与移动壳在打包清单中前置声明全部硬件权限，所有非 `localhost` 远程连接强制走 `wss://`（HTTPS）。
