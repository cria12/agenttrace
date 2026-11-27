import { useMemo, useState } from 'react'
import type { Session, TraceEvent } from '../api'
import { agentColor, agentLabel, dayLabel, hhmm, hhmmss } from '../lib/format'

type Filter = 'all' | 'files' | 'commands'

const FILE_TYPES = new Set(['file_created', 'file_modified', 'file_deleted'])

interface Props {
  events: TraceEvent[]
  sessions: Map<string, Session>
  fresh: Set<number>
  selectedId: number | null
  onSelect: (e: TraceEvent) => void
  loading: boolean
}

export function Timeline({ events, sessions, fresh, selectedId, onSelect, loading }: Props) {
  const [filter, setFilter] = useState<Filter>('all')

  const groups = useMemo(() => {
    const visible = events.filter((e) =>
      filter === 'all' ? true : filter === 'files' ? FILE_TYPES.has(e.type) : !FILE_TYPES.has(e.type),
    )
    const out: { day: string; items: TraceEvent[] }[] = []
    for (const e of visible) {
      const day = dayLabel(e.timestamp)
      const last = out.at(-1)
      if (last?.day === day) last.items.push(e)
      else out.push({ day, items: [e] })
    }
    return out
  }, [events, filter])

  return (
    <section className="card flex min-h-0 flex-col animate-rise [animation-delay:200ms]" aria-label="Timeline">
      <div className="flex items-center justify-between gap-3 border-b border-line px-5 py-3.5">
        <h2 className="text-sm font-semibold text-fg">Timeline</h2>
        <div className="flex rounded-lg border border-line bg-sunken/70 p-0.5 text-xs" role="tablist">
          {(
            [
              ['all', 'Tudo'],
              ['files', 'Arquivos'],
              ['commands', 'Sessões'],
            ] as const
          ).map(([k, label]) => (
            <button
              key={k}
              role="tab"
              aria-selected={filter === k}
              onClick={() => setFilter(k)}
              className={`rounded-md px-2.5 py-1 font-medium transition-colors duration-200 ${
                filter === k ? 'bg-primary text-white shadow-[inset_0_1px_0_rgb(255_255_255/0.08)]' : 'text-muted hover:text-accent'
              }`}
            >
              {label}
            </button>
          ))}
        </div>
      </div>

      <div className="min-h-0 flex-1 overflow-y-auto px-2 py-2">
        {loading && events.length === 0 ? (
          <Skeleton />
        ) : groups.length === 0 ? (
          <Empty />
        ) : (
          groups.map((g) => (
            <div key={g.day}>
              <div className="sticky top-0 z-10 bg-surface/95 px-2.5 pt-2 pb-1 text-[11px] font-medium tracking-wider text-accent/70 uppercase backdrop-blur">
                {g.day}
              </div>
              <ol className="relative">
                {g.items.map((e) => (
                  <Row
                    key={e.id}
                    event={e}
                    session={sessions.get(e.session_id)}
                    fresh={fresh.has(e.id)}
                    selected={selectedId === e.id}
                    onSelect={onSelect}
                  />
                ))}
              </ol>
            </div>
          ))
        )}
      </div>
    </section>
  )
}

function Row({
  event: e,
  session,
  fresh,
  selected,
  onSelect,
}: {
  event: TraceEvent
  session: Session | undefined
  fresh: boolean
  selected: boolean
  onSelect: (e: TraceEvent) => void
}) {
  const d = describe(e)
  const agent = agentLabel(session?.agent_name)
  const color = agentColor(session?.agent_name)
  return (
    <li className={fresh ? 'animate-slide-in' : undefined}>
      <button
        onClick={() => onSelect(e)}
        aria-current={selected || undefined}
        className={`group grid w-full grid-cols-[3rem_1fr] items-start gap-3 rounded-lg px-2.5 py-2 text-left transition-colors duration-200 ${
          selected ? 'bg-primary/35 ring-1 ring-secondary/60' : 'hover:bg-raised/70'
        }`}
      >
        <time
          dateTime={e.timestamp_utc}
          title={hhmmss(e.timestamp)}
          className="pt-px font-mono text-xs text-faint tabular-nums group-hover:text-muted"
        >
          {hhmm(e.timestamp)}
        </time>
        <div className="min-w-0">
          <div className="flex items-center gap-2">
            <span
              className="grid size-4 shrink-0 place-items-center rounded text-[9px] font-semibold text-canvas"
              style={{ background: color }}
              aria-hidden
            >
              {agent.charAt(0)}
            </span>
            <span className="truncate text-[13px] font-medium">{agent}</span>
            {fresh && <span className="size-1.5 rounded-full bg-accent animate-fresh-dot" aria-label="novo" />}
          </div>
          <div className="mt-0.5 flex min-w-0 items-baseline gap-1.5 pl-6 text-[13px]">
            <span className={`shrink-0 ${d.tone}`}>{d.verb}</span>
            {d.subject && (
              <span className="truncate font-mono text-xs text-muted group-hover:text-fg" title={d.subject}>
                {d.subject}
              </span>
            )}
          </div>
        </div>
      </button>
    </li>
  )
}

function describe(e: TraceEvent): { verb: string; subject: string | null; tone: string } {
  const p = (e.payload ?? {}) as Record<string, unknown>
  switch (e.type) {
    case 'file_created':
      return { verb: 'Created:', subject: e.file_path, tone: 'text-ok' }
    case 'file_modified':
      return { verb: 'Modified:', subject: e.file_path, tone: 'text-warn' }
    case 'file_deleted':
      return { verb: 'Deleted:', subject: e.file_path, tone: 'text-bad' }
    case 'session_started':
      return { verb: 'Sessão iniciada', subject: null, tone: 'text-muted' }
    case 'process_spawned':
      return { verb: 'Executou:', subject: e.command, tone: 'text-muted' }
    case 'process_exited': {
      const code = typeof p.exit_code === 'number' ? p.exit_code : null
      return code === 0
        ? { verb: 'Finalizou', subject: 'exit 0', tone: 'text-ok' }
        : { verb: 'Falhou', subject: code === null ? 'sinal' : `exit ${code}`, tone: 'text-bad' }
    }
    case 'interrupted':
      return { verb: 'Interrompido', subject: 'Ctrl-C', tone: 'text-warn' }
    case 'error':
      return { verb: 'Erro:', subject: typeof e.payload === 'string' ? e.payload : JSON.stringify(e.payload), tone: 'text-bad' }
    case 'restore_completed':
      return { verb: 'Restore concluído', subject: null, tone: 'text-accent' }
    default:
      return { verb: e.type, subject: e.file_path ?? e.command, tone: 'text-muted' }
  }
}

function Skeleton() {
  return (
    <div className="space-y-3 p-2" aria-hidden>
      {Array.from({ length: 6 }, (_, i) => (
        <div key={i} className="grid grid-cols-[3rem_1fr] gap-3">
          <div className="h-3 w-9 animate-pulse rounded bg-raised" />
          <div className="space-y-1.5">
            <div className="h-3 w-24 animate-pulse rounded bg-raised" />
            <div className="h-3 w-48 animate-pulse rounded bg-raised/70" />
          </div>
        </div>
      ))}
    </div>
  )
}

function Empty() {
  return (
    <div className="grid place-items-center px-6 py-16 text-center">
      <p className="text-sm text-muted">Nenhum evento ainda.</p>
      <p className="mt-1 text-xs text-faint">
        Rode um agente com <code className="font-mono text-muted">ianinja-agenttrace run "claude"</code>
      </p>
    </div>
  )
}
