# Changelog

Todas as mudanças relevantes do AgentTrace ficam aqui. O formato segue
[Keep a Changelog](https://keepachangelog.com/pt-BR/1.1.0/) e o projeto usa
[versionamento semântico](https://semver.org/lang/pt-BR/).

## [Não lançado]

## [0.1.2] - 2026-12-20

### Adicionado
- `autosave`: tira um snapshot sozinho assim que um agente de IA abre no
  projeto, mesmo sem `run`. Reconhece claude, codex, aider, gemini,
  cursor-agent, opencode, goose, copilot, amp, qwen e crush (lista e intervalo
  configuráveis em `autosave` no `config.json`). Os snapshots são do tipo
  `auto` e viram alvo padrão do `restore`. `--once` salva e sai.

### Corrigido
- `restore` apagava arquivos que ficaram fora do snapshot (maiores que 50 MB ou
  ilegíveis). Agora o manifesto registra esses arquivos e o restore nunca os
  toca.
- Nomes de arquivo que não são UTF-8 válido voltavam com outro nome. Agora são
  guardados byte a byte e restaurados idênticos.
- Symlinks e pastas vazias não eram desfeitos pelo `restore`. Agora são
  gravados no snapshot e restaurados (symlinks como links, sem segui-los).
- SIGTERM e SIGHUP deixavam a sessão `active` para sempre. Agora o sinal é
  repassado ao agente e a sessão termina como `aborted`. Sessões órfãs (o
  `run` morreu com SIGKILL) são fechadas automaticamente quando o processo
  não existe mais.
- `run` com vários argumentos (`run -- ls "meu arquivo"`) perdia as aspas.
  Agora cada argumento chega ao shell como foi passado.
  Quem escrevia `run sh -c "'exit 7'"` (aspas dentro do argumento) deve
  passar `run sh -c "exit 7"`.
- `/api/events?session=<id>` com uma sessão inexistente devolve 404 em vez de
  uma lista vazia.
- "1 mudanças registradas" no `run` e no dashboard.
- O build no Windows quebrava com `-D warnings` por uma função sem uso.

## [0.1.1] - 2026-11-28

### Adicionado
- Suporte a Windows: `run` executa o comando pelo `cmd.exe`, o nome padrão do
  agente ignora `.exe`/`.cmd`/`.bat` e a CI roda os testes no Windows.
- Binário `x86_64-pc-windows-msvc` (`.zip` + `.sha256`) nas releases.
- `install.ps1`: instalador para PowerShell. Baixa da release ou compila com
  `-FromSource`; `-Uninstall` desfaz.

## [0.1.0] - 2026-11-27

Primeira versão pública.

### Adicionado
- `init`: cria `.agenttrace/` com banco SQLite, snapshots e `config.json`.
- `run`: executa qualquer agente numa sessão registrada, com snapshot antes,
  captura de stdout/stderr, código de saída e mudanças de arquivo em tempo real.
- `watch`: acompanha os eventos no terminal (`tail -f` da caixa-preta), com
  filtro por sessão, `--all`, `--json` e `--no-follow`.
- `restore`: volta ao snapshot anterior ao último `run` (ou a qualquer
  snapshot/sessão), com `--dry-run` e backup automático do estado atual.
- `snapshot`: snapshots manuais e listagem.
- `serve`: API HTTP local (`/api/*`), stream SSE em tempo real e dashboard web
  embutido no binário, acessível só por `127.0.0.1`.
- Instalador `install.sh`, CI no GitHub Actions e documentação em `docs/`.

[Não lançado]: https://github.com/cria12/agenttrace/compare/v0.1.2...HEAD
[0.1.2]: https://github.com/cria12/agenttrace/compare/v0.1.1...v0.1.2
[0.1.1]: https://github.com/cria12/agenttrace/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/cria12/agenttrace/releases/tag/v0.1.0
