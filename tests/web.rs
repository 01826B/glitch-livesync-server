use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use mangayomi_livesync::server::Server;
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;

#[tokio::test]
async fn web_files_keep_their_addresses_and_headers() {
    let db = PgPoolOptions::new()
        .connect_lazy("postgres://unused@127.0.0.1:1/unused")
        .unwrap();
    let app = Server::new(db, "https://sync.example".into()).router();
    for (path, kind) in [
        ("/", "text/html"),
        ("/account.js", "text/javascript"),
        ("/account.css", "text/css"),
        ("/passkeys.js", "text/javascript"),
    ] {
        let mut bodies = Vec::new();
        for encoding in ["identity", "gzip"] {
            let mut request = Request::get(path)
                .header("host", "sync.example")
                .header("accept-encoding", encoding)
                .body(Body::empty())
                .unwrap();
            request.extensions_mut().insert(axum::extract::ConnectInfo(
                "127.0.0.1:1".parse::<std::net::SocketAddr>().unwrap(),
            ));
            let response = app.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), 200, "{path}");
            let headers = response.headers().clone();
            assert_eq!(headers["content-type"], format!("{kind}; charset=utf-8"));
            assert_eq!(headers["cache-control"], "no-store");
            assert_eq!(headers["x-content-type-options"], "nosniff");
            assert_eq!(headers["referrer-policy"], "no-referrer");
            assert_eq!(headers["strict-transport-security"], "max-age=31536000");
            assert_eq!(
                headers["content-security-policy"],
                "default-src 'self'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'"
            );
            let mut body = to_bytes(response.into_body(), 1 << 20)
                .await
                .unwrap()
                .to_vec();
            if headers.contains_key("content-encoding") {
                assert_eq!(
                    (encoding, &headers["vary"]),
                    ("gzip", &"Accept-Encoding".parse().unwrap())
                );
                body = mangayomi_livesync::storage::unpack(&body, 1 << 20).unwrap();
            }
            bodies.push(body);
        }
        assert_eq!(bodies[0], bodies[1], "{path}");
    }
}
