# 0049 — Contact 与 Memory 的可选接口及联系人专属 curated recall

## Status

Accepted
Class: feature

## Context and Problem Statement

Contact Bot 在回复已接受联系人时，可以按本机主人授予的范围检索本机 Memory。Memory 同时保存 Foreground、工作区和共享 bank 中的私密信息，因此 Contact 必须只拿到当前联系人获准访问的少量内容。Contact 不能依赖 Memory 才能收发消息，也不能让 Bot 获得通用 Memory 权限。

## Decision Drivers

- 每台 O-Machine 的 Memory 数据库留在本机。
- 主人可以只向特定已接受联系人分享选定的信息。
- Memory 不可用时，Contact 的收件箱、发件箱、回复和 Bot 隔离行为仍然正常。
- 关系等级只设权限上限，按联系人明确授权才是实际许可。
- 不向 Contact Bot 开放写入、原始对话记录读取、宽泛搜索或跨联系人 Memory 访问。

## Considered Options

1. 向 Contact Bot 授予现有的 `memory` capability group，并依赖通用 Bot bank ACL。
2. 让 Contact 以 Bot ID 和调用方指定的 bank 调用现有 `memory.search` Control Plane action。
3. 新增可选的版本化 `memory-contact@1.0` 提供方，只提供一次有界只读检索，并由主人按联系人授权精确的 bank。

## Decision Outcome

采用方案 3。Contact 将 `memory-contact@1.0` 声明为可选 contract，只调用 `memory-contact@1.recall`；只有在提供方可用且本机联系人策略允许时，才向对应 Bot 提供一个 Bot 专用的 Contact recall capability。Memory 在返回有限的 curated 摘要前，验证调用方是已认证的 Contact 扩展、Contact Bot 与联系人绑定有效，并确认主人为该联系人授予了精确 bank 权限。

接收方设置的关系等级只限制可选范围，本身不会授予 Memory 权限。每台 O-Machine 分别决定自己的 Contact Bot 能检索哪些本机 Memory。远端联系人只能通过明确发送的 Contact 消息收到内容。

此决策更新 [Contact 扩展规范 0041](../specs/0041-contact-extension.md) 中关于 Memory 的范围；[ADR 0048](0048-contact-federation-and-isolated-bot-delivery.md) 的其余联邦消息与 Bot 隔离决策继续生效。详细 contract 见 [Contact 与 Memory 集成](../specs/0042-contact-memory-integration.md)。

## Pros and Cons of the Options

### 使用现有通用 Memory capability group

- 优点：可以直接复用现有记忆检索工具和 bank ACL。
- 缺点：该 group 还提供原始对话深入读取、remember 和 forget，权限超出 Contact 的需要。
- 缺点：hooks 和 slots 可能在没有明确联系人级检索请求时，把 Memory 放入 Contact Bot 上下文。

### 使用现有通用 `memory.search` Control Plane action

- 优点：无需新增 Memory capability group。
- 缺点：请求本身没有绑定已验证的联系人和 Bot 关系，调用方可能请求更宽的搜索范围。
- 缺点：每个联系人 Bot 都需要协调通用 Bot ACL 和 Contact 对话生命周期。

### 使用可选的联系人专属接口

- 优点：接口遵循最小权限、由本机主人控制，且 Contact 在没有 Memory 时仍能工作。
- 优点：精确的联系人授权阻止 Contact Bot 选择其他联系人的共享 bank。
- 缺点：两个扩展都需要实现类型化 contract，撤销时还要协调 Contact Bot 上下文和 Memory 授权。

## Links

- [Contact 与 Memory 集成规范](../specs/0042-contact-memory-integration.md)
- [Contact 联邦通信与隔离 Bot 投递](0048-contact-federation-and-isolated-bot-delivery.md)
- [Tape 原生 Memory 扩展架构](0015-memory-extension-architecture.md)
