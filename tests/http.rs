use axum::{
    Router,
    body::{Body, to_bytes},
    extract::ConnectInfo,
    http::{HeaderMap, Request},
};
use mangayomi_livesync::{protocol::token, server::Server, storage};
use serde_json::{Value, json};
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{net::SocketAddr, str::FromStr};
use tower::ServiceExt;
#[path = "e2ee/mod.rs"]
mod e2ee;

#[path = "performance/mod.rs"]
mod performance;

#[path = "paging/mod.rs"]
mod paging;

#[path = "fields/mod.rs"]
mod fields;

#[path = "kinds/mod.rs"]
mod kinds;

struct TestServer {
    app: Router,
    server: Server,
    live: mangayomi_livesync::server::LiveHub,
    db: PgPool,
    admin: PgPool,
    schema: String,
    starts: std::sync::Mutex<std::collections::HashMap<String, Value>>,
}
impl TestServer {
    async fn new() -> Option<Self> {
        Self::with_trusted_proxies("").await
    }
    async fn with_trusted_proxies(trusted: &str) -> Option<Self> {
        let Ok(dsn) = std::env::var("TEST_DATABASE_URL") else {
            eprintln!("TEST_DATABASE_URL unset: HTTP PostgreSQL checks not run");
            return None;
        };
        let admin = PgPoolOptions::new().connect(&dsn).await.unwrap();
        let schema = format!("http_test_{}", hex::encode(&token().as_bytes()[..16]));
        sqlx::query(&format!("CREATE SCHEMA {schema}"))
            .execute(&admin)
            .await
            .unwrap();
        let options = PgConnectOptions::from_str(&dsn)
            .unwrap()
            .options([("search_path", schema.as_str())]);
        let db = PgPoolOptions::new()
            .max_connections(4)
            .connect_with(options)
            .await
            .unwrap();
        sqlx::raw_sql(include_str!("../schema.sql"))
            .execute(&db)
            .await
            .unwrap();
        let mut server = Server::new(db.clone(), "https://sync.example".into());
        server.trusted_proxies =
            mangayomi_livesync::server::parse_trusted_proxies(trusted).unwrap();
        let live = server.live.clone();
        let app = server.clone().router();
        Some(Self {
            app,
            server,
            live,
            db,
            admin,
            schema,
            starts: Default::default(),
        })
    }
    async fn close(self) {
        self.db.close().await;
        sqlx::query(&format!("DROP SCHEMA {} CASCADE", self.schema))
            .execute(&self.admin)
            .await
            .unwrap();
        self.admin.close().await;
    }
    async fn raw(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: Vec<u8>,
        status: u16,
    ) -> (HeaderMap, Vec<u8>) {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json");
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let mut request = request.body(Body::from(body)).unwrap();
        request.extensions_mut().insert(ConnectInfo(
            "127.0.0.1:12345".parse::<SocketAddr>().unwrap(),
        ));
        let response = self.app.clone().oneshot(request).await.unwrap();
        let actual = response.status();
        let headers = response.headers().clone();
        let body = to_bytes(response.into_body(), 8 << 20)
            .await
            .unwrap()
            .to_vec();
        assert_eq!(
            actual.as_u16(),
            status,
            "{method} {path}: {}",
            String::from_utf8_lossy(&body)
        );
        assert_eq!(headers["x-content-type-options"], "nosniff");
        (headers, body)
    }
    async fn call(
        &self,
        method: &str,
        path: &str,
        bearer: &str,
        body: Value,
        status: u16,
    ) -> Value {
        let auth = format!("Bearer {bearer}");
        let (_, raw) = self
            .raw(
                method,
                path,
                &[("authorization", &auth)],
                serde_json::to_vec(&body).unwrap(),
                status,
            )
            .await;
        serde_json::from_slice(&raw).unwrap()
    }
    async fn session(&self, email: &str, register: bool) -> Value {
        if register {
            self.call(
                "POST",
                "/api/live/v3/register",
                "",
                json!({"email":email,"password":"a sufficiently long password"}),
                202,
            )
            .await;
        }
        self.call(
            "POST",
            "/api/live/v3/login",
            "",
            json!({"email":email,"password":"a sufficiently long password","device_name":"test"}),
            200,
        )
        .await
    }
    async fn grant(&self, email: &str) -> Result<String, String> {
        mangayomi_livesync::admin::grant_admin(&self.db, email, "a sufficiently long password")
            .await
            .map_err(|e| e.to_string())
    }
    async fn exchange(&self, auth: &str, mut body: Value, status: u16) -> Value {
        let cached = self.starts.lock().unwrap().get(auth).cloned();
        let start = if let Some(start) = cached {
            start
        } else {
            let start = self.snapshot(auth).await;
            self.starts
                .lock()
                .unwrap()
                .insert(auth.into(), start.clone());
            start
        };
        if body["cursor"].as_str().is_none_or(str::is_empty) {
            body["cursor"] = start["cursor"].clone();
        }
        if body["groups"].as_array().is_some_and(|g| !g.is_empty()) {
            for g in body["groups"].as_array_mut().unwrap() {
                *g = v3_group(g.clone());
            }
            body["library_epoch"] = start["library_epoch"].clone();
            let pushed = self
                .call("POST", "/api/live/v3/push", auth, body.clone(), status)
                .await;
            if status != 200 {
                return pushed;
            }
            let pulled = self
                .call(
                    "POST",
                    "/api/live/v3/pull",
                    auth,
                    json!({"cursor":body["cursor"]}),
                    200,
                )
                .await;
            let mut result = pushed;
            for (key, value) in pulled.as_object().unwrap() {
                result[key] = value.clone();
            }
            result
        } else {
            body.as_object_mut().unwrap().remove("groups");
            let mut result = self
                .call("POST", "/api/live/v3/pull", auth, body, status)
                .await;
            result["acks"] = json!([]);
            result["states"] = json!([]);
            result
        }
    }
    async fn snapshot(&self, auth: &str) -> Value {
        self.call("POST", "/api/live/v3/snapshot", auth, json!({}), 200)
            .await
    }
    async fn replace(&self, auth: &str, mut body: Value, status: u16) -> Value {
        if let Some(groups) = body
            .get_mut("batch")
            .and_then(|b| b.get_mut("groups"))
            .and_then(Value::as_array_mut)
        {
            for group in groups {
                *group = v3_group(group.clone());
            }
        }
        self.call("POST", "/api/live/v3/replace-library", auth, body, status)
            .await
    }
}
fn group(kind: &str, url: &str, field: &str, value: Value) -> Value {
    let mut entity = json!({"kind":kind,"url":url});
    if kind == "work" || kind == "chapter" {
        entity["source_key"] = json!("source");
    }
    if kind == "chapter" {
        entity["work_url"] = json!("/work");
    }
    json!({"entity":entity,"generation":"1","work_generation":"1","changes":[{"id":token(),"device_seq":"1","field":field,"base_revision":"0","operation":"set","value":value}]})
}
fn batch(groups: Vec<Value>, sequence: &str) -> Value {
    json!({"id":token(),"sequence":sequence,"groups":groups})
}

#[tokio::test]
async fn authentication_and_browser_boundaries() {
    let Some(s) = TestServer::new().await else {
        return;
    };
    let a = s.session("a@example.com", true).await;
    s.grant("a@example.com").await.unwrap();
    let b = s.session("b@example.com", true).await;
    let key = a["api_key"].as_str().unwrap();
    assert_eq!(
        s.call("GET", "/api/live/v3/account", key, Value::Null, 200)
            .await["account_id"],
        a["account_id"]
    );
    let hash: Vec<u8> = sqlx::query_scalar("SELECT api_hash FROM devices WHERE id=$1")
        .bind(a["device_id"].as_str().unwrap())
        .fetch_one(&s.db)
        .await
        .unwrap();
    assert_eq!(hash, mangayomi_livesync::protocol::digest(key));
    sqlx::query("UPDATE devices SET access_expires=now()-interval '1 day', expires_at=now()-interval '1 day' WHERE id=$1").bind(a["device_id"].as_str().unwrap()).execute(&s.db).await.unwrap();
    s.call(
        "GET",
        "/api/live/v3/account",
        a["access_token"].as_str().unwrap(),
        Value::Null,
        401,
    )
    .await;
    s.call("GET", "/api/live/v3/account", key, Value::Null, 200)
        .await;
    s.call(
        "DELETE",
        &format!("/api/live/v3/devices/{}", b["device_id"].as_str().unwrap()),
        key,
        json!({}),
        404,
    )
    .await;
    let credentials = json!({"email":"a@example.com","password":"a sufficiently long password"});
    s.raw(
        "POST",
        "/api/live/v3/web/login",
        &[],
        serde_json::to_vec(&credentials).unwrap(),
        403,
    )
    .await;
    s.raw(
        "POST",
        "/api/live/v3/web/login",
        &[("origin", "https://evil.example"), ("x-live-sync-web", "1")],
        serde_json::to_vec(&credentials).unwrap(),
        403,
    )
    .await;
    let (headers, _) = s
        .raw(
            "POST",
            "/api/live/v3/web/login",
            &[("origin", "https://sync.example"), ("x-live-sync-web", "1")],
            serde_json::to_vec(&credentials).unwrap(),
            200,
        )
        .await;
    let cookie = headers["set-cookie"].to_str().unwrap();
    for flag in [
        "__Host-live_sync=",
        "HttpOnly",
        "Secure",
        "SameSite=Strict",
        "Path=/",
    ] {
        assert!(cookie.contains(flag));
    }
    let cookie = cookie.split(';').next().unwrap();
    s.raw(
        "GET",
        "/api/live/v3/web/admin/accounts",
        &[("cookie", cookie), ("x-live-sync-web", "1")],
        vec![],
        200,
    )
    .await;
    s.raw(
        "POST",
        "/api/live/v3/web/logout",
        &[("cookie", cookie), ("x-live-sync-web", "1")],
        b"{}".to_vec(),
        403,
    )
    .await;
    s.raw(
        "POST",
        "/api/live/v3/web/logout",
        &[
            ("cookie", cookie),
            ("x-live-sync-web", "1"),
            ("origin", "https://sync.example"),
        ],
        b"{}".to_vec(),
        200,
    )
    .await;
    s.raw(
        "GET",
        "/api/live/v3/web/account",
        &[("cookie", cookie), ("x-live-sync-web", "1")],
        vec![],
        401,
    )
    .await;
    let fresh = s.session("a@example.com", false).await;
    let refresh = json!({"refresh_token":fresh["refresh_token"]});
    let rotated = s
        .call("POST", "/api/live/v3/refresh", "", refresh.clone(), 200)
        .await;
    let retried = s
        .call("POST", "/api/live/v3/refresh", "", refresh.clone(), 200)
        .await;
    for key in ["device_id", "access_token", "refresh_token"] {
        assert_eq!(retried[key], rotated[key]);
    }
    s.call(
        "GET",
        "/api/live/v3/account",
        rotated["access_token"].as_str().unwrap(),
        Value::Null,
        200,
    )
    .await;
    sqlx::query(
        "UPDATE devices SET access_expires=access_expires-interval '61 seconds' WHERE id=$1",
    )
    .bind(rotated["device_id"].as_str().unwrap())
    .execute(&s.db)
    .await
    .unwrap();
    s.call("POST", "/api/live/v3/refresh", "", refresh, 401)
        .await;
    s.call(
        "GET",
        "/api/live/v3/account",
        rotated["access_token"].as_str().unwrap(),
        Value::Null,
        401,
    )
    .await;
    s.close().await;
}

#[tokio::test]
async fn rate_limit_keys_use_the_proxied_client_ip_only_behind_a_trusted_proxy() {
    let Some(s) = TestServer::with_trusted_proxies("10.9.0.1").await else {
        return;
    };
    async fn login(s: &TestServer, peer: &str, forwarded: &str) {
        let mut request = Request::builder()
            .method("POST")
            .uri("/api/live/v3/login")
            .header("content-type", "application/json")
            .header("x-forwarded-for", forwarded)
            .body(Body::from(
                json!({"email":"nobody@example.com","password":"a sufficiently long password","device_name":"t"}).to_string(),
            ))
            .unwrap();
        request.extensions_mut().insert(ConnectInfo(
            format!("{peer}:4000").parse::<SocketAddr>().unwrap(),
        ));
        assert_eq!(s.app.clone().oneshot(request).await.unwrap().status(), 401);
    }
    async fn bucket(s: &TestServer, ip: &str) -> Option<i32> {
        sqlx::query_scalar("SELECT count FROM rate_limits WHERE key=$1")
            .bind(mangayomi_livesync::protocol::digest(format!(
                "auth-ip:{ip}"
            )))
            .fetch_optional(&s.db)
            .await
            .unwrap()
    }
    login(&s, "10.9.0.1", "1.1.1.1, 203.0.113.5").await;
    login(&s, "10.9.0.1", "203.0.113.5").await;
    assert_eq!(bucket(&s, "203.0.113.5").await, Some(2));
    assert_eq!(bucket(&s, "1.1.1.1").await, None);
    assert_eq!(bucket(&s, "10.9.0.1").await, None);
    login(&s, "198.51.100.7", "203.0.113.5").await;
    assert_eq!(bucket(&s, "198.51.100.7").await, Some(1));
    assert_eq!(bucket(&s, "203.0.113.5").await, Some(2));
    login(&s, "10.9.0.1", "2001:db8::7").await;
    assert_eq!(bucket(&s, "2001:db8::7").await, Some(1));
    s.close().await;
}

#[tokio::test]
async fn sync_retry_isolation_compression_and_snapshot_paging() {
    let Some(s) = TestServer::new().await else {
        return;
    };
    let a = s.session("sync@example.com", true).await;
    let peer = s.session("sync@example.com", false).await;
    let stranger = s.session("stranger@example.com", true).await;
    let auth = a["api_key"].as_str().unwrap();
    let mut groups = vec![group("work", "/work", "favorite", json!(true))];
    for i in 0..510 {
        groups.push(group(
            "chapter",
            &format!("/chapter/{i}"),
            "read_state",
            json!({"read":true,"generation":"1"}),
        ));
    }
    let request = batch(groups, "1");
    let first = s.exchange(auth, request.clone(), 200).await;
    assert_eq!(first["acks"].as_array().unwrap().len(), 511);
    assert!(
        first["acks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|a| a["status"] == "accepted")
    );
    assert_eq!(s.exchange(auth, request.clone(), 200).await, first);
    let mut changed = request.clone();
    changed["groups"][0]["changes"][0]["value"] = json!(false);
    s.exchange(auth, changed, 409).await;
    let more = (510..1020)
        .map(|i| {
            group(
                "chapter",
                &format!("/chapter/{i}"),
                "read_state",
                json!({"read":true,"generation":"1"}),
            )
        })
        .collect();
    s.exchange(auth, batch(more, "2"), 200).await;
    let summary = s
        .call("GET", "/api/live/v3/summary", auth, Value::Null, 200)
        .await;
    assert_eq!(summary["read_chapters"], 1020);
    let snapshot = s.snapshot(auth).await;
    let (headers, packed) = s
        .raw(
            "POST",
            "/api/live/v3/snapshot",
            &[
                ("authorization", &format!("Bearer {auth}")),
                ("accept-encoding", "gzip"),
            ],
            b"{}".to_vec(),
            200,
        )
        .await;
    assert_eq!(headers["content-encoding"], "gzip");
    let unpacked: Value =
        serde_json::from_slice(&storage::unpack(&packed, 8 << 20).unwrap()).unwrap();
    for key in ["items", "cursor", "library_epoch", "sequence"] {
        assert_eq!(unpacked[key], snapshot[key], "{key}");
    }
    assert!(packed.len() < serde_json::to_vec(&snapshot).unwrap().len() / 2);
    let mut total = snapshot["items"].as_array().unwrap().len();
    let mut page = snapshot["next_page"].clone();
    assert_ne!(page, "");
    while page != "" {
        let next = s
            .call(
                "POST",
                "/api/live/v3/snapshot",
                auth,
                json!({"page":page}),
                200,
            )
            .await;
        total += next["items"].as_array().unwrap().len();
        page = next["next_page"].clone();
    }
    assert_eq!(total, 1021);
    assert!(
        s.snapshot(stranger["api_key"].as_str().unwrap()).await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    s.exchange(
        stranger["api_key"].as_str().unwrap(),
        json!({"cursor":first["next_cursor"]}),
        400,
    )
    .await;
    s.call(
        "POST",
        "/api/live/v3/snapshot",
        auth,
        json!({"page":format!("{}x", snapshot["next_page"].as_str().unwrap())}),
        400,
    )
    .await;
    let peer_key = peer["api_key"].as_str().unwrap();
    let auth_header = format!("Bearer {peer_key}");
    let compressed_cursor = s.starts.lock().unwrap()[auth]["cursor"].clone();
    let (headers, packed) = s
        .raw(
            "POST",
            "/api/live/v3/push",
            &[
                ("authorization", &auth_header),
                ("content-encoding", "gzip"),
                ("accept-encoding", "gzip"),
            ],
            storage::pack(serde_json::to_string(&json!({"cursor":compressed_cursor,"library_epoch":snapshot["library_epoch"],"id":token(),"sequence":"1","groups":[v3_group(group("work","/compressed","favorite",json!(true)))]})).unwrap().as_bytes()).unwrap(),
            200,
        )
        .await;
    assert_eq!(headers["content-encoding"], "gzip");
    let pulled: Value =
        serde_json::from_slice(&storage::unpack(&packed, 8 << 20).unwrap()).unwrap();
    assert_eq!(pulled["acks"][0]["status"], "accepted");
    s.raw(
        "POST",
        "/api/live/v3/push",
        &[
            ("authorization", &auth_header),
            ("content-encoding", "gzip"),
        ],
        storage::pack(&vec![b' '; (1 << 20) + 1]).unwrap(),
        413,
    )
    .await;
    s.exchange(auth, json!({"cursor":null,"groups":null}), 200)
        .await;
    s.call("POST", "/api/live/v1/mutations", auth, json!({}), 404)
        .await;
    s.close().await;
}

#[tokio::test]
async fn replacement_atomicity_epoch_and_restart() {
    let Some(mut s) = TestServer::new().await else {
        return;
    };
    let a = s.session("replace@example.com", true).await;
    let b = s.session("replace@example.com", false).await;
    let auth = a["api_key"].as_str().unwrap();
    let peer = b["api_key"].as_str().unwrap();
    let old = batch(
        vec![
            group("work", "/old", "favorite", json!(true)),
            group(
                "settings",
                "glitch",
                "preference.sni_fragmentation",
                json!({"value":true}),
            ),
        ],
        "1",
    );
    s.exchange(peer, old.clone(), 200).await;
    let bad = token();
    s.replace(auth, json!({"id":bad,"action":"begin","batch":null}), 200)
        .await;
    s.replace(auth, json!({"id":bad,"action":"upload","part":0,"batch":{"groups":[group("chapter","/orphan","bookmark",json!(true))]}}), 200).await;
    assert_eq!(
        s.replace(auth, json!({"id":bad,"action":"commit","count":1}), 400)
            .await["reason"],
        "missing_work"
    );
    assert_eq!(s.snapshot(auth).await["items"].as_array().unwrap().len(), 2);
    let id = token();
    s.replace(auth, json!({"id":id,"action":"begin"}), 200)
        .await;
    let upload = json!({"id":id,"action":"upload","part":0,"batch":{"groups":[group("work","/work","favorite",json!(true)),group("chapter","/chapter","read_state",json!({"read":true,"generation":"1"}))]}});
    s.replace(auth, upload.clone(), 200).await;
    s.app = Server::new(s.db.clone(), "https://sync.example".into()).router();
    s.replace(auth, upload, 200).await;
    s.replace(auth, json!({"id":id,"action":"commit","count":2}), 409)
        .await;
    let commit = json!({"id":id,"action":"commit","count":1});
    let receipt = s.replace(auth, commit.clone(), 200).await;
    assert_eq!(
        s.replace(auth, commit, 200).await["library_epoch"],
        receipt["library_epoch"]
    );
    assert_eq!(
        s.exchange(peer, old, 409).await["error"],
        "library_replaced"
    );
    let snapshot = s.snapshot(peer).await;
    assert_eq!(snapshot["library_epoch"], receipt["library_epoch"]);
    assert_eq!(snapshot["items"].as_array().unwrap().len(), 3);
    assert!(
        snapshot["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|x| x["entity"]["url"] != "/old")
    );
    s.exchange(
        peer,
        json!({"library_epoch":snapshot["library_epoch"],"cursor":snapshot["cursor"]}),
        200,
    )
    .await;
    s.close().await;
}

#[derive(Default)]
struct Browser {
    cookies: std::collections::BTreeMap<String, String>,
}
impl Browser {
    async fn call(&mut self, s: &TestServer, path: &str, body: Value, status: u16) -> Value {
        let cookies = self
            .cookies
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; ");
        let (headers, raw) = s
            .raw(
                "POST",
                &format!("/api/live/v3/web/{path}"),
                &[
                    ("cookie", &cookies),
                    ("origin", "https://sync.example"),
                    ("x-live-sync-web", "1"),
                ],
                serde_json::to_vec(&body).unwrap(),
                status,
            )
            .await;
        for cookie in headers.get_all("set-cookie") {
            let cookie = cookie.to_str().unwrap();
            let (name, value) = cookie.split(';').next().unwrap().split_once('=').unwrap();
            if cookie.contains("Max-Age=0") {
                self.cookies.remove(name);
            } else {
                self.cookies.insert(name.into(), value.into());
            }
        }
        serde_json::from_slice(&raw).unwrap()
    }
}
struct Authenticator {
    key: openssl::pkey::PKey<openssl::pkey::Private>,
    id: Vec<u8>,
    handle: String,
    counter: u32,
}
impl Authenticator {
    fn new(start: &Value) -> Self {
        let curve =
            openssl::ec::EcGroup::from_curve_name(openssl::nid::Nid::X9_62_PRIME256V1).unwrap();
        let key = openssl::pkey::PKey::from_ec_key(openssl::ec::EcKey::generate(&curve).unwrap())
            .unwrap();
        Self {
            key,
            id: token().into_bytes(),
            handle: start["options"]["publicKey"]["user"]["id"]
                .as_str()
                .unwrap()
                .into(),
            counter: 0,
        }
    }
    fn response(&mut self, start: &Value, register: bool, broken: &str) -> Value {
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        use mangayomi_livesync::protocol::digest;
        use serde_cbor_2::Value as Cbor;
        let encode = |v: &[u8]| URL_SAFE_NO_PAD.encode(v);
        let client = serde_json::to_vec(&json!({"type":if register {"webauthn.create"} else {"webauthn.get"}, "challenge":if broken == "challenge" { token() } else { start["options"]["publicKey"]["challenge"].as_str().unwrap().into() }, "origin":if broken == "origin" {"https://evil.example"} else {"https://sync.example"}, "crossOrigin":broken == "cross-origin"})).unwrap();
        let mut auth = digest(if broken == "rp" {
            "evil.example"
        } else {
            "sync.example"
        });
        auth.push((if broken == "verification" { 1 } else { 5 }) | if register { 0x40 } else { 0 });
        self.counter += 1;
        auth.extend(self.counter.to_be_bytes());
        let mut response = json!({"clientDataJSON":encode(&client)});
        if register {
            let ec = self.key.ec_key().unwrap();
            let mut ctx = openssl::bn::BigNumContext::new().unwrap();
            let point = ec
                .public_key()
                .to_bytes(
                    ec.group(),
                    openssl::ec::PointConversionForm::UNCOMPRESSED,
                    &mut ctx,
                )
                .unwrap();
            let cose = Cbor::Map(
                [
                    (Cbor::Integer(1), Cbor::Integer(2)),
                    (Cbor::Integer(3), Cbor::Integer(-7)),
                    (Cbor::Integer(-1), Cbor::Integer(1)),
                    (Cbor::Integer(-2), Cbor::Bytes(point[1..33].to_vec())),
                    (Cbor::Integer(-3), Cbor::Bytes(point[33..65].to_vec())),
                ]
                .into(),
            );
            auth.extend([0; 16]);
            auth.extend((self.id.len() as u16).to_be_bytes());
            auth.extend(&self.id);
            auth.extend(serde_cbor_2::to_vec(&cose).unwrap());
            let attestation = Cbor::Map(
                [
                    (Cbor::Text("fmt".into()), Cbor::Text("none".into())),
                    (Cbor::Text("authData".into()), Cbor::Bytes(auth)),
                    (Cbor::Text("attStmt".into()), Cbor::Map(Default::default())),
                ]
                .into(),
            );
            response["attestationObject"] =
                json!(encode(&serde_cbor_2::to_vec(&attestation).unwrap()));
            response["transports"] = json!(["internal"]);
        } else {
            let mut signer =
                openssl::sign::Signer::new(openssl::hash::MessageDigest::sha256(), &self.key)
                    .unwrap();
            signer.update(&auth).unwrap();
            signer.update(&digest(&client)).unwrap();
            let mut signature = signer.sign_to_vec().unwrap();
            if broken == "signature" {
                signature[0] ^= 1;
            }
            response["authenticatorData"] = json!(encode(&auth));
            response["signature"] = json!(encode(&signature));
            response["userHandle"] = json!(if broken == "account" {
                token()
            } else {
                self.handle.clone()
            });
        }
        json!({"ceremony":start["ceremony"],"credential":{"id":encode(&self.id),"rawId":encode(&self.id),"type":"public-key","clientExtensionResults":{},"response":response}})
    }
}

#[tokio::test]
async fn passkey_signatures_binding_replay_and_restart() {
    let Some(mut s) = TestServer::new().await else {
        return;
    };
    let account = s.session("passkey@example.com", true).await;
    let mut browser = Browser::default();
    browser
        .call(
            &s,
            "login",
            json!({"email":"passkey@example.com","password":"a sufficiently long password"}),
            200,
        )
        .await;
    let start = browser
        .call(
            &s,
            "passkeys/register/begin",
            json!({"name":"test authenticator"}),
            200,
        )
        .await;
    let mut key = Authenticator::new(&start);
    let register = key.response(&start, true, "");
    browser
        .call(&s, "passkeys/register/finish", register.clone(), 200)
        .await;
    browser
        .call(&s, "passkeys/register/finish", register, 400)
        .await;
    browser.call(&s, "logout", Value::Null, 200).await;
    let start = browser
        .call(&s, "passkeys/login/begin", Value::Null, 200)
        .await;
    s.app = Server::new(s.db.clone(), "https://sync.example".into()).router();
    let login = key.response(&start, false, "");
    Browser::default()
        .call(&s, "passkeys/login/finish", login.clone(), 400)
        .await;
    let result = browser
        .call(&s, "passkeys/login/finish", login.clone(), 200)
        .await;
    assert_eq!(result["account_id"], account["account_id"]);
    assert!(result.get("access_token").is_none());
    browser.call(&s, "passkeys/login/finish", login, 400).await;
    for broken in [
        "origin",
        "rp",
        "challenge",
        "signature",
        "verification",
        "account",
        "cross-origin",
    ] {
        let mut stranger = Browser::default();
        let start = stranger
            .call(&s, "passkeys/login/begin", Value::Null, 200)
            .await;
        assert_eq!(
            stranger
                .call(
                    &s,
                    "passkeys/login/finish",
                    key.response(&start, false, broken),
                    400
                )
                .await["error"],
            "passkey_failed",
            "{broken}"
        );
    }
    let start = browser
        .call(&s, "passkeys/login/begin", Value::Null, 200)
        .await;
    key.counter = 0;
    browser
        .call(
            &s,
            "passkeys/login/finish",
            key.response(&start, false, ""),
            400,
        )
        .await;
    s.close().await;
}

#[tokio::test]
async fn concurrent_registration_and_live_revocation() {
    use futures_util::StreamExt;
    use tokio_tungstenite::{connect_async, tungstenite::client::IntoClientRequest};
    let Some(s) = TestServer::new().await else {
        return;
    };
    let (a, b) = tokio::join!(
        s.session("race-a@example.com", true),
        s.session("race-b@example.com", true)
    );
    let admins: i64 = sqlx::query_scalar("SELECT count(*) FROM accounts WHERE is_admin")
        .fetch_one(&s.db)
        .await
        .unwrap();
    assert_eq!(admins, 0);
    let peer = s.session("race-a@example.com", false).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = s.app.clone();
    let task = tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let mut request = format!("ws://{address}/api/live/v3/events")
        .into_client_request()
        .unwrap();
    request.headers_mut().insert(
        "authorization",
        format!("Bearer {}", peer["api_key"].as_str().unwrap())
            .parse()
            .unwrap(),
    );
    let (mut socket, _) = connect_async(request).await.unwrap();
    let ready = tokio::time::timeout(std::time::Duration::from_secs(5), socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let ready: Value = serde_json::from_str(ready.to_text().unwrap()).unwrap();
    assert_eq!(ready["type"], "ready");
    assert!(ready["cursor"].as_str().is_some_and(|c| !c.is_empty()));
    let idle = s
        .call(
            "POST",
            "/api/live/v3/pull",
            peer["api_key"].as_str().unwrap(),
            json!({"cursor":ready["cursor"]}),
            200,
        )
        .await;
    assert_eq!(idle["changes"], json!([]));
    assert_eq!(idle["next_cursor"], ready["cursor"]);
    let auth = a["api_key"].as_str().unwrap();
    s.exchange(
        auth,
        batch(vec![group("work", "/work", "favorite", json!(true))], "1"),
        200,
    )
    .await;
    let changed = tokio::time::timeout(std::time::Duration::from_secs(5), socket.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(changed.to_text().unwrap().len() < 1024);
    let event: Value = serde_json::from_str(changed.to_text().unwrap()).unwrap();
    assert_eq!(event["type"], "changed");
    assert_ne!(event["cursor"], ready["cursor"]);
    let caught_up = s
        .call(
            "POST",
            "/api/live/v3/pull",
            peer["api_key"].as_str().unwrap(),
            json!({"cursor":event["cursor"]}),
            200,
        )
        .await;
    assert_eq!(caught_up["changes"], json!([]));
    assert_eq!(caught_up["next_cursor"], event["cursor"]);
    let behind = s
        .call(
            "POST",
            "/api/live/v3/pull",
            peer["api_key"].as_str().unwrap(),
            json!({"cursor":ready["cursor"]}),
            200,
        )
        .await;
    assert_eq!(behind["changes"].as_array().unwrap().len(), 1);
    assert_eq!(behind["next_cursor"], event["cursor"]);
    s.call(
        "DELETE",
        &format!(
            "/api/live/v3/devices/{}",
            peer["device_id"].as_str().unwrap()
        ),
        auth,
        json!({}),
        200,
    )
    .await;
    let closed = tokio::time::timeout(std::time::Duration::from_secs(5), socket.next())
        .await
        .unwrap();
    assert!(
        closed.is_none()
            || closed
                .as_ref()
                .is_some_and(|v| v.is_err() || v.as_ref().unwrap().is_close())
    );
    s.call(
        "GET",
        "/api/live/v3/account",
        peer["api_key"].as_str().unwrap(),
        Value::Null,
        401,
    )
    .await;
    s.call(
        "DELETE",
        "/api/live/v3/account",
        auth,
        json!({"password":"a sufficiently long password"}),
        200,
    )
    .await;
    for table in ["devices", "sync_entities", "sync_keys"] {
        let count: i64 =
            sqlx::query_scalar(&format!("SELECT count(*) FROM {table} WHERE account_id=$1"))
                .bind(a["account_id"].as_str().unwrap())
                .fetch_one(&s.db)
                .await
                .unwrap();
        assert_eq!(count, 0, "{table}");
    }
    s.call(
        "GET",
        "/api/live/v3/account",
        b["api_key"].as_str().unwrap(),
        Value::Null,
        200,
    )
    .await;
    task.abort();
    let _ = task.await;
    s.close().await;
}

#[tokio::test]
async fn conflict_candidates_and_batch_rollback() {
    let Some(s) = TestServer::new().await else {
        return;
    };
    let a = s.session("conflict@example.com", true).await;
    let b = s.session("conflict@example.com", false).await;
    let auth = a["api_key"].as_str().unwrap();
    let peer = b["api_key"].as_str().unwrap();
    s.exchange(
        auth,
        batch(
            vec![
                group("work", "/work", "favorite", json!(true)),
                group(
                    "chapter",
                    "/chapter",
                    "progress",
                    json!({"kind":"page","position":12,"total":20}),
                ),
            ],
            "1",
        ),
        200,
    )
    .await;
    let conflict = s
        .exchange(
            peer,
            batch(
                vec![group(
                    "chapter",
                    "/chapter",
                    "progress",
                    json!({"kind":"page","position":5,"total":20}),
                )],
                "1",
            ),
            200,
        )
        .await;
    assert_eq!(conflict["acks"][0]["status"], "conflict");
    let progress = &conflict["states"][0]["fields"]["progress"];
    assert_eq!(progress["value"]["position"], 12);
    assert_eq!(
        progress["candidates"][b["device_id"].as_str().unwrap()]["value"]["position"],
        5
    );
    let before = s.exchange(auth, json!({}), 200).await;
    let valid = group("work", "/new", "favorite", json!(true));
    let mut conflicting = valid.clone();
    conflicting["changes"][0]["value"] = json!(false);
    s.exchange(auth, batch(vec![valid.clone(), conflicting], "2"), 400)
        .await;
    assert_eq!(
        s.exchange(auth, json!({}), 200).await["next_cursor"],
        before["next_cursor"]
    );
    assert_eq!(s.snapshot(auth).await["items"].as_array().unwrap().len(), 2);
    assert_eq!(
        s.exchange(auth, batch(vec![valid], "2"), 200).await["acks"][0]["status"],
        "accepted"
    );
    s.close().await;
}

#[tokio::test]
async fn lifecycle_and_read_generations_reject_stale_devices() {
    let Some(s) = TestServer::new().await else {
        return;
    };
    async fn mutate(s: &TestServer, auth: &str, g: Value, expected: &str) -> Value {
        let start = s.snapshot(auth).await;
        let sequence = start["sequence"].as_str().unwrap().parse::<u64>().unwrap() + 1;
        let result = s
            .exchange(auth, batch(vec![g], &sequence.to_string()), 200)
            .await;
        assert_eq!(result["acks"][0]["status"], expected, "{result}");
        result
    }
    let a = s.session("lifecycle@example.com", true).await;
    let b = s.session("lifecycle@example.com", false).await;
    let auth = a["api_key"].as_str().unwrap();
    let peer = b["api_key"].as_str().unwrap();
    let first = mutate(
        &s,
        auth,
        group("work", "/work", "favorite", json!(true)),
        "accepted",
    )
    .await;
    let read = mutate(
        &s,
        auth,
        group(
            "chapter",
            "/chapter",
            "read_state",
            json!({"read":true,"generation":"1"}),
        ),
        "accepted",
    )
    .await;
    let mut unread = group(
        "chapter",
        "/chapter",
        "read_state",
        json!({"read":false,"generation":"1"}),
    );
    unread["changes"][0]["device_seq"] = json!("2");
    unread["changes"][0]["base_revision"] = read["acks"][0]["revision"].clone();
    let reset = mutate(&s, auth, unread, "accepted").await;
    let mut stale_read = group(
        "chapter",
        "/chapter",
        "read_state",
        json!({"read":true,"generation":"1"}),
    );
    stale_read["changes"][0]["base_revision"] = reset["acks"][0]["revision"].clone();
    assert_eq!(
        mutate(&s, peer, stale_read, "conflict").await["acks"][0]["reason"],
        "stale_read_generation"
    );
    let mut deletion = group("work", "/work", "lifecycle", Value::Null);
    deletion["changes"][0]["operation"] = json!("delete");
    deletion["changes"][0]["base_revision"] = first["states"][0]["lifecycle_revision"].clone();
    let deleted = mutate(&s, auth, deletion, "accepted").await;
    mutate(
        &s,
        peer,
        group("work", "/work", "favorite", json!(false)),
        "stale_deleted",
    )
    .await;
    mutate(
        &s,
        peer,
        group("chapter", "/chapter", "bookmark", json!(true)),
        "stale_deleted",
    )
    .await;
    let mut readd = group("work", "/work", "lifecycle", Value::Null);
    readd["changes"][0]["operation"] = json!("readd");
    readd["changes"][0]["device_seq"] = json!("2");
    readd["changes"][0]["base_revision"] = deleted["acks"][0]["revision"].clone();
    assert_eq!(
        mutate(&s, auth, readd, "accepted").await["states"][0]["generation"],
        "2"
    );
    mutate(
        &s,
        peer,
        group("work", "/work", "favorite", json!(true)),
        "stale_deleted",
    )
    .await;
    s.close().await;
}

#[tokio::test]
async fn title_settings_round_trip_from_v0_4_10() {
    let Some(s) = TestServer::new().await else {
        return;
    };
    let a = s.session("titles@example.com", true).await;
    let b = s.session("titles@example.com", false).await;
    let info = s
        .call("GET", "/api/live/v3/info", "", Value::Null, 200)
        .await;
    assert!(
        info["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("title_reader_settings"))
    );
    let field = format!(
        "preference.title_upscale.{}",
        hex::encode(mangayomi_livesync::protocol::digest("source\n/work/1"))
    );
    for (session, value) in [(&a, json!("remote")), (&b, Value::Null)] {
        let auth = session["api_key"].as_str().unwrap();
        let g = group(
            "settings",
            "glitch",
            &field,
            json!({"value":{"source_key":"source","url":"/work/1","value":value}}),
        );
        assert_eq!(
            s.exchange(auth, batch(vec![g], "1"), 200).await["acks"][0]["status"],
            "accepted"
        );
        assert_eq!(
            s.snapshot(auth).await["items"][0]["fields"][&field]["value"]["value"]["value"],
            value
        );
    }
    s.close().await;
}

#[tokio::test]
#[ignore = "release-mode PostgreSQL performance measurement"]
async fn measured_sync_workload() {
    let s = TestServer::new()
        .await
        .expect("TEST_DATABASE_URL is required");
    sqlx::query("CREATE EXTENSION IF NOT EXISTS pg_stat_statements SCHEMA public")
        .execute(&s.admin)
        .await
        .unwrap();
    let a = s.session("performance@example.com", true).await;
    let auth = a["api_key"].as_str().unwrap();
    let groups = (0..1000)
        .map(|i| group("work", &format!("/work/{i}"), "favorite", json!(true)))
        .collect();
    let started = std::time::Instant::now();
    let initial = s.exchange(auth, batch(groups, "1"), 200).await;
    assert!(
        initial["acks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|a| a["status"] == "accepted")
    );
    println!(
        "bulk_1000_ms={:.3}",
        started.elapsed().as_secs_f64() * 1000.
    );
    let body = json!({"cursor":initial["next_cursor"]});
    for _ in 0..20 {
        s.exchange(auth, body.clone(), 200).await;
    }
    sqlx::query("SELECT public.pg_stat_statements_reset()")
        .execute(&s.admin)
        .await
        .unwrap();
    let mut samples = Vec::new();
    for _ in 0..200 {
        let start = std::time::Instant::now();
        let result = s.exchange(auth, body.clone(), 200).await;
        assert_eq!(result["changes"], json!([]));
        assert_eq!(result["next_cursor"], initial["next_cursor"]);
        samples.push(start.elapsed().as_secs_f64() * 1000.);
    }
    samples.sort_by(f64::total_cmp);
    let calls: i64 = sqlx::query_scalar("SELECT sum(calls)::bigint FROM public.pg_stat_statements WHERE dbid=(SELECT oid FROM pg_database WHERE datname=current_database()) AND query NOT LIKE '%pg_stat_statements%'").fetch_one(&s.admin).await.unwrap();
    println!(
        "idle_200 p50_ms={:.3} p95_ms={:.3} sql_calls={} calls_per_poll={:.1}",
        samples[99],
        samples[189],
        calls,
        calls as f64 / 200.
    );
    let other = s.session("replacement-performance@example.com", true).await;
    let key = other["api_key"].as_str().unwrap();
    let id = token();
    s.replace(key, json!({"id":id,"action":"begin"}), 200).await;
    for part in 0..20 {
        let groups: Vec<_> = (0..1000)
            .map(|i| {
                group(
                    "work",
                    &format!("/replacement/{}", part * 1000 + i),
                    "favorite",
                    json!(true),
                )
            })
            .collect();
        s.replace(
            key,
            json!({"id":id,"action":"upload","part":part,"batch":{"groups":groups}}),
            200,
        )
        .await;
    }
    let started = std::time::Instant::now();
    let commit = s.replace(key, json!({"id":id,"action":"commit","count":20}), 200);
    let probes = async {
        let mut samples = Vec::new();
        for _ in 0..200 {
            let start = std::time::Instant::now();
            s.exchange(auth, body.clone(), 200).await;
            samples.push(start.elapsed().as_secs_f64() * 1000.);
        }
        samples.sort_by(f64::total_cmp);
        samples
    };
    let (_, samples) = tokio::join!(commit, probes);
    println!(
        "replacement_20000_with_200_polls wall_ms={:.3} poll_p50_ms={:.3} poll_p95_ms={:.3}",
        started.elapsed().as_secs_f64() * 1000.,
        samples[99],
        samples[189]
    );
    s.close().await;
}

#[tokio::test]
async fn idle_poll_acknowledges_cursor_without_rewriting_state() {
    let Some(s) = TestServer::new().await else {
        return;
    };
    let a = s.session("idle@example.com", true).await;
    let auth = a["api_key"].as_str().unwrap();
    let initial = s.exchange(auth, json!({}), 200).await;
    assert_eq!(initial["changes"], json!([]));
    let written = s
        .exchange(
            auth,
            batch(vec![group("work", "/work", "favorite", json!(true))], "1"),
            200,
        )
        .await;
    let cursor = json!({"cursor":written["next_cursor"]});
    let state: Value = sqlx::query_scalar("SELECT state FROM sync_entities WHERE account_id=$1")
        .bind(a["account_id"].as_str().unwrap())
        .fetch_one(&s.db)
        .await
        .unwrap();
    sqlx::query("UPDATE devices SET sync_ack=0,sync_epoch=NULL WHERE id=$1")
        .bind(a["device_id"].as_str().unwrap())
        .execute(&s.db)
        .await
        .unwrap();
    for _ in 0..2 {
        let response = s.exchange(auth, cursor.clone(), 200).await;
        assert_eq!(response["acks"], json!([]));
        assert_eq!(response["states"], json!([]));
        assert_eq!(response["changes"], json!([]));
        assert_eq!(response["has_more"], false);
        assert_eq!(response["next_cursor"], written["next_cursor"]);
    }
    let ack: bool = sqlx::query_scalar("SELECT d.sync_epoch=c.epoch AND d.sync_ack=c.revision FROM devices d JOIN sync_accounts c USING(account_id) WHERE d.id=$1").bind(a["device_id"].as_str().unwrap()).fetch_one(&s.db).await.unwrap();
    assert!(ack);
    let after: Value = sqlx::query_scalar("SELECT state FROM sync_entities WHERE account_id=$1")
        .bind(a["account_id"].as_str().unwrap())
        .fetch_one(&s.db)
        .await
        .unwrap();
    assert_eq!(state, after);
    sqlx::query("UPDATE sync_accounts SET floor=revision WHERE account_id=$1")
        .bind(a["account_id"].as_str().unwrap())
        .execute(&s.db)
        .await
        .unwrap();
    s.exchange(auth, json!({"cursor":initial["next_cursor"]}), 410)
        .await;
    let stale = json!({"cursor":written["next_cursor"],"library_epoch":"wrong"}).to_string();
    let bearer = format!("Bearer {auth}");
    let (headers, body) = s
        .raw(
            "POST",
            "/api/live/v3/pull",
            &[("authorization", &bearer)],
            stale.clone().into_bytes(),
            409,
        )
        .await;
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["error"],
        "library_replaced"
    );
    assert!(!headers.contains_key("retry-after"));
    let (headers, _) = s
        .raw(
            "POST",
            "/api/live/v3/pull",
            &[("authorization", &bearer)],
            stale.into_bytes(),
            409,
        )
        .await;
    assert_eq!(headers["retry-after"], "30");
    s.close().await;
}

fn v3_group(mut g: Value) -> Value {
    for change in g["changes"].as_array_mut().unwrap() {
        change.as_object_mut().unwrap().remove("device_seq");
    }
    g
}

#[tokio::test]
async fn v3_media_conflict_blocks_related_changes_without_state_side_effects() {
    let Some(s) = TestServer::new().await else {
        return;
    };
    for (first, other) in [("manga", "anime"), ("anime", "manga")] {
        let session = s.session(&format!("media-{first}@example.com"), true).await;
        let auth = session["api_key"].as_str().unwrap();
        let account = session["account_id"].as_str().unwrap();
        let start = s.bootstrap_v3(auth).await;
        let work = |value| v3_group(group("work", "/work", "metadata", value));
        let initial = s
            .push_v3(
                auth,
                batch(vec![work(json!({"item_type":first,"name":"first"}))], "1"),
                &start,
                200,
            )
            .await;
        let before = s.bootstrap_v3(auth).await;
        let mut events = s.live.subscribe(account);
        let mut changed = work(json!({"item_type":other,"name":"other"}));
        changed["changes"][0]["base_revision"] = initial["acks"][0]["revision"].clone();
        let chapter = v3_group(group(
            "chapter",
            "/new-before-pull",
            "metadata",
            json!({"name":"foreign chapter"}),
        ));
        let request = batch(
            vec![
                chapter.clone(),
                changed,
                v3_group(group("work", "/work", "favorite", json!(true))),
            ],
            "2",
        );
        let ack = s.push_v3(auth, request.clone(), &before, 200).await;
        assert!(
            ack["acks"]
                .as_array()
                .unwrap()
                .iter()
                .all(|a| a["status"] == "conflict" && a["reason"] == "media_mismatch")
        );
        assert_eq!(s.push_v3(auth, request, &before, 200).await, ack);
        let after = s.bootstrap_v3(auth).await;
        for key in ["items", "cursor", "library_epoch"] {
            assert_eq!(before[key], after[key]);
        }
        assert!(matches!(
            events.receiver.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
        ));
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM sync_entities WHERE account_id=$1")
                .bind(account)
                .fetch_one(&s.db)
                .await
                .unwrap();
        assert_eq!(count, 1);
        let mut normal = work(json!({"item_type":first,"name":"normal legacy edit"}));
        normal["changes"][0]["base_revision"] = initial["acks"][0]["revision"].clone();
        let request = batch(vec![normal], "3");
        let normal = s.push_v3(auth, request.clone(), &after, 200).await;
        assert_eq!(normal["acks"][0]["status"], "accepted");
        assert_eq!(s.push_v3(auth, request, &after, 200).await, normal);
        let bare = s
            .push_v3(auth, batch(vec![chapter], "4"), &after, 200)
            .await;
        assert_eq!(bare["acks"][0]["status"], "accepted");
        let mut revision = normal["acks"][0]["revision"].clone();
        let mut seq = 5;
        for media in [None, Some("unknown"), Some("")] {
            let mut value = json!({"name":"legacy updated name"});
            if let Some(media) = media {
                value["item_type"] = json!(media);
            }
            let mut unknown = work(value);
            unknown["changes"][0]["base_revision"] = revision;
            let request = batch(vec![unknown], &seq.to_string());
            let result = s.push_v3(auth, request.clone(), &after, 200).await;
            assert_eq!(s.push_v3(auth, request, &after, 200).await, result);
            assert_eq!(result["acks"][0]["status"], "accepted");
            assert_eq!(
                result["states"][0]["fields"]["metadata"]["value"]["name"],
                "legacy updated name"
            );
            assert_eq!(
                result["states"][0]["fields"]["metadata"]["value"]["item_type"],
                first
            );
            revision = result["acks"][0]["revision"].clone();
            seq += 1;
            let mut opposite = work(json!({"item_type":other}));
            opposite["changes"][0]["base_revision"] = revision.clone();
            let denied = s
                .push_v3(auth, batch(vec![opposite], &seq.to_string()), &after, 200)
                .await;
            assert_eq!(denied["acks"][0]["reason"], "media_mismatch");
            seq += 1;
        }
        let mut delete = v3_group(group("work", "/work", "lifecycle", Value::Null));
        delete["changes"][0]["operation"] = json!("delete");
        delete["changes"][0]["base_revision"] = initial["states"][0]["lifecycle_revision"].clone();
        let deleted = s
            .push_v3(
                auth,
                batch(vec![delete.clone()], &seq.to_string()),
                &after,
                200,
            )
            .await;
        assert_eq!(deleted["acks"][0]["status"], "accepted");
        seq += 1;
        delete["changes"][0]["id"] = json!(token());
        delete["changes"][0]["operation"] = json!("readd");
        delete["changes"][0]["base_revision"] = deleted["acks"][0]["revision"].clone();
        let readded = s
            .push_v3(auth, batch(vec![delete], &seq.to_string()), &after, 200)
            .await;
        assert_eq!(readded["states"][0]["generation"], "2");
        seq += 1;
        let mut opposite = work(json!({"item_type":other}));
        opposite["generation"] = json!("2");
        let result = s
            .push_v3(auth, batch(vec![opposite], &seq.to_string()), &after, 200)
            .await;
        assert_eq!(result["acks"][0]["status"], "accepted");
        assert_eq!(
            result["states"][0]["fields"]["metadata"]["value"]["item_type"],
            other
        );
        seq += 1;
        let ambiguous = batch(
            vec![
                v3_group(group(
                    "work",
                    "/fresh-mixed",
                    "metadata",
                    json!({"item_type":first}),
                )),
                v3_group(group(
                    "work",
                    "/fresh-mixed",
                    "metadata",
                    json!({"item_type":other}),
                )),
            ],
            &seq.to_string(),
        );
        let rejected = s.push_v3(auth, ambiguous, &after, 200).await;
        assert!(
            rejected["acks"]
                .as_array()
                .unwrap()
                .iter()
                .all(|a| a["reason"] == "media_mismatch")
        );
        assert!(
            !s.bootstrap_v3(auth).await["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["entity"]["url"] == "/fresh-mixed")
        );
    }
    s.close().await;
}

async fn assert_summary_matches_recount(s: &TestServer, account: &str) -> (i64, i64, i64) {
    let incremental: (i64, i64, i64) = sqlx::query_as(
        "SELECT library_works,synced_chapters,read_chapters FROM sync_accounts WHERE account_id=$1",
    )
    .bind(account)
    .fetch_one(&s.db)
    .await
    .unwrap();
    let recount: (i64, i64, i64) = sqlx::query_as(
        r#"SELECT
            count(*) FILTER (WHERE state#>>'{entity,kind}'='work' AND state#>>'{fields,favorite,value}'='true')::bigint,
            count(*) FILTER (WHERE state#>>'{entity,kind}'='chapter')::bigint,
            count(*) FILTER (WHERE state#>>'{entity,kind}'='chapter' AND state#>>'{fields,read_state,value,read}'='true')::bigint
          FROM sync_entities WHERE account_id=$1 AND state->>'deleted'='false'"#,
    ).bind(account).fetch_one(&s.db).await.unwrap();
    assert_eq!(
        incremental, recount,
        "summary counters drifted from recount for {account}"
    );
    incremental
}

#[tokio::test]
async fn summary_counters_match_recount_across_every_write_path() {
    let Some(s) = TestServer::new().await else {
        return;
    };
    let a = s.session("summary-counts@example.com", true).await;
    let auth = a["api_key"].as_str().unwrap();
    let account = a["account_id"].as_str().unwrap().to_owned();

    let read = json!({"read":true,"generation":"1"});
    let unread = json!({"read":false,"generation":"1"});
    s.exchange(
        auth,
        batch(
            vec![
                group("work", "/work", "favorite", json!(true)),
                group("chapter", "/c1", "read_state", read.clone()),
                group("chapter", "/c2", "read_state", read.clone()),
                group("chapter", "/c3", "read_state", unread.clone()),
            ],
            "1",
        ),
        200,
    )
    .await;
    assert_eq!(
        assert_summary_matches_recount(&s, &account).await,
        (1, 3, 2)
    );
    let visible = s
        .call("GET", "/api/live/v3/summary", auth, Value::Null, 200)
        .await;
    assert_eq!(
        (
            visible["library_works"].as_i64().unwrap(),
            visible["synced_chapters"].as_i64().unwrap(),
            visible["read_chapters"].as_i64().unwrap(),
        ),
        (1, 3, 2)
    );

    let favorite_rev: String = sqlx::query_scalar(
        "SELECT state#>>'{fields,favorite,revision}' FROM sync_entities WHERE account_id=$1 AND state#>>'{entity,url}'=$2 AND state#>>'{entity,kind}'='work'",
    )
    .bind(&account)
    .bind("/work")
    .fetch_one(&s.db)
    .await
    .unwrap();
    let mut unfav = group("work", "/work", "favorite", json!(false));
    unfav["changes"][0]["base_revision"] = json!(favorite_rev);
    s.exchange(auth, batch(vec![unfav], "2"), 200).await;
    assert_eq!(
        assert_summary_matches_recount(&s, &account).await,
        (0, 3, 2)
    );
    let favorite_rev: String = sqlx::query_scalar(
        "SELECT state#>>'{fields,favorite,revision}' FROM sync_entities WHERE account_id=$1 AND state#>>'{entity,url}'=$2 AND state#>>'{entity,kind}'='work'",
    )
    .bind(&account)
    .bind("/work")
    .fetch_one(&s.db)
    .await
    .unwrap();
    let mut refav = group("work", "/work", "favorite", json!(true));
    refav["changes"][0]["base_revision"] = json!(favorite_rev);
    s.exchange(auth, batch(vec![refav], "3"), 200).await;
    assert_eq!(
        assert_summary_matches_recount(&s, &account).await,
        (1, 3, 2)
    );

    s.call(
        "DELETE",
        "/api/live/v3/works",
        auth,
        json!({"library_epoch":"","source_key":"source","url":"/work"}),
        200,
    )
    .await;
    assert_eq!(
        assert_summary_matches_recount(&s, &account).await,
        (0, 0, 0)
    );

    let id = token();
    s.replace(auth, json!({"id":id,"action":"begin"}), 200)
        .await;
    s.replace(
        auth,
        json!({"id":id,"action":"upload","part":0,"batch":{"groups":[
            group("work","/work","favorite",json!(true)),
            group("chapter","/replaced-c","read_state",read.clone()),
        ]}}),
        200,
    )
    .await;
    s.replace(auth, json!({"id":id,"action":"commit","count":1}), 200)
        .await;
    assert_eq!(
        assert_summary_matches_recount(&s, &account).await,
        (1, 1, 1)
    );

    let fresh = s.bootstrap_v3(auth).await;
    let state: Value = sqlx::query_scalar(
        "SELECT state FROM sync_entities WHERE account_id=$1 AND state#>>'{entity,url}'=$2 AND state#>>'{entity,kind}'='work'",
    )
    .bind(&account)
    .bind("/work")
    .fetch_one(&s.db)
    .await
    .unwrap();
    let mut deletion = v3_group(group("work", "/work", "lifecycle", Value::Null));
    deletion["changes"][0]["operation"] = json!("delete");
    deletion["changes"][0]["base_revision"] = state["lifecycle_revision"].clone();
    s.push_v3(auth, batch(vec![deletion], "4"), &fresh, 200)
        .await;
    assert_eq!(
        assert_summary_matches_recount(&s, &account).await,
        (0, 1, 1)
    );

    s.call(
        "DELETE",
        "/api/live/v3/account",
        auth,
        json!({"password":"a sufficiently long password"}),
        200,
    )
    .await;
    let remaining: i64 =
        sqlx::query_scalar("SELECT count(*) FROM sync_accounts WHERE account_id=$1")
            .bind(&account)
            .fetch_one(&s.db)
            .await
            .unwrap();
    assert_eq!(remaining, 0);
    let entities: i64 =
        sqlx::query_scalar("SELECT count(*) FROM sync_entities WHERE account_id=$1")
            .bind(&account)
            .fetch_one(&s.db)
            .await
            .unwrap();
    assert_eq!(entities, 0);

    s.close().await;
}
impl TestServer {
    async fn bootstrap_v3(&self, auth: &str) -> Value {
        self.call("POST", "/api/live/v3/snapshot", auth, json!({}), 200)
            .await
    }
    async fn push_v3(
        &self,
        auth: &str,
        mut request: Value,
        bootstrap: &Value,
        status: u16,
    ) -> Value {
        request["cursor"] = bootstrap["cursor"].clone();
        request["library_epoch"] = bootstrap["library_epoch"].clone();
        self.call("POST", "/api/live/v3/push", auth, request, status)
            .await
    }
}
#[tokio::test]
async fn v3_latest_state_receipts_and_legacy_cutover() {
    let Some(mut s) = TestServer::new().await else {
        return;
    };
    let a = s.session("v3@example.com", true).await;
    let auth = a["api_key"].as_str().unwrap();
    let start = s.bootstrap_v3(auth).await;
    let request = batch(
        vec![v3_group(group("work", "/work", "favorite", json!(true)))],
        "1",
    );
    let ack = s.push_v3(auth, request.clone(), &start, 200).await;
    assert_eq!(ack["states"].as_array().unwrap().len(), 1);
    assert!(ack["next_cursor"].as_str().is_some_and(|c| !c.is_empty()));
    let echo = s
        .call(
            "POST",
            "/api/live/v3/pull",
            auth,
            json!({"cursor":ack["next_cursor"]}),
            200,
        )
        .await;
    assert_eq!(echo["changes"], json!([]));
    assert_eq!(echo["next_cursor"], ack["next_cursor"]);
    assert_eq!(s.push_v3(auth, request.clone(), &start, 200).await, ack);
    let before = s
        .call(
            "POST",
            "/api/live/v3/pull",
            auth,
            json!({"cursor":start["cursor"]}),
            200,
        )
        .await;
    assert_eq!(before["changes"][0]["fields"]["favorite"]["value"], true);
    let current = Server::new(s.db.clone(), "https://sync.example".into());
    s.app = current.router();
    s.call("POST", "/api/live/v2/sync", auth, json!({}), 404)
        .await;
    mangayomi_livesync::v3::retire_legacy(&s.db).await.unwrap();
    let mut changed = v3_group(group("work", "/work", "favorite", json!(false)));
    changed["changes"][0]["base_revision"] = ack["acks"][0]["revision"].clone();
    let next = batch(vec![changed], "2");
    let second = s.push_v3(auth, next.clone(), &start, 200).await;
    assert_eq!(second["acks"][0]["status"], "accepted");
    assert!(second.get("next_cursor").is_none());
    s.push_v3(auth, request, &start, 409).await;
    let latest = s
        .call(
            "POST",
            "/api/live/v3/pull",
            auth,
            json!({"cursor":start["cursor"]}),
            200,
        )
        .await;
    assert_eq!(latest["changes"].as_array().unwrap().len(), 1);
    assert_eq!(latest["changes"][0]["fields"]["favorite"]["value"], false);
    let stale = s
        .call("POST", "/api/live/v3/pull", auth, json!({}), 409)
        .await;
    assert_eq!(stale["error"], "snapshot_required");
    for table in [
        "sync_changes",
        "sync_batches_v2",
        "sync_snapshots",
        "sync_device_sequences",
    ] {
        let absent: bool = sqlx::query_scalar("SELECT to_regclass($1) IS NULL")
            .bind(table)
            .fetch_one(&s.db)
            .await
            .unwrap();
        assert!(absent, "{table}");
    }
    let receipt: Vec<u8> = sqlx::query_scalar("SELECT receipt FROM sync_receipts_v3")
        .fetch_one(&s.db)
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&storage::unpack(&receipt, 1 << 20).unwrap()).unwrap(),
        {
            let mut saved = second.clone();
            saved.as_object_mut().unwrap().remove("states");
            saved
        }
    );
    let restarted = Server::new(s.db.clone(), "https://sync.example".into());
    s.app = restarted.router();
    assert_eq!(s.push_v3(auth, next, &start, 200).await, second);
    let other = s.session("other-v3@example.com", true).await;
    s.call(
        "POST",
        "/api/live/v3/pull",
        other["api_key"].as_str().unwrap(),
        json!({"cursor":latest["next_cursor"]}),
        400,
    )
    .await;
    s.close().await;
}

#[tokio::test]
async fn v3_compressed_replacement_and_expired_offline_device() {
    let Some(mut s) = TestServer::new().await else {
        return;
    };
    let server = Server::new(s.db.clone(), "https://sync.example".into());
    s.app = server.router();
    let a = s.session("v3-replace@example.com", true).await;
    let auth = a["api_key"].as_str().unwrap();
    let old = s.bootstrap_v3(auth).await;
    let id = token();
    let path = "/api/live/v3/replace-library";
    s.call("POST", path, auth, json!({"id":id,"action":"begin"}), 200)
        .await;
    let groups = vec![v3_group(group("work", "/work", "favorite", json!(true)))];
    s.call(
        "POST",
        path,
        auth,
        json!({"id":id,"action":"upload","part":0,"batch":{"groups":groups}}),
        200,
    )
    .await;
    let packed: Vec<u8> = sqlx::query_scalar("SELECT payload FROM sync_library_parts_glitch")
        .fetch_one(&s.db)
        .await
        .unwrap();
    assert!(packed.starts_with(&[31, 139]));
    s.call(
        "POST",
        path,
        auth,
        json!({"id":id,"action":"commit","count":1}),
        200,
    )
    .await;
    s.call(
        "POST",
        "/api/live/v3/pull",
        auth,
        json!({"cursor":old["cursor"],"library_epoch":old["library_epoch"]}),
        409,
    )
    .await;
    let snapshot = s.bootstrap_v3(auth).await;
    let mut deletion = v3_group(group("work", "/work", "lifecycle", Value::Null));
    deletion["changes"][0]["operation"] = json!("delete");
    deletion["changes"][0]["base_revision"] = snapshot["items"][0]["lifecycle_revision"].clone();
    s.push_v3(auth, batch(vec![deletion], "1"), &snapshot, 200)
        .await;
    mangayomi_livesync::v3::prune(&s.db, true).await.unwrap();
    assert_eq!(
        s.bootstrap_v3(auth).await["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    sqlx::query("UPDATE devices SET last_seen=now()-interval '8 days'")
        .execute(&s.db)
        .await
        .unwrap();
    mangayomi_livesync::v3::prune(&s.db, true).await.unwrap();
    let tombstones: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM sync_entities WHERE account_id=$1 AND state->>'deleted'='true'",
    )
    .bind(a["account_id"].as_str().unwrap())
    .fetch_one(&s.db)
    .await
    .unwrap();
    assert_eq!(tombstones, 1);
    mangayomi_livesync::v3::prune(&s.db, false).await.unwrap();
    s.call(
        "POST",
        "/api/live/v3/pull",
        auth,
        json!({"cursor":snapshot["cursor"],"library_epoch":snapshot["library_epoch"]}),
        410,
    )
    .await;
    assert_eq!(s.bootstrap_v3(auth).await["items"], json!([]));
    s.close().await;
}

#[tokio::test]
async fn signing_up_never_makes_an_administrator() {
    let Some(s) = TestServer::new().await else {
        return;
    };
    let names = ["early-a", "early-b"];
    let (first, second) = tokio::join!(s.session(names[0], true), s.session(names[1], true));
    for session in [&first, &second] {
        assert_eq!(session["is_admin"], false);
        let key = session["api_key"].as_str().unwrap();
        let account = s
            .call("GET", "/api/live/v3/account", key, Value::Null, 200)
            .await;
        assert_eq!(account["is_admin"], false);
    }
    let mut browser = Browser::default();
    let web = json!({"email":"early-web","password":"a sufficiently long password"});
    browser.call(&s, "register", web.clone(), 202).await;
    assert_eq!(browser.call(&s, "login", web, 200).await["is_admin"], false);
    for name in names {
        admin_get(&s, name, "/api/live/v3/web/admin/accounts", 403).await;
    }
    s.close().await;
}

#[tokio::test]
async fn only_the_server_command_makes_one_administrator() {
    let Some(s) = TestServer::new().await else {
        return;
    };
    let list = "/api/live/v3/web/admin/accounts";
    let taken = json!({"email":"operator","password":"someone else's password"});
    s.call("POST", "/api/live/v3/register", "", taken, 202)
        .await;
    s.call(
        "POST",
        "/api/live/v3/register",
        "",
        json!({"email":"operator","password":"a sufficiently long password"}),
        202,
    )
    .await;
    let refused = Err("username or password is incorrect".to_string());
    assert_eq!(s.grant("operator").await, refused);
    assert_eq!(s.grant("nobody").await, refused);
    assert_eq!(s.grant("!").await, refused);
    let first = s.session("first", true).await;
    s.session("second", true).await;
    let (a, b) = tokio::join!(s.grant("first"), s.grant("second"));
    assert!(a.is_ok() != b.is_ok(), "{a:?} {b:?}");
    let (winner, loser) = if a.is_ok() {
        ("first", "second")
    } else {
        ("second", "first")
    };
    admin_get(&s, winner, list, 200).await;
    admin_get(&s, loser, list, 403).await;
    assert_eq!(
        s.grant(loser).await,
        Err("an administrator already exists".into())
    );
    let key = first["api_key"].as_str().unwrap();
    let account = s
        .call("GET", "/api/live/v3/account", key, Value::Null, 200)
        .await;
    assert_eq!(account["is_admin"], winner == "first");
    sqlx::raw_sql(include_str!("../schema.sql"))
        .execute(&s.db)
        .await
        .unwrap();
    admin_get(&s, winner, list, 200).await;
    s.close().await;
}

#[tokio::test]
async fn password_change_keeps_sessions_and_the_page_says_so() {
    let Some(s) = TestServer::new().await else {
        return;
    };
    let device = s.session("keeper", true).await;
    let mut browser = Browser::default();
    let old = "a sufficiently long password";
    browser
        .call(&s, "login", json!({"email":"keeper","password":old}), 200)
        .await;
    browser
        .call(
            &s,
            "password",
            json!({"password":old,"new_password":"another long password"}),
            200,
        )
        .await;
    let cookie = browser
        .cookies
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("; ");
    let web = [("cookie", cookie.as_str()), ("x-live-sync-web", "1")];
    s.raw("GET", "/api/live/v3/web/account", &web, vec![], 200)
        .await;
    let key = device["api_key"].as_str().unwrap();
    s.call("GET", "/api/live/v3/account", key, Value::Null, 200)
        .await;
    for page in ["/", "/account.js"] {
        let (_, body) = s
            .raw("GET", page, &[("host", "sync.example")], vec![], 200)
            .await;
        let body = String::from_utf8(body).unwrap();
        assert!(!body.contains("모든 기기에서 로그아웃"), "{page}");
    }
    s.close().await;
}

#[tokio::test]
async fn admin_statistics_name_no_series_and_need_an_admin() {
    let Some(s) = TestServer::new().await else {
        return;
    };
    let a = s.session("insights-admin@example.com", true).await;
    s.grant("insights-admin@example.com").await.unwrap();
    let b = s.session("insights-member@example.com", true).await;
    for session in [&a, &b] {
        let mut history = group(
            "work",
            "/popular",
            "history",
            json!({"chapter_url":"/chapter","at":"2026-11-12T00:00:00Z"}),
        );
        history["changes"][0]["device_seq"] = json!("2");
        s.exchange(
            session["api_key"].as_str().unwrap(),
            batch(
                vec![group("work", "/popular", "favorite", json!(true)), history],
                "1",
            ),
            200,
        )
        .await;
    }
    s.exchange(
        a["api_key"].as_str().unwrap(),
        batch(vec![group("work", "/other", "favorite", json!(true))], "2"),
        200,
    )
    .await;
    let mut browser = Browser::default();
    browser
        .call(
            &s,
            "login",
            json!({"email":"insights-admin@example.com","password":"a sufficiently long password"}),
            200,
        )
        .await;
    let cookies = browser
        .cookies
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("; ");
    let path = "/api/live/v3/web/admin/insights";
    let (_, raw) = s
        .raw(
            "GET",
            path,
            &[("cookie", &cookies), ("x-live-sync-web", "1")],
            vec![],
            200,
        )
        .await;
    let data: Value = serde_json::from_slice(&raw).unwrap();
    let keys = |v: &Value| v.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    assert_eq!(keys(&data), ["generated_at", "summary"]);
    assert_eq!(
        keys(&data["summary"]),
        ["read_chapters", "traffic_today", "traffic_week"]
    );
    let today = data["summary"]["traffic_today"].as_i64().unwrap();
    assert!(today > 0);
    assert_eq!(data["summary"]["traffic_week"], today);
    for (age, sent) in [(3, 3000), (7, 50000)] {
        sqlx::query("INSERT INTO traffic_hourly(account_id,hour,device_id,kind,received,sent,requests) VALUES('anyone',(((now() AT TIME ZONE 'utc')::date-$1)+time '12:00') AT TIME ZONE 'utc','d','push',0,$2,1)")
            .bind(age).bind(sent as i64).execute(&s.db).await.unwrap();
    }
    let web = [("cookie", cookies.as_str()), ("x-live-sync-web", "1")];
    let (_, again) = s.raw("GET", path, &web, vec![], 200).await;
    let again: Value = serde_json::from_slice(&again).unwrap();
    assert_eq!(again["generated_at"], data["generated_at"]);
    let later = again["summary"]["traffic_today"].as_i64().unwrap();
    assert!(later > today);
    assert_eq!(again["summary"]["traffic_week"], later + 3000);
    s.raw("GET", &format!("{path}?offset=x"), &web, vec![], 400)
        .await;
    for gone in ["statistics", "readers?source_key=b&url=/popular"] {
        let gone = format!("/api/live/v3/web/admin/{gone}");
        s.raw("GET", &gone, &web, vec![], 404).await;
    }
    let (_, accounts) = s
        .raw("GET", "/api/live/v3/web/admin/accounts", &web, vec![], 200)
        .await;
    let accounts = String::from_utf8(accounts).unwrap();
    assert!(accounts.contains("read_chapters") && !accounts.contains("library_works"));
    for page in ["/", "/account.js", "/account.css"] {
        let (_, body) = s
            .raw("GET", page, &[("host", "sync.example")], vec![], 200)
            .await;
        let body = String::from_utf8(body).unwrap();
        for gone in [
            "시리즈",
            "작품",
            "보관함",
            "library_works",
            "work-list",
            "insights-grid",
        ] {
            assert!(!body.contains(gone), "{gone} in {page}");
        }
    }
    let text = String::from_utf8(raw).unwrap();
    for private in [
        "/popular",
        "@example.com",
        "account_id",
        a["account_id"].as_str().unwrap(),
        b["account_id"].as_str().unwrap(),
    ] {
        assert!(!text.contains(private));
    }
    let mut member = Browser::default();
    member.call(&s,"login",json!({"email":"insights-member@example.com","password":"a sufficiently long password"}),200).await;
    let cookies = member
        .cookies
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("; ");
    s.raw(
        "GET",
        path,
        &[("cookie", &cookies), ("x-live-sync-web", "1")],
        vec![],
        403,
    )
    .await;
    s.raw("GET", path, &[("x-live-sync-web", "1")], vec![], 401)
        .await;
    s.close().await;
}

#[tokio::test]
async fn v3_snapshot_catchup_and_retry_boundaries() {
    let Some(mut s) = TestServer::new().await else {
        return;
    };
    let server = Server::new(s.db.clone(), "https://sync.example".into());
    s.app = server.router();
    let a = s.session("v3-pages@example.com", true).await;
    let auth = a["api_key"].as_str().unwrap();
    let start = s.bootstrap_v3(auth).await;
    let groups: Vec<_> = (0..1000)
        .map(|i| {
            v3_group(group(
                "work",
                &format!("/page/{i}"),
                "favorite",
                json!(true),
            ))
        })
        .collect();
    s.push_v3(auth, batch(groups, "1"), &start, 200).await;
    s.push_v3(
        auth,
        batch(
            vec![v3_group(group("work", "/extra", "favorite", json!(true)))],
            "2",
        ),
        &start,
        200,
    )
    .await;
    let first = s.bootstrap_v3(auth).await;
    assert_eq!(first["items"].as_array().unwrap().len(), 1000);
    assert_eq!(first["cursor"], "");
    assert_ne!(first["next_page"], "");
    let item = &first["items"][0];
    let mut deletion = v3_group(group(
        "work",
        item["entity"]["url"].as_str().unwrap(),
        "lifecycle",
        Value::Null,
    ));
    deletion["changes"][0]["operation"] = json!("delete");
    deletion["changes"][0]["base_revision"] = item["lifecycle_revision"].clone();
    let request = batch(
        vec![
            deletion,
            v3_group(group("work", "/during-snapshot", "favorite", json!(true))),
        ],
        "3",
    );
    let accepted = s.push_v3(auth, request.clone(), &start, 200).await;
    let mut merged = std::collections::BTreeMap::new();
    for item in first["items"].as_array().unwrap() {
        merged.insert(item["id"].as_str().unwrap().to_owned(), item.clone());
    }
    let final_page = s
        .call(
            "POST",
            "/api/live/v3/snapshot",
            auth,
            json!({"page":first["next_page"]}),
            200,
        )
        .await;
    for item in final_page["items"].as_array().unwrap() {
        merged.insert(item["id"].as_str().unwrap().to_owned(), item.clone());
    }
    let pull = s
        .call(
            "POST",
            "/api/live/v3/pull",
            auth,
            json!({"cursor":final_page["cursor"]}),
            200,
        )
        .await;
    assert_eq!(pull["has_more"], false);
    for item in pull["changes"].as_array().unwrap() {
        merged.insert(item["id"].as_str().unwrap().to_owned(), item.clone());
    }
    let expected: Vec<Value> = sqlx::query_scalar("SELECT state FROM sync_entities ORDER BY id")
        .fetch_all(&s.db)
        .await
        .unwrap();
    assert_eq!(merged.len(), expected.len());
    for state in expected {
        assert_eq!(merged.get(state["id"].as_str().unwrap()), Some(&state));
    }
    let mut bad = request.clone();
    bad["id"] = json!(token());
    s.push_v3(auth, bad, &start, 409).await;
    let duplicate = v3_group(group("work", "/duplicate", "favorite", json!(true)));
    s.push_v3(
        auth,
        batch(vec![duplicate.clone(), duplicate], "4"),
        &start,
        400,
    )
    .await;
    let v2 = s
        .call("POST", "/api/live/v2/snapshot", auth, json!({}), 404)
        .await;
    assert_eq!(v2["error"], "not_found");
    sqlx::query("UPDATE sync_accounts SET floor=revision")
        .execute(&s.db)
        .await
        .unwrap();
    assert_eq!(
        s.push_v3(auth, request, &start, 200).await["acks"],
        accepted["acks"]
    );
    s.call(
        "POST",
        "/api/live/v3/snapshot",
        auth,
        json!({"page":first["next_page"]}),
        410,
    )
    .await;
    s.call(
        "POST",
        "/api/live/v3/snapshot",
        auth,
        json!({"page":"tampered"}),
        400,
    )
    .await;
    let absent: bool = sqlx::query_scalar("SELECT to_regclass('sync_snapshots') IS NULL")
        .fetch_one(&s.db)
        .await
        .unwrap();
    assert!(absent);
    s.close().await;
}

#[tokio::test]
async fn v3_large_state_response_rolls_back_and_replay_requests_snapshot() {
    let Some(s) = TestServer::new().await else {
        return;
    };
    let a = s.session("v3-large@example.com", true).await;
    let auth = a["api_key"].as_str().unwrap();
    let start = s.bootstrap_v3(auth).await;
    let groups: Vec<_> = (0..600)
        .map(|i| {
            v3_group(group(
                "work",
                &format!("/large/{i}"),
                "favorite",
                json!(true),
            ))
        })
        .collect();
    let original = batch(groups.clone(), "1");
    let ack = s.push_v3(auth, original.clone(), &start, 200).await;
    sqlx::query("UPDATE sync_entities SET state=jsonb_set(state,'{fields,metadata}',jsonb_build_object('revision','1','value',jsonb_build_object('description',repeat('x',32768))))").execute(&s.db).await.unwrap();
    let retry = s.push_v3(auth, original, &start, 200).await;
    assert_eq!(retry["acks"], ack["acks"]);
    assert_eq!(retry["states"], json!([]));
    assert_eq!(retry["resnapshot"], true);
    let rejected = s.push_v3(auth, batch(groups, "2"), &start, 413).await;
    assert_eq!(rejected["error"], "batch_too_large");
    let sequence: i64 = sqlx::query_scalar("SELECT sequence FROM sync_receipts_v3")
        .fetch_one(&s.db)
        .await
        .unwrap();
    assert_eq!(sequence, 1);
    let snapshot = s.bootstrap_v3(auth).await;
    assert!(!snapshot["items"].as_array().unwrap().is_empty());
    assert_ne!(snapshot["next_page"], "");
    assert!(serde_json::to_vec(&snapshot).unwrap().len() < 3 << 20);
    s.close().await;
}

#[tokio::test]
async fn client_settings_preserve_unknown_fields_and_account_isolation() {
    let Some(s) = TestServer::new().await else {
        return;
    };
    let a = s.session("client-settings@example.com", true).await;
    let b = s.session("client-settings@example.com", false).await;
    let other = s.session("other-client-settings@example.com", true).await;
    let auth = a["api_key"].as_str().unwrap();
    let start = s.bootstrap_v3(auth).await;
    let info = s.call("GET", "/api/live/v3/info", "", json!({}), 200).await;
    assert!(
        info["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("client_settings"))
    );
    let mut future = v3_group(group(
        "settings",
        "glitch",
        "preference.client.future_setting",
        json!({"value": {"mode": "future"}}),
    ));
    future["entity"]["source_key"] = json!("");
    let ack = s.push_v3(auth, batch(vec![future], "1"), &start, 200).await;
    assert_eq!(ack["acks"][0]["status"], "accepted");
    let mut known = v3_group(group(
        "settings",
        "glitch",
        "preference.hide_recommendations_and_related",
        json!({"value": true}),
    ));
    known["entity"]["source_key"] = json!("");
    let ack = s.push_v3(auth, batch(vec![known], "2"), &start, 200).await;
    let twice = s
        .push_v3(
            auth,
            batch(
                vec![
                    v3_group(group("work", "/twice", "favorite", json!(true))),
                    v3_group(group("work", "/twice", "favorite", json!(false))),
                ],
                "3",
            ),
            &start,
            200,
        )
        .await;
    assert_eq!(twice["acks"].as_array().unwrap().len(), 2);
    assert_eq!(ack["acks"][0]["status"], "accepted");
    let snapshot = s.bootstrap_v3(b["api_key"].as_str().unwrap()).await;
    let settings = snapshot["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["entity"]["kind"] == "settings")
        .unwrap();
    assert_eq!(
        settings["fields"]["preference.client.future_setting"]["value"],
        json!({"value": {"mode": "future"}})
    );
    assert_eq!(
        settings["fields"]["preference.hide_recommendations_and_related"]["value"],
        json!({"value": true})
    );
    assert!(
        s.bootstrap_v3(other["api_key"].as_str().unwrap()).await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    s.close().await;
}

#[tokio::test]
async fn v3_one_entity_may_exceed_the_batch_limit_an_old_app_cannot_split() {
    let Some(s) = TestServer::new().await else {
        return;
    };
    let session = s.session("oversize@example.com", true).await;
    let auth = session["api_key"].as_str().unwrap();
    let changes = |count: usize| -> Vec<Value> {
        (0..count)
            .map(|i| {
                let (space, value) = if i % 2 == 0 {
                    ("extension_reading", "rtl")
                } else {
                    ("extension_exit", "assistant")
                };
                json!({"id":token(),"field":format!("preference.{space}.{i}"),"base_revision":"0","operation":"set","value":{"value":value}})
            })
            .collect()
    };
    let settings = |changes: Vec<Value>| json!({"entity":{"kind":"settings","url":"glitch"},"generation":"1","changes":changes});
    let start = s.bootstrap_v3(auth).await;
    let mut split = batch(
        vec![
            settings(changes(1000)),
            group(
                "category",
                "c",
                "metadata",
                json!({"name":"c","position":0,"hidden":false,"update":true,"item_type":"manga"}),
            ),
        ],
        "1",
    );
    split["groups"][1] = v3_group(split["groups"][1].clone());
    let rejected = s.push_v3(auth, split, &start, 400).await;
    assert_eq!(rejected["error"], "invalid_batch");
    let whole = batch(vec![settings(changes(1400))], "1");
    let receipt = s.push_v3(auth, whole.clone(), &start, 200).await;
    assert_eq!(receipt["acks"].as_array().unwrap().len(), 1400);
    assert!(
        receipt["acks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|a| a["status"] == "accepted")
    );
    assert_eq!(
        receipt["states"][0]["fields"].as_object().unwrap().len(),
        1402
    );
    assert_eq!(
        s.push_v3(auth, whole, &start, 200).await["acks"],
        receipt["acks"]
    );
    s.close().await;
}

#[tokio::test]
async fn setting_entries_merge_per_source_across_old_and_new_apps() {
    let Some(s) = TestServer::new().await else {
        return;
    };
    let a = s.session("entries@example.com", true).await;
    let b = s.session("entries@example.com", false).await;
    let (a, b) = (
        a["api_key"].as_str().unwrap(),
        b["api_key"].as_str().unwrap(),
    );
    let info = s.call("GET", "/api/live/v3/info", "", json!({}), 200).await;
    for capability in ["setting_entries", "browse_pins", "extension_exit"] {
        assert!(
            info["capabilities"]
                .as_array()
                .unwrap()
                .contains(&json!(capability))
        );
    }
    let mut sequence = 0;
    let base = std::cell::RefCell::new(json!("0"));
    let mut push = async |auth: &str, name: &str, value: Value| {
        sequence += 1;
        let mut g = group(
            "settings",
            "glitch",
            &format!("preference.{name}"),
            json!({"value": value}),
        );
        g["changes"][0]["base_revision"] = base.borrow().clone();
        s.exchange(auth, batch(vec![g], &sequence.to_string()), 200)
            .await["acks"][0]
            .clone()
    };
    let fields = async |auth: &str| s.snapshot(auth).await["items"][0]["fields"].clone();
    let get =
        |fields: &Value, name: &str| fields[format!("preference.{name}")]["value"]["value"].clone();

    let old = json!({"1": "assistant", "2": "node:home"});
    assert_eq!(push(a, "extension_exit", old).await["status"], "accepted");
    assert_eq!(
        push(b, "extension_exit.3", json!("node:away")).await["status"],
        "accepted"
    );
    assert_eq!(
        push(a, "extension_exit.4", json!("assistant")).await["status"],
        "accepted"
    );
    let now = fields(b).await;
    assert_eq!(
        get(&now, "extension_exit"),
        json!({"1": "assistant", "2": "node:home", "3": "node:away", "4": "assistant"})
    );
    assert_eq!(get(&now, "extension_exit.1"), "assistant");

    assert_eq!(
        push(a, "extension_exit.2", json!("assistant")).await["status"],
        "accepted"
    );
    assert_eq!(
        push(b, "extension_exit.2", json!("node:late")).await["status"],
        "accepted"
    );
    assert_eq!(
        push(a, "extension_exit.1", Value::Null).await["status"],
        "accepted"
    );
    assert_eq!(
        push(a, "extension_exit.77", Value::Null).await["status"],
        "accepted"
    );
    let now = fields(b).await;
    assert_eq!(
        get(&now, "extension_exit"),
        json!({"2": "node:late", "3": "node:away", "4": "assistant"})
    );
    assert!(now["preference.extension_exit.1"].is_object());
    assert!(get(&now, "extension_exit.1").is_null());
    assert!(now.get("preference.extension_exit.77").is_none());

    *base.borrow_mut() = now["preference.extension_exit"]["revision"].clone();
    let old = json!({"2": "node:late", "9": "assistant"});
    assert_eq!(push(a, "extension_exit", old).await["status"], "accepted");
    let now = fields(b).await;
    assert!(get(&now, "extension_exit.3").is_null());
    assert!(get(&now, "extension_exit.4").is_null());
    assert_eq!(get(&now, "extension_exit.9"), "assistant");
    assert_eq!(get(&now, "extension_exit.2"), "node:late");

    let seen = now["preference.extension_exit"]["revision"].clone();
    *base.borrow_mut() = json!("0");
    assert_eq!(
        push(b, "extension_exit.6", json!("node:new")).await["status"],
        "accepted"
    );
    for value in ["node:late", "assistant"] {
        *base.borrow_mut() = seen.clone();
        let ack = push(a, "extension_exit", json!({"2": value})).await;
        assert_eq!(ack["status"], "accepted");
        let now = fields(b).await;
        assert_eq!(
            get(&now, "extension_exit"),
            json!({"2": value, "6": "node:new"})
        );
        assert!(get(&now, "extension_exit.9").is_null());
        assert_ne!(
            now["preference.extension_exit"]["revision"],
            ack["revision"]
        );
        *base.borrow_mut() = json!("0");
        assert_eq!(
            push(b, "extension_exit.6", json!("node:new")).await["status"],
            "accepted"
        );
    }
    *base.borrow_mut() = fields(a).await["preference.extension_exit"]["revision"].clone();
    assert_eq!(
        push(a, "extension_exit", json!({"2": "assistant"})).await["status"],
        "accepted"
    );
    assert!(get(&fields(b).await, "extension_exit.6").is_null());
    *base.borrow_mut() = json!("0");

    let pin = format!("browse_pin.{}", "c".repeat(64));
    assert_eq!(push(a, &pin, json!(true)).await["status"], "accepted");
    assert_eq!(push(b, &pin, Value::Null).await["status"], "accepted");
    assert_eq!(
        push(b, "extension_upscale.video.5", json!("fsr")).await["status"],
        "accepted"
    );
    assert_eq!(
        push(b, "extension_upscale.video.5", json!("anime4k")).await["status"],
        "accepted"
    );
    let now = fields(a).await;
    assert!(get(&now, &pin).is_null());
    assert_eq!(
        get(&now, "extension_upscale"),
        json!({"manga": {}, "video": {"5": "anime4k"}})
    );
    for (name, value) in [
        (pin.as_str(), json!(false)),
        ("browse_pin.5", json!(true)),
        ("extension_exit.5", json!("direct")),
        ("extension_exit.05", Value::Null),
    ] {
        let ack = push(a, name, value).await;
        assert_eq!(ack["status"], "invalid", "{name}");
        assert_eq!(ack["reason"], "invalid_field", "{name}");
    }
    s.close().await;
}

async fn admin_get(s: &TestServer, email: &str, path: &str, status: u16) -> Value {
    let mut browser = Browser::default();
    let login = json!({"email":email,"password":"a sufficiently long password"});
    browser.call(s, "login", login, 200).await;
    let cookies = browser
        .cookies
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("; ");
    let web = [("cookie", cookies.as_str()), ("x-live-sync-web", "1")];
    let (_, raw) = s.raw("GET", path, &web, vec![], status).await;
    serde_json::from_slice(&raw).unwrap()
}

#[tokio::test]
async fn read_chapters_stay_exact_when_only_changed_accounts_are_read() {
    let Some(s) = TestServer::new().await else {
        return;
    };
    let mut ids = Vec::new();
    for i in 0..9 {
        let email = format!("same-{i}@example.com");
        ids.push(
            s.session(&email, true).await["account_id"]
                .as_str()
                .unwrap()
                .to_string(),
        );
    }
    s.grant("same-0@example.com").await.unwrap();
    let fill = |seed: i32| {
        let ids = ids.clone();
        let db = s.db.clone();
        async move {
            sqlx::query("DELETE FROM sync_entities WHERE account_id=ANY($1)")
                .bind(&ids)
                .execute(&db)
                .await
                .unwrap();
            for (n, id) in ids.iter().enumerate() {
                let n = n as i32 + seed;
                sqlx::query("INSERT INTO sync_accounts(account_id,epoch,cursor_key) VALUES($1,'e','k') ON CONFLICT DO NOTHING")
                    .bind(id).execute(&db).await.unwrap();
                sqlx::query(r#"INSERT INTO sync_entities(account_id,id,state) SELECT $1,'w'||i,jsonb_build_object(
 'entity',jsonb_build_object('kind','work','source_key',CASE WHEN i%3=0 THEN '가' ELSE 'b' END,'url',CASE WHEN i%5=0 THEN '/own'||$2||'_'||i ELSE '/W'||i END),
 'deleted',(i+$2)%11=0,'generation',CASE WHEN i%7=0 THEN '2' ELSE '1' END,'revision','1','lifecycle_revision','1',
 'fields',jsonb_build_object('favorite',jsonb_build_object('value',(i*$2)%3=0),
  'metadata',CASE WHEN i%4=0 THEN '{}'::jsonb ELSE jsonb_build_object('value',jsonb_build_object('name',CASE WHEN i%9=0 THEN '  ' ELSE '제목 '||(i+$2%2) END,'source_name','S'||$2)) END,
  'history',CASE WHEN (i+$2)%6=0 THEN '{"value":{"at":"1"}}'::jsonb ELSE '{}'::jsonb END)) FROM generate_series(1,60) i"#)
                    .bind(id).bind(n).execute(&db).await.unwrap();
                sqlx::query(r#"INSERT INTO sync_entities(account_id,id,state) SELECT $1,'c'||i||'_'||c,jsonb_build_object(
 'entity',jsonb_build_object('kind','chapter','source_key',CASE WHEN i%3=0 THEN '가' ELSE 'b' END,'work_url',CASE WHEN i%5=0 THEN '/own'||$2||'_'||i ELSE '/W'||i END,'url','/c'||c),
 'deleted',(c+$2)%7=0,'work_generation',CASE WHEN i%14=0 THEN '1' WHEN i%7=0 THEN '2' ELSE '1' END,'revision','1',
 'fields',CASE (c+i+$2)%5 WHEN 0 THEN '{}'::jsonb WHEN 1 THEN '{"progress":{"value":{"position":0.5}}}'::jsonb WHEN 2 THEN '{"history":{"value":{"at":"3"}}}'::jsonb
  ELSE jsonb_build_object('read_state',jsonb_build_object('value',jsonb_build_object('read',i%2=0))) END) FROM generate_series(1,64) i,generate_series(1,4) c"#)
                    .bind(id).bind(n).execute(&db).await.unwrap();
                sqlx::query("UPDATE sync_accounts SET revision=revision+1 WHERE account_id=$1")
                    .bind(id)
                    .execute(&db)
                    .await
                    .unwrap();
            }
        }
    };
    let path = "/api/live/v3/web/admin/insights?refresh=1";
    let check = async |step: &str| {
        s.server.refresh_usage().await.unwrap();
        let got = admin_get(&s, "same-0@example.com", path, 200).await;
        let expected: i64 = sqlx::query_scalar(READ_CHAPTERS)
            .fetch_one(&s.db)
            .await
            .unwrap();
        assert!(expected > 0, "{step}");
        assert_eq!(got["summary"]["read_chapters"], expected, "{step}");
        expected
    };
    fill(0).await;
    let first = check("first read").await;
    assert_eq!(check("nothing changed").await, first);
    read_more(&s, &ids[5..6]).await;
    let second = check("one account changed").await;
    assert_ne!(second, first);
    sqlx::query("DELETE FROM accounts WHERE id=$1")
        .bind(&ids[8])
        .execute(&s.db)
        .await
        .unwrap();
    assert_ne!(check("one account deleted").await, second);
    restore_empty(&s, &ids[8]).await;
    check("account back without data").await;
    read_more(&s, &ids[..8]).await;
    check("every account changed").await;
    s.close().await;
}
const READ_CHAPTERS: &str = "SELECT count(*) FROM sync_entities c JOIN sync_entities w ON w.account_id=c.account_id AND w.state#>>'{entity,kind}'='work' AND w.state->>'deleted'='false' AND w.state#>>'{entity,source_key}'=c.state#>>'{entity,source_key}' AND w.state#>>'{entity,url}'=c.state#>>'{entity,work_url}' AND w.state->>'generation'=c.state->>'work_generation' WHERE c.state#>>'{entity,kind}'='chapter' AND c.state->>'deleted'='false' AND c.state#>>'{fields,read_state,value,read}'='true'";
async fn restore_empty(s: &TestServer, id: &str) {
    sqlx::query("INSERT INTO accounts(id,email,password_hash) VALUES($1,'back@example.com','')")
        .bind(id)
        .execute(&s.db)
        .await
        .unwrap();
}
async fn read_more(s: &TestServer, ids: &[String]) {
    sqlx::query("UPDATE sync_entities SET state=jsonb_set(state,'{fields,read_state,value,read}','true') WHERE account_id=ANY($1) AND id LIKE 'c%_3' AND state#>'{fields,read_state,value}' IS NOT NULL")
        .bind(ids).execute(&s.db).await.unwrap();
    sqlx::query("UPDATE sync_accounts SET revision=revision+1 WHERE account_id=ANY($1)")
        .bind(ids)
        .execute(&s.db)
        .await
        .unwrap();
}

#[tokio::test]
async fn storage_counts_every_table_of_an_account_for_admins_only() {
    let Some(s) = TestServer::new().await else {
        return;
    };
    let a = s.session("size-admin@example.com", true).await;
    s.grant("size-admin@example.com").await.unwrap();
    let b = s.session("size-member@example.com", true).await;
    let (admin, member) = (
        a["account_id"].as_str().unwrap(),
        b["account_id"].as_str().unwrap(),
    );
    let list = "/api/live/v3/web/admin/accounts";
    let size = async |id: &str| {
        let data = admin_get(&s, "size-admin@example.com", list, 200).await;
        let all = data["accounts"].as_array().unwrap();
        all.iter().find(|m| m["id"] == id).unwrap()["storage_bytes"].as_i64()
    };
    assert_eq!(size(member).await, None);
    s.server.refresh_usage().await.unwrap();
    let (mine, start) = (size(admin).await.unwrap(), size(member).await.unwrap());
    assert!(start > 0);
    let device: String = sqlx::query_scalar("SELECT id FROM devices WHERE account_id=$1 LIMIT 1")
        .bind(member)
        .fetch_one(&s.db)
        .await
        .unwrap();
    for sql in [
        "CREATE TABLE oidc_links(subject text PRIMARY KEY,account_id text NOT NULL REFERENCES accounts(id) ON DELETE CASCADE)",
        "INSERT INTO oidc_links SELECT 's',account_id FROM devices WHERE id=$1",
        "INSERT INTO sync_accounts(account_id,epoch,cursor_key,revision) SELECT account_id,'e','k',7 FROM devices WHERE id=$1 ON CONFLICT(account_id) DO UPDATE SET revision=7",
        "INSERT INTO sync_entities SELECT account_id,'x',jsonb_build_object('blob',(SELECT string_agg(md5(i::text),'') FROM generate_series(1,2000) i)) FROM devices WHERE id=$1",
        "INSERT INTO sync_keys SELECT account_id,'key','x' FROM devices WHERE id=$1",
        "INSERT INTO sync_library_replacements_glitch(account_id,id,device_id,base_epoch) SELECT account_id,'r',id,'' FROM devices WHERE id=$1",
        "INSERT INTO sync_library_parts_glitch SELECT account_id,'r',0,'\\x00' FROM devices WHERE id=$1",
        "INSERT INTO sync_receipts_v3 SELECT id,1,'i','\\x00','\\x00' FROM devices WHERE id=$1 ON CONFLICT DO NOTHING",
        "INSERT INTO spent_refresh SELECT '\\x01',id FROM devices WHERE id=$1",
        "INSERT INTO e2ee_vaults SELECT account_id,1,1,'v','v','r' FROM devices WHERE id=$1",
        "INSERT INTO e2ee_fresh_vaults SELECT account_id,1,1,'v','v','r' FROM devices WHERE id=$1",
        "INSERT INTO e2ee_requests(account_id,id,generation,device_id,session_hash,device_key,expires,public_key) SELECT account_id,'q',1,id,'\\x00',false,0,'p' FROM devices WHERE id=$1",
        "INSERT INTO e2ee_fresh_requests(account_id,id,generation,device_id,session_hash,device_key,expires,public_key) SELECT account_id,'q',1,id,'\\x00',false,0,'p' FROM devices WHERE id=$1",
        "INSERT INTO passkeys(credential_id,account_id,rp_id,name,credential) SELECT '\\x02',account_id,'r','n','{}' FROM devices WHERE id=$1",
        "INSERT INTO passkey_app_flows(id_hash,challenge,device_name,account_id) SELECT '\\x03','c','n',account_id FROM devices WHERE id=$1",
        "INSERT INTO passkey_ceremonies(id_hash,browser_hash,kind,account_id,name,session_data) SELECT '\\x04','\\x00','login',account_id,'n','{}' FROM devices WHERE id=$1",
        "INSERT INTO traffic_hourly(account_id,hour,device_id,kind) SELECT account_id,now()-interval '2 days',id,'push' FROM devices WHERE id=$1",
    ] {
        let query = sqlx::query(sql);
        let query = if sql.contains("$1") {
            query.bind(&device)
        } else {
            query
        };
        query.execute(&s.db).await.unwrap();
    }
    sqlx::query("INSERT INTO passkey_app_flows(id_hash,challenge,device_name) VALUES('\\x05','nobody',repeat('n',500))")
        .execute(&s.db).await.unwrap();
    let tables: Vec<(String, String)> = sqlx::query_as("WITH RECURSIVE owned AS (SELECT 'accounts'::regclass::oid AS id UNION SELECT conrelid FROM pg_constraint JOIN owned ON confrelid=owned.id WHERE contype='f' AND connamespace=current_schema()::regnamespace) SELECT c.relname::text,CASE WHEN c.relname='accounts' THEN 'id=$1' WHEN EXISTS(SELECT 1 FROM pg_attribute WHERE attrelid=c.oid AND attname='account_id') THEN 'account_id=$1' ELSE 'device_id IN (SELECT id FROM devices WHERE account_id=$1)' END FROM pg_class c WHERE oid IN (SELECT id FROM owned) OR oid='traffic_hourly'::regclass ORDER BY 1")
        .fetch_all(&s.db).await.unwrap();
    assert_eq!(tables.len(), 18, "{tables:?}");
    let expected = async |id: &str| {
        let mut total = 0;
        for (table, owned) in &tables {
            let columns: String = sqlx::query_scalar("SELECT string_agg('COALESCE(pg_column_size('||quote_ident(attname)||'),0)','+') FROM pg_attribute WHERE attrelid=$1::regclass AND attnum>0 AND NOT attisdropped")
                .bind(table).fetch_one(&s.db).await.unwrap();
            let bytes: Option<i64> = sqlx::query_scalar(&format!(
                "SELECT sum(28+{columns})::bigint FROM {table} WHERE {owned}"
            ))
            .bind(id)
            .fetch_one(&s.db)
            .await
            .unwrap();
            assert!(id == admin || bytes.is_some(), "no row in {table}");
            total += bytes.unwrap_or(0);
        }
        total
    };
    s.server.refresh_usage().await.unwrap();
    let want = (expected(admin).await, expected(member).await);
    let got = (size(admin).await.unwrap(), size(member).await.unwrap());
    assert_eq!(got, want);
    assert!(got.1 > start + 30_000, "the stored value counts in full");
    assert!(
        got.0 < mine + 5_000,
        "another account's data is not counted"
    );
    sqlx::query("DELETE FROM sync_entities WHERE account_id=$1")
        .bind(member)
        .execute(&s.db)
        .await
        .unwrap();
    sqlx::query("UPDATE sync_accounts SET floor=7 WHERE account_id=$1")
        .bind(member)
        .execute(&s.db)
        .await
        .unwrap();
    s.server.refresh_usage().await.unwrap();
    assert!(size(member).await.unwrap() < got.1 - 30_000);
    let refused = admin_get(&s, "size-member@example.com", list, 403).await;
    assert!(!refused.to_string().contains("storage_bytes"));
    s.raw("GET", list, &[("x-live-sync-web", "1")], vec![], 401)
        .await;
    s.close().await;
}

#[tokio::test]
async fn traffic_is_counted_per_day_device_and_kind() {
    let Some(s) = TestServer::new().await else {
        return;
    };
    let a = s.session("traffic-admin@example.com", true).await;
    s.grant("traffic-admin@example.com").await.unwrap();
    let b = s.session("traffic-member@example.com", true).await;
    let key = b["api_key"].as_str().unwrap();
    let auth = format!("Bearer {key}");
    let path = "/api/live/v3/traffic";
    let (_, snapshot) = s
        .raw(
            "POST",
            "/api/live/v3/snapshot",
            &[("authorization", &auth)],
            b"{}".to_vec(),
            200,
        )
        .await;
    let first = s.call("GET", path, key, json!(null), 200).await;
    assert_eq!(first["timezone"], "UTC");
    assert_eq!(first["retention_days"], 90);
    assert_eq!(first["days"].as_array().unwrap().len(), 1);
    let day = &first["days"][0];
    let expected = json!({"received":2,"sent":snapshot.len(),"requests":1});
    assert_eq!(day["kinds"], json!({"snapshot":expected}));
    assert_eq!(day["devices"].as_object().unwrap().len(), 1);
    assert_eq!(
        day["devices"].as_object().unwrap().values().next(),
        Some(&expected)
    );
    for field in ["received", "sent", "requests"] {
        assert_eq!(day[field], expected[field]);
    }
    s.raw(
        "POST",
        "/api/live/v3/snapshot",
        &[("authorization", &auth)],
        b"{}".to_vec(),
        200,
    )
    .await;
    let second = s.call("GET", path, key, json!(null), 200).await;
    let kinds = &second["days"][0]["kinds"];
    assert_eq!(
        kinds["snapshot"],
        json!({"received":4,"sent":snapshot.len()*2,"requests":2})
    );
    assert_eq!(
        kinds["other"],
        json!({"received":0,"sent":serde_json::to_vec(&first).unwrap().len(),"requests":1})
    );
    assert_eq!(second["days"][0]["requests"], 3);
    let text = second.to_string();
    assert!(!text.contains("@example.com") && !text.contains("library_epoch"));
    let other = s
        .call(
            "GET",
            path,
            a["api_key"].as_str().unwrap(),
            json!(null),
            200,
        )
        .await;
    assert_eq!(other["days"], json!([]));
    s.call("GET", path, "", json!(null), 401).await;
    for query in ["days=0", "days=91", "days=x"] {
        s.call("GET", &format!("{path}?{query}"), key, json!(null), 400)
            .await;
    }
    let account = b["account_id"].as_str().unwrap();
    for (owner, age) in [(account, 91), (account, 89), (account, 40), ("gone", 1)] {
        sqlx::query("INSERT INTO traffic_hourly(account_id,hour,device_id,kind,received,sent,requests) VALUES($1,(((now() AT TIME ZONE 'utc')::date-$2)+time '12:00') AT TIME ZONE 'utc','d','push',1000,2000,3)")
            .bind(owner).bind(age).execute(&s.db).await.unwrap();
    }
    mangayomi_livesync::v3::prune(&s.db, true).await.unwrap();
    let ages: Vec<i32> = sqlx::query_scalar(
        "SELECT (now() AT TIME ZONE 'utc')::date-(hour AT TIME ZONE 'utc')::date FROM traffic_hourly WHERE device_id='d' ORDER BY 1",
    )
    .fetch_all(&s.db)
    .await
    .unwrap();
    assert_eq!(ages, [40, 89]);
    let month = s.call("GET", path, key, json!(null), 200).await;
    assert_eq!(month["days"].as_array().unwrap().len(), 1);
    let all = s
        .call("GET", &format!("{path}?days=90"), key, json!(null), 200)
        .await;
    assert_eq!(all["days"].as_array().unwrap().len(), 3);
    assert_eq!(all["days"][0]["sent"], 2000);
    assert!(all["days"][0]["day"].as_str().unwrap() < all["days"][2]["day"].as_str().unwrap());
    assert_eq!(all["timezone"], "UTC");
    sqlx::query("INSERT INTO traffic_hourly(account_id,hour,device_id,kind,received,sent,requests) VALUES($1,(((now() AT TIME ZONE 'utc')::date-10)+time '20:00') AT TIME ZONE 'utc','zone','push',7,9,1)")
        .bind(account).execute(&s.db).await.unwrap();
    let day_of = |report: &Value| {
        report["days"]
            .as_array()
            .unwrap()
            .iter()
            .find(|day| day["devices"]["zone"]["sent"] == 9)
            .map(|day| day["day"].as_str().unwrap().to_string())
            .unwrap()
    };
    let utc = s
        .call("GET", &format!("{path}?days=90"), key, json!(null), 200)
        .await;
    let seoul = s
        .call(
            "GET",
            &format!("{path}?days=90&offset=540"),
            key,
            json!(null),
            200,
        )
        .await;
    assert_eq!(seoul["timezone"], "+09:00");
    assert_eq!(seoul["offset_minutes"], 540);
    assert!(
        day_of(&seoul) > day_of(&utc),
        "20:00 UTC falls on the next day in +09:00"
    );
    let west = s
        .call(
            "GET",
            &format!("{path}?days=90&offset=-600"),
            key,
            json!(null),
            200,
        )
        .await;
    assert_eq!(day_of(&west), day_of(&utc));
    for query in ["offset=x", "offset=900", "offset=-800"] {
        s.call("GET", &format!("{path}?{query}"), key, json!(null), 400)
            .await;
    }
    let mut browser = Browser::default();
    browser
        .call(
            &s,
            "login",
            json!({"email":"traffic-admin@example.com","password":"a sufficiently long password"}),
            200,
        )
        .await;
    let cookies = browser
        .cookies
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("; ");
    let (_, raw) = s
        .raw(
            "GET",
            &format!("/api/live/v3/web/admin/accounts/{account}?offset=540"),
            &[("cookie", &cookies), ("x-live-sync-web", "1")],
            vec![],
            200,
        )
        .await;
    let detail: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(detail["traffic"]["timezone"], "+09:00");
    let listed = detail["traffic"]["days"].as_array().unwrap();
    assert_eq!(listed.len(), 2);
    assert!(listed[1]["kinds"]["snapshot"]["sent"].as_u64().unwrap() > 0);
    let (_, raw) = s
        .raw(
            "GET",
            "/api/live/v3/web/traffic",
            &[("cookie", &cookies), ("x-live-sync-web", "1")],
            vec![],
            200,
        )
        .await;
    let own: Value = serde_json::from_slice(&raw).unwrap();
    assert!(own["days"][0]["kinds"]["web"]["requests"].as_u64().unwrap() >= 1);
    for (age, sent) in [(3, 3000), (7, 50000)] {
        sqlx::query("INSERT INTO traffic_hourly(account_id,hour,device_id,kind,received,sent,requests) VALUES($1,(((now() AT TIME ZONE 'utc')::date-$2)+time '12:00') AT TIME ZONE 'utc','week','push',0,$3,1)")
            .bind(account).bind(age).bind(sent as i64).execute(&s.db).await.unwrap();
    }
    let web = [("cookie", cookies.as_str()), ("x-live-sync-web", "1")];
    let list = "/api/live/v3/web/admin/accounts";
    let (_, raw) = s.raw("GET", list, &web, vec![], 200).await;
    let members: Value = serde_json::from_slice(&raw).unwrap();
    let usage = |id: &Value, field: &str| {
        let all = members["accounts"].as_array().unwrap();
        all.iter().find(|m| m["id"] == *id).unwrap()[field]
            .as_i64()
            .unwrap()
    };
    let today = usage(&b["account_id"], "traffic_today");
    assert!(today >= (snapshot.len() * 2) as i64);
    assert_eq!(usage(&b["account_id"], "traffic_week"), today + 3000);
    assert!(usage(&a["account_id"], "traffic_week") < today);
    s.raw("GET", &format!("{list}?offset=x"), &web, vec![], 400)
        .await;
    let mut member = Browser::default();
    let login =
        json!({"email":"traffic-member@example.com","password":"a sufficiently long password"});
    member.call(&s, "login", login, 200).await;
    let cookie = member
        .cookies
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("; ");
    let member_web = [("cookie", cookie.as_str()), ("x-live-sync-web", "1")];
    s.raw("GET", list, &member_web, vec![], 403).await;
    let (_, raw) = s
        .raw("GET", "/api/live/v3/web/devices", &member_web, vec![], 200)
        .await;
    let devices: Value = serde_json::from_slice(&raw).unwrap();
    let kinds: Vec<_> = devices["devices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| {
            (
                d["web"].as_bool().unwrap(),
                d["auth_type"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(kinds, [(true, "web_session"), (false, "device_key")]);
    s.close().await;
}

#[tokio::test]
async fn lenient_identities_reach_only_devices_that_announce_them() {
    let Some(s) = TestServer::new().await else {
        return;
    };
    let info = s.call("GET", "/api/live/v3/info", "", json!({}), 200).await;
    assert!(
        info["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("lenient_identity"))
    );
    let a = s.session("lenient@example.com", true).await;
    let auth = a["api_key"].as_str().unwrap().to_string();
    let bearer = format!("Bearer {auth}");
    let new: [(&str, &str); 2] = [
        ("authorization", &bearer),
        ("x-live-sync-features", "other, lenient_identity"),
    ];
    let old: [(&str, &str); 1] = [("authorization", &bearer)];
    async fn post(
        s: &TestServer,
        headers: &[(&str, &str)],
        path: &str,
        body: Value,
        status: u16,
    ) -> Value {
        let (_, raw) = s
            .raw(
                "POST",
                &format!("/api/live/v3/{path}"),
                headers,
                serde_json::to_vec(&body).unwrap(),
                status,
            )
            .await;
        serde_json::from_slice(&raw).unwrap()
    }
    let start = post(&s, &new, "snapshot", json!({}), 200).await;
    let push = |groups: Vec<Value>, sequence: &str| {
        let mut request = batch(groups.into_iter().map(v3_group).collect(), sequence);
        request["cursor"] = start["cursor"].clone();
        request["library_epoch"] = start["library_epoch"].clone();
        request
    };
    let odd = || group("work", "manga/odd%zz", "favorite", json!(true));
    let refused = post(&s, &old, "push", push(vec![odd()], "1"), 200).await;
    assert_eq!(refused["acks"][0]["status"], "invalid");
    assert_eq!(refused["acks"][0]["reason"], "invalid_mutation");
    let mut chapter = group("chapter", "ch 1", "bookmark", json!(true));
    chapter["entity"]["work_url"] = json!("manga/odd%zz");
    let mut orphan = group("chapter", "ch 2", "bookmark", json!(true));
    orphan["entity"]["work_url"] = json!("/plain");
    let accepted = post(
        &s,
        &new,
        "push",
        push(
            vec![
                odd(),
                chapter,
                group("work", "/plain", "favorite", json!(true)),
                group("work", "/q?x=%zz", "favorite", json!(true)),
                orphan,
            ],
            "2",
        ),
        200,
    )
    .await;
    assert!(
        accepted["acks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|a| a["status"] == "accepted")
    );
    let urls = |items: &Value| -> Vec<String> {
        let mut urls: Vec<String> = items
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["entity"]["url"].as_str().unwrap().to_string())
            .collect();
        urls.sort();
        urls
    };
    let pull = json!({"cursor":start["cursor"],"library_epoch":start["library_epoch"]});
    let seen = post(&s, &new, "pull", pull.clone(), 200).await;
    assert_eq!(
        urls(&seen["changes"]),
        ["/plain", "/q?x=%zz", "ch 1", "ch 2", "manga/odd%25zz"]
    );
    let hidden = post(&s, &old, "pull", pull, 200).await;
    assert_eq!(urls(&hidden["changes"]), ["/plain"]);
    assert_eq!(hidden["has_more"], false);
    let after = json!({"cursor":hidden["next_cursor"],"library_epoch":start["library_epoch"]});
    let nothing = post(&s, &old, "pull", after, 200).await;
    assert_eq!(nothing["changes"], json!([]));
    assert_eq!(
        urls(&post(&s, &old, "snapshot", json!({}), 200).await["items"]),
        ["/plain"]
    );
    assert_eq!(
        urls(&post(&s, &new, "snapshot", json!({}), 200).await["items"]).len(),
        5
    );
    let id = token();
    let replace = |action: &str| json!({"id":id,"action":action});
    post(&s, &old, "replace-library", replace("begin"), 200).await;
    let mut upload = replace("upload");
    upload["part"] = json!(0);
    upload["batch"] = json!({"groups":[v3_group(odd())]});
    assert_eq!(
        post(&s, &old, "replace-library", upload.clone(), 400).await["reason"],
        "invalid_identity"
    );
    upload["batch"] =
        json!({"groups":[v3_group(group("work", "/other", "favorite", json!(true)))]});
    post(&s, &old, "replace-library", upload, 200).await;
    let mut commit = replace("commit");
    commit["count"] = json!(1);
    post(&s, &old, "replace-library", commit, 200).await;
    assert_eq!(
        urls(&post(&s, &new, "snapshot", json!({}), 200).await["items"]),
        ["/other", "/q?x=%zz", "ch 1", "manga/odd%25zz"]
    );
    let id = token();
    let replace = |action: &str| json!({"id":id,"action":action});
    post(&s, &new, "replace-library", replace("begin"), 200).await;
    let mut upload = replace("upload");
    upload["part"] = json!(0);
    upload["batch"] = json!({"groups":[v3_group(group("work", "a b", "favorite", json!(true)))]});
    post(&s, &new, "replace-library", upload, 200).await;
    let mut commit = replace("commit");
    commit["count"] = json!(1);
    post(&s, &new, "replace-library", commit, 200).await;
    assert_eq!(
        urls(&post(&s, &new, "snapshot", json!({}), 200).await["items"]),
        ["a b"]
    );
    s.close().await;
}

#[tokio::test]
async fn hidden_entities_do_not_stall_a_paged_pull() {
    let Some(s) = TestServer::new().await else {
        return;
    };
    let a = s.session("lenient-page@example.com", true).await;
    let bearer = format!("Bearer {}", a["api_key"].as_str().unwrap());
    let new: [(&str, &str); 2] = [
        ("authorization", &bearer),
        ("x-live-sync-features", "lenient_identity"),
    ];
    let old: [(&str, &str); 1] = [("authorization", &bearer)];
    let post = async |headers: &[(&str, &str)], path: &str, body: Value| -> Value {
        let (_, raw) = s
            .raw(
                "POST",
                &format!("/api/live/v3/{path}"),
                headers,
                serde_json::to_vec(&body).unwrap(),
                200,
            )
            .await;
        serde_json::from_slice(&raw).unwrap()
    };
    let start = post(&new, "snapshot", json!({})).await;
    for (sequence, prefix) in [("1", "odd/"), ("2", "/plain/")] {
        let mut request = batch(
            (0..1000)
                .map(|i| {
                    v3_group(group(
                        "work",
                        &format!("{prefix}{i}"),
                        "favorite",
                        json!(true),
                    ))
                })
                .collect(),
            sequence,
        );
        request["cursor"] = start["cursor"].clone();
        request["library_epoch"] = start["library_epoch"].clone();
        post(&new, "push", request).await;
    }
    let mut cursor = start["cursor"].clone();
    let mut received = 0;
    for _ in 0..4 {
        let page = post(
            &old,
            "pull",
            json!({"cursor":cursor,"library_epoch":start["library_epoch"]}),
        )
        .await;
        received += page["changes"].as_array().unwrap().len();
        cursor = page["next_cursor"].clone();
        if page["has_more"] == false {
            break;
        }
    }
    assert_eq!(received, 1000);
    let mut page = Value::Null;
    let mut items = 0;
    for _ in 0..4 {
        let next = post(
            &old,
            "snapshot",
            json!({"page":page["next_page"].as_str().unwrap_or("")}),
        )
        .await;
        items += next["items"].as_array().unwrap().len();
        page = next;
        if page["next_page"] == "" {
            break;
        }
    }
    assert_eq!(items, 1000);
    s.close().await;
}

#[tokio::test]
async fn syncyomi_write_and_test_routes_are_absent() {
    let Some(s) = TestServer::new().await else {
        return;
    };
    for (method, path) in [
        ("PUT", "/api/sync/content"),
        ("GET", "/api/sync/content"),
        ("POST", "/syncyomi/test-token"),
    ] {
        s.raw(method, path, &[], Vec::new(), 404).await;
    }
    s.close().await;
}
