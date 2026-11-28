# Arquitetura

O AgentTrace é **um binário Rust**. Ele não tem daemon nem serviço de fundo:
cada comando abre o banco do projeto, faz o seu trabalho e sai. Quem coordena
os processos é o SQLite em modo WAL, que deixa um processo escrever (`run`)
enquanto outros leem (`watch`, `serve`).

```text
                    ┌──────────────────────────────┐
  run ──escreve───► │ .agenttrace/database.sqlite  │ ◄──lê── watch
   │                │ sessions · events · snapshots│ ◄──lê── serve ──SSE──► dashboard
   │                └──────────────────────────────┘
   └──snapshot────► .agenttrace/snapshots/ ◄──lê/escreve── restore
```

## Módulos (`src/`)

| Módulo | Papel |
|---|---|
| `main.rs` | CLI (clap): converte argumentos em chamadas aos módulos |
| `workspace.rs`, `config.rs` | Encontra `.agenttrace/` subindo diretórios e lê o `config.json` |
| `db.rs`, `session.rs` | Schema SQLite, migrações, sessões e eventos |
| `snapshot.rs` | Snapshots endereçados por conteúdo |
| `watcher.rs` | Observa o sistema de arquivos e transforma o que vê em mudanças reais |
| `runner.rs` | Ciclo de vida do `run` |
| `restore.rs` | Plano e aplicação do restore |
| `live.rs` | Detecta gravações novas no banco (usado por `watch` e pelo SSE) |
| `watch.rs` | Saída do `watch` |
| `autosave.rs` | Reconhece agentes de IA na lista de processos (sysinfo) e tira o snapshot `auto` |
| `server.rs`, `dashboard.rs` | API HTTP (axum) e arquivos do dashboard embutido |

## Banco de dados

Três tabelas:

- **`sessions`**: uma linha por `run` ou restore, com agente, comando, status,
  início, fim, PID e código de saída;
- **`events`**: linha do tempo de cada sessão. O `id` é autoincremento e serve
  de cursor para o `watch`, para a paginação e para o SSE;
- **`snapshots`**: aponta para um manifesto e registra o tipo (`pre_run`,
  `pre_restore`, `manual`, `auto`). A migração 4 recria a tabela para aceitar
  o tipo `auto`, preservando os snapshots existentes.

## Snapshots

```text
.agenttrace/snapshots/
├── objects/ab/abcdef…    conteúdo de cada arquivo, nomeado pelo hash BLAKE3
└── manifests/<hash>.json  arquivos (caminho, hash, tamanho), symlinks, pastas vazias e o que ficou de fora
```

- Cada conteúdo é gravado **uma vez só**. Um projeto de 500 MB em que o agente
  mexe em 3 arquivos custa, no segundo snapshot, só esses 3 arquivos e um
  manifesto novo.
- O hash do snapshot é o hash do manifesto: árvores idênticas geram o mesmo
  snapshot.
- Ficam de fora: `.git`, `.agenttrace`, `node_modules`, `target`, o que estiver
  em `ignore` no `config.json` e arquivos acima de 50 MB. Arquivos grandes ou
  ilegíveis entram no manifesto como `skipped`: o conteúdo não é guardado, mas
  o restore sabe que eles existiam e nunca os apaga.
- Symlinks são gravados como links (o destino, sem seguir) e pastas vazias
  também entram no manifesto. Nomes que não são UTF-8 válido são guardados
  byte a byte (campo `raw`, em hex) e voltam idênticos.
- O `.gitignore` **não** é respeitado de propósito, porque arquivos como `.env`
  e bancos locais são justamente os que mais doem quando um agente os estraga.

## `run`, passo a passo

1. cria a sessão `active` e grava `session_started`;
2. tira o snapshot `pre_run` e grava `snapshot_created`;
3. liga o watcher (inotify no Linux, FSEvents no macOS, ReadDirectoryChangesW
   no Windows);
4. inicia `sh -c "<comando>"` (no Windows, `cmd /D /S /C "<comando>"`) na raiz do projeto com `AGENTTRACE_SESSION_ID`
   definido e grava `process_spawned` com o PID;
5. lê stdout e stderr linha a linha, repassa para o terminal e grava cada linha;
6. o watcher agrupa eventos em janelas de 50 ms e compara o hash do conteúdo
   com o último conhecido. Assim, salvar um arquivo sem mudar nada não gera
   evento, e criar seguido de apagar não deixa rastro falso;
7. quando o processo termina, grava `process_exited` e fecha a sessão como
   `completed`, `failed` ou `aborted`. Ctrl-C, SIGTERM e SIGHUP gravam
   `interrupted`; os dois últimos são repassados ao agente, e o `run` espera
   ele sair antes de fechar a sessão.

Se o próprio `run` morrer sem fechar a sessão (SIGKILL, queda de energia), ela
fica `active`. Na próxima consulta (`restore`, `/api/sessions`,
`/api/metrics`) as sessões ativas cujo processo já não existe são fechadas
como `aborted`. No Windows essa checagem não é feita; use `--force`.

## Restore

Em duas fases:

1. **`plan`** compara a árvore atual com o manifesto e confere se todos os
   objetos necessários existem e estão íntegros. Nada é alterado. É o que o
   `--dry-run` mostra.
2. **`apply`** tira um snapshot `pre_restore`, apaga o que o snapshot não
   tinha, regrava o que mudou e grava `restore_completed`.

Proteções: caminhos absolutos, com `..` ou dentro de `.agenttrace` são
recusados; symlinks nunca são seguidos (são recriados como links, e um link
que ocupa o lugar de uma pasta é trocado pela pasta, sem escrever através
dele); pastas vazias voltam e as que o snapshot não tinha somem; pastas
ignoradas e arquivos que ficaram fora do snapshot não são tocados; e sessões
ativas bloqueiam o restore, a menos que se use `--force`.

## Tempo real

`live.rs` consulta `PRAGMA data_version` a cada 150 ms. O SQLite incrementa
esse número quando *outra* conexão grava. Se ele não mudou, nada é lido, e por
isso `watch` e `serve` quase não gastam CPU parados. Quando muda, os eventos
com `id` maior que o cursor são lidos e enviados.

No `serve`, um único leitor alimenta todos os clientes SSE por um canal
broadcast. Um cliente que fica mais de 2000 eventos para trás recebe `resync`
e recarrega pela API.
