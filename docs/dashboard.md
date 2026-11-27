# Dashboard

```bash
ianinja-agenttrace serve
# abra http://127.0.0.1:4545
```

O dashboard vai embutido no binário, sem servidor ou instalação extra. Ele
também funciona sem internet.

## O que mostra

| Área | Conteúdo |
|---|---|
| **Cabeçalho** | Projeto, versão e estado da conexão: *ao vivo*, *reconectando* ou *offline* |
| **Métricas** | Sessões por status, duração média, arquivos distintos alterados, snapshots e um gráfico de atividade dos últimos 60 s |
| **Sessões** | Lista com agente, comando, status, duração e número de mudanças. Clicar filtra a timeline |
| **Timeline** | Eventos de sessão e de arquivo chegando ao vivo. A saída do agente fica de fora para reduzir ruído; use `watch -a` se quiser vê-la |
| **Diff** | Clique num arquivo para ver o diff contra o snapshot |
| **Restore** | Mostra o plano (criar, modificar, apagar) e só aplica depois de você confirmar |

## Como fica ao vivo

O painel abre um stream SSE (`/api/stream`). Novos eventos aparecem em ~150 ms
depois de gravados. Se a conexão cair, o navegador reconecta sozinho e recebe
só o que perdeu. Se a API sair do ar, o painel tenta de novo com espera
crescente, até 10 s entre tentativas. Com a aba escondida, ele para de
recalcular as métricas.

## Desenvolvimento

O código fica em `dashboard/` (React + TypeScript + Vite).

```bash
# terminal 1: a API
ianinja-agenttrace serve

# terminal 2: o painel com hot reload
cd dashboard
npm install
npm run dev      # http://127.0.0.1:5173, com proxy de /api para 127.0.0.1:4545
```

Se a API estiver em outra porta, use `AGENTTRACE_API=http://127.0.0.1:8080 npm run dev`.

### Build

```bash
cd dashboard && npm run build     # gera dashboard/dist/
cargo build --release              # embute dashboard/dist/ no binário
```

O `build.rs` embute `dashboard/dist/` em tempo de compilação. Se a pasta não
existir, o binário sai sem dashboard, e `serve` mostra só uma página
explicando como gerar o build. A API continua funcionando normalmente.
