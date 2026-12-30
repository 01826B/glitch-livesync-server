use super::*;

const PASSWORD: &str = "synthetic-reset-password";

#[test]
fn reset_shared_vector_binds_every_field() {
    let v: Value = serde_json::from_str(include_str!("../e2ee-reset-vectors.json")).unwrap();
    let seed = URL_SAFE_NO_PAD.decode(v["seed"].as_str().unwrap()).unwrap();
    let key = Ed25519KeyPair::from_seed_unchecked(&seed).unwrap();
    let message = v["message"].clone();
    assert_eq!(
        message[6],
        URL_SAFE_NO_PAD.encode(key.public_key().as_ref())
    );
    assert_eq!(
        message[9],
        URL_SAFE_NO_PAD.encode(mangayomi_livesync::protocol::digest(
            v["token"].as_str().unwrap()
        ))
    );
    assert_eq!(sign(&key, message.clone()), v["signature"]);
    assert_eq!(
        sign(&key, v["passkey_message"].clone()),
        v["passkey_signature"]
    );
    assert_eq!(
        v["passkey_message"][11],
        URL_SAFE_NO_PAD.encode(mangayomi_livesync::protocol::digest(
            v["reset_proof"].as_str().unwrap()
        ))
    );
    assert!(
        mangayomi_livesync::e2ee::verify(
            message[6].as_str().unwrap(),
            v["signature"].as_str().unwrap(),
            &serde_json::to_vec(&v["passkey_message"]).unwrap()
        )
        .is_err()
    );
    for index in 0..11 {
        let mut changed = message.clone();
        changed[index] = json!("changed");
        assert!(
            mangayomi_livesync::e2ee::verify(
                message[6].as_str().unwrap(),
                v["signature"].as_str().unwrap(),
                &serde_json::to_vec(&changed).unwrap()
            )
            .is_err()
        );
    }
}

fn reset(auth: &str, device: &str, generation: i64, version: i64, expires: i64) -> Value {
    let key = pair(generation as u8 + 10);
    let vk = URL_SAFE_NO_PAD.encode(key.public_key().as_ref());
    let vault = enc(version as u8 + 10, 40);
    let recovery = enc(generation as u8 + 10, 60);
    let signature = sign(
        &key,
        json!([
            "e2ee_fresh_v1",
            "owner",
            device,
            "reset",
            generation,
            version,
            vk,
            vault,
            recovery,
            URL_SAFE_NO_PAD.encode(mangayomi_livesync::protocol::digest(auth)),
            expires
        ]),
    );
    json!({"generation":generation,"version":version,"verify_key":vk,"vault":vault,
        "recovery":recovery,"expires":expires,"password":PASSWORD,"signature":signature})
}

async fn setup(s: &TestServer) -> (String, String) {
    let a = seed(s, "owner", "a").await;
    let b = seed(s, "owner", "b").await;
    let hash = mangayomi_livesync::crypto::hash_password(PASSWORD);
    sqlx::query("UPDATE accounts SET password_hash=$1 WHERE id='owner'")
        .bind(hash)
        .execute(&s.db)
        .await
        .unwrap();
    call(
        s,
        &a,
        "commit",
        commit(&pair(1), &pair(1), "a", 1, 1, json!([])),
        200,
    )
    .await;
    (a, b)
}

#[tokio::test]
async fn reset_reauth_bindings_expiry_and_one_time_cas() {
    let Some(s) = TestServer::new().await else {
        return;
    };
    let (a, b) = setup(&s).await;
    let expires = chrono::Utc::now().timestamp() + 240;
    let input = reset(&a, "a", 2, 2, expires);
    let before = call(&s, &a, "state", json!({}), 200).await;
    for (field, value, expected) in [
        ("password", json!("wrong"), 401),
        ("password", json!(""), 401),
        ("version", json!(3), 409),
        ("generation", json!(1), 409),
        ("signature", json!(enc(1, 64)), 403),
    ] {
        let mut invalid = input.clone();
        invalid[field] = value;
        assert_eq!(status(&s, &a, "reset", invalid).await, expected);
    }
    assert_eq!(status(&s, &b, "reset", input.clone()).await, 403);
    for expiry in [chrono::Utc::now().timestamp() - 1, expires + 1000] {
        assert_eq!(
            status(&s, &a, "reset", reset(&a, "a", 2, 2, expiry)).await,
            400
        );
    }
    let other = seed(&s, "other", "c").await;
    assert_eq!(status(&s, &other, "reset", input.clone()).await, 409);
    assert_eq!(call(&s, &a, "state", json!({}), 200).await, before);
    assert_eq!(call(&s, &a, "reset", input.clone(), 200).await, json!({}));
    assert_eq!(status(&s, &a, "reset", input.clone()).await, 409);
    let after = call(&s, &a, "state", json!({}), 200).await;
    for field in ["generation", "version", "verify_key", "vault", "recovery"] {
        assert_eq!(after[field], input[field]);
    }
    assert_eq!(
        status(
            &s,
            &b,
            "commit",
            commit(&pair(3), &pair(1), "b", 3, 3, json!([]))
        )
        .await,
        403
    );
    s.close().await;
}

#[tokio::test]
async fn reset_concurrency_preserves_accounts_sessions_and_sync() {
    let Some(s) = TestServer::new().await else {
        return;
    };
    let (a, b) = setup(&s).await;
    let other = seed(&s, "other", "c").await;
    let ordinary =
        json!({"library":true,"progress":23,"setting":"keep","secret":"old encrypted data"});
    sqlx::query("INSERT INTO sync_entities(account_id,id,state) VALUES('owner','ordinary',$1),('other','ordinary',$1)")
        .bind(&ordinary).execute(&s.db).await.unwrap();
    sqlx::query("INSERT INTO e2ee_fresh_requests(account_id,id,device_id,session_hash,generation,expires,consumed,approval,device_key,public_key) VALUES('owner','pending','b',$1,1,9999999999,false,NULL,false,''),('owner','approved','b',$1,1,9999999999,true,'{}',false,'')")
        .bind(mangayomi_livesync::protocol::digest(&b)).execute(&s.db).await.unwrap();
    let devices: Value =
        sqlx::query_scalar("SELECT jsonb_agg(to_jsonb(d) ORDER BY id) FROM devices d")
            .fetch_one(&s.db)
            .await
            .unwrap();
    let expires = chrono::Utc::now().timestamp() + 240;
    let ra = reset(&a, "a", 2, 2, expires);
    let rb = reset(&b, "b", 2, 2, expires);
    let (sa, sb) = tokio::join!(status(&s, &a, "reset", ra), status(&s, &b, "reset", rb));
    assert!(matches!((sa, sb), (200, 409) | (409, 200)));
    let invalidated: i64 = sqlx::query_scalar("SELECT count(*) FROM e2ee_fresh_requests WHERE account_id='owner' AND consumed AND approval IS NULL")
        .fetch_one(&s.db).await.unwrap();
    assert_eq!(invalidated, 2);
    let states: Vec<Value> =
        sqlx::query_scalar("SELECT state FROM sync_entities ORDER BY account_id")
            .fetch_all(&s.db)
            .await
            .unwrap();
    assert_eq!(states, vec![ordinary.clone(), ordinary]);
    let after: Value =
        sqlx::query_scalar("SELECT jsonb_agg(to_jsonb(d) ORDER BY id) FROM devices d")
            .fetch_one(&s.db)
            .await
            .unwrap();
    assert_eq!(devices, after);
    assert_eq!(
        call(&s, &other, "state", json!({}), 200).await["generation"],
        0
    );
    s.close().await;
}

#[tokio::test]
async fn reset_api_key_requires_password_and_exact_session() {
    let Some(s) = TestServer::new().await else {
        return;
    };
    let (a, _) = setup(&s).await;
    let key = format!("ls2_{}", token());
    sqlx::query("UPDATE devices SET api_hash=$1 WHERE id='a'")
        .bind(mangayomi_livesync::protocol::digest(&key))
        .execute(&s.db)
        .await
        .unwrap();
    let expires = chrono::Utc::now().timestamp() + 240;
    assert_eq!(
        status(&s, &key, "reset", reset(&a, "a", 2, 2, expires)).await,
        403
    );
    let mut input = reset(&key, "a", 2, 2, expires);
    input["password"] = json!("wrong");
    assert_eq!(status(&s, &key, "reset", input.clone()).await, 401);
    input["password"] = json!(PASSWORD);
    assert_eq!(status(&s, &key, "reset", input.clone()).await, 200);
    assert_eq!(status(&s, &key, "reset", input).await, 409);
    s.close().await;
}

#[tokio::test]
async fn reset_rolls_back_replacement_and_limits_password_attempts() {
    let Some(s) = TestServer::new().await else {
        return;
    };
    let (a, _) = setup(&s).await;
    let input = reset(&a, "a", 2, 2, chrono::Utc::now().timestamp() + 240);
    let before = call(&s, &a, "state", json!({}), 200).await;
    sqlx::raw_sql("CREATE FUNCTION fail_reset() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RAISE EXCEPTION ''synthetic reset failure''; END'; CREATE TRIGGER fail_reset BEFORE UPDATE ON e2ee_fresh_requests FOR EACH STATEMENT EXECUTE FUNCTION fail_reset()")
        .execute(&s.db).await.unwrap();
    assert_eq!(status(&s, &a, "reset", input.clone()).await, 503);
    assert_eq!(call(&s, &a, "state", json!({}), 200).await, before);
    sqlx::raw_sql("DROP TRIGGER fail_reset ON e2ee_fresh_requests")
        .execute(&s.db)
        .await
        .unwrap();
    let mut invalid = input.clone();
    invalid["legacy"] = json!([]);
    assert_eq!(status(&s, &a, "reset", invalid).await, 400);
    sqlx::query("UPDATE rate_limits SET count=20 WHERE key=$1")
        .bind(mangayomi_livesync::protocol::digest("auth-email:owner"))
        .execute(&s.db)
        .await
        .unwrap();
    assert_eq!(status(&s, &a, "reset", input.clone()).await, 429);
    assert_eq!(call(&s, &a, "state", json!({}), 200).await, before);
    sqlx::query("UPDATE rate_limits SET count=0")
        .execute(&s.db)
        .await
        .unwrap();
    sqlx::query("UPDATE accounts SET password_hash='' WHERE id='owner'")
        .execute(&s.db)
        .await
        .unwrap();
    assert_eq!(status(&s, &a, "reset", input).await, 401);
    s.close().await;
}

#[tokio::test]
async fn reset_and_commit_have_one_cas_winner() {
    let Some(s) = TestServer::new().await else {
        return;
    };
    let (a, b) = setup(&s).await;
    let r = reset(&a, "a", 2, 2, chrono::Utc::now().timestamp() + 240);
    let c = commit(&pair(2), &pair(1), "b", 2, 2, json!([]));
    let (sr, sc) = tokio::join!(status(&s, &a, "reset", r), status(&s, &b, "commit", c));
    assert!(matches!((sr, sc), (200, 409) | (409, 200)));
    let state = call(&s, &a, "state", json!({}), 200).await;
    assert_eq!(state["generation"], 2);
    assert_eq!(state["version"], 2);
    s.close().await;
}
