use super::*;

fn payload(session: &Value, proof: Option<&str>) -> Value {
    let g = if proof.is_some() { 2 } else { 1 };
    let key = pair(g);
    let vk = URL_SAFE_NO_PAD.encode(key.public_key().as_ref());
    let vault = enc(g, 40);
    let recovery = enc(g, 60);
    let mut message = json!([
        "e2ee_fresh_v1",
        session["account_id"],
        session["device_id"],
        if proof.is_some() {
            "reset-passkey"
        } else {
            "commit"
        },
        g,
        g,
        vk,
        vault,
        recovery
    ]);
    let mut body =
        json!({"generation":g,"version":g,"verify_key":vk,"vault":vault,"recovery":recovery});
    if let Some(proof) = proof {
        let expires = chrono::Utc::now().timestamp() + 240;
        message.as_array_mut().unwrap().extend([
            json!(URL_SAFE_NO_PAD.encode(mangayomi_livesync::protocol::digest(
                session["access_token"].as_str().unwrap()
            ))),
            json!(expires),
            json!(URL_SAFE_NO_PAD.encode(mangayomi_livesync::protocol::digest(proof))),
        ]);
        body["reset_proof"] = json!(proof);
        body["expires"] = json!(expires);
    } else {
        message.as_array_mut().unwrap().push(json!([]));
        body["legacy"] = json!([]);
    }
    body["signature"] = json!(sign(&key, message));
    body
}

async fn setup(s: &TestServer, email: &str) -> (Value, Browser, Authenticator) {
    let session = s.session(email, true).await;
    let mut browser = Browser::default();
    browser
        .call(
            s,
            "login",
            json!({"email":email,"password":"a sufficiently long password"}),
            200,
        )
        .await;
    let start = browser
        .call(
            s,
            "passkeys/register/begin",
            json!({"name":"synthetic reset key"}),
            200,
        )
        .await;
    let mut key = Authenticator::new(&start);
    browser
        .call(
            s,
            "passkeys/register/finish",
            key.response(&start, true, ""),
            200,
        )
        .await;
    sqlx::query("UPDATE accounts SET password_hash='' WHERE id=$1")
        .bind(session["account_id"].as_str().unwrap())
        .execute(&s.db)
        .await
        .unwrap();
    call(
        s,
        session["access_token"].as_str().unwrap(),
        "commit",
        payload(&session, None),
        200,
    )
    .await;
    (session, browser, key)
}

async fn start(s: &TestServer, session: &Value) -> (Value, String) {
    let verifier = token();
    let flow=call(s,session["access_token"].as_str().unwrap(),"reset-start",json!({"code_challenge":URL_SAFE_NO_PAD.encode(mangayomi_livesync::protocol::digest(&verifier)),"generation":1,"version":1}),200).await;
    (flow, verifier)
}

async fn page(s: &TestServer, browser: &mut Browser, flow: &Value) {
    let cookies = browser
        .cookies
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("; ");
    let (headers, _) = s
        .raw(
            "GET",
            &format!("/passkeys/app?flow={}", flow["flow"].as_str().unwrap()),
            &[("host", "sync.example"), ("cookie", &cookies)],
            vec![],
            200,
        )
        .await;
    for cookie in headers.get_all("set-cookie") {
        let (name, value) = cookie
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .split_once('=')
            .unwrap();
        browser.cookies.insert(name.into(), value.into());
    }
}

async fn authorize(s: &TestServer, browser: &mut Browser, key: &mut Authenticator, flow: &Value) {
    page(s, browser, flow).await;
    let info = browser
        .call(s, "passkeys/app", json!({"flow":flow["flow"]}), 200)
        .await;
    assert_eq!(info["purpose"], "e2ee-reset");
    let begin = browser
        .call(s, "passkeys/login/begin", json!({"flow":flow["flow"]}), 200)
        .await;
    browser
        .call(
            s,
            "passkeys/login/finish",
            key.response(&begin, false, ""),
            200,
        )
        .await;
}

#[tokio::test]
async fn passkey_reset_real_assertion_exchange_retry_and_atomic_reset() {
    let Some(mut s) = TestServer::new().await else {
        return;
    };
    let (session, mut browser, mut key) = setup(&s, "reset-passkey@example.com").await;
    let auth = session["access_token"].as_str().unwrap();
    let account = session["account_id"].as_str().unwrap();
    let (flow, verifier) = start(&s, &session).await;
    let exchange = json!({"flow":flow["flow"],"code_verifier":verifier});
    assert_eq!(
        call(&s, auth, "reset-exchange", exchange.clone(), 200).await,
        json!({"pending":true})
    );
    let devices: Value =
        sqlx::query_scalar("SELECT jsonb_agg(to_jsonb(d) ORDER BY id) FROM devices d")
            .fetch_one(&s.db)
            .await
            .unwrap();
    authorize(&s, &mut browser, &mut key, &flow).await;
    let after: Value =
        sqlx::query_scalar("SELECT jsonb_agg(to_jsonb(d) ORDER BY id) FROM devices d")
            .fetch_one(&s.db)
            .await
            .unwrap();
    assert_eq!(devices, after);
    s.call(
        "POST",
        "/api/live/v3/passkeys/exchange",
        "",
        exchange.clone(),
        400,
    )
    .await;
    let proof = call(&s, auth, "reset-exchange", exchange.clone(), 200).await;
    assert_eq!(
        URL_SAFE_NO_PAD
            .decode(proof["reset_proof"].as_str().unwrap())
            .unwrap()
            .len(),
        32
    );
    s.app = Server::new(s.db.clone(), "https://sync.example".into()).router();
    assert_eq!(
        call(&s, auth, "reset-exchange", exchange.clone(), 200).await["reset_proof"],
        proof["reset_proof"]
    );
    let reset = payload(&session, proof["reset_proof"].as_str());
    let ordinary = json!({"ordinary":"preserved"});
    sqlx::query("INSERT INTO sync_entities(account_id,id,state) VALUES($1,'ordinary',$2)")
        .bind(account)
        .bind(&ordinary)
        .execute(&s.db)
        .await
        .unwrap();
    sqlx::raw_sql("CREATE FUNCTION fail_passkey_reset() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RAISE EXCEPTION ''synthetic reset failure''; END'; CREATE TRIGGER fail_passkey_reset BEFORE UPDATE ON e2ee_fresh_requests FOR EACH STATEMENT EXECUTE FUNCTION fail_passkey_reset()")
        .execute(&s.db).await.unwrap();
    assert_eq!(status(&s, auth, "reset", reset.clone()).await, 503);
    assert_eq!(
        call(&s, auth, "reset-exchange", exchange.clone(), 200).await["reset_proof"],
        proof["reset_proof"]
    );
    sqlx::raw_sql("DROP TRIGGER fail_passkey_reset ON e2ee_fresh_requests")
        .execute(&s.db)
        .await
        .unwrap();
    let (a, b) = tokio::join!(
        status(&s, auth, "reset", reset.clone()),
        status(&s, auth, "reset", reset.clone())
    );
    assert!(matches!((a, b), (200, 409) | (409, 200)));
    assert_eq!(
        call(&s, auth, "state", json!({}), 200).await["verify_key"],
        reset["verify_key"]
    );
    assert_eq!(status(&s, auth, "reset-exchange", exchange).await, 400);
    let saved: Value =
        sqlx::query_scalar("SELECT state FROM sync_entities WHERE account_id=$1 AND id='ordinary'")
            .bind(account)
            .fetch_one(&s.db)
            .await
            .unwrap();
    assert_eq!(saved, ordinary);
    s.close().await;
}

#[tokio::test]
async fn passkey_reset_cancel_expiry_account_session_and_purpose_boundaries() {
    let Some(s) = TestServer::new().await else {
        return;
    };
    let (session, mut browser, mut key) = setup(&s, "reset-owner@example.com").await;
    let (other, _, mut foreign) = setup(&s, "reset-other@example.com").await;
    let auth = session["access_token"].as_str().unwrap();
    let (flow, verifier) = start(&s, &session).await;
    let exchange = json!({"flow":flow["flow"],"code_verifier":verifier});
    page(&s, &mut browser, &flow).await;
    let begin = browser
        .call(
            &s,
            "passkeys/login/begin",
            json!({"flow":flow["flow"]}),
            200,
        )
        .await;
    browser
        .call(
            &s,
            "passkeys/login/finish",
            foreign.response(&begin, false, ""),
            400,
        )
        .await;
    assert_eq!(
        call(&s, auth, "reset-exchange", exchange.clone(), 200).await,
        json!({"pending":true})
    );
    authorize(&s, &mut browser, &mut key, &flow).await;
    assert_eq!(
        status(
            &s,
            other["access_token"].as_str().unwrap(),
            "reset-exchange",
            exchange.clone()
        )
        .await,
        400
    );
    let wrong = json!({"flow":flow["flow"],"code_verifier":token()});
    assert_eq!(status(&s, auth, "reset-exchange", wrong).await, 400);
    let proof = call(&s, auth, "reset-exchange", exchange.clone(), 200).await;
    let reset = payload(&session, proof["reset_proof"].as_str());
    for _ in 0..2 {
        assert_eq!(
            call(&s, auth, "reset-cancel", json!({"flow":flow["flow"]}), 200).await,
            json!({})
        );
    }
    assert_eq!(status(&s, auth, "reset", reset).await, 400);
    let (flow, verifier) = start(&s, &session).await;
    authorize(&s, &mut browser, &mut key, &flow).await;
    let exchange = json!({"flow":flow["flow"],"code_verifier":verifier});
    let proof = call(&s, auth, "reset-exchange", exchange.clone(), 200).await;
    sqlx::query(
        "UPDATE passkey_app_flows SET expires_at=now()-interval '1 second' WHERE id_hash=$1",
    )
    .bind(mangayomi_livesync::protocol::digest(
        flow["flow"].as_str().unwrap(),
    ))
    .execute(&s.db)
    .await
    .unwrap();
    assert_eq!(
        status(
            &s,
            auth,
            "reset",
            payload(&session, proof["reset_proof"].as_str())
        )
        .await,
        400
    );
    assert_eq!(status(&s, auth, "reset-exchange", exchange).await, 400);
    let (flow, verifier) = start(&s, &session).await;
    authorize(&s, &mut browser, &mut key, &flow).await;
    let exchange = json!({"flow":flow["flow"],"code_verifier":verifier});
    let proof = call(&s, auth, "reset-exchange", exchange.clone(), 200).await;
    let mut replacement = session.clone();
    replacement["access_token"] = json!(token());
    sqlx::query("UPDATE devices SET access_hash=$1 WHERE id=$2")
        .bind(mangayomi_livesync::protocol::digest(
            replacement["access_token"].as_str().unwrap(),
        ))
        .bind(session["device_id"].as_str().unwrap())
        .execute(&s.db)
        .await
        .unwrap();
    let new_auth = replacement["access_token"].as_str().unwrap();
    assert_eq!(status(&s, new_auth, "reset-exchange", exchange).await, 400);
    assert_eq!(
        status(
            &s,
            new_auth,
            "reset",
            payload(&replacement, proof["reset_proof"].as_str())
        )
        .await,
        400
    );
    let verifier = token();
    let login=s.call("POST","/api/live/v3/passkeys/start","",json!({"device_name":"normal","code_challenge":URL_SAFE_NO_PAD.encode(mangayomi_livesync::protocol::digest(&verifier))}),200).await;
    assert_eq!(
        status(
            &s,
            new_auth,
            "reset-exchange",
            json!({"flow":login["flow"],"code_verifier":verifier})
        )
        .await,
        400
    );
    page(&s, &mut browser, &login).await;
    assert_eq!(
        browser
            .call(&s, "passkeys/app", json!({"flow":login["flow"]}), 200)
            .await["purpose"],
        "login"
    );
    let begin = browser
        .call(
            &s,
            "passkeys/login/begin",
            json!({"flow":login["flow"]}),
            200,
        )
        .await;
    browser
        .call(
            &s,
            "passkeys/login/finish",
            key.response(&begin, false, ""),
            200,
        )
        .await;
    let ordinary_login = s
        .call(
            "POST",
            "/api/live/v3/passkeys/exchange",
            "",
            json!({"flow":login["flow"],"code_verifier":verifier}),
            200,
        )
        .await;
    assert_eq!(ordinary_login["account_id"], session["account_id"]);
    assert!(
        ordinary_login["api_key"]
            .as_str()
            .unwrap()
            .starts_with("ls2_")
    );
    assert_eq!(
        call(&s, new_auth, "state", json!({}), 200).await["generation"],
        1
    );
    s.close().await;
}
