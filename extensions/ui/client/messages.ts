// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

// Both hosts own their presentation. Keep the vocabulary and interpolation
// parameters for an answer identical in either language.
export const answerMessages = {
  answerOffline: ['Available when you reconnect', '联网后自动显示'],
  answerUnavailable: ['Couldn’t open this view', '暂时无法打开'],
  answerChanged: ['Reload to see the latest values', '重新加载以查看最新内容'],
  answerContinue: ['Continue in chat', '继续聊'],
  answerDraftFull: ['Edit your draft before adding more.', '请先整理一下当前草稿。'],
  answerReset: ['Restore initial values', '恢复初始值'],
  answerEnlarge: ['Expand view', '放大查看'],
  answerExpanded: ['Details', '详情'],
  answerParts: ['Explore parts', '查看部件'],
  answerOverview: ['Overview', '全图'],
  answerZoomIn: ['Zoom in', '放大'],
  answerZoomOut: ['Zoom out', '缩小'],
  answerEmpty: ['No matching data', '没有匹配的数据'],
  answerValue: ['Value', '数值'],
  answerInspect: ['Explore data points', '查看各点数值'],
  answerExpand: ['Show {count} rows', '查看 {count} 条'],
  answerCollapse: ['Show less', '收起'],
  answerRowCount: ['Showing {shown} of {total}', '已显示 {shown} 条，共 {total} 条'],
  answerDecrease: ['Decrease {name}', '减少{name}'],
  answerIncrease: ['Increase {name}', '增加{name}'],
  answerText: ['Enter text', '输入内容'],
  answerNumber: ['Enter a number', '输入数字'],
  answerRange: ['Enter a value within the range', '请输入范围内的数值'],
  answerReviewTask: ['Review task', '查看待办'],
  answerConfirmTask: ['Mark this task as done?', '将这项待办标为完成？'],
  answerCompleteTask: ['Mark as done', '标为完成'],
  answerTaskDone: ['Task completed', '已完成'],
  answerTaskUnavailable: ['Check the latest task in your list.', '请在待办清单中查看最新状态。'],
} as const;
