// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import {
  AnswerController,
  type AnswerElement,
  answerLayout,
  elementKey,
  fitsThreeColumns,
  type GroupOptions,
  groupElements,
  isShortValue,
  type LayoutElement,
  needsFullRow,
  type ReadingSurface,
} from '@o-machine/interactive-answers';
import {
  createContext,
  type RefObject,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from 'react';
import { homieBridge } from '@/bridge/client';
import type { ChatPart } from '@/bridge/generated';
import { cn } from '@/design/cn';
import { ExpandDetailIcon, ResetIcon, ZoomInIcon, ZoomOutIcon } from '@/design/icons';
import { Button, Dialog, IconButton, Slider, Switch } from '@/design/primitives';
import { Chart } from './AnswerChart';
import { AnswerChoice, Details } from './AnswerControls';
import { Illustration, Table } from './AnswerFigures';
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
  const [canvas, setCanvas] = useState<'inline' | 'open' | 'zoom'>('inline');
  const expanded = canvas !== 'inline';
  const zoom = canvas === 'zoom';
  const { body, expandedBody, lead, reply, inset, expandable, zoomable } = answerLayout(
    view?.elements ?? [],
    !!editor,
  );
  const resets = !!view && view.reset !== 'hidden';
  const modified = view?.reset === 'modified';
  const showTools = resets || expandable;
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

  function group(
    nodes: AnswerElement[],
    { columns = false, surface = 'message', reserveTools = false }: GroupOptions = {},
  ) {
    return (
      <div
        className={cn(
          'grid min-w-0 gap-3',
          columns &&
            (fitsThreeColumns(nodes)
              ? 'grid-cols-[repeat(auto-fit,minmax(min(100%,6rem),1fr))]'
              : 'grid-cols-[repeat(auto-fit,minmax(min(100%,9rem),1fr))]'),
        )}
      >
        {groupElements(nodes, columns).map((node, position) => {
          const content = render(node, surface);
          if (!content) return null;
          const key = elementKey(node, position);
          return (
            <div
              key={key}
              className={cn(
                'min-w-0',
                columns && needsFullRow(node) && 'col-span-full',
                reserveTools && position === 0 && 'pr-9',
              )}
            >
              {content}
            </div>
          );
        })}
      </div>
    );
  }

  function render(node: LayoutElement, surface: ReadingSurface = 'message') {
    const enlarged = surface === 'canvas';
    const { update } = controller;
    switch (node.type) {
      case 'Stack':
      case 'Grid':
      case 'Row':
        return group(node.children, { columns: node.type !== 'Stack', surface });
      case 'Details':
        return (
          <Details title={node.label}>
            {group(node.children, { surface: enlarged ? 'canvas' : 'details' })}
          </Details>
        );
      case 'Section':
        return (
          <section className="space-y-2">
            <h4 className="font-medium">{node.label}</h4>
            {group(node.children, { surface })}
          </section>
        );
      case 'Heading':
        return <h3 className="text-sm font-semibold leading-snug">{node.text}</h3>;
      case 'Text':
        return <p className="whitespace-pre-wrap select-text">{node.text}</p>;
      case 'Metric':
        return (
          <div className="space-y-0.5">
            <div className="text-xs text-secondary">{node.label}</div>
            <div
              className={cn(
                'font-semibold tracking-tight tabular-nums select-text',
                isShortValue(node.value) ? 'text-xl' : 'text-base',
              )}
            >
              {node.value}
            </div>
          </div>
        );
      case 'Image':
        return (
          <div className="overflow-x-auto">
            <img
              src={view?.images[node.source]}
              alt={node.label}
              className={cn(
                'rounded-md object-contain',
                enlarged && zoom
                  ? 'w-[180%] max-w-none'
                  : enlarged
                    ? 'max-h-[70vh] w-full'
                    : 'max-h-64 w-full',
              )}
            />
          </div>
        );
      case 'Chart':
        return <Chart chart={node} surface={surface} />;
      case 'Diagram':
      case 'Drawing':
        return <Illustration figure={node} update={update} zoom={enlarged && zoom} />;
      case 'Table':
        return <Table table={node} preview={surface === 'message'} />;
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
        return <AnswerChoice choice={node} update={update} />;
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

  if (view && !failed && !reply && !body.length && !lead && !resets) return null;
  const reset = resets && (
    <div
      className={cn(
        'size-8 shrink-0 motion-safe:transition-opacity',
        !modified && 'pointer-events-none opacity-0',
      )}
      aria-hidden={!modified}
    >
      <IconButton
        label={label('reset')}
        disabled={!modified || busy || failed}
        className="text-secondary focus-visible:bg-wash-hover"
        onClick={() => controller.update({ type: 'reset' })}
      >
        <ResetIcon weight="bold" className="size-4" />
      </IconButton>
    </div>
  );
  const recovery = failed && (
    <div className="flex items-center justify-between gap-2 text-xs text-secondary">
      {label(view ? 'changed' : 'unavailable')}
      <Button variant="ghost" size="sm" onClick={controller.open}>
        {label('retry')}
      </Button>
    </div>
  );
  return (
    <div
      ref={panel}
      data-interactive-answer=""
      className={cn(
        'relative mt-2 w-full max-w-lg space-y-2 text-sm break-words text-primary',
        view && inset && 'rounded-lg bg-wash px-3 py-2.5',
      )}
    >
      {!view && !failed && (
        <div role="status" aria-label={label('loading')} className="flex h-8 items-center">
          <div className="h-1.5 w-20 rounded-pill bg-wash-hover motion-safe:animate-pulse" />
        </div>
      )}
      {(showTools || lead) && (
        <div
          className={cn(
            'flex items-center gap-1',
            !lead && !expandable && 'absolute top-2.5 right-2 z-10',
          )}
        >
          {lead && <div className="min-w-0 flex-1">{render(lead)}</div>}
          <div className="ml-auto flex shrink-0 items-center">
            {reset}
            {expandable && (
              <IconButton
                label={label('expand')}
                className="text-secondary focus-visible:bg-wash-hover"
                onClick={() => setCanvas('open')}
              >
                <ExpandDetailIcon weight="bold" className="size-4" />
              </IconButton>
            )}
          </div>
        </div>
      )}
      {body.length > 0 && group(body, { reserveTools: !lead && !expandable && resets })}
      {recovery}
      {reply && !failed && render(reply)}
      {expanded && (
        <Dialog
          open
          onOpenChange={(open) => setCanvas(open ? 'open' : 'inline')}
          title={lead?.type === 'Heading' ? lead.text : label('expanded')}
          closeLabel={label('close')}
          layer="elevated"
          className="w-[min(820px,calc(100%-24px))]"
        >
          <div
            data-interactive-answer=""
            className="mx-auto max-w-3xl space-y-3 text-sm break-words text-primary"
          >
            {(resets || zoomable || lead?.type === 'Metric') && (
              <div className="flex items-center justify-between">
                <div className="min-w-0 flex-1">{lead?.type === 'Metric' && render(lead)}</div>
                {reset}
                {zoomable && (
                  <IconButton
                    label={label(zoom ? 'zoomOut' : 'zoomIn')}
                    onClick={() => setCanvas(zoom ? 'open' : 'zoom')}
                    className="text-secondary focus-visible:bg-wash-hover"
                  >
                    {zoom ? (
                      <ZoomOutIcon weight="bold" className="size-4" />
                    ) : (
                      <ZoomInIcon weight="bold" className="size-4" />
                    )}
                  </IconButton>
                )}
              </div>
            )}
            {group(expandedBody, { surface: 'canvas' })}
            {recovery}
          </div>
        </Dialog>
      )}
    </div>
  );
}
