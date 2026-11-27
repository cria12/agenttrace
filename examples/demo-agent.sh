#!/usr/bin/env sh
# Agente de demonstração do AgentTrace.
#
# Imita um agente de IA: cria, modifica e apaga arquivos e escreve no
# stdout/stderr. Não chama nenhum LLM, então você pode testar o AgentTrace
# sem gastar tokens.
#
#   ianinja-agenttrace run --agent demo "sh examples/demo-agent.sh"
#   ianinja-agenttrace restore     # desfaz tudo o que ele fez
#
# DEMO_DELAY=0 roda sem pausas.

set -eu
DELAY="${DEMO_DELAY:-0.4}"
DIR="demo-output"

step() { echo "🥷 $*"; sleep "$DELAY"; }

step "Sessão: ${AGENTTRACE_SESSION_ID:-sem AgentTrace}"
mkdir -p "$DIR/src"

step "Criando $DIR/src/app.js"
cat > "$DIR/src/app.js" <<'JS'
export function soma(a, b) {
  return a + b
}
JS

step "Criando $DIR/README.md"
printf '# Demo\n\nGerado pelo agente de demonstração.\n' > "$DIR/README.md"

step "Refatorando $DIR/src/app.js"
cat > "$DIR/src/app.js" <<'JS'
/** Soma dois números. */
export const soma = (a, b) => a + b
export const sub = (a, b) => a - b
JS

step "Criando um arquivo temporário"
echo "rascunho" > "$DIR/rascunho.tmp"

echo "aviso: removendo arquivo temporário" >&2
sleep "$DELAY"
rm "$DIR/rascunho.tmp"

step "Pronto: 2 arquivos criados, 1 modificado, 1 apagado."
