//! Servidor HTTP local (Axum) que expõe o histórico do AgentTrace em JSON.
//!
//! Escuta apenas em `127.0.0.1`. Para impedir que páginas da web abertas no
//! navegador falem com ele (DNS rebinding, CSRF), toda requisição precisa de um
//! `Host` local, um `Origin` local quando houver, e o `POST` exige JSON.
//! Nenhum cabeçalho CORS é enviado.
//!
//! Rotas:
//! - `GET  /api/health`
//! - `GET  /api/sessions?status=&limit=`
//! - `GET  /api/events?session=&type=&file=&after=&limit=`
//! - `GET  /api/metrics`
//! - `GET  /api/diff/{*file}?snapshot=`
//! - `GET  /api/stream?after=&type=` — Server-Sent Events em tempo real
//! - `POST /api/restore` `{target?, confirm?, dry_run?, force?}`

use std::collections::HashSet;
use std::convert::Infallible;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path as FsPath;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::stream::{self, Stream, StreamExt};
use rusqlite::{Connection, params_from_iter, types::Value as SqlValue};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use similar::{ChangeTag, TextDiff};
use tokio::sync::{broadcast, watch};
use tower_http::trace::TraceLayer;

use crate::config::Config;
use crate::live::{self, Batch, Hub};
use crate::restore::{self, RestorePlan};
use crate::session::{self, SessionStatus};
use crate::snapshot::{self, MAX_FILE_BYTES, SnapshotRecord};
use crate::workspace::{DIR_NAME, Workspace};
use crate::{db, format_utc};

pub const DEFAULT_PORT: u16 = 4545;
/// Arquivos maiores que isso não têm o diff calculado (só o status).
pub const MAX_DIFF_BYTES: u64 = 2 * 1024 * 1024;

// ───────────────────────────── estado ─────────────────────────────

#[derive(Clone)]
pub struct AppState {
    inner: Arc<Inner>,
}

struct Inner {
    ws: Workspace,
    config: Config,
    /// Serializa restores: dois POSTs simultâneos não podem escrever juntos.
    restore_lock: tokio::sync::Mutex<()>,
    /// Tail compartilhado do banco para os clientes de `/api/stream`.
    hub: Hub,
    /// Vira `true` no Ctrl-C para encerrar os streams abertos.
    shutdown: watch::Sender<bool>,
}

impl AppState {
    /// Valida o workspace e aplica migrações pendentes uma vez, na subida.
    pub fn new(ws: Workspace) -> anyhow::Result<Self> {
        let mut conn = db::open(&ws.database())?;
        db::migrate(&mut conn)?;
        let config = Config::load(&ws.config())?;
        let hub = Hub::new(ws.database());
        Ok(Self {
            inner: Arc::new(Inner {
                ws,
                config,
                restore_lock: tokio::sync::Mutex::new(()),
                hub,
                shutdown: watch::Sender::new(false),
            }),
        })
    }

    /// Roda `f` numa thread de bloqueio com uma conexão própria
    /// (o `rusqlite::Connection` não é `Sync`).
    async fn db<T, F>(&self, f: F) -> Result<T, ApiError>
    where
        T: Send + 'static,
        F: FnOnce(&Inner, &Connection) -> Result<T, ApiError> + Send + 'static,
    {
        let state = self.inner.clone();
        tokio::task::spawn_blocking(move || {
            let conn = db::open(&state.ws.database())?;
            conn.busy_timeout(std::time::Duration::from_secs(5))
                .map_err(anyhow::Error::from)?;
            f(&state, &conn)
        })
        .await
        .map_err(|e| ApiError::Internal(anyhow::anyhow!("tarefa interrompida: {e}")))?
    }
}

// ───────────────────────────── erros ─────────────────────────────

/// Erro de API, sempre respondido como `{"error": {"code", "message"}}`.
#[derive(Debug)]
pub enum ApiError {
    BadRequest(String),
    Forbidden(String),
    NotFound(String),
    Conflict(String),
    UnsupportedMediaType(String),
    Internal(anyhow::Error),
}

impl ApiError {
    fn parts(&self) -> (StatusCode, &'static str) {
        match self {
            Self::BadRequest(_) => (StatusCode::BAD_REQUEST, "bad_request"),
            Self::Forbidden(_) => (StatusCode::FORBIDDEN, "forbidden"),
            Self::NotFound(_) => (StatusCode::NOT_FOUND, "not_found"),
            Self::Conflict(_) => (StatusCode::CONFLICT, "conflict"),
            Self::UnsupportedMediaType(_) => {
                (StatusCode::UNSUPPORTED_MEDIA_TYPE, "unsupported_media_type")
            }
            Self::Internal(_) => (StatusCode::INTERNAL_SERVER_ERROR, "internal"),
        }
    }

    /// Classifica erros de `snapshot::resolve`: alvo inexistente é 404,
    /// alvo ambíguo ou curto é 400.
    fn from_resolve(err: anyhow::Error) -> Self {
        let msg = format!("{err:#}");
        if msg.starts_with("nenhum") {
            Self::NotFound(msg)
        } else if msg.contains("curto demais") || msg.contains("mais caracteres") {
            Self::BadRequest(msg)
        } else {
            Self::Internal(err)
        }
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(err: anyhow::Error) -> Self {
        Self::Internal(err)
    }
}

impl From<rusqlite::Error> for ApiError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Internal(err.into())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, code) = self.parts();
        let message = match self {
            Self::Internal(err) => {
                // Detalhe completo só no log; o cliente recebe a mensagem resumida.
                tracing::error!(error = format!("{err:#}"), "erro interno");
                format!("{err}")
            }
            Self::BadRequest(m)
            | Self::Forbidden(m)
            | Self::NotFound(m)
            | Self::Conflict(m)
            | Self::UnsupportedMediaType(m) => {
                tracing::warn!(status = status.as_u16(), message = %m, "requisição recusada");
                m
            }
        };
        (
            status,
            Json(json!({ "error": { "code": code, "message": message } })),
        )
            .into_response()
    }
}

impl From<QueryRejection> for ApiError {
    fn from(r: QueryRejection) -> Self {
        Self::BadRequest(format!("parâmetros inválidos: {}", r.body_text()))
    }
}

impl From<JsonRejection> for ApiError {
    fn from(r: JsonRejection) -> Self {
        match r {
            JsonRejection::MissingJsonContentType(_) => Self::UnsupportedMediaType(
                "envie o corpo com Content-Type: application/json".into(),
            ),
            other => Self::BadRequest(format!("JSON inválido: {}", other.body_text())),
        }
    }
}

type ApiResult<T> = Result<Json<T>, ApiError>;

// ─────────────────────────── roteador ───────────────────────────

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/api/health", get(health))
        .route("/api/sessions", get(sessions))
        .route("/api/events", get(events))
        .route("/api/metrics", get(metrics))
        .route("/api/diff/{*file}", get(diff))
        .route("/api/restore", post(restore_handler))
        .route("/api/stream", get(stream_handler))
        .fallback(not_found)
        .method_not_allowed_fallback(method_not_allowed)
        .layer(middleware::from_fn(local_only))
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

/// Sobe o servidor em `127.0.0.1:port` até receber Ctrl-C.
pub async fn serve(state: AppState, port: u16) -> anyhow::Result<()> {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("não foi possível escutar em {addr}"))?;
    let local = listener.local_addr()?;
    tracing::info!(
        project = %state.inner.ws.project_root.display(),
        "AgentTrace API em http://{local}"
    );
    // Linha estável em stdout para quem usa porta 0 (testes, scripts).
    println!("AgentTrace API ouvindo em http://{local}");
    if crate::dashboard::available() {
        println!("Dashboard: http://{local}/");
    }
    let shutdown = state.inner.shutdown.clone();
    axum::serve(listener, router(state))
        .with_graceful_shutdown(async move {
            let _ = tokio::signal::ctrl_c().await;
            tracing::info!("encerrando servidor");
            // Streams SSE nunca terminam sozinhos; sem isso o shutdown esperaria para sempre.
            shutdown.send_replace(true);
        })
        .await
        .context("servidor HTTP falhou")
}

/// Fora de `/api`, entrega o dashboard embutido; o resto é 404 em JSON.
async fn not_found(req: Request) -> Response {
    let path = req.uri().path();
    if path != "/api"
        && !path.starts_with("/api/")
        && let Some(r) = crate::dashboard::serve(req.method(), req.uri())
    {
        return r;
    }
    ApiError::NotFound(format!("rota não encontrada: {path}")).into_response()
}

async fn method_not_allowed(req: Request) -> Response {
    let (_, code) = (StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed");
    (
        StatusCode::METHOD_NOT_ALLOWED,
        Json(json!({ "error": { "code": code, "message": format!("método {} não permitido aqui", req.method()) } })),
    )
        .into_response()
}

// ─────────────────────── proteção local ───────────────────────

fn host_is_local(host: &str) -> bool {
    let name = if let Some(rest) = host.strip_prefix('[') {
        match rest.split_once(']') {
            Some((ip, port)) if port.is_empty() || port.starts_with(':') => ip,
            _ => return false,
        }
    } else {
        host.split(':').next().unwrap_or("")
    };
    matches!(
        name.to_ascii_lowercase().as_str(),
        "127.0.0.1" | "localhost" | "::1"
    )
}

fn origin_is_local(origin: &str) -> bool {
    origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"))
        .is_some_and(|h| !h.contains('/') && host_is_local(h))
}

/// Recusa requisições que não vieram de um cliente local (DNS rebinding,
/// páginas da web tentando chamar a API).
async fn local_only(req: Request, next: Next) -> Response {
    let headers = req.headers();
    let host = headers.get(header::HOST).and_then(|v| v.to_str().ok());
    if !host.is_some_and(host_is_local) {
        return ApiError::Forbidden(
            "Host não permitido: a API só atende 127.0.0.1/localhost".into(),
        )
        .into_response();
    }
    if let Some(origin) = headers.get(header::ORIGIN)
        && !origin.to_str().is_ok_and(origin_is_local)
    {
        return ApiError::Forbidden("Origin não permitido".into()).into_response();
    }
    next.run(req).await
}

// ───────────────────────────── rotas ─────────────────────────────

async fn health(State(state): State<AppState>) -> Json<Value> {
    Json(json!({
        "status": "ok",
        "version": env!("CARGO_PKG_VERSION"),
        "project": state.inner.config.project_name,
        "root": state.inner.ws.project_root.display().to_string(),
    }))
}

#[derive(Debug, Serialize)]
pub struct SessionDto {
    pub id: String,
    pub agent_name: String,
    pub command: Option<String>,
    pub status: String,
    pub started_at: i64,
    pub started_at_utc: String,
    pub ended_at: Option<i64>,
    pub duration_ms: Option<i64>,
    pub pid: Option<i64>,
    pub exit_code: Option<i64>,
    pub event_count: i64,
    pub file_changes: i64,
}

#[derive(Debug, Deserialize)]
struct SessionsQuery {
    status: Option<String>,
    limit: Option<u32>,
}

fn limit(value: Option<u32>, default: u32, max: u32) -> Result<i64, ApiError> {
    match value.unwrap_or(default) {
        0 => Err(ApiError::BadRequest(
            "limit precisa ser maior que zero".into(),
        )),
        n => Ok(i64::from(n.min(max))),
    }
}

async fn sessions(
    State(state): State<AppState>,
    query: Result<Query<SessionsQuery>, QueryRejection>,
) -> ApiResult<Value> {
    let Query(q) = query?;
    let limit = limit(q.limit, 50, 500)?;
    if let Some(s) = &q.status {
        SessionStatus::parse(s).map_err(|e| ApiError::BadRequest(e.to_string()))?;
    }
    let list = state
        .db(move |_, conn| {
            session::reap_stale(conn)?;
            let mut stmt = conn.prepare(
                "SELECT s.id, s.agent_name, s.command, s.status, s.started_at, s.ended_at,
                        s.duration_ms, s.pid, s.exit_code,
                        (SELECT COUNT(*) FROM events e WHERE e.session_id = s.id),
                        (SELECT COUNT(*) FROM events e WHERE e.session_id = s.id
                                                         AND e.type LIKE 'file\\_%' ESCAPE '\\')
                   FROM sessions s
                  WHERE ?1 IS NULL OR s.status = ?1
                  ORDER BY s.started_at DESC, s.rowid DESC
                  LIMIT ?2",
            )?;
            let rows = stmt
                .query_map(rusqlite::params![q.status, limit], |r| {
                    let started_at: i64 = r.get(4)?;
                    Ok(SessionDto {
                        id: r.get(0)?,
                        agent_name: r.get(1)?,
                        command: r.get(2)?,
                        status: r.get(3)?,
                        started_at,
                        started_at_utc: format_utc(started_at),
                        ended_at: r.get(5)?,
                        duration_ms: r.get(6)?,
                        pid: r.get(7)?,
                        exit_code: r.get(8)?,
                        event_count: r.get(9)?,
                        file_changes: r.get(10)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .await?;
    Ok(Json(json!({ "count": list.len(), "sessions": list })))
}

#[derive(Debug, Serialize)]
pub struct EventDto {
    pub id: i64,
    pub session_id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub file_path: Option<String>,
    pub command: Option<String>,
    /// JSON quando o payload é JSON; texto puro (ex.: stdout) caso contrário.
    pub payload: Option<Value>,
    pub timestamp: i64,
    pub timestamp_utc: String,
}

#[derive(Debug, Deserialize)]
struct EventsQuery {
    session: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    file: Option<String>,
    /// Cursor: só eventos com `id` maior que este.
    after: Option<i64>,
    /// `asc` (padrão, para paginar com `after`) ou `desc` (mais recentes primeiro).
    order: Option<String>,
    limit: Option<u32>,
}

/// Colunas na ordem esperada por [`event_from_row`].
pub(crate) const EVENT_COLUMNS: &str =
    "id, session_id, type, file_path, command, payload, timestamp";

pub(crate) fn event_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<EventDto> {
    let ts: i64 = r.get(6)?;
    Ok(EventDto {
        id: r.get(0)?,
        session_id: r.get(1)?,
        kind: r.get(2)?,
        file_path: r.get(3)?,
        command: r.get(4)?,
        payload: parse_payload(r.get(5)?),
        timestamp: ts,
        timestamp_utc: format_utc(ts),
    })
}

fn parse_payload(raw: Option<String>) -> Option<Value> {
    raw.map(|s| match serde_json::from_str::<Value>(&s) {
        Ok(v @ (Value::Object(_) | Value::Array(_))) => v,
        _ => Value::String(s),
    })
}

async fn events(
    State(state): State<AppState>,
    query: Result<Query<EventsQuery>, QueryRejection>,
) -> ApiResult<Value> {
    let Query(q) = query?;
    let limit = limit(q.limit, 200, 1000)?;
    let desc = match q.order.as_deref() {
        None | Some("asc") => false,
        Some("desc") => true,
        Some(o) => {
            return Err(ApiError::BadRequest(format!(
                "order inválido: {o:?} (use asc ou desc)"
            )));
        }
    };
    let (list, has_more) = state
        .db(move |_, conn| {
            let mut sql = format!("SELECT {EVENT_COLUMNS} FROM events WHERE 1 = 1");
            let mut args: Vec<SqlValue> = Vec::new();
            if let Some(s) = q.session {
                let exists: bool = conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sessions WHERE id LIKE ?1 ESCAPE '\\')",
                    [format!("{}%", escape_like(&s))],
                    |r| r.get(0),
                )?;
                if !exists {
                    return Err(ApiError::NotFound(format!("sessão {s} não encontrada")));
                }
                // Aceita prefixo do id de sessão, como a CLI.
                sql.push_str(" AND session_id LIKE ? ESCAPE '\\'");
                args.push(SqlValue::Text(format!("{}%", escape_like(&s))));
            }
            if let Some(k) = q.kind {
                // Aceita uma lista: `type=file_created,file_modified`.
                let kinds: Vec<&str> = k
                    .split(',')
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                    .collect();
                if !kinds.is_empty() {
                    sql.push_str(" AND type IN (");
                    sql.push_str(&vec!["?"; kinds.len()].join(", "));
                    sql.push(')');
                    args.extend(kinds.into_iter().map(|t| SqlValue::Text(t.to_owned())));
                }
            }
            if let Some(f) = q.file {
                sql.push_str(" AND file_path = ?");
                args.push(SqlValue::Text(f));
            }
            if let Some(a) = q.after {
                sql.push_str(" AND id > ?");
                args.push(SqlValue::Integer(a));
            }
            sql.push_str(if desc {
                " ORDER BY id DESC LIMIT ?"
            } else {
                " ORDER BY id LIMIT ?"
            });
            args.push(SqlValue::Integer(limit + 1));

            let mut stmt = conn.prepare(&sql)?;
            let mut rows = stmt
                .query_map(params_from_iter(args), event_from_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let has_more = rows.len() as i64 > limit;
            rows.truncate(limit as usize);
            Ok((rows, has_more))
        })
        .await?;
    // O cursor `after` só faz sentido na ordem crescente.
    let next_after = if has_more && !desc {
        list.last().map(|e| e.id)
    } else {
        None
    };
    Ok(Json(json!({
        "count": list.len(),
        "next_after": next_after,
        "events": list,
    })))
}

// ───────────────────────────── stream (SSE) ─────────────────────────────

/// Replay máximo ao (re)conectar; acima disso o cliente recarrega do zero.
const MAX_REPLAY: i64 = 2000;

#[derive(Deserialize)]
struct StreamQuery {
    /// Último `id` que o cliente já tem (o header `Last-Event-ID` tem prioridade).
    after: Option<i64>,
    /// Tipos separados por vírgula; vazio = todos.
    #[serde(rename = "type")]
    kind: Option<String>,
}

/// `GET /api/stream` — Server-Sent Events.
///
/// Eventos enviados:
/// - `hello` `{last_id}` ao conectar;
/// - `events` `{events: [...], last_id}` quando o agente grava algo (lista vazia =
///   só métricas/sessões mudaram);
/// - `resync` `{last_id}` quando o cliente ficou para trás demais e deve recarregar.
///
/// O `id` de cada mensagem SSE é o cursor, então o `EventSource` reconecta
/// sozinho com `Last-Event-ID` e recebe só o que perdeu.
async fn stream_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    query: Result<Query<StreamQuery>, QueryRejection>,
) -> Result<Sse<impl Stream<Item = Result<SseEvent, Infallible>>>, ApiError> {
    let Query(q) = query?;
    let after = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<i64>().ok())
        .or(q.after);
    let types: Option<Arc<HashSet<String>>> = q
        .kind
        .map(|k| {
            k.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect::<HashSet<_>>()
        })
        .filter(|s| !s.is_empty())
        .map(Arc::new);
    let wanted = {
        let types = types.clone();
        move |kind: &str| types.as_ref().is_none_or(|t| t.contains(kind))
    };

    let (rx, last_id, initial) = {
        let wanted = wanted.clone();
        state
            .db(move |inner, conn| {
                // Inscrever antes de ler: o que for gravado daqui em diante chega pelo canal.
                let rx = inner.hub.subscribe()?;
                let last_id = live::max_id(conn)?;
                let mut initial = vec![sse("hello", last_id, json!({ "last_id": last_id }))];
                match after {
                    None => {}
                    Some(a) if a == last_id => {}
                    Some(a) if a > last_id => {
                        // Banco recriado ou cursor inválido.
                        initial.push(sse("resync", last_id, json!({ "last_id": last_id })));
                    }
                    Some(a) => {
                        let rows = live::fetch_after(conn, a, Some(last_id), MAX_REPLAY + 1)?;
                        if rows.len() as i64 > MAX_REPLAY {
                            initial.push(sse("resync", last_id, json!({ "last_id": last_id })));
                        } else {
                            let events: Vec<_> =
                                rows.into_iter().filter(|e| wanted(&e.kind)).collect();
                            initial.push(sse(
                                "events",
                                last_id,
                                json!({ "events": events, "last_id": last_id }),
                            ));
                        }
                    }
                }
                Ok((rx, last_id, initial))
            })
            .await?
    };

    struct Live<W> {
        rx: broadcast::Receiver<Arc<Batch>>,
        shutdown: watch::Receiver<bool>,
        last_sent: i64,
        wanted: W,
    }
    let live_state = Live {
        rx,
        shutdown: state.inner.shutdown.subscribe(),
        last_sent: last_id,
        wanted,
    };

    let updates = stream::unfold(live_state, |mut s| async move {
        loop {
            let r = tokio::select! {
                _ = s.shutdown.wait_for(|v| *v) => None,
                r = s.rx.recv() => Some(r),
            };
            match r {
                None => return None,
                Some(Ok(b)) => {
                    // Lote já coberto pelo replay inicial.
                    if !b.events.is_empty() && b.last_id <= s.last_sent {
                        continue;
                    }
                    let events: Vec<&EventDto> = b
                        .events
                        .iter()
                        .filter(|e| e.id > s.last_sent && (s.wanted)(&e.kind))
                        .collect();
                    s.last_sent = s.last_sent.max(b.last_id);
                    let ev = sse(
                        "events",
                        s.last_sent,
                        json!({ "events": events, "last_id": s.last_sent }),
                    );
                    return Some((Ok(ev), s));
                }
                Some(Err(broadcast::error::RecvError::Lagged(_))) => {
                    let ev = sse("resync", s.last_sent, json!({ "last_id": s.last_sent }));
                    return Some((Ok(ev), s));
                }
                Some(Err(broadcast::error::RecvError::Closed)) => return None,
            }
        }
    });

    let stream = stream::iter(initial.into_iter().map(Ok)).chain(updates);
    Ok(Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))))
}

fn sse(name: &str, id: i64, data: Value) -> SseEvent {
    SseEvent::default()
        .event(name)
        .id(id.to_string())
        .data(data.to_string())
}

fn escape_like(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

fn group_counts(conn: &Connection, sql: &str) -> Result<serde_json::Map<String, Value>, ApiError> {
    let mut stmt = conn.prepare(sql)?;
    let map = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?
        .map(|row| row.map(|(k, v)| (k, Value::from(v))))
        .collect::<rusqlite::Result<_>>()?;
    Ok(map)
}

async fn metrics(State(state): State<AppState>) -> ApiResult<Value> {
    let body = state
        .db(|_, conn| {
            session::reap_stale(conn)?;
            let mut by_status = group_counts(
                conn,
                "SELECT status, COUNT(*) FROM sessions GROUP BY status",
            )?;
            for s in ["active", "completed", "failed", "aborted"] {
                by_status.entry(s).or_insert(Value::from(0));
            }
            let sessions_total: i64 =
                conn.query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))?;
            let (avg, max): (Option<f64>, Option<i64>) = conn.query_row(
                "SELECT AVG(duration_ms), MAX(duration_ms) FROM sessions WHERE duration_ms IS NOT NULL",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let last_started: Option<i64> =
                conn.query_row("SELECT MAX(started_at) FROM sessions", [], |r| r.get(0))?;
            let by_agent =
                group_counts(conn, "SELECT agent_name, COUNT(*) FROM sessions GROUP BY agent_name")?;

            let events_total: i64 = conn.query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0))?;
            let by_type = group_counts(conn, "SELECT type, COUNT(*) FROM events GROUP BY type")?;
            let (file_events, distinct_files): (i64, i64) = conn.query_row(
                "SELECT COUNT(*), COUNT(DISTINCT file_path) FROM events
                  WHERE type LIKE 'file\\_%' ESCAPE '\\' AND file_path IS NOT NULL",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;

            let snapshots_total: i64 =
                conn.query_row("SELECT COUNT(*) FROM snapshots", [], |r| r.get(0))?;
            let by_kind = group_counts(conn, "SELECT kind, COUNT(*) FROM snapshots GROUP BY kind")?;

            Ok(json!({
                "sessions": {
                    "total": sessions_total,
                    "by_status": by_status,
                    "by_agent": by_agent,
                    "avg_duration_ms": avg.map(|v| v.round() as i64),
                    "max_duration_ms": max,
                    "last_started_at": last_started,
                },
                "events": { "total": events_total, "by_type": by_type },
                "files": { "change_events": file_events, "distinct_files": distinct_files },
                "snapshots": { "total": snapshots_total, "by_kind": by_kind },
            }))
        })
        .await?;
    Ok(Json(body))
}

// ───────────────────────────── diff ─────────────────────────────

#[derive(Debug, Deserialize)]
struct DiffQuery {
    snapshot: Option<String>,
}

#[derive(Debug, Serialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub enum FileStatus {
    /// Não existia no snapshot; existe agora.
    Added,
    Modified,
    /// Existia no snapshot; foi apagado.
    Deleted,
    Unchanged,
}

/// Conteúdo de um lado do diff. `None` = arquivo ausente.
struct Side {
    hash: String,
    bytes: Option<Vec<u8>>,
    size: u64,
}

/// Lê o arquivo atual sem seguir symlinks nem sair do projeto.
fn read_current(ws: &Workspace, rel: &FsPath) -> Result<Option<Side>, ApiError> {
    let abs = ws.project_root.join(rel);
    // Nenhum componente intermediário pode ser symlink (escaparia do projeto).
    let mut cur = ws.project_root.clone();
    for comp in rel.components() {
        cur.push(comp);
        match std::fs::symlink_metadata(&cur) {
            Ok(m) if m.file_type().is_symlink() => {
                return Err(ApiError::Forbidden(format!(
                    "{} é um link simbólico; o AgentTrace não o segue",
                    rel.display()
                )));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(anyhow::Error::from(e).into()),
        }
    }
    let meta = std::fs::metadata(&abs).map_err(anyhow::Error::from)?;
    if meta.is_dir() {
        return Err(ApiError::BadRequest(format!(
            "{} é um diretório",
            rel.display()
        )));
    }
    let size = meta.len();
    if size > MAX_FILE_BYTES {
        return Ok(Some(Side {
            hash: String::new(),
            bytes: None,
            size,
        }));
    }
    let bytes =
        std::fs::read(&abs).with_context(|| format!("não foi possível ler {}", rel.display()))?;
    Ok(Some(Side {
        hash: snapshot::hash_bytes(&bytes),
        size,
        bytes: Some(bytes),
    }))
}

fn validate_file(file: &str) -> Result<std::path::PathBuf, ApiError> {
    let file = file.trim_start_matches('/');
    // Antes da validação geral, para responder 403 (e não 400) a .agenttrace/.
    if file.split('/').any(|seg| seg == DIR_NAME) {
        return Err(ApiError::Forbidden(format!("{DIR_NAME}/ não é exposto")));
    }
    restore::safe_relative(file)
        .map_err(|_| ApiError::BadRequest(format!("caminho inválido: {file:?}")))
}

fn as_text(bytes: &[u8]) -> Option<&str> {
    if bytes.contains(&0) {
        return None;
    }
    std::str::from_utf8(bytes).ok()
}

/// Snapshot de referência: o pedido, ou o do último `run`, ou o mais recente.
fn reference_snapshot(conn: &Connection, target: Option<&str>) -> Result<SnapshotRecord, ApiError> {
    match target {
        Some(t) => snapshot::resolve(conn, Some(t)).map_err(ApiError::from_resolve),
        None => match snapshot::resolve(conn, None) {
            Ok(rec) => Ok(rec),
            Err(_) => snapshot::list(conn)?
                .into_iter()
                .next()
                .ok_or_else(|| ApiError::NotFound("nenhum snapshot registrado ainda".into())),
        },
    }
}

async fn diff(
    State(state): State<AppState>,
    Path(file): Path<String>,
    query: Result<Query<DiffQuery>, QueryRejection>,
) -> ApiResult<Value> {
    let Query(q) = query?;
    let rel = validate_file(&file)?;
    let path = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/");

    let body = state
        .db(move |inner, conn| {
            let ws = &inner.ws;
            let snap = reference_snapshot(conn, q.snapshot.as_deref())?;
            let manifest = snapshot::load_manifest(ws, &snap.hash)?;
            let old = match manifest.files.iter().find(|e| e.path == path) {
                Some(entry) => {
                    let bytes = if entry.size <= MAX_DIFF_BYTES {
                        Some(snapshot::read_object(ws, &entry.hash)?)
                    } else {
                        None
                    };
                    Some(Side {
                        hash: entry.hash.clone(),
                        bytes,
                        size: entry.size,
                    })
                }
                None => None,
            };
            let new = read_current(ws, &rel)?;

            let status = match (&old, &new) {
                (None, None) => {
                    return Err(ApiError::NotFound(format!(
                        "{path} não existe no snapshot {} nem no disco",
                        &snap.id[..12.min(snap.id.len())]
                    )));
                }
                (None, Some(_)) => FileStatus::Added,
                (Some(_), None) => FileStatus::Deleted,
                (Some(o), Some(n)) if !n.hash.is_empty() && o.hash == n.hash => {
                    FileStatus::Unchanged
                }
                _ => FileStatus::Modified,
            };

            let size_of = |s: &Option<Side>| s.as_ref().map(|s| s.size);
            let too_large = [&old, &new]
                .iter()
                .any(|s| s.as_ref().is_some_and(|s| s.size > MAX_DIFF_BYTES));
            let empty: &[u8] = &[];
            let old_bytes = old
                .as_ref()
                .and_then(|s| s.bytes.as_deref())
                .unwrap_or(empty);
            let new_bytes = new
                .as_ref()
                .and_then(|s| s.bytes.as_deref())
                .unwrap_or(empty);
            let texts = (as_text(old_bytes), as_text(new_bytes));
            let binary = !too_large && (texts.0.is_none() || texts.1.is_none());

            let (mut unified, mut added, mut removed) = (None, 0usize, 0usize);
            if let (false, Some(a), Some(b)) = (too_large, texts.0, texts.1)
                && status != FileStatus::Unchanged
            {
                let td = TextDiff::from_lines(a, b);
                for change in td.iter_all_changes() {
                    match change.tag() {
                        ChangeTag::Insert => added += 1,
                        ChangeTag::Delete => removed += 1,
                        ChangeTag::Equal => {}
                    }
                }
                let old_name = if old.is_some() {
                    format!("a/{path}")
                } else {
                    "/dev/null".into()
                };
                let new_name = if new.is_some() {
                    format!("b/{path}")
                } else {
                    "/dev/null".into()
                };
                unified = Some(
                    td.unified_diff()
                        .context_radius(3)
                        .header(&old_name, &new_name)
                        .to_string(),
                );
            }

            Ok(json!({
                "file": path,
                "snapshot": snapshot_dto(&snap),
                "status": status,
                "binary": binary,
                "too_large": too_large,
                "old_size": size_of(&old),
                "new_size": size_of(&new),
                "added_lines": added,
                "removed_lines": removed,
                "diff": unified,
            }))
        })
        .await?;
    Ok(Json(body))
}

fn snapshot_dto(s: &SnapshotRecord) -> Value {
    json!({
        "id": s.id,
        "hash": s.hash,
        "session_id": s.session_id,
        "kind": s.kind.as_str(),
        "created_at": s.created_at,
        "created_at_utc": format_utc(s.created_at),
        "description": s.describe(),
    })
}

// ─────────────────────────── restore ───────────────────────────

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RestoreRequest {
    /// Prefixo de snapshot ou sessão. Sem ele: o snapshot do último `run`.
    pub target: Option<String>,
    /// Precisa ser `true` para alterar arquivos. Sem isso, só devolve o plano.
    #[serde(default)]
    pub confirm: bool,
    /// Força o modo simulação mesmo com `confirm`.
    #[serde(default)]
    pub dry_run: bool,
    /// Restaura mesmo com sessões ativas.
    #[serde(default)]
    pub force: bool,
}

fn plan_dto(plan: &RestorePlan) -> Value {
    json!({
        "snapshot": snapshot_dto(&plan.snapshot),
        "create": plan.create.iter().map(|e| &e.path).collect::<Vec<_>>(),
        "modify": plan.modify.iter().map(|e| &e.path).collect::<Vec<_>>(),
        "delete": plan
            .delete
            .iter()
            .chain(&plan.links_delete)
            .map(|r| &r.path)
            .chain(plan.dirs_delete.iter().map(|r| &r.path))
            .collect::<Vec<_>>(),
        "links_create": plan.links_create.iter().map(|l| &l.path).collect::<Vec<_>>(),
        "dirs_create": plan.dirs_create.iter().map(|d| &d.path).collect::<Vec<_>>(),
        "lost": plan.lost,
        "unchanged": plan.unchanged,
        "skipped_ignored": plan.skipped_ignored,
        "protected": plan.protected,
        "changes": plan.changes(),
    })
}

async fn restore_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<RestoreRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    // Corpo vazio sem Content-Type = pedido de plano com valores padrão.
    let empty = headers
        .get(header::CONTENT_LENGTH)
        .is_some_and(|v| v == "0");
    let req = match body {
        Ok(Json(r)) => r,
        Err(JsonRejection::MissingJsonContentType(_)) if empty => RestoreRequest::default(),
        Err(e) => return Err(e.into()),
    };
    let apply = req.confirm && !req.dry_run;

    // Um restore por vez.
    let _guard = state.inner.restore_lock.lock().await;
    let (status, body) = state
        .db(move |inner, conn| {
            let record =
                snapshot::resolve(conn, req.target.as_deref()).map_err(ApiError::from_resolve)?;
            let plan = restore::plan(&inner.ws, &inner.config.ignore, record)?;
            let plan_json = plan_dto(&plan);
            if !apply || plan.is_empty() {
                let message = if plan.is_empty() {
                    "nada a restaurar: o projeto já está igual ao snapshot"
                } else {
                    "simulação: envie {\"confirm\": true} para aplicar"
                };
                return Ok((
                    StatusCode::OK,
                    json!({ "applied": false, "message": message, "plan": plan_json }),
                ));
            }
            if !req.force {
                let active = restore::active_sessions(conn)?;
                if active > 0 {
                    return Err(ApiError::Conflict(format!(
                        "há {active} sessão(ões) ativa(s); espere terminar ou envie \"force\": true"
                    )));
                }
            }
            let report = restore::apply(conn, &inner.ws, &inner.config.ignore, &plan, req.force)
                .context("restore falhou")?;
            tracing::info!(
                snapshot = %plan.snapshot.id,
                backup = %report.backup.id,
                created = report.created,
                modified = report.modified,
                deleted = report.deleted,
                "restore aplicado via API"
            );
            Ok((
                StatusCode::OK,
                json!({
                    "applied": true,
                    "message": "restaurado",
                    "plan": plan_json,
                    "result": {
                        "session_id": report.session_id,
                        "backup_snapshot_id": report.backup.id,
                        "created": report.created,
                        "modified": report.modified,
                        "deleted": report.deleted,
                    },
                }),
            ))
        })
        .await?;
    Ok((status, Json(body)).into_response())
}

// ───────────────────────────── testes ─────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::restore::manual_snapshot;
    use crate::session::{self, NewEvent, kind};
    use crate::{now_ms, workspace};
    use axum::body::Body;
    use axum::http::Request as HttpRequest;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    struct Fixture {
        _dir: tempfile::TempDir,
        root: std::path::PathBuf,
        app: Router,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().to_path_buf();
            let (ws, _) = workspace::init(&root).unwrap();
            let app = router(AppState::new(ws).unwrap());
            Self {
                _dir: dir,
                root,
                app,
            }
        }

        fn ws(&self) -> Workspace {
            Workspace::for_project(&self.root)
        }

        fn conn(&self) -> Connection {
            db::open(&self.ws().database()).unwrap()
        }

        fn write(&self, rel: &str, content: &str) {
            let p = self.root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, content).unwrap();
        }

        fn read(&self, rel: &str) -> Option<String> {
            std::fs::read_to_string(self.root.join(rel)).ok()
        }

        fn snapshot(&self, label: &str) -> String {
            manual_snapshot(&self.conn(), &self.ws(), &[], Some(label))
                .unwrap()
                .id
        }

        async fn send(&self, req: HttpRequest<Body>) -> (StatusCode, Value) {
            let res = self.app.clone().oneshot(req).await.unwrap();
            let status = res.status();
            let bytes = res.into_body().collect().await.unwrap().to_bytes();
            let body = serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| panic!("resposta não é JSON: {bytes:?}"));
            (status, body)
        }

        async fn get(&self, uri: &str) -> (StatusCode, Value) {
            self.send(
                HttpRequest::get(uri)
                    .header(header::HOST, "127.0.0.1:4545")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
        }

        async fn post(&self, uri: &str, body: Value) -> (StatusCode, Value) {
            self.send(
                HttpRequest::post(uri)
                    .header(header::HOST, "localhost:4545")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
        }
    }

    /// Sessão de agente concluída com alguns eventos.
    fn seed_session(conn: &Connection, agent: &str, status: SessionStatus) -> String {
        let id = session::create(conn, agent, "echo hi", now_ms()).unwrap();
        for (k, file, payload) in [
            (kind::STDOUT, None, Some("hi\n")),
            (kind::FILE_CREATED, Some("a.txt"), None),
            (kind::FILE_MODIFIED, Some("a.txt"), None),
            (kind::PROCESS_EXITED, None, Some(r#"{"exit_code":0}"#)),
        ] {
            session::add_event(
                conn,
                &NewEvent {
                    session_id: &id,
                    kind: k,
                    file_path: file,
                    payload,
                    timestamp: now_ms(),
                    ..Default::default()
                },
            )
            .unwrap();
        }
        if status != SessionStatus::Active {
            session::finish(conn, &id, now_ms() + 10, status, Some(0), 120).unwrap();
        }
        id
    }

    fn err_code(body: &Value) -> &str {
        body["error"]["code"].as_str().unwrap_or("<sem código>")
    }

    #[test]
    fn host_and_origin_checks() {
        for ok in [
            "127.0.0.1",
            "127.0.0.1:4545",
            "localhost:1",
            "LOCALHOST",
            "[::1]:4545",
            "[::1]",
        ] {
            assert!(host_is_local(ok), "{ok}");
        }
        for bad in [
            "evil.com",
            "127.0.0.1.evil.com",
            "evil.com:4545",
            "[::2]:1",
            "[::1]x",
            "",
        ] {
            assert!(!host_is_local(bad), "{bad}");
        }
        assert!(origin_is_local("http://localhost:3000"));
        assert!(origin_is_local("http://127.0.0.1:4545"));
        assert!(!origin_is_local("https://evil.com"));
        assert!(!origin_is_local("null"));
        assert!(!origin_is_local("http://localhost.evil.com"));
    }

    #[tokio::test]
    async fn health_and_json_404() {
        let f = Fixture::new();
        let (st, body) = f.get("/api/health").await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(body["status"], "ok");

        let (st, body) = f.get("/api/nao-existe").await;
        assert_eq!(st, StatusCode::NOT_FOUND);
        assert_eq!(err_code(&body), "not_found");

        let (st, body) = f
            .send(
                HttpRequest::delete("/api/sessions")
                    .header(header::HOST, "127.0.0.1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(st, StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(err_code(&body), "method_not_allowed");
    }

    #[tokio::test]
    async fn rejects_foreign_host_and_origin() {
        let f = Fixture::new();
        let (st, body) = f
            .send(
                HttpRequest::get("/api/sessions")
                    .header(header::HOST, "attacker.example:4545")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(st, StatusCode::FORBIDDEN);
        assert_eq!(err_code(&body), "forbidden");

        let (st, _) = f
            .send(
                HttpRequest::get("/api/sessions")
                    .header(header::HOST, "127.0.0.1:4545")
                    .header(header::ORIGIN, "https://attacker.example")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(st, StatusCode::FORBIDDEN);

        // Sem Host nenhum também é recusado.
        let (st, _) = f
            .send(
                HttpRequest::get("/api/sessions")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(st, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn sessions_list_filter_and_validation() {
        let f = Fixture::new();
        let conn = f.conn();
        let done = seed_session(&conn, "claude", SessionStatus::Completed);
        seed_session(&conn, "codex", SessionStatus::Failed);
        seed_session(&conn, "aider", SessionStatus::Active);

        let (st, body) = f.get("/api/sessions").await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(body["count"], 3);
        let first = &body["sessions"][0];
        assert!(first["started_at_utc"].is_string());

        let (_, body) = f.get("/api/sessions?status=completed").await;
        assert_eq!(body["count"], 1);
        let s = &body["sessions"][0];
        assert_eq!(s["id"], done.as_str());
        assert_eq!(s["agent_name"], "claude");
        assert_eq!(s["duration_ms"], 120);
        assert_eq!(s["event_count"], 4);
        assert_eq!(s["file_changes"], 2);

        let (_, body) = f.get("/api/sessions?limit=2").await;
        assert_eq!(body["count"], 2);

        let (st, body) = f.get("/api/sessions?status=dormindo").await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
        assert_eq!(err_code(&body), "bad_request");
        let (st, _) = f.get("/api/sessions?limit=abc").await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
        let (st, _) = f.get("/api/sessions?limit=0").await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn events_filters_and_pagination() {
        let f = Fixture::new();
        let conn = f.conn();
        let a = seed_session(&conn, "claude", SessionStatus::Completed);
        seed_session(&conn, "codex", SessionStatus::Completed);

        let (st, body) = f.get("/api/events").await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(body["count"], 8);
        assert!(body["next_after"].is_null());

        let (_, body) = f.get(&format!("/api/events?session={}", &a[..8])).await;
        assert_eq!(body["count"], 4);
        let evs = body["events"].as_array().unwrap();
        assert!(evs.iter().all(|e| e["session_id"] == a.as_str()));
        // Payload JSON vira objeto; texto continua texto.
        assert_eq!(evs[0]["type"], "stdout");
        assert_eq!(evs[0]["payload"], "hi\n");
        assert_eq!(evs[3]["payload"]["exit_code"], 0);

        let (_, body) = f.get("/api/events?type=file_modified").await;
        assert_eq!(body["count"], 2);
        let (_, body) = f.get("/api/events?type=file_modified,stdout").await;
        assert_eq!(body["count"], 4);
        let (_, body) = f.get("/api/events?type=,").await;
        assert_eq!(body["count"], 8);
        let (_, body) = f
            .get("/api/events?file=a.txt&session=".to_string().as_str())
            .await;
        assert_eq!(body["count"], 4);

        // Paginação por cursor.
        let (_, page1) = f.get("/api/events?limit=5").await;
        assert_eq!(page1["count"], 5);
        let cursor = page1["next_after"].as_i64().unwrap();
        let (_, page2) = f.get(&format!("/api/events?limit=5&after={cursor}")).await;
        assert_eq!(page2["count"], 3);
        assert!(page2["next_after"].is_null());
        assert!(page2["events"][0]["id"].as_i64().unwrap() > cursor);

        // Curingas do LIKE não vazam filtro: nenhuma sessão casa → 404.
        let (status, body) = f.get("/api/events?session=%25").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["error"]["code"], "not_found");

        // Sessão inexistente → 404 (antes devolvia lista vazia).
        let (status, _) = f.get("/api/events?session=ffffffff").await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // Mais recentes primeiro.
        let (_, body) = f.get("/api/events?order=desc&limit=3").await;
        let ids: Vec<i64> = body["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["id"].as_i64().unwrap())
            .collect();
        assert_eq!(ids.len(), 3);
        assert!(ids.windows(2).all(|w| w[0] > w[1]));
        assert_eq!(ids[0], page2["events"][2]["id"].as_i64().unwrap());
        assert!(body["next_after"].is_null());
        let (st, _) = f.get("/api/events?order=sideways").await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn metrics_aggregates() {
        let f = Fixture::new();
        let (st, body) = f.get("/api/metrics").await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(body["sessions"]["total"], 0);
        assert_eq!(body["sessions"]["by_status"]["active"], 0);
        assert!(body["sessions"]["avg_duration_ms"].is_null());

        let conn = f.conn();
        seed_session(&conn, "claude", SessionStatus::Completed);
        seed_session(&conn, "claude", SessionStatus::Failed);
        f.write("x.txt", "1");
        f.snapshot("m1");

        let (_, body) = f.get("/api/metrics").await;
        assert_eq!(body["sessions"]["total"], 3); // 2 + sessão do snapshot manual
        assert_eq!(body["sessions"]["by_status"]["completed"], 2);
        assert_eq!(body["sessions"]["by_status"]["failed"], 1);
        assert_eq!(body["sessions"]["by_agent"]["claude"], 2);
        assert!(body["sessions"]["avg_duration_ms"].as_i64().is_some());
        assert_eq!(body["events"]["by_type"]["file_created"], 2);
        assert_eq!(body["files"]["change_events"], 4);
        assert_eq!(body["files"]["distinct_files"], 1);
        assert_eq!(body["snapshots"]["total"], 1);
        assert_eq!(body["snapshots"]["by_kind"]["manual"], 1);
    }

    #[tokio::test]
    async fn diff_statuses() {
        let f = Fixture::new();
        let (st, body) = f.get("/api/diff/a.txt").await;
        assert_eq!(st, StatusCode::NOT_FOUND, "{body}");

        f.write("src/a.txt", "um\ndois\ntrês\n");
        f.write("gone.txt", "adeus\n");
        f.write("same.txt", "igual\n");
        let snap = f.snapshot("base");
        f.write("src/a.txt", "um\nDOIS\ntrês\nquatro\n");
        std::fs::remove_file(f.root.join("gone.txt")).unwrap();
        f.write("new.txt", "oi\n");

        let (st, body) = f.get("/api/diff/src/a.txt").await;
        assert_eq!(st, StatusCode::OK, "{body}");
        assert_eq!(body["file"], "src/a.txt");
        assert_eq!(body["status"], "modified");
        assert_eq!(body["snapshot"]["id"], snap.as_str());
        assert_eq!(body["added_lines"], 2);
        assert_eq!(body["removed_lines"], 1);
        let d = body["diff"].as_str().unwrap();
        assert!(
            d.contains("--- a/src/a.txt") && d.contains("+++ b/src/a.txt"),
            "{d}"
        );
        assert!(
            d.contains("-dois\n") && d.contains("+DOIS\n") && d.contains("+quatro\n"),
            "{d}"
        );

        let (_, body) = f.get("/api/diff/gone.txt").await;
        assert_eq!(body["status"], "deleted");
        assert!(body["diff"].as_str().unwrap().contains("+++ /dev/null"));
        assert_eq!(body["removed_lines"], 1);

        let (_, body) = f.get("/api/diff/new.txt").await;
        assert_eq!(body["status"], "added");
        assert_eq!(body["added_lines"], 1);

        let (_, body) = f.get("/api/diff/same.txt").await;
        assert_eq!(body["status"], "unchanged");
        assert!(body["diff"].is_null());

        let (st, _) = f.get("/api/diff/nada.txt").await;
        assert_eq!(st, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn diff_binary_explicit_snapshot_and_bad_paths() {
        let f = Fixture::new();
        std::fs::write(f.root.join("img.bin"), [0u8, 1, 2, 3]).unwrap();
        f.write("t.txt", "v1\n");
        let s1 = f.snapshot("s1");
        f.write("t.txt", "v2\n");
        let _s2 = f.snapshot("s2");
        std::fs::write(f.root.join("img.bin"), [0u8, 9]).unwrap();

        let (_, body) = f.get("/api/diff/img.bin").await;
        assert_eq!(body["status"], "modified");
        assert_eq!(body["binary"], true);
        assert!(body["diff"].is_null());

        // Snapshot mais recente (s2): t.txt não mudou desde então.
        let (_, body) = f.get("/api/diff/t.txt").await;
        assert_eq!(body["status"], "unchanged");
        // Pedindo s1 explicitamente: mudou.
        let (_, body) = f
            .get(&format!("/api/diff/t.txt?snapshot={}", &s1[..8]))
            .await;
        assert_eq!(body["status"], "modified");
        assert_eq!(body["snapshot"]["id"], s1.as_str());

        let (st, body) = f.get("/api/diff/t.txt?snapshot=zzzzzz").await;
        assert_eq!(st, StatusCode::NOT_FOUND, "{body}");
        let (st, _) = f.get("/api/diff/t.txt?snapshot=ab").await;
        assert_eq!(st, StatusCode::BAD_REQUEST);

        let (st, _) = f.get("/api/diff/.agenttrace/config.json").await;
        assert_eq!(st, StatusCode::FORBIDDEN);
        let (st, _) = f.get("/api/diff/src/%2E%2E/%2E%2E/etc/passwd").await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
        let (st, _) = f.get("/api/diff/a//b").await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn diff_refuses_symlinks() {
        let f = Fixture::new();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret"), "x").unwrap();
        std::os::unix::fs::symlink(outside.path(), f.root.join("link")).unwrap();
        f.write("k.txt", "k");
        f.snapshot("s");
        let (st, body) = f.get("/api/diff/link/secret").await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{body}");
    }

    #[tokio::test]
    async fn restore_plan_then_confirm() {
        let f = Fixture::new();
        f.write("app.txt", "bom\n");
        let snap = f.snapshot("antes");
        f.write("app.txt", "ruim\n");
        f.write("lixo.txt", "x\n");

        // Sem confirm: só o plano, nada muda.
        let (st, body) = f
            .post("/api/restore", json!({ "target": &snap[..8] }))
            .await;
        assert_eq!(st, StatusCode::OK, "{body}");
        assert_eq!(body["applied"], false);
        assert_eq!(body["plan"]["modify"], json!(["app.txt"]));
        assert_eq!(body["plan"]["delete"], json!(["lixo.txt"]));
        assert_eq!(f.read("app.txt").as_deref(), Some("ruim\n"));

        // dry_run vence confirm.
        let (_, body) = f
            .post(
                "/api/restore",
                json!({ "target": &snap[..8], "confirm": true, "dry_run": true }),
            )
            .await;
        assert_eq!(body["applied"], false);
        assert!(f.root.join("lixo.txt").exists());

        // Confirmado: aplica e devolve o backup para desfazer.
        let (st, body) = f
            .post(
                "/api/restore",
                json!({ "target": &snap[..8], "confirm": true }),
            )
            .await;
        assert_eq!(st, StatusCode::OK, "{body}");
        assert_eq!(body["applied"], true);
        assert_eq!(body["result"]["modified"], 1);
        assert_eq!(body["result"]["deleted"], 1);
        assert_eq!(f.read("app.txt").as_deref(), Some("bom\n"));
        assert!(!f.root.join("lixo.txt").exists());
        assert!(f.ws().database().is_file());

        // Desfazer pelo backup.
        let backup = body["result"]["backup_snapshot_id"]
            .as_str()
            .unwrap()
            .to_string();
        let (_, body) = f
            .post("/api/restore", json!({ "target": backup, "confirm": true }))
            .await;
        assert_eq!(body["applied"], true);
        assert_eq!(f.read("app.txt").as_deref(), Some("ruim\n"));

        // De novo no mesmo alvo: nada a fazer.
        let (_, body) = f
            .post("/api/restore", json!({ "target": backup, "confirm": true }))
            .await;
        assert_eq!(body["applied"], false);
        assert_eq!(body["plan"]["changes"], 0);
    }

    #[tokio::test]
    async fn restore_errors() {
        let f = Fixture::new();
        // Sem snapshot de run.
        let (st, body) = f.post("/api/restore", json!({})).await;
        assert_eq!(st, StatusCode::NOT_FOUND, "{body}");

        f.write("a.txt", "1");
        let snap = f.snapshot("s");
        f.write("a.txt", "2");

        // Sessão ativa bloqueia com 409, force libera.
        seed_session(&f.conn(), "claude", SessionStatus::Active);
        let (st, body) = f
            .post("/api/restore", json!({ "target": snap, "confirm": true }))
            .await;
        assert_eq!(st, StatusCode::CONFLICT, "{body}");
        assert_eq!(err_code(&body), "conflict");
        assert_eq!(f.read("a.txt").as_deref(), Some("2"));
        let (st, _) = f
            .post(
                "/api/restore",
                json!({ "target": snap, "confirm": true, "force": true }),
            )
            .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(f.read("a.txt").as_deref(), Some("1"));

        // JSON inválido, campo desconhecido, sem Content-Type.
        let (st, body) = f
            .send(
                HttpRequest::post("/api/restore")
                    .header(header::HOST, "127.0.0.1")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from("{nao é json"))
                    .unwrap(),
            )
            .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
        let (st, _) = f.post("/api/restore", json!({ "confirma": true })).await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
        let (st, body) = f
            .send(
                HttpRequest::post("/api/restore")
                    .header(header::HOST, "127.0.0.1")
                    .header(header::CONTENT_TYPE, "text/plain")
                    .body(Body::from(r#"{"confirm":true}"#))
                    .unwrap(),
            )
            .await;
        assert_eq!(st, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{body}");
        assert_eq!(err_code(&body), "unsupported_media_type");
    }

    // ───────────── stream SSE ─────────────

    /// Lê o corpo SSE acumulando texto até ter `n` mensagens (ignora comentários).
    struct SseReader {
        body: Body,
        buf: String,
    }

    impl SseReader {
        async fn open(f: &Fixture, uri: &str, last_event_id: Option<&str>) -> Self {
            let mut req = HttpRequest::get(uri).header(header::HOST, "127.0.0.1:4545");
            if let Some(id) = last_event_id {
                req = req.header("last-event-id", id);
            }
            let res = f
                .app
                .clone()
                .oneshot(req.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(res.status(), StatusCode::OK);
            let ct = res.headers()[header::CONTENT_TYPE]
                .to_str()
                .unwrap()
                .to_owned();
            assert!(ct.starts_with("text/event-stream"), "{ct}");
            Self {
                body: res.into_body(),
                buf: String::new(),
            }
        }

        /// Próxima mensagem `(event, id, data)`, ou pânico após 3s.
        async fn next(&mut self) -> (String, i64, Value) {
            tokio::time::timeout(Duration::from_secs(3), async {
                loop {
                    if let Some(pos) = self.buf.find("\n\n") {
                        let block: String = self.buf.drain(..pos + 2).collect();
                        let (mut ev, mut id, mut data) = (String::new(), 0, String::new());
                        for line in block.lines() {
                            if let Some(v) = line.strip_prefix("event: ") {
                                ev = v.into();
                            } else if let Some(v) = line.strip_prefix("id: ") {
                                id = v.parse().unwrap();
                            } else if let Some(v) = line.strip_prefix("data: ") {
                                data.push_str(v);
                            }
                        }
                        if ev.is_empty() {
                            continue; // keep-alive
                        }
                        return (ev, id, serde_json::from_str(&data).unwrap());
                    }
                    let frame = self.body.frame().await.expect("stream terminou").unwrap();
                    if let Ok(d) = frame.into_data() {
                        self.buf.push_str(std::str::from_utf8(&d).unwrap());
                    }
                }
            })
            .await
            .expect("nenhuma mensagem SSE em 3s")
        }
    }

    fn ids(v: &Value) -> Vec<i64> {
        v["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["id"].as_i64().unwrap())
            .collect()
    }

    fn add(conn: &Connection, session: &str, k: &str, file: Option<&str>) {
        session::add_event(
            conn,
            &NewEvent {
                session_id: session,
                kind: k,
                file_path: file,
                timestamp: now_ms(),
                ..Default::default()
            },
        )
        .unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stream_replays_and_pushes_live_events() {
        let f = Fixture::new();
        let conn = f.conn();
        let sid = seed_session(&conn, "claude", SessionStatus::Active);
        let total = live::max_id(&conn).unwrap();

        let mut s = SseReader::open(&f, "/api/stream?after=0", None).await;
        let (ev, id, data) = s.next().await;
        assert_eq!((ev.as_str(), id), ("hello", total));
        assert_eq!(data["last_id"], total);
        let (ev, id, data) = s.next().await;
        assert_eq!((ev.as_str(), id), ("events", total));
        assert_eq!(ids(&data).len() as i64, total, "{data}");

        // Gravação feita por outra conexão (como o processo `run`) chega ao vivo.
        add(&conn, &sid, kind::FILE_CREATED, Some("novo.rs"));
        let (ev, id, data) = s.next().await;
        assert_eq!((ev.as_str(), id), ("events", total + 1));
        assert_eq!(ids(&data), vec![total + 1]);
        assert_eq!(data["events"][0]["type"], "file_created");
        assert_eq!(data["events"][0]["file_path"], "novo.rs");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stream_filters_types_and_honors_last_event_id() {
        let f = Fixture::new();
        let conn = f.conn();
        let sid = seed_session(&conn, "claude", SessionStatus::Active);
        let total = live::max_id(&conn).unwrap();

        // Last-Event-ID vence o `after` da query; sem `after` não há replay.
        let mut s = SseReader::open(
            &f,
            "/api/stream?after=0&type=file_created,file_modified",
            Some(&(total - 2).to_string()),
        )
        .await;
        assert_eq!(s.next().await.0, "hello");
        let (_, _, data) = s.next().await;
        // Os 2 últimos do seed são file_modified e process_exited: só o primeiro passa.
        assert_eq!(data["events"].as_array().unwrap().len(), 1, "{data}");
        assert_eq!(data["events"][0]["type"], "file_modified");

        add(&conn, &sid, kind::STDOUT, None);
        add(&conn, &sid, kind::FILE_MODIFIED, Some("a.txt"));
        // stdout é filtrado; o cursor (id) avança mesmo assim.
        let mut seen = Vec::new();
        while seen.is_empty() {
            let (ev, id, data) = s.next().await;
            assert_eq!(ev, "events");
            assert!(id > total);
            seen = data["events"].as_array().unwrap().clone();
        }
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0]["type"], "file_modified");
        assert_eq!(seen[0]["id"], total + 2);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stream_asks_resync_for_cursor_ahead_of_db() {
        let f = Fixture::new();
        seed_session(&f.conn(), "claude", SessionStatus::Completed);
        let mut s = SseReader::open(&f, "/api/stream?after=99999", None).await;
        assert_eq!(s.next().await.0, "hello");
        assert_eq!(s.next().await.0, "resync");

        let (st, body) = f.get("/api/stream?after=abc").await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    }
}
