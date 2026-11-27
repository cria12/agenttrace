import type { Health } from '../api'
import { relative } from '../lib/format'
import type { Connection } from '../useTrace'

interface Props {
  health: Health | null
  conn: Connection
  updatedAt: number | null
  lastEventAt: number | null
  activity: number[]
  now: number
}

const STATUS: Record<Connection, { label: string; dot: string; text: string; ring: boolean }> = {
  connecting: { label: 'Conectando', dot: 'bg-faint', text: 'text-muted', ring: false },
  live: { label: 'Ao vivo', dot: 'bg-accent', text: 'text-accent', ring: true },
  reconnecting: { label: 'Reconectando', dot: 'bg-warn', text: 'text-warn', ring: true },
  offline: { label: 'Offline', dot: 'bg-bad', text: 'text-bad', ring: false },
}

export function Header({ health, conn, updatedAt, lastEventAt, activity, now }: Props) {
  const status = STATUS[conn]
  const busy = lastEventAt !== null && now - lastEventAt < 4000

  return (
    <header className="sticky top-0 z-20 border-b border-line bg-canvas/80 backdrop-blur-xl">
      <div className="mx-auto flex h-16 max-w-[1440px] items-center gap-4 px-6">
        <div className="flex items-center gap-3">
          <Logo />
          <div className="flex items-baseline gap-2">
            <span className="text-[13px] font-medium tracking-tight text-muted">IA Ninja</span>
            <span className="text-faint">/</span>
            <h1 className="text-[15px] font-semibold tracking-tight text-fg">AgentTrace</h1>
          </div>
        </div>

        <div
          className={`ml-1 flex items-center gap-2 rounded-full border bg-surface/70 px-3 py-1 transition-colors duration-500 ${status.text} ${
            busy ? 'border-accent/50' : 'border-line'
          }`}
          role="status"
          aria-live="polite"
          title={conn === 'live' ? 'Conectado por SSE: as mudanças aparecem na hora' : undefined}
        >
          <span className="relative flex size-2">
            {status.ring && <span className={`absolute inset-0 rounded-full ${status.dot} animate-pulse-ring`} />}
            {/* Remonta a cada evento para disparar o "blip". */}
            {lastEventAt !== null && conn === 'live' && (
              <span key={lastEventAt} className={`absolute inset-0 rounded-full ${status.dot} animate-blip`} />
            )}
            <span className={`relative size-2 rounded-full ${status.dot}`} />
          </span>
          <span className="text-xs font-medium">{status.label}</span>
          {conn === 'live' && <Sparkline data={activity} />}
        </div>

        <div className="ml-auto flex items-center gap-4 text-xs text-muted">
          {health?.project && (
            <span className="hidden items-center gap-1.5 font-mono sm:flex" title={health.root}>
              <FolderIcon />
              {health.project}
            </span>
          )}
          {(lastEventAt ?? updatedAt) && (
            <span className="hidden tabular-nums md:inline">
              {lastEventAt ? 'último evento' : 'atualizado'} {relative((lastEventAt ?? updatedAt)!, now)}
            </span>
          )}
          {health && (
            <kbd className="rounded-md border border-line bg-surface/70 px-1.5 py-0.5 font-mono text-[11px] text-accent/80">
              v{health.version}
            </kbd>
          )}
        </div>
      </div>
    </header>
  )
}

/** Eventos nos últimos 60 s (barras de 2 s). Escala pela maior barra, mínimo 4. */
function Sparkline({ data }: { data: number[] }) {
  const max = Math.max(4, ...data)
  const total = data.reduce((a, b) => a + b, 0)
  return (
    <span
      className="ml-0.5 flex h-3.5 items-end gap-px border-l border-line pl-2"
      title={`${total} eventos no último minuto`}
      aria-label={`${total} eventos no último minuto`}
    >
      {data.map((n, i) => (
        <span
          key={i}
          className={`w-[2px] origin-bottom rounded-full transition-[height] duration-500 ease-out ${
            n > 0 ? 'bg-accent/85' : 'bg-line-strong'
          }`}
          style={{ height: n > 0 ? `${Math.max(25, (n / max) * 100)}%` : '2px' }}
        />
      ))}
    </span>
  )
}

function Logo() {
  return (
    <div className="grid size-8 place-items-center rounded-[10px] border border-accent/25 bg-primary shadow-[inset_0_1px_0_rgb(255_255_255/0.08)]">
      <svg viewBox="0 0 16 16" className="size-4" fill="none" aria-hidden>
        <path
          d="M1.5 8h3l1.5-4 3 8 1.5-4h4"
          stroke="url(#g)"
          strokeWidth="1.6"
          strokeLinecap="round"
          strokeLinejoin="round"
        />
        <defs>
          <linearGradient id="g" x1="0" y1="0" x2="16" y2="0">
            <stop stopColor="#d6e2c4" />
            <stop offset="1" stopColor="#9cb080" />
          </linearGradient>
        </defs>
      </svg>
    </div>
  )
}

function FolderIcon() {
  return (
    <svg viewBox="0 0 16 16" className="size-3.5" fill="none" stroke="currentColor" strokeWidth="1.4" aria-hidden>
      <path d="M2 4.5A1.5 1.5 0 0 1 3.5 3h2.6l1.4 1.5h5A1.5 1.5 0 0 1 14 6v5.5a1.5 1.5 0 0 1-1.5 1.5h-9A1.5 1.5 0 0 1 2 11.5z" />
    </svg>
  )
}
