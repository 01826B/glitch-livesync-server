const TOMBSTONES: &str = r#"WITH acknowledged AS (
 SELECT min(CASE WHEN d.sync_epoch=a.epoch THEN d.sync_ack ELSE 0 END) AS revision
 FROM devices d JOIN sync_accounts a USING(account_id)
 WHERE account_id=$1 AND d.web_hash IS NULL AND NOT d.revoked AND (d.api_hash IS NOT NULL OR (d.expires_at>now() AND d.refresh_expires>now()))),
dead AS (
 SELECT id, state#>>'{entity,source_key}' AS source_key, state#>>'{entity,url}' AS url FROM sync_entities
 WHERE account_id=$1 AND state#>>'{entity,kind}'='work' AND (state->>'deleted')::boolean
   AND (state->>'lifecycle_revision')::bigint <= COALESCE((SELECT revision FROM acknowledged),0)),
orphans AS (
 SELECT c.id FROM sync_entities c JOIN dead w ON w.source_key=c.state#>>'{entity,source_key}' AND w.url=c.state#>>'{entity,work_url}'
 WHERE c.account_id=$1 AND c.state#>>'{entity,kind}'='chapter')
"#;
use crate::engine::{Entity, Result};
use crate::protocol::{EntityKey, integer};
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

pub async fn prune_tombstones(db: &PgPool, account: &str, dry: bool) -> Result<(i64, i64)> {
    let mut tx = db.begin().await?;
    if !dry {
        sqlx::query("SELECT id FROM accounts WHERE id=$1 FOR UPDATE")
            .bind(account)
            .fetch_one(&mut *tx)
            .await?;
    }
    let query = format!(
        "{TOMBSTONES}{}",
        if dry {
            "SELECT (SELECT count(*) FROM dead) AS works,(SELECT count(*) FROM orphans) AS chapters"
        } else {
            ", removed AS (DELETE FROM sync_entities e WHERE e.account_id=$1 AND e.id IN (SELECT id FROM dead UNION SELECT id FROM orphans) RETURNING e.state#>>'{entity,kind}' AS kind) SELECT count(*) FILTER (WHERE kind='work') AS works,count(*) FILTER (WHERE kind='chapter') AS chapters FROM removed"
        }
    );
    let row = sqlx::query(&query)
        .bind(account)
        .fetch_one(&mut *tx)
        .await?;
    let result = (row.try_get("works")?, row.try_get("chapters")?);
    tx.commit().await?;
    Ok(result)
}
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Duplicates {
    pub merged_works: i64,
    pub merged_chapters: i64,
    pub moved_works: i64,
    pub moved_chapters: i64,
    pub left_works: i64,
    pub left_chapters: i64,
    pub reads_gained: i64,
    pub favorites_dropped: i64,
    pub chapters_lost: i64,
}
impl std::fmt::Display for Duplicates {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "merged works={} chapters={} moved works={} chapters={} left works={} chapters={} reads_gained={} favorites_dropped={} chapters_lost={}",
            self.merged_works,
            self.merged_chapters,
            self.moved_works,
            self.moved_chapters,
            self.left_works,
            self.left_chapters,
            self.reads_gained,
            self.favorites_dropped,
            self.chapters_lost
        )
    }
}

fn family(source_key: &str) -> Option<String> {
    let mut parts: Vec<Value> = serde_json::from_str(source_key).ok()?;
    (parts.len() == 4).then(|| {
        parts.remove(1);
        Value::Array(parts).to_string()
    })
}
fn keys(e: &Entity) -> impl Iterator<Item = &EntityKey> {
    std::iter::once(&e.entity).chain(e.aliases.iter())
}
fn at(e: &Entity) -> i64 {
    e.fields
        .get("history")
        .and_then(|f| f.value["at"].as_str())
        .and_then(integer)
        .unwrap_or(-1)
}
fn is(e: &Entity, field: &str, pointer: &str) -> bool {
    e.fields
        .get(field)
        .is_some_and(|f| f.value.pointer(pointer) == Some(&Value::Bool(true)))
}
fn merge(to: &mut Entity, from: &Entity, revision: &str, report: &mut Duplicates) -> bool {
    let mut changed = Vec::new();
    for field in ["metadata", "cover", "categories", "favorite"] {
        if !to.fields.contains_key(field)
            && let Some(f) = from.fields.get(field)
        {
            to.fields.insert(field.into(), f.clone());
            changed.push(field);
        }
    }
    if at(from) > at(to) {
        to.fields
            .insert("history".into(), from.fields["history"].clone());
        changed.push("history");
    }
    if to.entity.kind == "work" {
        if is(from, "favorite", "") && !is(to, "favorite", "") {
            report.favorites_dropped += 1;
        }
    } else {
        if is(from, "read_state", "/read") && !is(to, "read_state", "/read") {
            to.fields.entry("read_state".into()).or_default().value =
                json!({"read":true,"generation":to.read_generation});
            changed.push("read_state");
            report.reads_gained += 1;
        }
        if is(from, "bookmark", "") && !is(to, "bookmark", "") {
            to.fields.entry("bookmark".into()).or_default().value = json!(true);
            changed.push("bookmark");
        }
        if let Some(theirs) = from.fields.get("progress")
            && let Some(ours) = to.fields.get_mut("progress")
        {
            if theirs.value["kind"] == ours.value["kind"]
                && theirs.value["position"].as_f64() > ours.value["position"].as_f64()
            {
                ours.value = theirs.value.clone();
                changed.push("progress");
            }
            for (device, candidate) in &theirs.candidates {
                if ours.candidates.len() < 20 && !ours.candidates.contains_key(device) {
                    ours.candidates.insert(device.clone(), candidate.clone());
                    changed.push("progress");
                }
            }
        } else if let Some(theirs) = from.fields.get("progress") {
            to.fields.insert("progress".into(), theirs.clone());
            changed.push("progress");
        }
    }
    for field in &changed {
        to.fields.get_mut(*field).unwrap().revision = revision.into();
    }
    if !changed.is_empty() {
        to.revision = revision.into();
    }
    !changed.is_empty()
}

fn readdress(
    e: &mut Entity,
    source_key: &str,
    work: Option<&Entity>,
    revision: &str,
    index: &mut HashMap<String, String>,
    moved: &mut HashSet<String>,
) {
    for key in std::iter::once(&mut e.entity).chain(e.aliases.iter_mut()) {
        key.source_key = source_key.into();
        if let Some(work) = work {
            key.work_url = work.entity.url.clone();
        }
    }
    if let Some(work) = work {
        e.work_generation = work.generation.clone();
    }
    e.revision = revision.into();
    for key in keys(e) {
        index.insert(key.key(), e.id.clone());
    }
    moved.insert(e.id.clone());
}

pub async fn prune_duplicates(
    db: &PgPool,
    account: &str,
    source: &str,
    dry: bool,
) -> Result<Duplicates> {
    let mut tx = db.begin().await?;
    if !dry {
        sqlx::query("SELECT id FROM accounts WHERE id=$1 FOR UPDATE")
            .bind(account)
            .fetch_one(&mut *tx)
            .await?;
    }
    let mut all: BTreeMap<String, Entity> = BTreeMap::new();
    for state in sqlx::query_scalar::<_, Value>("SELECT state FROM sync_entities WHERE account_id=$1 AND state#>>'{entity,kind}' IN ('work','chapter')")
        .bind(account)
        .fetch_all(&mut *tx)
        .await?
    {
        let e: Entity = serde_json::from_value(state)?;
        all.insert(e.id.clone(), e);
    }
    let mut index: HashMap<String, String> = HashMap::new();
    let mut kept: HashMap<String, BTreeSet<String>> = HashMap::new();
    let mut children: HashMap<(String, String), Vec<String>> = HashMap::new();
    for e in all.values() {
        for key in keys(e) {
            index.insert(key.key(), e.id.clone());
        }
        let k = &e.entity;
        if k.kind == "chapter" {
            children
                .entry((k.source_key.clone(), k.work_url.clone()))
                .or_default()
                .push(e.id.clone());
        } else if !e.deleted
            && !k.source_key.contains(source)
            && let Some(f) = family(&k.source_key)
        {
            kept.entry(f).or_default().insert(k.source_key.clone());
        }
    }
    let mut c = crate::sync::clock(&mut tx, account).await?;
    let mut report = Duplicates::default();
    let (mut removed, mut moved, mut written) = (Vec::new(), HashSet::new(), HashSet::new());
    let works: Vec<String> = all
        .values()
        .filter(|e| e.entity.kind == "work" && !e.deleted && e.entity.source_key.contains(source))
        .map(|e| e.id.clone())
        .collect();
    for id in works {
        let from = all[&id].clone();
        let own = children
            .remove(&(from.entity.source_key.clone(), from.entity.url.clone()))
            .unwrap_or_default();
        let targets = family(&from.entity.source_key)
            .and_then(|f| kept.get(&f))
            .cloned()
            .unwrap_or_default();
        let find = |index: &HashMap<String, String>, e: &Entity, work_url: Option<&str>| {
            let mut found = BTreeSet::new();
            for source_key in &targets {
                for key in keys(e) {
                    let mut key = key.clone();
                    key.source_key = source_key.clone();
                    if let Some(url) = work_url {
                        key.work_url = url.into();
                    }
                    found.extend(index.get(&key.key()).cloned());
                }
            }
            found
        };
        let twins = find(&index, &from, None);
        let twin = twins.first().map(|id| all[id].clone());
        if twins.len() > 1
            || twin.as_ref().is_some_and(|t| t.deleted)
            || (twin.is_none() && targets.len() != 1)
        {
            report.left_works += 1;
            report.left_chapters += own.len() as i64;
            continue;
        }
        c.revision += 1;
        let revision = c.revision.to_string();
        let to = match twin {
            Some(mut to) => {
                if merge(&mut to, &from, &revision, &mut report) {
                    written.insert(to.id.clone());
                }
                removed.push(id);
                report.merged_works += 1;
                to
            }
            None => {
                let mut to = from;
                let source_key = targets.first().unwrap();
                readdress(&mut to, source_key, None, &revision, &mut index, &mut moved);
                report.moved_works += 1;
                to
            }
        };
        for id in own {
            let mut chapter = all[&id].clone();
            let twins = find(&index, &chapter, Some(&to.entity.url));
            match twins.first().map(|id| all[id].clone()) {
                _ if chapter.deleted => removed.push(id),
                Some(twin) if twin.deleted => {
                    report.chapters_lost += 1;
                    removed.push(id);
                }
                Some(mut twin) => {
                    if merge(&mut twin, &chapter, &revision, &mut report) {
                        written.insert(twin.id.clone());
                        all.insert(twin.id.clone(), twin);
                    }
                    report.merged_chapters += 1;
                    removed.push(id);
                }
                None => {
                    let source_key = &to.entity.source_key;
                    readdress(
                        &mut chapter,
                        source_key,
                        Some(&to),
                        &revision,
                        &mut index,
                        &mut moved,
                    );
                    all.insert(id, chapter);
                    report.moved_chapters += 1;
                }
            }
        }
        all.insert(to.id.clone(), to);
    }
    if dry || (removed.is_empty() && moved.is_empty()) {
        return Ok(report);
    }
    sqlx::query("DELETE FROM sync_entities WHERE account_id=$1 AND id=ANY($2)")
        .bind(account)
        .bind(&removed)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM sync_keys WHERE account_id=$1 AND entity_id=ANY($2)")
        .bind(account)
        .bind(moved.iter().collect::<Vec<_>>())
        .execute(&mut *tx)
        .await?;
    let (mut ids, mut states, mut key_names, mut key_ids) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for id in written.union(&moved) {
        let e = &all[id];
        ids.push(id.clone());
        states.push(serde_json::to_value(e)?);
        if moved.contains(id) {
            for key in keys(e) {
                key_names.push(key.key());
                key_ids.push(id.clone());
            }
        }
    }
    sqlx::query("UPDATE sync_entities e SET state=v.state FROM unnest($2::text[],$3::jsonb[]) AS v(id,state) WHERE e.account_id=$1 AND e.id=v.id")
        .bind(account)
        .bind(&ids)
        .bind(states)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO sync_keys SELECT $1,key,id FROM unnest($2::text[],$3::text[]) AS v(key,id)",
    )
    .bind(account)
    .bind(key_names)
    .bind(key_ids)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE sync_accounts SET revision=$2,floor=$2 WHERE account_id=$1")
        .bind(account)
        .bind(c.revision + 1)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(report)
}
