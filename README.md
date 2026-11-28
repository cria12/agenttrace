<div align="center">

# 🥷 AgentTrace

**A caixa-preta dos seus agentes de IA.**

Veja tudo o que um agente fez no seu projeto e desfaça em um comando.

[![CI](https://github.com/cria12/agenttrace/actions/workflows/ci.yml/badge.svg)](https://github.com/cria12/agenttrace/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/cria12/agenttrace?sort=semver)](https://github.com/cria12/agenttrace/releases)
[![Licença: MIT](https://img.shields.io/badge/licen%C3%A7a-MIT-blue.svg)](LICENSE)
![Rust 1.91+](https://img.shields.io/badge/rust-1.91%2B-orange.svg)
![100% local](https://img.shields.io/badge/dados-100%25%20locais-2ea44f.svg)

Um produto [IA Ninja](https://github.com/cria12)

</div>

---

Claude Code, Codex, Aider, Cursor e outros agentes de IA editam dezenas de
arquivos em segundos. Quando algo dá errado, ficam as perguntas: *o que ele
mudou? quando? como volto?*

O **AgentTrace** responde as três. Ele envolve qualquer agente, tira um
snapshot do projeto antes de começar e registra cada arquivo criado,
modificado ou apagado, além da saída e do código de retorno. Se não gostou do
resultado, `restore` devolve o projeto ao estado anterior, inclusive arquivos
que o git não versiona.

```bash
ianinja-agenttrace init
ianinja-agenttrace run "claude -p 'migre os testes para vitest'"
ianinja-agenttrace restore      # não gostou? volta tudo
```

## Por que usar

| | |
|---|---|
| 🎥 **Grava tudo** | Sessões, processos, stdout/stderr, código de saída e cada mudança de arquivo, com horário. |
| ⏪ **Desfaz qualquer coisa** | Snapshot automático antes de cada `run`. `restore` salva o estado atual antes de voltar, então até o restore pode ser desfeito. |
| 🔌 **Funciona com qualquer agente** | Não exige plugin nem SDK. Se roda no terminal, o AgentTrace grava. |
| 📺 **Ao vivo** | `watch` no terminal ou o dashboard web atualizando em ~150 ms. |
| 🔒 **100% local** | Um binário só, sem conta, sem nuvem e sem telemetria. Os dados ficam em `.agenttrace/`. |
| ⚡ **Leve** | Rust, SQLite em WAL e snapshots com deduplicação por conteúdo (BLAKE3). |

## Instalação

### Binário pronto (Linux e macOS)

Baixe o arquivo do seu sistema em
[Releases](https://github.com/cria12/agenttrace/releases), extraia e coloque
`ianinja-agenttrace` em uma pasta do `PATH`:

```bash
tar xzf ianinja-agenttrace-v0.1.1-x86_64-unknown-linux-gnu.tar.gz
install -m 0755 ianinja-agenttrace-*/ianinja-agenttrace ~/.local/bin/
```

### Windows

No PowerShell, o instalador baixa o `.zip` da última release, confere o
SHA-256, instala em `%LOCALAPPDATA%\Programs\ianinja-agenttrace` e adiciona a
pasta ao `PATH` do usuário:

```powershell
irm https://raw.githubusercontent.com/cria12/agenttrace/main/install.ps1 | iex
```

Ou à mão: baixe `ianinja-agenttrace-<versão>-x86_64-pc-windows-msvc.zip` em
[Releases](https://github.com/cria12/agenttrace/releases), extraia e ponha o
`ianinja-agenttrace.exe` numa pasta do `PATH`.

| Opção do `install.ps1` | Efeito |
|---|---|
| `-Version v0.1.1` | Instala uma release específica |
| `-InstallDir DIR` | Instala em outra pasta |
| `-FromSource` | Compila com `cargo` a partir do repositório clonado |
| `-NoDashboard` | Com `-FromSource`, pula o build do dashboard |
| `-Uninstall` | Remove o binário e tira a pasta do `PATH` |

No Windows o `run` executa o comando pelo `cmd.exe` (no Linux e no macOS, pelo
`sh`). Dentro do comando, use aspas duplas em vez de simples:

```powershell
ianinja-agenttrace run "claude -p ""migre os testes para vitest"""
```

### A partir do código (Linux e macOS)

Requisitos: [Rust 1.91+](https://rustup.rs). Para o dashboard web, também é
preciso o Node.js 20+.

```bash
git clone https://github.com/cria12/agenttrace
cd agenttrace
./install.sh
```

O instalador compila o dashboard e o binário e instala em `~/.local/bin`. Se
essa pasta não estiver no `PATH`, ele mostra como adicionar.

| Opção | Efeito |
|---|---|
| `--prefix DIR` | Instala em `DIR/bin` (ex.: `--prefix /usr/local`) |
| `--no-dashboard` | Pula o build do dashboard (só CLI e API) |
| `--uninstall` | Remove o binário instalado |

Confira com:

```bash
ianinja-agenttrace --version
```

## Começo rápido

```bash
cd meu-projeto
ianinja-agenttrace init                       # 1. cria .agenttrace/
echo ".agenttrace/" >> .gitignore             #    (nunca versione essa pasta)

ianinja-agenttrace run "aider --yes-always -m 'adicione logs'"   # 2. roda o agente
ianinja-agenttrace autosave                   #    ou deixe ligado: salva sozinho quando a IA abre

ianinja-agenttrace watch                      # 3. (em outro terminal) acompanha ao vivo
ianinja-agenttrace serve                      #    ou abre o dashboard: http://127.0.0.1:4545

ianinja-agenttrace restore --dry-run          # 4. vê o que voltaria
ianinja-agenttrace restore                    #    e volta
```

O tutorial completo está em [docs/comecando.md](docs/comecando.md).

## Comandos

| Comando | O que faz |
|---|---|
| [`init`](docs/comandos.md#init) | Prepara o projeto: cria `.agenttrace/` com banco, snapshots e config. |
| [`run <cmd>`](docs/comandos.md#run) | Executa o agente numa sessão gravada: snapshot antes, eventos durante e resultado no fim. |
| [`watch`](docs/comandos.md#watch) | `tail -f` da caixa-preta: eventos coloridos no terminal, ou JSON com `--json`. |
| [`restore [alvo]`](docs/comandos.md#restore) | Volta ao snapshot anterior ao último `run`, ou a qualquer snapshot ou sessão. |
| [`snapshot`](docs/comandos.md#snapshot) | Cria um ponto de restauração manual (`-m "antes da refatoração"`) ou lista os existentes (`--list`). |
| [`autosave`](docs/comandos.md#autosave) | Snapshot automático assim que um agente de IA (claude, codex, aider...) abre no projeto. |
| [`serve`](docs/comandos.md#serve) | API HTTP local e dashboard web em `127.0.0.1:4545`. |

```text
$ ianinja-agenttrace watch
14:02:11  3f9a1c2e  ▶ sessão iniciada    claude -p 'corrija os testes'
14:02:11  3f9a1c2e  ◆ snapshot           128 arquivos
14:02:14  3f9a1c2e  ~ modificado         src/parser.rs
14:02:15  3f9a1c2e  + criado             tests/parser_edge.rs
14:02:19  3f9a1c2e  - apagado            src/old_parser.rs
14:02:31  3f9a1c2e  ■ finalizado         código 0 · 20.4 s
```

## Dashboard

`ianinja-agenttrace serve` abre um painel em `http://127.0.0.1:4545` com:

- a **timeline ao vivo** das sessões e mudanças de arquivo;
- as **métricas**: sessões por status e por agente, duração, arquivos tocados;
- o **diff** de qualquer arquivo contra o snapshot;
- um **restore com um clique**, que mostra o plano e pede confirmação.

O dashboard vai embutido no binário, então não há servidor extra para instalar.
Veja [docs/dashboard.md](docs/dashboard.md).

## Como funciona

```text
            ┌──────────── ianinja-agenttrace run "agente …" ────────────┐
            │                                                          │
  snapshot ─┤  1. manifesto + blobs BLAKE3 → .agenttrace/snapshots/    │
            │  2. inicia o agente (shell) e captura stdout/stderr      │
  eventos  ─┤  3. watcher (inotify/FSEvents) → eventos de arquivo      │
            │  4. tudo vai para o SQLite (WAL) em .agenttrace/         │
            └──────────────────────────┬───────────────────────────────┘
                                       │
           watch (terminal) ◄──────────┼──────────► serve (API + SSE + dashboard)
                                       │
                              restore ◄┘  backup do estado atual → aplica o snapshot
```

Detalhes em [docs/arquitetura.md](docs/arquitetura.md).

## Integrações

O AgentTrace funciona com qualquer comando. Há exemplos prontos em
[`examples/`](examples/):

- [Claude Code](examples/claude-code.md)
- [Aider](examples/aider.md)
- [Codex CLI e outros](examples/outros-agentes.md)
- [CI (GitHub Actions)](examples/ci-github-actions.yml)
- [Agente de demonstração](examples/demo-agent.sh), para testar sem gastar tokens

## Documentação

| | |
|---|---|
| [Começando](docs/comecando.md) | Instalação e primeiro uso, passo a passo |
| [Comandos](docs/comandos.md) | Referência completa da CLI |
| [API HTTP](docs/api.md) | Endpoints, SSE e exemplos com `curl` |
| [Dashboard](docs/dashboard.md) | Uso e desenvolvimento do painel |
| [Arquitetura](docs/arquitetura.md) | Como os dados são gravados e restaurados |
| [FAQ](docs/faq.md) | Dúvidas comuns e solução de problemas |

## FAQ rápido

**Substitui o git?** Não, complementa. O git guarda o que você decidiu
versionar. O AgentTrace guarda o que o agente fez entre um commit e outro,
inclusive arquivos ignorados.

**Ocupa muito espaço?** Os snapshots guardam cada conteúdo uma vez só (dedup
por hash), e `node_modules`, `target`, `.git` e `dist` ficam de fora por padrão.

**Meus dados saem da máquina?** Nunca. A API só escuta em `127.0.0.1` e recusa
`Host` e `Origin` externos.

Mais respostas em [docs/faq.md](docs/faq.md).

## Contribuindo

Contribuições são bem-vindas! Leia o [CONTRIBUTING.md](CONTRIBUTING.md). Para
problemas de segurança, siga o [SECURITY.md](SECURITY.md).

## Licença

[MIT](LICENSE) © IA Ninja
