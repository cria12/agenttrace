import { useCallback, useEffect, useRef, useState } from 'react'
import { api, type Health, type Metrics, type Session, type TraceEvent } from './api'

/** Eventos que aparecem na timeline (stdout/stderr ficam de fora: é ruído). */
export const TIMELINE_TYPES = [
  'session_started',
  'process_spawned',
  'process_exited',
  'interrupted',
  'error',
  'file_created',
  'file_modified',
  'file_deleted',
  'restore_completed',
].join(',')

const MAX_EVENTS = 300
/** Métricas e sessões são recalculadas no máximo a cada META_MS durante rajadas. */
const META_MS = 500
/** Sem stream, tenta voltar com backoff até este teto (é o "polling" de fallback). */
const RETRY_MAX_MS = 10_000
/** Janela do gráfico de atividade: SPARK_BUCKETS barras de 2 s = 60 s. */
export const SPARK_BUCKETS = 30
const BUCKET_MS = 2000

/**
 * - `connecting`: primeira carga;
 * - `live`: stream SSE aberto, novidades chegam em ~150 ms;
 * - `reconnecting`: stream caiu, o navegador ou o fallback estão tentando de novo;
 * - `offline`: a API não responde.
 */
export type Connection = 'connecting' | 'live' | 'reconnecting' | 'offline'

export interface TraceState {
  health: Health | null
  metrics: Metrics | null
  sessions: Session[]
  events: TraceEvent[]
  /** Ids dos eventos que chegaram ao vivo (para animar a entrada). */
  fresh: Set<number>
  conn: Connection
  error: string | null
  updatedAt: number | null
  /** Quando chegou o último evento ao vivo. */
  lastEventAt: number | null
  /** Eventos por janela de 2 s, do mais antigo ao mais recente. */
  activity: number[]
}

type StreamBatch = { events: TraceEvent[]; last_id: number }

export function useTrace() {
  const [state, setState] = useState<TraceState>({
    health: null,
    metrics: null,
    sessions: [],
    events: [],
    fresh: new Set(),
    conn: 'connecting',
    error: null,
    updatedAt: null,
    lastEventAt: null,
    activity: Array(SPARK_BUCKETS).fill(0),
  })
  const cursor = useRef(0)
  const es = useRef<EventSource | null>(null)
  const retry = useRef<{ timer: number | null; delay: number }>({ timer: null, delay: 1000 })
  const meta = useRef<{ timer: number | null; pending: boolean; last: number }>({ timer: null, pending: false, last: 0 })
  const counts = useRef<number[]>(Array(SPARK_BUCKETS).fill(0))
  const alive = useRef(true)

  const fail = useCallback((e: unknown, conn: Connection) => {
    setState((p) => ({ ...p, conn, error: e instanceof Error ? e.message : String(e) }))
  }, [])

  /** Carga completa: usada na abertura, depois de `resync` e ao voltar de uma queda. */
  const load = useCallback(async () => {
    const [health, metrics, sessions, events] = await Promise.all([
      api.health(),
      api.metrics(),
      api.sessions(200),
      api.events({ type: TIMELINE_TYPES, order: 'desc', limit: 150 }),
    ])
    if (!alive.current) return
    // O cursor é o maior id do banco, não só dos tipos filtrados: o stream continua dali.
    cursor.current = Math.max(events.events[0]?.id ?? 0, events.next_after ?? 0, cursor.current)
    setState((p) => ({
      ...p,
      health,
      metrics,
      sessions: sessions.sessions,
      events: events.events,
      fresh: new Set(),
      error: null,
      updatedAt: Date.now(),
    }))
  }, [])

  /** Métricas + sessões, com throttle; com a aba escondida fica pendente até ela voltar. */
  const refreshMeta = useCallback(() => {
    const m = meta.current
    m.pending = true
    if (m.timer !== null || document.visibilityState !== 'visible') return
    const run = async () => {
      m.timer = null
      if (!m.pending || document.visibilityState !== 'visible') return
      m.pending = false
      m.last = Date.now()
      try {
        const [metrics, sessions] = await Promise.all([api.metrics(), api.sessions(200)])
        if (alive.current)
          setState((p) => ({ ...p, metrics, sessions: sessions.sessions, updatedAt: Date.now() }))
      } catch {
        // Falhas de rede aparecem pelo stream; aqui só tentamos no próximo lote.
      }
    }
    m.timer = window.setTimeout(run, Math.max(0, META_MS - (Date.now() - m.last)))
  }, [])

  const connect = useCallback(() => {
    es.current?.close()
    const source = new EventSource(api.streamUrl(cursor.current, TIMELINE_TYPES))
    es.current = source

    source.addEventListener('hello', () => {
      retry.current.delay = 1000
      setState((p) => ({ ...p, conn: 'live', error: null }))
    })

    source.addEventListener('events', (msg) => {
      const batch = JSON.parse((msg as MessageEvent<string>).data) as StreamBatch
      cursor.current = Math.max(cursor.current, batch.last_id)
      refreshMeta()
      if (batch.events.length === 0) return
      counts.current[SPARK_BUCKETS - 1] += batch.events.length
      const incoming = [...batch.events].reverse() // mais recente primeiro
      const now = Date.now()
      setState((p) => {
        const known = new Set(p.events.map((e) => e.id))
        const add = incoming.filter((e) => !known.has(e.id))
        return {
          ...p,
          conn: 'live',
          events: [...add, ...p.events].slice(0, MAX_EVENTS),
          // Acumula com os ainda "novos" para que rajadas não cortem a animação.
          fresh: new Set([...add.map((e) => e.id), ...[...p.fresh].slice(0, 50)]),
          lastEventAt: now,
          updatedAt: now,
          activity: [...counts.current],
        }
      })
    })

    source.addEventListener('resync', () => {
      // Ficamos para trás demais (ou o banco foi recriado): recomeça do zero.
      source.close()
      cursor.current = 0
      void load()
        .then(connect)
        .catch((e: unknown) => {
          fail(e, 'offline')
          scheduleRetry()
        })
    })

    source.onerror = () => {
      if (es.current !== source) return
      if (source.readyState === EventSource.CONNECTING) {
        // O navegador reconecta sozinho mandando Last-Event-ID.
        setState((p) => ({ ...p, conn: p.conn === 'offline' ? 'offline' : 'reconnecting' }))
        return
      }
      // CLOSED: o proxy respondeu 5xx ou a API recusou. Assumimos o retry.
      source.close()
      es.current = null
      setState((p) => ({ ...p, conn: 'reconnecting' }))
      scheduleRetry()
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [load, refreshMeta, fail])

  function scheduleRetry() {
    const r = retry.current
    if (r.timer !== null || !alive.current) return
    r.timer = window.setTimeout(async () => {
      r.timer = null
      try {
        await load()
        connect()
      } catch (e) {
        fail(e, 'offline')
        r.delay = Math.min(r.delay * 2, RETRY_MAX_MS)
        scheduleRetry()
      }
    }, r.delay)
  }

  useEffect(() => {
    alive.current = true
    const r = retry.current
    const m = meta.current
    load()
      .then(connect)
      .catch((e: unknown) => {
        fail(e, 'offline')
        scheduleRetry()
      })

    // Atividade: desloca as janelas a cada 2 s; não renderiza se tudo está parado.
    const spark = window.setInterval(() => {
      const c = counts.current
      const idle = c.every((n) => n === 0)
      c.shift()
      c.push(0)
      if (!idle && document.visibilityState === 'visible') setState((p) => ({ ...p, activity: [...c] }))
    }, BUCKET_MS)

    const onVisible = () => {
      if (document.visibilityState !== 'visible') return
      setState((p) => ({ ...p, activity: [...counts.current] }))
      if (m.pending) refreshMeta()
    }
    document.addEventListener('visibilitychange', onVisible)

    return () => {
      alive.current = false
      es.current?.close()
      es.current = null
      window.clearInterval(spark)
      if (r.timer !== null) window.clearTimeout(r.timer)
      if (m.timer !== null) window.clearTimeout(m.timer)
      r.timer = null
      m.timer = null
      document.removeEventListener('visibilitychange', onVisible)
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  const refresh = useCallback(async () => {
    try {
      await load()
    } catch (e) {
      fail(e, 'offline')
    }
  }, [load, fail])

  return {
    ...state,
    /** Compatível com a versão anterior: null = carregando, false = API fora. */
    online: state.conn === 'connecting' ? null : state.conn !== 'offline',
    refresh,
  }
}
