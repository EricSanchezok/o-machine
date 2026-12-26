// Exact capability names only. A custom extension can provide an unrelated tool with the same verb.
const labels = new Map([
  ['spawn', '创建分身'],
  ['patch_bot', '调整分身'],
  ['stop', '停止分身'],
  ['close', '关闭分身'],
  ['send', '发送回复'],
  ['talk', '传递消息'],
  ['query_bots', '查找分身'],
  ['read_blob', '读取附件'],
  ['read_skill', '查看技能说明'],
  ['ext_todo_todo__set', '设置待办清单'],
  ['ext_todo_todo__update', '更新待办事项'],
  ['ext_memory_memory__recall', '检索记忆'],
  ['ext_memory_memory__drill_down', '查看原始记录'],
  ['ext_memory_memory__remember', '保存记忆'],
  ['ext_memory_memory__forget', '遗忘记忆'],
  ['ext_scheduler_wake__set', '设置唤醒'],
  ['ext_scheduler_wake__list', '查看唤醒安排'],
  ['ext_scheduler_wake__cancel', '取消唤醒'],
  ['ext_location_location__locate', '查询设备位置'],
  ['ext_workspace_ws__exec', '执行命令'],
  ['ext_workspace_ws__proc', '管理进程'],
  ['ext_workspace_ws__pull_blob', '将附件保存到工作区'],
  ['ext_workspace_ws__push_blob', '上传工作区文件'],
]);

export function toolLabel(name: string): string {
  return labels.get(name) ?? '使用工具';
}

export function processDuration(milliseconds: number | null): string | null {
  if (milliseconds === null || !Number.isFinite(milliseconds) || milliseconds < 1000) return null;
  const seconds = Math.floor(milliseconds / 1000);
  if (seconds < 60) return `${seconds} 秒`;
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return seconds % 60 ? `${minutes} 分 ${seconds % 60} 秒` : `${minutes} 分`;
  const hours = Math.floor(minutes / 60);
  return minutes % 60 ? `${hours} 小时 ${minutes % 60} 分` : `${hours} 小时`;
}
