use super::*;
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::{connect_async, tungstenite::client::IntoClientRequest};
const FEATURES: &str = "progress_delta_v1,compact_receipt_v1,ws_changes_v1";
pub(super) type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

pub(super) async fn receive(socket: &mut Socket) -> Value {
    loop {
        let message = tokio::time::timeout(std::time::Duration::from_secs(5), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if message.is_ping() {
            socket.flush().await.unwrap();
            continue;
        }
        return serde_json::from_str(message.to_text().unwrap()).unwrap();
    }
}
pub(super) async fn socket(address: SocketAddr, auth: &str, features: &str) -> Socket {
    let mut request = format!("ws://{address}/api/live/v3/events")
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("authorization", format!("Bearer {auth}").parse().unwrap());
    request
        .headers_mut()
        .insert("x-live-sync-features", features.parse().unwrap());
    connect_async(request).await.unwrap().0
}
async fn call(
    s: &TestServer,
    auth: &str,
    path: &str,
    body: &Value,
    features: &str,
) -> (Value, usize) {
    let (_, raw) = s
        .raw(
            "POST",
            path,
            &[
                ("authorization", &format!("Bearer {auth}")),
                ("x-live-sync-features", features),
            ],
            serde_json::to_vec(body).unwrap(),
            200,
        )
        .await;
    (serde_json::from_slice(&raw).unwrap(), raw.len())
}
async fn seed(s: &TestServer, auth: &str) -> Value {
    let start = s.bootstrap_v3(auth).await;
    let groups = vec![
        v3_group(group("work", "/work", "favorite", json!(true))),
        v3_group(group(
            "chapter",
            "/chapter",
            "metadata",
            json!({"name":"chapter", "description":"synthetic description ".repeat(100)}),
        )),
        v3_group(group(
            "chapter",
            "/chapter",
            "progress",
            json!({"kind":"page","position":1,"total":10000}),
        )),
    ];
    s.push_v3(auth, batch(groups, "1"), &start, 200).await;
    s.bootstrap_v3(auth).await
}
fn progress(sequence: usize, revision: &Value, cursor: &Value, epoch: &Value) -> Value {
    let mut g = v3_group(group(
        "chapter",
        "/chapter",
        "progress",
        json!({"kind":"page","position":sequence,"total":10000}),
    ));
    g["changes"][0]["base_revision"] = revision.clone();
    let mut body = batch(vec![g], &sequence.to_string());
    body["cursor"] = cursor.clone();
    body["library_epoch"] = epoch.clone();
    body
}
fn merge(base: &Value, wire: &Value) -> Value {
    if wire["delta"] != true {
        return wire.clone();
    }
    assert_eq!(base["id"], wire["id"]);
    assert_eq!(base["generation"], wire["generation"]);
    assert_eq!(base["work_generation"], wire["work_generation"]);
    let mut result = wire.clone();
    result.as_object_mut().unwrap().remove("delta");
    let mut fields = base["fields"].clone();
    fields["progress"] = wire["fields"]["progress"].clone();
    result["fields"] = fields;
    result
}

#[tokio::test]
async fn delta_receipt_ws_fallback_ack_and_isolation() {
    let Some(mut s) = TestServer::new().await else {
        return;
    };
    let server = Server::new(s.db.clone(), "https://sync.example".into());
    s.app = server.clone().router();
    let a = s.session("perf@example.com", true).await;
    let peer = s.session("perf@example.com", false).await;
    let other = s.session("other-perf@example.com", true).await;
    let auth = a["api_key"].as_str().unwrap();
    let peer_auth = peer["api_key"].as_str().unwrap();
    let start = seed(&s, auth).await;
    let base = start["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|state| state["entity"]["kind"] == "chapter")
        .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = s.app.clone();
    let task = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let mut modern = socket(address, peer_auth, FEATURES).await;
    let mut legacy = socket(address, peer_auth, "").await;
    let mut outsider = socket(address, other["api_key"].as_str().unwrap(), FEATURES).await;
    receive(&mut modern).await;
    receive(&mut legacy).await;
    receive(&mut outsider).await;
    let body = progress(
        2,
        &base["fields"]["progress"]["revision"],
        &start["cursor"],
        &start["library_epoch"],
    );
    let (receipt, compact_bytes) = call(&s, auth, "/api/live/v3/push", &body, FEATURES).await;
    assert_eq!(receipt["states"][0]["delta"], true);
    let frame = receive(&mut modern).await;
    let hint = receive(&mut legacy).await;
    assert_eq!(frame["from_cursor"], start["cursor"]);
    assert_eq!(frame["cursor"], receipt["next_cursor"]);
    assert_eq!(frame["library_epoch"], start["library_epoch"]);
    assert_eq!(frame["changes"], receipt["states"]);
    assert!(hint.get("changes").is_none());
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(50), outsider.next())
            .await
            .is_err()
    );
    let ack_before: i64 = sqlx::query_scalar("SELECT sync_ack FROM devices WHERE id=$1")
        .bind(peer["device_id"].as_str().unwrap())
        .fetch_one(&s.db)
        .await
        .unwrap();
    assert_eq!(ack_before, 0);
    let (replay, full_bytes) = call(&s, auth, "/api/live/v3/push", &body, FEATURES).await;
    assert!(replay["states"][0].get("delta").is_none());
    assert!(compact_bytes < full_bytes);
    assert_eq!(merge(base, &receipt["states"][0]), replay["states"][0]);
    assert_eq!(receipt["acks"], replay["acks"]);
    assert_eq!(receipt["next_cursor"], replay["next_cursor"]);
    let pull = json!({"cursor":start["cursor"],"library_epoch":start["library_epoch"]});
    let (delta, _) = call(&s, peer_auth, "/api/live/v3/pull", &pull, FEATURES).await;
    let (full, _) = call(&s, peer_auth, "/api/live/v3/pull", &pull, "").await;
    assert_eq!(merge(base, &delta["changes"][0]), full["changes"][0]);
    assert_eq!(full["next_cursor"], frame["cursor"]);
    let conflict = progress(3, &json!("0"), &frame["cursor"], &start["library_epoch"]);
    let (conflicted, _) = call(&s, auth, "/api/live/v3/push", &conflict, FEATURES).await;
    assert_eq!(conflicted["acks"][0]["status"], "conflict");
    assert!(conflicted["states"][0].get("delta").is_none());
    let conflict_frame = receive(&mut modern).await;
    assert_eq!(conflict_frame["changes"][0]["delta"], true);
    assert_eq!(
        merge(&full["changes"][0], &conflict_frame["changes"][0]),
        conflicted["states"][0]
    );
    let (catchup, _) = call(&s, peer_auth, "/api/live/v3/pull", &pull, "").await;
    assert_eq!(catchup["changes"], conflicted["states"]);
    let latest = json!({"cursor":catchup["next_cursor"],"library_epoch":start["library_epoch"]});
    let (empty, _) = call(&s, peer_auth, "/api/live/v3/pull", &latest, FEATURES).await;
    assert_eq!(empty["changes"], json!([]));
    let ack_after: i64 = sqlx::query_scalar("SELECT sync_ack FROM devices WHERE id=$1")
        .bind(peer["device_id"].as_str().unwrap())
        .fetch_one(&s.db)
        .await
        .unwrap();
    assert_eq!(
        ack_after,
        conflicted["states"][0]["revision"]
            .as_str()
            .unwrap()
            .parse::<i64>()
            .unwrap()
    );
    call(&s, peer_auth, "/api/live/v3/pull", &pull, "").await;
    let ack_stale: i64 = sqlx::query_scalar("SELECT sync_ack FROM devices WHERE id=$1")
        .bind(peer["device_id"].as_str().unwrap())
        .fetch_one(&s.db)
        .await
        .unwrap();
    assert_eq!(ack_stale, ack_after);
    drop(modern);
    let mut reconnect = socket(address, peer_auth, FEATURES).await;
    assert_eq!(
        receive(&mut reconnect).await["cursor"],
        catchup["next_cursor"]
    );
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
    let closed = tokio::time::timeout(std::time::Duration::from_secs(5), reconnect.next())
        .await
        .unwrap();
    assert!(closed.is_none() || closed.is_some_and(|r| r.is_err() || r.unwrap().is_close()));
    server.close_live("", "");
    let closed = tokio::time::timeout(std::time::Duration::from_secs(5), outsider.next())
        .await
        .unwrap();
    assert!(closed.is_none() || closed.is_some_and(|r| r.is_err() || r.unwrap().is_close()));
    drop(reconnect);
    drop(legacy);
    drop(outsider);
    task.abort();
    let _ = task.await;
    s.close().await;
}

async fn compressed_call(
    s: &TestServer,
    auth: &str,
    path: &str,
    body: &Value,
    features: &str,
) -> (Value, usize, usize) {
    let request = serde_json::to_vec(body).unwrap();
    let (headers, bytes) = s
        .raw(
            "POST",
            path,
            &[
                ("authorization", &format!("Bearer {auth}")),
                ("x-live-sync-features", features),
                ("accept-encoding", "gzip"),
            ],
            request.clone(),
            200,
        )
        .await;
    let raw = if headers.get("content-encoding").is_some_and(|v| v == "gzip") {
        storage::unpack(&bytes, 8 << 20).unwrap()
    } else {
        bytes.clone()
    };
    (
        serde_json::from_slice(&raw).unwrap(),
        request.len() + bytes.len(),
        request.len() + raw.len(),
    )
}

#[tokio::test]
#[ignore = "isolated synthetic HTTP/WS comparison; prints body bytes and latency"]
async fn measured_performance_v1() {
    let samples: usize = std::env::var("PERF_SAMPLES")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(20);
    let modes = std::env::var("PERF_MODES").unwrap_or_else(|_| "legacy,delta,ws".into());
    for mode in modes.split(',') {
        for cadence in [0, 50, 750, -1] {
            let s = TestServer::new().await.expect("TEST_DATABASE_URL required");
            let a = s.session("measurement@example.com", true).await;
            let b = s.session("measurement@example.com", false).await;
            let auth = a["api_key"].as_str().unwrap();
            let peer = b["api_key"].as_str().unwrap();
            let start = seed(&s, auth).await;
            let mut base = start["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|s| s["entity"]["kind"] == "chapter")
                .unwrap()
                .clone();
            let mut cursor = start["cursor"].clone();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let app = s.app.clone();
            let task = tokio::spawn(async move {
                axum::serve(
                    listener,
                    app.into_make_service_with_connect_info::<SocketAddr>(),
                )
                .await
                .unwrap();
            });
            let features = if mode == "legacy" {
                ""
            } else if mode == "delta" {
                "progress_delta_v1,compact_receipt_v1"
            } else {
                FEATURES
            };
            let mut ws = socket(address, peer, features).await;
            receive(&mut ws).await;
            let (mut http_requests, mut body_bytes, mut raw_bytes, mut ws_bytes) = (0, 0, 0, 0);
            let mut latencies = Vec::new();
            let mut push_latencies = Vec::new();
            for sequence in 2..samples + 2 {
                let delay = if cadence < 0 {
                    [0, 0, 10, 50][sequence % 4]
                } else {
                    cadence as u64
                };
                if delay > 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
                }
                let body = progress(
                    sequence,
                    &base["fields"]["progress"]["revision"],
                    &cursor,
                    &start["library_epoch"],
                );
                let began = std::time::Instant::now();
                let push = async {
                    let result =
                        compressed_call(&s, auth, "/api/live/v3/push", &body, features).await;
                    (result, began.elapsed().as_secs_f64() * 1000.)
                };
                let event = async {
                    let result = receive(&mut ws).await;
                    (result, began.elapsed().as_secs_f64() * 1000.)
                };
                let (((receipt, bytes, raw), push_ms), (frame, event_ms)) =
                    tokio::join!(push, event);
                assert_eq!(receipt["acks"][0]["status"], "accepted");
                body_bytes += bytes;
                raw_bytes += raw;
                http_requests += 1;
                ws_bytes += serde_json::to_vec(&frame).unwrap().len();
                push_latencies.push(push_ms);
                if mode == "ws" {
                    assert_eq!(frame["from_cursor"], cursor);
                    base = merge(&base, &frame["changes"][0]);
                    cursor = frame["cursor"].clone();
                    latencies.push(event_ms);
                } else {
                    let pull = json!({"cursor":cursor,"library_epoch":start["library_epoch"]});
                    let (response, bytes, raw) =
                        compressed_call(&s, peer, "/api/live/v3/pull", &pull, features).await;
                    body_bytes += bytes;
                    raw_bytes += raw;
                    http_requests += 1;
                    base = merge(&base, &response["changes"][0]);
                    cursor = response["next_cursor"].clone();
                    latencies.push(began.elapsed().as_secs_f64() * 1000.);
                }
                assert_eq!(base["fields"]["progress"]["value"]["position"], sequence);
                assert_eq!(cursor, receipt["next_cursor"]);
            }
            let (reconcile, bytes, raw) = compressed_call(
                &s,
                peer,
                "/api/live/v3/pull",
                &json!({"cursor":cursor,"library_epoch":start["library_epoch"]}),
                features,
            )
            .await;
            assert_eq!(reconcile["changes"], json!([]));
            http_requests += 1;
            body_bytes += bytes;
            raw_bytes += raw;
            let final_state = s.bootstrap_v3(auth).await;
            assert!(final_state["items"].as_array().unwrap().contains(&base));
            latencies.sort_by(f64::total_cmp);
            push_latencies.sort_by(f64::total_cmp);
            let percentile = |values: &Vec<f64>, p: usize| {
                values[((values.len() * p).div_ceil(100) - 1).min(values.len() - 1)]
            };
            println!(
                "PERF {}",
                json!({"mode":mode,"cadence_ms":cadence,"samples":samples,"http_requests":http_requests,"http_body_bytes":body_bytes,"http_raw_bytes":raw_bytes,"ws_body_bytes":ws_bytes,"delivery_p50_ms":percentile(&latencies,50),"delivery_p95_ms":percentile(&latencies,95),"delivery_p99_ms":percentile(&latencies,99),"push_p95_ms":percentile(&push_latencies,95),"final_state_equal":true})
            );
            drop(ws);
            task.abort();
            let _ = task.await;
            s.close().await;
        }
    }
}
