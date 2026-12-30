use crate::{
    engine::{Error, Result},
    protocol::digest,
    server::{Context, LiveEvent, Principal, Server},
    v3::Short,
};
use axum::{
    extract::ws::{Message, WebSocket},
    response::{IntoResponse, Response},
};
use serde_json::json;

pub(crate) fn ws_message_reason<E>(m: &Option<std::result::Result<Message, E>>) -> WsFrame {
    match m {
        Some(Ok(Message::Pong(_))) => WsFrame::Pong,
        Some(Ok(Message::Ping(_))) => WsFrame::Keep,
        Some(Err(_)) => WsFrame::Break("read_error"),
        Some(Ok(_)) | None => WsFrame::Break("peer_closed"),
    }
}
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum WsFrame {
    Keep,
    Pong,
    Break(&'static str),
}

pub(crate) fn event_action(e: &LiveEvent, account: &str, device: &str) -> EventAction {
    if (e.account.is_empty() || e.account == account)
        && e.close
        && (e.device.is_empty() || e.device == device)
    {
        return EventAction::Break("server_close");
    }
    if e.account == account && !e.close && e.device != device {
        return EventAction::Notify(e.cursor.clone());
    }
    EventAction::Ignore
}
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum EventAction {
    Ignore,
    Notify(String),
    Break(&'static str),
}
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
struct LiveFeatures {
    changes: bool,
    short: Short,
    lenient: bool,
}
struct ConnectionCount {
    counts: Arc<Mutex<HashMap<String, usize>>>,
    account: String,
}
impl Drop for ConnectionCount {
    fn drop(&mut self) {
        let mut counts = self.counts.lock().unwrap();
        if let Some(n) = counts.get_mut(&self.account) {
            *n -= 1;
            if *n == 0 {
                counts.remove(&self.account);
            }
        }
    }
}
impl Server {
    pub async fn events(&self, ctx: &mut Context) -> Result<Response> {
        if !ctx.query.is_empty() {
            return Err(Error::Protocol(400, "invalid_request"));
        }
        let p = self.authenticate(ctx).await?;
        let guard = {
            let mut counts = self.live_counts.lock().unwrap();
            let count = counts.entry(p.account.clone()).or_default();
            if *count >= 40 {
                ctx.retry("30");
                return Err(Error::Protocol(429, "connection_limit"));
            }
            *count += 1;
            ConnectionCount {
                counts: self.live_counts.clone(),
                account: p.account.clone(),
            }
        };
        let upgrade = ctx
            .upgrade
            .take()
            .ok_or(Error::Protocol(400, "invalid_request"))?;
        let server = self.clone();
        let ip = ctx.ip.clone();
        let ua = crate::server::safe_token(ctx.header("user-agent"), 96);
        let features = LiveFeatures {
            changes: ctx.feature("ws_changes_v1"),
            short: Short::of(ctx),
            lenient: ctx.lenient(),
        };
        Ok(upgrade
            .max_message_size(1024)
            .max_frame_size(1024)
            .on_upgrade(move |ws| async move {
                let _guard = guard;
                server.live_socket(ws, p, &ip, &ua, features).await;
            })
            .into_response())
    }
    async fn valid_live(&self, p: &Principal) -> bool {
        let predicate = if p.device_key {
            "api_hash=$3 AND web_hash IS NULL"
        } else {
            "access_hash=$3 AND access_expires>now() AND expires_at>now()"
        };
        let query = format!(
            "SELECT EXISTS(SELECT 1 FROM devices WHERE id=$1 AND account_id=$2 AND {predicate} AND NOT revoked)"
        );
        tokio::time::timeout(
            Duration::from_secs(5),
            sqlx::query_scalar::<_, bool>(&query)
                .bind(&p.device)
                .bind(&p.account)
                .bind(digest(&p.token))
                .fetch_one(&self.db),
        )
        .await
        .is_ok_and(|v| v.unwrap_or(false))
    }
    async fn current_cursor(&self, account: &str) -> String {
        let Ok(mut conn) = self.db.acquire().await else {
            return String::new();
        };
        crate::sync::clock(&mut conn, account)
            .await
            .map(|c| c.cursor_v3(account))
            .unwrap_or_default()
    }
    async fn live_socket(
        &self,
        mut ws: WebSocket,
        p: Principal,
        ip: &str,
        ua: &str,
        features: LiveFeatures,
    ) {
        let dev = &p.device;
        let acct = &p.account;
        let login = crate::server::safe_token(&p.email, 256);
        let started = std::time::Instant::now();
        let reason;
        let mut events = self.live.subscribe(&p.account);
        if !self.valid_live(&p).await {
            reason = "token_invalid";
        } else if !send(
            self,
            &p,
            &mut ws,
            Message::Text(
                json!({"type":"ready","cursor":self.current_cursor(&p.account).await})
                    .to_string()
                    .into(),
            ),
        )
        .await
        {
            reason = "send_failed";
        } else {
            eprintln!("events connect dev={dev} acct={acct} login={login} ip={ip} ua=\"{ua}\"");
            let mut tick = tokio::time::interval(Duration::from_secs(15));
            tick.tick().await;
            let mut ping_deadline = None;
            let mut ticks = 0u32;
            loop {
                tokio::select! {
                    message=ws.recv()=>match ws_message_reason(&message) {
                        WsFrame::Keep=>{},
                        WsFrame::Pong=>ping_deadline=None,
                        WsFrame::Break(r)=>{reason=r;break;},
                    },
                    event=events.receiver.recv()=>{
                        match event {
                            Ok(e)=>match event_action(&e,&p.account,&p.device){
                                EventAction::Ignore=>{},
                                EventAction::Break(r)=>{reason=r;break;},
                                EventAction::Notify(cursor)=>{
                                    if !self.valid_live(&p).await {reason="token_invalid";break;}
                                    let text = e.data.as_ref().filter(|data| features.changes && (!data.hidden || features.lenient))
                                        .and_then(|data| match features.short { Short::Fields=>data.fields.clone(), Short::Progress=>data.progress.clone(), Short::Whole=>data.full.clone() })
                                        .unwrap_or_else(|| json!({"type":"changed","cursor":cursor}).to_string());
                                    if !send(self,&p,&mut ws,Message::Text(text.into())).await {reason="send_failed";break;}
                                }
                            },
                            Err(_)=>{reason="event_lagged";break;},
                        }
                    },
                    _=tick.tick()=>{
                        ticks+=1;
                        if ticks.is_multiple_of(4) && !self.valid_live(&p).await {reason="token_invalid";break;}
                        if !send(self,&p,&mut ws,Message::Ping(Vec::new().into())).await {reason="send_failed";break;}
                        ping_deadline=Some(tokio::time::Instant::now()+Duration::from_secs(5));
                    },
                    _=async {if let Some(deadline)=ping_deadline {tokio::time::sleep_until(deadline).await;} else {std::future::pending::<()>().await;}}=>{reason="pong_timeout";break;},
                }
            }
        }
        let seconds = started.elapsed().as_secs();
        eprintln!(
            "events disconnect dev={dev} acct={acct} login={login} ip={ip} seconds={seconds} reason={reason} ua=\"{ua}\""
        );
    }
}
async fn send(server: &Server, p: &Principal, ws: &mut WebSocket, message: Message) -> bool {
    if let Message::Text(text) = &message {
        server.traffic.add(
            &p.account,
            &p.device,
            chrono::Utc::now(),
            "events",
            0,
            text.len() as u64,
            0,
        );
    }
    tokio::time::timeout(Duration::from_secs(5), ws.send(message))
        .await
        .is_ok_and(|r| r.is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::ws::{CloseFrame, Utf8Bytes};

    #[test]
    fn account_fanout_isolated_lag_and_control_delivery() {
        let hub = crate::server::LiveHub::default();
        let mut quiet = hub.subscribe("quiet");
        let mut noisy = hub.subscribe("noisy");
        for _ in 0..100 {
            hub.send(LiveEvent {
                account: "noisy".into(),
                device: "writer".into(),
                cursor: "c".into(),
                close: false,
                data: None,
            });
        }
        assert!(matches!(
            quiet.receiver.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
        ));
        assert!(matches!(
            noisy.receiver.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_))
        ));
        hub.send(LiveEvent {
            account: "quiet".into(),
            device: "revoked".into(),
            cursor: String::new(),
            close: true,
            data: None,
        });
        assert_eq!(
            event_action(&quiet.receiver.try_recv().unwrap(), "quiet", "revoked"),
            EventAction::Break("server_close")
        );
        hub.send(LiveEvent {
            account: String::new(),
            device: String::new(),
            cursor: String::new(),
            close: true,
            data: None,
        });
        assert_eq!(
            event_action(&quiet.receiver.try_recv().unwrap(), "quiet", "other"),
            EventAction::Break("server_close")
        );
        drop(noisy);
        let mut reconnected = hub.subscribe("noisy");
        hub.send(LiveEvent {
            account: "noisy".into(),
            device: "writer".into(),
            cursor: "latest".into(),
            close: false,
            data: None,
        });
        assert_eq!(reconnected.receiver.try_recv().unwrap().cursor, "latest");
    }

    #[test]
    fn ws_message_reason_covers_every_inducible_branch() {
        assert_eq!(
            ws_message_reason::<axum::Error>(&None),
            WsFrame::Break("peer_closed")
        );
        assert_eq!(
            ws_message_reason::<axum::Error>(&Some(Ok(Message::Close(None)))),
            WsFrame::Break("peer_closed")
        );
        assert_eq!(
            ws_message_reason::<axum::Error>(&Some(Ok(Message::Close(Some(CloseFrame {
                code: 1000,
                reason: Utf8Bytes::from_static("bye")
            }))))),
            WsFrame::Break("peer_closed")
        );
        assert_eq!(
            ws_message_reason::<axum::Error>(&Some(Ok(Message::Text("junk".to_string().into())))),
            WsFrame::Break("peer_closed")
        );
        assert_eq!(
            ws_message_reason::<axum::Error>(&Some(Ok(Message::Binary(vec![1].into())))),
            WsFrame::Break("peer_closed")
        );
        assert_eq!(
            ws_message_reason::<axum::Error>(&Some(Ok(Message::Pong(vec![].into())))),
            WsFrame::Pong
        );
        assert_eq!(
            ws_message_reason::<axum::Error>(&Some(Ok(Message::Ping(vec![].into())))),
            WsFrame::Keep
        );
        assert_eq!(
            ws_message_reason::<bool>(&Some(Err(false))),
            WsFrame::Break("read_error")
        );
    }

    #[test]
    fn event_action_matches_expected_branches() {
        let close_everyone = LiveEvent {
            account: String::new(),
            device: String::new(),
            cursor: String::new(),
            close: true,
            data: None,
        };
        assert_eq!(
            event_action(&close_everyone, "A", "D"),
            EventAction::Break("server_close")
        );
        let close_our_account = LiveEvent {
            account: "A".into(),
            device: "D".into(),
            cursor: String::new(),
            close: true,
            data: None,
        };
        assert_eq!(
            event_action(&close_our_account, "A", "D"),
            EventAction::Break("server_close")
        );
        let peer_change = LiveEvent {
            account: "A".into(),
            device: "OTHER".into(),
            cursor: "123".into(),
            close: false,
            data: None,
        };
        assert_eq!(
            event_action(&peer_change, "A", "D"),
            EventAction::Notify("123".into())
        );
        let own_change = LiveEvent {
            account: "A".into(),
            device: "D".into(),
            cursor: "x".into(),
            close: false,
            data: None,
        };
        assert_eq!(event_action(&own_change, "A", "D"), EventAction::Ignore);
        let other_account = LiveEvent {
            account: "OTHER".into(),
            device: "D".into(),
            cursor: "x".into(),
            close: false,
            data: None,
        };
        assert_eq!(event_action(&other_account, "A", "D"), EventAction::Ignore);
    }
}
