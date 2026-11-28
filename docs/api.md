# API HTTP

`ianinja-agenttrace serve` sobe uma API JSON em `http://127.0.0.1:4545`. O
dashboard usa essa mesma API, e você pode usá-la em scripts, extensões de
editor ou outras ferramentas.

## Segurança

- Escuta **só** em `127.0.0.1`.
- Toda requisição precisa de um `Host` local (`127.0.0.1`, `localhost`,
  `[::1]`). Isso bloqueia ataques de *DNS rebinding*.
- Se houver `Origin`, ele também precisa ser local. Nenhum cabeçalho CORS é
  enviado, então páginas de outros sites não conseguem ler as respostas.
- `POST` exige `Content-Type: application/json`, o que impede formulários
  forjados (CSRF).

## Erros

Todos os erros seguem o mesmo formato:

```json
{ "error": { "code": "not_found", "message": "snapshot não encontrado: 9b2e" } }
```

| HTTP | `code` |
|---|---|
| 400 | `bad_request`: parâmetro inválido |
| 403 | `forbidden`: Host/Origin não local, ou caminho fora do projeto |
| 404 | `not_found` |
| 405 | `method_not_allowed` |
| 409 | `conflict`: restore com sessão ativa (use `force`) |
| 415 | `unsupported_media_type`: `POST` sem JSON |
| 500 | `internal` |

---

## `GET /api/health`

```bash
curl -s localhost:4545/api/health
```

```json
{ "status": "ok", "version": "0.1.1", "project": "meu-projeto", "root": "/home/eu/meu-projeto" }
```

## `GET /api/sessions`

| Parâmetro | Descrição |
|---|---|
| `status` | `active`, `completed`, `failed` ou `aborted` |
| `limit` | 1–500, padrão 50 |

```bash
curl -s 'localhost:4545/api/sessions?status=failed&limit=5' | jq '.sessions[].command'
```

```json
{
  "count": 1,
  "sessions": [{
    "id": "3f9a1c2e-…",
    "agent_name": "claude",
    "command": "claude -p 'corrija os testes'",
    "status": "completed",
    "started_at": 1795788131000,
    "started_at_utc": "2026-11-27 14:02:11",
    "ended_at": 1795788151400,
    "duration_ms": 20400,
    "pid": 48211,
    "exit_code": 0,
    "event_count": 42,
    "file_changes": 3
  }]
}
```

Os timestamps numéricos estão em milissegundos desde a época Unix. Os campos
`*_utc` são a mesma data em texto.

## `GET /api/events`

| Parâmetro | Descrição |
|---|---|
| `session` | Id da sessão |
| `type` | Um ou mais tipos separados por vírgula |
| `file` | Caminho relativo exato |
| `after` | Só eventos com `id` maior (paginação) |
| `order` | `asc` (padrão) ou `desc` |
| `limit` | 1–1000, padrão 200 |

Tipos: `session_started`, `snapshot_created`, `process_spawned`, `stdout`,
`stderr`, `file_created`, `file_modified`, `file_deleted`, `process_exited`,
`interrupted`, `error`, `restore_completed`.

```bash
# tudo o que foi apagado
curl -s 'localhost:4545/api/events?type=file_deleted' | jq -r '.events[].file_path'

# histórico de um arquivo
curl -s 'localhost:4545/api/events?file=src/main.rs'
```

**Paginação:** quando há mais resultados, `next_after` vem preenchido. Repita
a chamada com `after=<next_after>` até ele ser `null`.

```json
{ "count": 200, "next_after": 1234, "events": [ { "id": 1035, "session_id": "…", "type": "file_modified",
  "file_path": "src/main.rs", "command": null, "payload": { "size": 812, "hash": "…", "previous_hash": "…" },
  "timestamp": 1795788134000, "timestamp_utc": "2026-11-27 14:02:14" } ] }
```

## `GET /api/metrics`

Totais agregados: sessões por status e por agente, duração média e máxima,
eventos por tipo, arquivos distintos alterados e snapshots por tipo.

```bash
curl -s localhost:4545/api/metrics | jq '.sessions.by_status'
```

## `GET /api/diff/{arquivo}`

Diff unificado do arquivo atual contra um snapshot. Sem `snapshot`, usa o
mais recente.

```bash
curl -s 'localhost:4545/api/diff/src/main.rs?snapshot=9b2e' | jq -r .diff
```

Campos: `status` (`added`, `modified`, `deleted`, `unchanged`), `binary`,
`too_large` (acima de 2 MB não há diff de texto), `old_size`, `new_size`,
`added_lines`, `removed_lines` e `diff`.

## `POST /api/restore`

| Campo | Descrição |
|---|---|
| `target` | Snapshot ou sessão (prefixo). Omitido: o snapshot anterior ao último `run` |
| `confirm` | `true` aplica. Sem ele, a resposta é só o plano |
| `dry_run` | `true` força a simulação mesmo com `confirm` |
| `force` | Ignora sessões ativas |

```bash
# 1. ver o plano
curl -s -X POST localhost:4545/api/restore -H 'content-type: application/json' -d '{}'

# 2. aplicar
curl -s -X POST localhost:4545/api/restore -H 'content-type: application/json' \
  -d '{"target":"3f9a1c2e","confirm":true}'
```

```json
{
  "applied": true,
  "message": "restaurado",
  "plan": { "snapshot": { "id": "…", "kind": "pre_run" }, "create": [], "modify": ["src/a.rs"],
            "delete": ["src/novo.rs"], "unchanged": 125, "skipped_ignored": 2, "protected": [], "changes": 2 },
  "result": { "session_id": "…", "backup_snapshot_id": "…", "created": 0, "modified": 1, "deleted": 1 }
}
```

Guarde `backup_snapshot_id`: restaurar para ele desfaz o restore.

## `GET /api/stream` (Server-Sent Events)

Recebe eventos novos em ~150 ms, sem polling.

| Parâmetro | Descrição |
|---|---|
| `after` | Último `id` que você já tem (o cabeçalho `Last-Event-ID` tem prioridade) |
| `type` | Tipos separados por vírgula |

Mensagens:

| `event:` | `data:` |
|---|---|
| `hello` | `{"last_id": N}` ao conectar |
| `events` | `{"events": [...], "last_id": N}`. Lista vazia quer dizer que só métricas ou sessões mudaram |
| `resync` | O cliente ficou mais de 2000 eventos para trás: recarregue pela API e reconecte |

```bash
curl -N 'localhost:4545/api/stream?type=file_created,file_deleted'
```

```js
const es = new EventSource('http://127.0.0.1:4545/api/stream')
es.addEventListener('events', (m) => console.log(JSON.parse(m.data).events))
```

O `id` de cada mensagem SSE é o cursor. Assim, o `EventSource` reconecta
sozinho e recebe só o que perdeu.
