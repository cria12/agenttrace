# Changelog

Todas as mudanças relevantes do AgentTrace ficam aqui. O formato segue
[Keep a Changelog](https://keepachangelog.com/pt-BR/1.1.0/) e o projeto usa
[versionamento semântico](https://semver.org/lang/pt-BR/).

## [Não lançado]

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

[Não lançado]: https://github.com/cria12/agenttrace/compare/v0.1.1...HEAD
[0.1.1]: https://github.com/cria12/agenttrace/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/cria12/agenttrace/releases/tag/v0.1.0
