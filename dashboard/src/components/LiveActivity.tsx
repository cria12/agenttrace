import type { Session, TraceEvent } from '../api'
import { agentHue, agentLabel, duration, relative } from '../lib/format'

interface Props {
  sessions: Session[]
  events: TraceEvent[]
  now: number
}

const VERB: Record<string, string> = {
  file_created: 'criou',
  file_modified: 'modificou',
  file_deleted: 'removeu',
  process_spawned: 'executou',
  session_started: 'iniciou',
}

/** Faixa com os agentes rodando agora e a última ação de cada um. */
export function LiveActivity({ sessions, events, now }: Props) {
  const active = sessions.filter((s) => s.status === 'active')
  if (active.length === 0) return null

  return (
    <section aria-label="Agentes em execução" className="flex flex-col gap-2 animate-fade-in">
      {active.map((s) => {
        const last = events.find((e) => e.session_id === s.id && e.type in VERB)
        const hue = agentHue(s.agent_name)
        return (
          <div
            key={s.id}
            className="relative flex items-center gap-3 overflow-hidden rounded-xl border border-ok/25 bg-ok/[0.05] px-4 py-2.5 text-sm"
          >
            {/* Barra "indeterminada" que corre enquanto a sessão está ativa. */}
            <span aria-hidden className="absolute inset-x-0 bottom-0 h-px overflow-hidden">
              <span className="block h-full w-1/3 animate-scan bg-gradient-to-r from-transparent via-ok/70 to-transparent" />
            </span>
            <span className="relative flex size-2 shrink-0">
              <span className="absolute inset-0 rounded-full bg-ok animate-pulse-ring" />
              <span className="relative size-2 rounded-full bg-ok" />
            </span>
            <span className="font-medium" style={{ color: `oklch(0.8 0.12 ${hue})` }}>
              {agentLabel(s.agent_name)}
            </span>
            {s.command && (
              <code className="min-w-0 max-w-[40ch] truncate font-mono text-xs text-muted" title={s.command}>
                {s.command}
              </code>
            )}
            <span className="min-w-0 flex-1 truncate text-xs text-faint">
              {last && (
                <span key={last.id} className="inline-block animate-slide-in rounded px-1">
                  {VERB[last.type]}{' '}
                  <span className="font-mono text-fg/80">{last.file_path ?? last.command ?? ''}</span>{' '}
                  · {relative(last.timestamp, now)}
                </span>
              )}
            </span>
            <span className="shrink-0 font-mono text-xs tabular-nums text-ok">
              {duration(Math.max(0, now - s.started_at))}
            </span>
          </div>
        )
      })}
    </section>
  )
}
