import { isValidElement, type MouseEvent, memo, type ReactNode } from 'react';
import { type Components, Streamdown } from 'streamdown';
import { homieBridge, isTauriRuntime } from '@/bridge/client';
import { useCopyFeedback } from '@/design/clipboard';
import { CheckIcon, CopyIcon } from '@/design/icons';

function extractTextContent(node: ReactNode): string {
  if (typeof node === 'string' || typeof node === 'number') {
    return String(node);
  }
  if (Array.isArray(node)) {
    return node.map(extractTextContent).join('');
  }
  if (isValidElement<{ children?: ReactNode }>(node)) {
    return extractTextContent(node.props.children);
  }
  return '';
}

function extractCodeLanguage(children: ReactNode): string {
  if (isValidElement<{ className?: string }>(children)) {
    const cls = children.props.className ?? '';
    const match = /language-([a-zA-Z0-9_+-]+)/.exec(cls);
    if (match?.[1]) return match[1].toLowerCase();
  }
  return '';
}

function CodeBlockPre({ children }: { children?: ReactNode }) {
  const { copied, copy } = useCopyFeedback();
  const lang = extractCodeLanguage(children);
  const rawText = extractTextContent(children).replace(/\n$/, '');

  return (
    <div className="homie-code-block my-3 overflow-hidden rounded-sm bg-wash first:mt-0 last:mb-0">
      <div className="flex items-center justify-between border-b border-hairline px-3 py-1.5">
        <span className="font-mono text-2xs text-muted select-none">{lang || 'text'}</span>
        <button
          type="button"
          aria-label="复制代码"
          onClick={() => void copy(rawText)}
          className="inline-flex cursor-pointer items-center gap-1 rounded-sm px-1.5 py-0.5 text-2xs text-muted transition-colors outline-none hover:bg-wash-hover hover:text-primary"
        >
          {copied ? <CheckIcon className="h-3 w-3 text-ok" /> : <CopyIcon className="h-3 w-3" />}
          <span>{copied ? '已复制' : '复制'}</span>
        </button>
      </div>
      <pre className="homie-scroll m-0 overflow-x-auto bg-transparent px-3.5 py-2.5 font-mono text-xs leading-relaxed text-primary">
        {children}
      </pre>
    </div>
  );
}

function parseSafeExternalHref(href?: string): string | null {
  if (!href) return null;
  const trimmed = href.trim();
  if (!trimmed) return null;
  try {
    const parsed = new URL(trimmed);
    if (
      (parsed.protocol === 'http:' || parsed.protocol === 'https:') &&
      parsed.hostname.length > 0
    ) {
      return parsed.toString();
    }
    return null;
  } catch {
    return null;
  }
}

function ExternalLink({ href, children }: { href?: string; children?: ReactNode }) {
  const safeHref = parseSafeExternalHref(href);
  if (!safeHref) {
    return <span className="text-secondary">{children}</span>;
  }

  function handleClick(ev: MouseEvent<HTMLAnchorElement>) {
    if (!isTauriRuntime()) return;
    ev.preventDefault();
    if (safeHref) {
      void homieBridge.openExternalUrl(safeHref);
    }
  }

  return (
    <a
      href={safeHref}
      target="_blank"
      rel="noopener noreferrer"
      onClick={handleClick}
      className="text-accent underline underline-offset-2"
    >
      {children}
    </a>
  );
}

function MarkdownImage({ src, alt }: { src?: string; alt?: string }) {
  const safeHref = parseSafeExternalHref(src);
  const trimmedAlt = alt?.trim();
  const label = trimmedAlt && trimmedAlt.length > 0 ? trimmedAlt : '查看外部图片';

  if (!safeHref) {
    return (
      <span className="inline-flex items-center rounded-sm bg-wash px-1.5 py-0.5 text-xs text-muted">
        {trimmedAlt ? `[图片：${trimmedAlt}]` : '[图片已拦截]'}
      </span>
    );
  }

  return (
    <ExternalLink href={safeHref}>
      <span className="inline-flex items-center rounded-sm bg-wash px-1.5 py-0.5 text-xs">
        [图片：{label}]
      </span>
    </ExternalLink>
  );
}

const MARKDOWN_COMPONENTS: Components = {
  h1: ({ children }) => (
    <h1 className="mt-4 mb-2 text-md font-semibold text-primary first:mt-0">{children}</h1>
  ),
  h2: ({ children }) => (
    <h2 className="mt-3.5 mb-1.5 text-base font-semibold text-primary first:mt-0">{children}</h2>
  ),
  h3: ({ children }) => (
    <h3 className="mt-3 mb-1 text-sm font-semibold text-primary first:mt-0">{children}</h3>
  ),
  h4: ({ children }) => (
    <h4 className="mt-2.5 mb-1 text-sm font-medium text-primary first:mt-0">{children}</h4>
  ),
  hr: () => <hr className="my-4 border-0 border-t border-hairline first:mt-0 last:mb-0" />,
  ul: ({ children }) => (
    <ul className="my-2 list-disc space-y-1 pl-5 first:mt-0 last:mb-0">{children}</ul>
  ),
  ol: ({ children }) => (
    <ol className="my-2 list-decimal space-y-1 pl-5 first:mt-0 last:mb-0">{children}</ol>
  ),
  li: ({ children }) => <li className="leading-relaxed">{children}</li>,
  blockquote: ({ children }) => (
    <blockquote className="my-2.5 border-l-2 border-hairline pl-3.5 text-secondary first:mt-0 last:mb-0">
      {children}
    </blockquote>
  ),
  pre: ({ children }) => <CodeBlockPre>{children}</CodeBlockPre>,
  table: ({ children }) => (
    <div className="my-3 overflow-x-auto rounded-md bg-wash/45 first:mt-0 last:mb-0">
      <table className="w-full border-collapse text-left text-xs">{children}</table>
    </div>
  ),
  thead: ({ children }) => (
    <thead className="bg-wash text-2xs font-medium text-secondary">{children}</thead>
  ),
  tbody: ({ children }) => <tbody className="divide-y divide-hairline">{children}</tbody>,
  tr: ({ children }) => <tr>{children}</tr>,
  th: ({ children }) => (
    <th className="px-3 py-2 font-medium whitespace-nowrap text-secondary">{children}</th>
  ),
  td: ({ children }) => <td className="px-3 py-2 align-top text-primary">{children}</td>,
  a: ({ href, children }) => <ExternalLink href={href}>{children}</ExternalLink>,
  img: ({ src, alt }) => (
    <MarkdownImage src={typeof src === 'string' ? src : undefined} alt={alt} />
  ),
};

export interface MarkdownProps {
  children: string;
  isAnimating?: boolean;
}

/**
 * Memoized, fully tokenized Streamdown renderer harmonized across all Homie skins.
 * Kept outside `design/primitives/index.ts` so `PetSurface` never bundles `streamdown`.
 */
export const Markdown = memo(function Markdown({ children, isAnimating = false }: MarkdownProps) {
  return (
    <div className="homie-prose text-base text-primary">
      <Streamdown controls={false} components={MARKDOWN_COMPONENTS} isAnimating={isAnimating}>
        {children}
      </Streamdown>
    </div>
  );
});
