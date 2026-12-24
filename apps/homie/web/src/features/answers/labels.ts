// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

// Homie has no app-wide language preference yet. Keep every host-owned string
// together and leave the author’s text in the language of the original answer.
const labels = {
  loading: ['Loading…', '正在加载…'],
  unavailable: ['Couldn’t open this view', '暂时无法打开'],
  changed: ['Reload to see the latest values', '重新加载以查看最新内容'],
  retry: ['Try again', '重试'],
  reset: ['Restore initial values', '恢复初始值'],
  expand: ['Expand view', '放大查看'],
  expanded: ['Details', '详情'],
  close: ['Close', '关闭'],
  parts: ['Explore parts', '查看部件'],
  overview: ['Overview', '全图'],
  zoomIn: ['Zoom in', '放大'],
  zoomOut: ['Zoom out', '缩小'],
  continue: ['Continue in chat', '继续聊'],
  empty: ['No matching data', '没有匹配的数据'],
  value: ['Value', '数值'],
  inspect: ['Explore data points', '查看各点数值'],
  collapse: ['Show less', '收起'],
  range: ['Enter a value within the range', '请输入范围内的数值'],
  review: ['Review task', '查看待办'],
  confirm: ['Mark this task as done?', '将这项待办标为完成？'],
  mark: ['Mark as done', '标为完成'],
  cancel: ['Cancel', '取消'],
  done: ['Task completed', '已完成'],
  saving: ['Saving…', '正在保存…'],
  checkTask: ['Check the latest task in your list.', '请在待办清单中查看最新状态。'],
} as const;

const english = () => navigator.language.toLowerCase().startsWith('en');

export function label(key: keyof typeof labels) {
  return labels[key][english() ? 0 : 1];
}

export function showCount(count: number) {
  return english() ? `Show ${count} rows` : `查看 ${count} 条`;
}

export function rowCount(shown: number, total: number) {
  return english() ? `Showing ${shown} of ${total}` : `已显示 ${shown} 条，共 ${total} 条`;
}
