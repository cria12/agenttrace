# Claude Code + AgentTrace

O [Claude Code](https://docs.claude.com/en/docs/claude-code) roda no
terminal, então o AgentTrace grava a sessão sem nenhuma configuração extra.

## Modo não interativo (recomendado)

Com `-p`, o Claude Code executa a tarefa e sai. A sessão do AgentTrace fecha
junto, com o código de saída certo:

```bash
ianinja-agenttrace run "claude -p 'migre os testes de jest para vitest' --permission-mode acceptEdits"
```

- `--permission-mode acceptEdits` deixa o agente editar arquivos sem pedir
  confirmação. É aqui que o AgentTrace mais ajuda, porque tudo fica gravado e
  pode ser desfeito.
- O nome do agente na sessão será `claude`. Para separar tarefas, use
  `--agent`:

```bash
ianinja-agenttrace run --agent claude-migracao "claude -p '...'"
```

## Modo interativo

Também funciona. O terminal continua seu e o AgentTrace grava em segundo
plano até você sair do Claude Code:

```bash
ianinja-agenttrace run claude
```

## Depois

```bash
ianinja-agenttrace watch -n 50 --no-follow   # o que mudou
ianinja-agenttrace restore --dry-run         # o que o restore faria
ianinja-agenttrace restore                   # desfaz tudo
```

## Dica: sessão no prompt

O AgentTrace define `AGENTTRACE_SESSION_ID` no ambiente do agente. Peça ao
Claude para citá-lo no commit e você liga o commit à sessão gravada:

```bash
ianinja-agenttrace run "claude -p 'corrija o bug #42 e faça commit citando \$AGENTTRACE_SESSION_ID'"
```
