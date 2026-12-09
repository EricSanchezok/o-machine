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
        <Dialog.Backdrop className="fixed inset-0 z-50 bg-subtle backdrop-blur-xs" />
        <Dialog.Popup
          aria-label="Homie Command Palette"
          className="fixed top-14 left-1/2 z-50 w-full max-w-sm -translate-x-1/2 overflow-hidden rounded-lg border border-border-strong bg-elevated shadow-panel outline-none"
        >
          <Command label="Homie Commands" className="flex flex-col">
            <Command.Input
              autoFocus
              placeholder="Type a command or jump to a view..."
              className="h-10 w-full border-b border-border-subtle bg-transparent px-3 text-sm text-primary placeholder:text-muted outline-none"
            />
            <Command.List className="max-h-64 overflow-y-auto p-1.5">
              <Command.Empty className="py-6 text-center text-xs text-muted">
                No matching commands.
              </Command.Empty>
              {groups.map((group) => (
                <Command.Group
                  key={group}
                  heading={group}
                  className="mb-1 text-xs font-medium text-muted [&_[cmdk-group-heading]]:px-2 [&_[cmdk-group-heading]]:py-1"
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
                        className="flex cursor-pointer items-center justify-between rounded-sm px-2 py-1.5 text-sm text-primary outline-none data-[selected=true]:bg-hover"
                      >
                        <span className="flex items-center gap-2">
                          {item.icon ? <span className="text-muted">{item.icon}</span> : null}
                          <span>{item.label}</span>
                        </span>
                        {item.shortcut ? (
                          <kbd className="rounded-sm border border-border-subtle bg-subtle px-1.5 py-0.5 font-mono text-xs text-muted">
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
