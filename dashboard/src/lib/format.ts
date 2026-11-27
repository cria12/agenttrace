const AGENT_LABELS: Record<string, string> = {
  claude: 'Claude Code',
  'claude-code': 'Claude Code',
  codex: 'Codex',
  aider: 'Aider',
  cursor: 'Cursor',
  'cursor-agent': 'Cursor',
  gemini: 'Gemini CLI',
  goose: 'Goose',
  opencode: 'OpenCode',
  agenttrace: 'AgentTrace',
}

/** "claude" → "Claude Code"; nomes desconhecidos ganham só a inicial maiúscula. */
export function agentLabel(name: string | undefined): string {
  if (!name) return 'Agente'
  const known = AGENT_LABELS[name.toLowerCase()]
  if (known) return known
  return name.charAt(0).toUpperCase() + name.slice(1)
}

/** Tons da paleta usados para diferenciar agentes (avatar e nome). */
const AGENT_COLORS = ['#9cb080', '#b8d49c', '#86b49a', '#c9d3a3', '#a3c4b4', '#d8bd7e']

/** Cor estável por agente, sempre dentro da paleta. */
export function agentColor(name: string | undefined): string {
  if (!name) return AGENT_COLORS[0]
  if (name.toLowerCase().startsWith('claude')) return AGENT_COLORS[5] // tom quente para o Claude
  let h = 0
  for (const c of name) h = (h * 31 + c.charCodeAt(0)) % 997
  return AGENT_COLORS[h % 5]
}

export const hhmm = (ms: number) =>
  new Date(ms).toLocaleTimeString('pt-BR', { hour: '2-digit', minute: '2-digit' })

export const hhmmss = (ms: number) =>
  new Date(ms).toLocaleTimeString('pt-BR', { hour: '2-digit', minute: '2-digit', second: '2-digit' })

export function dayLabel(ms: number): string {
  const d = new Date(ms)
  const today = new Date()
  const yesterday = new Date(today)
  yesterday.setDate(today.getDate() - 1)
  const same = (a: Date, b: Date) => a.toDateString() === b.toDateString()
  if (same(d, today)) return 'Hoje'
  if (same(d, yesterday)) return 'Ontem'
  return d.toLocaleDateString('pt-BR', { day: '2-digit', month: 'short' })
}

export function duration(ms: number | null | undefined): string {
  if (ms == null) return '—'
  if (ms < 1000) return `${ms} ms`
  const s = ms / 1000
  if (s < 60) return `${s.toFixed(s < 10 ? 1 : 0)} s`
  const m = Math.floor(s / 60)
  if (m < 60) return `${m}m ${Math.round(s % 60)}s`
  return `${Math.floor(m / 60)}h ${m % 60}m`
}

export function relative(ms: number, now = Date.now()): string {
  const s = Math.round((now - ms) / 1000)
  if (s < 5) return 'agora'
  if (s < 60) return `há ${s}s`
  const m = Math.round(s / 60)
  if (m < 60) return `há ${m} min`
  const h = Math.round(m / 60)
  if (h < 24) return `há ${h} h`
  return `há ${Math.round(h / 24)} d`
}

export const nf = new Intl.NumberFormat('pt-BR')

export const shortId = (id: string) => id.slice(0, 8)
