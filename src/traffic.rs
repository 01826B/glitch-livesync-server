use crate::{
    engine::{Error, Result},
    server::{Context, Server, json_response},
};
use axum::response::Response;
use chrono::{DateTime, DurationRound, NaiveDate, TimeDelta, Utc};
use serde_json::{Map, Value, json};
use sqlx::{PgPool, Row};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

pub const RETENTION_DAYS: i32 = 90;
type Key = (String, String, DateTime<Utc>, &'static str);

#[derive(Clone, Default)]
pub struct Traffic(Arc<Mutex<HashMap<Key, [i64; 3]>>>);

pub fn kind(path: &str) -> &'static str {
    if path.starts_with("/api/live/v3/web/") {
        return "web";
    }
    match path.rsplit('/').next().unwrap_or("") {
        "push" => "push",
        "pull" => "pull",
        "snapshot" => "snapshot",
        "replace-library" => "replace",
        "events" => "events",
        _ => "other",
    }
}

impl Traffic {
    #[allow(clippy::too_many_arguments)]
    pub fn add(
        &self,
        account: &str,
        device: &str,
        at: DateTime<Utc>,
        kind: &'static str,
        received: u64,
        sent: u64,
        requests: u64,
    ) {
        let hour = at.duration_trunc(TimeDelta::hours(1)).unwrap_or(at);
        let mut map = self.0.lock().unwrap();
        let entry = map
            .entry((account.into(), device.into(), hour, kind))
            .or_default();
        for (total, n) in entry.iter_mut().zip([received, sent, requests]) {
            *total = total.saturating_add(n.min(i64::MAX as u64) as i64);
        }
    }
    pub async fn flush(&self, db: &PgPool) -> Result<()> {
        let pending = std::mem::take(&mut *self.0.lock().unwrap());
        if pending.is_empty() {
            return Ok(());
        }
        let (mut accounts, mut devices, mut hours, mut kinds) = (vec![], vec![], vec![], vec![]);
        let (mut received, mut sent, mut requests) = (vec![], vec![], vec![]);
        for ((account, device, hour, kind), n) in &pending {
            accounts.push(account.clone());
            devices.push(device.clone());
            hours.push(*hour);
            kinds.push(kind.to_string());
            received.push(n[0]);
            sent.push(n[1]);
            requests.push(n[2]);
        }
        let result = sqlx::query("INSERT INTO traffic_hourly(account_id,device_id,hour,kind,received,sent,requests) SELECT * FROM unnest($1::text[],$2::text[],$3::timestamptz[],$4::text[],$5::bigint[],$6::bigint[],$7::bigint[]) ON CONFLICT(account_id,hour,device_id,kind) DO UPDATE SET received=traffic_hourly.received+excluded.received,sent=traffic_hourly.sent+excluded.sent,requests=traffic_hourly.requests+excluded.requests")
            .bind(accounts).bind(devices).bind(hours).bind(kinds).bind(received).bind(sent).bind(requests)
            .execute(db).await;
        if let Err(error) = result {
            let mut map = self.0.lock().unwrap();
            for (key, n) in pending {
                let entry = map.entry(key).or_default();
                for (total, n) in entry.iter_mut().zip(n) {
                    *total = total.saturating_add(n);
                }
            }
            return Err(error.into());
        }
        Ok(())
    }
}

fn bump(target: &mut Value, n: [i64; 3]) {
    for (name, n) in ["received", "sent", "requests"].into_iter().zip(n) {
        target[name] = json!(target[name].as_i64().unwrap_or(0) + n);
    }
}

pub fn offset(query: &str) -> Result<i32> {
    url::form_urlencoded::parse(query.as_bytes())
        .find(|(k, _)| k == "offset")
        .map_or(Some(0), |(_, v)| v.parse::<i32>().ok())
        .filter(|minutes| (-720..=840).contains(minutes))
        .ok_or(Error::Protocol(400, "invalid_request"))
}

fn zone(offset: i32) -> String {
    if offset == 0 {
        return "UTC".into();
    }
    format!(
        "{}{:02}:{:02}",
        if offset < 0 { '-' } else { '+' },
        offset.abs() / 60,
        offset.abs() % 60
    )
}

pub async fn report(db: &PgPool, account: &str, days: i32, offset: i32) -> Result<Value> {
    let rows = sqlx::query("SELECT ((hour AT TIME ZONE 'utc')+make_interval(mins=>$3))::date AS day,device_id,kind,sum(received)::bigint AS received,sum(sent)::bigint AS sent,sum(requests)::bigint AS requests FROM traffic_hourly WHERE account_id=$1 AND ((hour AT TIME ZONE 'utc')+make_interval(mins=>$3))::date>((now() AT TIME ZONE 'utc')+make_interval(mins=>$3))::date-$2 GROUP BY 1,2,3 ORDER BY 1,2,3")
        .bind(account).bind(days).bind(offset).fetch_all(db).await?;
    let mut result: Vec<Value> = Vec::new();
    for row in rows {
        let day = row.try_get::<NaiveDate, _>("day")?.to_string();
        let n = [
            row.try_get("received")?,
            row.try_get("sent")?,
            row.try_get("requests")?,
        ];
        if result.last().is_none_or(|last| last["day"] != day.as_str()) {
            result.push(json!({"day":day,"devices":Map::new(),"kinds":Map::new()}));
        }
        let entry = result.last_mut().unwrap();
        bump(entry, n);
        bump(
            &mut entry["devices"][row.try_get::<String, _>("device_id")?],
            n,
        );
        bump(&mut entry["kinds"][row.try_get::<String, _>("kind")?], n);
    }
    Ok(
        json!({"timezone":zone(offset),"offset_minutes":offset,"retention_days":RETENTION_DAYS,"days":result}),
    )
}

pub async fn recent(
    db: &PgPool,
    accounts: Option<&[&str]>,
    offset: i32,
) -> Result<HashMap<String, (i64, i64)>> {
    let rows = sqlx::query("WITH t AS (SELECT (date_trunc('day',(now() AT TIME ZONE 'utc')+make_interval(mins=>$2))-make_interval(mins=>$2)) AT TIME ZONE 'utc' AS today) SELECT account_id,COALESCE(sum(received+sent) FILTER (WHERE hour>=today),0)::bigint AS today,sum(received+sent)::bigint AS week FROM traffic_hourly,t WHERE ($1::text[] IS NULL OR account_id=ANY($1)) AND hour>=today-interval '6 days' GROUP BY account_id")
        .bind(accounts).bind(offset).fetch_all(db).await?;
    let mut result = HashMap::new();
    for row in rows {
        result.insert(
            row.try_get("account_id")?,
            (row.try_get("today")?, row.try_get("week")?),
        );
    }
    Ok(result)
}

impl Server {
    pub async fn traffic_for(&self, account: &str, days: i32, offset: i32) -> Result<Value> {
        self.traffic.flush(&self.db).await?;
        report(&self.db, account, days, offset).await
    }
    pub async fn traffic_stats(&self, ctx: &mut Context) -> Result<Response> {
        let p = self.authenticate(ctx).await?;
        let days = url::form_urlencoded::parse(ctx.query.as_bytes())
            .find(|(k, _)| k == "days")
            .map_or(Some(30), |(_, v)| v.parse::<i32>().ok())
            .filter(|n| (1..=RETENTION_DAYS).contains(n))
            .ok_or(Error::Protocol(400, "invalid_request"))?;
        let offset = offset(&ctx.query)?;
        Ok(json_response(
            200,
            self.traffic_for(&p.account, days, offset).await?,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn counters_add_per_key_and_classify_paths() {
        let t = Traffic::default();
        let at = |minute| {
            NaiveDate::from_ymd_opt(2026, 11, 25)
                .unwrap()
                .and_hms_opt(14, minute, 30)
                .unwrap()
                .and_utc()
        };
        let hour = at(0) - TimeDelta::seconds(30);
        t.add("a", "d", at(5), "push", 10, 20, 1);
        t.add("a", "d", at(55), "push", 5, 1, 1);
        t.add("a", "d", at(5) + TimeDelta::hours(1), "push", 1, 1, 1);
        t.add("a", "d", at(5), "pull", u64::MAX, 0, 1);
        let map = t.0.lock().unwrap();
        assert_eq!(map[&("a".into(), "d".into(), hour, "push")], [15, 21, 2]);
        assert_eq!(map[&("a".into(), "d".into(), hour, "pull")][0], i64::MAX);
        assert_eq!(map.len(), 3);
        assert_eq!(zone(0), "UTC");
        assert_eq!(zone(540), "+09:00");
        assert_eq!(zone(-210), "-03:30");
        assert_eq!(offset("days=7").unwrap(), 0);
        assert_eq!(offset("days=7&offset=540").unwrap(), 540);
        for bad in ["offset=x", "offset=841", "offset=-721"] {
            assert!(offset(bad).is_err());
        }
        for (path, expected) in [
            ("/api/live/v3/push", "push"),
            ("/api/live/v3/pull", "pull"),
            ("/api/live/v3/snapshot", "snapshot"),
            ("/api/live/v3/replace-library", "replace"),
            ("/api/live/v3/events", "events"),
            ("/api/live/v3/devices", "other"),
            ("/api/live/v3/web/devices", "web"),
        ] {
            assert_eq!(kind(path), expected);
        }
    }
}
