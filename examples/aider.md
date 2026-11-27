# Aider + AgentTrace

O [Aider](https://aider.chat) costuma fazer commits sozinho, mas não versiona
arquivos fora do git nem desfaz várias mensagens de uma vez. O AgentTrace
cobre os dois casos.

## Uma tarefa, sem interação

```bash
ianinja-agenttrace run "aider --yes-always --message 'adicione logs estruturados no módulo http'"
```

## Sessão interativa

```bash
ianinja-agenttrace run aider
```

Tudo o que o Aider escrever enquanto você conversa com ele fica na mesma
sessão.

## Desfazendo

O `restore` volta os arquivos ao estado de antes do `run`, mas **não mexe no
histórico do git**. Se o Aider fez commits, desfaça-os também:

```bash
ianinja-agenttrace restore
git log --oneline -5     # veja os commits do aider
git reset --soft HEAD~N  # se quiser apagá-los, mantendo a árvore restaurada
```

Antes de qualquer reset, confira com `git status` o que vai mudar.
