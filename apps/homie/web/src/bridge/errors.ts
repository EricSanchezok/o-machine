// Keep provider messages, request bodies, paths and credentials out of product copy.
// HomieErrorPayload supplies stable codes. Some service-specific errors still
// share the SDK code, so classify their diagnostic locally and never echo it.
const messages = {
  not_connected: '尚未连接，请先连接主机。',
  not_found: '找不到此项，请刷新后重试。',
  invalid_argument: '请检查填写的内容后重试。',
  store: '无法读取或保存本机数据，请检查存储空间和访问权限。',
  workspace_binary_missing: '工作区组件缺失，请重新安装 Homie。',
  workspace: '工作区暂时不可用，请检查目录与访问权限。',
  io: '无法读写文件，请检查文件和访问权限。',
  sdk: '未能完成请求，请检查主机连接和服务设置。',
  conflict: '内容已变更，请刷新后重试。',
  cancelled: '操作已取消。',
  timeout: '等待时间过长，请检查连接后重试。',
  permission: '当前设备没有此权限，请检查授权设置。',
  authentication: '身份验证失败，请检查授权是否仍然有效。',
  rate_limit: '请求过于频繁，请稍后再试。',
  network: '暂时无法连接，请检查网络后重试。',
  unavailable: '服务暂时不可用，请稍后再试。',
  unknown: '操作未完成，请稍后重试。',
} as const;

type FailureKind = keyof typeof messages;

export function bridgeFailureKind(problem: unknown): FailureKind {
  const object = problem && typeof problem === 'object' ? problem : null;
  const code = object && 'code' in object ? object.code : null;
  const reason = object && 'message' in object ? object.message : problem;
  const text = typeof reason === 'string' ? reason.slice(0, 1024) : '';
  if (/\bconflict\b|revision[_ -]?(?:conflict|mismatch)|expected[_ ]revision/i.test(text))
    return 'conflict';
  if (/\bcancell?ed\b|\bcancel\b/i.test(text)) return 'cancelled';
  if (typeof code === 'string' && code !== 'sdk' && Object.hasOwn(messages, code))
    return code as FailureKind;
  if (/timed?[_ -]?out|deadline exceeded/i.test(text)) return 'timeout';
  if (
    /unauthorized|unauthenticated|authentication failed|invalid token|expired ticket|\b401\b/i.test(
      text,
    )
  )
    return 'authentication';
  if (/forbidden|permission[_ ]denied|access denied|\b403\b/i.test(text)) return 'permission';
  if (/rate[_ ]limit|too many requests|\b429\b/i.test(text)) return 'rate_limit';
  if (/network|not connected|connection (?:refused|closed|reset)|offline/i.test(text))
    return 'network';
  if (/unavailable|\b50[234]\b/i.test(text)) return 'unavailable';
  return code === 'sdk' ? 'sdk' : 'unknown';
}

export function formatBridgeError(problem: unknown, fallback?: string): string {
  const kind = bridgeFailureKind(problem);
  return kind === 'unknown' && fallback ? fallback : messages[kind];
}
