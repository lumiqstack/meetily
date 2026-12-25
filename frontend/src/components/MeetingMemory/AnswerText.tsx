'use client';

import { Fragment, useMemo } from 'react';
import { parseAnswer, type AnswerInline } from '@/lib/meeting-memory';

function Inlines({ inlines, onCite }: { inlines: AnswerInline[]; onCite: (index: number) => void }) {
  return (
    <>
      {inlines.map((inline, i) => {
        switch (inline.kind) {
          case 'text':
            return <Fragment key={i}>{inline.text}</Fragment>;
          case 'bold':
            return <strong key={i} className="font-semibold text-gray-900">{inline.text}</strong>;
          case 'cite':
            return (
              <sup key={i} className="ml-0.5 whitespace-nowrap">
                {inline.sources.map((n) => (
                  <button
                    key={n}
                    type="button"
                    onClick={() => onCite(n)}
                    className="mx-px inline-flex h-4 min-w-4 items-center justify-center rounded bg-blue-50 px-1 text-[10px] font-medium text-blue-700 hover:bg-blue-100"
                    title={`Source ${n}`}
                  >
                    {n}
                  </button>
                ))}
              </sup>
            );
          default: {
            const _exhaustive: never = inline;
            return _exhaustive;
          }
        }
      })}
    </>
  );
}

/** An answer with its citations as buttons that point at the sources. */
export function AnswerText({ markdown, sourceCount, onCite }: {
  markdown: string;
  sourceCount: number;
  onCite: (index: number) => void;
}) {
  const blocks = useMemo(() => parseAnswer(markdown, sourceCount), [markdown, sourceCount]);
  return (
    <div className="space-y-2 text-sm leading-relaxed text-gray-800">
      {blocks.map((block, i) => {
        switch (block.kind) {
          case 'paragraph':
            return <p key={i}><Inlines inlines={block.inlines} onCite={onCite} /></p>;
          case 'list': {
            const List = block.ordered ? 'ol' : 'ul';
            return (
              <List key={i} className={block.ordered ? 'list-decimal pl-5 space-y-1' : 'list-disc pl-5 space-y-1'}>
                {block.items.map((item, j) => (
                  <li key={j}><Inlines inlines={item} onCite={onCite} /></li>
                ))}
              </List>
            );
          }
          default: {
            const _exhaustive: never = block;
            return _exhaustive;
          }
        }
      })}
    </div>
  );
}
