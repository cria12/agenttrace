#!/usr/bin/env sh
# Instalador do IA Ninja AgentTrace.
#
# Uso (a partir do código-fonte):
#   ./install.sh                  # compila e instala em ~/.local/bin
#   ./install.sh --prefix /usr/local   # instala em /usr/local/bin
#   ./install.sh --no-dashboard   # pula o build do dashboard web
#   ./install.sh --uninstall      # remove o binário instalado
#
# Variáveis: AGENTTRACE_PREFIX (mesmo que --prefix).
set -eu

BIN="ianinja-agenttrace"
PREFIX="${AGENTTRACE_PREFIX:-$HOME/.local}"
DASHBOARD=1
UNINSTALL=0

say()  { printf '\033[1;35m▸\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33m!\033[0m %s\n' "$*" >&2; }
die()  { printf '\033[1;31m✖\033[0m %s\n' "$*" >&2; exit 1; }

while [ $# -gt 0 ]; do
  case "$1" in
    --prefix) [ $# -ge 2 ] || die "--prefix precisa de um diretório"; PREFIX="$2"; shift 2 ;;
    --prefix=*) PREFIX="${1#--prefix=}"; shift ;;
    --no-dashboard) DASHBOARD=0; shift ;;
    --uninstall) UNINSTALL=1; shift ;;
    -h|--help) sed -n '2,11p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) die "opção desconhecida: $1 (veja --help)" ;;
  esac
done

DEST="$PREFIX/bin"

if [ "$UNINSTALL" = 1 ]; then
  if [ -e "$DEST/$BIN" ]; then
    rm -f "$DEST/$BIN"
    say "removido: $DEST/$BIN"
    say "os dados de cada projeto ficam em <projeto>/.agenttrace (apague à mão se quiser)"
  else
    warn "$DEST/$BIN não existe; nada a remover"
  fi
  exit 0
fi

SRC="$(cd "$(dirname "$0")" && pwd)"
[ -f "$SRC/Cargo.toml" ] || die "rode o install.sh de dentro do repositório do AgentTrace"

command -v cargo >/dev/null 2>&1 || die "cargo não encontrado. Instale o Rust em https://rustup.rs e rode de novo."

if [ "$DASHBOARD" = 1 ]; then
  if command -v npm >/dev/null 2>&1; then
    say "compilando o dashboard web (npm)…"
    (cd "$SRC/dashboard" && { [ -d node_modules ] || npm ci --no-audit --no-fund; } && npm run build --silent) \
      || die "falha no build do dashboard (use --no-dashboard para instalar só a CLI)"
  elif [ -f "$SRC/dashboard/dist/index.html" ]; then
    warn "npm não encontrado; usando o dashboard já compilado em dashboard/dist"
  else
    warn "npm não encontrado; instalando sem o dashboard web (a API continua funcionando)"
  fi
fi

say "compilando $BIN em modo release…"
cargo build --release --locked --manifest-path "$SRC/Cargo.toml"

mkdir -p "$DEST"
install -m 0755 "$SRC/target/release/$BIN" "$DEST/$BIN" 2>/dev/null \
  || { cp "$SRC/target/release/$BIN" "$DEST/$BIN" && chmod 0755 "$DEST/$BIN"; }
say "instalado: $DEST/$BIN ($("$DEST/$BIN" --version))"

case ":$PATH:" in
  *":$DEST:"*) ;;
  *)
    warn "$DEST não está no seu PATH."
    case "${SHELL:-}" in
      */zsh)  RC="~/.zshrc" ;;
      */fish) RC="~/.config/fish/config.fish" ;;
      *)      RC="~/.bashrc" ;;
    esac
    if [ "$RC" = "~/.config/fish/config.fish" ]; then
      printf '  Adicione com:\n    fish_add_path %s\n' "$DEST"
    else
      printf '  Adicione ao %s:\n    export PATH="%s:$PATH"\n  e abra um terminal novo.\n' "$RC" "$DEST"
    fi
    ;;
esac

cat <<MSG

Pronto. Para começar, dentro de um projeto:
  $BIN init
  $BIN run "seu-agente --flags"
  $BIN watch          # em outro terminal
  $BIN serve          # dashboard em http://127.0.0.1:4545
  $BIN restore        # desfaz o último run
MSG
