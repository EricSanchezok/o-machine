import { Dialog } from '@base-ui/react/dialog';
import { Command } from 'cmdk';
import type { ReactNode } from 'react';

export interface CommandItemSpec {
  id: string;
  label: string;
  group: string;
  shortcut?: string;
  icon?: ReactNode;
  onSelect: () => void;
}

export interface CommandMenuProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  items: CommandItemSpec[];
}

export function CommandMenu({ open, onOpenChange, items }: CommandMenuProps) {
  const groups = Array.from(new Set(items.map((item) => item.group)));

  return (
    <Dialog.Root open={open} onOpenChange={onOpenChange}>
      <Dialog.Portal>
        <Dialog.Backdrop className="fixed inset-0 z-50 bg-scrim transition-opacity duration-150 ease-out data-[ending-style]:opacity-0 data-[starting-style]:opacity-0" />
        <Dialog.Popup
          aria-label="Homie 命令面板"
          className="fixed top-14 left-1/2 z-50 w-[calc(100%-2.5rem)] max-w-sm -translate-x-1/2 overflow-hidden rounded-lg bg-floating shadow-popover backdrop-blur-2xl outline-none transition-[transform,opacity] duration-150 ease-out data-[ending-style]:scale-95 data-[ending-style]:opacity-0 data-[starting-style]:scale-95 data-[starting-style]:opacity-0"
        >
          <Command label="Homie 命令" className="flex flex-col">
            <Command.Input
              autoFocus
              placeholder="搜索指令…"
              className="h-11 w-full bg-transparent px-4 text-sm text-primary placeholder:text-muted outline-none"
            />
            <Command.List className="homie-scroll max-h-64 overflow-y-auto px-2 pb-2">
              <Command.Empty className="py-6 text-center text-xs text-muted">
                无匹配项
              </Command.Empty>
              {groups.map((group) => (
                <Command.Group
                  key={group}
                  heading={group}
                  className="mb-1 text-2xs font-medium text-muted [&_[cmdk-group-heading]]:px-2.5 [&_[cmdk-group-heading]]:py-1"
                >
                  {items
                    .filter((item) => item.group === group)
                    .map((item) => (
                      <Command.Item
                        key={item.id}
                        value={`${item.group} ${item.label}`}
                        onSelect={() => {
                          item.onSelect();
                          onOpenChange(false);
                        }}
                        className="flex cursor-pointer items-center justify-between rounded-sm px-2.5 py-2 text-sm text-primary outline-none transition-colors data-[selected=true]:bg-wash"
                      >
                        <span className="flex items-center gap-2.5">
                          {item.icon ? <span className="text-muted">{item.icon}</span> : null}
                          <span>{item.label}</span>
                        </span>
                        {item.shortcut ? (
                          <kbd className="rounded-pill bg-wash px-2 py-0.5 font-mono text-2xs text-muted">
                            {item.shortcut}
                          </kbd>
                        ) : null}
                      </Command.Item>
                    ))}
                </Command.Group>
              ))}
            </Command.List>
          </Command>
        </Dialog.Popup>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
