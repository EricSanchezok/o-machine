import { useMemo, useState } from 'react';
import { cn } from '@/design/cn';
import { formatBytes } from '@/design/format';
import { CaretDownIcon, CaretRightIcon, SearchIcon, ToolIcon } from '@/design/icons';
import { Badge, EmptyState, Input, Switch } from '@/design/primitives';
import type { McpSkillSummary, McpToolSummary } from '@/features/extensions/views/mcp/types';

export interface McpServerToolsTabProps {
  tools: readonly McpToolSummary[];
  skills: readonly McpSkillSummary[];
  togglingTool: string | null;
  onToggleTool: (tool: McpToolSummary, nextMounted: boolean) => void;
}

export function McpServerToolsTab({
  tools,
  skills,
  togglingTool,
  onToggleTool,
}: McpServerToolsTabProps) {
  const [toolFilter, setToolFilter] = useState('');
  const [expandedTool, setExpandedTool] = useState<string | null>(null);

  const filteredTools = useMemo(() => {
    const q = toolFilter.trim().toLowerCase();
    if (!q) return tools;
    return tools.filter(
      (t) => t.raw_name.toLowerCase().includes(q) || t.description.toLowerCase().includes(q),
    );
  }, [toolFilter, tools]);

  return (
    <div className="space-y-3">
      {tools.length > 5 ? (
        <div className="relative">
          <SearchIcon className="pointer-events-none absolute top-1/2 left-3 h-3.5 w-3.5 -translate-y-1/2 text-muted" />
          <Input
            value={toolFilter}
            onChange={(ev) => setToolFilter(ev.target.value)}
            placeholder="筛选工具…"
            className="pl-8 text-xs"
          />
        </div>
      ) : null}

      {filteredTools.length === 0 ? (
        <EmptyState
          icon={<ToolIcon className="h-6 w-6" />}
          label={tools.length === 0 ? '尚未发现可用工具' : '没有匹配该筛选条件的工具'}
          className="py-10"
        />
      ) : (
        <div className="space-y-1.5">
          {filteredTools.map((tool) => {
            const isExpanded = expandedTool === tool.raw_name;
            return (
              <div key={tool.raw_name} className="homie-row-luminous overflow-hidden rounded-md">
                <div className="flex items-start justify-between gap-2.5 px-3 py-2.5">
                  <button
                    type="button"
                    onClick={() =>
                      setExpandedTool((prev) => (prev === tool.raw_name ? null : tool.raw_name))
                    }
                    className="flex min-w-0 flex-1 cursor-pointer items-start gap-2 text-left outline-none"
                  >
                    {isExpanded ? (
                      <CaretDownIcon className="mt-0.5 h-3.5 w-3.5 shrink-0 text-muted" />
                    ) : (
                      <CaretRightIcon className="mt-0.5 h-3.5 w-3.5 shrink-0 text-muted" />
                    )}
                    <div className="min-w-0 flex-1">
                      <div className="flex items-center gap-1.5">
                        <span
                          className={cn(
                            'truncate font-mono text-xs font-medium',
                            tool.mounted ? 'text-primary' : 'text-muted line-through',
                          )}
                        >
                          {tool.raw_name}
                        </span>
                        {!tool.mounted ? (
                          <Badge tone="neutral" className="text-2xs">
                            已禁用
                          </Badge>
                        ) : null}
                      </div>
                      {tool.description ? (
                        <p className="mt-0.5 line-clamp-2 text-2xs leading-relaxed text-secondary">
                          {tool.description}
                        </p>
                      ) : null}
                    </div>
                  </button>

                  <Switch
                    checked={tool.mounted}
                    disabled={togglingTool === tool.raw_name}
                    onCheckedChange={(checked) => onToggleTool(tool, checked)}
                    label={`启用工具 ${tool.raw_name}`}
                  />
                </div>

                {isExpanded ? (
                  <div className="space-y-2 border-t border-hairline bg-wash px-3.5 py-2.5">
                    {tool.encoded_name ? (
                      <div className="flex items-center justify-between gap-2 text-2xs">
                        <span className="text-muted">挂载标识</span>
                        <span className="truncate font-mono text-secondary">
                          {tool.encoded_name}
                        </span>
                      </div>
                    ) : null}
                    {tool.filter_reason ? (
                      <p className="text-2xs text-warn">{tool.filter_reason}</p>
                    ) : null}
                    {tool.input_schema !== undefined && tool.input_schema !== null ? (
                      <pre className="homie-scroll max-h-48 overflow-auto rounded-sm bg-elevated p-2.5 font-mono text-2xs leading-relaxed text-secondary">
                        {JSON.stringify(tool.input_schema, null, 2)}
                      </pre>
                    ) : null}
                  </div>
                ) : null}
              </div>
            );
          })}
        </div>
      )}

      {skills.length > 0 ? (
        <div className="space-y-2 pt-2">
          <div className="flex items-center justify-between text-xs font-medium text-secondary">
            <span>远端技能</span>
            <span className="font-mono text-2xs text-muted">{skills.length}</span>
          </div>
          <div className="space-y-1.5">
            {skills.map((skill) => (
              <div
                key={skill.raw_name}
                className="homie-row-luminous flex items-start justify-between gap-2 rounded-md px-3 py-2"
              >
                <div className="min-w-0">
                  <div className="flex items-center gap-1.5">
                    <span className="truncate font-mono text-xs font-medium text-primary">
                      {skill.mounted_name || skill.raw_name}
                    </span>
                    <Badge
                      tone={
                        skill.status === 'mounted'
                          ? 'ok'
                          : skill.status === 'blocked_by_pin'
                            ? 'err'
                            : 'neutral'
                      }
                      className="text-2xs"
                    >
                      {skill.status === 'mounted'
                        ? '已挂载'
                        : skill.status === 'blocked_by_pin'
                          ? '清单拦截'
                          : '已跳过'}
                    </Badge>
                  </div>
                  {skill.description ? (
                    <p className="mt-0.5 line-clamp-2 text-2xs text-secondary">
                      {skill.description}
                    </p>
                  ) : null}
                </div>
                <span className="shrink-0 font-mono text-2xs text-muted tabular-nums">
                  {skill.file_count} 文件 · {formatBytes(skill.total_bytes)}
                </span>
              </div>
            ))}
          </div>
        </div>
      ) : null}
    </div>
  );
}
