// Cliente da API local do AgentTrace (`ianinja-agenttrace serve`).
// Os tipos espelham os DTOs de src/server.rs.

export type SessionStatus = 'active' | 'completed' | 'failed' | 'aborted'

export interface Session {
  id: string
  agent_name: string
  command: string | null
  status: SessionStatus
  started_at: number
  started_at_utc: string
  ended_at: number | null
  duration_ms: number | null
  pid: number | null
  exit_code: number | null
  event_count: number
  file_changes: number
}

export type EventType =
  | 'session_started'
  | 'snapshot_created'
  | 'process_spawned'
  | 'stdout'
  | 'stderr'
  | 'interrupted'
  | 'process_exited'
  | 'error'
  | 'file_created'
  | 'file_modified'
  | 'file_deleted'
  | 'restore_completed'

export interface TraceEvent {
  id: number
  session_id: string
  type: EventType | (string & {})
  file_path: string | null
  command: string | null
  payload: unknown
  timestamp: number
  timestamp_utc: string
}

export interface Metrics {
  sessions: {
    total: number
    by_status: Record<SessionStatus, number>
    by_agent: Record<string, number>
    avg_duration_ms: number | null
    max_duration_ms: number | null
    last_started_at: number | null
  }
  events: { total: number; by_type: Record<string, number> }
  files: { change_events: number; distinct_files: number }
  snapshots: { total: number; by_kind: Record<string, number> }
}

export interface Health {
  status: 'ok'
  version: string
  project: string | null
  root: string
}

export interface SnapshotRef {
  id: string
  hash: string
  session_id: string | null
  kind: string
  created_at: number
  created_at_utc: string
  description: string
}

export type FileStatus = 'added' | 'modified' | 'deleted' | 'unchanged'

export interface FileDiff {
  file: string
  snapshot: SnapshotRef
  status: FileStatus
  binary: boolean
  too_large: boolean
  old_size: number | null
  new_size: number | null
  added_lines: number
  removed_lines: number
  diff: string | null
}

export interface RestorePlan {
  snapshot: SnapshotRef
  create: string[]
  modify: string[]
  delete: string[]
  unchanged: number
  skipped_ignored: number
  protected: string[]
  changes: number
}

export interface RestoreResponse {
  applied: boolean
  message: string
  plan: RestorePlan
  result?: {
    session_id: string
    backup_snapshot_id: string
    created: number
    modified: number
    deleted: number
  }
}

/** Erro no formato `{"error":{"code","message"}}` da API. */
export class ApiError extends Error {
  readonly status: number
  readonly code: string
  constructor(status: number, code: string, message: string) {
    super(message)
    this.status = status
    this.code = code
  }
}

const BASE = import.meta.env.VITE_AGENTTRACE_API ?? ''

async function request<T>(path: string, init?: RequestInit): Promise<T> {
  let res: Response
  try {
    res = await fetch(`${BASE}${path}`, {
      ...init,
      headers: { accept: 'application/json', ...init?.headers },
    })
  } catch {
    throw new ApiError(0, 'offline', 'API do AgentTrace inacessível. Rode `ianinja-agenttrace serve`.')
  }
  const text = await res.text()
  let body: unknown = null
  try {
    body = text ? JSON.parse(text) : null
  } catch {
    // Resposta não-JSON: o proxy do Vite responde assim quando a API caiu.
  }
  if (!res.ok) {
    const err = (body as { error?: { code?: string; message?: string } } | null)?.error
    if (!err && (res.status === 502 || res.status === 504 || res.status === 500)) {
      throw new ApiError(0, 'offline', 'API do AgentTrace inacessível. Rode `ianinja-agenttrace serve`.')
    }
    throw new ApiError(res.status, err?.code ?? 'http_error', err?.message ?? `HTTP ${res.status}`)
  }
  return body as T
}

const qs = (params: Record<string, string | number | undefined>) => {
  const p = new URLSearchParams()
  for (const [k, v] of Object.entries(params)) if (v !== undefined) p.set(k, String(v))
  const s = p.toString()
  return s ? `?${s}` : ''
}

export const api = {
  /** URL do stream SSE (`GET /api/stream`). Na reconexão o navegador manda `Last-Event-ID`. */
  streamUrl: (after: number, type?: string) => `${BASE}/api/stream${qs({ after, type })}`,
  health: () => request<Health>('/api/health'),
  metrics: () => request<Metrics>('/api/metrics'),
  sessions: (limit = 100) =>
    request<{ count: number; sessions: Session[] }>(`/api/sessions${qs({ limit })}`),
  events: (params: { after?: number; limit?: number; order?: 'asc' | 'desc'; session?: string; type?: string }) =>
    request<{ count: number; next_after: number | null; events: TraceEvent[] }>(`/api/events${qs(params)}`),
  diff: (file: string, snapshot?: string) =>
    request<FileDiff>(
      `/api/diff/${file.split('/').map(encodeURIComponent).join('/')}${qs({ snapshot })}`,
    ),
  restore: (body: { target?: string; confirm?: boolean; force?: boolean }) =>
    request<RestoreResponse>('/api/restore', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify(body),
    }),
}
