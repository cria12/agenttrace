# Referência de comandos

Todos os comandos aceitam `-p, --path <DIR>` para apontar para o projeto. Sem
ele, o AgentTrace procura `.agenttrace/` no diretório atual e nos diretórios
acima, como o git faz. `--help` mostra a ajuda de cada comando.

- [init](#init)
- [run](#run)
- [watch](#watch)
- [restore](#restore)
- [snapshot](#snapshot)
- [serve](#serve)

---

## init

Prepara o projeto, criando `.agenttrace/`.

```bash
ianinja-agenttrace init
ianinja-agenttrace init --path ~/outro-projeto
```

Rodar de novo num projeto já inicializado não apaga nada.

### config.json

```json
{
  "version": 1,
  "project_name": "meu-projeto",
  "database": "database.sqlite",
  "snapshots_dir": "snapshots",
  "events_dir": "events",
  "ignore": [".agenttrace", ".git", "node_modules", "target", ".venv", "dist"]
}
```

`ignore` lista nomes de pastas ou arquivos que ficam fora dos snapshots, do
watcher e do restore. Acrescente o que for pesado e regenerável, como
`build`, `.next` ou `__pycache__`. `.git`, `.agenttrace`, `node_modules` e
`target` ficam sempre de fora.

---

## run

Executa um agente (qualquer comando de shell) dentro de uma sessão gravada.

```bash
ianinja-agenttrace run "claude -p 'corrija os testes'"
ianinja-agenttrace run --agent revisor "./scripts/revisar.sh src/"
```

| Opção | Descrição |
|---|---|
| `--agent <NOME>` | Nome mostrado no dashboard e nas métricas. Padrão: primeiro token do comando (`claude`, `aider`…). |

O que acontece:

1. cria a sessão (`active`);
2. tira o snapshot `pre_run` do projeto;
3. inicia o comando pelo shell, na raiz do projeto;
4. grava cada arquivo criado, modificado ou apagado, cada linha de stdout e
   stderr, e o PID;
5. fecha a sessão como `completed` (código 0), `failed` ou `aborted` (Ctrl-C).

O agente recebe a variável `AGENTTRACE_SESSION_ID` com o id da sessão, útil
para scripts que queiram se identificar nos logs.

**Código de saída:** o mesmo do agente. Se ele foi morto por um sinal, o `run`
devolve `128 + sinal`, como os shells.

---

## watch

Mostra os eventos no terminal em tempo real, como um `tail -f`.

```bash
ianinja-agenttrace watch                 # últimos 10 eventos e segue escutando
ianinja-agenttrace watch -a              # inclui stdout/stderr do agente
ianinja-agenttrace watch -s 3f9a         # só uma sessão (prefixo do id)
ianinja-agenttrace watch -n 50 --no-follow
ianinja-agenttrace watch --json | jq 'select(.type=="file_deleted")'
```

| Opção | Descrição |
|---|---|
| `-s, --session <ID>` | Filtra por prefixo de id de sessão |
| `-a, --all` | Inclui stdout/stderr |
| `--json` | Uma linha JSON por evento (mesmo formato da API) |
| `-n, --last <N>` | Eventos anteriores a mostrar ao abrir (padrão 10) |
| `--no-follow` | Mostra o histórico e sai |

As cores só aparecem quando a saída é um terminal. Parado, o `watch`
praticamente não gasta CPU: ele só lê o banco quando outro processo grava algo.

Legenda: `▶` sessão iniciada · `◆` snapshot · `+` criado · `~` modificado ·
`-` apagado · `■` fim com sucesso · `✖` falha/erro · `⚠` interrompido ·
`↺` restore.

---

## restore

Devolve o projeto ao estado de um snapshot.

```bash
ianinja-agenttrace restore                # snapshot anterior ao último run
ianinja-agenttrace restore 3f9a1c2e       # sessão: volta ao estado antes dela
ianinja-agenttrace restore 9b2e --dry-run # snapshot por prefixo de hash/id
ianinja-agenttrace restore -y             # sem confirmação (scripts)
```

| Opção | Descrição |
|---|---|
| `[TARGET]` | Prefixo (mínimo 4 caracteres) de id/hash de snapshot ou de id de sessão |
| `--dry-run` | Só mostra o plano: arquivos a criar, modificar e apagar |
| `-y, --yes` | Não pergunta |
| `--force` | Restaura mesmo com sessões marcadas como ativas |

Garantias:

- **sempre reversível:** antes de escrever, tira um snapshot `pre_restore`;
- **verifica antes de tocar:** objetos ausentes ou corrompidos abortam o
  restore antes de qualquer escrita;
- **não segue symlinks** e não escreve fora do projeto;
- pastas ignoradas (`node_modules`…) e arquivos que o AgentTrace não guardou
  (maiores que 50 MB) ficam intactos.

---

## snapshot

Cria um ponto de restauração manual, ou lista os existentes.

```bash
ianinja-agenttrace snapshot -m "antes da refatoração grande"
ianinja-agenttrace snapshot --list
```

Tipos que aparecem na lista: `manual`, `pre_run` (antes de cada `run`) e
`pre_restore` (antes de cada restore).

---

## serve

Sobe a API HTTP local e o dashboard web.

```bash
ianinja-agenttrace serve                  # http://127.0.0.1:4545
ianinja-agenttrace serve --port 8080
RUST_LOG=debug ianinja-agenttrace serve
```

| Opção | Descrição |
|---|---|
| `--port <PORT>` | Porta (padrão 4545; `0` = qualquer porta livre) |

Só escuta em `127.0.0.1`. Veja a [API](api.md) e o [dashboard](dashboard.md).
