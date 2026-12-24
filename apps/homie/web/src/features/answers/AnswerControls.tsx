// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { type Choice, type Interaction, usesSegments } from '@o-machine/interactive-answers';
import { type ReactNode, useState } from 'react';
import { cn } from '@/design/cn';
import { CaretDownIcon } from '@/design/icons';
import { Button, SegmentedTabs, Select } from '@/design/primitives';

export function AnswerChoice({
  choice,
  disabled,
  update,
}: {
  choice: Choice;
  disabled: boolean;
  update: (event: Interaction) => void;
}) {
  const props = {
    disabled,
    label: choice.label,
    value: choice.value,
    options: choice.options.map((value) => ({ value, label: value })),
    onValueChange: (value: string) => update({ type: 'change', id: choice.id, value }),
  };
  return (
    <div className="flex flex-wrap items-center justify-between gap-2 text-sm">
      <span className="min-w-0 text-secondary">{choice.label}</span>
      {usesSegments(choice) ? (
        <SegmentedTabs {...props} className="max-w-full text-center" />
      ) : (
        <Select {...props} className="max-w-full text-sm focus-visible:bg-wash-hover" />
      )}
    </div>
  );
}

export function Disclosure({
  title,
  expanded,
  toggle,
}: {
  title: string;
  expanded: boolean;
  toggle: () => void;
}) {
  return (
    <Button
      variant="ghost"
      size="sm"
      className="h-auto min-h-8 max-w-full justify-start gap-1 rounded-sm px-1 text-secondary focus-visible:bg-wash-hover"
      aria-expanded={expanded}
      onClick={toggle}
    >
      <span className="min-w-0 text-left">{title}</span>
      <CaretDownIcon
        weight="bold"
        className={cn('size-3 shrink-0 motion-safe:transition-transform', expanded && 'rotate-180')}
      />
    </Button>
  );
}

export function Details({ title, children }: { title: string; children: ReactNode }) {
  const [expanded, setExpanded] = useState(false);
  return (
    <div className="space-y-1">
      <Disclosure title={title} expanded={expanded} toggle={() => setExpanded(!expanded)} />
      {expanded && children}
    </div>
  );
}
