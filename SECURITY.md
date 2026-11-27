# Política de segurança

## Versões com suporte

| Versão | Suporte |
|---|---|
| 0.1.x | ✅ |

## Modelo de ameaça

O AgentTrace roda localmente e guarda cópias do seu projeto em
`.agenttrace/` — inclusive arquivos que o git ignora, como `.env`. Por isso:

- `.agenttrace/` **nunca** deve ser versionado nem compartilhado. Ele já entra
  na lista de ignorados do próprio AgentTrace; adicione-o ao seu `.gitignore`.
- O `serve` só escuta em `127.0.0.1` e recusa requisições cujo `Host` ou
  `Origin` não sejam locais, para bloquear DNS rebinding e sites maliciosos
  abertos no navegador.
- O `POST /api/restore` exige `confirm: true` explícito.

## Como reportar uma vulnerabilidade

**Não abra uma issue pública.** Use o
[aviso de segurança privado do GitHub](https://github.com/ianinja/agenttrace/security/advisories/new)
com:

- versão (`ianinja-agenttrace --version`) e sistema operacional;
- passos para reproduzir;
- impacto esperado.

Respondemos em até 5 dias úteis e combinamos a divulgação depois da correção.
