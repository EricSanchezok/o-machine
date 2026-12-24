// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import {
  AnswerController,
  type AnswerElement,
  answerLayout,
  elementKey,
  groupPaths,
  type LayoutElement,
  needsFullRow,
} from '@o-machine/interactive-answers';
import {
  createContext,
  type RefObject,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useSyncExternalStore,
} from 'react';
import { homieBridge } from '@/bridge/client';
import type { ChatPart } from '@/bridge/generated';
import { cn } from '@/design/cn';
import { Button, Slider, Switch } from '@/design/primitives';
import { Chart } from './AnswerChart';
import { Diagram, Table } from './AnswerFigures';
import { AnswerInput } from './AnswerInput';
import { CompleteTodo } from './CompleteTodo';
import { label } from './labels';

export type ReplyEditor = { append: (text: string) => void };
type Destination = {
  thread: string;
  session?: string;
  editor: RefObject<ReplyEditor | null> | null;
};

export const AnswerDestination = createContext<Destination | null>(null);

export function MessageAnswer({ message }: { message: { id: string; parts: ChatPart[] } }) {
  const destination = useContext(AnswerDestination);
  const part = message.parts.find((part) => part.type === 'presentation');
  if (!destination?.session || !part) return null;
  const { session, thread, editor } = destination;
  return (
    <AnswerCard
      key={JSON.stringify([session, thread, message.id, part.documentId])}
      session={session}
      thread={thread}
      editor={editor}
      eventId={message.id}
      documentId={part.documentId}
    />
  );
}

function AnswerCard({
  session,
  thread,
  editor,
  eventId,
  documentId,
}: Destination & {
  session: string;
  eventId: string;
  documentId: string;
}) {
  const panel = useRef<HTMLDivElement>(null);
  const controller = useMemo(
    () =>
      new AnswerController({ document_id: documentId, event_id: eventId, thread }, (request) =>
        homieBridge.interactiveAnswer(session, request),
      ),
    [session, thread, eventId, documentId],
  );
  const { view, busy, failed } = useSyncExternalStore(controller.subscribe, controller.getSnapshot);
  const { body, reply } = answerLayout(view?.elements ?? [], !!editor);
  useEffect(() => {
    const node = panel.current;
    if (!node) return;
    const observer = new IntersectionObserver(([entry]) => {
      if (entry?.isIntersecting) {
        observer.disconnect();
        controller.open();
      }
    });
    observer.observe(node);
    return () => observer.disconnect();
  }, [controller]);

  function group(nodes: AnswerElement[], columns = false) {
    return (
      <div
        className={cn(
          'grid min-w-0 gap-3',
          columns && 'grid-cols-[repeat(auto-fit,minmax(min(100%,9rem),1fr))]',
        )}
      >
        {groupPaths(nodes, columns).map((node, position) => {
          const content = render(node);
          if (!content) return null;
          const key = elementKey(node, position);
          return (
            <div
              key={key}
              className={cn('min-w-0', columns && needsFullRow(node) && 'col-span-full')}
            >
              {content}
            </div>
          );
        })}
      </div>
    );
  }

  function render(node: LayoutElement) {
    const { update } = controller;
    switch (node.type) {
      case 'Stack':
      case 'Grid':
      case 'Row':
        return group(node.children, node.type !== 'Stack');
      case 'Section':
        return (
          <section className="space-y-2">
            <h4 className="font-medium">{node.label}</h4>
            {group(node.children)}
          </section>
        );
      case 'Heading':
        return <h3 className="text-base font-semibold">{node.text}</h3>;
      case 'Text':
        return <p className="whitespace-pre-wrap select-text">{node.text}</p>;
      case 'Metric':
        return (
          <div className="space-y-0.5">
            <div className="text-xs text-secondary">{node.label}</div>
            <div className="text-xl font-semibold tabular-nums select-text">{node.value}</div>
          </div>
        );
      case 'Image':
        return (
          <img
            src={view?.images[node.source]}
            alt={node.label}
            className="max-h-64 w-full rounded-md object-contain"
          />
        );
      case 'Chart':
        return <Chart chart={node} />;
      case 'Diagram':
        return <Diagram paths={node.paths} />;
      case 'Table':
        return <Table table={node} />;
      case 'TextInput':
      case 'NumberInput':
        return <AnswerInput field={node} update={update} />;
      case 'Slider':
        return (
          <div>
            <div className="flex items-center justify-between gap-3">
              <span>{node.label}</span>
              <span className="font-semibold text-accent tabular-nums">{node.value}</span>
            </div>
            <Slider
              className="w-full"
              label={node.label}
              min={node.min}
              max={node.max}
              step={node.step}
              value={node.value}
              onValueChange={(value) => update({ type: 'change', id: node.id, value })}
            />
          </div>
        );
      case 'Toggle':
        return (
          <div className="flex items-center justify-between gap-2">
            {node.label}
            <Switch
              checked={node.value}
              label={node.label}
              onCheckedChange={(value) => update({ type: 'change', id: node.id, value })}
            />
          </div>
        );
      case 'Tabs':
      case 'Select':
        return (
          <div className="space-y-1.5">
            <div className="text-xs text-secondary">{node.label}</div>
            <div className="flex flex-wrap gap-1.5">
              {node.options.map((option) => (
                <Button
                  key={option}
                  aria-pressed={option === node.value}
                  className={cn(
                    'h-auto min-h-8 max-w-full whitespace-normal',
                    node.type === 'Tabs' && 'grow',
                  )}
                  variant={option === node.value ? 'primary' : 'soft'}
                  onClick={() => update({ type: 'change', id: node.id, value: option })}
                >
                  {option}
                </Button>
              ))}
            </div>
          </div>
        );
      case 'LocalButton':
        return (
          <Button
            disabled={failed}
            className="h-auto min-h-8 max-w-full whitespace-normal"
            onClick={() => update({ type: 'press', id: node.id })}
          >
            {node.label}
          </Button>
        );
      case 'Continue':
        return (
          <Button
            disabled={busy || failed}
            variant="primary"
            onClick={() => editor?.current?.append(node.message)}
          >
            {label('continue')}
          </Button>
        );
      case 'CompleteTodo':
        return editor && !failed ? <CompleteTodo session={session} target={node} /> : null;
    }
  }

  if (view && !failed && !reply && !body.length && view.reset === 'hidden') return null;
  const continueAction = reply && render(reply);
  return (
    <div
      ref={panel}
      data-interactive-answer=""
      className="mt-1.5 w-full max-w-md space-y-2 rounded-xl bg-wash px-4 py-3 text-sm break-words text-primary"
    >
      {body.length > 0 && group(body)}
      {!view && !failed && (
        <div className="min-h-10 text-xs text-secondary">{label('loading')}</div>
      )}
      {failed ? (
        <div className="flex items-center justify-between gap-2 text-xs text-muted">
          {label(view ? 'changed' : 'unavailable')}
          <Button size="sm" onClick={controller.open}>
            {label('retry')}
          </Button>
        </div>
      ) : (
        view &&
        (continueAction || view.reset !== 'hidden') && (
          <div className="flex flex-wrap items-center gap-2">
            {continueAction}
            {view.reset !== 'hidden' && (
              <Button
                size="sm"
                variant="ghost"
                disabled={busy || view.reset === 'initial'}
                onClick={() => controller.update({ type: 'reset' })}
              >
                {label('reset')}
              </Button>
            )}
          </div>
        )
      )}
    </div>
  );
}
