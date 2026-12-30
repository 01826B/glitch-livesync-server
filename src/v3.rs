use crate::{
    engine::{Batch, Error, Result},
    protocol::{Clock, digest, go_json, integer},
    server::{Context, Server},
    settings::{EntryRole, entry_role},
    sync::{SyncRequest, clock_at, library_clock, respond, respond_states},
};
use axum::response::Response;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::Row;
use std::{
    borrow::Cow,
    collections::{BTreeMap, HashSet},
};

fn cursor(account: &str, c: &Clock, raw: &str) -> Result<i64> {
    if raw.is_empty() {
        return Err(Error::Protocol(409, "snapshot_required"));
    }
    let n = c
        .verify(account, "cursor-v3", raw)
        .as_deref()
        .and_then(integer)
        .ok_or(Error::Protocol(400, "invalid_cursor"))?
        & !crate::protocol::PARTIAL;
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
    #[serde(deserialize_with = "crate::protocol::present")]
    kinds: Option<Vec<String>>,
}
const KINDS: [&str; 4] = ["category", "chapter", "settings", "work"];
fn valid_kinds(kinds: &[String]) -> bool {
    !kinds.is_empty()
        && kinds.iter().all(|kind| KINDS.contains(&kind.as_str()))
        && kinds.iter().collect::<HashSet<_>>().len() == kinds.len()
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
        let mut c = clock_at(&mut tx, &p.account, &body.library_epoch).await?;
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
                ctx.log("replay", 1);
                let (mut receipt, states) =
                    receipt_states(&mut tx, &p.account, &go_json(&receipt)?).await?;
                let mut encoded = with_items(&receipt, "states", &encode(&states)?)?;
                if encoded.len() > 8 << 20 {
                    receipt["resnapshot"] = json!(true);
                    encoded = go_json(&receipt)?;
                }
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
            if let Some(id) = ack.state_id {
                item["state_id"] = json!(id);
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
        sqlx::query("WITH receipt AS (INSERT INTO sync_receipts_v3 VALUES($1,$2,$3,$4,$5) ON CONFLICT(device_id) DO UPDATE SET sequence=excluded.sequence,id=excluded.id,digest=excluded.digest,receipt=excluded.receipt) UPDATE sync_accounts SET revision=$7 WHERE account_id=$6 AND revision<>$7").bind(&p.device).bind(sequence).bind(&body.id).bind(hash).bind(packed).bind(&p.account).bind(c.revision).execute(&mut *tx).await?;
        let (response, states) = receipt_states(&mut tx, &p.account, &raw).await?;
        let full = encode(&states)?;
        let mut encoded = with_items(&response, "states", &full)?;
        if encoded.len() > 8 << 20 {
            return Err(Error::Protocol(413, "batch_too_large"));
        }
        let changed: Vec<&Value> = states.iter().collect();
        let raw: Vec<&[u8]> = full.iter().map(Vec::as_slice).collect();
        let mut data = None;
        if c.revision != before {
            data = live_data(
                &p.account,
                &c,
                before,
                &body.library_epoch,
                &changed,
                &raw,
                encoded.len() <= LIVE_LIMIT,
            )?;
        }
        if ctx.feature("compact_receipt_v1")
            && from == before
            && status_counts.keys().all(|status| status == "accepted")
        {
            let short = if ctx.feature("field_delta_v1") {
                Short::Fields
            } else {
                Short::Progress
            };
            encoded = with_items(
                &response,
                "states",
                &shorten(&changed, &raw, short, before)?,
            )?;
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
        let c = clock_at(&mut tx, &p.account, &body.library_epoch).await?;
        let from = cursor(&p.account, &c, &body.cursor)?;
        let rows=sqlx::query("SELECT state FROM sync_entities WHERE account_id=$1 AND (state->>'revision')::bigint>$2 ORDER BY (state->>'revision')::bigint LIMIT 1001").bind(&p.account).bind(from).fetch_all(&mut *tx).await?;
        let mut items = Vec::new();
        let mut size = 0;
        let mut next = from;
        let mut more = false;
        let mut hidden_count = 0u32;
        let lenient = ctx.lenient();
        let short = if Clock::is_complete(&body.cursor) {
            Short::of(ctx)
        } else {
            Short::Whole
        };
        for (i, row) in rows.into_iter().enumerate() {
            let mut state: Value = row.try_get("state")?;
            crate::e2ee::redact_legacy(&mut state);
            if let Some(short) = short.state(&state, from) {
                state = short;
            }
            let raw = go_json(&state)?;
            if i == 1000 || (!items.is_empty() && size + raw.len() > 2 << 20) {
                more = true;
                break;
            }
            next = integer(state["revision"].as_str().unwrap_or(""))
                .ok_or(Error::Protocol(503, "unavailable"))?;
            if !lenient && hidden(&state) {
                hidden_count += 1;
                continue;
            }
            size += raw.len();
            items.push(raw);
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
        if let Some(kinds) = &body.kinds
            && (!body.page.is_empty() || !valid_kinds(kinds))
        {
            return Err(Error::Protocol(400, "invalid_request"));
        }
        let mut tx = self.lock(&p, true).await?;
        let (c, epoch) = library_clock(&mut tx, &p.account).await?;
        let (anchor, after, expires, kinds) = if body.page.is_empty() {
            (
                c.revision,
                String::new(),
                chrono::Utc::now().timestamp() + 1800,
                body.kinds,
            )
        } else if let Some(raw) = c.verify(&p.account, "page-v3", &body.page) {
            let (anchor, after, expires) = serde_json::from_str::<(i64, String, i64)>(&raw)
                .map_err(|_| Error::Protocol(400, "invalid_page"))?;
            (anchor, after, expires, None)
        } else {
            let raw = c
                .verify(&p.account, "page-kinds-v3", &body.page)
                .ok_or(Error::Protocol(400, "invalid_page"))?;
            let (anchor, after, expires, kinds) =
                serde_json::from_str::<(i64, String, i64, Vec<String>)>(&raw)
                    .map_err(|_| Error::Protocol(400, "invalid_page"))?;
            (anchor, after, expires, Some(kinds))
        };
        if expires < chrono::Utc::now().timestamp() || anchor < c.floor || anchor > c.revision {
            return Err(Error::Protocol(410, "snapshot_expired"));
        }
        let rows = if let Some(kinds) = &kinds {
            sqlx::query("SELECT id,state FROM sync_entities WHERE account_id=$1 AND id>$2 AND state#>>'{entity,kind}'=ANY($3) ORDER BY id LIMIT 1001").bind(&p.account).bind(&after).bind(kinds).fetch_all(&mut *tx).await?
        } else {
            sqlx::query("SELECT id,state FROM sync_entities WHERE account_id=$1 AND id>$2 ORDER BY id LIMIT 1001").bind(&p.account).bind(&after).fetch_all(&mut *tx).await?
        };
        let mut items = Vec::new();
        let mut size = 0;
        let mut last = after;
        let mut more = false;
        let lenient = ctx.lenient();
        for (i, row) in rows.into_iter().enumerate() {
            let mut state: Value = row.try_get("state")?;
            crate::e2ee::redact_legacy(&mut state);
            let raw = go_json(&state)?;
            if i == 1000 || (!items.is_empty() && size + raw.len() > 2 << 20) {
                more = true;
                break;
            }
            last = row.try_get("id")?;
            if !lenient && hidden(&state) {
                continue;
            }
            size += raw.len();
            items.push(raw);
        }
        let sequence: Option<i64> =
            sqlx::query_scalar("SELECT sequence FROM sync_receipts_v3 WHERE device_id=$1")
                .bind(&p.device)
                .fetch_optional(&mut *tx)
                .await?;
        tx.commit().await?;
        let page = match (&kinds, more) {
            (_, false) => String::new(),
            (None, true) => c.sign(
                &p.account,
                "page-v3",
                &serde_json::to_string(&(anchor, last, expires))?,
            ),
            (Some(kinds), true) => c.sign(
                &p.account,
                "page-kinds-v3",
                &serde_json::to_string(&(anchor, last, expires, kinds))?,
            ),
        };
        let next = if more || kinds.is_some() {
            String::new()
        } else {
            c.cursor_at(&p.account, anchor)
        };
        if let Some(kinds) = &kinds {
            ctx.log("kinds", kinds.join(","));
        }
        if !body.page.is_empty() {
            ctx.log("paged", 1);
        }
        ctx.log("items", items.len());
        if !more {
            ctx.log("last", 1);
        }
        respond_states(
            ctx,
            with_items(
                &json!({"items":[],"next_page":page,"cursor":next,"library_epoch":epoch,"sequence":sequence.unwrap_or(0).to_string()}),
                "items",
                &items,
            )?,
        )
    }
}

const LIVE_LIMIT: usize = 128 << 10;
const ACK: &str = "UPDATE devices SET sync_epoch=$3,sync_ack=CASE WHEN sync_epoch=$3 THEN GREATEST(sync_ack,$4) ELSE $4 END WHERE account_id=$1 AND id=$2 AND (sync_epoch IS DISTINCT FROM $3 OR sync_ack<$4)";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Short {
    Whole,
    Progress,
    Fields,
}
impl Short {
    pub(crate) fn of(ctx: &Context) -> Self {
        if ctx.feature("field_delta_v1") {
            Self::Fields
        } else if ctx.feature("progress_delta_v1") {
            Self::Progress
        } else {
            Self::Whole
        }
    }
    fn state(self, state: &Value, from: i64) -> Option<Value> {
        let fields = match self {
            Self::Whole => return None,
            Self::Progress => changed_progress(state, from)?,
            Self::Fields => changed_fields(state, from)?,
        };
        let mut short: Map<String, Value> = state
            .as_object()?
            .iter()
            .filter(|(name, _)| *name != "fields")
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect();
        short.insert("fields".into(), Value::Object(fields));
        short.insert("delta".into(), json!(true));
        Some(Value::Object(short))
    }
}

fn changed_progress(state: &Value, from: i64) -> Option<Map<String, Value>> {
    let revision = |v: &Value| v.as_str().and_then(integer).unwrap_or(0);
    if state["deleted"] != false || revision(&state["lifecycle_revision"]) > from {
        return None;
    }
    let fields = state["fields"].as_object()?;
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
        return None;
    }
    Some(Map::from_iter([(
        "progress".into(),
        fields["progress"].clone(),
    )]))
}

fn changed_fields(state: &Value, from: i64) -> Option<Map<String, Value>> {
    let revision = |v: &Value| v["revision"].as_str().and_then(integer);
    let lifecycle = state["lifecycle_revision"].as_str().and_then(integer)?;
    if state["deleted"] != false || lifecycle > from || revision(state)? <= from {
        return None;
    }
    let fields = state["fields"].as_object()?;
    let settings = state["entity"]["kind"] == "settings";
    let mut changed = Map::new();
    for (name, field) in fields {
        let own = revision(field)?;
        let mut newer = own > from;
        for candidate in field["candidates"].as_object().into_iter().flatten() {
            newer |= revision(candidate.1)? > from;
        }
        if settings {
            match entry_role(name) {
                EntryRole::Map if newer => return None,
                EntryRole::PartOf(map) => {
                    newer |= fields
                        .get(&map)
                        .is_some_and(|map| revision(map) == Some(own));
                }
                _ => {}
            }
        }
        if newer {
            changed.insert(name.clone(), field.clone());
        }
    }
    (!changed.is_empty() && changed.len() < fields.len()).then_some(changed)
}

fn encode(states: &[Value]) -> Result<Vec<Vec<u8>>> {
    Ok(states
        .iter()
        .map(go_json)
        .collect::<std::result::Result<_, _>>()?)
}

fn shorten<'a>(
    states: &[&Value],
    full: &[&'a [u8]],
    short: Short,
    from: i64,
) -> Result<Vec<Cow<'a, [u8]>>> {
    states
        .iter()
        .zip(full)
        .map(|(state, raw)| match short.state(state, from) {
            Some(state) => Ok(go_json(&state)?.into()),
            None => Ok((*raw).into()),
        })
        .collect()
}

fn with_items(envelope: &Value, name: &str, items: &[impl AsRef<[u8]>]) -> Result<Vec<u8>> {
    let head = go_json(envelope)?;
    let marker = format!("\"{name}\":[]");
    let at = head
        .windows(marker.len())
        .position(|part| part == marker.as_bytes())
        .ok_or(Error::Protocol(503, "unavailable"))?
        + marker.len()
        - 1;
    let size: usize = items.iter().map(|item| item.as_ref().len() + 1).sum();
    let mut raw = Vec::with_capacity(head.len() + size);
    raw.extend_from_slice(&head[..at]);
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            raw.push(b',');
        }
        raw.extend_from_slice(item.as_ref());
    }
    raw.extend_from_slice(&head[at..]);
    Ok(raw)
}

fn live_data(
    account: &str,
    c: &Clock,
    before: i64,
    library_epoch: &str,
    states: &[&Value],
    full: &[&[u8]],
    small: bool,
) -> Result<Option<std::sync::Arc<crate::server::LiveData>>> {
    let mut changed = Vec::new();
    let mut raw = Vec::new();
    for (state, encoded) in states.iter().zip(full) {
        if state["revision"].as_str().and_then(integer).unwrap_or(0) > before {
            changed.push(*state);
            raw.push(*encoded);
        }
    }
    if changed.is_empty() {
        return Ok(None);
    }
    let frame = json!({"type":"changed", "from_cursor":c.cursor_at(account,before), "cursor":c.cursor_v3(account), "library_epoch":library_epoch, "changes":[]});
    let encoded = |items: &[Cow<[u8]>]| -> Result<Option<String>> {
        if items.iter().map(|item| item.len()).sum::<usize>() > LIVE_LIMIT {
            return Ok(None);
        }
        let raw = with_items(&frame, "changes", items)?;
        if raw.len() > LIVE_LIMIT {
            return Ok(None);
        }
        Ok(Some(
            String::from_utf8(raw).map_err(|_| Error::Protocol(503, "unavailable"))?,
        ))
    };
    let (mut whole, mut progress) = (None, None);
    if small {
        whole = encoded(&shorten(&changed, &raw, Short::Whole, before)?)?;
        progress = encoded(&shorten(&changed, &raw, Short::Progress, before)?)?;
        if whole.is_none() || progress.is_none() {
            (whole, progress) = (None, None);
        }
    }
    Ok(Some(std::sync::Arc::new(crate::server::LiveData {
        full: whole,
        progress,
        fields: encoded(&shorten(&changed, &raw, Short::Fields, before)?)?,
        hidden: changed.iter().any(|state| hidden(state)),
    })))
}

#[allow(clippy::too_many_arguments)]
fn pull_response(
    ctx: &mut Context,
    account: &str,
    c: &Clock,
    from: i64,
    next: i64,
    items: Vec<Vec<u8>>,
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
    let cursor = if more {
        c.partial_cursor(account, next)
    } else {
        c.cursor_at(account, next)
    };
    respond_states(
        ctx,
        with_items(
            &json!({"changes":[],"next_cursor":cursor,"has_more":more}),
            "changes",
            &items,
        )?,
    )
}

pub(crate) fn hidden(state: &Value) -> bool {
    serde_json::from_value::<crate::protocol::EntityKey>(state["entity"].clone())
        .is_ok_and(|key| key.opaque())
}

async fn receipt_states(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    account: &str,
    raw: &[u8],
) -> Result<(Value, Vec<Value>)> {
    let mut receipt: Value = serde_json::from_slice(raw)?;
    let ids: Vec<&str> = receipt["acks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| a["state_id"].as_str())
        .collect();
    let mut states: Vec<Value> = sqlx::query_scalar(
        "SELECT state FROM sync_entities WHERE account_id=$1 AND id=ANY($2) ORDER BY id",
    )
    .bind(account)
    .bind(&ids)
    .fetch_all(&mut **tx)
    .await?;
    receipt["states"] = json!([]);
    crate::e2ee::redact_legacy(&mut receipt);
    for state in &mut states {
        crate::e2ee::redact_legacy(state);
    }
    Ok((receipt, states))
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
                Short::Progress
                    .state(&vector["state"], from)
                    .unwrap_or_else(|| vector["state"].clone()),
                vector["wire"],
                "{}",
                vector["name"]
            );
        }
    }
    #[test]
    fn changed_fields_are_sent_only_when_nothing_can_be_missing() {
        let state = json!({"id":"a","entity":{"kind":"chapter"},"revision":"9","lifecycle_revision":"2","deleted":false,"fields":{
            "bookmark":{"revision":"8","value":true},
            "metadata":{"revision":"3","value":{}},
            "progress":{"revision":"4","value":{},"candidates":{"device":{"revision":"9","device_seq":"1","value":{}}}}}});
        let names = |state: &Value, from| {
            Short::Fields.state(state, from).map(|short| {
                assert_eq!(short["delta"], true);
                assert_eq!(short["revision"], state["revision"]);
                let fields = short["fields"].as_object().unwrap();
                assert!(fields.iter().all(|(k, v)| state["fields"][k] == *v));
                fields.keys().cloned().collect::<Vec<_>>().join(",")
            })
        };
        assert_eq!(names(&state, 5).unwrap(), "bookmark,progress");
        assert_eq!(names(&state, 8).unwrap(), "progress");
        assert_eq!(names(&state, 9), None);
        assert_eq!(names(&state, 2), None);
        assert_eq!(names(&state, 1), None);
        for (pointer, value) in [
            ("/deleted", json!(true)),
            ("/lifecycle_revision", json!("6")),
            ("/lifecycle_revision", json!(null)),
            ("/fields/metadata/revision", json!("x")),
            ("/fields/progress/candidates/device/revision", json!(null)),
        ] {
            let mut state = state.clone();
            *state.pointer_mut(pointer).unwrap() = value;
            assert_eq!(names(&state, 5), None, "{pointer}");
        }
        let settings = |map: &str| {
            json!({"entity":{"kind":"settings"},"revision":"9","lifecycle_revision":"1","deleted":false,"fields":{
                "preference.client.a":{"revision":"9","value":{}},
                "preference.client.b":{"revision":"2","value":{}},
                "preference.extension_exit":{"revision":map,"value":{}},
                "preference.extension_exit.1":{"revision":"3","value":{}},
                "preference.extension_exit.2":{"revision":"2","value":{}}}})
        };
        assert_eq!(
            names(&settings("3"), 5).unwrap(),
            "preference.client.a,preference.extension_exit.1"
        );
        assert_eq!(names(&settings("6"), 5), None);
    }
    fn live(c: &Clock, before: i64, epoch: &str, states: &[Value]) -> Option<Value> {
        let full = encode(states).unwrap();
        let states: Vec<&Value> = states.iter().collect();
        let full: Vec<&[u8]> = full.iter().map(Vec::as_slice).collect();
        live_data("account", c, before, epoch, &states, &full, true)
            .unwrap()
            .and_then(|data| data.progress.clone())
            .map(|raw| serde_json::from_str(&raw).unwrap())
    }
    #[test]
    fn items_are_spliced_into_the_same_bytes() {
        for items in [
            vec![],
            vec![json!({"b":"<&>\u{2028}","a":[1,2.5]})],
            vec![json!({"name":"\"items\":[]"}), json!(null), json!([])],
        ] {
            let whole =
                json!({"cursor":"C","items":items,"next_page":"\"items\":[]","sequence":"0"});
            let mut envelope = whole.clone();
            envelope["items"] = json!([]);
            assert_eq!(
                with_items(&envelope, "items", &encode(&items).unwrap()).unwrap(),
                go_json(&whole).unwrap()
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
        assert!(live(&c, 11, "", &[vectors[0]["state"].clone()]).is_none());
        let frame = live(
            &c,
            10,
            "library",
            &[vectors[0]["base"].clone(), vectors[0]["state"].clone()],
        )
        .unwrap();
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
        assert!(live(&c, 10, "", &[huge]).is_none());
    }
}
