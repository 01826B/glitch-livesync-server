use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::signature::{Ed25519KeyPair, KeyPair};
mod known;
mod reset;
mod reset_passkey;

fn enc(n: u8, len: usize) -> String {
    URL_SAFE_NO_PAD.encode(vec![n; len])
}
fn pair(n: u8) -> Ed25519KeyPair {
    Ed25519KeyPair::from_seed_unchecked(&[n; 32]).unwrap()
}
fn sign(key: &Ed25519KeyPair, v: Value) -> String {
    URL_SAFE_NO_PAD.encode(key.sign(&serde_json::to_vec(&v).unwrap()).as_ref())
}
fn commit(
    key: &Ed25519KeyPair,
    signer: &Ed25519KeyPair,
    device: &str,
    generation: i64,
    version: i64,
    legacy: Value,
) -> Value {
    let vk = URL_SAFE_NO_PAD.encode(key.public_key().as_ref());
    let vault = enc(version as u8, 40);
    let recovery = enc(generation as u8, 60);
    let signature = sign(
        signer,
        json!([
            "e2ee_fresh_v1",
            "owner",
            device,
            "commit",
            generation,
            version,
            vk,
            vault,
            recovery,
            legacy
        ]),
    );
    json!({"generation":generation,"version":version,"verify_key":vk,"vault":vault,"recovery":recovery,"legacy":legacy,"signature":signature})
}
async fn seed(s: &TestServer, account: &str, device: &str) -> String {
    let auth = token();
    sqlx::query(
        "INSERT INTO accounts(id,email,password_hash) VALUES($1,$1,'') ON CONFLICT DO NOTHING",
    )
    .bind(account)
    .execute(&s.db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO devices(id,account_id,name,access_hash,refresh_hash,access_expires,refresh_expires,expires_at) VALUES($1,$2,'test',$3,$4,now()+interval '1 hour',now()+interval '1 day',now()+interval '1 day')")
        .bind(device).bind(account).bind(mangayomi_livesync::protocol::digest(&auth)).bind(mangayomi_livesync::protocol::digest(token())).execute(&s.db).await.unwrap();
    auth
}
async fn call(s: &TestServer, auth: &str, action: &str, b: Value, status: u16) -> Value {
    s.call(
        "POST",
        &format!("/api/live/v3/e2ee-fresh/{action}"),
        auth,
        b,
        status,
    )
    .await
}
async fn status(s: &TestServer, auth: &str, action: &str, b: Value) -> u16 {
    let mut request = Request::builder()
        .method("POST")
        .uri(format!("/api/live/v3/e2ee-fresh/{action}"))
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {auth}"))
        .body(Body::from(serde_json::to_vec(&b).unwrap()))
        .unwrap();
    request.extensions_mut().insert(ConnectInfo(
        "127.0.0.1:12345".parse::<SocketAddr>().unwrap(),
    ));
    s.app
        .clone()
        .oneshot(request)
        .await
        .unwrap()
        .status()
        .as_u16()
}

fn sas_request(n: u8, device: &str) -> (Value, Value) {
    let expires = chrono::Utc::now().timestamp() + 290;
    let nonce = enc(n, 32);
    let vk = URL_SAFE_NO_PAD.encode(pair(1).public_key().as_ref());
    let start = json!([
        "e2ee_fresh_v1",
        "https://sync.example",
        "owner",
        "request",
        1,
        vk,
        device,
        nonce,
        expires
    ]);
    let id = URL_SAFE_NO_PAD.encode(mangayomi_livesync::protocol::digest(
        serde_json::to_vec(&start).unwrap(),
    ));
    (
        json!({"id":id,"generation":1,"server":"https://sync.example","device_id":device,"nonce":nonce,"expires":expires}),
        start,
    )
}

fn challenge(request: &Value, start: &Value, signer: &str, public: &str) -> Value {
    let commitment = URL_SAFE_NO_PAD.encode(mangayomi_livesync::protocol::digest(
        [public.as_bytes(), &serde_json::to_vec(start).unwrap()].concat(),
    ));
    let nonce = enc(90, 32);
    let signature = sign(
        &pair(1),
        json!([
            "e2ee_fresh_v1",
            "owner",
            signer,
            "challenge",
            1,
            request["id"],
            commitment,
            nonce
        ]),
    );
    json!({"id":request["id"],"generation":1,"commitment":commitment,"nonce":nonce,"signature":signature})
}

fn decision(id: &Value, signer: &str, action: &str) -> Value {
    let mut b = json!({"id":id,"generation":1});
    let message = if action == "approve" {
        b["public_key"] = json!(enc(10, 32));
        b["box"] = json!(enc(11, 48));
        json!([
            "e2ee_fresh_v1",
            "owner",
            signer,
            action,
            1,
            id,
            b["public_key"],
            b["box"]
        ])
    } else {
        json!(["e2ee_fresh_v1", "owner", signer, action, 1, id])
    };
    b["signature"] = json!(sign(&pair(1), message));
    b
}

async fn register(s: &TestServer, auth: &str) {
    call(
        s,
        auth,
        "commit",
        commit(&pair(1), &pair(1), "a", 1, 1, json!([])),
        200,
    )
    .await;
}

async fn stages(s: &TestServer, a: &str, b: &str, request: &Value, start: &Value, through: usize) {
    let id = &request["id"];
    let steps = [
        (a, "challenge", challenge(request, start, "a", &enc(20, 32))),
        (
            b,
            "reveal",
            json!({"id":id,"generation":1,"public_key":enc(21,32)}),
        ),
        (
            a,
            "answer",
            json!({"id":id,"generation":1,"public_key":enc(20,32),"mac":enc(22,32)}),
        ),
        (
            b,
            "confirm",
            json!({"id":id,"generation":1,"mac":enc(23,32)}),
        ),
    ];
    for (auth, action, body) in steps.into_iter().take(through) {
        call(s, auth, action, body.clone(), 200).await;
        call(s, auth, action, body, 200).await;
    }
}

#[test]
fn shared_app_signatures_and_sas_derivation() {
    let vectors: Value = serde_json::from_str(include_str!("../e2ee-vectors.json")).unwrap();
    for v in vectors.as_array().unwrap() {
        mangayomi_livesync::e2ee::verify(
            v["verify_key"].as_str().unwrap(),
            v["signature"].as_str().unwrap(),
            v["message"].as_str().unwrap().as_bytes(),
        )
        .unwrap();
    }
    let v: Value = serde_json::from_str(include_str!("../e2ee-sas-vectors.json")).unwrap();
    let raw = |name: &str| URL_SAFE_NO_PAD.decode(v[name].as_str().unwrap()).unwrap();
    let digest = mangayomi_livesync::protocol::digest;
    let start = serde_json::to_vec(&v["start"]).unwrap();
    assert_eq!(URL_SAFE_NO_PAD.encode(digest(&start)), v["id"]);
    let transcript = v["transcript"].as_array().unwrap();
    assert_eq!(
        URL_SAFE_NO_PAD.encode(digest(
            &[transcript[14].as_str().unwrap().as_bytes(), &start].concat()
        )),
        v["challenge"][6]
    );
    mangayomi_livesync::e2ee::verify(
        v["start"][5].as_str().unwrap(),
        v["signature"].as_str().unwrap(),
        &serde_json::to_vec(&v["challenge"]).unwrap(),
    )
    .unwrap();
    let requester = openssl::pkey::PKey::private_key_from_raw_bytes(
        &raw("request_private"),
        openssl::pkey::Id::X25519,
    )
    .unwrap();
    let responder = openssl::pkey::PKey::private_key_from_raw_bytes(
        &raw("answer_private"),
        openssl::pkey::Id::X25519,
    )
    .unwrap();
    assert_eq!(
        URL_SAFE_NO_PAD.encode(requester.raw_public_key().unwrap()),
        transcript[13]
    );
    assert_eq!(
        URL_SAFE_NO_PAD.encode(responder.raw_public_key().unwrap()),
        transcript[14]
    );
    let mut deriver = openssl::derive::Deriver::new(&requester).unwrap();
    deriver.set_peer(&responder).unwrap();
    let dh = deriver.derive_to_vec().unwrap();
    assert_eq!(dh, raw("dh"));
    let hmac = |key: &[u8], bytes: &[u8]| {
        ring::hmac::sign(&ring::hmac::Key::new(ring::hmac::HMAC_SHA256, key), bytes)
            .as_ref()
            .to_vec()
    };
    let prk = hmac(&[0; 32], &dh);
    for label in ["sas", "psk", "answer", "confirm"] {
        let mut info = vec![json!(label)];
        info.extend(transcript.iter().cloned());
        let mut info = serde_json::to_vec(&info).unwrap();
        info.push(1);
        let derived = hmac(&prk, &info);
        if label == "sas" {
            assert_eq!(
                format!(
                    "{:06}",
                    u32::from_be_bytes(derived[..4].try_into().unwrap()) % 1_000_000
                ),
                v[label]
            );
        } else if label == "psk" {
            assert_eq!(URL_SAFE_NO_PAD.encode(derived), v[label]);
        } else {
            assert_eq!(
                URL_SAFE_NO_PAD.encode(hmac(
                    &derived,
                    &serde_json::to_vec(&v["transcript"]).unwrap()
                )),
                v[label]
            );
        }
    }
}

#[tokio::test]
async fn registration_preserves_legacy_and_vault_cas_recovery_rotation() {
    let Some(s) = TestServer::new().await else {
        return;
    };
    let a = seed(&s, "owner", "a").await;
    let b = seed(&s, "owner", "b").await;
    let field = "preference.client.e2ee.assistant";
    let legacy = json!({"entity":{"kind":"settings","url":"glitch"},"fields":{field:{"revision":"7","value":{"value":"ciphertext"}}}});
    sqlx::query("INSERT INTO sync_entities(account_id,id,state) VALUES('owner','legacy',$1)")
        .bind(&legacy)
        .execute(&s.db)
        .await
        .unwrap();
    let initial = commit(&pair(1), &pair(1), "a", 1, 1, json!([]));
    for (name, value) in [
        ("verify_key", enc(1, 31)),
        ("verify_key", enc(1, 33)),
        ("vault", enc(1, 27)),
        ("vault", enc(1, 65537)),
        ("recovery", enc(1, 59)),
        ("recovery", enc(1, 61)),
        ("signature", enc(1, 63)),
    ] {
        let mut malformed = initial.clone();
        malformed[name] = json!(value);
        call(&s, &a, "commit", malformed, 400).await;
    }
    call(
        &s,
        &a,
        "commit",
        commit(&pair(1), &pair(1), "a", 1, 1, json!([[field, "7"]])),
        400,
    )
    .await;
    let (x, y) = tokio::join!(
        status(&s, &a, "commit", initial.clone()),
        status(&s, &a, "commit", initial)
    );
    let mut results = [x, y];
    results.sort();
    assert_eq!(results, [200, 409]);
    assert!(
        call(&s, &a, "state", json!({}), 200)
            .await
            .get("legacy")
            .is_none()
    );
    let update = commit(&pair(1), &pair(1), "a", 1, 2, json!([]));
    call(&s, &b, "commit", update.clone(), 403).await;
    let (x, y) = tokio::join!(
        status(&s, &a, "commit", update.clone()),
        status(&s, &a, "commit", update)
    );
    let mut results = [x, y];
    results.sort();
    assert_eq!(results, [200, 409]);
    let (request, start) = sas_request(1, "b");
    call(&s, &b, "request", request.clone(), 200).await;
    stages(&s, &a, &b, &request, &start, 4).await;
    call(
        &s,
        &a,
        "commit",
        commit(&pair(1), &pair(1), "a", 2, 3, json!([])),
        409,
    )
    .await;
    call(
        &s,
        &a,
        "commit",
        commit(&pair(2), &pair(1), "a", 2, 3, json!([])),
        200,
    )
    .await;
    call(
        &s,
        &a,
        "approve",
        decision(&request["id"], "a", "approve"),
        409,
    )
    .await;
    call(
        &s,
        &a,
        "commit",
        commit(&pair(2), &pair(1), "a", 2, 4, json!([])),
        403,
    )
    .await;
    call(
        &s,
        &b,
        "commit",
        commit(&pair(2), &pair(2), "b", 2, 4, json!([])),
        200,
    )
    .await;
    let stored: Value = sqlx::query_scalar("SELECT state FROM sync_entities WHERE id='legacy'")
        .fetch_one(&s.db)
        .await
        .unwrap();
    assert_eq!(stored, legacy);
    s.close().await;
}

#[tokio::test]
async fn sas_order_binding_retries_commitment_and_approval() {
    let Some(s) = TestServer::new().await else {
        return;
    };
    let a = seed(&s, "owner", "a").await;
    let b = seed(&s, "owner", "b").await;
    let c = seed(&s, "owner", "c").await;
    let other = seed(&s, "other", "other").await;
    register(&s, &a).await;
    call(&s,&b,"request",json!({"id":enc(1,32),"generation":1,"public_key":enc(2,32),"device_id":"b","expires":chrono::Utc::now().timestamp()+290}),400).await;
    let (request, start) = sas_request(1, "b");
    let id = &request["id"];
    call(&s, &b, "request", request.clone(), 200).await;
    call(&s, &b, "request", request.clone(), 200).await;
    let approve = decision(id, "a", "approve");
    call(&s, &a, "approve", approve.clone(), 409).await;
    let reveal = json!({"id":id,"generation":1,"public_key":enc(21,32)});
    call(&s, &b, "reveal", reveal.clone(), 409).await;
    let good = challenge(&request, &start, "a", &enc(20, 32));
    let mut bad = good.clone();
    bad["nonce"] = json!(enc(1, 32));
    call(&s, &a, "challenge", bad, 403).await;
    call(&s, &other, "challenge", good.clone(), 409).await;
    call(&s, &a, "challenge", good.clone(), 200).await;
    call(
        &s,
        &c,
        "challenge",
        challenge(&request, &start, "c", &enc(20, 32)),
        403,
    )
    .await;
    call(
        &s,
        &a,
        "challenge",
        challenge(&request, &start, "a", &enc(22, 32)),
        409,
    )
    .await;
    call(&s, &a, "reveal", reveal.clone(), 403).await;
    call(&s, &b, "reveal", reveal.clone(), 200).await;
    let mut bad = reveal;
    bad["public_key"] = json!(enc(22, 32));
    call(&s, &b, "reveal", bad, 409).await;
    let answer = json!({"id":id,"generation":1,"public_key":enc(20,32),"mac":enc(22,32)});
    call(&s, &c, "answer", answer.clone(), 403).await;
    let mut bad = answer.clone();
    bad["public_key"] = json!(enc(99, 32));
    call(&s, &a, "answer", bad, 409).await;
    call(&s, &a, "answer", answer, 200).await;
    call(&s, &a, "approve", approve.clone(), 409).await;
    call(
        &s,
        &b,
        "confirm",
        json!({"id":id,"generation":1,"mac":enc(23,32)}),
        200,
    )
    .await;
    stages(&s, &a, &b, &request, &start, 4).await;
    call(&s, &c, "approve", decision(id, "c", "approve"), 403).await;
    let mut bad = approve.clone();
    bad["box"] = json!(enc(12, 48));
    call(&s, &a, "approve", bad, 403).await;
    call(&s, &a, "approve", approve.clone(), 200).await;
    call(&s, &a, "approve", approve, 409).await;
    call(&s, &b, "request", request.clone(), 409).await;
    assert_eq!(
        call(&s, &a, "state", json!({}), 200).await["approvals"],
        json!([])
    );
    assert_eq!(
        call(&s, &b, "state", json!({}), 200).await["approvals"][0]["id"],
        *id
    );
    s.close().await;
}

#[tokio::test]
async fn sas_cancel_reject_at_every_stage_and_approval_race() {
    let Some(s) = TestServer::new().await else {
        return;
    };
    let a = seed(&s, "owner", "a").await;
    let b = seed(&s, "owner", "b").await;
    register(&s, &a).await;
    for through in 0..=4 {
        for reject in [false, true] {
            let (request, start) = sas_request((through * 2 + reject as usize) as u8, "b");
            let id = &request["id"];
            call(&s, &b, "request", request.clone(), 200).await;
            stages(&s, &a, &b, &request, &start, through).await;
            if reject {
                call(&s, &a, "reject", decision(id, "a", "reject"), 200).await;
            } else {
                call(&s, &b, "cancel", json!({"id":id,"generation":1}), 200).await;
            }
            call(&s, &a, "approve", decision(id, "a", "approve"), 409).await;
            call(
                &s,
                &a,
                "challenge",
                challenge(&request, &start, "a", &enc(20, 32)),
                409,
            )
            .await;
            call(&s, &b, "request", request.clone(), 409).await;
        }
    }
    let (request, start) = sas_request(99, "b");
    let id = &request["id"];
    call(&s, &b, "request", request.clone(), 200).await;
    stages(&s, &a, &b, &request, &start, 4).await;
    let (x, y) = tokio::join!(
        status(&s, &a, "approve", decision(id, "a", "approve")),
        status(&s, &b, "cancel", json!({"id":id,"generation":1}))
    );
    let mut results = [x, y];
    results.sort();
    assert_eq!(results, [200, 409]);
    s.close().await;
}

#[tokio::test]
async fn sas_sessions_expiry_old_requests_and_capacity() {
    let Some(s) = TestServer::new().await else {
        return;
    };
    let a = seed(&s, "owner", "a").await;
    let b = seed(&s, "owner", "b").await;
    register(&s, &a).await;
    sqlx::query("INSERT INTO e2ee_fresh_requests(account_id,id,generation,device_id,session_hash,device_key,expires,public_key) VALUES('owner',$1,1,'b',$2,false,$3,$4)")
        .bind(enc(1,32)).bind(mangayomi_livesync::protocol::digest(&b)).bind(chrono::Utc::now().timestamp()+290).bind(enc(2,32)).execute(&s.db).await.unwrap();
    assert_eq!(
        call(&s, &a, "state", json!({}), 200).await["requests"],
        json!([])
    );
    call(
        &s,
        &a,
        "approve",
        decision(&json!(enc(1, 32)), "a", "approve"),
        409,
    )
    .await;
    let (request, start) = sas_request(2, "b");
    let id = &request["id"];
    call(&s, &b, "request", request.clone(), 200).await;
    stages(&s, &a, &b, &request, &start, 4).await;
    let replacement = token();
    sqlx::query("UPDATE devices SET access_hash=$1 WHERE id='a'")
        .bind(mangayomi_livesync::protocol::digest(&replacement))
        .execute(&s.db)
        .await
        .unwrap();
    call(
        &s,
        &replacement,
        "approve",
        decision(id, "a", "approve"),
        409,
    )
    .await;
    assert_eq!(
        call(&s, &b, "state", json!({}), 200).await["requests"],
        json!([])
    );
    let api = format!("ls2_{}", token());
    sqlx::query("UPDATE devices SET api_hash=$1 WHERE id='b'")
        .bind(mangayomi_livesync::protocol::digest(&api))
        .execute(&s.db)
        .await
        .unwrap();
    let (request, start) = sas_request(3, "b");
    let id = &request["id"];
    call(&s, &api, "request", request.clone(), 200).await;
    stages(&s, &replacement, &api, &request, &start, 4).await;
    sqlx::query("UPDATE devices SET api_hash=$1 WHERE id='b'")
        .bind(mangayomi_livesync::protocol::digest(token()))
        .execute(&s.db)
        .await
        .unwrap();
    call(
        &s,
        &replacement,
        "approve",
        decision(id, "a", "approve"),
        409,
    )
    .await;
    sqlx::query("UPDATE e2ee_fresh_requests SET expires=0")
        .execute(&s.db)
        .await
        .unwrap();
    call(&s, &b, "request", request.clone(), 409).await;
    for n in 10..110 {
        let (request, _) = sas_request(n, "b");
        call(&s, &b, "request", request, 200).await;
    }
    let (request, _) = sas_request(110, "b");
    call(&s, &b, "request", request, 429).await;
    s.close().await;
}

#[tokio::test]
async fn legacy_push_pull_snapshot_saved_receipt_and_replacement_are_closed() {
    let Some(s) = TestServer::new().await else {
        return;
    };
    let a = seed(&s, "owner", "a").await;
    sqlx::query("INSERT INTO e2ee_vaults(account_id,generation,version,verify_key,vault,recovery) VALUES('owner',8,9,'old-key','old-vault','old-recovery')")
        .execute(&s.db).await.unwrap();
    sqlx::query("DELETE FROM e2ee_vaults WHERE account_id='owner'")
        .execute(&s.db)
        .await
        .unwrap();
    for action in [
        "state",
        "request",
        "challenge",
        "reveal",
        "answer",
        "confirm",
        "approve",
        "reject",
        "cancel",
        "commit",
    ] {
        s.call(
            "POST",
            &format!("/api/live/v3/e2ee/{action}"),
            &a,
            json!({}),
            410,
        )
        .await;
    }
    let start = s.bootstrap_v3(&a).await;
    let field = "preference.client.e2ee.assistant";
    let normal = "preference.client.future_setting";
    let setting = |name: &str, value: &str| {
        v3_group(group("settings", "glitch", name, json!({"value":value})))
    };
    let first = batch(vec![setting(normal, "ordinary")], "1");
    s.push_v3(&a, first.clone(), &start, 200).await;
    let old = json!({"revision":"1","value":{"value":"preserved-ciphertext"}});
    sqlx::query("UPDATE sync_entities SET state=jsonb_set(state,ARRAY['fields',$1],$2) WHERE account_id='owner'").bind(field).bind(&old).execute(&s.db).await.unwrap();
    let preserved: Value =
        sqlx::query_scalar("SELECT state FROM sync_entities WHERE account_id='owner'")
            .fetch_one(&s.db)
            .await
            .unwrap();
    let clean = |value: &Value| {
        assert!(!value.to_string().contains("preserved-ciphertext"));
        assert!(!value.to_string().contains(field));
    };
    clean(&s.snapshot(&a).await);
    clean(&s.push_v3(&a, first.clone(), &start, 200).await);
    let (_, packed) = s
        .raw(
            "POST",
            "/api/live/v3/snapshot",
            &[
                ("authorization", &format!("Bearer {a}")),
                ("accept-encoding", "gzip"),
            ],
            b"{}".to_vec(),
            200,
        )
        .await;
    let raw = storage::unpack(&packed, 8 << 20).unwrap();
    clean(&serde_json::from_slice(&raw).unwrap());
    let pulled = s
        .call(
            "POST",
            "/api/live/v3/pull",
            &a,
            json!({"cursor":start["cursor"]}),
            200,
        )
        .await;
    clean(&pulled);
    let mut mixed = setting(field, "forbidden");
    mixed["changes"].as_array_mut().unwrap().extend(
        setting(normal, "ordinary-2")["changes"]
            .as_array()
            .unwrap()
            .iter()
            .cloned(),
    );
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::{connect_async, tungstenite::client::IntoClientRequest};
    let peer = seed(&s, "owner", "peer").await;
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
    let mut request = format!("ws://{address}/api/live/v3/events")
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("authorization", format!("Bearer {peer}").parse().unwrap());
    request
        .headers_mut()
        .insert("x-live-sync-features", "ws_changes_v1".parse().unwrap());
    let (mut socket, _) = connect_async(request).await.unwrap();
    let ready = socket.next().await.unwrap().unwrap();
    clean(&serde_json::from_str(ready.to_text().unwrap()).unwrap());
    let blocked = batch(vec![mixed], "2");
    let (response, _) = tokio::join!(
        s.push_v3(&a, blocked.clone(), &start, 200),
        status(
            &s,
            &a,
            "commit",
            commit(&pair(1), &pair(1), "a", 1, 1, json!([]))
        )
    );
    assert_eq!(response["acks"][0]["reason"], "e2ee_sas_required");
    assert_eq!(response["acks"][1]["status"], "accepted");
    clean(&response);
    loop {
        let frame = tokio::time::timeout(std::time::Duration::from_secs(5), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if frame.is_ping() {
            socket.flush().await.unwrap();
            continue;
        }
        let frame: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
        clean(&frame);
        assert!(frame.get("changes").is_some());
        break;
    }
    socket.close(None).await.unwrap();
    task.abort();
    let saved: Vec<u8> =
        sqlx::query_scalar("SELECT receipt FROM sync_receipts_v3 WHERE device_id='a'")
            .fetch_one(&s.db)
            .await
            .unwrap();
    let mut saved: Value =
        serde_json::from_slice(&storage::unpack(&saved, 1 << 20).unwrap()).unwrap();
    saved["acks"][0]["status"] = json!("accepted");
    saved["acks"][0]["state"] = preserved;
    sqlx::query("UPDATE sync_receipts_v3 SET receipt=$1 WHERE device_id='a'")
        .bind(storage::pack(&serde_json::to_vec(&saved).unwrap()).unwrap())
        .execute(&s.db)
        .await
        .unwrap();
    let replay = s.push_v3(&a, blocked, &start, 200).await;
    clean(&replay);
    assert_eq!(replay["acks"][0]["status"], "invalid");
    let id = token();
    s.replace(&a, json!({"id":id,"action":"begin"}), 200).await;
    s.replace(
        &a,
        json!({"id":id,"action":"upload","part":0,"batch":{"groups":[setting(field,"bypass")]}}),
        400,
    )
    .await;
    let stored: Value = sqlx::query_scalar(
        "SELECT state->'fields'->$1 FROM sync_entities WHERE account_id='owner'",
    )
    .bind(field)
    .fetch_one(&s.db)
    .await
    .unwrap();
    assert_eq!(stored, old);
    assert!(
        call(&s, &a, "state", json!({}), 200)
            .await
            .get("legacy")
            .is_none()
    );
    let config = s
        .call("GET", "/api/live/v3/info", &a, json!(null), 200)
        .await;
    assert!(config.to_string().contains("e2ee_fresh_v1"));
    assert!(!config.to_string().contains("e2ee_devices_v1"));
    s.close().await;
}

#[tokio::test]
async fn concurrent_challenges_do_not_mix_requests_and_expiry_is_terminal() {
    let Some(s) = TestServer::new().await else {
        return;
    };
    let a = seed(&s, "owner", "a").await;
    let b = seed(&s, "owner", "b").await;
    let c = seed(&s, "owner", "c").await;
    register(&s, &a).await;
    let (request, start) = sas_request(201, "b");
    let id = &request["id"];
    call(&s, &b, "request", request.clone(), 200).await;
    let (x, y) = tokio::join!(
        status(
            &s,
            &a,
            "challenge",
            challenge(&request, &start, "a", &enc(20, 32))
        ),
        status(
            &s,
            &c,
            "challenge",
            challenge(&request, &start, "c", &enc(20, 32))
        )
    );
    let mut results = [x, y];
    results.sort();
    assert_eq!(results, [200, 403]);
    let (other, other_start) = sas_request(202, "b");
    call(&s, &b, "request", other.clone(), 200).await;
    let mut wrong = challenge(&request, &start, "a", &enc(20, 32));
    wrong["id"] = other["id"].clone();
    call(&s, &a, "challenge", wrong, 403).await;
    stages(&s, &a, &b, &other, &other_start, 4).await;
    sqlx::query("UPDATE e2ee_fresh_requests SET expires=0 WHERE id=$1")
        .bind(id.as_str().unwrap())
        .execute(&s.db)
        .await
        .unwrap();
    call(
        &s,
        &b,
        "reveal",
        json!({"id":id,"generation":1,"public_key":enc(21,32)}),
        409,
    )
    .await;
    call(&s, &b, "request", request.clone(), 409).await;
    call(
        &s,
        &a,
        "approve",
        decision(&other["id"], "a", "approve"),
        200,
    )
    .await;
    sqlx::query("UPDATE devices SET revoked=true WHERE id='b'")
        .execute(&s.db)
        .await
        .unwrap();
    assert_eq!(
        call(&s, &a, "state", json!({}), 200).await["requests"],
        json!([])
    );
    s.close().await;
}

#[tokio::test]
async fn fresh_domain_never_reads_or_changes_old_vaults_and_rejects_old_proofs() {
    let Some(s) = TestServer::new().await else {
        return;
    };
    let a = seed(&s, "owner", "a").await;
    let b = seed(&s, "owner", "b").await;
    let other = seed(&s, "other", "other").await;
    for account in ["owner", "other"] {
        sqlx::query("INSERT INTO e2ee_vaults(account_id,generation,version,verify_key,vault,recovery) VALUES($1,9,17,$2,$3,$4)")
            .bind(account).bind(enc(99,32)).bind(enc(98,40)).bind(enc(97,60)).execute(&s.db).await.unwrap();
        sqlx::query("INSERT INTO e2ee_requests(account_id,id,generation,device_id,session_hash,device_key,expires,public_key,consumed,approval) VALUES($1,$2,9,'a',$3,false,$4,$5,true,$6)")
            .bind(account).bind(enc(96,32)).bind(mangayomi_livesync::protocol::digest(&a)).bind(chrono::Utc::now().timestamp()+290).bind(enc(95,32)).bind(json!({"box":"old-approval"})).execute(&s.db).await.unwrap();
    }
    let old_vaults: Vec<Value> =
        sqlx::query_scalar("SELECT to_jsonb(v) FROM e2ee_vaults v ORDER BY account_id")
            .fetch_all(&s.db)
            .await
            .unwrap();
    let old_requests: Vec<Value> =
        sqlx::query_scalar("SELECT to_jsonb(r) FROM e2ee_requests r ORDER BY account_id")
            .fetch_all(&s.db)
            .await
            .unwrap();
    for action in [
        "state",
        "request",
        "challenge",
        "reveal",
        "answer",
        "confirm",
        "approve",
        "reject",
        "cancel",
        "commit",
    ] {
        let value = s
            .call(
                "POST",
                &format!("/api/live/v3/e2ee/{action}"),
                &a,
                json!({}),
                410,
            )
            .await;
        assert_eq!(value["error"], "e2ee_fresh_required");
    }
    let state = call(&s, &a, "state", json!({}), 200).await;
    assert_eq!(state["domain"], "e2ee_fresh_v1");
    assert_eq!(state["generation"], 0);
    assert_eq!(state["vault"], "");
    assert_eq!(state["requests"], json!([]));
    assert_eq!(state["approvals"], json!([]));
    let initial = commit(&pair(1), &pair(1), "a", 1, 1, json!([]));
    let mut old = initial.clone();
    old["signature"] = json!(sign(
        &pair(1),
        json!([
            "e2ee_devices_v1",
            "owner",
            "a",
            "commit",
            1,
            1,
            old["verify_key"],
            old["vault"],
            old["recovery"],
            []
        ])
    ));
    call(&s, &a, "commit", old, 403).await;
    call(&s, &a, "commit", initial, 200).await;
    let (request, start) = sas_request(201, "b");
    let mut old_start = start.clone();
    old_start[0] = json!("e2ee_sas_v1");
    let mut old_request = request.clone();
    old_request["id"] = json!(URL_SAFE_NO_PAD.encode(mangayomi_livesync::protocol::digest(
        serde_json::to_vec(&old_start).unwrap()
    )));
    call(&s, &b, "request", old_request, 400).await;
    call(&s, &b, "request", request.clone(), 200).await;
    let mut old_challenge = challenge(&request, &start, "a", &enc(20, 32));
    old_challenge["signature"] = json!(sign(
        &pair(1),
        json!([
            "e2ee_sas_v1",
            "owner",
            "a",
            "challenge",
            1,
            request["id"],
            old_challenge["commitment"],
            old_challenge["nonce"]
        ])
    ));
    call(&s, &a, "challenge", old_challenge, 403).await;
    stages(&s, &a, &b, &request, &start, 4).await;
    let mut old_approval = decision(&request["id"], "a", "approve");
    old_approval["signature"] = json!(sign(
        &pair(1),
        json!([
            "e2ee_devices_v1",
            "owner",
            "a",
            "approve",
            1,
            request["id"],
            old_approval["public_key"],
            old_approval["box"]
        ])
    ));
    call(&s, &a, "approve", old_approval, 403).await;
    call(
        &s,
        &a,
        "approve",
        decision(&request["id"], "a", "approve"),
        200,
    )
    .await;
    assert_eq!(
        call(&s, &other, "state", json!({}), 200).await["generation"],
        0
    );
    let after_vaults: Vec<Value> =
        sqlx::query_scalar("SELECT to_jsonb(v) FROM e2ee_vaults v ORDER BY account_id")
            .fetch_all(&s.db)
            .await
            .unwrap();
    let after_requests: Vec<Value> =
        sqlx::query_scalar("SELECT to_jsonb(r) FROM e2ee_requests r ORDER BY account_id")
            .fetch_all(&s.db)
            .await
            .unwrap();
    assert_eq!(old_vaults, after_vaults);
    assert_eq!(old_requests, after_requests);
    s.close().await;
}
