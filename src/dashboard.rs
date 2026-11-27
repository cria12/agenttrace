//! Dashboard web embutido no binário (gerado por `build.rs` a partir de
//! `dashboard/dist`). O `serve` entrega estes arquivos em tudo que não é `/api`.

use axum::body::Body;
use axum::http::{HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};

include!(concat!(env!("OUT_DIR"), "/dashboard_assets.rs"));

/// O dashboard foi embutido neste build?
pub fn available() -> bool {
    !ASSETS.is_empty()
}

pub fn get(path: &str) -> Option<&'static [u8]> {
    ASSETS.iter().find(|(p, _)| *p == path).map(|(_, b)| *b)
}

pub fn mime(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

const MISSING: &str = r#"<!doctype html><html lang="pt-BR"><meta charset="utf-8">
<title>AgentTrace</title>
<body style="font-family:system-ui;max-width:40rem;margin:4rem auto;line-height:1.5;padding:0 1rem">
<h1>AgentTrace API no ar</h1>
<p>Este binário foi compilado sem o dashboard web. Para incluí-lo:</p>
<pre>cd dashboard && npm ci && npm run build
cargo install --path .</pre>
<p>A API continua disponível em <a href="/api/health">/api/health</a>.</p>
</body></html>"#;

/// Responde um caminho que não é da API. Rotas desconhecidas sem extensão
/// caem no `index.html` (SPA).
pub fn serve(method: &Method, uri: &Uri) -> Option<Response> {
    if method != Method::GET && method != Method::HEAD {
        return None;
    }
    let path = uri.path().trim_start_matches('/');
    if !available() {
        return Some(html(StatusCode::OK, MISSING.as_bytes(), "no-cache"));
    }
    if let Some(bytes) = (!path.is_empty()).then(|| get(path)).flatten() {
        // Arquivos em assets/ têm hash no nome: podem ficar em cache para sempre.
        let cache = if path.starts_with("assets/") {
            "public, max-age=31536000, immutable"
        } else {
            "no-cache"
        };
        return Some(asset(bytes, mime(path), cache));
    }
    let last = path.rsplit('/').next().unwrap_or("");
    if path.is_empty() || !last.contains('.') {
        return get("index.html").map(|b| html(StatusCode::OK, b, "no-cache"));
    }
    None
}

fn html(status: StatusCode, body: &'static [u8], cache: &'static str) -> Response {
    let mut r = asset(body, "text/html; charset=utf-8", cache);
    *r.status_mut() = status;
    r
}

fn asset(body: &'static [u8], mime: &'static str, cache: &'static str) -> Response {
    let mut r = Body::from(body).into_response();
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mime_types() {
        assert_eq!(mime("assets/index-x.js"), "text/javascript; charset=utf-8");
        assert_eq!(mime("favicon.svg"), "image/svg+xml");
        assert_eq!(mime("x.bin"), "application/octet-stream");
    }

    #[test]
    fn non_get_is_not_served() {
        assert!(serve(&Method::POST, &"/".parse().unwrap()).is_none());
    }

    #[test]
    fn root_and_spa_routes_return_html() {
        for p in ["/", "/sessoes/abc"] {
            let r = serve(&Method::GET, &p.parse().unwrap()).expect("html");
            assert_eq!(r.status(), StatusCode::OK);
            assert!(
                r.headers()[header::CONTENT_TYPE]
                    .to_str()
                    .unwrap()
                    .starts_with("text/html")
            );
        }
    }

    #[test]
    fn missing_file_with_extension_is_404() {
        if available() {
            assert!(serve(&Method::GET, &"/nao-existe.js".parse().unwrap()).is_none());
        }
    }
}
