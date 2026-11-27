# IA Ninja AgentTrace — Documento de Produto e Arquitetura (MVP)

> **Categoria:** AI Agent Observability & Execution Memory Layer
> **Tagline:** Observe. Entenda. Compare. Recupere.
> **Autor:** CTO, IA Ninja · **Status:** Rascunho v0.1 · **Data:** 27/11/2026

---

## Sumário

1. [PRD](#1-prd)
2. [Arquitetura](#2-arquitetura)
3. [Modelo de dados](#3-modelo-de-dados)
4. [Roadmap do MVP](#4-roadmap-do-mvp)
5. [Riscos técnicos](#5-riscos-técnicos)
6. [Estratégia de produto](#6-estratégia-de-produto)
7. [Decisões em aberto](#7-decisões-em-aberto)

---

## 1. PRD

### 1.1 Problema

Agentes de IA (Claude Code, Cursor, Codex, Gemini CLI, agentes n8n, scripts com Ollama) agora executam comandos, instalam dependências e reescrevem milhares de linhas sem supervisão linha a linha. O desenvolvedor fica com três perguntas sem resposta confiável:

- **O que exatamente mudou?** O `git diff` mostra o estado final, mas não a ordem, nem o que foi feito e desfeito no meio, nem arquivos ignorados pelo git (`.env`, configs locais, `node_modules`).
- **Por que mudou?** A conversa do agente fica presa na ferramenta de cada agente, em formatos diferentes, e se perde quando a sessão acaba.
- **Como volto atrás?** Checkpoints nativos (Claude Code, Cursor) só funcionam dentro do próprio agente, só cobrem as edições que o agente fez por suas ferramentas de edição (não as feitas via shell), e não conversam entre si.

### 1.2 Proposta de valor

O AgentTrace é uma **caixa-preta local para agentes**: qualquer que seja o agente, ele registra a sessão, tira snapshots do projeto antes das alterações, monta uma timeline unificada e permite restaurar qualquer ponto, tudo localmente e sem conta.

A fonte de verdade é o **sistema de arquivos**, não o que o agente diz ter feito. Os adaptadores de cada agente acrescentam contexto (intenção, ferramenta, prompt), mas o registro de mudanças funciona mesmo sem adaptador.

### 1.3 Personas

| Persona | Contexto | Dor principal | O que precisa no MVP |
|---|---|---|---|
| **Dev solo / indie hacker** | Usa 2–3 agentes no mesmo projeto | "O agente quebrou algo e não sei quando" | Timeline + restore em 1 clique |
| **Tech lead de time pequeno** | Revisa PRs feitos com ajuda de IA | "Não consigo auditar o que a IA fez antes do PR" | Relatório da sessão exportável |
| **Construtor de automações (n8n / agentes próprios)** | Agentes rodando em servidor ou workflow | "Não tenho log estruturado das ações do agente" | API de ingestão HTTP/OTel |
| **Empresa regulada** (pós-MVP) | Compliance, auditoria | "Preciso provar o que a IA tocou" | Logs imutáveis, retenção, exportação |

### 1.4 Objetivos e métricas do MVP

| Objetivo | Métrica | Meta para o beta |
|---|---|---|
| Instalação sem atrito | Tempo do download até a 1ª sessão registrada | < 5 min (p50) |
| Registro confiável | % de mudanças de arquivo capturadas vs `git diff` de controle | ≥ 99,5% |
| Baixo custo | Overhead de CPU do daemon durante sessão ativa | < 3% de um núcleo (média) |
| | RAM do daemon ocioso | < 60 MB |
| | Disco por sessão típica (repo médio, ~50 arquivos alterados) | < 5 MB após deduplicação |
| Recuperação útil | % de usuários ativos que fizeram ≥ 1 restore em 30 dias | ≥ 25% |
| Retenção | Usuários ativos semanais na semana 4 / semana 1 | ≥ 40% |

### 1.5 Escopo do MVP

**Dentro**

1. **Sessões** — início/fim automáticos (via hook ou wrapper) ou manuais (`agenttrace start/stop`). Metadados: agente, versão, modelo (quando disponível), diretório, branch e commit do git, usuário do SO.
2. **Snapshots** — snapshot de base no início da sessão e antes de cada ação que escreve arquivos (quando há hook), ou por janela de tempo (quando só há watcher). Armazenamento endereçado por conteúdo e deduplicado.
3. **Timeline** — eventos ordenados: prompt do usuário, chamada de ferramenta, comando de shell (com exit code e duração), arquivo criado/alterado/apagado/renomeado, instalação de dependência, erro, fim da sessão.
4. **Diff** — entre dois snapshots quaisquer, por arquivo ou por sessão inteira; lado a lado e unificado; detecção de binário e de renomeação.
5. **Restore** — da sessão inteira, de um evento ou de arquivos selecionados; sempre com prévia (dry-run) e sempre tirando um snapshot "pré-restore" (o restore pode ser desfeito).
6. **Adaptadores do MVP:** Claude Code (hooks nativos), wrapper genérico de CLI (`agenttrace run -- <comando>`), API HTTP de ingestão (para n8n e agentes próprios). Gemini CLI, Codex e Cursor entram na fase beta (ver roadmap).
7. **Interfaces:** CLI + UI web local (servida pelo próprio daemon em `127.0.0.1`).

**Fora do MVP (explicitamente)**

- Sincronização em nuvem, contas, times.
- Bloquear ou aprovar ações em tempo real (guardrails/políticas). Fica para a v2; o MVP **observa**, não intercepta.
- Capturar tokens, custo ou chamadas ao LLM (isso é o território do Langfuse/LangSmith; integramos via OTel depois).
- Agentes em nuvem (Codex cloud, Devin, etc.), só agentes que tocam o disco local.
- Rastrear mudanças fora da raiz do projeto (ex.: `~/.bashrc`, pacotes globais). No MVP só registramos o comando que as causou.

### 1.6 Requisitos funcionais

| ID | Requisito | Prioridade |
|---|---|---|
| RF-01 | `agenttrace init` registra um projeto (diretório) sem criar conta | P0 |
| RF-02 | Detectar agentes instalados e oferecer instalação do adaptador (ex.: escrever hooks do Claude Code) com confirmação | P0 |
| RF-03 | Criar sessão automaticamente quando um agente com adaptador inicia no projeto | P0 |
| RF-04 | `agenttrace run -- <cmd>` abre sessão, executa o agente num PTY e fecha a sessão ao terminar | P0 |
| RF-05 | Snapshot de base em < 2 s para um repo de 10 mil arquivos (incremental após o 1º) | P0 |
| RF-06 | Capturar criação, edição, remoção e renomeação de arquivos dentro do projeto | P0 |
| RF-07 | Atribuir cada mudança de arquivo a um evento do agente quando houver adaptador, com nível de confiança | P0 |
| RF-08 | Timeline filtrável por tipo de evento, arquivo e agente | P0 |
| RF-09 | Diff entre quaisquer dois pontos da timeline | P0 |
| RF-10 | Restore com prévia, detecção de conflito (arquivo mudou depois da sessão) e snapshot pré-restore | P0 |
| RF-11 | Respeitar `.gitignore` + `.agenttraceignore`; excluir pastas pesadas por padrão (`node_modules`, `target`, `.venv`, `dist`) mas **registrar** que foram alteradas | P0 |
| RF-12 | Ocultar segredos em comandos, saídas e no conteúdo de arquivos sensíveis (`.env`, chaves) | P0 |
| RF-13 | API HTTP local `POST /v1/events` para agentes próprios e n8n | P1 |
| RF-14 | Exportar sessão como Markdown/JSON (relatório para PR) | P1 |
| RF-15 | Busca de texto em eventos e comandos | P1 |
| RF-16 | Política de retenção (ex.: manter 30 dias / 5 GB) com coleta de lixo dos blobs | P1 |
| RF-17 | Comparar duas sessões (ex.: Claude vs Codex na mesma tarefa) | P2 |

### 1.7 Requisitos não funcionais

- **Local-first:** nenhuma chamada de rede para fora da máquina por padrão. Telemetria só por opt-in explícito e anônima.
- **Privacidade:** dados em `~/.agenttrace/` (ou caminho configurável), arquivos com permissão `0600`. Criptografia em repouso opcional (pós-MVP).
- **Binário único:** daemon + CLI + UI embutida em um executável (Linux x64/arm64, macOS universal, Windows x64).
- **Falha segura:** se o AgentTrace cair, o agente continua funcionando. Hooks com timeout curto (≤ 300 ms) e saída "fail-open".
- **Nunca destrutivo sem prévia:** nenhuma operação de restore sem dry-run e snapshot pré-restore.

### 1.8 Fluxos principais (UX)

**Primeiro uso (meta: < 5 min)**
```
$ curl -fsSL get.agenttrace.dev | sh      # ou brew / winget / cargo
$ cd meu-projeto && agenttrace init
  ✓ Projeto registrado
  ✓ Claude Code detectado → instalar hooks? [S/n]
  ✓ Daemon iniciado em http://127.0.0.1:7777
$ claude                                  # usa normalmente
$ agenttrace open                         # abre a timeline
```

**"A IA quebrou algo"**
Timeline → filtrar por arquivo quebrado → ver o evento que o alterou (com o prompt e o comando ao lado) → "Restaurar este arquivo para antes deste evento" → prévia → confirmar.

**Revisão de PR**
`agenttrace export --session last --format md` → cola no PR: resumo, comandos executados, arquivos tocados, dependências adicionadas.

### 1.9 Telas da UI do MVP

1. **Projetos / Sessões** — lista com agente, duração, nº de arquivos, status (ok / erro / restaurada).
2. **Sessão (timeline)** — coluna de eventos à esquerda; painel de detalhe à direita (comando + saída, ou diff do arquivo).
3. **Diff** — seletor "de → até" (dois pontos da timeline), árvore de arquivos alterados, diff lado a lado.
4. **Restore** — prévia: arquivos que serão sobrescritos, criados ou apagados; conflitos destacados.
5. **Configurações** — adaptadores, regras de ignorar, retenção, uso de disco.

---

## 2. Arquitetura

### 2.1 Visão geral

```
 ┌──────────────── Fontes de eventos ────────────────┐
 │ Claude Code hooks │ Gemini/Codex/Cursor hooks │    │
 │ agenttrace run (PTY wrapper) │ HTTP/OTel ingest   │
 └──────────┬───────────────┬───────────────┬────────┘
            │ (unix socket / named pipe / HTTP local)
            ▼
 ┌──────────────────────── agenttraced (Rust, Tokio) ───────────────────────┐
 │                                                                          │
 │  Ingest API (Axum) ──► Normalizer ──► Event Bus (tokio::mpsc/broadcast)  │
 │                                          │            │          │       │
 │  FS Watcher (notify) ───────────────────►│            ▼          ▼       │
 │                                          ▼      Correlator   SSE para UI │
 │                                   Snapshot Engine     │                  │
 │                                    (hash BLAKE3,      ▼                  │
 │                                     zstd, CAS)   Writer (lotes)          │
 │                                          │            │                  │
 │                                          ▼            ▼                  │
 │                              ~/.agenttrace/blobs   SQLite (WAL)          │
 │                                                                          │
 │  Query API (Axum REST) ◄── UI React (embutida via rust-embed)            │
 │  Diff Engine (similar) · Restore Engine · GC/Retenção                    │
 └──────────────────────────────────────────────────────────────────────────┘
            ▲
            │  CLI `agenttrace` (mesmo binário, fala com o daemon)
```

### 2.2 Componentes

**1. Daemon `agenttraced`**
- Processo de usuário (não root), um por usuário do SO. Inicia sob demanda pela CLI ou pelo hook, ou como serviço (systemd user / launchd / Windows Task).
- Runtime Tokio; tarefas separadas para ingestão, watcher, snapshot, writer e API.
- Escuta em `127.0.0.1:7777` (HTTP) e em um socket de domínio Unix / named pipe (hooks, com latência menor).

**2. Camada de captura (adaptadores)**

| Fonte | Mecanismo | O que fornece | Fase |
|---|---|---|---|
| **Claude Code** | Hooks nativos (`SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `Stop`, `SessionEnd`) configurados em `.claude/settings.json`, chamando `agenttrace hook claude` | Prompt, ferramenta, argumentos, resultado, id da sessão | MVP |
| **Wrapper genérico** | `agenttrace run -- <cmd>` executa o agente num PTY (`portable-pty`), grava stdin/stdout e acompanha a árvore de processos | Sessão, saída do terminal, processos filhos | MVP |
| **HTTP ingest** | `POST /v1/sessions`, `POST /v1/events` (JSON) + nó n8n da comunidade | O que o agente próprio decidir enviar | MVP |
| **Gemini CLI** | Hooks / extensões do Gemini CLI | Ferramentas e prompts | Beta |
| **OpenAI Codex CLI** | Hooks/notify + leitura dos logs de sessão locais | Comandos, patches | Beta |
| **Cursor** | Hooks do Cursor (`beforeShellExecution`, `afterFileEdit`, etc.) | Edições e comandos | Beta |
| **OTel** | Receptor OTLP/HTTP com as convenções GenAI | Spans de agentes instrumentados | v1.1 |
| **Ollama agents** | Não há "agente Ollama" padrão: cobertos pelo wrapper + HTTP ingest + SDKs | — | MVP (via genéricos) |

> As APIs de hooks de cada agente mudam com frequência. Cada adaptador fica num módulo versionado, com teste de contrato contra a versão do agente (ver Riscos).

**3. FS Watcher (a fonte de verdade)**
- Crate `notify` (inotify / FSEvents / ReadDirectoryChangesW) com debounce de 50–150 ms.
- Filtro por `.gitignore` (crate `ignore`) + regras próprias.
- Para pastas excluídas (ex.: `node_modules`) registra apenas "diretório alterado + comando provável", sem copiar conteúdo.
- Fallback de reconciliação: ao fim de cada evento e da sessão, faz um *rescan* incremental (mtime + tamanho → re-hash só do que mudou). Isso cobre eventos perdidos pelo watcher (overflow do inotify, coalescência no macOS).

**4. Correlator (atribuição)**
Liga cada mudança de arquivo à ação do agente que a causou:
1. **Determinístico (confiança alta):** existe um `PreToolUse` e um `PostToolUse` para uma ferramenta de escrita; o diff entre o snapshot pré e o pós é atribuído àquela chamada.
2. **Janela temporal (confiança média):** mudança ocorrida durante um comando de shell em execução, iniciado pela sessão.
3. **Sem atribuição (confiança baixa):** mudança durante a sessão, mas fora de qualquer ação conhecida. Pode ser do próprio usuário editando em paralelo, e a UI deixa isso explícito.

O campo `attribution_confidence` é exposto na UI. Preferimos dizer "não sei" a atribuir errado.

**5. Snapshot Engine (CAS)**
- **Blob store endereçado por conteúdo:** `blobs/ab/cdef…` = zstd(conteúdo), chave = BLAKE3 do conteúdo original. Deduplicação automática entre snapshots, sessões e projetos.
- **Manifesto:** um snapshot é uma lista `(caminho, hash, modo, tamanho, mtime)`. Snapshots incrementais guardam apenas as entradas alteradas em relação ao pai (`parent_snapshot_id`), e a árvore completa é reconstruída sob demanda.
- **Snapshot de base** na 1ª sessão de um projeto: varredura completa em paralelo (rayon dentro de `spawn_blocking`). Depois disso, só o que tem mtime/tamanho diferente é re-hasheado.
- **Limites:** arquivos > 20 MB (configurável) entram só por hash e metadados, sem conteúdo, e são marcados como "não restaurável" na UI.
- **Independente do git**, mas ciente dele: grava branch/HEAD e consegue mostrar "mudanças da sessão vs último commit". Não escreve nada em `.git`.

**6. Diff Engine**
- Crate `similar` (Myers/Patience), diff por linhas com realce intra-linha.
- Detecção de binário (bytes nulos / heurística), renomeação (mesmo hash, caminho diferente) e "arquivo gerado" (lockfiles colapsados por padrão).
- Calculado sob demanda e cacheado em memória (LRU). Não é persistido, porque pode ser recalculado a partir dos blobs.

**7. Restore Engine**
1. Resolve o snapshot alvo e calcula o plano (sobrescrever / criar / apagar).
2. **Detecção de conflito:** compara o estado atual do disco com o último snapshot conhecido; se o arquivo mudou fora do AgentTrace, marca como conflito e exige escolha explícita.
3. Tira um **snapshot pré-restore** (o restore é reversível).
4. Escreve de forma atômica por arquivo (escreve em temporário → `fsync` → `rename`).
5. Pausa o watcher para os caminhos restaurados e registra um evento `restore` na timeline.
6. Restore parcial: arquivos selecionados ou "tudo até o evento N".

> **Implementado (v0, `src/restore.rs`):** `ianinja-agenttrace snapshot [-m TEXTO] [--list]` e `ianinja-agenttrace restore [ALVO] [--dry-run] [--yes] [--force]`. Shadow snapshots no CAS próprio (BLAKE3), sem depender de Git. Sem ALVO, volta ao snapshot do último `run`. Garantias: prévia sempre exibida e confirmação `[s/N]` (padrão não, EOF cancela); snapshot `pre_restore` antes de qualquer escrita (todo restore pode ser desfeito); `.agenttrace/` nunca é lida nem escrita; caminhos do manifesto validados (sem `..`, absolutos ou `.agenttrace`); objetos verificados por hash antes de começar; symlinks no caminho abortam e nunca são seguidos; pastas ignoradas e arquivos > 50 MB ficam intactos; recusa se houver sessão `active` (salvo `--force`). Ainda não: detecção de conflito por arquivo, restore parcial, pausa do watcher.

**8. API (Axum)**
- REST JSON em `/api/v1/*` para a UI e a CLI; SSE em `/api/v1/stream` para a timeline ao vivo.
- **Segurança local:** bind apenas em loopback; token aleatório gerado no primeiro boot (`~/.agenttrace/token`, `0600`), exigido em todas as rotas; verificação de `Host`/`Origin` contra DNS rebinding e CSRF; CORS fechado.

**9. Frontend**
- React + TypeScript + Vite + Tailwind; TanStack Query para os dados; virtualização (TanStack Virtual) para timelines longas; editor de diff baseado em Monaco diff ou CodeMirror merge (escolher pelo tamanho do bundle).
- Build estático embutido no binário (`rust-embed`): nada de Node em runtime.

**10. Redação de segredos**
- Antes de persistir: regex de provedores conhecidos (AWS, OpenAI, Anthropic, GitHub, Stripe…) + heurística de entropia para strings longas. Valores substituídos por `«redacted:tipo:hash-curto»`.
- Arquivos sensíveis (`.env*`, `*.pem`, `id_rsa*`, `*.key`) são tratados de forma especial: por padrão só guardamos hash e diff de **chaves** (ex.: "`DATABASE_URL` alterada"), sem os valores. O restore desses arquivos exige opt-in por projeto (aí o conteúdo é guardado, de preferência criptografado).

### 2.3 Estrutura de crates (workspace Cargo)

```
agenttrace/
  crates/
    at-core        # tipos de domínio, IDs (ULID), erros
    at-store       # SQLite (sqlx), migrações, repositórios
    at-cas         # blob store, hashing, compressão, GC
    at-watch       # watcher + regras de ignorar + rescan
    at-snapshot    # manifestos, snapshots incrementais
    at-diff        # diff/rename/binário
    at-restore     # plano, conflitos, escrita atômica
    at-adapters    # claude, gemini, codex, cursor, pty, http
    at-redact      # redação de segredos
    at-api         # rotas Axum, auth, SSE
    at-cli         # binário `agenttrace` (daemon + cliente)
  web/             # React + Vite + Tailwind
```

### 2.4 Fluxo de um evento (Claude Code editando um arquivo)

```
1. Claude Code dispara PreToolUse(Edit, file=src/app.ts)
2. hook → `agenttrace hook claude` → socket → daemon      (< 20 ms, fail-open)
3. daemon: Event(tool_call_started) + snapshot "pré" incremental de src/app.ts
4. Claude edita o arquivo → watcher emite Modify(src/app.ts)
5. PostToolUse → daemon: Event(tool_call_finished) + snapshot "pós"
6. Correlator liga file_change(src/app.ts) → tool_call (confiança alta)
7. Writer grava em lote no SQLite; SSE avisa a UI aberta
```

### 2.5 Escolhas técnicas e justificativas

| Decisão | Escolha | Por quê | Alternativa descartada |
|---|---|---|---|
| Acesso ao SQLite | `sqlx` (SQLite, WAL) com uma conexão de escrita dedicada | Queries verificadas em compilação, async; um writer evita `SQLITE_BUSY` | `rusqlite` (bom, mas síncrono; candidato se o `sqlx` pesar no binário) |
| Hash | BLAKE3 | Muito rápido, paralelizável | SHA-256 (mais lento, sem ganho aqui) |
| Compressão | zstd nível 3 | Ótima razão velocidade/tamanho | gzip |
| IDs | ULID | Ordenáveis por tempo, bons para timeline | UUIDv4 |
| Armazenamento de snapshot | CAS próprio | Independe de git, cobre arquivos ignorados, dedup global | Repositório git "sombra" (simples, mas lento em repos grandes e conflita com tooling git) |
| Transporte dos hooks | Socket Unix / named pipe | Latência baixa, sem porta exposta | HTTP para tudo |

---

## 3. Modelo de dados

### 3.1 Layout em disco

```
~/.agenttrace/
  agenttrace.db          # SQLite (WAL)
  blobs/ab/cd/abcd…zst   # conteúdo endereçado por BLAKE3
  token                  # token da API local (0600)
  config.toml            # configurações globais
  logs/                  # logs do daemon (rotacionados)
<projeto>/.agenttraceignore   # opcional, regras extras
```

### 3.2 Entidades (SQLite)

> Tipos: `TEXT` para ULIDs e enums, `INTEGER` para timestamps (unix ms) e tamanhos, `BLOB` para hashes (32 bytes), `TEXT` JSON para payloads flexíveis.

**projects**
| coluna | tipo | nota |
|---|---|---|
| id | TEXT PK | ULID |
| root_path | TEXT UNIQUE | caminho canônico |
| name | TEXT | |
| git_remote | TEXT NULL | |
| created_at | INTEGER | |
| settings_json | TEXT | ignores, retenção, opt-ins |

**agents** (catálogo de agentes vistos)
| coluna | tipo | nota |
|---|---|---|
| id | TEXT PK | |
| kind | TEXT | `claude_code`, `cursor`, `codex`, `gemini_cli`, `n8n`, `ollama`, `custom` |
| version | TEXT NULL | |
| adapter_version | TEXT | versão do nosso adaptador |
| UNIQUE(kind, version) | | |

**sessions**
| coluna | tipo | nota |
|---|---|---|
| id | TEXT PK | ULID |
| project_id | TEXT FK | |
| agent_id | TEXT FK | |
| external_session_id | TEXT NULL | id da sessão no agente (ex.: Claude) |
| source | TEXT | `hook`, `wrapper`, `http`, `manual` |
| model | TEXT NULL | |
| git_branch / git_head | TEXT NULL | estado no início |
| base_snapshot_id | TEXT FK | |
| final_snapshot_id | TEXT FK NULL | |
| status | TEXT | `active`, `completed`, `failed`, `aborted`, `restored` |
| started_at / ended_at | INTEGER | |
| summary_json | TEXT NULL | contagens: arquivos, comandos, erros |

**events** (a timeline; tabela central, só inserção)
| coluna | tipo | nota |
|---|---|---|
| id | TEXT PK | ULID (ordem temporal) |
| session_id | TEXT FK | |
| seq | INTEGER | ordem monotônica dentro da sessão |
| parent_event_id | TEXT NULL | ex.: file_change → tool_call |
| type | TEXT | `session_start`, `user_prompt`, `agent_message`, `tool_call`, `command`, `file_change`, `dependency_change`, `error`, `snapshot`, `restore`, `session_end`, `custom` |
| ts_start / ts_end | INTEGER | |
| status | TEXT NULL | `ok`, `error`, `running` |
| snapshot_before_id / snapshot_after_id | TEXT NULL | |
| attribution_confidence | TEXT NULL | `high`, `medium`, `low` |
| payload_json | TEXT | conteúdo específico do tipo (já com redação aplicada) |
| UNIQUE(session_id, seq) | | |

Exemplos de `payload_json`:
- `tool_call`: `{ "tool": "Edit", "input": {...}, "output_preview": "...", "external_id": "toolu_…" }`
- `command`: `{ "cmd": "npm install zod", "cwd": "...", "exit_code": 0, "duration_ms": 4210, "stdout_blob": "<hash>", "stderr_blob": "<hash>" }`
- `dependency_change`: `{ "manager": "npm", "added": ["zod@3.23"], "removed": [], "manifest": "package.json" }`

**file_changes** (consulta rápida "quem mexeu neste arquivo")
| coluna | tipo | nota |
|---|---|---|
| id | INTEGER PK | |
| event_id | TEXT FK | o evento `file_change` |
| session_id | TEXT FK | desnormalizado para consulta |
| path | TEXT | relativo à raiz |
| old_path | TEXT NULL | renomeação |
| change_type | TEXT | `create`, `modify`, `delete`, `rename` |
| hash_before / hash_after | BLOB NULL | |
| lines_added / lines_removed | INTEGER NULL | |
| content_captured | INTEGER | 0 se excluído/grande/sensível |
| INDEX(session_id, path), INDEX(path) | | |

**snapshots**
| coluna | tipo | nota |
|---|---|---|
| id | TEXT PK | |
| project_id | TEXT FK | |
| session_id | TEXT FK NULL | |
| parent_snapshot_id | TEXT NULL | incremental |
| kind | TEXT | `base`, `pre_event`, `post_event`, `periodic`, `pre_restore`, `final` |
| file_count / total_bytes | INTEGER | árvore completa |
| created_at | INTEGER | |

**snapshot_entries** (só o delta em relação ao pai)
| coluna | tipo | nota |
|---|---|---|
| snapshot_id | TEXT FK | |
| path | TEXT | |
| blob_hash | BLOB NULL | NULL = apagado neste snapshot (tombstone) |
| mode | INTEGER | permissões/executável |
| size | INTEGER | |
| mtime | INTEGER | |
| PK(snapshot_id, path) | | |

**blobs**
| coluna | tipo | nota |
|---|---|---|
| hash | BLOB PK | BLAKE3 |
| size_raw / size_stored | INTEGER | |
| ref_count | INTEGER | para GC |
| is_sensitive | INTEGER | criptografado/restrito |
| created_at | INTEGER | |

**restores**
| coluna | tipo | nota |
|---|---|---|
| id | TEXT PK | |
| project_id | TEXT FK | |
| target_snapshot_id | TEXT FK | |
| pre_restore_snapshot_id | TEXT FK | permite desfazer |
| scope_json | TEXT | arquivos ou "tudo" |
| conflicts_json | TEXT | |
| status | TEXT | `planned`, `applied`, `failed`, `reverted` |
| created_at | INTEGER | |

**Busca:** tabela virtual FTS5 `events_fts(event_id, text)` alimentada por comandos, prompts e mensagens (texto já redigido).

### 3.3 Regras de integridade

- `events` e `snapshot_entries` são **append-only** (nada de UPDATE em conteúdo; só `status`/`ts_end` de eventos em andamento).
- O GC remove um blob só quando `ref_count = 0` e nenhuma sessão retida o referencia; roda em transação e nunca durante um restore.
- Migrações versionadas (`sqlx migrate`), com backup automático do `.db` antes de cada migração.
- Esquema pronto para um **hash encadeado** por evento (`prev_hash`) na v2, para dar trilha de auditoria à prova de adulteração (compliance).

---

## 4. Roadmap do MVP

Premissa: 2 engenheiros Rust + 1 frontend + 0,5 design/produto. Total ≈ **12 semanas** até o beta público.

| Fase | Semanas | Entregas | Critério de saída |
|---|---|---|---|
| **0. Spikes** | 1–2 | Protótipos: watcher + rescan em repo de 100 mil arquivos (Linux/macOS/Windows); hooks do Claude Code ponta a ponta; CAS com BLAKE3+zstd; benchmark de escrita no SQLite | Números de desempenho confirmam as metas da seção 1.4 ou geram ajuste de escopo |
| **1. Núcleo** | 3–5 | Daemon, esquema SQLite, CAS, snapshots incrementais, watcher com ignorar, CLI (`init`, `start`, `stop`, `status`, `log`), redação de segredos v1 | Sessão manual gravada e consultável via CLI; zero perda contra `git diff` de controle |
| **2. Captura** | 5–7 | Adaptador Claude Code (instalação automática dos hooks), `agenttrace run` (PTY), API HTTP de ingestão, correlator com confiança | Sessão real do Claude Code com atribuição alta em ≥ 95% das edições |
| **3. UI** | 6–9 | Lista de sessões, timeline ao vivo (SSE), diff lado a lado, busca, UI embutida no binário | 5 usuários internos usando no dia a dia por 1 semana |
| **4. Restore** | 8–10 | Plano + prévia, conflitos, snapshot pré-restore, escrita atômica, undo do restore, export Markdown | Suite de testes de restore (incl. fuzz de árvores aleatórias) 100% verde |
| **5. Beta fechado** | 10–11 | Adaptadores Gemini CLI e Codex; instaladores (brew, script, winget, `.deb`); retenção/GC; docs | 50 beta testers; métricas instrumentadas (opt-in) |
| **6. Beta público** | 12 | Adaptador Cursor; nó n8n da comunidade; lançamento open source | Ver metas da seção 1.4 |

**Pós-MVP (v1.x / v2)**
- v1.1: receptor OTel, comparação entre sessões, relatório "explicar esta sessão" com LLM local (Ollama) opcional.
- v1.2: extensão VS Code / Cursor (timeline dentro do editor), integração GitHub (anexar relatório ao PR).
- v2: **guardrails** (bloquear `rm -rf`, push forçado e escrita fora do projeto via hooks Pre*), sync de times criptografado de ponta a ponta, trilha de auditoria encadeada, SSO.

---

## 5. Riscos técnicos

| # | Risco | Prob. | Impacto | Mitigação |
|---|---|---|---|---|
| R1 | **Atribuição errada**: watcher não sabe qual processo alterou o arquivo; usuário e agente editam ao mesmo tempo | Alta | Alto (destrói confiança) | Confiança explícita por evento; atribuição determinística via hooks Pre/Post; nunca afirmar autoria sem evidência. Estudar eBPF/fanotify (Linux) e Endpoint Security (macOS) como opção avançada, sem tornar root obrigatório |
| R2 | **Perda de eventos do watcher** (overflow do inotify, coalescência do FSEvents, buffer do Windows) | Média | Alto | Rescan incremental de reconciliação ao fim de cada ação e da sessão; alertar se `max_user_watches` estiver baixo; teste de comparação contra `git diff` na CI |
| R3 | **Desempenho em monorepos** (500 mil+ arquivos) e no snapshot de base | Média | Alto | Hash paralelo, ignores agressivos por padrão, snapshot de base em background com progresso, cache de mtime/tamanho, limite configurável |
| R4 | **Crescimento de disco** | Média | Médio | Dedup CAS + zstd, limite de tamanho por arquivo, retenção + GC, painel de uso de disco |
| R5 | **Restore que destrói trabalho do usuário** | Baixa | Crítico | Dry-run obrigatório, detecção de conflito, snapshot pré-restore, escrita atômica, testes de propriedade/fuzz, restore nunca toca `.git` |
| R6 | **Instabilidade das APIs de hooks dos agentes** (mudam a cada release) | Alta | Médio | Adaptadores isolados e versionados; testes de contrato com versões fixadas; o watcher garante captura mínima mesmo se o adaptador quebrar; telemetria opt-in de "adaptador falhou" |
| R7 | **Vazamento de segredos** (comandos, saídas, `.env` armazenados em texto) | Média | Crítico | Redação antes de persistir; tratamento especial de arquivos sensíveis; permissões `0600`; criptografia em repouso opcional (chave no keychain do SO) |
| R8 | **Superfície de ataque da API local** (DNS rebinding, CSRF, outro usuário da máquina) | Média | Alto | Só loopback, token obrigatório, checagem de `Host`/`Origin`, socket Unix com permissão de usuário, sem execução de comandos via API no MVP |
| R9 | **Latência dos hooks atrasando o agente** | Média | Médio | Hook envia via socket e retorna; trabalho pesado assíncrono no daemon; timeout de 300 ms com fail-open; se o daemon estiver fora, o hook grava num spool local e reenvia depois |
| R10 | **Contenção/corrupção no SQLite** | Baixa | Alto | WAL, um único writer com escrita em lotes, `synchronous=NORMAL`, checkpoints periódicos, backup antes de migração, `PRAGMA integrity_check` no boot |
| R11 | **Diferenças entre plataformas** (caminhos, case-insensitive no macOS/Windows, symlinks, permissões, CRLF) | Alta | Médio | Normalização de caminhos no `at-core`; CI em matriz de 3 SOs; symlinks registrados como links, nunca seguidos para fora da raiz |
| R12 | **Mudanças fora do projeto** (instalações globais, `~/.config`) não são restauráveis | Alta | Médio | Ser transparente: o comando é registrado e a UI marca "efeito fora do projeto, não restaurável" |
| R13 | **Concorrência com checkpoints nativos** (Claude Code rewind, Cursor) | Alta | Médio (produto) | Posicionar como complemento cross-agent que também cobre edições via shell; importar checkpoints nativos quando possível |

---

## 6. Estratégia de produto

### 6.1 Posicionamento

> **"O git diz o que mudou. O AgentTrace diz o que a IA fez, por quê, e te devolve o controle."**

O AgentTrace não é mais uma ferramenta de observabilidade de LLM. Ele observa **ações no mundo real** (arquivos e comandos), em **todos os agentes**, **na sua máquina**.

### 6.2 Cenário competitivo

| Alternativa | O que faz bem | Lacuna que exploramos |
|---|---|---|
| **Git** | Versionamento definitivo | Manual, só no commit; ignora arquivos ignorados; não guarda contexto do agente |
| **Checkpoints nativos** (Claude Code, Cursor) | Integrados, zero setup | Presos a um agente; geralmente não cobrem mudanças via shell; sem timeline unificada nem auditoria exportável |
| **LangSmith / Langfuse / Helicone / Arize** | Traces de chamadas ao LLM, custo, avaliação | Foco no LLM, não no efeito no disco; cloud-first; exigem instrumentar código |
| **Time Machine / snapshots do SO** | Backup completo | Sem granularidade por ação, sem contexto, sem diff |

**Fosso competitivo:** (1) captura cross-agent com o filesystem como verdade; (2) formato de dados aberto de "execution memory" (podemos propor uma especificação aberta); (3) confiança de marca no nicho local-first/privacidade; (4) o dataset local do usuário vira base para recursos de IA (explicar sessão, detectar padrões de quebra) sem sair da máquina.

### 6.3 Modelo de negócio: open core

| Plano | Preço (hipótese) | Conteúdo |
|---|---|---|
| **Community** (open source, Apache-2.0) | Grátis | Tudo do MVP: captura, timeline, diff, restore, CLI, UI, adaptadores |
| **Pro** (individual) | US$ 9–12/mês | Criptografia em repouso, retenção ilimitada com arquivamento, "explicar sessão" com LLM (local ou BYO key), relatórios para PR, extensão de IDE |
| **Team** | US$ 20–25/usuário/mês | Sync opcional criptografado de ponta a ponta, sessões compartilhadas, guardrails/políticas por projeto, integração GitHub/GitLab |
| **Enterprise** | Sob consulta | Self-hosted, SSO/SCIM, trilha de auditoria à prova de adulteração, retenção para compliance (LGPD, SOC 2, ISO 42001), suporte |

Regra de ouro: **nada que hoje é local e grátis vira pago depois.** O pago acrescenta colaboração, compliance e conveniência.

### 6.4 Go-to-market

1. **Fase 1, comunidade (meses 0–3):** lançamento open source; conteúdo do canal IA Ninja (Reels/Shorts "a IA apagou meu projeto e eu recuperei em 10 s", tutoriais com Claude Code e Cursor); Show HN, Product Hunt, comunidades BR de dev e IA; documentação bilíngue PT/EN desde o dia 1.
2. **Fase 2, integrações (meses 3–6):** nó n8n na comunidade oficial, extensão de IDE, parcerias com criadores de conteúdo de agentes; template "relatório de sessão" no PR como gerador de viralidade (cada PR expõe a marca).
3. **Fase 3, times (meses 6–12):** plano Team; casos de uso de auditoria de IA em agências e consultorias (incluindo clientes de automação da própria IA Ninja); conteúdo sobre governança de IA.

### 6.5 Métricas norte

- **North Star:** *sessões de agente registradas por semana* (mede adoção real e hábito).
- **Ativação:** 1ª sessão registrada em < 5 min e 1ª abertura da timeline.
- **Momento "aha":** 1º restore bem-sucedido (forte preditor de retenção, a validar).
- **Qualidade:** taxa de atribuição alta; bugs de restore (meta: zero de perda de dados).
- **Comercial (pós-beta):** conversão Community → Pro ≥ 2–3%; estrelas no GitHub e instalações semanais como indicadores de topo de funil.

### 6.6 Princípios de produto (para decidir trade-offs)

1. **Verdade antes de inteligência:** registrar fielmente vem antes de resumir com IA.
2. **Nunca piorar a vida do agente:** fail-open, latência imperceptível.
3. **Reversível por padrão:** toda ação do AgentTrace pode ser desfeita.
4. **Privado por padrão:** nada sai da máquina sem opt-in explícito.
5. **Zero configuração para o caso comum:** `init` e pronto.

---

## 7. Decisões em aberto

| Tema | Opções | Recomendação inicial |
|---|---|---|
| Licença do core | Apache-2.0 vs AGPL vs BSL | Apache-2.0 (adoção máxima; o diferencial pago está em sync/compliance) |
| Daemon persistente vs sob demanda | Serviço do SO vs iniciado pelo hook | Sob demanda no MVP, serviço opcional |
| Captura de conversa completa do agente | Guardar todas as mensagens vs só prompts e ações | Prompts + ações por padrão; conversa completa por opt-in (tamanho e privacidade) |
| Editor de diff | Monaco vs CodeMirror 6 | CodeMirror 6 (bundle menor), validar no spike |
| Distribuição desktop | Só daemon + navegador vs app Tauri | Navegador no MVP; Tauri para a v1.2 se houver demanda (reaproveita o mesmo React) |
| Domínio/CLI | `agenttrace` vs `at` | `agenttrace` (o nome `at` conflita com o utilitário Unix `at`) |
