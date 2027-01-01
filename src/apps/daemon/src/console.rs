//! The Console for a browser, on the same address as the API.
//!
//! The page is a part of this program, so it always fits the API beside it.
//! Being on one address, it uses the daemon's own sign-in: a cookie that the
//! page cannot read and that no other site can use.

use axum::{
    Router,
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header},
    middleware::map_response,
    response::{Html, IntoResponse, Response},
    routing::get,
};
use std::sync::Arc;

/// One file of the page, packed with gzip, which every browser reads.
#[derive(Clone, Copy, Debug)]
pub(crate) struct File {
    pub path: &'static str,
    pub gzip: &'static [u8],
}

/// Empty in a build without the Console. See `build.rs`.
pub(crate) const FILES: &[File] = include!(concat!(env!("OUT_DIR"), "/console_files.rs"));

const INDEX: &str = "/index.html";

/// The page may run its own code, talk to this address and nothing else, and
/// no other page may show it in a frame.
const HEADERS: [(HeaderName, &str); 7] = [
    (
        header::CONTENT_SECURITY_POLICY,
        "default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; connect-src 'self'; \
         img-src 'self' data: blob:; style-src 'self'; base-uri 'none'; form-action 'none'; \
         frame-ancestors 'none'",
    ),
    (header::X_FRAME_OPTIONS, "DENY"),
    (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    // With `no-referrer`, browsers send `Origin: null` to the API, which then
    // refuses every change.
    (header::REFERRER_POLICY, "same-origin"),
    (
        HeaderName::from_static("cross-origin-opener-policy"),
        "same-origin",
    ),
    (
        HeaderName::from_static("cross-origin-resource-policy"),
        "same-origin",
    ),
    (
        HeaderName::from_static("permissions-policy"),
        "camera=(), geolocation=(), microphone=(), payment=(), usb=()",
    ),
];

/// Serves `files` to browsers that use the address `origin`.
pub(crate) fn router(files: &'static [File], origin: &str) -> Router {
    let mut router = Router::new();
    for file in files {
        if file.path == INDEX {
            let origin: Arc<str> = origin.into();
            router = router.route(
                "/",
                get(move |headers: HeaderMap| async move { index(*file, &headers, &origin) }),
            );
        } else {
            router = router.route(file.path, get(move || async move { asset(*file) }));
        }
    }
    router.layer(map_response(|mut response: Response| async move {
        for (name, value) in HEADERS {
            response
                .headers_mut()
                .insert(name, HeaderValue::from_static(value));
        }
        response
    }))
}

fn index(file: File, headers: &HeaderMap, origin: &str) -> Response {
    let host = headers
        .get(header::HOST)
        .and_then(|host| host.to_str().ok())
        .unwrap_or_default();
    let expected = origin.split_once("://").map_or(origin, |(_, host)| host);
    if !host.eq_ignore_ascii_case(expected) {
        return elsewhere(origin);
    }
    // It names the files of this version, so a browser asks for it each time.
    packed(file, "no-cache")
}

/// The API refuses a sign-in from any address but its own, so the page would
/// open and then fail. `origin` is parsed at the start and has no markup.
fn elsewhere(origin: &str) -> Response {
    let page = format!(
        "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width\"><title>Canaveral Console</title>\
         <h1>The Console is at another address</h1>\
         <p>Open <a href=\"{origin}/\">{origin}</a>.</p>\
         <p>If that is not how you reach this cluster, set <code>origin</code> in the \
         configuration of canaverald to the address that you use.</p></html>"
    );
    let headers = [(header::CACHE_CONTROL, "no-store")];
    (StatusCode::MISDIRECTED_REQUEST, headers, Html(page)).into_response()
}

fn asset(file: File) -> Response {
    // The folder is named after what is in it.
    packed(file, "public, max-age=31536000, immutable")
}

fn packed(file: File, cache: &'static str) -> Response {
    let headers = [
        (header::CONTENT_TYPE, content_type(file.path)),
        (header::CONTENT_ENCODING, "gzip"),
        (header::CACHE_CONTROL, cache),
    ];
    (headers, file.gzip).into_response()
}

fn content_type(path: &str) -> &'static str {
    match path.rsplit_once('.').map(|(_, kind)| kind) {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("wasm") => "application/wasm",
        Some("svg") => "image/svg+xml",
        Some("ttf") => "font/ttf",
        _ => "text/plain; charset=utf-8",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{Body, to_bytes},
        http::{Method, Request},
    };
    use hyper_util::service::TowerToHyperService;

    const PAGE: &[File] = &[
        File {
            path: INDEX,
            gzip: b"page",
        },
        File {
            path: "/assets/0123/console_bg.wasm",
            gzip: b"wasm",
        },
    ];

    async fn ask(router: Router, method: Method, path: &str, host: &str) -> Response {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, host)
            .body(Body::empty())
            .unwrap();
        hyper::service::Service::call(&TowerToHyperService::new(router), request)
            .await
            .unwrap()
    }

    fn header_of(response: &Response, name: HeaderName) -> &str {
        response.headers()[name].to_str().unwrap()
    }

    #[tokio::test]
    async fn a_browser_gets_the_page_and_keeps_only_its_files() {
        let router = router(PAGE, "https://console.example");
        for (path, kind, cache, body) in [
            ("/", "text/html; charset=utf-8", "no-cache", "page"),
            (
                "/assets/0123/console_bg.wasm",
                "application/wasm",
                "public, max-age=31536000, immutable",
                "wasm",
            ),
        ] {
            let response = ask(router.clone(), Method::GET, path, "Console.example").await;
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            assert_eq!(header_of(&response, header::CONTENT_TYPE), kind);
            assert_eq!(header_of(&response, header::CACHE_CONTROL), cache);
            assert_eq!(header_of(&response, header::CONTENT_ENCODING), "gzip");
            let policy = header_of(&response, header::CONTENT_SECURITY_POLICY);
            assert!(policy.starts_with("default-src 'none'"));
            assert!(policy.contains("frame-ancestors 'none'"));
            assert!(!policy.contains("unsafe-inline"));
            assert_eq!(header_of(&response, header::X_FRAME_OPTIONS), "DENY");
            assert_eq!(header_of(&response, header::REFERRER_POLICY), "same-origin");
            let bytes = to_bytes(response.into_body(), 100).await.unwrap();
            assert_eq!(bytes, body);
        }
        for path in ["/index.html", "/assets", "/assets/0123/other", "/console"] {
            let response = ask(router.clone(), Method::GET, path, "console.example").await;
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
        }
        let response = ask(router, Method::POST, "/", "console.example").await;
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    }

    #[tokio::test]
    async fn another_address_leads_to_the_one_that_can_sign_in() {
        let router = router(PAGE, "http://127.0.0.1:8080");
        for host in ["localhost:8080", "127.0.0.1", "rebound.example:8080", ""] {
            let response = ask(router.clone(), Method::GET, "/", host).await;
            assert_eq!(
                response.status(),
                StatusCode::MISDIRECTED_REQUEST,
                "{host:?}"
            );
            assert_eq!(header_of(&response, header::CACHE_CONTROL), "no-store");
            assert_eq!(header_of(&response, header::X_FRAME_OPTIONS), "DENY");
            let bytes = to_bytes(response.into_body(), 10_000).await.unwrap();
            let page = String::from_utf8(bytes.to_vec()).unwrap();
            assert!(page.contains("href=\"http://127.0.0.1:8080/\""));
        }
    }

    #[tokio::test]
    async fn a_build_without_the_page_serves_none() {
        let response = ask(
            router(&[], "http://a.example"),
            Method::GET,
            "/",
            "a.example",
        )
        .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
}
