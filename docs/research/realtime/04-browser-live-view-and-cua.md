# 04 — 云端浏览器 Live View、人工接管与远程桌面 CUA 避坑清单

> 文档类型：Reference（浏览器与桌面实时交互避坑档案）。聚焦 CDP `Page.startScreencast` 陷阱、WebRTC 视频推流与空闲耗电、HiDPI 坐标映射、CJK/IME 与幽灵修饰键、剪贴板权限、反爬行为指纹暴露、人机 Floor Control 竞态，以及 Browserbase / Selkies / Neko 路线对比。

---

## 一、CDP `Page.startScreencast` 捕获与推流坑

### B-01：`screencastFrameAck` 背压死锁与“提前 ACK”导致内存爆炸的两难陷阱

- **现象**：
  - 浏览器 Live View 画面突然卡死或跌到 0.5 FPS；
  - 或者开发者为了“不卡顿”改为收到帧立刻 ACK 再异步编码发送，结果弱网时后端内存迅速飙升数 GB 并 OOM 崩溃。
- **根因**：Chromium 的 `Page.startScreencast` 强制实行一帧一确认协议——不收到对应 `sessionId` 的 `Page.screencastFrameAck`，合成器就停止产出下一帧。同步等待下游推流完成后再 ACK 会因网络抖动卡死整条流水线；无节制提前 ACK 又会把未消费的大图塞满内存。
- **规避护栏**：
  - 消费者与推流编码器之间采用**容量为 1–2 的覆盖式槽位（latest-frame-only / drop-oldest）**：收到帧后立即写入最新槽位（丢弃尚未编码的旧帧）并立刻发送 `screencastFrameAck`，既永不卡死 Chromium 合成器，又将内存严格封顶在常数 $O(1)$。

### B-02：无头容器软件光栅化 + 静态页面空编码打爆宿主机 CPU

- **现象**：Docker 容器内跑 Headless Chromium（如 `oms-browser`）时，即使页面静止不动或根本没人打开 Live View，宿主机 CPU 依然被持续吃满 100%–300%。
- **根因**：
  1. 无 GPU 环境下 Chromium 退回 CPU 软件光栅化（SwiftShader），开启 screencast 或固定 30fps 视频编码后，页面里哪怕只有一个旋转 loading 图标、CSS 闪烁光标或广告定时器，都会逼迫 CPU 连续光栅化 + JPEG/VP8/H.264 压缩。
  2. 没有与订阅者状态联动时，观众关掉浏览器页面后，后端容器仍在盲目编码推流。
- **规避护栏**：
  - **零订阅自动停编**：结合 LiveKit **Dynacast** 与订阅者计数监听——当房间内无任何人类订阅者时，立即暂停 `startScreencast` / 视频编码器，做到闲时 0% 编码 CPU。
  - **动态帧率（VFR）与尺寸约束**：静止页降到 0–1 FPS（仅在脏区更新时推帧），交互期间提升到 15–30 FPS；`maxWidth` / `maxHeight` 匹配目标视口尺寸，绝不把 4K 原图硬塞给 720p 窗口；CDP 阶段显式配置 `everyNthFrame` 与适中画质（`quality: 45–65`）。

### B-03：`startScreencast` 首帧到达早于命令 Promise 返回的初始化竞态

- **现象**：偶发刚打开 Live View 永远白屏卡住，刷新一次就好了。
- **根因**：页面高速重绘时，Chromium 可能在 `Page.startScreencast` RPC 响应返回之前就率先吐出第一帧 `Page.screencastFrame`；若代码在 `await startScreencast()` 之后才注册事件监听器，首帧永久丢失且永远等不到对应的 ACK，整条流彻底死锁。
- **规避护栏**：永远先挂载 `Page.screencastFrame` 监听器，再发起 `Page.startScreencast` 指令；并附带首帧超时探测与重启保护。

### B-04：多标签页切换盲区与 OAuth 弹窗失联

- **现象**：用户人工接管点“使用 Google / GitHub 登录”，网站弹出新窗口或跳转到新 Tab，但 Live View 画面仍停留在旧 Tab，用户根本看不见登录弹窗。
- **根因**：CDP `Page.startScreencast` 绑定在单个 `Target`（单个 Tab）上；弹窗和新建 Tab 属于独立 Target，默认不会自动切换推流源。
- **规避护栏**：Live View 控制器必须监听 CDP Target 生命周期事件（`Target.targetCreated` / 焦点变化），支持在 `om-ext-browser` 中显式呈现 Tab 列表与弹窗切换通知，或自动跟随当前 `active_tab`（并在 UI 顶部清晰提示当前所处标签页 URL 与安全域）。

---

## 二、远程坐标映射、输入法（IME）、幽灵修饰键与剪贴板坑

### B-05：HiDPI / Retina（DPR=2）与 Letterbox 黑边导致的鼠标点击错位

- **现象**：在 MacBook Retina 屏或缩放窗口里看云浏览器画面，点击“登录”按钮却点到旁边空白处，滚轮越往下偏得越离谱。
- **根因**：
  - 浏览器逻辑视口是 `1280×720` CSS 像素，但 HiDPI 捕获帧可能是 `2560×1440` 物理像素；同时 `<video>` / `<canvas>` 容器常存在等比缩放黑边（letterboxing）。
  - `Input.dispatchMouseEvent` 要求严格传入**逻辑 CSS 像素坐标**，直接把 DOM 点击像素发过去必然整体偏移 2 倍或叠加 `offsetTop` / `pageScaleFactor` 误差。
- **规避护栏**：
  - 渲染端先扣除视频容器黑边，计算出归一化坐标 $(u, v) \in [0, 1]^2$，再由服务端严格结合当前逻辑视口尺寸与 `metadata.{deviceScaleFactor, pageScaleFactor, offsetTop}` 换算为逻辑 CSS 坐标。
  - 同时在视觉层绘制“服务端确认光标”或点击波纹，便于第一时间肉眼校验坐标对齐。

### B-06：CJK 中文/日文/韩文输入法（IME）失效与候选框漂移

- **现象**：中国/日本/韩国用户在远程浏览器接管输入中文搜索词或密码备注时，打出来的全变成零碎拼音字母，或者输入法候选框飞到屏幕左上角完全看不见。
- **根因**：
  - 若远程输入桥只拦截底层 `keydown` / `keyup` 转发原始键码，会直接绕开并破坏浏览器标准 IME 组合流（`compositionstart` / `compositionupdate` / `compositionend`），导致未选词的拼音提前上屏或整段丢字；
  - 视频画布 `<video>` 本身没有真实文本光标（caret），操作系统 IME 候选框无处锚定。
- **规避护栏**：
  - 前端在视频层上方维护一个**隐藏但可聚焦的透明 `<textarea>` / 输入代理层**，完整监听 `compositionstart/update/end` 与 `beforeinput` 事件，仅在 `compositionend`（或非组合输入）时通过可靠 DataChannel 发送 `Input.insertText` 文本提交指令给 CDP（而非强行用 `keydown` 模拟汉字按键）。
  - 非文字快捷键（`Enter`、`Backspace`、`Tab`、`Escape`、方向键、组合快捷键）与文本输入严格分流处理。

### B-07：窗口失焦导致的“幽灵修饰键（Sticky Keys）”灾难

- **现象**：用户按住 `Cmd`/`Ctrl` 切到本机另一个窗口复制验证码，切回来后鼠标每点一下链接全在新标签页打开，或者按普通字母全触发了浏览器快捷键。
- **根因**：按下 `Ctrl`/`Shift`/`Alt`/`Meta` 后窗口失焦或网络丢包，导致对应的 `keyup` 事件从未发到远端容器，远端浏览器/X11 认为修饰键被永远按死。
- **规避护栏**：
  - 前端监听 `window.blur`、`visibilitychange`、DataChannel 断连事件，以及 `Floor Control` 租约释放事件——一旦触发，前端与远端浏览器侧**双边强制发送“全修饰键抬起（Release All Modifiers）”复位包**。
  - 每次按键指令携带当前前端观测到的实时 `modifiers` 位掩码作为权威状态，而不是只靠增量 down/up 差分。

### B-08：远程剪贴板权限拒绝、富文本丢失与双向同步死循环

- **现象**：在视频画布上点自定义“粘贴”按钮无效；复制图文变成纯文本；若做双向自动同步，A 端复制触发 B 端写入再反弹触发 A 端，引发死循环。
- **根因**：现代浏览器对 `navigator.clipboard.readText()` 强制要求安全上下文（HTTPS）+ 显式用户激活手势；纯字符串通道丢失 HTML/图片 MIME 类型。
- **规避护栏**：
  - 优先拦截用户主动触发的原生 `paste` / `copy` 快捷键事件读取剪贴板，明确区分纯文本传输与大体积图片（图片走 O-Machine `/v1/blobs`）；
  - 双向同步必须给每次剪贴板变更打上单调 `origin_id + content_hash`，接收端写入本地后静默抑制相同 hash 的回弹广播。
  - **安全红线**：结合 `om-ext-browser` 既有的零明文凭据注入机制（[ADR 0016](../../decisions/0016-browser-extension-architecture.md)），人工接管期间严禁将浏览器扩展金库中的密码自动回写到剪贴板同步流。

---

## 三、人机控制权竞态（Floor Control Race）与反爬风控坑

### B-09：AI（CDP）与人类（Live View）同时灌输入导致状态破坏并瞬间触发反爬封号

- **现象**：
  1. Bot 正在自动填表，用户忍不住在 Live View 里插手点按钮，结果两者按键交错输入出乱码，网站反爬（Cloudflare Turnstile / DataDome / Akamai / PerimeterX）立刻弹出更严厉封禁。
  2. 人类手动过了验证码并登录成功后把控制权还给 Bot，Bot 却拿着接管前缓存在上下文里的旧 A11y/DOM Ref 编号继续点，直接点到退出登录或误删数据。
- **根因**：
  - 高级反爬系统会对鼠标加速度曲线、微停顿和 OS 级事件时间戳做行为生物特征检测；远程输入经网络序列化注入本身就会引入时钟量化抖动，若再叠加上 AI 的瞬移 CDP 点击，极易被 100% 判定为自动化攻击；
  - 容器内的 Headless/Headed Linux 浏览器若缺少真实字体、音频/视频编解码器或 GPU WebGL 指纹，即使人类亲自过验证码也可能反复循环。
- **规避护栏**：
  1. **严格互斥的 Floor Control 租约机**：`om-ext-realtime` 原生维护会话控制权状态机（`AgentOwned` ↔ `HumanOwned` ↔ `Released`），并与 `om-ext-browser` 现有的 `handoff` 锁（见 [Spec 0017](../../specs/0017-browser-extension.md)）严格 1:1 绑定：
     - `HumanOwned` 期间：SFU 仅授予当前持锁人类 `canPublishData: true`，同时 `om-ext-browser` 拒绝一切 Bot 的 `act`/`open` 写操作；
     - 归还瞬间（`HumanOwned -> AgentOwned`）：SFU 立即全量 `UpdateParticipant` 收回人类 `canPublishData`，`om-ext-browser` 强制失效旧 Ref 表、刷新一次最新 URL + A11y 快照后再通过 `bot.talk` 唤醒原 Bot。
  2. **透明合规边界**：对于高防站点，绝不试图用脚本伪造或绕过反爬验证，而是在明确的人工接管（Human Handoff）模式下，由人类完整接管操作并在结束后交回干净的会话状态。

---

## 四、技术路线对比：CDP Screencast vs WebRTC 视频轨 vs Selkies / Neko / Browserbase

| 方案 | 优势 | 典型坑点 | 在 O-Machine 中的定位 |
| :--- | :--- | :--- | :--- |
| **CDP `Page.startScreencast` + LiveKit 视频轨桥接** | 无需在容器内跑完整 X11/Wayland 桌面，容器最轻（复用现有 `oms-browser` 镜像），单 Tab 粒度隔离好 | 需自行封装软件编码（JPEG→I420→VP8/H.264）或桥接、多 Tab/弹窗需手动切 Target、无法看浏览器原生文件选择器弹窗 | **`extensions/browser` Phase 2 首选轻量路线**：复用现有 `PinchTab` / Chromium Sidecar，经 `om-ext-realtime` 房间发布视频轨 + DataChannel 鼠键 |
| **完整虚拟桌面容器（Selkies-GStreamer / Neko）** | 完整 X11/Wayland 桌面体验，天然支持弹窗/系统对话框/GPU 硬编/多窗口，音频同步好 | 容器体积大、运维重、需自管 X11 沙箱逃逸与 GPU 透传 | **未来 `extensions/device`（桌面 CUA）** 的对口方案，同样复用 `om-ext-realtime` 同一套房间与 Floor Control 契约 |
| **托管云浏览器（Browserbase / Steel）** | 免自维护代理池、指纹与容器集群 | Live View 协议受供应商 API 约束，难以深度定制 CJK IME 与 O-Machine 统一 `SignalBus`/Floor 租约 | 可作为 `BrowserBackend` 的可选外部后端，但核心自主权保留在自托管 `oms-browser` + `om-ext-realtime` |
