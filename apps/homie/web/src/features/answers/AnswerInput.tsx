// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { type AnswerField, fieldValue, type Interaction } from '@o-machine/interactive-answers';
import { useId, useState } from 'react';
import { Input } from '@/design/primitives/Input';
import { label } from './labels';

export function AnswerInput({
  field,
  disabled,
  update,
}: {
  field: AnswerField;
  disabled: boolean;
  update: (event: Interaction) => void;
}) {
  const inputId = useId();
  const [editing, setEditing] = useState<string>();
  const text = editing ?? String(field.value);
  const valid = fieldValue(field, text) !== undefined;
  return (
    <label htmlFor={inputId} className="block space-y-1">
      <span className="text-xs text-secondary">{field.label}</span>
      <Input
        id={inputId}
        disabled={disabled}
        value={text}
        autoComplete="off"
        maxLength={field.type === 'NumberInput' ? 28 : 512}
        inputMode={field.type === 'NumberInput' ? 'decimal' : 'text'}
        aria-invalid={!valid}
        onChange={(event) => {
          const next = event.target.value;
          setEditing(next);
          const value = fieldValue(field, next);
          if (value !== undefined) update({ type: 'change', id: field.id, value });
        }}
        onBlur={() => setEditing(undefined)}
      />
      {!valid && <span className="text-xs text-err">{label('answerRange')}</span>}
    </label>
  );
}
