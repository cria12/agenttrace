import { useEffect, useMemo, useState } from 'react'
import { api, ApiError, type FileDiff, type Session, type TraceEvent } from '../api'
import { agentLabel, hhmmss, shortId } from '../lib/format'

interface Props {
  event: TraceEvent | null
  session: Session | undefined
  onRestore: (s: Session) => void
}

type Load =
  | { state: 'idle' }
  | { state: 'loading' }
  | { state: 'ok'; diff: FileDiff }
  | { state: 'error'; message: string }

export function DiffViewer({ event, session, onRestore }: Props) {
  const file = event?.file_path ?? null
  const sessionId = event?.session_id
  const key = file && sessionId ? `${event!.id}:${sessionId}:${file}` : null
  // O resultado guarda a chave da requisição; se não bate com a seleção atual, está carregando.
  const [result, setResult] = useState<{ key: string; load: Load } | null>(null)
  const load: Load = !key ? { state: 'idle' } : result?.key === key ? result.load : { state: 'loading' }

  useEffect(() => {
    if (!key || !file || !sessionId) return
    let alive = true
    // "Antes" = primeiro snapshot da sessão (estado antes do agente); "Depois" = arquivo atual.
    api
      .diff(file, sessionId)
      .then((diff) => alive && setResult({ key, load: { state: 'ok', diff } }))
      .catch(
        (e: unknown) =>
          alive && setResult({ key, load: { state: 'error', message: e instanceof ApiError ? e.message : String(e) } }),
      )
    return () => {
      alive = false
    }
  }, [key, file, sessionId])

  return (
    <section className="flex min-h-0 flex-col rounded-xl border border-line bg-surface/80" aria-label="Diff">
      <div className="flex flex-wrap items-center gap-3 border-b border-line px-4 py-3">
        <h2 className="text-sm font-medium">Diff</h2>
        {file && (
          <span className="min-w-0 truncate font-mono text-xs text-muted" title={file}>
            {file}
          </span>
        )}
        {load.state === 'ok' && <StatusBadge diff={load.diff} />}
        <div className="ml-auto flex items-center gap-3">
          {session && (
            <span className="hidden text-xs text-faint md:inline">
              {agentLabel(session.agent_name)} · <span className="font-mono">{shortId(session.id)}</span>
            </span>
          )}
          <button
            disabled={!session || session.status === 'active'}
            title={session?.status === 'active' ? 'A sessão ainda está ativa' : 'Voltar o projeto ao estado anterior a esta sessão'}
            onClick={() => session && onRestore(session)}
            className="flex items-center gap-1.5 rounded-lg border border-line-strong bg-raised px-3 py-1.5 text-xs font-medium text-fg shadow-[inset_0_1px_0_rgb(255_255_255/0.06)] transition hover:border-accent/60 hover:bg-accent/10 disabled:cursor-not-allowed disabled:opacity-40 disabled:hover:border-line-strong disabled:hover:bg-raised"
          >
            <IconRestore />
            Restore Session
          </button>
        </div>
      </div>

      <div className="min-h-0 flex-1 overflow-auto">
        {!file ? (
          <Placeholder title="Selecione uma alteração" text="Clique em um evento de arquivo na timeline para ver o antes e depois." />
        ) : load.state === 'loading' || load.state === 'idle' ? (
          <DiffSkeleton />
        ) : load.state === 'error' ? (
          <Placeholder title="Não foi possível carregar o diff" text={load.message} tone="bad" />
        ) : (
          <DiffBody diff={load.diff} />
        )}
      </div>
    </section>
  )
}

function StatusBadge({ diff }: { diff: FileDiff }) {
  const map = {
    added: ['Novo', 'text-ok border-ok/30 bg-ok/10'],
    modified: ['Modificado', 'text-accent border-accent/30 bg-accent/10'],
    deleted: ['Removido', 'text-bad border-bad/30 bg-bad/10'],
    unchanged: ['Sem mudança', 'text-muted border-line bg-raised'],
  } as const
  const [label, cls] = map[diff.status]
  return (
    <div className="flex items-center gap-2 text-xs">
      <span className={`rounded-md border px-1.5 py-0.5 font-medium ${cls}`}>{label}</span>
      {!diff.binary && !diff.too_large && (
        <span className="font-mono tabular-nums">
          <span className="text-ok">+{diff.added_lines}</span> <span className="text-bad">−{diff.removed_lines}</span>
        </span>
      )}
    </div>
  )
}

// ---------- diff side-by-side ----------

type Cell = { n: number; text: string; kind: 'ctx' | 'del' | 'add' } | null
type Line = { kind: 'hunk'; text: string } | { kind: 'row'; left: Cell; right: Cell }

/** Converte o unified diff em linhas lado a lado (Antes | Depois). */
function toSideBySide(diff: string): Line[] {
  const out: Line[] = []
  let ln = 0
  let rn = 0
  let dels: string[] = []
  let adds: string[] = []
  const flush = () => {
    const n = Math.max(dels.length, adds.length)
    for (let i = 0; i < n; i++) {
      out.push({
        kind: 'row',
        left: i < dels.length ? { n: ++ln, text: dels[i], kind: 'del' } : null,
        right: i < adds.length ? { n: ++rn, text: adds[i], kind: 'add' } : null,
      })
    }
    dels = []
    adds = []
  }
  for (const raw of diff.split('\n')) {
    if (raw.startsWith('---') || raw.startsWith('+++')) continue
    if (raw.startsWith('@@')) {
      flush()
      const m = /@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@(.*)/.exec(raw)
      if (m) {
        ln = Number(m[1]) - 1
        rn = Number(m[2]) - 1
      }
      out.push({ kind: 'hunk', text: raw })
    } else if (raw.startsWith('-')) dels.push(raw.slice(1))
    else if (raw.startsWith('+')) adds.push(raw.slice(1))
    else if (raw.startsWith('\\')) continue
    else {
      flush()
      if (raw === '') continue // linha final vazia do split
      const t = raw.slice(1)
      out.push({ kind: 'row', left: { n: ++ln, text: t, kind: 'ctx' }, right: { n: ++rn, text: t, kind: 'ctx' } })
    }
  }
  flush()
  return out
}

function DiffBody({ diff }: { diff: FileDiff }) {
  const lines = useMemo(() => (diff.diff ? toSideBySide(diff.diff) : []), [diff.diff])

  if (diff.binary) return <Placeholder title="Arquivo binário" text={sizes(diff)} />
  if (diff.too_large) return <Placeholder title="Arquivo grande demais para exibir" text={sizes(diff)} />
  if (diff.status === 'unchanged' || lines.length === 0)
    return <Placeholder title="Sem diferenças" text="O arquivo atual é igual ao estado antes da sessão." />

  return (
    <div className="min-w-[640px] font-mono text-[12px] leading-5">
      <div className="sticky top-0 z-10 grid grid-cols-2 border-b border-line bg-surface/95 text-[11px] font-sans font-medium text-muted backdrop-blur">
        <div className="flex items-center gap-2 border-r border-line px-4 py-2">
          <span className="size-1.5 rounded-full bg-bad" /> Antes
          <span className="font-normal text-faint">
            snapshot {shortId(diff.snapshot.id)} · {hhmmss(diff.snapshot.created_at)}
          </span>
        </div>
        <div className="flex items-center gap-2 px-4 py-2">
          <span className="size-1.5 rounded-full bg-ok" /> Depois
          <span className="font-normal text-faint">arquivo atual</span>
        </div>
      </div>
      {lines.map((l, i) =>
        l.kind === 'hunk' ? (
          <div key={i} className="border-y border-line/60 bg-accent/[0.06] px-4 py-1 text-[11px] text-accent/80">
            {l.text}
          </div>
        ) : (
          <div key={i} className="grid grid-cols-2">
            <Side cell={l.left} border />
            <Side cell={l.right} />
          </div>
        ),
      )}
    </div>
  )
}

function Side({ cell, border }: { cell: Cell; border?: boolean }) {
  const bg =
    cell?.kind === 'del' ? 'bg-bad/[0.09]' : cell?.kind === 'add' ? 'bg-ok/[0.09]' : cell ? '' : 'bg-canvas/40'
  const sign = cell?.kind === 'del' ? '−' : cell?.kind === 'add' ? '+' : ' '
  const signColor = cell?.kind === 'del' ? 'text-bad' : cell?.kind === 'add' ? 'text-ok' : 'text-transparent'
  return (
    <div className={`grid grid-cols-[3rem_1rem_1fr] ${bg} ${border ? 'border-r border-line' : ''}`}>
      <span className="pr-2 text-right text-faint tabular-nums select-none">{cell?.n ?? ''}</span>
      <span className={`select-none ${signColor}`}>{sign}</span>
      <span className="pr-4 break-all whitespace-pre-wrap text-fg/90">{cell?.text ?? ''}</span>
    </div>
  )
}

const kb = (n: number | null) => (n == null ? '—' : n < 1024 ? `${n} B` : `${(n / 1024).toFixed(1)} KB`)
const sizes = (d: FileDiff) => `Antes: ${kb(d.old_size)} · Depois: ${kb(d.new_size)}`

function Placeholder({ title, text, tone }: { title: string; text: string; tone?: 'bad' }) {
  return (
    <div className="grid h-full min-h-64 place-items-center px-6 py-16 text-center">
      <div>
        <p className={`text-sm ${tone === 'bad' ? 'text-bad' : 'text-muted'}`}>{title}</p>
        <p className="mt-1 max-w-sm text-xs text-faint">{text}</p>
      </div>
    </div>
  )
}

function DiffSkeleton() {
  return (
    <div className="space-y-2 p-4" aria-hidden>
      {Array.from({ length: 10 }, (_, i) => (
        <div key={i} className="grid grid-cols-2 gap-4">
          <div className="h-3 animate-pulse rounded bg-raised" style={{ width: `${40 + ((i * 37) % 50)}%` }} />
          <div className="h-3 animate-pulse rounded bg-raised" style={{ width: `${35 + ((i * 53) % 55)}%` }} />
        </div>
      ))}
    </div>
  )
}

const IconRestore = () => (
  <svg viewBox="0 0 16 16" className="size-3.5" fill="none" stroke="currentColor" strokeWidth="1.5" aria-hidden>
    <path d="M2.5 8a5.5 5.5 0 1 0 1.6-3.9M2.5 2.5v3h3" strokeLinecap="round" strokeLinejoin="round" />
  </svg>
)
