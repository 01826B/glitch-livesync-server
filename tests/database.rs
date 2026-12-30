use axum::{
    body::{Body, to_bytes},
    http::HeaderMap,
};
use mangayomi_livesync::{
    maintenance,
    protocol::{digest, token},
    server::{Context, Server},
};
use serde_json::{Value, json};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use std::str::FromStr;

#[tokio::test]
async fn migration_retention_and_admission() {
    let Ok(dsn) = std::env::var("TEST_DATABASE_URL") else {
        eprintln!("TEST_DATABASE_URL unset: PostgreSQL checks not run");
        return;
    };
    let admin = PgPoolOptions::new().connect(&dsn).await.unwrap();
    let schema = format!("rust_test_{}", hex::encode(digest(token())));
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
    sqlx::query("INSERT INTO accounts(id,email,password_hash) VALUES('account','rust','')")
        .execute(&db)
        .await
        .unwrap();
    let access = token();
    sqlx::query("INSERT INTO devices(id,account_id,name,access_hash,refresh_hash,access_expires,refresh_expires,expires_at,sync_epoch,sync_ack) VALUES('device','account','test',$1,$2,now()+interval '1 hour',now()+interval '1 day',now()+interval '1 day','epoch',2)").bind(digest(&access)).bind(digest(token())).execute(&db).await.unwrap();
    sqlx::query("INSERT INTO sync_accounts(account_id,epoch,cursor_key,revision) VALUES('account','epoch','key',2)").execute(&db).await.unwrap();
    let work = json!({"id":"work","entity":{"kind":"work","source_key":"source","url":"/w"},"generation":"1","read_generation":"1","revision":"2","lifecycle_revision":"2","deleted":true,"fields":{}});
    let chapter = json!({"id":"chapter","entity":{"kind":"chapter","source_key":"source","work_url":"/w","url":"/c"},"generation":"1","work_generation":"1","read_generation":"1","revision":"1","lifecycle_revision":"1","deleted":false,"fields":{}});
    sqlx::raw_sql("ALTER TABLE sync_entities ADD COLUMN seqs jsonb; CREATE TABLE sync_changes(account_id text,revision bigint,entity_id text,state jsonb); CREATE TABLE sync_batches_v2(id text); CREATE TABLE sync_snapshots(id text)").execute(&db).await.unwrap();
    sqlx::query("INSERT INTO sync_entities(account_id,id,state,seqs) VALUES('account','work',$1,$2),('account','chapter',$3,NULL)").bind(&work).bind(json!({"device":{"favorite":9}})).bind(&chapter).execute(&db).await.unwrap();
    sqlx::query("INSERT INTO sync_changes(account_id,revision,entity_id,state) VALUES('account',2,'work',$1)").bind(&work).execute(&db).await.unwrap();
    sqlx::raw_sql("CREATE TABLE sync_device_sequences(account_id text,entity_id text,device_id text,field text,sequence bigint); INSERT INTO sync_device_sequences VALUES('account','work','device','favorite',7),('account','work','other','favorite',11),('account','gone','device','favorite',1)").execute(&db).await.unwrap();
    mangayomi_livesync::v3::retire_legacy(&db).await.unwrap();
    mangayomi_livesync::v3::retire_legacy(&db).await.unwrap();
    let states: Vec<Value> = sqlx::query_scalar("SELECT state FROM sync_entities ORDER BY id")
        .fetch_all(&db)
        .await
        .unwrap();
    assert_eq!(states, vec![chapter.clone(), work.clone()]);
    let absent: bool = sqlx::query_scalar("SELECT to_regclass('sync_changes') IS NULL AND to_regclass('sync_batches_v2') IS NULL AND to_regclass('sync_snapshots') IS NULL AND to_regclass('sync_device_sequences') IS NULL AND NOT EXISTS (SELECT 1 FROM information_schema.columns WHERE table_schema=current_schema() AND table_name='sync_entities' AND column_name='seqs')").fetch_one(&db).await.unwrap();
    assert!(absent);
    assert_eq!(
        maintenance::prune_tombstones(&db, "account", true)
            .await
            .unwrap(),
        (1, 1)
    );
    sqlx::query("UPDATE devices SET sync_ack=1")
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(
        maintenance::prune_tombstones(&db, "account", false)
            .await
            .unwrap(),
        (0, 0)
    );
    sqlx::query("UPDATE devices SET sync_ack=2")
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(
        maintenance::prune_tombstones(&db, "account", false)
            .await
            .unwrap(),
        (1, 1)
    );
    let key = |repo: &str, source: &str| json!(["javascript", repo, source, "ko"]).to_string();
    let (prod, test, lone) = (key("prod", "7"), key("test", "7"), key("test", "9"));
    let entity = |id: &str, source_key: &str, work_url: &str, url: &str, fields: Value| {
        let kind = if work_url.is_empty() {
            "work"
        } else {
            "chapter"
        };
        let mut entity = json!({"kind":kind,"source_key":source_key,"url":url});
        if kind == "chapter" {
            entity["work_url"] = json!(work_url);
        }
        json!({"id":id,"entity":entity,"generation":"1","work_generation":"1","read_generation":"4","revision":"2","lifecycle_revision":"1","deleted":false,"fields":fields})
    };
    let field = |value: Value| json!({"revision":"2","value":value});
    for state in [
        entity(
            "kw",
            &prod,
            "",
            "/w",
            json!({"favorite":field(json!(false)),"history":field(json!({"chapter_url":"/c1","at":"100"}))}),
        ),
        entity(
            "tw",
            &test,
            "",
            "/w",
            json!({"favorite":field(json!(true)),"history":field(json!({"chapter_url":"/c2","at":"200"}))}),
        ),
        entity(
            "kc1",
            &prod,
            "/w",
            "/c1",
            json!({"read_state":field(json!({"read":false,"generation":"4"})),"progress":field(json!({"kind":"page","position":3,"total":20}))}),
        ),
        entity(
            "tc1",
            &test,
            "/w",
            "/c1",
            json!({"read_state":field(json!({"read":true,"generation":"1"})),"progress":field(json!({"kind":"page","position":9,"total":20}))}),
        ),
        entity(
            "tc2",
            &test,
            "/w",
            "/c2",
            json!({"read_state":field(json!({"read":true,"generation":"1"}))}),
        ),
        entity(
            "solo",
            &test,
            "",
            "/solo",
            json!({"favorite":field(json!(true))}),
        ),
        entity("soloc", &test, "/solo", "/c1", json!({})),
        entity("lone", &lone, "", "/w", json!({})),
        entity("a1", &key("prod", "8"), "", "/a", json!({})),
        entity("a2", &key("other", "8"), "", "/b", json!({})),
        entity("t8", &key("test", "8"), "", "/z", json!({})),
        json!({"id":"kc3","entity":{"kind":"chapter","source_key":prod,"work_url":"/w","url":"/c3"},"generation":"1","work_generation":"1","read_generation":"1","revision":"2","lifecycle_revision":"2","deleted":true,"fields":{}}),
        entity("tc3", &test, "/w", "/c3", json!({})),
    ] {
        sqlx::query("INSERT INTO sync_entities(account_id,id,state) VALUES('account',$1,$2)")
            .bind(state["id"].as_str())
            .bind(&state)
            .execute(&db)
            .await
            .unwrap();
    }
    sqlx::query("INSERT INTO sync_keys VALUES('account','stale','solo')")
        .execute(&db)
        .await
        .unwrap();
    let expected = maintenance::Duplicates {
        merged_works: 1,
        merged_chapters: 1,
        moved_works: 1,
        moved_chapters: 2,
        left_works: 2,
        reads_gained: 1,
        favorites_dropped: 1,
        chapters_lost: 1,
        ..Default::default()
    };
    for dry in [true, false] {
        assert_eq!(
            maintenance::prune_duplicates(&db, "account", "test", dry)
                .await
                .unwrap(),
            expected
        );
    }
    let state = |id: &'static str| {
        let db = db.clone();
        async move {
            sqlx::query_scalar::<_, Option<Value>>(
                "SELECT (SELECT state FROM sync_entities WHERE id=$1)",
            )
            .bind(id)
            .fetch_one(&db)
            .await
            .unwrap()
            .unwrap_or_default()
        }
    };
    assert_eq!(state("tw").await, Value::Null);
    assert_eq!(state("tc1").await, Value::Null);
    let kw = state("kw").await;
    assert_eq!(kw["fields"]["favorite"], field(json!(false)));
    assert_eq!(kw["fields"]["history"]["value"]["at"], "200");
    let kc1 = state("kc1").await;
    assert_eq!(
        kc1["fields"]["read_state"],
        json!({"revision":"4","value":{"read":true,"generation":"4"}})
    );
    assert_eq!(kc1["fields"]["progress"]["value"]["position"], 9);
    let tc2 = state("tc2").await;
    assert_eq!(
        tc2["entity"],
        json!({"kind":"chapter","source_key":prod,"work_url":"/w","url":"/c2"})
    );
    assert_eq!(tc2["fields"]["read_state"]["value"]["read"], true);
    let solo = state("solo").await;
    assert_eq!(solo["entity"]["source_key"], prod);
    assert_eq!(solo["fields"]["favorite"]["value"], true);
    assert_eq!(state("soloc").await["entity"]["source_key"], prod);
    assert_eq!(state("lone").await["entity"]["source_key"], lone);
    let keys: Vec<String> = sqlx::query_scalar("SELECT key FROM sync_keys WHERE entity_id='solo'")
        .fetch_all(&db)
        .await
        .unwrap();
    let moved: mangayomi_livesync::protocol::EntityKey =
        serde_json::from_value(solo["entity"].clone()).unwrap();
    assert_eq!(keys, vec![moved.key()]);
    let clock = || async {
        sqlx::query_as::<_, (i64, i64)>(
            "SELECT revision,floor FROM sync_accounts WHERE account_id='account'",
        )
        .fetch_one(&db)
        .await
        .unwrap()
    };
    assert_eq!(clock().await, (5, 5));
    assert_eq!(
        maintenance::prune_duplicates(&db, "account", "test", false)
            .await
            .unwrap(),
        maintenance::Duplicates {
            left_works: 2,
            ..Default::default()
        }
    );
    assert_eq!(clock().await, (5, 5));
    let mut tomb = work.clone();
    tomb["id"] = json!("tomb");
    sqlx::query("INSERT INTO sync_entities(account_id,id,state) VALUES('account','tomb',$1)")
        .bind(tomb)
        .execute(&db)
        .await
        .unwrap();
    sqlx::query("UPDATE devices SET last_seen=now()-interval '2 hours'")
        .execute(&db)
        .await
        .unwrap();
    let remaining = || async {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM sync_entities WHERE id='tomb'")
            .fetch_one(&db)
            .await
            .unwrap()
    };
    mangayomi_livesync::v3::prune(&db, true).await.unwrap();
    assert_eq!(remaining().await, 1);
    mangayomi_livesync::v3::prune(&db, false).await.unwrap();
    assert_eq!(remaining().await, 0);
    let server = Server::new(db.clone(), "https://sync.example".into());
    let one = server.replacements.clone().try_acquire_owned().unwrap();
    let two = server.replacements.clone().try_acquire_owned().unwrap();
    let mut headers = HeaderMap::new();
    headers.insert("authorization", format!("Bearer {access}").parse().unwrap());
    let mut ctx = Context {
        received: 0,
        principal: None,
        headers,
        path: "/api/live/v3/replace-library".into(),
        method: "POST".into(),
        query: String::new(),
        ip: "127.0.0.1".into(),
        body: Body::from(json!({"action":"commit","id":token(),"count":0}).to_string()),
        response_headers: HeaderMap::new(),
        upgrade: None,
        started: std::time::Instant::now(),
        request_id: String::new(),
        detail: String::new(),
        silent: false,
        cursor_rev: String::new(),
    };
    let response = server.replace_library(&mut ctx).await.unwrap();
    assert_eq!(response.status(), 429);
    assert_eq!(ctx.response_headers["retry-after"], "2");
    let response: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 8192).await.unwrap()).unwrap();
    assert_eq!(response["reason"], "replacement_busy");
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM sync_entities")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(count, 9);
    drop(one);
    drop(two);
    assert_eq!(server.replacements.available_permits(), 2);
    db.close().await;
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&admin)
        .await
        .unwrap();
    admin.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn restore_script_finishes_on_the_current_schema_or_reports_failure() {
    use std::{fs, os::unix::fs::PermissionsExt, process::Command};
    let Ok(dsn) = std::env::var("TEST_DATABASE_URL") else {
        eprintln!("TEST_DATABASE_URL unset: PostgreSQL checks not run");
        return;
    };
    let dir = std::env::temp_dir().join(format!("restore_{}", hex::encode(digest(token()))));
    fs::create_dir(&dir).unwrap();
    let docker = dir.join("docker");
    fs::write(
        &docker,
        r#"#!/bin/sh
echo "$*" >> "$STUB/calls"
case "$*" in
*" $FAIL "*) cat > /dev/null; exit 1 ;;
*" psql "*) cat > "$STUB/sql" ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&docker, fs::Permissions::from_mode(0o755)).unwrap();
    let dump = dir.join("database.dump");
    fs::write(&dump, "dump").unwrap();
    let run = |fail: &str| {
        let _ = fs::remove_file(dir.join("calls"));
        let output = Command::new("sh")
            .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/restore.sh"))
            .arg(&dump)
            .arg("restore_test")
            .env(
                "PATH",
                format!("{}:{}", dir.display(), std::env::var("PATH").unwrap()),
            )
            .env("STUB", &dir)
            .env("FAIL", fail)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        let calls = fs::read_to_string(dir.join("calls")).unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        (output.status.success(), text, calls.contains(" dropdb "))
    };
    let (ok, text, dropped) = run("none");
    assert!(ok && text.contains("Restored to restore_test") && !dropped);
    let sql = fs::read_to_string(dir.join("sql")).unwrap();

    let admin = PgPoolOptions::new().connect(&dsn).await.unwrap();
    let schema = format!("restore_test_{}", hex::encode(digest(token())));
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(&admin)
        .await
        .unwrap();
    let options = PgConnectOptions::from_str(&dsn)
        .unwrap()
        .options([("search_path", schema.as_str())]);
    let db = PgPoolOptions::new().connect_with(options).await.unwrap();
    for setup in [
        include_str!("../schema.sql"),
        include_str!("../retire-legacy.sql"),
        "INSERT INTO accounts(id,email,password_hash) VALUES('account','restored','');
         INSERT INTO devices(id,account_id,name,access_hash,refresh_hash,access_expires,refresh_expires,expires_at)
          VALUES('device','account','test','a','r',now()+interval '1 day',now()+interval '1 day',now()+interval '1 day');
         INSERT INTO sync_accounts(account_id,epoch,cursor_key) VALUES('account','epoch','key')",
        &sql,
    ] {
        sqlx::raw_sql(setup).execute(&db).await.unwrap();
    }
    let changed: bool = sqlx::query_scalar(
        "SELECT bool_and(d.revoked AND s.epoch<>'epoch' AND s.cursor_key<>'key') FROM devices d JOIN sync_accounts s USING(account_id)",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert!(changed);
    db.close().await;
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&admin)
        .await
        .unwrap();
    admin.close().await;

    for (step, drops) in [("createdb", false), ("pg_restore", true), ("psql", true)] {
        let (ok, text, dropped) = run(step);
        assert!(!ok && !text.contains("Restored"), "{step}");
        assert_eq!(dropped, drops, "{step}");
    }
    fs::remove_dir_all(&dir).unwrap();
}
