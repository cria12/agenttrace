//! Hub de tempo real para o stream SSE do servidor.
//!
//! Os eventos são gravados no SQLite por outro processo (`run`), então o
//! servidor não é avisado diretamente. Um único "tail" lê o banco e repassa
//! as novidades para todos os clientes conectados por um canal `broadcast`:
//!
//! - só existe enquanto houver pelo menos um cliente (zero custo sem dashboard aberto);
//! - a cada [`POLL_INTERVAL`] consulta `PRAGMA data_version`, que só muda quando
//!   outra conexão grava no banco. É uma leitura de memória compartilhada do WAL,
//!   sem I/O de disco. A query de eventos só roda quando algo mudou.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::Context;
use rusqlite::{Connection, params};
use tokio::sync::broadcast;

use crate::db;
use crate::server::{EVENT_COLUMNS, EventDto, event_from_row};

/// Intervalo entre consultas ao `data_version`.
pub const POLL_INTERVAL: Duration = Duration::from_millis(150);
/// Eventos por leitura do tail (lê em lotes até alcançar o fim).
const TAIL_BATCH: i64 = 500;
/// Lotes guardados por cliente lento antes de ele receber `resync`.
const CHANNEL_CAPACITY: usize = 256;

/// Um lote de novidades. `events` vazio significa que o banco mudou sem
/// eventos novos (ex.: sessão finalizada) — o cliente só atualiza métricas.
#[derive(Debug)]
pub struct Batch {
    pub events: Vec<EventDto>,
    /// Maior `id` de evento conhecido depois deste lote.
    pub last_id: i64,
}

pub struct Hub {
    db_path: PathBuf,
    tx: broadcast::Sender<Arc<Batch>>,
    running: Arc<AtomicBool>,
}

impl Hub {
    pub fn new(db_path: PathBuf) -> Self {
        let (tx, _) = broadcast::channel(CHANNEL_CAPACITY);
        Self {
            db_path,
            tx,
            running: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Inscreve um cliente e garante que o tail está rodando.
    ///
    /// Bloqueante na primeira inscrição (abre a conexão do tail), então chame
    /// numa thread de bloqueio. Quando retorna, todo evento gravado a partir de
    /// agora chega pelo receptor: o chamador pode ler o banco em seguida para
    /// o replay sem perder nada no meio.
    pub fn subscribe(&self) -> anyhow::Result<broadcast::Receiver<Arc<Batch>>> {
        let rx = self.tx.subscribe();
        if self
            .running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
            && let Err(e) = self.start_tail()
        {
            self.running.store(false, Ordering::SeqCst);
            return Err(e);
        }
        Ok(rx)
    }

    /// Clientes conectados agora (para `/api/health` e testes).
    pub fn clients(&self) -> usize {
        self.tx.receiver_count()
    }

    fn start_tail(&self) -> anyhow::Result<()> {
        let conn = db::open(&self.db_path)?;
        conn.busy_timeout(Duration::from_secs(5))?;
        // Lidos antes de retornar: o replay do cliente parte daqui ou depois.
        let version = data_version(&conn)?;
        let last = max_id(&conn)?;
        let tx = self.tx.clone();
        let running = self.running.clone();
        std::thread::Builder::new()
            .name("agenttrace-tail".into())
            .spawn(move || tail(conn, tx, running, version, last))
            .context("não foi possível iniciar o tail de eventos")?;
        tracing::debug!(last, "tail de eventos iniciado");
        Ok(())
    }
}

fn tail(
    conn: Connection,
    tx: broadcast::Sender<Arc<Batch>>,
    running: Arc<AtomicBool>,
    mut version: i64,
    mut last: i64,
) {
    loop {
        std::thread::sleep(POLL_INTERVAL);

        if tx.receiver_count() == 0 {
            running.store(false, Ordering::SeqCst);
            // Um cliente pode ter se inscrito entre a contagem e o `store`, vendo
            // o tail ainda ativo. Nesse caso este tail continua; se outro já
            // assumiu (CAS falha), este sai.
            if tx.receiver_count() == 0
                || running
                    .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                    .is_err()
            {
                tracing::debug!("tail de eventos parado: nenhum cliente");
                return;
            }
        }

        let v = match data_version(&conn) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(error = %e, "falha ao ler data_version");
                continue;
            }
        };
        if v == version {
            continue;
        }
        version = v;

        loop {
            let events = match fetch_after(&conn, last, None, TAIL_BATCH) {
                Ok(ev) => ev,
                Err(e) => {
                    tracing::warn!(error = %e, "falha ao ler eventos novos");
                    break;
                }
            };
            let full = events.len() as i64 == TAIL_BATCH;
            if let Some(e) = events.last() {
                last = e.id;
            }
            // Sem receptores o `send` falha; tudo bem, o laço externo encerra.
            let _ = tx.send(Arc::new(Batch {
                events,
                last_id: last,
            }));
            if !full {
                break;
            }
        }
    }
}

/// Muda sempre que outra conexão faz commit no banco.
pub fn data_version(conn: &Connection) -> rusqlite::Result<i64> {
    conn.pragma_query_value(None, "data_version", |r| r.get(0))
}

pub fn max_id(conn: &Connection) -> rusqlite::Result<i64> {
    conn.query_row("SELECT COALESCE(MAX(id), 0) FROM events", [], |r| r.get(0))
}

/// Eventos com `after < id <= upto` (sem teto se `upto` é `None`), em ordem crescente.
pub fn fetch_after(
    conn: &Connection,
    after: i64,
    upto: Option<i64>,
    limit: i64,
) -> rusqlite::Result<Vec<EventDto>> {
    let sql = format!(
        "SELECT {EVENT_COLUMNS} FROM events WHERE id > ?1 AND id <= ?2 ORDER BY id LIMIT ?3"
    );
    let mut stmt = conn.prepare_cached(&sql)?;
    stmt.query_map(
        params![after, upto.unwrap_or(i64::MAX), limit],
        event_from_row,
    )?
    .collect()
}
