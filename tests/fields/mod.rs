use super::{
    paging::{PULL, PUSH, Reader, send},
    performance::{Socket, receive, socket},
    *,
};
use std::collections::BTreeMap;

const FEATURES: &str = "compact_receipt_v1,ws_changes_v1,progress_delta_v1,field_delta_v1";

struct Random(u64);
impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}
fn entity(kind: &str, work: usize, n: usize) -> Value {
    match kind {
        "work" => json!({"kind":kind,"source_key":"source","url":format!("/w{work}")}),
        "chapter" => {
            json!({"kind":kind,"source_key":"source","work_url":format!("/w{work}"),"url":format!("/w{work}/c{n}")})
        }
        _ => json!({"kind":"settings","url":"glitch"}),
    }
}
fn find<'a>(states: &'a BTreeMap<String, Value>, entity: &Value) -> Option<&'a Value> {
    states.values().find(|state| state["entity"] == *entity)
}
fn change(reader: &Reader, entity: Value, field: &str, operation: &str, value: Value) -> Value {
    let known = find(&reader.states, &entity);
    let text = |name: &str, missing: &str| {
        known
            .and_then(|state| state[name].as_str())
            .unwrap_or(missing)
            .to_owned()
    };
    let base = if field == "lifecycle" {
        text("lifecycle_revision", "0")
    } else {
        known
            .and_then(|state| state["fields"][field]["revision"].as_str())
            .unwrap_or("0")
            .to_owned()
    };
    let mut group = json!({"entity":entity,"generation":text("generation","1"),
        "changes":[{"id":token(),"field":field,"base_revision":base,"operation":operation,"value":value}]});
    if entity["kind"] == "chapter" {
        let mut parent = entity.clone();
        parent["kind"] = json!("work");
        parent["url"] = parent["work_url"].take();
        parent.as_object_mut().unwrap().remove("work_url");
        let parent = find(&reader.states, &parent).map_or(json!("1"), |s| s["generation"].clone());
        if known.is_some_and(|state| state["work_generation"] != parent) {
            group["generation"] = json!("1");
            group["changes"][0]["base_revision"] = json!("0");
        }
        group["work_generation"] = parent;
    }
    group
}
fn setting(reader: &Reader, name: &str, value: Value) -> Value {
    let field = format!("preference.{name}");
    change(
        reader,
        entity("settings", 0, 0),
        &field,
        "set",
        json!({"value":value}),
    )
}
fn pick(random: &mut Random, reader: &Reader, step: usize) -> Value {
    let (work, n) = (random.below(3), random.below(3));
    let chapter = entity("chapter", work, n);
    let set =
        |entity: Value, field: &str, value: Value| change(reader, entity, field, "set", value);
    let source = random.below(5).to_string();
    match random.below(16) {
        0 => set(
            entity("work", work, 0),
            "favorite",
            json!(step.is_multiple_of(2)),
        ),
        1 => set(
            entity("work", work, 0),
            "metadata",
            json!({"name":format!("name {step}")}),
        ),
        2 => set(
            entity("work", work, 0),
            "history",
            json!({"at":step.to_string()}),
        ),
        3 => change(
            reader,
            entity("work", work, 0),
            "lifecycle",
            "delete",
            Value::Null,
        ),
        4 | 5 => change(
            reader,
            entity("work", work, 0),
            "lifecycle",
            "readd",
            Value::Null,
        ),
        6 => {
            let mut alias = chapter.clone();
            alias["url"] = json!(format!("/alias{step}"));
            change(reader, chapter, "lifecycle", "alias", alias)
        }
        7 => {
            let generation = find(&reader.states, &chapter)
                .map_or(json!("1"), |state| state["read_generation"].clone());
            set(
                chapter,
                "read_state",
                json!({"read":random.below(2) == 0,"generation":generation}),
            )
        }
        8 => set(chapter, "bookmark", json!(step.is_multiple_of(2))),
        9 | 10 => set(
            chapter,
            "progress",
            json!({"kind":"page","position":step,"total":0}),
        ),
        11 => setting(reader, "client.first", json!(step)),
        12 => setting(reader, "client.second", json!({"n":step})),
        13 => setting(
            reader,
            &format!("extension_exit.{source}"),
            json!(format!("node:{step}")),
        ),
        14 => setting(reader, &format!("extension_exit.{source}"), Value::Null),
        _ => setting(
            reader,
            "extension_exit",
            json!({source:format!("node:{step}"),"9":"assistant"}),
        ),
    }
}

async fn listen(s: &TestServer) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let service = s
        .app
        .clone()
        .into_make_service_with_connect_info::<SocketAddr>();
    let task = tokio::spawn(async move { axum::serve(listener, service).await.unwrap() });
    (address, task)
}
async fn follow(socket: &mut Socket, reader: &mut Reader<'_>) -> bool {
    let frame = receive(socket).await;
    let usable = frame.get("changes").is_some() && frame["from_cursor"] == reader.cursor;
    if usable {
        reader.merge(&frame["changes"]);
        reader.cursor = frame["cursor"].clone();
    }
    usable
}

#[tokio::test]
async fn every_reader_matches_the_server_after_random_changes() {
    let Some(mut s) = TestServer::new().await else {
        return;
    };
    s.app = Server::new(s.db.clone(), "https://sync.example".into()).router();
    let mut keys = vec![];
    for n in 0..3 {
        let session = s.session("random@example.com", n == 0).await;
        keys.push(session["api_key"].as_str().unwrap().to_owned());
    }
    let (address, server) = listen(&s).await;
    let mut live = socket(address, &keys[2], FEATURES).await;
    receive(&mut live).await;
    let mut follower = Reader::new(&s, &keys[2], FEATURES).await;
    let mut readers = Vec::new();
    for features in ["", "progress_delta_v1", "field_delta_v1", FEATURES] {
        readers.push(Reader::new(&s, &keys[2], features).await);
    }
    let mut writers = [
        Reader::new(&s, &keys[0], FEATURES).await,
        Reader::new(&s, &keys[1], FEATURES).await,
    ];
    let mut random = Random(0x9e37_79b9_7f4a_7c15);
    let (mut short, mut frames, mut statuses) = (0, 0, BTreeMap::<String, usize>::new());
    for step in 1..=400 {
        let writer = &mut writers[random.below(2)];
        if random.below(3) > 0 {
            writer.finish(&s).await;
        }
        let before = writer.cursor.clone();
        let groups = (0..=random.below(3))
            .map(|_| pick(&mut random, writer, step))
            .fold(Vec::<Value>::new(), |mut all, group| {
                if all.iter().all(|other| {
                    other["entity"] != group["entity"]
                        || other["changes"][0]["field"] != group["changes"][0]["field"]
                }) {
                    all.push(group);
                }
                all
            });
        let mut body = batch(groups, &step.to_string());
        body["cursor"] = before.clone();
        body["library_epoch"] = writer.epoch.clone();
        let reply = send(&s, writer.auth, PUSH, &body, writer.features).await;
        for ack in reply["acks"].as_array().unwrap() {
            let status = ack["status"].as_str().unwrap().to_owned();
            *statuses.entry(status).or_default() += 1;
        }
        for state in reply["states"].as_array().unwrap() {
            short += usize::from(state.get("delta").is_some());
        }
        writer.merge(&reply["states"]);
        if let Some(next) = reply.get("next_cursor") {
            writer.cursor = next.clone();
            writer.assert_current(&s).await;
            if *next != before {
                if follow(&mut live, &mut follower).await {
                    frames += 1;
                } else {
                    follower.finish(&s).await;
                }
                follower.assert_current(&s).await;
            }
        } else {
            writer.finish(&s).await;
            writer.assert_current(&s).await;
            while let Ok(frame) =
                tokio::time::timeout(std::time::Duration::from_millis(20), receive(&mut live)).await
            {
                if frame["from_cursor"] == follower.cursor {
                    follower.merge(&frame["changes"]);
                    follower.cursor = frame["cursor"].clone();
                }
            }
            follower.finish(&s).await;
            follower.assert_current(&s).await;
        }
        for reader in &mut readers {
            if random.below(6) == 0 {
                reader.finish(&s).await;
                reader.assert_current(&s).await;
            }
        }
    }
    assert!(short > 50 && frames > 50, "{short} {frames}");
    for status in ["accepted", "conflict", "stale_deleted"] {
        assert!(statuses.get(status).is_some_and(|n| *n > 5), "{statuses:?}");
    }
    server.abort();
    s.close().await;
}

#[tokio::test]
async fn silently_added_setting_entries_reach_field_readers() {
    let Some(s) = TestServer::new().await else {
        return;
    };
    let a = s.session("seed@example.com", true).await;
    let b = s.session("seed@example.com", false).await;
    let mut writer = Reader::new(&s, a["api_key"].as_str().unwrap(), FEATURES).await;
    for (sequence, name, value) in [
        ("1", "client.first", json!(1)),
        ("2", "extension_exit", json!({"1":"assistant","2":"node:a"})),
    ] {
        let mut body = batch(vec![setting(&writer, name, value)], sequence);
        body["cursor"] = writer.cursor.clone();
        body["library_epoch"] = writer.epoch.clone();
        let reply = send(&s, writer.auth, PUSH, &body, writer.features).await;
        assert_eq!(reply["acks"][0]["status"], "accepted");
        writer.finish(&s).await;
    }
    sqlx::query("UPDATE sync_entities SET state=state #- '{fields,preference.extension_exit.1}' #- '{fields,preference.extension_exit.2}'")
        .execute(&s.db)
        .await
        .unwrap();
    let auth = b["api_key"].as_str().unwrap();
    let mut readers = [
        Reader::new(&s, auth, "").await,
        Reader::new(&s, auth, "field_delta_v1").await,
    ];
    writer.cursor = writer.snapshot(&s).await;
    let mut body = batch(vec![setting(&writer, "client.first", json!(2))], "3");
    body["cursor"] = writer.cursor.clone();
    body["library_epoch"] = writer.epoch.clone();
    let reply = send(&s, writer.auth, PUSH, &body, writer.features).await;
    writer.merge(&reply["states"]);
    writer.cursor = reply["next_cursor"].clone();
    writer.assert_current(&s).await;
    assert!(
        reply["states"][0]["fields"]
            .get("preference.extension_exit.1")
            .is_some()
    );
    for reader in &mut readers {
        reader.finish(&s).await;
        reader.assert_current(&s).await;
    }
    s.close().await;
}

#[tokio::test]
async fn field_replies_retry_as_whole_states_and_old_apps_are_unaffected() {
    let Some(mut s) = TestServer::new().await else {
        return;
    };
    s.app = Server::new(s.db.clone(), "https://sync.example".into()).router();
    let a = s.session("retry-fields@example.com", true).await;
    let b = s.session("retry-fields@example.com", false).await;
    let (auth, peer) = (
        a["api_key"].as_str().unwrap(),
        b["api_key"].as_str().unwrap(),
    );
    let mut first = Reader::new(&s, auth, FEATURES).await;
    let mut second = Reader::new(&s, peer, FEATURES).await;
    let push = async |reader: &mut Reader, sequence: usize, groups: Vec<Value>, features: &str| {
        let mut body = batch(groups, &sequence.to_string());
        body["cursor"] = reader.cursor.clone();
        body["library_epoch"] = reader.epoch.clone();
        let reply = send(&s, reader.auth, PUSH, &body, features).await;
        assert_eq!(reply["acks"][0]["status"], "accepted", "{reply}");
        reader.merge(&reply["states"]);
        if let Some(next) = reply.get("next_cursor") {
            reader.cursor = next.clone();
        } else {
            reader.finish(&s).await;
        }
        (body, reply)
    };
    let groups = vec![
        setting(&first, "client.first", json!(0)),
        setting(&first, "client.second", json!("x".repeat(60_000))),
        setting(&first, "client.third", json!("y".repeat(60_000))),
        setting(&first, "client.fourth", json!("z".repeat(60_000))),
    ];
    push(&mut first, 1, groups, "").await;
    second.finish(&s).await;

    let pairs = [
        ("compact_receipt_v1,field_delta_v1", ""),
        ("", "compact_receipt_v1,field_delta_v1"),
        (
            "compact_receipt_v1,field_delta_v1",
            "compact_receipt_v1,field_delta_v1",
        ),
        ("compact_receipt_v1", "compact_receipt_v1,field_delta_v1"),
    ];
    for (n, (features, again)) in pairs.into_iter().enumerate() {
        let groups = vec![setting(&first, "client.first", json!(n * 10 + 1))];
        let (body, reply) = push(&mut first, n + 2, groups, features).await;
        let state = &reply["states"][0];
        assert_eq!(
            state.get("delta").is_some(),
            features.contains("field_delta_v1")
        );
        let replay = send(&s, auth, PUSH, &body, again).await;
        assert!(replay["states"][0].get("delta").is_none());
        assert_eq!(replay["states"][0]["fields"].as_object().unwrap().len(), 4);
        assert_eq!(replay["acks"], reply["acks"]);
        assert_eq!(replay["next_cursor"], reply["next_cursor"]);
        assert_eq!(replay["states"][0], *first.states.values().next().unwrap());

        second.finish(&s).await;
        let groups = vec![setting(&second, "client.third", json!(n))];
        push(&mut second, n + 1, groups, FEATURES).await;
        let replay = send(&s, auth, PUSH, &body, again).await;
        assert!(replay["states"][0].get("delta").is_none());
        assert_eq!(replay["acks"], reply["acks"]);
        assert_eq!(replay["next_cursor"], reply["next_cursor"]);
        assert_eq!(replay["states"][0], *second.states.values().next().unwrap());
        first.merge(&replay["states"]);
        first.finish(&s).await;
        first.assert_current(&s).await;
        let count: i64 = sqlx::query_scalar("SELECT revision FROM sync_accounts")
            .fetch_one(&s.db)
            .await
            .unwrap();
        assert_eq!(count as usize, 4 + (n + 1) * 2, "a retry applied twice");
    }

    let old = first.body();
    let groups = vec![setting(&second, "client.first", json!("again"))];
    push(&mut second, 9, groups, FEATURES).await;
    let short = send(&s, auth, PULL, &old, "field_delta_v1").await;
    assert_eq!(short["changes"][0]["delta"], true);
    assert_eq!(
        short["changes"][0]["fields"]
            .as_object()
            .unwrap()
            .keys()
            .collect::<Vec<_>>(),
        ["preference.client.first"]
    );
    for features in [
        "",
        "progress_delta_v1",
        "no_such_feature_v9",
        "compact_receipt_v1",
    ] {
        let whole = send(&s, auth, PULL, &old, features).await;
        assert!(whole["changes"][0].get("delta").is_none(), "{features}");
        assert_eq!(whole["changes"][0], *second.states.values().next().unwrap());
        assert_eq!(whole["next_cursor"], short["next_cursor"]);
    }
    s.close().await;
}

#[tokio::test]
async fn a_large_state_is_pushed_live_only_as_changed_fields() {
    let Some(mut s) = TestServer::new().await else {
        return;
    };
    s.app = Server::new(s.db.clone(), "https://sync.example".into()).router();
    let a = s.session("large-live@example.com", true).await;
    let b = s.session("large-live@example.com", false).await;
    let mut writer = Reader::new(&s, a["api_key"].as_str().unwrap(), "").await;
    let peer = b["api_key"].as_str().unwrap();
    let mut body = batch(
        (0..4)
            .map(|n| {
                setting(
                    &writer,
                    &format!("client.v{n}"),
                    json!("x".repeat(20_000 * n)),
                )
            })
            .collect(),
        "1",
    );
    body["cursor"] = writer.cursor.clone();
    body["library_epoch"] = writer.epoch.clone();
    send(&s, writer.auth, PUSH, &body, "").await;
    writer.finish(&s).await;
    let (address, server) = listen(&s).await;
    let mut sockets = Vec::new();
    for features in [
        "",
        "ws_changes_v1",
        "ws_changes_v1,progress_delta_v1",
        "field_delta_v1",
        "ws_changes_v1,field_delta_v1",
    ] {
        let mut live = socket(address, peer, features).await;
        receive(&mut live).await;
        sockets.push(live);
    }
    for (sequence, padding, whole) in [("2", 0, true), ("3", 30_000, false)] {
        let values = [json!(sequence), json!("p".repeat(padding))];
        let mut body = batch(
            vec![
                setting(&writer, "client.v0", values[0].clone()),
                setting(&writer, "client.pad", values[1].clone()),
            ],
            sequence,
        );
        let from = writer.cursor.clone();
        body["cursor"] = from.clone();
        body["library_epoch"] = writer.epoch.clone();
        let reply = send(&s, writer.auth, PUSH, &body, "").await;
        writer.finish(&s).await;
        for (n, live) in sockets.iter_mut().enumerate() {
            let frame = receive(live).await;
            assert_eq!(frame["cursor"], reply["next_cursor"]);
            let expected = match n {
                1 | 2 if whole => Some(5),
                4 => Some(2),
                _ => None,
            };
            let got = frame.get("changes").map(|changes| {
                assert_eq!(frame["from_cursor"], from);
                assert_eq!(changes[0].get("delta").is_some(), n == 4);
                changes[0]["fields"].as_object().unwrap().len()
            });
            assert_eq!(got, expected, "{n}");
        }
    }
    server.abort();
    s.close().await;
}
