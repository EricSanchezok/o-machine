# Contact 与 Memory 集成

Artifact-Version: 1
Status: Approved

## Intent

允许 Contact Bot 在回复已接受的联系人时，检索少量由本机主人明确授权的本地记忆；Memory 数据留在所属 O-Machine 本地，Contact Bot 仍与 Foreground 隔离。

本规范定义 `extensions/contact` 与 `extensions/memory` 之间的可选接口、按联系人授权的共享范围、Contact Bot 的访问方式、撤销行为和故障处理。

本规范不涵盖远程访问数据库、自动复制 Memory、向 Contact Bot 开放完整 Memory 权限、自动将联系人消息写入可分享记忆，也不改变 Foreground 的记忆行为。

## Contract

1. **可选的版本化提供方**：
   - Memory 提供专用的 `memory-contact@1.0` Control Plane interface，其中只包含有界的 `recall` 操作。
   - Contact 将 `memory-contact@1.0` 声明为可选扩展 contract，并且只通过 `control_call_interfaces` 请求 `memory-contact@1.recall`。
   - Memory 未安装、未连接或返回错误时，Contact 仍可收发消息。Contact 对 Memory 访问采取默认拒绝，并在没有检索结果的情况下继续处理。
2. **本机独立授权**：
   - 每台 O-Machine 只检索自己的 Memory 数据库，不向联系人开放远程 Memory 查询入口或数据库凭证。
   - Contact 为每个已接受联系人保存由接收方管理的 `memory_enabled` 策略，默认值为 `false`。未知联系人和 `stranger` 联系人不能使用 Memory。
   - Memory 保存由主人管理的联系人只读授权，将已验证的 `MachineId` 映射到精确的 curated bank 路径。bank 路径由主人选择；Contact 授权不接受模式匹配或通配符。若选择 `peer/<MachineId>` bank，该 ID 必须与获授权联系人一致。
   - 实际访问必须同时通过 Contact 的联系人策略和 Memory 的主人授权。关系等级只设定权限上限：`friend` 可使用主人明确授权的该联系人专属 bank，例如 `peer/<MachineId>`；若主人也将 `share/family` 明确授权给该联系人，`family` 可额外使用该 bank。关系等级本身不会授予 Memory 权限。
   - 授权按方向独立生效。一台 O-Machine 的授权不会开放另一台 O-Machine 的 Memory。
3. **有界检索与调用方验证**：
   - Contact Bot 只能通过一个 Bot 专用的 Contact capability 请求 Memory 检索；它不会获得通用 `memory` capability group、Memory hooks 或 Memory slots。
   - Contact 根据持久化且已验证的对话绑定确定联系人身份。模型可见的 capability 不接受联系人 MachineId 或 bank 选择参数。
   - Memory 只接受通过认证的 `ext:contact` 扩展发起的检索，并验证 Contact Bot 仍有效且与请求联系人绑定，再按该联系人的精确授权解析可读范围。调用方单独提供 Bot ID 或联系人 ID 不能作为授权证明。
   - 每次检索最多返回五条有效的 curated 摘要，总文本不超过 2 KiB UTF-8。结果不包含原始对话记录、历史记忆、写入操作或跨 bank 图谱扩展。
   - Contact Bot 只在对应联系人、profile 和 thread 的本地上下文中使用检索结果。远端机器只会收到明确发送的 Contact 回复。可分享 bank 中的内容由主人挑选；联系人消息不会自动写入这些 bank。
4. **撤销与生命周期**：
   - 撤销 Contact 联系人策略或 Memory 授权后，后续检索立即被拒绝。Contact 取消该联系人的进行中 Bot 工作，并在处理下一条消息前清除包含 Memory 内容的 Bot 上下文。
   - 撤销不能收回已经通过 Contact 消息发送给对端的信息。
   - 禁用 Memory、停止 Memory 扩展或检索失败，都不会拒绝原本有效的 Contact 消息，也不会阻止不需要 Memory 的回复。
5. **主人管理界面**：
   - 主人可以查看某个联系人是否能使用 Memory 检索，在 Contact 中启用或禁用该能力，向该联系人授予或撤销精确的 Memory bank，并查看最终生效结果。
   - Memory 授权由 Memory 扩展管理；Contact 不能创建或扩大这些授权。
   - 模型可见的 capability schema 和说明只描述有限的检索行为，不暴露内部授权字段，并要求将检索到的记忆作为数据使用。

## Plan

1. 先实现 Contact 侧的可选提供方接缝和按联系人保存的 `memory_enabled` 策略，不改 Memory。
2. 最后在 Memory 中实现由主人管理的联系人精确授权模型和 `memory-contact@1.0` 提供方。
3. 将 Contact recall capability 接入提供方，验证授权边界、撤销、可选提供方行为，以及 Memory 故障时的消息投递。
4. 实现时同步更新 Contact 与 Memory 的接口文档。

## Verification

- Memory 未安装或离线时，Contact 消息仍能持久化、投递并返回正常状态；模型看不到 recall capability。
- 未知、待处理、陌生、已禁用或未授权的联系人不会获得 Memory 结果。
- friend 授权只能返回该联系人的精确 bank；family 授权只能返回该联系人获准访问的专属 bank 和家庭 bank。
- Contact Bot 不能选择其他联系人或 bank，不能调用宽泛的 `memory.search`、读取原始对话记录、写入或删除记忆，也不能访问其他 Contact Bot 的授权。
- Memory 返回内容不超过五条和 2 KiB 的限制，不进入 Foreground 上下文或非敏感日志。
- 撤销任一授权都会取消活跃的 Contact Bot 工作，并阻止后续消息继续使用旧的 Memory 上下文。
- Memory 检索失败时，Contact 收件和回复路径仍能工作。
- 使用 `agent-native-surface` 检查模型可见的 schema 和说明。

## Evidence

实现与验证记录：`crates/proto/tests/unit/contact.rs` 检查请求与返回值边界；Contact SQLite 测试检查旧 schema 迁移后默认关闭授权及授权持久化；Memory SQLite 测试检查精确 bank grant、通配符拒绝、跨联系人 `peer/<MachineId>` 路径拒绝、陌生人关系拒绝、撤销和 V1 到 V2 迁移；Memory handler contract 测试检查 `memory-contact@1.0` 只暴露 peer 绑定的 `recall`，不接受 bank 参数。相关规范：[Contact 扩展](0041-contact-extension.md)、[Memory 扩展](0016-memory-extension.md)和 [Contact Memory 决策记录](../decisions/0049-contact-memory-integration.md)。
