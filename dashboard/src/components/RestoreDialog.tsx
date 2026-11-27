import { useEffect, useRef, useState } from 'react'
import { api, ApiError, type RestorePlan, type RestoreResponse, type Session } from '../api'
import { agentLabel, hhmmss, nf, shortId } from '../lib/format'

type Step =
  | { s: 'planning' }
  | { s: 'plan'; plan: RestorePlan }
  | { s: 'applying'; plan: RestorePlan }
  | { s: 'done'; res: RestoreResponse }
  | { s: 'error'; message: string; conflict: boolean; plan?: RestorePlan }

interface Props {
  session: Session
  onClose: () => void
  onDone: () => void
}

export function RestoreDialog({ session, onClose, onDone }: Props) {
  const [step, setStep] = useState<Step>({ s: 'planning' })
  const ref = useRef<HTMLDialogElement>(null)

  useEffect(() => {
    ref.current?.showModal()
    let alive = true
    api
      .restore({ target: session.id })
      .then((r) => alive && setStep({ s: 'plan', plan: r.plan }))
      .catch((e: unknown) => alive && setStep(toError(e)))
    return () => {
      alive = false
    }
  }, [session.id])

  const apply = async (plan: RestorePlan, force = false) => {
    setStep({ s: 'applying', plan })
    try {
      const res = await api.restore({ target: session.id, confirm: true, force })
      setStep({ s: 'done', res })
      onDone()
    } catch (e) {
      setStep({ ...toError(e), plan })
    }
  }

  return (
    <dialog
      ref={ref}
      onClose={onClose}
      onClick={(e) => e.target === ref.current && onClose()}
      className="m-auto w-[min(560px,calc(100vw-2rem))] rounded-2xl border border-line-strong bg-surface p-0 text-fg shadow-2xl shadow-black/60 backdrop:bg-black/60 backdrop:backdrop-blur-sm"
    >
      <div className="animate-fade-in">
        <div className="border-b border-line px-5 py-4">
          <h2 className="text-[15px] font-semibold">Restore Session</h2>
          <p className="mt-1 text-xs text-muted">
            Volta o projeto ao estado anterior à sessão de{' '}
            <span className="text-fg">{agentLabel(session.agent_name)}</span>{' '}
            <span className="font-mono">{shortId(session.id)}</span> ({hhmmss(session.started_at)}).
          </p>
        </div>

        <div className="max-h-[60vh] overflow-y-auto px-5 py-4 text-sm">
          {step.s === 'planning' && <p className="text-muted">Calculando o que vai mudar…</p>}
          {(step.s === 'plan' || step.s === 'applying') && <PlanView plan={step.plan} />}
          {step.s === 'done' && <DoneView res={step.res} />}
          {step.s === 'error' && (
            <div className="rounded-lg border border-bad/30 bg-bad/10 p-3 text-xs text-bad">
              {step.message}
              {step.conflict && (
                <p className="mt-1 text-muted">
                  Há uma sessão ativa. Forçar o restore pode corromper o trabalho em andamento.
                </p>
              )}
            </div>
          )}
        </div>

        <div className="flex items-center justify-end gap-2 border-t border-line px-5 py-3">
          <button
            onClick={() => ref.current?.close()}
            className="rounded-lg px-3 py-1.5 text-xs text-muted transition-colors hover:bg-raised hover:text-fg"
          >
            {step.s === 'done' ? 'Fechar' : 'Cancelar'}
          </button>
          {step.s === 'plan' && step.plan.changes > 0 && (
            <button onClick={() => apply(step.plan)} className={primary}>
              Restaurar {nf.format(step.plan.changes)} {step.plan.changes === 1 ? 'arquivo' : 'arquivos'}
            </button>
          )}
          {step.s === 'applying' && (
            <button disabled className={primary}>
              Restaurando…
            </button>
          )}
          {step.s === 'error' && step.conflict && step.plan && (
            <button onClick={() => apply(step.plan!, true)} className={`${primary} !bg-bad/90 hover:!bg-bad`}>
              Forçar restore
            </button>
          )}
        </div>
      </div>
    </dialog>
  )
}

const primary =
  'rounded-lg bg-accent px-3 py-1.5 text-xs font-medium text-white shadow-[inset_0_1px_0_rgb(255_255_255/0.2)] transition hover:bg-accent/90 disabled:opacity-60'

function toError(e: unknown): Extract<Step, { s: 'error' }> {
  if (e instanceof ApiError) return { s: 'error', message: e.message, conflict: e.status === 409 }
  return { s: 'error', message: String(e), conflict: false }
}

function PlanView({ plan }: { plan: RestorePlan }) {
  if (plan.changes === 0)
    return <p className="text-muted">Nada a restaurar: o projeto já está igual ao snapshot {shortId(plan.snapshot.id)}.</p>
  return (
    <div className="space-y-3">
      <p className="text-xs text-faint">
        Snapshot <span className="font-mono text-muted">{shortId(plan.snapshot.id)}</span> · {plan.snapshot.description}
      </p>
      <Group label="Recriar" tone="text-ok" sign="+" files={plan.create} />
      <Group label="Reverter" tone="text-accent" sign="~" files={plan.modify} />
      <Group label="Remover" tone="text-bad" sign="−" files={plan.delete} />
      <p className="text-xs text-faint">
        {nf.format(plan.unchanged)} sem mudança
        {plan.skipped_ignored > 0 && ` · ${nf.format(plan.skipped_ignored)} ignorados`}
        {plan.protected.length > 0 && ` · ${plan.protected.length} protegidos`}. Um backup do estado atual é criado antes.
      </p>
    </div>
  )
}

function Group({ label, tone, sign, files }: { label: string; tone: string; sign: string; files: string[] }) {
  if (files.length === 0) return null
  return (
    <div>
      <div className="mb-1 text-xs font-medium text-muted">
        {label} <span className="text-faint">({files.length})</span>
      </div>
      <ul className="space-y-0.5 rounded-lg border border-line bg-canvas/60 p-2 font-mono text-xs">
        {files.slice(0, 50).map((f) => (
          <li key={f} className="flex gap-2 truncate">
            <span className={tone}>{sign}</span>
            <span className="truncate text-fg/90">{f}</span>
          </li>
        ))}
        {files.length > 50 && <li className="text-faint">… e mais {files.length - 50}</li>}
      </ul>
    </div>
  )
}

function DoneView({ res }: { res: RestoreResponse }) {
  const r = res.result
  return (
    <div className="space-y-3">
      <div className="flex items-center gap-2 text-ok">
        <span className="grid size-5 place-items-center rounded-full bg-ok/15">✓</span>
        <span className="font-medium">Sessão restaurada</span>
      </div>
      {r && (
        <>
          <div className="grid grid-cols-3 gap-2 text-center">
            {(
              [
                ['Recriados', r.created, 'text-ok'],
                ['Revertidos', r.modified, 'text-accent'],
                ['Removidos', r.deleted, 'text-bad'],
              ] as const
            ).map(([l, n, c]) => (
              <div key={l} className="rounded-lg border border-line bg-canvas/60 py-2">
                <div className={`text-lg font-semibold tabular-nums ${c}`}>{nf.format(n)}</div>
                <div className="text-[11px] text-faint">{l}</div>
              </div>
            ))}
          </div>
          <p className="text-xs text-muted">
            Backup do estado anterior: <code className="font-mono text-fg">{r.backup_snapshot_id}</code>
            <br />
            <span className="text-faint">
              Para desfazer: <code className="font-mono">ianinja-agenttrace restore {shortId(r.backup_snapshot_id)}</code>
            </span>
          </p>
        </>
      )}
    </div>
  )
}
