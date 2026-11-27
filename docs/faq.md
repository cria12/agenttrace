# FAQ e solução de problemas

## Uso

**Substitui o git?**
Não. O git guarda o que você decidiu versionar, com mensagem e autoria. O
AgentTrace grava o que o agente fez entre um commit e outro, segundo a
segundo, inclusive arquivos que o git ignora. Use os dois.

**Preciso de plugin ou SDK no agente?**
Não. O AgentTrace roda o agente como um processo comum e observa os arquivos.
Qualquer coisa que rode no terminal funciona.

**E agentes que rodam dentro do editor, como Cursor ou Copilot?**
O `run` só grava processos iniciados por ele. Para agentes de editor, tire um
ponto de restauração antes de pedir algo grande:

```bash
ianinja-agenttrace snapshot -m "antes do Cursor refatorar o auth"
# ...deixe o agente trabalhar...
ianinja-agenttrace restore --dry-run    # veja o que mudou
```

**Posso rodar dois agentes ao mesmo tempo no mesmo projeto?**
Pode, e cada um vira uma sessão. Mas o watcher vê o projeto inteiro, então
uma mudança pode ser atribuída às duas sessões. Para atribuição exata, rode
um de cada vez ou em cópias separadas do projeto (git worktree, por exemplo).

**O restore apaga meu trabalho feito depois do agente?**
Ele volta o projeto *inteiro* ao snapshot, inclusive o que você mesmo editou
depois. Por isso tira antes um snapshot `pre_restore`. Para recuperar algo:

```bash
ianinja-agenttrace snapshot --list        # ache o pre_restore
ianinja-agenttrace restore <id> --dry-run
```

## Dados e espaço

**Quanto espaço ocupa?**
Os conteúdos são deduplicados, então cada versão de cada arquivo é guardada
uma vez só. O primeiro snapshot custa mais ou menos o tamanho do projeto (sem
as pastas ignoradas). Os seguintes custam só o que mudou.

**Como limpar?**
Para apagar todo o histórico, remova a pasta e reinicie:

```bash
rm -r .agenttrace && ianinja-agenttrace init
```

Faça isso só quando não precisar mais voltar a nenhum snapshot.

**Meus dados saem da máquina?**
Nunca. Não há telemetria nem conexão externa. A API só escuta em `127.0.0.1`
e recusa `Host` e `Origin` que não sejam locais.

**Posso versionar `.agenttrace/`?**
Não. Ela contém cópias de todos os arquivos, inclusive `.env` e outros
segredos. Mantenha `.agenttrace/` no `.gitignore`.

## Problemas

**`command not found: ianinja-agenttrace`**
`~/.local/bin` não está no `PATH`. Veja o passo 1 de [Começando](comecando.md).

**`nenhum .agenttrace/ encontrado em … ou acima`**
Rode `ianinja-agenttrace init` na raiz do projeto, ou passe `--path`.

**`serve` não consegue abrir a porta 4545**
Outro `serve` (ou outro programa) já está usando a porta. Use `--port 0` para pegar uma porta livre.

**Linux: o watcher não vê mudanças em projetos grandes**
O limite de inotify pode ter estourado. Aumente:

```bash
echo fs.inotify.max_user_watches=524288 | sudo tee /etc/sysctl.d/90-inotify.conf && sudo sysctl --system
```

E acrescente pastas pesadas (`build`, `.next`, `__pycache__`) ao `ignore` do
`config.json`.

**O restore recusa com "há N sessão(ões) ativa(s)"**
Uma sessão ficou marcada como `active`, provavelmente porque o `run` foi morto
com `kill -9`. Se nenhum agente estiver rodando, use `--force`.

**Em vez do dashboard aparece "AgentTrace API no ar"**
O binário foi compilado sem `dashboard/dist`. Reinstale com `./install.sh`
(sem `--no-dashboard`). A API funciona normalmente.
