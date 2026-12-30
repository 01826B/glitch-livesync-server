use super::*;

fn known(state: &Value) -> Value {
    let text = |name: &str| state[name].as_str().unwrap().to_owned();
    let joined = [text("verify_key"), text("vault"), text("recovery")].join(".");
    let hash = URL_SAFE_NO_PAD.encode(mangayomi_livesync::protocol::digest(joined));
    json!({"known":{"generation":state["generation"],"version":state["version"],"hash":hash}})
}
fn without_vault(state: &Value) -> Value {
    let mut state = state.clone();
    for name in ["verify_key", "vault", "recovery"] {
        state.as_object_mut().unwrap().remove(name);
    }
    state["unchanged"] = json!(true);
    state
}

#[tokio::test]
async fn known_vault_is_left_out_and_requests_stay_current() {
    let Some(s) = TestServer::new().await else {
        return;
    };
    let a = seed(&s, "owner", "a").await;
    let b = seed(&s, "owner", "b").await;
    let stranger = seed(&s, "stranger", "c").await;
    let empty = call(&s, &a, "state", json!({}), 200).await;
    let guess = json!({"known":{"generation":1,"version":1,"hash":enc(1, 32)}});
    assert_eq!(call(&s, &a, "state", guess, 200).await, empty);
    register(&s, &a).await;

    let whole = call(&s, &a, "state", json!({}), 200).await;
    let body = known(&whole);
    let short = call(&s, &a, "state", body.clone(), 200).await;
    assert_eq!(short, without_vault(&whole));
    let other = call(&s, &stranger, "state", body.clone(), 200).await;
    assert!(other.get("unchanged").is_none());
    assert_eq!(other["generation"], 0);
    call(&s, &token(), "state", body.clone(), 401).await;

    let (request, start) = sas_request(7, "b");
    call(&s, &b, "request", request.clone(), 200).await;
    stages(&s, &a, &b, &request, &start, 4).await;
    for auth in [&a, &b] {
        let whole = call(&s, auth, "state", json!({}), 200).await;
        assert_eq!(whole["requests"].as_array().unwrap().len(), 1);
        assert!(whole["requests"][0]["confirm"].is_object());
        assert_eq!(
            call(&s, auth, "state", body.clone(), 200).await,
            without_vault(&whole)
        );
    }
    let approval = decision(&request["id"], "a", "approve");
    call(&s, &a, "approve", approval, 200).await;
    let approved = call(&s, &b, "state", body.clone(), 200).await;
    assert_eq!(approved["unchanged"], true);
    assert_eq!(approved["approvals"].as_array().unwrap().len(), 1);
    assert_eq!(approved["requests"], json!([]));

    for (path, value) in [
        ("generation", json!(2)),
        ("version", json!(2)),
        ("hash", json!(enc(9, 32))),
    ] {
        let mut changed = body.clone();
        changed["known"][path] = value;
        let reply = call(&s, &a, "state", changed, 200).await;
        assert_eq!(reply, call(&s, &a, "state", json!({}), 200).await, "{path}");
        assert!(reply.get("unchanged").is_none());
    }
    let hash = body["known"]["hash"].clone();
    for malformed in [
        json!({"known":null}),
        json!({"known":{}}),
        json!({"known":[1, 1, hash]}),
        json!({"known":{"generation":1,"version":1}}),
        json!({"known":{"generation":1,"version":1,"hash":null}}),
        json!({"known":{"generation":1,"version":1,"hash":""}}),
        json!({"known":{"generation":1,"version":1,"hash":enc(1, 31)}}),
        json!({"known":{"generation":1,"version":1,"hash":format!("{}=", enc(1, 32))}}),
        json!({"known":{"generation":"1","version":"1","hash":hash}}),
        json!({"known":{"generation":1.5,"version":1,"hash":hash}}),
        json!({"known":{"generation":0,"version":0,"hash":hash}}),
        json!({"known":{"generation":-1,"version":1,"hash":hash}}),
        json!({"known":{"generation":9_007_199_254_740_992i64,"version":1,"hash":hash}}),
        json!({"known":{"generation":1,"version":1,"hash":hash,"extra":1}}),
        json!({"known":body["known"],"extra":1}),
        json!({"extra":1}),
        json!([]),
    ] {
        let reply = call(&s, &a, "state", malformed.clone(), 400).await;
        assert_eq!(reply, json!({"error":"invalid_e2ee"}), "{malformed}");
    }

    let null = call(&s, &a, "state", json!(null), 200).await;
    assert_eq!(null, call(&s, &a, "state", json!({}), 200).await);

    let next = commit(&pair(1), &pair(1), "a", 1, 2, json!([]));
    call(&s, &a, "commit", next, 200).await;
    let whole = call(&s, &a, "state", body.clone(), 200).await;
    assert_eq!(whole["version"], 2);
    let body = known(&whole);
    assert_eq!(
        call(&s, &a, "state", body.clone(), 200).await["unchanged"],
        true
    );
    sqlx::query("UPDATE e2ee_fresh_vaults SET vault=$1 WHERE account_id='owner'")
        .bind(enc(77, 40))
        .execute(&s.db)
        .await
        .unwrap();
    let restored = call(&s, &a, "state", body.clone(), 200).await;
    assert!(restored.get("unchanged").is_none());
    assert_eq!(
        (&restored["generation"], &restored["version"]),
        (&json!(1), &json!(2))
    );
    assert_eq!(restored["vault"], enc(77, 40));

    sqlx::query("UPDATE devices SET revoked=true WHERE id='b'")
        .execute(&s.db)
        .await
        .unwrap();
    let reply = call(&s, &b, "state", known(&restored), 401).await;
    assert_eq!(reply, json!({"error":"unauthorized"}));
    s.close().await;
}

#[tokio::test]
async fn e2ee_state_is_compressed_only_when_asked() {
    let Some(s) = TestServer::new().await else {
        return;
    };
    let a = seed(&s, "owner", "a").await;
    register(&s, &a).await;
    let auth = format!("Bearer {a}");
    let path = "/api/live/v3/e2ee-fresh/state";
    let plain = [("authorization", auth.as_str())];
    let gzip = [plain[0], ("accept-encoding", "gzip")];
    let (headers, raw) = s.raw("POST", path, &plain, b"{}".to_vec(), 200).await;
    assert!(headers.get("content-encoding").is_none());
    let (headers, packed) = s.raw("POST", path, &gzip, b"{}".to_vec(), 200).await;
    assert_eq!(headers["content-encoding"], "gzip");
    assert_eq!(headers["vary"], "Accept-Encoding");
    assert_eq!(headers["cache-control"], "no-store");
    assert_eq!(storage::unpack(&packed, 1 << 20).unwrap(), raw);
    let login = json!({"email":"nobody","password":"x","device_name":"d"});
    let (headers, _) = s
        .raw(
            "POST",
            "/api/live/v3/login",
            &[("accept-encoding", "gzip")],
            serde_json::to_vec(&login).unwrap(),
            401,
        )
        .await;
    assert!(headers.get("content-encoding").is_none());
    s.close().await;
}
