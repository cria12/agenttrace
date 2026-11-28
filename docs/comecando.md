# Começando

Este guia leva uns 5 minutos: você instala o AgentTrace, grava um agente,
acompanha ao vivo e desfaz o que ele fez.

## 1. Instalar

```bash
git clone https://github.com/cria12/agenttrace
cd agenttrace
./install.sh
```

Se aparecer `command not found` depois, é porque `~/.local/bin` não está no
`PATH`. O instalador mostra a linha certa para o seu shell. No bash:

```bash
echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.bashrc && source ~/.bashrc
```

No Windows, rode no PowerShell. O instalador baixa o binário pronto e ajusta o
`PATH`; depois, abra um terminal novo:

```powershell
irm https://raw.githubusercontent.com/cria12/agenttrace/main/install.ps1 | iex
```

## 2. Preparar o projeto

```bash
cd ~/meu-projeto
ianinja-agenttrace init
echo ".agenttrace/" >> .gitignore
```

O `init` cria:

```text
.agenttrace/
├── config.json        nome do projeto e padrões ignorados
├── database.sqlite    sessões e eventos
├── snapshots/         conteúdo dos arquivos (deduplicado) e manifestos
└── events/
```

> ⚠️ `.agenttrace/` guarda cópias de **todos** os arquivos do projeto,
> inclusive os que o git ignora, como `.env`. Nunca versione essa pasta.

## 3. Gravar um agente

Coloque o comando do agente entre aspas:

```bash
ianinja-agenttrace run "claude -p 'adicione testes para utils.ts'"
```

No Windows o comando passa pelo `cmd.exe`, que não entende aspas simples. Use
aspas duplas, dobradas no PowerShell:

```powershell
ianinja-agenttrace run "claude -p ""adicione testes para utils.ts"""
```

Para testar sem gastar tokens, use o agente de demonstração do repositório:

```bash
ianinja-agenttrace run "sh /caminho/para/agenttrace/examples/demo-agent.sh"
```

O `run` repassa a saída do agente normalmente e, no fim, mostra um resumo com
o id da sessão, a duração, o código de saída e os arquivos alterados. O código
de saída do `run` é o mesmo do agente, então ele funciona em scripts e no CI.

## 4. Acompanhar ao vivo

Em outro terminal, no mesmo projeto:

```bash
ianinja-agenttrace watch        # eventos no terminal
ianinja-agenttrace serve        # ou o dashboard: http://127.0.0.1:4545
```

## 5. Desfazer

```bash
ianinja-agenttrace restore --dry-run    # mostra o que vai mudar
ianinja-agenttrace restore              # pede confirmação e aplica
```

O estado atual é salvo antes de qualquer restore. Se mudar de ideia, use
`snapshot --list` para achar o snapshot `pre_restore` e restaure para ele.

## Próximos passos

- [Referência de comandos](comandos.md)
- [Exemplos com Claude Code, Aider e CI](../examples/)
- [FAQ](faq.md)
