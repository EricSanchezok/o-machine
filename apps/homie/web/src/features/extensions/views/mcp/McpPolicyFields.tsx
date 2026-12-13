import { Input, Select, Switch } from '@/design/primitives';
import {
  type AgentExposure,
  MCP_EXPOSURE_LABELS,
  MCP_PIN_POLICY_LABELS,
  type McpPinPolicy,
} from '@/features/extensions/views/mcp/types';

export interface McpPolicyFieldsProps {
  exposure: AgentExposure;
  onExposureChange: (next: AgentExposure) => void;
  pinPolicy: McpPinPolicy;
  onPinPolicyChange: (next: McpPinPolicy) => void;
  mountSkills: boolean;
  onMountSkillsChange: (next: boolean) => void;
  timeoutSecs?: string;
  onTimeoutSecsChange?: (next: string) => void;
  timeoutInputId?: string;
  timeoutPlaceholder?: string;
}

const EXPOSURE_OPTIONS: readonly { value: AgentExposure; label: string }[] = [
  { value: 'bot', label: MCP_EXPOSURE_LABELS.bot },
  { value: 'foreground', label: MCP_EXPOSURE_LABELS.foreground },
  { value: 'both', label: MCP_EXPOSURE_LABELS.both },
];

const PIN_POLICY_OPTIONS: readonly { value: McpPinPolicy; label: string }[] = [
  { value: 'warn', label: MCP_PIN_POLICY_LABELS.warn },
  { value: 'strict', label: MCP_PIN_POLICY_LABELS.strict },
  { value: 'off', label: MCP_PIN_POLICY_LABELS.off },
];

/**
 * Shared MCP exposure, manifest pin policy, skill-mount switch, and optional timeout field,
 * reused identically by `McpAddDialog` and `McpServerConfigTab`.
 */
export function McpPolicyFields({
  exposure,
  onExposureChange,
  pinPolicy,
  onPinPolicyChange,
  mountSkills,
  onMountSkillsChange,
  timeoutSecs,
  onTimeoutSecsChange,
  timeoutInputId = 'mcp-policy-timeout',
  timeoutPlaceholder = '使用全局默认',
}: McpPolicyFieldsProps) {
  return (
    <div className="space-y-3">
      <div className="grid grid-cols-2 gap-3">
        <div className="space-y-1">
          <span className="block text-2xs font-medium text-secondary">暴露范围</span>
          <Select
            value={exposure}
            onValueChange={onExposureChange}
            label="暴露范围"
            className="w-full"
            options={EXPOSURE_OPTIONS}
          />
        </div>
        <div className="space-y-1">
          <span className="block text-2xs font-medium text-secondary">变更防护</span>
          <Select
            value={pinPolicy}
            onValueChange={onPinPolicyChange}
            label="变更防护"
            className="w-full"
            options={PIN_POLICY_OPTIONS}
          />
        </div>
      </div>

      <div className="flex items-center justify-between gap-3">
        <span className="text-xs text-secondary">挂载远端技能</span>
        <Switch checked={mountSkills} onCheckedChange={onMountSkillsChange} label="挂载远端技能" />
      </div>

      {onTimeoutSecsChange !== undefined ? (
        <div className="space-y-1">
          <label htmlFor={timeoutInputId} className="block text-2xs font-medium text-secondary">
            单次超时 (秒)
          </label>
          <Input
            id={timeoutInputId}
            value={timeoutSecs ?? ''}
            onChange={(ev) => onTimeoutSecsChange(ev.target.value.replace(/[^0-9]/g, ''))}
            placeholder={timeoutPlaceholder}
            className="font-mono text-xs"
          />
        </div>
      ) : null}
    </div>
  );
}
