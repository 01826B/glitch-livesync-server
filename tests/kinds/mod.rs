use super::{paging::send, *};
use std::collections::BTreeSet;

const PATH: &str = "/api/live/v3/snapshot";

async fn refused(s: &TestServer, auth: &str, body: Value, status: u16, code: &str) {
    let reply = s.call("POST", PATH, auth, body.clone(), status).await;
    assert_eq!(reply, json!({"error":code}), "{body}");
}
async fn pages(s: &TestServer, auth: &str, first: Value) -> (Vec<Value>, Vec<Value>) {
    let (mut items, mut replies) = (Vec::new(), Vec::new());
    let mut body = first;
    loop {
        let reply = s.call("POST", PATH, auth, body, 200).await;
        items.extend(reply["items"].as_array().unwrap().clone());
        body = json!({"page":reply["next_page"]});
        replies.push(reply);
        if body["page"] == "" {
            return (items, replies);
        }
    }
}

#[tokio::test]
async fn partial_snapshots_keep_their_filter_and_never_give_a_cursor() {
    let Some(mut s) = TestServer::new().await else {
        return;
    };
    let session = s.session("kinds@example.com", true).await;
    let stranger = s.session("other-kinds@example.com", true).await;
    let auth = session["api_key"].as_str().unwrap();
    let start = s.bootstrap_v3(auth).await;
    let mut groups = vec![
        group("work", "/work", "favorite", json!(true)),
        group("category", "category-1", "metadata", json!({"name":"a"})),
        group(
            "settings",
            "glitch",
            "preference.client.a",
            json!({"value":1}),
        ),
    ];
    for group in &mut groups {
        *group = v3_group(group.clone());
    }
    let reply = s.push_v3(auth, batch(groups, "1"), &start, 200).await;
    assert!(
        reply["acks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|ack| ack["status"] == "accepted"),
        "{reply}"
    );
    sqlx::query("INSERT INTO sync_entities(account_id,id,state) SELECT e.account_id,'extra-'||lpad(n::text,5,'0'),e.state||jsonb_build_object('id','extra-'||lpad(n::text,5,'0'),'entity',jsonb_build_object('kind','chapter','source_key','source','work_url','/work','url','/c'||n)) FROM sync_entities e, generate_series(1,2100) n WHERE e.state#>>'{entity,kind}'='work'")
        .execute(&s.db)
        .await
        .unwrap();

    let (all, whole) = pages(&s, auth, json!({})).await;
    assert_eq!((all.len(), whole.len()), (2103, 3));
    assert_ne!(whole[2]["cursor"], "");
    let kinds = |items: &[Value]| {
        items
            .iter()
            .map(|item| item["entity"]["kind"].as_str().unwrap().to_owned())
            .collect::<BTreeSet<_>>()
    };
    for wanted in [
        vec!["settings"],
        vec!["category", "settings"],
        vec!["chapter"],
        vec!["work", "chapter"],
        vec!["work", "chapter", "category", "settings"],
    ] {
        let (items, replies) = pages(&s, auth, json!({"kinds":wanted})).await;
        let expected: Vec<&Value> = all
            .iter()
            .filter(|item| wanted.contains(&item["entity"]["kind"].as_str().unwrap()))
            .collect();
        assert_eq!(items.iter().collect::<Vec<_>>(), expected);
        assert_eq!(replies.len(), expected.len().div_ceil(1000));
        for reply in &replies {
            assert_eq!(reply["cursor"], "");
            assert_eq!(reply["library_epoch"], whole[0]["library_epoch"]);
            assert_eq!(reply["sequence"], whole[0]["sequence"]);
        }
    }
    let empty = s
        .call(
            "POST",
            PATH,
            stranger["api_key"].as_str().unwrap(),
            json!({"kinds":["work"]}),
            200,
        )
        .await;
    assert_eq!(
        (&empty["items"], &empty["cursor"]),
        (&json!([]), &json!(""))
    );

    let partial = s
        .call(
            "POST",
            PATH,
            auth,
            json!({"kinds":["chapter"],"page":""}),
            200,
        )
        .await["next_page"]
        .clone();
    let full = whole[0]["next_page"].clone();
    for page in [&partial, &full] {
        for body in [
            json!({"page":page,"kinds":["chapter"]}),
            json!({"page":page,"kinds":["settings"]}),
            json!({"page":page,"kinds":[]}),
        ] {
            refused(&s, auth, body, 400, "invalid_request").await;
        }
    }
    for value in [
        json!([]),
        json!(["nope"]),
        json!(["settings", "nope"]),
        json!(["settings", "settings"]),
        json!(["Settings"]),
        json!([1]),
        json!("settings"),
        json!({"settings":true}),
        Value::Null,
    ] {
        refused(&s, auth, json!({"kinds":value}), 400, "invalid_request").await;
    }
    let (left, right) = (partial.as_str().unwrap(), full.as_str().unwrap());
    let parts = |token: &str| {
        let (body, seal) = token.split_once('.').unwrap();
        (body.to_owned(), seal.to_owned())
    };
    let ((partial_body, partial_seal), (full_body, full_seal)) = (parts(left), parts(right));
    for forged in [
        format!("{partial_body}.{full_seal}"),
        format!("{full_body}.{partial_seal}"),
        partial_body.clone(),
    ] {
        refused(&s, auth, json!({"page":forged}), 400, "invalid_page").await;
    }
    let other = stranger["api_key"].as_str().unwrap();
    refused(&s, other, json!({"page":partial}), 400, "invalid_page").await;
    for token in [&partial, &full] {
        let reply = s
            .call(
                "POST",
                "/api/live/v3/pull",
                auth,
                json!({"cursor":token}),
                400,
            )
            .await;
        assert_eq!(reply["error"], "invalid_cursor");
    }
    refused(
        &s,
        auth,
        json!({"page":whole[2]["cursor"]}),
        400,
        "invalid_page",
    )
    .await;

    s.app = Server::new(s.db.clone(), "https://sync.example".into()).router();
    let next = send(&s, auth, PATH, &json!({"page":partial}), "lenient_identity").await;
    assert_eq!(next["items"].as_array().unwrap().len(), 1000);
    assert_eq!(kinds(next["items"].as_array().unwrap()).len(), 1);
    assert_eq!(next["cursor"], "");
    let next = send(&s, auth, PATH, &json!({"page":full}), "").await;
    assert_eq!(next["items"], whole[1]["items"]);

    sqlx::query("UPDATE sync_accounts SET floor=revision+1,revision=revision+1")
        .execute(&s.db)
        .await
        .unwrap();
    for token in [&partial, &full] {
        refused(&s, auth, json!({"page":token}), 410, "snapshot_expired").await;
    }
    s.close().await;
}
