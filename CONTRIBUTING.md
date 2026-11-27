# Contribuindo com o AgentTrace

Obrigado pelo interesse! Este guia explica como preparar o ambiente, o que
esperamos de um pull request e como o projeto está organizado.

## Ambiente

| Ferramenta | Versão |
|---|---|
| Rust | 1.88 ou mais novo (`rustup update stable`) |
| Node.js | 20 ou mais novo (só para o dashboard) |

```bash
git clone https://github.com/ianinja/agenttrace
cd agenttrace
cargo build
cargo test
```

Dashboard em modo de desenvolvimento (com hot reload, usando a API de um
`serve` rodando em outro terminal):

```bash
cargo run -- serve            # terminal 1, num projeto com `init`
cd dashboard && npm ci && npm run dev   # terminal 2 → http://localhost:5173
```

## Antes de abrir o PR

```bash
cargo fmt --all
cargo clippy --all-targets -- -D warnings
cargo test
(cd dashboard && npm run lint && npm run build)
```

O CI roda exatamente esses passos.

## Diretrizes

- **Local primeiro.** Nada sai da máquina do usuário. Nenhuma telemetria,
  nenhuma chamada de rede além de `127.0.0.1`.
- **Nunca perder dados.** Toda operação destrutiva (restore) salva o estado
  atual antes. Se a sua mudança toca `restore.rs` ou `snapshot.rs`, inclua
  testes cobrindo o caminho de falha.
- **Custo baixo.** O `run` não pode atrasar o agente. Evite trabalho por evento
  no caminho quente; prefira lotes.
- **Mensagens em português**, curtas e acionáveis (diga o que fazer a seguir).
- Testes de integração da CLI ficam em `tests/cli.rs`; testes unitários, no
  próprio módulo.

## Estrutura

Veja [docs/arquitetura.md](docs/arquitetura.md).

## Commits e PRs

- Um assunto por PR. Descreva o problema, a solução e como testou.
- Atualize o `CHANGELOG.md` na seção "Não lançado".

## Código de conduta

Seja respeitoso. Discordâncias técnicas são bem-vindas; ataques pessoais, não.
