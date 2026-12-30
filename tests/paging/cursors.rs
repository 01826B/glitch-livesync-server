use super::*;
use crate::performance::{receive, socket};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use mangayomi_livesync::protocol::Clock;
use sha2::Sha256;
use sqlx::Row;

const FEATURES: &[&str] = &["progress_delta_v1", "field_delta_v1"];

#[derive(Debug, PartialEq)]
enum Mark {
    Complete(i64),
    Partial(i64),
    Missing(i64),
}
fn mark(token: &Value) -> Mark {
    let raw = token.as_str().unwrap().split_once('.').unwrap().0;
    let raw = URL_SAFE_NO_PAD.decode(raw).unwrap();
    let payload: Vec<String> = serde_json::from_slice(&raw).unwrap();
    assert_eq!(payload[2], "cursor-v3");
    let n: i64 = payload[3].parse().unwrap();
    match (raw.starts_with(b"[ "), n >= 1 << 62) {
        (true, false) => Mark::Complete(n),
        (false, true) => Mark::Partial(n - (1 << 62)),
        (false, false) => Mark::Missing(n),
        (true, true) => panic!("a partial cursor is marked complete"),
    }
}
async fn clock(s: &TestServer, account: &str) -> Clock {
    let row = sqlx::query(
        "SELECT epoch,cursor_key,revision,floor FROM sync_accounts WHERE account_id=$1",
    )
    .bind(account)
    .fetch_one(&s.db)
    .await
    .unwrap();
    Clock {
        epoch: row.get("epoch"),
        key: row.get("cursor_key"),
        revision: row.get("revision"),
        floor: row.get("floor"),
    }
}
fn from_0_7_30(c: &Clock, account: &str, revision: i64) -> Value {
    json!(c.sign(account, "cursor-v3", &revision.to_string()))
}
fn from_b46a868(c: &Clock, account: &str, revision: i64) -> Value {
    let raw = format!(
        "{} ]",
        json!([account, c.epoch, "cursor-v3", revision.to_string()])
            .to_string()
            .strip_suffix(']')
            .unwrap()
    );
    let mut mac = Hmac::<Sha256>::new_from_slice(c.key.as_bytes()).unwrap();
    mac.update(raw.as_bytes());
    json!(format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(&raw),
        URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
    ))
}
fn shortened(page: &Value) -> usize {
    let states = page["changes"].as_array().unwrap();
    states.iter().filter(|s| s.get("delta").is_some()).count()
}
fn bookmark(reader: &Reader<'_>, url: &str, sequence: &str, value: bool) -> Value {
    let mut change = chapter(url, "bookmark", json!(value));
    change["changes"][0]["base_revision"] = reader
        .states
        .values()
        .find(|state| state["entity"]["url"] == url)
        .unwrap()["fields"]["bookmark"]["revision"]
        .clone();
    let mut body = batch(vec![change], sequence);
    body["cursor"] = reader.cursor.clone();
    body["library_epoch"] = reader.epoch.clone();
    body
}

#[tokio::test]
async fn every_cursor_says_whether_all_changes_were_received() {
    let Some(s) = TestServer::new().await else {
        return;
    };
    let (a, b) = seeded(&s, "marks@example.com").await;
    let account = a["account_id"].as_str().unwrap();
    let auth = b["api_key"].as_str().unwrap();
    let mut writer = Writer {
        reader: Reader::new(&s, a["api_key"].as_str().unwrap(), "").await,
        sequence: 100,
    };
    let first = s.snapshot(auth).await;
    assert_ne!(first["next_page"], "");
    assert_eq!(first["cursor"], "");
    let now = clock(&s, account).await.revision;
    let mut reader = Reader::new(&s, auth, FEATURES[0]).await;
    assert_eq!(mark(&reader.cursor), Mark::Complete(now));
    let unchanged = send(&s, auth, PULL, &reader.body(), FEATURES[0]).await;
    assert_eq!(mark(&unchanged["next_cursor"]), Mark::Complete(now));

    long_absence(&s, &mut writer).await;
    let c = clock(&s, account).await;
    let (_, more) = reader.page(&s).await;
    assert!(more);
    let Mark::Partial(next) = mark(&reader.cursor) else {
        panic!("a cursor with more to receive must be partial");
    };
    assert!(next < c.revision);
    let read = c.verify(account, "cursor-v3", reader.cursor.as_str().unwrap());
    assert!(
        read.unwrap().parse::<i64>().unwrap() > c.revision,
        "0.7.30 must answer cursor_expired"
    );
    let early = bookmark(&reader, "/c5", "1", true);
    let reply = send(&s, auth, PUSH, &early, "compact_receipt_v1").await;
    assert_eq!(reply["acks"][0]["status"], "accepted");
    assert!(reply.get("next_cursor").is_none());
    assert!(reply["states"][0].get("delta").is_none());
    reader.finish(&s).await;
    reader.assert_current(&s).await;
    let now = clock(&s, account).await.revision;
    assert_eq!(mark(&reader.cursor), Mark::Complete(now));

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
    let writer_auth = a["api_key"].as_str().unwrap();
    let mut live = socket(address, writer_auth, "ws_changes_v1,progress_delta_v1").await;
    let ready = receive(&mut live).await;
    assert_eq!(ready["cursor"], reader.cursor);

    let body = bookmark(&reader, "/c6", "2", true);
    let reply = send(&s, auth, PUSH, &body, "compact_receipt_v1").await;
    assert_eq!(mark(&reply["next_cursor"]), Mark::Complete(now + 1));
    let replay = send(&s, auth, PUSH, &body, "compact_receipt_v1").await;
    assert_eq!(replay["next_cursor"], reply["next_cursor"]);
    let changed = receive(&mut live).await;
    assert_eq!(changed["from_cursor"], reader.cursor);
    assert_eq!(changed["cursor"], reply["next_cursor"]);

    let removed = json!({"library_epoch":reader.epoch,"source_key":"source","url":"/work"});
    s.call("DELETE", "/api/live/v3/works", writer_auth, removed, 200)
        .await;
    let changed = receive(&mut live).await;
    assert_eq!(mark(&changed["cursor"]), Mark::Complete(now + 2));
    assert!(changed.get("changes").is_none());

    let id = token();
    s.replace(writer_auth, json!({"id":id,"action":"begin"}), 200)
        .await;
    let mut part = batch(vec![group("work", "/new", "favorite", json!(true))], "1");
    part["cursor"] = json!("");
    s.replace(
        writer_auth,
        json!({"id":id,"action":"upload","part":0,"batch":part}),
        200,
    )
    .await;
    s.replace(
        writer_auth,
        json!({"id":id,"action":"commit","count":1}),
        200,
    )
    .await;
    let changed = receive(&mut live).await;
    let now = clock(&s, account).await.revision;
    assert_eq!(mark(&changed["cursor"]), Mark::Complete(now));
    assert!(changed.get("changes").is_none());
    task.abort();
    s.close().await;
}

#[tokio::test]
async fn cursors_without_a_mark_get_whole_states() {
    let Some(s) = TestServer::new().await else {
        return;
    };
    let (a, b) = seeded(&s, "unmarked@example.com").await;
    let account = a["account_id"].as_str().unwrap();
    let auth = b["api_key"].as_str().unwrap();
    let mut writer = Writer {
        reader: Reader::new(&s, a["api_key"].as_str().unwrap(), "").await,
        sequence: 100,
    };
    let mut readers = Vec::new();
    for issue in [from_0_7_30, from_b46a868] {
        for features in FEATURES {
            readers.push((issue, Reader::new(&s, auth, features).await));
        }
    }
    long_absence(&s, &mut writer).await;
    for (issue, reader) in &mut readers {
        let (first, more) = reader.page(&s).await;
        assert!(more && shortened(&first) > 0);
        let Mark::Partial(next) = mark(&reader.cursor) else {
            panic!("a cursor with more to receive must be partial");
        };
        reader.cursor = issue(&clock(&s, account).await, account, next);
        assert_eq!(mark(&reader.cursor), Mark::Missing(next));
        let (second, more) = reader.page(&s).await;
        assert!(!more);
        assert_eq!(shortened(&second), 0);
        reader.assert_current(&s).await;
    }

    let c = clock(&s, account).await;
    for (issue, reader) in &mut readers {
        reader.cursor = issue(&c, account, c.revision);
        let (page, more) = reader.page(&s).await;
        assert!(!more && page["changes"].as_array().unwrap().is_empty());
        assert_eq!(mark(&reader.cursor), Mark::Complete(c.revision));
        reader.cursor = issue(&c, account, c.revision);
    }
    for expected in [0, 1] {
        writer
            .write(
                &s,
                vec![chapter("/c0", "progress", position(10 + expected))],
            )
            .await;
        for (_, reader) in &mut readers {
            let (page, more) = reader.page(&s).await;
            assert!(!more);
            assert_eq!(page["changes"].as_array().unwrap().len(), 1);
            assert_eq!(shortened(&page), expected);
            reader.assert_current(&s).await;
        }
    }
    s.close().await;
}

#[tokio::test]
async fn receipts_written_by_0_7_30_keep_their_unmarked_cursor() {
    let Some(s) = TestServer::new().await else {
        return;
    };
    let (a, b) = seeded(&s, "receipt@example.com").await;
    let account = a["account_id"].as_str().unwrap();
    let auth = b["api_key"].as_str().unwrap();
    let mut writer = Writer {
        reader: Reader::new(&s, a["api_key"].as_str().unwrap(), "").await,
        sequence: 100,
    };
    let mut reader = Reader::new(&s, auth, FEATURES[0]).await;
    let body = bookmark(&reader, "/c1", "1", true);
    let mut receipt = send(&s, auth, PUSH, &body, "").await;
    let c = clock(&s, account).await;
    receipt.as_object_mut().unwrap().remove("states");
    receipt["next_cursor"] = from_0_7_30(&c, account, c.revision);
    let raw = mangayomi_livesync::protocol::go_json(&receipt).unwrap();
    sqlx::query("UPDATE sync_receipts_v3 SET receipt=$2 WHERE device_id=$1")
        .bind(b["device_id"].as_str().unwrap())
        .bind(storage::pack(&raw).unwrap())
        .execute(&s.db)
        .await
        .unwrap();
    let replay = send(&s, auth, PUSH, &body, "compact_receipt_v1").await;
    assert_eq!(replay["next_cursor"], receipt["next_cursor"]);
    reader.merge(&replay["states"]);
    reader.cursor = replay["next_cursor"].clone();
    writer
        .write(&s, vec![chapter("/c1", "progress", position(3))])
        .await;
    let (page, _) = reader.page(&s).await;
    assert_eq!(shortened(&page), 0);
    reader.assert_current(&s).await;
    s.close().await;
}
