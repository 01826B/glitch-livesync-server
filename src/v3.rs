use crate::{
    engine::{Batch, Error, Result},
    protocol::{Clock, digest, go_json, integer},
    server::{Context, Server},
    sync::{SyncRequest, check_epoch, clock, respond},
};
use axum::response::Response;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use std::collections::{BTreeMap, HashSet};

fn cursor(account: &str, c: &Clock, raw: &str) -> Result<i64> {
    if raw.is_empty() {
        return Err(Error::Protocol(409, "snapshot_required"));
    }
    let n = c
        .verify(account, "cursor-v3", raw)
        .as_deref()
        .and_then(integer)
        .ok_or(Error::Protocol(400, "invalid_cursor"))?;
    if n < c.floor || n > c.revision {
        return Err(Error::Protocol(410, "cursor_expired"));
    }
    Ok(n)
}
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Pull {
    cursor: String,
    library_epoch: String,
}
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Snapshot {
    page: String,
}
impl Server {
    pub async fn push_v3(&self, ctx: &mut Context) -> Result<Response> {
        let p = self.authenticate(ctx).await?;
        let body: SyncRequest = ctx.decode(1 << 20, true).await?;
        if !body.id.is_empty() {
            ctx.log("request_hash", crate::protocol::request_hash(&body.id));
        }
        let lenient = ctx.lenient();
        let bad = |ctx: &mut Context, reason: &str| {
            ctx.log("reject", reason);
            Error::Protocol(400, "invalid_batch")
        };
        let sequence = integer(&body.sequence)
            .filter(|n| *n > 0)
            .ok_or_else(|| bad(ctx, "sequence"))?;
        ctx.log("seq", sequence);
        if !crate::protocol::opaque_id(&body.id) {
            return Err(bad(ctx, "batch_id"));
        }
        if body.groups.is_empty() {
            return Err(bad(ctx, "no_groups"));
        }
        if let Some(g) = body.groups.iter().find(|g| g.changes.is_empty()) {
            let r = format!("empty_group:{}", g.entity.kind);
            return Err(bad(ctx, &r));
        }
        let mut mutations: Vec<_> = body
            .groups
            .iter()
            .flat_map(crate::sync::Group::mutations)
            .collect();
        if mutations.len() > 1000 && body.groups.len() > 1 {
            let r = format!("mutations:{}", mutations.len());
            return Err(bad(ctx, &r));
        }
        ctx.log("muts", mutations.len());
        let mut fields = HashSet::new();
        let mut ids = HashSet::new();
        let mut duplicate_field = 0u32;
        let mut duplicate_field_sample = String::new();
        let mut opaque_identity = 0u32;
        let mut opaque_identity_sample = String::new();
        for m in &mut mutations {
            if !m.device_seq.is_empty() {
                return Err(bad(ctx, "device_seq"));
            }
            if !ids.insert(m.id.clone()) {
                let r = format!("duplicate_id:{}.{}", m.entity.kind, m.field);
                return Err(bad(ctx, &r));
            }
            match m.entity.normalized(lenient) {
                Some(key) => {
                    if !fields.insert((key.key(), m.field.clone())) {
                        duplicate_field += 1;
                        if duplicate_field_sample.is_empty() {
                            duplicate_field_sample = format!("{}.{}", m.entity.kind, m.field);
                        }
                    }
                }
                None => {
                    opaque_identity += 1;
                    if opaque_identity_sample.is_empty() {
                        opaque_identity_sample.clone_from(&m.entity.kind);
                    }
                }
            }
            m.device_seq = body.sequence.clone();
        }
        if duplicate_field > 0 {
            ctx.log("duplicate_field", duplicate_field);
            ctx.log("duplicate_field_sample", &duplicate_field_sample);
        }
        if opaque_identity > 0 {
            ctx.log("opaque_identity", opaque_identity);
            ctx.log("opaque_identity_sample", &opaque_identity_sample);
        }
        let hash = digest(go_json(&body)?);
        let mut tx = self.lock(&p, false).await?;
        check_epoch(&mut tx, &p.account, &body.library_epoch).await?;
        let mut c = clock(&mut tx, &p.account).await?;
        if let Some(r) = sqlx::query(
            "SELECT sequence,id,digest,receipt FROM sync_receipts_v3 WHERE device_id=$1",
        )
        .bind(&p.device)
        .fetch_optional(&mut *tx)
        .await?
        {
            let last: i64 = r.try_get("sequence")?;
            let id: String = r.try_get("id")?;
            if sequence == last {
                if id != body.id || r.try_get::<Vec<u8>, _>("digest")? != hash {
                    return Err(Error::Protocol(409, "batch_id_reused"));
                }
                let raw = crate::storage::unpack(&r.try_get::<Vec<u8>, _>("receipt")?, 1 << 20)
                    .map_err(|_| Error::Protocol(503, "unavailable"))?;
                let mut receipt: Value = serde_json::from_slice(&raw)?;
                if let Some(acks) = receipt["acks"].as_array_mut() {
                    for ack in acks {
                        if mutations.iter().any(|m| {
                            m.field.starts_with("preference.client.e2ee.") && ack["id"] == m.id
                        }) {
                            *ack = json!({"id":ack["id"],"status":"invalid","reason":"e2ee_sas_required","revision":"0"});
                        }
                    }
                }
                let raw = go_json(&receipt)?;
                ctx.log("replay", 1);
                let (_, encoded) = receipt_bytes(&mut tx, &p.account, raw, true).await?;
                tx.commit().await?;
                return respond(ctx, encoded);
            }
            if sequence < last {
                return Err(Error::Protocol(409, "batch_sequence"));
            }
            if id == body.id {
                return Err(Error::Protocol(409, "batch_id_reused"));
            }
        }
        let from = cursor(&p.account, &c, &body.cursor)?;
        let before = c.revision;
        ctx.log("rev_in", before);
        let mut batch = Batch::new(&mut tx, &p.account, &p.device, &mutations, lenient).await?;
        let mut acks = Vec::new();
        let mut status_counts: BTreeMap<String, u32> = BTreeMap::new();
        let mut reason_counts: BTreeMap<String, u32> = BTreeMap::new();
        for m in &mutations {
            let ack = batch.apply(&mut tx, &mut c, m).await?;
            *status_counts.entry(ack.status.clone()).or_default() += 1;
            if !ack.reason.is_empty() {
                *reason_counts.entry(ack.reason.clone()).or_default() += 1;
            }
            let mut item = json!({"id":ack.id,"status":ack.status,"revision":ack.revision});
            if !ack.reason.is_empty() {
                item["reason"] = json!(ack.reason);
            }
            if let Some(state) = ack.state {
                item["state_id"] = json!(state.id);
            }
            acks.push(item);
            tokio::task::coop::consume_budget().await;
        }
        for (status, n) in &status_counts {
            ctx.log(status, n);
        }
        for (reason, n) in &reason_counts {
            ctx.log(&format!("r_{reason}"), n);
        }
        ctx.log("rev_out", c.revision);
        batch.flush(&mut tx).await?;
        let mut receipt = json!({"id":body.id,"sequence":body.sequence,"acks":acks});
        if from == before {
            receipt["next_cursor"] = json!(c.cursor_v3(&p.account));
        }
        let raw = go_json(&receipt)?;
        let packed = crate::storage::pack(&raw).map_err(|_| Error::Protocol(503, "unavailable"))?;
        sqlx::query("INSERT INTO sync_receipts_v3 VALUES($1,$2,$3,$4,$5) ON CONFLICT(device_id) DO UPDATE SET sequence=excluded.sequence,id=excluded.id,digest=excluded.digest,receipt=excluded.receipt").bind(&p.device).bind(sequence).bind(&body.id).bind(hash).bind(packed).execute(&mut *tx).await?;
        if c.revision != before {
            sqlx::query("UPDATE sync_accounts SET revision=$2 WHERE account_id=$1")
                .bind(&p.account)
                .bind(c.revision)
                .execute(&mut *tx)
                .await?;
        }
        let (mut response, mut encoded) = receipt_bytes(&mut tx, &p.account, raw, false).await?;
        let states = response["states"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let data = if encoded.len() <= 128 << 10 && c.revision != before {
            live_data(&p.account, &c, before, &body.library_epoch, states)?
        } else {
            None
        };
        if ctx.feature("compact_receipt_v1")
            && from == before
            && response["acks"]
                .as_array()
                .is_some_and(|acks| acks.iter().all(|a| a["status"] == "accepted"))
        {
            response["states"] = json!(
                states
                    .iter()
                    .cloned()
                    .map(|state| progress_delta(state, before))
                    .collect::<Vec<_>>()
            );
            encoded = go_json(&response)?;
        }
        tx.commit().await?;
        if c.revision != before {
            self.notify_data(&p.account, &p.device, &c.cursor_v3(&p.account), data);
        }
        respond(ctx, encoded)
    }
    pub async fn pull_v3(&self, ctx: &mut Context) -> Result<Response> {
        let p = self.authenticate(ctx).await?;
        let body: Pull = ctx.decode(8192, false).await?;
        if let Some(r) = sqlx::query("SELECT a.epoch,a.cursor_key,a.revision,a.floor,a.library_epoch,d.sync_epoch,d.sync_ack FROM sync_accounts a JOIN devices d ON d.account_id=a.account_id WHERE a.account_id=$1 AND d.id=$2").bind(&p.account).bind(&p.device).fetch_optional(&self.db).await? {
            if r.try_get::<String, _>("library_epoch")? != body.library_epoch {
                return Err(Error::Protocol(409, "library_replaced"));
            }
            let c = Clock {
                epoch: r.try_get("epoch")?,
                key: r.try_get("cursor_key")?,
                revision: r.try_get("revision")?,
                floor: r.try_get("floor")?,
            };
            let from = cursor(&p.account, &c, &body.cursor)?;
            if from == c.revision {
                if r.try_get::<Option<String>, _>("sync_epoch")?.as_deref() != Some(c.epoch.as_str())
                    || r.try_get::<i64, _>("sync_ack")? < from
                {
                    sqlx::query(ACK)
                        .bind(&p.account)
                        .bind(&p.device)
                        .bind(&c.epoch)
                        .bind(from)
                        .execute(&self.db)
                        .await?;
                }
                return pull_response(ctx, &p.account, &c, from, from, Vec::new(), false, 0);
            }
        }
        let mut tx = self.lock(&p, false).await?;
        check_epoch(&mut tx, &p.account, &body.library_epoch).await?;
        let c = clock(&mut tx, &p.account).await?;
        let from = cursor(&p.account, &c, &body.cursor)?;
        let rows=sqlx::query("SELECT state FROM sync_entities WHERE account_id=$1 AND (state->>'revision')::bigint>$2 ORDER BY (state->>'revision')::bigint LIMIT 1001").bind(&p.account).bind(from).fetch_all(&mut *tx).await?;
        let mut items = Vec::new();
        let mut size = 0;
        let mut next = from;
        let mut more = false;
        let mut hidden_count = 0u32;
        let lenient = ctx.lenient();
        for (i, row) in rows.into_iter().enumerate() {
            let mut state: Value = row.try_get("state")?;
            crate::e2ee::redact_legacy(&mut state);
            if ctx.feature("progress_delta_v1") {
                state = progress_delta(state, from);
            }
            let len = go_json(&state)?.len();
            if i == 1000 || (!items.is_empty() && size + len > 2 << 20) {
                more = true;
                break;
            }
            next = integer(state["revision"].as_str().unwrap_or(""))
                .ok_or(Error::Protocol(503, "unavailable"))?;
            if !lenient && hidden(&state) {
                hidden_count += 1;
                continue;
            }
            size += len;
            items.push(state);
        }
        if !more {
            next = c.revision;
        }
        sqlx::query(ACK)
            .bind(&p.account)
            .bind(&p.device)
            .bind(&c.epoch)
            .bind(from)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        pull_response(ctx, &p.account, &c, from, next, items, more, hidden_count)
    }
    pub async fn snapshot_v3(&self, ctx: &mut Context) -> Result<Response> {
        let p = self.authenticate(ctx).await?;
        let body: Snapshot = ctx.decode(8192, false).await?;
        let mut tx = self.lock(&p, true).await?;
        let c = clock(&mut tx, &p.account).await?;
        let (anchor, after, expires) = if body.page.is_empty() {
            (
                c.revision,
                String::new(),
                chrono::Utc::now().timestamp() + 1800,
            )
        } else {
            let raw = c
                .verify(&p.account, "page-v3", &body.page)
                .ok_or(Error::Protocol(400, "invalid_page"))?;
            serde_json::from_str::<(i64, String, i64)>(&raw)
                .map_err(|_| Error::Protocol(400, "invalid_page"))?
        };
        if expires < chrono::Utc::now().timestamp() || anchor < c.floor || anchor > c.revision {
            return Err(Error::Protocol(410, "snapshot_expired"));
        }
        let rows=sqlx::query("SELECT id,state FROM sync_entities WHERE account_id=$1 AND id>$2 ORDER BY id LIMIT 1001").bind(&p.account).bind(&after).fetch_all(&mut *tx).await?;
        let mut items = Vec::new();
        let mut size = 0;
        let mut last = after;
        let mut more = false;
        let lenient = ctx.lenient();
        for (i, row) in rows.into_iter().enumerate() {
            let mut state: Value = row.try_get("state")?;
            crate::e2ee::redact_legacy(&mut state);
            let len = go_json(&state)?.len();
            if i == 1000 || (!items.is_empty() && size + len > 2 << 20) {
                more = true;
                break;
            }
            last = row.try_get("id")?;
            if !lenient && hidden(&state) {
                continue;
            }
            size += len;
            items.push(state);
        }
        let epoch: String =
            sqlx::query_scalar("SELECT library_epoch FROM sync_accounts WHERE account_id=$1")
                .bind(&p.account)
                .fetch_one(&mut *tx)
                .await?;
        let sequence: Option<i64> =
            sqlx::query_scalar("SELECT sequence FROM sync_receipts_v3 WHERE device_id=$1")
                .bind(&p.device)
                .fetch_optional(&mut *tx)
                .await?;
        tx.commit().await?;
        let page = if more {
            c.sign(
                &p.account,
                "page-v3",
                &serde_json::to_string(&(anchor, last, expires))?,
            )
        } else {
            String::new()
        };
        let next = if more {
            String::new()
        } else {
            c.cursor_at(&p.account, anchor)
        };
        if !body.page.is_empty() {
            ctx.log("paged", 1);
        }
        ctx.log("items", items.len());
        if !more {
            ctx.log("last", 1);
        }
        respond(
            ctx,
            go_json(
                &json!({"items":items,"next_page":page,"cursor":next,"library_epoch":epoch,"sequence":sequence.unwrap_or(0).to_string()}),
            )?,
        )
    }
}

const ACK: &str = "UPDATE devices SET sync_epoch=$3,sync_ack=CASE WHEN sync_epoch=$3 THEN GREATEST(sync_ack,$4) ELSE $4 END WHERE account_id=$1 AND id=$2 AND (sync_epoch IS DISTINCT FROM $3 OR sync_ack<$4)";

fn progress_delta(mut state: Value, from: i64) -> Value {
    let revision = |v: &Value| v.as_str().and_then(integer).unwrap_or(0);
    if state["deleted"] != false || revision(&state["lifecycle_revision"]) > from {
        return state;
    }
    let Some(fields) = state["fields"].as_object() else {
        return state;
    };
    let changed = |field: &Value| {
        revision(&field["revision"]) > from
            || field["candidates"].as_object().is_some_and(|candidates| {
                candidates
                    .values()
                    .any(|candidate| revision(&candidate["revision"]) > from)
            })
    };
    if fields.len() < 2
        || !fields.get("progress").is_some_and(changed)
        || fields
            .iter()
            .any(|(name, field)| name != "progress" && changed(field))
    {
        return state;
    }
    let progress = state["fields"]["progress"].clone();
    state["fields"] = json!({"progress":progress});
    state["delta"] = json!(true);
    state
}

fn live_data(
    account: &str,
    c: &Clock,
    before: i64,
    library_epoch: &str,
    states: &[Value],
) -> Result<Option<std::sync::Arc<crate::server::LiveData>>> {
    let changed: Vec<Value> = states
        .iter()
        .filter(|state| state["revision"].as_str().and_then(integer).unwrap_or(0) > before)
        .cloned()
        .collect();
    if changed.is_empty() {
        return Ok(None);
    }
    let hidden = changed.iter().any(hidden);
    let mut frame = json!({"type":"changed", "from_cursor":c.cursor_at(account,before), "cursor":c.cursor_v3(account), "library_epoch":library_epoch, "changes":changed});
    let full = go_json(&frame)?;
    if full.len() > 128 << 10 {
        return Ok(None);
    }
    frame["changes"] = json!(
        changed
            .into_iter()
            .map(|state| progress_delta(state, before))
            .collect::<Vec<_>>()
    );
    let delta = go_json(&frame)?;
    if delta.len() > 128 << 10 {
        return Ok(None);
    }
    Ok(Some(std::sync::Arc::new(crate::server::LiveData {
        full: String::from_utf8(full).map_err(|_| Error::Protocol(503, "unavailable"))?,
        delta: String::from_utf8(delta).map_err(|_| Error::Protocol(503, "unavailable"))?,
        hidden,
    })))
}

#[allow(clippy::too_many_arguments)]
fn pull_response(
    ctx: &mut Context,
    account: &str,
    c: &Clock,
    from: i64,
    next: i64,
    items: Vec<Value>,
    more: bool,
    hidden_count: u32,
) -> Result<Response> {
    ctx.log("from", from);
    ctx.log("next", next);
    ctx.log("changes", items.len());
    if more {
        ctx.log("more", 1);
    }
    if hidden_count > 0 {
        ctx.log("hidden", hidden_count);
    }
    ctx.silent = items.is_empty() && !more;
    ctx.cursor_rev = next.to_string();
    respond(
        ctx,
        go_json(&json!({"changes":items,"next_cursor":c.cursor_at(account,next),"has_more":more}))?,
    )
}

pub(crate) fn hidden(state: &Value) -> bool {
    serde_json::from_value::<crate::protocol::EntityKey>(state["entity"].clone())
        .is_ok_and(|key| key.opaque())
}

async fn receipt_bytes(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    account: &str,
    raw: Vec<u8>,
    replay: bool,
) -> Result<(Value, Vec<u8>)> {
    let mut receipt: Value = serde_json::from_slice(&raw)?;
    let ids: Vec<&str> = receipt["acks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| a["state_id"].as_str())
        .collect();
    let states: Vec<Value> = sqlx::query_scalar(
        "SELECT state FROM sync_entities WHERE account_id=$1 AND id=ANY($2) ORDER BY id",
    )
    .bind(account)
    .bind(&ids)
    .fetch_all(&mut **tx)
    .await?;
    receipt["states"] = json!(states);
    crate::e2ee::redact_legacy(&mut receipt);
    let encoded = go_json(&receipt)?;
    if encoded.len() > 8 << 20 {
        if !replay {
            return Err(Error::Protocol(413, "batch_too_large"));
        }
        receipt["states"] = json!([]);
        receipt["resnapshot"] = json!(true);
        let encoded = go_json(&receipt)?;
        return Ok((receipt, encoded));
    }
    Ok((receipt, encoded))
}

pub async fn retire_legacy(db: &sqlx::PgPool) -> Result<()> {
    let mut tx = db.begin().await?;
    sqlx::query("SELECT id FROM accounts ORDER BY id FOR UPDATE")
        .fetch_all(&mut *tx)
        .await?;
    sqlx::raw_sql(include_str!("../retire-legacy.sql"))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

pub async fn prune(db: &sqlx::PgPool, active_only: bool) -> Result<()> {
    sqlx::raw_sql("DELETE FROM passkey_ceremonies WHERE expires_at<now(); DELETE FROM passkey_app_flows WHERE expires_at<now(); DELETE FROM rate_limits WHERE until_at<now(); DELETE FROM sync_library_replacements_glitch WHERE expires_at<now(); DELETE FROM traffic_hourly t WHERE (t.hour AT TIME ZONE 'utc')::date<(now() AT TIME ZONE 'utc')::date-90 OR NOT EXISTS (SELECT 1 FROM accounts a WHERE a.id=t.account_id)").execute(db).await?;
    let accounts: Vec<String> = sqlx::query_scalar(if active_only {
        "SELECT account_id FROM sync_accounts a WHERE EXISTS (SELECT 1 FROM devices d WHERE d.account_id=a.account_id AND d.last_seen>now()-interval '1 hour')"
    } else {
        "SELECT account_id FROM sync_accounts"
    })
    .fetch_all(db)
    .await?;
    for account in accounts {
        let mut tx = db.begin().await?;
        if sqlx::query("SELECT id FROM accounts WHERE id=$1 FOR UPDATE SKIP LOCKED")
            .bind(&account)
            .fetch_optional(&mut *tx)
            .await?
            .is_none()
        {
            continue;
        }
        sqlx::query(r#"WITH acknowledged AS (
 SELECT COALESCE(min(CASE WHEN d.sync_epoch=c.epoch THEN d.sync_ack ELSE 0 END) FILTER (WHERE d.id IS NOT NULL),c.revision) AS revision
 FROM sync_accounts c LEFT JOIN devices d ON d.account_id=c.account_id AND NOT d.revoked AND d.web_hash IS NULL AND d.last_seen>now()-interval '7 days' AND (d.api_hash IS NOT NULL OR (d.expires_at>now() AND d.refresh_expires>now())) WHERE c.account_id=$1 GROUP BY c.revision
), dead AS MATERIALIZED (
 SELECT id,state FROM sync_entities WHERE account_id=$1 AND state->>'deleted'='true' AND (state->>'revision')::bigint<=(SELECT revision FROM acknowledged) LIMIT 1000
), targets AS (
 SELECT id FROM dead UNION SELECT e.id FROM sync_entities e JOIN dead d ON d.state#>>'{entity,kind}'='work' AND e.state#>>'{entity,kind}'='chapter' AND e.state#>>'{entity,source_key}'=d.state#>>'{entity,source_key}' AND e.state#>>'{entity,work_url}'=d.state#>>'{entity,url}' WHERE e.account_id=$1
), removed AS (
 DELETE FROM sync_entities WHERE account_id=$1 AND id IN (SELECT id FROM targets) RETURNING (state->>'revision')::bigint AS revision
) UPDATE sync_accounts SET floor=GREATEST(floor,COALESCE((SELECT max(revision) FROM removed),floor)) WHERE account_id=$1"#).bind(&account).execute(&mut *tx).await?;
        tx.commit().await?;
    }
    Ok(())
}

#[cfg(test)]
mod performance_tests {
    use super::*;
    #[test]
    fn shared_progress_vectors() {
        let vectors: Vec<Value> =
            serde_json::from_str(include_str!("../tests/performance-vectors.json")).unwrap();
        for vector in vectors {
            let from = integer(vector["from_revision"].as_str().unwrap()).unwrap();
            assert_eq!(
                progress_delta(vector["state"].clone(), from),
                vector["wire"],
                "{}",
                vector["name"]
            );
        }
    }
    #[test]
    fn ws_payload_is_bounded_and_excludes_unchanged_states() {
        let c = Clock {
            epoch: "epoch".into(),
            key: "key".into(),
            revision: 11,
            floor: 0,
        };
        let vectors: Vec<Value> =
            serde_json::from_str(include_str!("../tests/performance-vectors.json")).unwrap();
        assert!(
            live_data("account", &c, 11, "", &[vectors[0]["state"].clone()])
                .unwrap()
                .is_none()
        );
        let data = live_data(
            "account",
            &c,
            10,
            "library",
            &[vectors[0]["base"].clone(), vectors[0]["state"].clone()],
        )
        .unwrap()
        .unwrap();
        let frame: Value = serde_json::from_str(&data.delta).unwrap();
        assert_eq!(frame["changes"], json!([vectors[0]["wire"]]));
        assert_eq!(frame["library_epoch"], "library");
        assert_eq!(
            c.verify(
                "account",
                "cursor-v3",
                frame["from_cursor"].as_str().unwrap()
            ),
            Some("10".into())
        );
        let mut huge = vectors[0]["state"].clone();
        huge["fields"]["large"] = json!({"revision":"11","value":"x".repeat(128 << 10)});
        assert!(live_data("account", &c, 10, "", &[huge]).unwrap().is_none());
    }
}
