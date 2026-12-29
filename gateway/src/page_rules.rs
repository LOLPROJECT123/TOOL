//! The page's files, and what the browser is told with each answer for them: the
//! page loads only TOOL's own files. `web/src/builtPage.test.mjs` keeps the
//! built page within these rules.

use axum::http::{header, HeaderValue};
use axum::response::Response;
use axum::Router;
use std::path::Path;
use tower_http::services::ServeDir;

const LOADS: &str =
    "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; \
    connect-src 'self'; worker-src 'self'; object-src 'none'; base-uri 'none'; form-action 'self'; \
    frame-ancestors 'none'";

/// `router`, with the files in `dir` for every address it has no route for. Only
/// those answers carry the page's rules. A `dir` that is not there adds nothing.
pub fn with_page_files(router: Router, dir: &Path) -> Router {
    if !dir.exists() {
        return router;
    }
    let files = Router::new()
        .fallback_service(ServeDir::new(dir))
        .layer(axum::middleware::map_response(with_rules));
    router.fallback_service(files)
}

async fn with_rules(mut answer: Response) -> Response {
    let headers = answer.headers_mut();
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(LOADS),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    // Not "no-referrer": a browser then sends `Origin: null` with a form post,
    // which `auth.rs` refuses.
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("same-origin"),
    );
    answer
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use axum::routing::{get, post};
    use tower::ServiceExt;

    async fn ask(
        dir: &Path,
        method: &str,
        uri: &str,
        with: Option<(header::HeaderName, HeaderValue)>,
    ) -> Response {
        let mut request = Request::builder().method(method).uri(uri);
        if let Some((name, value)) = with {
            request = request.header(name, value);
        }
        let routes = Router::new()
            .route("/api/health", get(|| async { "ok" }))
            .route("/v1/chat/completions", post(|| async { "ok" }));
        with_page_files(routes, dir)
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap()
    }

    fn carries_the_rules(answer: &Response, what: &str) {
        let said = |name: header::HeaderName| {
            answer
                .headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string()
        };
        let loads = said(header::CONTENT_SECURITY_POLICY);
        for rule in [
            "default-src 'self';",
            "script-src 'self';",
            "style-src 'self';",
            "img-src 'self' data:;",
            "connect-src 'self';",
            "worker-src 'self';",
            "object-src 'none';",
            "base-uri 'none';",
            "form-action 'self';",
            "frame-ancestors 'none'",
        ] {
            assert!(loads.contains(rule), "{what}: {rule} is not in {loads}");
        }
        assert!(
            !loads.contains("unsafe") && !loads.contains("blob:"),
            "{what}: {loads}"
        );
        assert_eq!(said(header::X_CONTENT_TYPE_OPTIONS), "nosniff", "{what}");
        assert_eq!(said(header::REFERRER_POLICY), "same-origin", "{what}");
    }

    #[tokio::test]
    async fn every_answer_for_the_page_carries_the_rules() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("index.html"), "<!doctype html>").unwrap();

        let page = ask(dir.path(), "GET", "/", None).await;
        assert_eq!(page.status(), StatusCode::OK);
        carries_the_rules(&page, "the page");

        let changed = page.headers()[header::LAST_MODIFIED].clone();
        let since = Some((header::IF_MODIFIED_SINCE, changed));
        let same = ask(dir.path(), "GET", "/index.html", since).await;
        assert_eq!(same.status(), StatusCode::NOT_MODIFIED);
        carries_the_rules(&same, "not changed");

        let range = Some((header::RANGE, HeaderValue::from_static("bytes=0-3")));
        let part = ask(dir.path(), "GET", "/", range).await;
        assert_eq!(part.status(), StatusCode::PARTIAL_CONTENT);
        carries_the_rules(&part, "a part");

        let none = ask(dir.path(), "GET", "/no-such-file", None).await;
        assert_eq!(none.status(), StatusCode::NOT_FOUND);
        carries_the_rules(&none, "not found");

        let refused = ask(dir.path(), "POST", "/", None).await;
        assert_eq!(refused.status(), StatusCode::METHOD_NOT_ALLOWED);
        carries_the_rules(&refused, "refused");

        for (method, route) in [("GET", "/api/health"), ("POST", "/v1/chat/completions")] {
            let answer = ask(dir.path(), method, route, None).await;
            assert_eq!(answer.status(), StatusCode::OK, "{route}");
            for name in [header::CONTENT_SECURITY_POLICY, header::REFERRER_POLICY] {
                assert!(!answer.headers().contains_key(name), "{route}");
            }
        }
    }

    #[test]
    fn the_gateway_serves_the_page_through_these_rules() {
        let routes = include_str!("api/mod.rs");
        assert!(routes.contains("page_rules::with_page_files("));
        assert!(!routes.contains("ServeDir"), "files served past the rules");
    }
}
