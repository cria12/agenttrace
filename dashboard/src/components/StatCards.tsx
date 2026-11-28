import { useEffect, useRef, useState, type ReactNode } from 'react'
import type { Metrics } from '../api'
import { duration, nf } from '../lib/format'

interface Card {
  label: string
  value: number | null
  hint: ReactNode
  icon: ReactNode
  live?: boolean
}

export function StatCards({ metrics }: { metrics: Metrics | null }) {
  const m = metrics
  const active = m?.sessions.by_status.active ?? null
  const cards: Card[] = [
    {
      label: 'Agentes ativos',
      value: active,
      live: (active ?? 0) > 0,
      hint: m ? `${nf.format(m.sessions.total)} sessões no total` : '—',
      icon: <IconAgent />,
    },
    {
      label: 'Arquivos alterados',
      value: m?.files.distinct_files ?? null,
      hint: m
        ? `${nf.format(m.files.change_events)} ${m.files.change_events === 1 ? 'mudança registrada' : 'mudanças registradas'}`
        : '—',
      icon: <IconFile />,
    },
    {
      label: 'Comandos executados',
      value: m ? (m.events.by_type.process_spawned ?? m.sessions.total) : null,
      hint: m ? `média ${duration(m.sessions.avg_duration_ms)}` : '—',
      icon: <IconTerminal />,
    },
    {
      label: 'Eventos',
      value: m?.events.total ?? null,
      hint: m ? `${nf.format(m.snapshots.total)} snapshots` : '—',
      icon: <IconPulse />,
    },
  ]

  return (
    <section aria-label="Métricas" className="grid grid-cols-2 gap-3 lg:grid-cols-4">
      {cards.map((c, i) => (
        <article
          key={c.label}
          style={{ animationDelay: `${i * 70}ms` }}
          className="glass lift group relative animate-rise overflow-hidden p-5"
        >
          <div
            aria-hidden
            className="pointer-events-none absolute -top-12 -right-12 size-32 rounded-full bg-accent/0 blur-2xl transition-colors duration-500 group-hover:bg-accent/12"
          />
          <div className="flex items-center justify-between text-muted">
            <span className="text-[13px]">{c.label}</span>
            <span className="grid size-8 place-items-center rounded-lg border border-accent/20 bg-primary/40 text-accent transition-colors group-hover:border-accent/40 group-hover:bg-primary/70">{c.icon}</span>
          </div>
          <div className="mt-4 flex items-baseline gap-2">
            <span className="text-3xl font-semibold tracking-tight text-fg tabular-nums">
              {c.value === null ? <span className="inline-block h-8 w-12 animate-pulse rounded bg-raised" /> : <AnimatedNumber value={c.value} />}
            </span>
            {c.live && (
              <span className="flex items-center gap-1 rounded-full bg-accent/12 px-2 py-0.5 text-[11px] font-medium text-accent animate-fade-in">
                <span className="relative flex size-1.5">
                  <span className="absolute inset-0 rounded-full bg-accent animate-pulse-ring" />
                  <span className="relative size-1.5 rounded-full bg-accent" />
                </span>
                ao vivo
              </span>
            )}
          </div>
          <p className="mt-1.5 text-xs text-faint">{c.hint}</p>
        </article>
      ))}
    </section>
  )
}

const reducedMotion = () => window.matchMedia('(prefers-reduced-motion: reduce)').matches

/**
 * Número que "conta" até o novo valor (~400 ms, requestAnimationFrame) e pisca
 * na cor de destaque quando muda. Sem animação com prefers-reduced-motion.
 */
function AnimatedNumber({ value }: { value: number }) {
  // `flash` conta as mudanças: 0 = valor inicial, sem piscar.
  const [state, setState] = useState({ shown: value, flash: 0 })
  const from = useRef(value)

  useEffect(() => {
    const start = from.current
    if (start === value) return
    const instant = reducedMotion() || document.visibilityState !== 'visible'
    const t0 = performance.now()
    let raf = 0
    let bumped = false
    const step = (t: number) => {
      const k = instant ? 1 : Math.min(1, (t - t0) / 400)
      const v = Math.round(start + (value - start) * (1 - (1 - k) ** 3))
      from.current = v
      const bump = !bumped
      bumped = true
      setState((p) => ({ shown: v, flash: bump ? p.flash + 1 : p.flash }))
      if (k < 1) raf = requestAnimationFrame(step)
    }
    raf = requestAnimationFrame(step)
    return () => cancelAnimationFrame(raf)
  }, [value])

  return (
    // A key remonta o span a cada mudança, reiniciando o "flash".
    <span key={state.flash} className={state.flash ? 'inline-block animate-flash' : undefined}>
      {nf.format(state.shown)}
    </span>
  )
}

const svg = 'size-4'

const IconAgent = () => (
  <svg viewBox="0 0 16 16" className={svg} fill="none" stroke="currentColor" strokeWidth="1.4" aria-hidden>
    <rect x="3" y="5" width="10" height="8" rx="2" />
    <path d="M8 2.5V5M6 9h.01M10 9h.01" strokeLinecap="round" />
  </svg>
)
const IconFile = () => (
  <svg viewBox="0 0 16 16" className={svg} fill="none" stroke="currentColor" strokeWidth="1.4" aria-hidden>
    <path d="M4 2h5l3 3v9H4z" strokeLinejoin="round" />
    <path d="M9 2v3h3M6.5 9.5h3M8 8v3" strokeLinecap="round" />
  </svg>
)
const IconTerminal = () => (
  <svg viewBox="0 0 16 16" className={svg} fill="none" stroke="currentColor" strokeWidth="1.4" aria-hidden>
    <rect x="2" y="3" width="12" height="10" rx="2" />
    <path d="m5 7 2 1.5L5 10M8.5 10.5H11" strokeLinecap="round" strokeLinejoin="round" />
  </svg>
)
const IconPulse = () => (
  <svg viewBox="0 0 16 16" className={svg} fill="none" stroke="currentColor" strokeWidth="1.4" aria-hidden>
    <path d="M1.5 8h3l1.5-4 3 8 1.5-4h4" strokeLinecap="round" strokeLinejoin="round" />
  </svg>
)
