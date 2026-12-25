'use client';

import { Suspense, useCallback, useEffect, useMemo, useRef, useState, type KeyboardEvent } from 'react';
import { useRouter, useSearchParams } from 'next/navigation';
import { format, parseISO } from 'date-fns';
import { FileText, Loader2, MessageSquareText, Mic, Send, Sparkles, Square, Trash2, X } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { Textarea } from '@/components/ui/textarea';
import { AnswerText } from '@/components/MeetingMemory/AnswerText';
import { useConfig } from '@/contexts/ConfigContext';
import {
  askMeetings,
  cancelAskMeetings,
  formatClock,
  parseStoredTurns,
  SCOPE_PRESETS,
  scopeForPreset,
  type AskAnswer,
  type AskScope,
  type AskSource,
  type ScopePresetId,
} from '@/lib/meeting-memory';
import { cn } from '@/lib/utils';

type Turn =
  | { id: string; question: string; status: 'pending' }
  | { id: string; question: string; status: 'answered'; answer: AskAnswer }
  | { id: string; question: string; status: 'failed'; error: string }
  | { id: string; question: string; status: 'stopped' };

const STORAGE_KEY = 'meetily.ask.turns';

const SUGGESTIONS = [
  'What did we decide about the migration?',
  'What open action items came up this week?',
  'Who is working on the client workshop?',
  '¿Qué acordamos en la última revisión?',
];

/** Answered turns survive a visit to a cited meeting; nothing else is kept. */
function loadTurns(): Turn[] {
  try {
    return parseStoredTurns(sessionStorage.getItem(STORAGE_KEY));
  } catch {
    return [];
  }
}

function saveTurns(turns: Turn[]) {
  try {
    sessionStorage.setItem(STORAGE_KEY, JSON.stringify(turns.filter((t) => t.status === 'answered')));
  } catch {
    // Storage is a convenience only.
  }
}

function newId(): string {
  return typeof crypto !== 'undefined' && 'randomUUID' in crypto
    ? crypto.randomUUID()
    : `${Date.now()}-${Math.random().toString(36).slice(2)}`;
}

function SourceCard({ source, cited, highlighted, onOpen }: {
  source: AskSource;
  cited: boolean;
  highlighted: boolean;
  onOpen: () => void;
}) {
  return (
    <button
      type="button"
      id={`source-${source.index}`}
      onClick={onOpen}
      className={cn(
        'w-full text-left rounded-lg border p-3 transition-colors hover:bg-gray-50',
        cited ? 'border-gray-200 bg-white' : 'border-dashed border-gray-200 bg-gray-50/50',
        highlighted && 'ring-2 ring-blue-400'
      )}
    >
      <div className="flex items-center gap-2 text-xs text-gray-500">
        <span className="inline-flex h-5 min-w-5 items-center justify-center rounded bg-gray-100 px-1 font-medium text-gray-700 tabular-nums">
          {source.index}
        </span>
        <span className="font-medium text-gray-900 truncate">{source.title}</span>
        <span className="flex-shrink-0">{format(parseISO(source.date), 'd MMM yyyy')}</span>
        <span className="ml-auto flex-shrink-0 inline-flex items-center gap-1">
          {source.kind === 'summary' ? <FileText className="w-3.5 h-3.5" /> : <Mic className="w-3.5 h-3.5" />}
          {source.kind === 'summary'
            ? 'Summary'
            : source.at_seconds !== null
              ? `Transcript ${formatClock(source.at_seconds)}`
              : 'Transcript'}
        </span>
      </div>
      <p className="mt-1.5 text-sm text-gray-600 whitespace-pre-line line-clamp-4">{source.excerpt}</p>
    </button>
  );
}

function AnsweredTurn({ answer, onOpenMeeting }: { answer: AskAnswer; onOpenMeeting: (id: string) => void }) {
  const [highlight, setHighlight] = useState<number | null>(null);
  const [showAll, setShowAll] = useState(false);
  const cited = useMemo(() => new Set(answer.cited), [answer.cited]);
  const citedSources = answer.cited
    .map((n) => answer.sources.find((s) => s.index === n))
    .filter((s): s is AskSource => s !== undefined);
  const otherSources = answer.sources.filter((s) => !cited.has(s.index));

  const showSource = (index: number) => {
    if (!cited.has(index)) setShowAll(true);
    setHighlight(index);
    requestAnimationFrame(() => {
      document.getElementById(`source-${index}`)?.scrollIntoView({ behavior: 'smooth', block: 'nearest' });
    });
  };

  return (
    <div className="space-y-3">
      <AnswerText markdown={answer.answer} sourceCount={answer.sources.length} onCite={showSource} />
      {answer.sources.length > 0 && (
        <div className="space-y-2">
          {citedSources.map((source) => (
            <SourceCard
              key={source.index}
              source={source}
              cited
              highlighted={highlight === source.index}
              onOpen={() => onOpenMeeting(source.meeting_id)}
            />
          ))}
          {otherSources.length > 0 && (
            showAll ? (
              otherSources.map((source) => (
                <SourceCard
                  key={source.index}
                  source={source}
                  cited={false}
                  highlighted={highlight === source.index}
                  onOpen={() => onOpenMeeting(source.meeting_id)}
                />
              ))
            ) : (
              <button type="button" className="text-xs text-gray-500 hover:text-gray-800" onClick={() => setShowAll(true)}>
                {citedSources.length === 0 ? 'Show' : `Show ${otherSources.length} more`} {otherSources.length === 1 ? 'source' : 'sources'} that were read
              </button>
            )
          )}
        </div>
      )}
      <p className="text-xs text-gray-400">
        Read {answer.sources.length} {answer.sources.length === 1 ? 'source' : 'sources'} from {answer.meetings_in_scope}{' '}
        {answer.meetings_in_scope === 1 ? 'meeting' : 'meetings'} · {answer.model}
      </p>
    </div>
  );
}

function AskPageContent() {
  const router = useRouter();
  const searchParams = useSearchParams();
  const { modelConfig } = useConfig();

  const pinnedIds = useMemo(() => {
    const raw = searchParams.get('meetings');
    return raw ? raw.split(',').filter(Boolean) : [];
  }, [searchParams]);
  const pinnedLabel = searchParams.get('label');

  const [turns, setTurns] = useState<Turn[]>([]);
  const [question, setQuestion] = useState('');
  const [preset, setPreset] = useState<ScopePresetId>('all');
  const [pinned, setPinned] = useState<string[]>([]);
  const pendingId = useRef<string | null>(null);
  const bottomRef = useRef<HTMLDivElement>(null);

  // Arriving with chosen meetings (from a brief) starts a new conversation;
  // otherwise the last one comes back.
  useEffect(() => {
    setPinned(pinnedIds);
    setTurns(pinnedIds.length > 0 ? [] : loadTurns());
  }, [pinnedIds]);

  useEffect(() => {
    saveTurns(turns);
    bottomRef.current?.scrollIntoView({ behavior: 'smooth', block: 'end' });
  }, [turns]);

  // Leaving the page stops a question still being answered.
  useEffect(() => () => {
    if (pendingId.current) void cancelAskMeetings(pendingId.current);
  }, []);

  const pending = turns.some((t) => t.status === 'pending');

  const scope: AskScope = useMemo(
    () => (pinned.length > 0 ? { meeting_ids: pinned } : scopeForPreset(preset, new Date())),
    [pinned, preset]
  );

  const ask = useCallback(async (text: string) => {
    const trimmed = text.trim();
    if (!trimmed || pendingId.current) return;
    const id = newId();
    pendingId.current = id;
    const history = turns.flatMap((t) => (t.status === 'answered' ? [{ question: t.question, answer: t.answer.answer }] : []));
    setTurns((prev) => [...prev, { id, question: trimmed, status: 'pending' }]);
    setQuestion('');
    try {
      const answer = await askMeetings({ askId: id, question: trimmed, history, scope });
      setTurns((prev) => prev.map((t) => (t.id === id && t.status === 'pending' ? { id, question: trimmed, status: 'answered', answer } : t)));
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      setTurns((prev) =>
        prev.map((t) => {
          if (t.id !== id || t.status !== 'pending') return t;
          return /cancel/i.test(message)
            ? { id, question: trimmed, status: 'stopped' }
            : { id, question: trimmed, status: 'failed', error: message };
        })
      );
    } finally {
      pendingId.current = null;
    }
  }, [scope, turns]);

  const stop = useCallback(() => {
    const id = pendingId.current;
    if (!id) return;
    void cancelAskMeetings(id);
    setTurns((prev) => prev.map((t) => (t.id === id && t.status === 'pending' ? { id, question: t.question, status: 'stopped' } : t)));
  }, []);

  const onKeyDown = (event: KeyboardEvent<HTMLTextAreaElement>) => {
    if (event.key === 'Enter' && !event.shiftKey && !event.nativeEvent.isComposing) {
      event.preventDefault();
      void ask(question);
    }
  };

  const openMeeting = (id: string) => router.push(`/meeting-details?id=${encodeURIComponent(id)}`);

  const clearPinned = () => {
    setPinned([]);
    router.replace('/ask');
  };

  const model = modelConfig.provider === 'custom-openai'
    ? (modelConfig.customOpenAIModel ?? modelConfig.model)
    : modelConfig.model;

  return (
    <div className="h-screen flex flex-col">
      <div className="flex-1 min-h-0 overflow-y-auto">
        <div className="max-w-3xl mx-auto px-6 py-6 space-y-6">
          <div className="flex items-start justify-between gap-3">
            <div>
              <h1 className="text-xl font-semibold text-gray-900">Ask your meetings</h1>
              <p className="text-sm text-gray-500">
                Answers come from your summaries and transcripts, written by {modelConfig.provider} · {model}.
              </p>
            </div>
            {turns.length > 0 && (
              <Button variant="ghost" size="sm" onClick={() => setTurns([])} disabled={pending} title="Start over">
                <Trash2 />
                Clear
              </Button>
            )}
          </div>

          {turns.length === 0 && (
            <div className="rounded-xl border border-gray-200 bg-white p-5">
              <p className="text-sm text-gray-600 mb-3">Try a question like:</p>
              <div className="flex flex-wrap gap-2">
                {SUGGESTIONS.map((suggestion) => (
                  <button
                    key={suggestion}
                    type="button"
                    onClick={() => setQuestion(suggestion)}
                    className="px-3 py-1.5 rounded-full border border-gray-200 text-sm text-gray-700 hover:bg-gray-50"
                  >
                    {suggestion}
                  </button>
                ))}
              </div>
            </div>
          )}

          {turns.map((turn) => (
            <div key={turn.id} className="space-y-3">
              <div className="flex justify-end">
                <p className="max-w-[85%] rounded-2xl rounded-br-sm bg-gray-900 text-white px-4 py-2 text-sm whitespace-pre-wrap">
                  {turn.question}
                </p>
              </div>
              <div className="flex gap-3">
                <Sparkles className="w-5 h-5 mt-0.5 flex-shrink-0 text-violet-500" />
                <div className="min-w-0 flex-1">
                  {turn.status === 'pending' && (
                    <p className="flex items-center gap-2 text-sm text-gray-500">
                      <Loader2 className="w-4 h-4 animate-spin" />
                      Reading your meetings…
                    </p>
                  )}
                  {turn.status === 'answered' && <AnsweredTurn answer={turn.answer} onOpenMeeting={openMeeting} />}
                  {turn.status === 'failed' && (
                    <div className="space-y-2">
                      <p className="text-sm text-red-600">{turn.error}</p>
                      <Button size="sm" variant="outline" onClick={() => void ask(turn.question)} disabled={pending}>
                        Try again
                      </Button>
                    </div>
                  )}
                  {turn.status === 'stopped' && <p className="text-sm text-gray-400">Stopped.</p>}
                </div>
              </div>
            </div>
          ))}
          <div ref={bottomRef} />
        </div>
      </div>

      <div className="border-t border-gray-200 bg-white">
        <div className="max-w-3xl mx-auto px-6 py-3 space-y-2">
          <div className="flex flex-wrap items-center gap-1.5">
            {pinned.length > 0 ? (
              <span className="inline-flex items-center gap-1.5 rounded-full border border-blue-200 bg-blue-50 px-2.5 py-1 text-xs text-blue-800">
                <MessageSquareText className="w-3.5 h-3.5" />
                {pinnedLabel ?? `${pinned.length} selected ${pinned.length === 1 ? 'meeting' : 'meetings'}`}
                <button type="button" onClick={clearPinned} title="Ask across all meetings" className="hover:text-blue-950">
                  <X className="w-3.5 h-3.5" />
                </button>
              </span>
            ) : (
              SCOPE_PRESETS.map((p) => (
                <button
                  key={p.id}
                  type="button"
                  aria-pressed={preset === p.id}
                  onClick={() => setPreset(p.id)}
                  className={cn(
                    'px-2.5 py-1 rounded-full border text-xs transition-colors',
                    preset === p.id ? 'border-gray-900 bg-gray-900 text-white' : 'border-gray-200 text-gray-600 hover:bg-gray-50'
                  )}
                >
                  {p.label}
                </button>
              ))
            )}
          </div>
          <div className="flex items-end gap-2">
            <Textarea
              value={question}
              onChange={(event) => setQuestion(event.target.value)}
              onKeyDown={onKeyDown}
              placeholder="Ask about decisions, owners, dates…"
              rows={2}
              className="resize-none"
              autoFocus
            />
            {pending ? (
              <Button variant="outline" onClick={stop} title="Stop">
                <Square />
                Stop
              </Button>
            ) : (
              <Button onClick={() => void ask(question)} disabled={!question.trim()} title="Ask (Enter)">
                <Send />
                Ask
              </Button>
            )}
          </div>
        </div>
      </div>
    </div>
  );
}

export default function AskPage() {
  return (
    <Suspense fallback={<div className="p-6 text-sm text-gray-400">Loading…</div>}>
      <AskPageContent />
    </Suspense>
  );
}
