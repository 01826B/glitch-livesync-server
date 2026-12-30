use super::*;
use std::collections::BTreeMap;

mod cursors;

pub(super) const PULL: &str = "/api/live/v3/pull";
pub(super) const PUSH: &str = "/api/live/v3/push";
const LIMIT: usize = 2 << 20;

pub(super) async fn send(
    s: &TestServer,
    auth: &str,
    path: &str,
    body: &Value,
    features: &str,
) -> Value {
    let headers = [
        ("authorization", &*format!("Bearer {auth}")),
        ("x-live-sync-features", features),
    ];
    let raw = serde_json::to_vec(body).unwrap();
    serde_json::from_slice(&s.raw("POST", path, &headers, raw, 200).await.1).unwrap()
}

pub(super) struct Reader<'a> {
    pub auth: &'a str,
    pub features: &'a str,
    pub epoch: Value,
    pub cursor: Value,
    pub states: BTreeMap<String, Value>,
}
impl<'a> Reader<'a> {
    pub async fn new(s: &TestServer, auth: &'a str, features: &'a str) -> Self {
        let mut reader = Self {
            auth,
            features,
            epoch: json!(""),
            cursor: json!(""),
            states: BTreeMap::new(),
        };
        reader.cursor = reader.snapshot(s).await;
        reader
    }
    pub async fn snapshot(&mut self, s: &TestServer) -> Value {
        let (mut page, mut states) = (json!(""), BTreeMap::new());
        loop {
            let body = json!({"page":page});
            let reply = send(s, self.auth, "/api/live/v3/snapshot", &body, "").await;
            for state in reply["items"].as_array().unwrap() {
                states.insert(state["id"].as_str().unwrap().into(), state.clone());
            }
            page = reply["next_page"].clone();
            self.epoch = reply["library_epoch"].clone();
            if page == "" {
                self.states = states;
                return reply["cursor"].clone();
            }
        }
    }
    pub fn body(&self) -> Value {
        json!({"cursor":self.cursor,"library_epoch":self.epoch})
    }
    pub fn store(&mut self, page: &Value) -> bool {
        self.merge(&page["changes"]);
        self.cursor = page["next_cursor"].clone();
        page["has_more"] == true
    }
    pub fn merge(&mut self, states: &Value) {
        for state in states.as_array().unwrap() {
            let mut state = state.clone();
            let id: String = state["id"].as_str().unwrap().into();
            if state.as_object_mut().unwrap().remove("delta").is_some() {
                let known = &self.states[&id];
                for name in ["generation", "work_generation", "lifecycle_revision"] {
                    assert_eq!(known[name], state[name], "{name}");
                }
                let mut fields = known["fields"].clone();
                for (name, field) in state["fields"].as_object().unwrap() {
                    fields[name] = field.clone();
                }
                state["fields"] = fields;
            }
            self.states.insert(id, state);
        }
    }
    pub async fn page(&mut self, s: &TestServer) -> (Value, bool) {
        let page = send(s, self.auth, PULL, &self.body(), self.features).await;
        let more = self.store(&page);
        (page, more)
    }
    pub async fn finish(&mut self, s: &TestServer) -> usize {
        let mut pages = 1;
        while self.page(s).await.1 {
            pages += 1;
        }
        pages
    }
    pub async fn assert_current(&self, s: &TestServer) {
        let mut server = Reader {
            states: BTreeMap::new(),
            epoch: json!(""),
            cursor: json!(""),
            ..*self
        };
        let cursor = server.snapshot(s).await;
        assert_eq!(self.cursor, cursor);
        assert!(self.states == server.states, "stored states differ");
    }
}
fn chapter(url: &str, field: &str, value: Value) -> Value {
    let mut group = v3_group(group("chapter", url, field, value));
    group["changes"][0]["base_revision"] = json!("0");
    group
}
fn position(n: usize) -> Value {
    json!({"kind":"page","position":n,"total":0})
}
struct Writer<'a> {
    reader: Reader<'a>,
    sequence: usize,
}
impl Writer<'_> {
    async fn write(&mut self, s: &TestServer, mut groups: Vec<Value>) {
        self.reader.finish(s).await;
        for group in &mut groups {
            let url = &group["entity"]["url"];
            let field = group["changes"][0]["field"].as_str().unwrap().to_owned();
            if let Some(state) = self
                .reader
                .states
                .values()
                .find(|state| state["entity"]["url"] == *url)
                && let Some(known) = state["fields"].get(&field)
            {
                group["changes"][0]["base_revision"] = known["revision"].clone();
            }
        }
        self.sequence += 1;
        let mut body = batch(groups, &self.sequence.to_string());
        body["cursor"] = self.reader.cursor.clone();
        body["library_epoch"] = self.reader.epoch.clone();
        let reply = send(s, self.reader.auth, PUSH, &body, "").await;
        for ack in reply["acks"].as_array().unwrap() {
            assert_eq!(ack["status"], "accepted", "{ack}");
        }
    }
}

async fn seeded(s: &TestServer, email: &str) -> (Value, Value) {
    let a = s.session(email, true).await;
    let b = s.session(email, false).await;
    let mut writer = Writer {
        reader: Reader::new(s, a["api_key"].as_str().unwrap(), "").await,
        sequence: 0,
    };
    writer
        .write(
            s,
            vec![v3_group(group("work", "/work", "favorite", json!(true)))],
        )
        .await;
    for start in [0, 500, 1000] {
        writer
            .write(
                s,
                (start..start + 500)
                    .flat_map(|i| {
                        let url = format!("/c{i}");
                        [
                            chapter(&url, "progress", position(1)),
                            chapter(&url, "bookmark", json!(false)),
                        ]
                    })
                    .collect(),
            )
            .await;
    }
    (a, b)
}
async fn long_absence(s: &TestServer, writer: &mut Writer<'_>) {
    writer
        .write(s, vec![chapter("/c0", "bookmark", json!(true))])
        .await;
    for start in [2, 700] {
        writer
            .write(
                s,
                (start..start + 600)
                    .map(|i| chapter(&format!("/c{i}"), "progress", position(2)))
                    .collect(),
            )
            .await;
    }
    writer
        .write(s, vec![chapter("/c0", "progress", position(9))])
        .await;
}

#[tokio::test]
async fn later_pull_pages_keep_fields_changed_before_the_page() {
    let Some(mut s) = TestServer::new().await else {
        return;
    };
    let (a, b) = seeded(&s, "paging@example.com").await;
    let mut writer = Writer {
        reader: Reader::new(&s, a["api_key"].as_str().unwrap(), "").await,
        sequence: 100,
    };
    let auth = b["api_key"].as_str().unwrap();
    let mut readers = vec![
        Reader::new(&s, auth, "").await,
        Reader::new(&s, auth, "progress_delta_v1").await,
        Reader::new(&s, auth, "field_delta_v1").await,
        Reader::new(&s, auth, "progress_delta_v1,field_delta_v1").await,
    ];
    long_absence(&s, &mut writer).await;
    for reader in &mut readers {
        let (first, more) = reader.page(&s).await;
        assert!(more);
        assert_eq!(first["changes"].as_array().unwrap().len(), 1000);
        assert_eq!(
            first["changes"][0].get("delta").is_some(),
            !reader.features.is_empty()
        );
        let retry = reader.body();
        let second = send(&s, auth, PULL, &retry, reader.features).await;
        assert_eq!(
            second,
            send(&s, auth, PULL, &retry, reader.features).await,
            "the same cursor must give the same page"
        );
        s.app = Server::new(s.db.clone(), "https://sync.example".into()).router();
        assert_eq!(
            second,
            send(&s, auth, PULL, &retry, reader.features).await,
            "a restart must not change the page"
        );
        assert!(
            second["changes"]
                .as_array()
                .unwrap()
                .iter()
                .all(|state| state.get("delta").is_none())
        );
        assert!(!reader.store(&second));
        reader.assert_current(&s).await;
    }
    writer
        .write(&s, vec![chapter("/c0", "progress", position(10))])
        .await;
    for reader in &mut readers[1..] {
        let (page, more) = reader.page(&s).await;
        assert!(!more);
        assert_eq!(page["changes"][0]["delta"], true);
        reader.assert_current(&s).await;
    }
    s.close().await;
}

#[tokio::test]
async fn changes_added_between_pull_pages_are_all_received() {
    let Some(s) = TestServer::new().await else {
        return;
    };
    let (a, b) = seeded(&s, "between@example.com").await;
    let mut writer = Writer {
        reader: Reader::new(&s, a["api_key"].as_str().unwrap(), "").await,
        sequence: 100,
    };
    let auth = b["api_key"].as_str().unwrap();
    let mut reader = Reader::new(&s, auth, "progress_delta_v1").await;
    let mut fields = Reader::new(&s, auth, "field_delta_v1").await;
    long_absence(&s, &mut writer).await;
    assert!(reader.page(&s).await.1);
    assert!(fields.page(&s).await.1);
    writer
        .write(
            &s,
            vec![
                chapter("/c2", "bookmark", json!(true)),
                chapter("/c3", "progress", position(5)),
                chapter(
                    "/c1499",
                    "read_state",
                    json!({"read":true,"generation":"1"}),
                ),
            ],
        )
        .await;
    writer
        .write(&s, vec![chapter("/c1499", "progress", position(7))])
        .await;
    let mut push = batch(vec![chapter("/c1", "bookmark", json!(true))], "1");
    push["groups"][0]["changes"][0]["base_revision"] = reader
        .states
        .values()
        .find(|state| state["entity"]["url"] == "/c1")
        .unwrap()["fields"]["bookmark"]["revision"]
        .clone();
    push["cursor"] = reader.cursor.clone();
    push["library_epoch"] = reader.epoch.clone();
    let reply = send(&s, auth, PUSH, &push, "compact_receipt_v1,field_delta_v1").await;
    assert_eq!(reply["acks"][0]["status"], "accepted");
    assert!(reply.get("next_cursor").is_none());
    assert!(reply["states"][0].get("delta").is_none());
    for reader in [&mut reader, &mut fields] {
        reader.finish(&s).await;
        reader.assert_current(&s).await;
    }
    s.close().await;
}

async fn fill(s: &TestServer, account: &str, states: &[Value]) {
    let ids: Vec<&str> = states.iter().map(|v| v["id"].as_str().unwrap()).collect();
    for statement in [
        "DELETE FROM sync_entities WHERE account_id=$1 AND $2::text[] IS NOT NULL AND $3::jsonb[] IS NOT NULL",
        "INSERT INTO sync_entities(account_id,id,state) SELECT $1,id,state FROM unnest($2::text[],$3::jsonb[]) AS v(id,state)",
    ] {
        sqlx::query(statement)
            .bind(account)
            .bind(&ids)
            .bind(states)
            .execute(&s.db)
            .await
            .unwrap();
    }
    sqlx::query("UPDATE sync_accounts SET revision=$2 WHERE account_id=$1")
        .bind(account)
        .bind(states.len() as i64 + 1)
        .execute(&s.db)
        .await
        .unwrap();
}
fn stored(n: usize, padding: usize) -> Value {
    let revision = (n + 1).to_string();
    json!({"id":format!("state-{n:05}"),"entity":{"kind":"category","url":format!("category-{n:05}")},
        "generation":"1","read_generation":"1","revision":revision,"lifecycle_revision":"1","deleted":false,
        "fields":{"metadata":{"revision":revision,"value":{"name":"x".repeat(padding)}}}})
}

#[tokio::test]
async fn pull_pages_split_exactly_at_both_limits() {
    let Some(s) = TestServer::new().await else {
        return;
    };
    let session = s.session("limits@example.com", true).await;
    let (auth, account) = (
        session["api_key"].as_str().unwrap(),
        session["account_id"].as_str().unwrap(),
    );
    let start = Reader::new(&s, auth, "progress_delta_v1").await;
    let check = async |states: &[Value], first: usize| {
        fill(&s, account, states).await;
        let page = send(&s, auth, PULL, &start.body(), start.features).await;
        assert_eq!(page["changes"].as_array().unwrap().len(), first);
        assert_eq!(page["has_more"], first < states.len());
        let mut reader = Reader::new(&s, auth, "progress_delta_v1").await;
        reader.states.clear();
        reader.cursor = start.cursor.clone();
        let pages = reader.finish(&s).await;
        assert_eq!(pages, if first < states.len() { 2 } else { 1 });
        reader.assert_current(&s).await;
    };
    for (count, first) in [(999, 999), (1000, 1000), (1001, 1000)] {
        let states: Vec<Value> = (0..count).map(|n| stored(n, 1)).collect();
        check(&states, first).await;
    }
    let size = |state: &Value| mangayomi_livesync::protocol::go_json(state).unwrap().len();
    for (total, first) in [(LIMIT - 1, 20), (LIMIT, 20), (LIMIT + 1, 19)] {
        let mut states: Vec<Value> = (0..20).map(|n| stored(n, 100_000)).collect();
        let used: usize = states[..19].iter().map(size).sum();
        states[19] = stored(19, total - used - size(&stored(19, 0)));
        assert_eq!(states.iter().map(size).sum::<usize>(), total);
        check(&states, first).await;
    }
    s.close().await;
}
