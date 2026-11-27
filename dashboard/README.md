# Dashboard do AgentTrace

Painel web do `ianinja-agenttrace serve`, feito com React, TypeScript e Vite.
Ele vai **embutido no binário**: quem só usa o AgentTrace não precisa de
Node.js.

## Desenvolvimento

Em um terminal, suba a API num projeto com dados:

```bash
ianinja-agenttrace serve
```

Em outro, suba o painel com hot reload:

```bash
npm ci
npm run dev            # http://127.0.0.1:5173
```

O Vite repassa `/api` para `http://127.0.0.1:4545`. Para outra porta, use
`AGENTTRACE_API=http://127.0.0.1:5000 npm run dev`.

## Scripts

| Script | O que faz |
|---|---|
| `npm run dev` | Servidor de desenvolvimento |
| `npm run build` | Checa os tipos e gera `dist/`, que o `cargo build` embute |
| `npm run lint` | oxlint |

## Estrutura

| Arquivo | Papel |
|---|---|
| `src/api.ts` | Cliente e tipos da API (espelham `src/server.rs`) |
| `src/useTrace.ts` | Estado ao vivo: carga inicial, stream SSE e reconexão |

Mais detalhes em [docs/dashboard.md](../docs/dashboard.md).
