# Outros agentes

O AgentTrace funciona com qualquer coisa que rode no terminal. A regra é a
mesma para todos: coloque o comando do agente entre aspas depois de `run`.

| Agente | Comando |
|---|---|
| Codex CLI | `ianinja-agenttrace run "codex exec 'adicione testes ao parser'"` |
| Gemini CLI | `ianinja-agenttrace run "gemini -p 'documente a API'"` |
| Script próprio | `ianinja-agenttrace run "python agente.py --tarefa refatorar"` |
| Make, npm, etc. | `ianinja-agenttrace run --agent codegen "npm run generate"` |

As opções de cada CLI mudam com o tempo. Confira a documentação do agente.

## Agentes de editor (Cursor, Copilot, Windsurf…)

Eles rodam dentro do editor, então o `run` não consegue envolvê-los. Use
snapshots manuais como ponto de restauração:

```bash
ianinja-agenttrace snapshot -m "antes do agente do editor"
# ...peça a tarefa no editor...
ianinja-agenttrace restore --dry-run
```

## Seu próprio agente

Se você escreve o agente, pode ler `AGENTTRACE_SESSION_ID` para ligar seus
logs à sessão gravada:

```python
import os
session = os.environ.get("AGENTTRACE_SESSION_ID")  # None fora do AgentTrace
```

A API local (`ianinja-agenttrace serve`) permite consultar a sessão em tempo
real. Veja [docs/api.md](../docs/api.md).
