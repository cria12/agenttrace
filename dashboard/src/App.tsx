import { useEffect, useMemo, useState } from 'react'
import type { Session, TraceEvent } from './api'
import { DiffViewer } from './components/DiffViewer'
import { Header } from './components/Header'
import { LiveActivity } from './components/LiveActivity'
import { RestoreDialog } from './components/RestoreDialog'
import { StatCards } from './components/StatCards'
import { Timeline } from './components/Timeline'
import { useTrace } from './useTrace'

const isFileEvent = (e: TraceEvent) => e.file_path !== null && e.type.startsWith('file_')

export default function App() {
  const trace = useTrace()
  const [now, setNow] = useState(() => Date.now())
  const [selectedId, setSelectedId] = useState<number | null>(null)
  const [restoring, setRestoring] = useState<Session | null>(null)

  // Relógio dos tempos relativos: 1 s com agente rodando (cronômetro ao vivo), 5 s parado.
  // Com a aba escondida não renderiza nada.
  const hasActive = trace.sessions.some((s) => s.status === 'active')
  useEffect(() => {
    const id = setInterval(() => {
      if (document.visibilityState === 'visible') setNow(Date.now())
    }, hasActive ? 1000 : 5000)
    return () => clearInterval(id)
  }, [hasActive])

  const sessions = useMemo(() => new Map(trace.sessions.map((s) => [s.id, s])), [trace.sessions])

  // Sem seleção explícita, mostra a alteração de arquivo mais recente.
  const selected = useMemo(
    () =>
      (selectedId !== null ? trace.events.find((e) => e.id === selectedId) : undefined) ??
      trace.events.find(isFileEvent) ??
      null,
    [trace.events, selectedId],
  )

  return (
    <div className="flex min-h-dvh flex-col">
      <Header
        health={trace.health}
        conn={trace.conn}
        updatedAt={trace.updatedAt}
        lastEventAt={trace.lastEventAt}
        activity={trace.activity}
        now={Math.max(now, trace.lastEventAt ?? 0)}
      />

      <main className="mx-auto flex w-full max-w-[1440px] flex-1 flex-col gap-5 px-6 py-7">
        {trace.online === false && (
          <div className="flex items-center gap-3 rounded-2xl border border-bad/30 bg-bad/[0.08] px-5 py-3.5 text-sm animate-fade-in">
            <span className="size-2 rounded-full bg-bad" />
            <span className="text-fg">{trace.error}</span>
            <code className="ml-auto hidden rounded-md border border-line bg-sunken px-2 py-0.5 font-mono text-xs text-muted sm:block">
              ianinja-agenttrace serve
            </code>
          </div>
        )}

        <StatCards metrics={trace.metrics} />

        <LiveActivity sessions={trace.sessions} events={trace.events} now={Math.max(now, trace.lastEventAt ?? 0)} />

        <div className="grid min-h-[560px] flex-1 grid-cols-1 gap-5 lg:h-[calc(100dvh-15rem)] lg:grid-cols-[minmax(320px,400px)_1fr]">
          <Timeline
            events={trace.events}
            sessions={sessions}
            fresh={trace.fresh}
            selectedId={selected?.id ?? null}
            onSelect={(e) => setSelectedId(e.id)}
            loading={trace.online === null}
          />
          <DiffViewer
            event={selected && isFileEvent(selected) ? selected : null}
            session={selected ? sessions.get(selected.session_id) : undefined}
            onRestore={setRestoring}
          />
        </div>
      </main>

      {restoring && (
        <RestoreDialog session={restoring} onClose={() => setRestoring(null)} onDone={() => void trace.refresh()} />
      )}
    </div>
  )
}
