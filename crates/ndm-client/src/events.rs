//! The event stream with automatic reconnect and resume.

use std::collections::VecDeque;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::body::Incoming;
use ndm_proto::{EventEnvelope, Hello, Resync, parse_event_id};

use crate::http;
use crate::sse::{SseMessage, SseParser};
use crate::{Client, ClientError};

/// The daemon sends a keep-alive comment every 15 s; silence for this long means a dead connection.
const IDLE_LIMIT: Duration = Duration::from_secs(45);
const BACKOFF_MIN: Duration = Duration::from_millis(100);
const BACKOFF_MAX: Duration = Duration::from_secs(2);

/// What [`EventStream::next`] yields.
#[derive(Debug, Clone, PartialEq)]
pub enum StreamItem {
    /// (Re)connected. `resumed` is true when the stream continues from the last event seen.
    Connected {
        /// Daemon run.
        epoch: String,
        /// Last sequence number the daemon had issued at that moment.
        seq: u64,
        /// This is a reconnect, not the first connection.
        reconnected: bool,
    },
    /// An event. Within one epoch, sequence numbers increase by one; none is skipped or repeated.
    Event(Box<EventEnvelope>),
    /// The connection to the daemon dropped (or could not be made). Sent once
    /// per outage; the stream keeps retrying by itself and a `Connected` item
    /// follows when it is back.
    Disconnected {
        /// What went wrong, for the log.
        reason: String,
    },
    /// Events were lost (daemon restarted, buffer overrun, slow reader): fetch
    /// `GET /jobs` again. Live events keep coming after this item.
    Resync {
        /// Why.
        reason: String,
    },
}

struct Connection {
    body: Incoming,
    parser: SseParser,
    queue: VecDeque<SseMessage>,
}

/// A never-ending stream of daemon events. See [`Client::events`].
pub struct EventStream {
    client: Client,
    /// `/events`, or that of another device.
    path: String,
    last: Option<(String, u64)>,
    conn: Option<Connection>,
    backoff: Duration,
    connected_before: bool,
    /// Where the daemon said the stream started on the current connection.
    hello_pos: Option<(String, u64)>,
    /// `Disconnected` was already yielded for the current outage.
    outage_reported: bool,
}

impl EventStream {
    pub(crate) fn new(client: Client, from: Option<(String, u64)>) -> Self {
        Self::at(client, "/events".into(), from)
    }

    pub(crate) fn at(client: Client, path: String, from: Option<(String, u64)>) -> Self {
        Self {
            client,
            path,
            last: from,
            conn: None,
            backoff: BACKOFF_MIN,
            connected_before: false,
            hello_pos: None,
            outage_reported: false,
        }
    }

    /// The `(epoch, seq)` of the last event delivered (or the starting point).
    pub fn cursor(&self) -> Option<&(String, u64)> {
        self.last.as_ref()
    }

    /// The next item. Dropped connections are re-established transparently
    /// (with `Last-Event-ID` set to the last delivered event); the call only
    /// returns an error for failures that retrying cannot fix (rejected
    /// token, incompatible daemon).
    pub async fn next(&mut self) -> Result<StreamItem, ClientError> {
        loop {
            if self.conn.is_none() {
                match self.connect().await {
                    Ok(c) => self.conn = Some(c),
                    Err(e) if is_retryable(&e) => {
                        tracing::debug!(error = %e, "event stream: reconnecting");
                        if let Some(item) = self.report_outage(e.to_string()) {
                            return Ok(item);
                        }
                        self.sleep_backoff().await;
                        continue;
                    }
                    Err(e) => return Err(e),
                }
            }
            let Some(conn) = self.conn.as_mut() else {
                continue;
            };
            let msg = match read_message(conn).await {
                Ok(Some(m)) => m,
                Ok(None) | Err(_) => {
                    self.conn = None;
                    if let Some(item) = self.report_outage("the connection was closed".into()) {
                        return Ok(item);
                    }
                    self.sleep_backoff().await;
                    continue;
                }
            };
            if let Some(item) = self.interpret(&msg)? {
                return Ok(item);
            }
        }
    }

    /// `Disconnected` the first time per outage, nothing afterwards.
    fn report_outage(&mut self, reason: String) -> Option<StreamItem> {
        if std::mem::replace(&mut self.outage_reported, true) {
            None
        } else {
            Some(StreamItem::Disconnected { reason })
        }
    }

    async fn sleep_backoff(&mut self) {
        tokio::time::sleep(self.backoff).await;
        self.backoff = (self.backoff * 2).min(BACKOFF_MAX);
    }

    async fn connect(&self) -> Result<Connection, ClientError> {
        let mut req = http::request("GET", &self.path, Some(self.client.token()), None)?;
        req.headers_mut().insert(
            hyper::header::ACCEPT,
            hyper::header::HeaderValue::from_static("text/event-stream"),
        );
        if let Some((epoch, seq)) = &self.last {
            let v = format!("{epoch}:{seq}");
            req.headers_mut().insert(
                "last-event-id",
                hyper::header::HeaderValue::from_str(&v)
                    .map_err(|e| ClientError::Protocol(e.to_string()))?,
            );
        }
        let resp = http::send(self.client.endpoint(), req).await?;
        if !resp.status().is_success() {
            return Err(http::error_from(resp).await);
        }
        Ok(Connection {
            body: resp.into_body(),
            parser: SseParser::default(),
            queue: VecDeque::new(),
        })
    }

    /// Turn a raw message into an item, updating the cursor.
    fn interpret(&mut self, msg: &SseMessage) -> Result<Option<StreamItem>, ClientError> {
        match msg.event.as_deref() {
            Some("hello") => {
                let h: Hello = parse(msg)?;
                if h.api_version != crate::API_VERSION {
                    return Err(ClientError::Protocol(format!(
                        "the daemon now speaks API v{}; reconnect",
                        h.api_version
                    )));
                }
                self.backoff = BACKOFF_MIN;
                self.outage_reported = false;
                self.hello_pos = Some((h.epoch.clone(), h.seq));
                let reconnected = std::mem::replace(&mut self.connected_before, true);
                if self.last.is_none() {
                    self.last = Some((h.epoch.clone(), h.seq));
                }
                Ok(Some(StreamItem::Connected {
                    epoch: h.epoch,
                    seq: h.seq,
                    reconnected,
                }))
            }
            Some("resync") => {
                let r: Resync = parse(msg)?;
                // The daemon continues with live events from its current
                // position; the caller re-lists to catch up.
                self.last.clone_from(&self.hello_pos);
                Ok(Some(StreamItem::Resync { reason: r.reason }))
            }
            Some(_) => {
                let env: EventEnvelope = match parse(msg) {
                    Ok(e) => e,
                    // An event kind this build does not know (a newer daemon): skip it, but
                    // remember its place so a reconnect does not replay it.
                    Err(e) => return self.skip_unknown(msg, e),
                };
                if let Some((epoch, seq)) = &self.last
                    && *epoch == env.epoch
                    && env.seq <= *seq
                {
                    return Ok(None); // already delivered
                }
                if let Some(id) = msg.id.as_deref()
                    && parse_event_id(id).is_none()
                {
                    return Err(ClientError::Protocol(format!("bad event id {id:?}")));
                }
                self.last = Some((env.epoch.clone(), env.seq));
                Ok(Some(StreamItem::Event(Box::new(env))))
            }
            None => Ok(None),
        }
    }
}

impl EventStream {
    fn skip_unknown(
        &mut self,
        msg: &SseMessage,
        err: ClientError,
    ) -> Result<Option<StreamItem>, ClientError> {
        #[derive(serde::Deserialize)]
        struct Shell {
            epoch: String,
            seq: u64,
            #[allow(dead_code)]
            event: Kind,
        }
        #[derive(serde::Deserialize)]
        struct Kind {
            #[serde(rename = "type")]
            _kind: String,
        }
        match serde_json::from_str::<Shell>(&msg.data) {
            Ok(s) => {
                self.last = Some((s.epoch, s.seq));
                Ok(None)
            }
            Err(_) => Err(err),
        }
    }
}

fn parse<T: serde::de::DeserializeOwned>(msg: &SseMessage) -> Result<T, ClientError> {
    serde_json::from_str(&msg.data).map_err(|e| ClientError::Protocol(format!("bad event: {e}")))
}

/// Connection trouble is retried; a rejected token or a version problem is not.
fn is_retryable(e: &ClientError) -> bool {
    match e {
        ClientError::Io(_) | ClientError::NotRunning(_) => true,
        ClientError::Api { status, .. } => *status >= 500,
        _ => false,
    }
}

/// Read until one complete message is available. `Ok(None)` = the server closed the stream.
async fn read_message(conn: &mut Connection) -> Result<Option<SseMessage>, ClientError> {
    loop {
        if let Some(m) = conn.queue.pop_front() {
            return Ok(Some(m));
        }
        let frame = tokio::time::timeout(IDLE_LIMIT, conn.body.frame())
            .await
            .map_err(|_| ClientError::Io(std::io::ErrorKind::TimedOut.into()))?;
        match frame {
            None => return Ok(None),
            Some(Err(e)) => return Err(ClientError::Io(std::io::Error::other(e))),
            Some(Ok(frame)) => {
                if let Ok(data) = frame.into_data() {
                    let data: Bytes = data;
                    conn.queue.extend(conn.parser.push(&data));
                }
            }
        }
    }
}
