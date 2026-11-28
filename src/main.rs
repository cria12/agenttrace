use std::io::{BufRead, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Context;
use clap::{Parser, Subcommand};
use ianinja_agenttrace::config::Config;
use ianinja_agenttrace::restore::{self, RestorePlan};
use ianinja_agenttrace::runner::{self, RunOptions};
use ianinja_agenttrace::workspace::{self, Workspace};
use ianinja_agenttrace::{autosave, db, format_utc, server, snapshot, watch};

/// IA Ninja AgentTrace: a caixa-preta dos seus agentes de IA.
#[derive(Debug, Parser)]
#[command(name = "ianinja-agenttrace", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Inicializa o AgentTrace no projeto (cria .agenttrace/).
    Init {
        /// Raiz do projeto (padrão: diretório atual).
        #[arg(long, short = 'p', value_name = "DIR")]
        path: Option<PathBuf>,
    },
    /// Executa um agente dentro de uma sessão registrada.
    ///
    /// Exemplo: ianinja-agenttrace run "claude -p 'corrija os testes'"
    Run {
        /// Nome do agente (padrão: primeiro token do comando).
        #[arg(long, value_name = "NOME")]
        agent: Option<String>,
        /// Diretório dentro do projeto (padrão: diretório atual).
        #[arg(long, short = 'p', value_name = "DIR")]
        path: Option<PathBuf>,
        /// Comando a executar (via shell). Um argumento só vai ao shell como
        /// está; vários são unidos com aspas onde preciso, para que
        /// `run -- ls "meu arquivo"` funcione como o esperado.
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// Tira um snapshot manual do projeto (ou lista os existentes).
    Snapshot {
        /// Descrição do snapshot (ex.: "antes da refatoração").
        #[arg(long, short = 'm', value_name = "TEXTO")]
        message: Option<String>,
        /// Lista os snapshots em vez de criar um.
        #[arg(long, conflicts_with = "message")]
        list: bool,
        /// Diretório dentro do projeto (padrão: diretório atual).
        #[arg(long, short = 'p', value_name = "DIR")]
        path: Option<PathBuf>,
    },
    /// Volta o projeto ao estado de um snapshot.
    ///
    /// Sem ALVO, usa o snapshot tirado antes do último `run`. ALVO pode ser o
    /// prefixo do id/hash de um snapshot ou o id de uma sessão. O estado atual
    /// é salvo antes, então todo restore pode ser desfeito.
    Restore {
        /// Snapshot ou sessão (prefixo de pelo menos 4 caracteres).
        target: Option<String>,
        /// Não pede confirmação.
        #[arg(long, short = 'y')]
        yes: bool,
        /// Só mostra o que mudaria.
        #[arg(long)]
        dry_run: bool,
        /// Restaura mesmo com sessões marcadas como ativas.
        #[arg(long)]
        force: bool,
        /// Diretório dentro do projeto (padrão: diretório atual).
        #[arg(long, short = 'p', value_name = "DIR")]
        path: Option<PathBuf>,
    },
    /// Acompanha os eventos do projeto em tempo real no terminal.
    ///
    /// Mostra os últimos eventos e continua escutando até Ctrl-C. Rode em outro
    /// terminal enquanto um `run` acontece.
    Watch {
        /// Só eventos da sessão com este prefixo de id.
        #[arg(long, short = 's', value_name = "ID")]
        session: Option<String>,
        /// Inclui stdout/stderr do agente.
        #[arg(long, short = 'a')]
        all: bool,
        /// Uma linha JSON por evento (para jq e scripts).
        #[arg(long)]
        json: bool,
        /// Quantos eventos anteriores mostrar ao abrir.
        #[arg(long, short = 'n', value_name = "N", default_value_t = 10)]
        last: usize,
        /// Mostra o histórico e sai, sem acompanhar.
        #[arg(long)]
        no_follow: bool,
        /// Diretório dentro do projeto (padrão: diretório atual).
        #[arg(long, short = 'p', value_name = "DIR")]
        path: Option<PathBuf>,
    },
    /// Auto-save: tira um snapshot sempre que um agente de IA abre no projeto.
    ///
    /// Fica de olho nos processos do sistema; quando um agente da lista
    /// (claude, codex, aider, gemini...) começa a rodar dentro do projeto, o
    /// estado atual é salvo antes que ele mexa em algo. `restore` sem alvo
    /// volta a esse ponto. Lista e intervalo em `autosave` no config.json.
    Autosave {
        /// Salva uma vez para cada agente já aberto e sai, sem acompanhar.
        #[arg(long)]
        once: bool,
        /// Diretório dentro do projeto (padrão: diretório atual).
        #[arg(long, short = 'p', value_name = "DIR")]
        path: Option<PathBuf>,
    },
    /// Sobe a API HTTP local e o dashboard web em 127.0.0.1.
    ///
    /// Abra http://127.0.0.1:4545 no navegador. Logs controlados por RUST_LOG (ex.: RUST_LOG=debug).
    Serve {
        /// Porta (padrão: 4545). Use 0 para uma porta livre qualquer.
        #[arg(long, default_value_t = server::DEFAULT_PORT)]
        port: u16,
        /// Diretório dentro do projeto (padrão: diretório atual).
        #[arg(long, short = 'p', value_name = "DIR")]
        path: Option<PathBuf>,
    },
}

fn discover(path: Option<PathBuf>) -> anyhow::Result<(Workspace, rusqlite::Connection, Config)> {
    let start = match path {
        Some(p) => p,
        None => std::env::current_dir()?,
    };
    let ws = Workspace::discover(&start)?;
    let mut conn = db::open(&ws.database())?;
    db::migrate(&mut conn)?;
    let config = Config::load(&ws.config())?;
    Ok((ws, conn, config))
}

fn short(id: &str) -> &str {
    &id[..12.min(id.len())]
}

fn print_plan(plan: &RestorePlan) {
    const MAX: usize = 20;
    let snap = &plan.snapshot;
    println!(
        "Snapshot {} · {} UTC · {}",
        &snap.id[..8.min(snap.id.len())],
        format_utc(snap.created_at),
        snap.describe()
    );
    let lines = plan
        .create
        .iter()
        .map(|e| ('+', e.path.as_str()))
        .chain(plan.modify.iter().map(|e| ('~', e.path.as_str())))
        .chain(plan.dirs_create.iter().map(|d| ('+', d.path.as_str())))
        .chain(plan.links_create.iter().map(|l| ('+', l.path.as_str())))
        .chain(plan.delete.iter().map(|p| ('-', p.path.as_str())))
        .chain(plan.links_delete.iter().map(|p| ('-', p.path.as_str())))
        .chain(plan.dirs_delete.iter().map(|p| ('-', p.path.as_str())));
    for (sign, path) in lines.take(MAX) {
        println!("  {sign} {path}");
    }
    if plan.changes() > MAX {
        println!("  ... e mais {}", plan.changes() - MAX);
    }
    println!(
        "{} recriado(s), {} revertido(s), {} apagado(s), {} inalterado(s)",
        plan.created(),
        plan.modified(),
        plan.deleted(),
        plan.unchanged
    );
    if plan.skipped_ignored > 0 {
        println!(
            "  • {} arquivo(s) em pastas ignoradas não serão tocados",
            plan.skipped_ignored
        );
    }
    if !plan.protected.is_empty() {
        println!(
            "  • {} arquivo(s) grandes/ilegíveis preservados: {}",
            plan.protected.len(),
            plan.protected.join(", ")
        );
    }
    if !plan.lost.is_empty() {
        println!(
            "  • {} arquivo(s) ficaram fora do snapshot e não podem voltar: {}",
            plan.lost.len(),
            plan.lost.join(", ")
        );
    }
}

/// Pergunta em stderr e lê a resposta de stdin. Padrão (Enter/EOF): não.
fn confirm(question: &str) -> anyhow::Result<bool> {
    eprint!("{question} [s/N] ");
    std::io::stderr().flush()?;
    let mut answer = String::new();
    if std::io::stdin().lock().read_line(&mut answer)? == 0 {
        eprintln!();
        return Ok(false);
    }
    Ok(matches!(
        answer.trim().to_lowercase().as_str(),
        "s" | "sim" | "y" | "yes"
    ))
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli).await {
        Ok(code) => code,
        Err(err) => {
            eprintln!("erro: {err:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> anyhow::Result<ExitCode> {
    match cli.command {
        Command::Init { path } => {
            let root = match path {
                Some(p) => p,
                None => std::env::current_dir()?,
            };
            let (ws, report) = workspace::init(&root)?;
            if report.already_initialized() {
                println!(
                    "✓ AgentTrace já estava inicializado em {}",
                    ws.root.display()
                );
            } else {
                println!("✓ AgentTrace inicializado em {}", ws.root.display());
                if report.created_config {
                    println!("  • config.json criado");
                }
                if report.migrations_applied > 0 {
                    println!(
                        "  • database.sqlite pronto (esquema v{})",
                        report.schema_version
                    );
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Run {
            agent,
            path,
            command,
        } => {
            let start = match path {
                Some(p) => p,
                None => std::env::current_dir()?,
            };
            let ws = Workspace::discover(&start)?;
            let outcome = runner::run(
                &ws,
                RunOptions {
                    command: join_command(&command),
                    agent_name: agent,
                    echo: true,
                },
            )
            .await?;

            // Resumo vai para stderr para não misturar com a saída do agente.
            let exit = match (outcome.exit_code, outcome.signal) {
                (Some(c), _) => c.to_string(),
                (None, Some(s)) => format!("sinal {s}"),
                (None, None) => "?".into(),
            };
            eprintln!();
            eprintln!("── AgentTrace ──────────────────────────────");
            eprintln!("  sessão    {}", outcome.session_id);
            eprintln!("  agente    {}", outcome.agent_name);
            if let Some(pid) = outcome.pid {
                eprintln!("  pid       {pid}");
            }
            eprintln!("  saída     {exit} ({})", outcome.status.as_str());
            eprintln!("  duração   {} ms", outcome.duration_ms);
            eprintln!(
                "  linhas    {} stdout · {} stderr",
                outcome.stdout_lines, outcome.stderr_lines
            );
            eprintln!(
                "  arquivos  {} {}",
                outcome.file_changes,
                if outcome.file_changes == 1 {
                    "mudança registrada"
                } else {
                    "mudanças registradas"
                }
            );
            eprintln!(
                "  snapshot  {} ({} arquivos)",
                &outcome.snapshot.hash[..12],
                outcome.snapshot.files
            );
            if outcome.interrupted {
                eprintln!("  ⚠ interrompido pelo usuário (Ctrl-C)");
            }
            Ok(ExitCode::from(outcome.cli_exit_code()))
        }
        Command::Snapshot {
            message,
            list,
            path,
        } => {
            let (ws, conn, config) = discover(path)?;
            if list {
                let snaps = snapshot::list(&conn)?;
                if snaps.is_empty() {
                    println!("Nenhum snapshot ainda.");
                    return Ok(ExitCode::SUCCESS);
                }
                println!(
                    "{:<12}  {:<19}  {:<11}  {:>8}  DESCRIÇÃO",
                    "ID", "QUANDO (UTC)", "TIPO", "ARQUIVOS"
                );
                for s in snaps {
                    let files = snapshot::load_manifest(&ws, &s.hash)
                        .map(|m| m.files.len().to_string())
                        .unwrap_or_else(|_| "?".into());
                    println!(
                        "{:<12}  {:<19}  {:<11}  {:>8}  {}",
                        short(&s.id),
                        format_utc(s.created_at),
                        s.kind.as_str(),
                        files,
                        s.describe()
                    );
                }
                return Ok(ExitCode::SUCCESS);
            }
            let snap = restore::manual_snapshot(&conn, &ws, &config.ignore, message.as_deref())?;
            println!(
                "✓ snapshot {} ({} arquivos, {} bytes)",
                short(&snap.id),
                snap.files,
                snap.bytes
            );
            if snap.skipped > 0 {
                println!(
                    "  • {} arquivo(s) fora do snapshot (maiores que 50 MB ou ilegíveis); o restore nunca os apaga",
                    snap.skipped
                );
            }
            println!(
                "  para voltar a ele: ianinja-agenttrace restore {}",
                short(&snap.id)
            );
            Ok(ExitCode::SUCCESS)
        }
        Command::Restore {
            target,
            yes,
            dry_run,
            force,
            path,
        } => {
            let (ws, conn, config) = discover(path)?;
            let record = snapshot::resolve(&conn, target.as_deref())?;
            let plan = restore::plan(&ws, &config.ignore, record)?;
            print_plan(&plan);
            if plan.is_empty() {
                println!("Nada a restaurar: o projeto já está igual ao snapshot.");
                return Ok(ExitCode::SUCCESS);
            }
            if dry_run {
                println!("(dry-run: nada foi alterado)");
                return Ok(ExitCode::SUCCESS);
            }
            if !yes {
                if !std::io::stdin().is_terminal() {
                    eprintln!("(lendo confirmação da entrada padrão; use --yes para scripts)");
                }
                if !confirm("Restaurar? O estado atual será salvo antes.")? {
                    eprintln!("Cancelado. Nada foi alterado.");
                    return Ok(ExitCode::FAILURE);
                }
            }
            let report = restore::apply(&conn, &ws, &config.ignore, &plan, force)
                .context("restore falhou")?;
            println!(
                "✓ restaurado: {} recriado(s), {} revertido(s), {} apagado(s)",
                report.created, report.modified, report.deleted
            );
            println!("  sessão   {}", report.session_id);
            println!(
                "  desfazer ianinja-agenttrace restore {}",
                short(&report.backup.id)
            );
            Ok(ExitCode::SUCCESS)
        }
        Command::Watch {
            session,
            all,
            json,
            last,
            no_follow,
            path,
        } => {
            let (ws, conn, _) = discover(path)?;
            conn.busy_timeout(std::time::Duration::from_secs(5))?;
            let stdout = std::io::stdout();
            let opts = watch::WatchOptions {
                session,
                all,
                json,
                last,
                no_follow,
                color: !json && stdout.is_terminal() && std::env::var_os("NO_COLOR").is_none(),
            };
            if !json && !no_follow {
                eprintln!(
                    "AgentTrace · acompanhando {} (Ctrl-C para sair)",
                    ws.project_root.display()
                );
            }
            let stop = async {
                let _ = tokio::signal::ctrl_c().await;
            };
            watch::follow(&conn, &opts, &mut stdout.lock(), stop).await?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Autosave { once, path } => {
            let (ws, conn, config) = discover(path)?;
            conn.busy_timeout(std::time::Duration::from_secs(5))?;
            let agents = &config.autosave.agents;
            if agents.is_empty() {
                anyhow::bail!("a lista `autosave.agents` do config.json está vazia");
            }
            let mut scanner = autosave::Scanner::new(&ws.project_root, agents);
            let interval = std::time::Duration::from_millis(config.autosave.interval_ms.max(200));
            if !once {
                eprintln!(
                    "AgentTrace · auto-save ligado em {} (Ctrl-C para sair)",
                    ws.project_root.display()
                );
                eprintln!("  agentes: {}", agents.join(", "));
            }
            let mut signals = runner::TermSignals::new();
            loop {
                for agent in scanner.scan() {
                    match autosave::save(&conn, &ws, &config.ignore, &agent) {
                        Ok(snap) => println!(
                            "{}  {} abriu (pid {}) · snapshot {} · {} arquivos",
                            format_utc(ianinja_agenttrace::now_ms()),
                            agent.agent,
                            agent.pid,
                            short(&snap.id),
                            snap.files
                        ),
                        Err(e) => eprintln!("auto-save de {} falhou: {e:#}", agent.agent),
                    }
                }
                if once {
                    break;
                }
                tokio::select! {
                    _ = tokio::time::sleep(interval) => {}
                    _ = tokio::signal::ctrl_c() => break,
                    _ = signals.recv() => break,
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Serve { port, path } => {
            init_tracing();
            let start = match path {
                Some(p) => p,
                None => std::env::current_dir()?,
            };
            let ws = Workspace::discover(&start)?;
            server::serve(server::AppState::new(ws)?, port).await?;
            Ok(ExitCode::SUCCESS)
        }
    }
}

fn init_tracing() {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("ianinja_agenttrace=info,tower_http=info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();
}

/// Monta a linha de comando para o shell. Um argumento só é usado como veio
/// (`run "cmd | outro"`); com vários, cada um que tenha espaço ou caractere
/// especial ganha aspas, para o shell receber exatamente os mesmos argumentos.
fn join_command(args: &[String]) -> String {
    if let [one] = args {
        return one.clone();
    }
    args.iter()
        .map(|a| shell_quote(a))
        .collect::<Vec<_>>()
        .join(" ")
}

fn shell_quote(arg: &str) -> String {
    let plain = !arg.is_empty()
        && arg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./=:,+@%".contains(c));
    if plain {
        return arg.to_string();
    }
    if cfg!(windows) {
        format!("\"{}\"", arg.replace('"', "\"\""))
    } else {
        format!("'{}'", arg.replace('\'', "'\\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn single_argument_goes_to_the_shell_untouched() {
        assert_eq!(join_command(&v(&["echo a | wc -l"])), "echo a | wc -l");
    }

    #[cfg(unix)]
    #[test]
    fn several_arguments_are_quoted_when_needed() {
        assert_eq!(join_command(&v(&["ls", "-la", "src/"])), "ls -la src/");
        assert_eq!(
            join_command(&v(&["echo", "meu arquivo", "it's", ""])),
            "echo 'meu arquivo' 'it'\\''s' ''"
        );
    }
}
