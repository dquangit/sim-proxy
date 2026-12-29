//! Paused requests and responses, held until the UI decides what to do with them.
use std::{collections::HashMap, sync::Arc, sync::Mutex, time::Duration};

use base64::Engine;
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use tokio::sync::{oneshot, Notify};

use crate::{
    events::{emit, Bus, Event},
    flows::{body_view, BodyView},
    headers::HeaderMap,
    now_ms,
    rules::types::Phase,
};

/// An edited request or response coming back from the UI. Body is UTF-8 text unless `bodyBase64`,
/// and left out when it wasn't edited.
#[derive(Clone, Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct EditedMessage {
    pub method: Option<String>,
    pub url: Option<String>,
    pub status_code: Option<u16>,
    #[serde(default, deserialize_with = "crate::headers::lenient")]
    pub headers: HeaderMap,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub body_base64: Option<bool>,
}

impl EditedMessage {
    pub fn body_bytes(&self) -> Option<Bytes> {
        let body = self.body.as_ref()?;
        Some(if self.body_base64 == Some(true) {
            Bytes::from(base64::engine::general_purpose::STANDARD.decode(body.trim()).unwrap_or_default())
        } else {
            Bytes::from(body.clone())
        })
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "action", rename_all = "lowercase")]
pub enum Decision {
    Resume {
        #[serde(default)]
        message: Option<EditedMessage>,
    },
    Abort,
    /// Answer the request now, without going upstream (request phase only).
    Reply { message: EditedMessage },
}

#[derive(Clone, Debug)]
pub struct PausedMessage {
    pub method: Option<String>,
    pub url: Option<String>,
    pub status_code: Option<u16>,
    pub headers: HeaderMap,
    pub body: Bytes,
}

#[derive(Clone, Debug)]
pub struct PendingBreakpoint {
    pub id: String,
    pub flow_id: String,
    pub phase: Phase,
    pub created_at: i64,
    pub method: String,
    pub url: String,
    pub message: PausedMessage,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PausedView {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_code: Option<u16>,
    pub headers: HeaderMap,
    pub body: BodyView,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingView {
    pub id: String,
    pub flow_id: String,
    pub phase: Phase,
    pub created_at: i64,
    pub method: String,
    pub url: String,
    pub message: PausedView,
}

pub fn pending_view(p: &PendingBreakpoint) -> PendingView {
    PendingView {
        id: p.id.clone(),
        flow_id: p.flow_id.clone(),
        phase: p.phase,
        created_at: p.created_at,
        method: p.method.clone(),
        url: p.url.clone(),
        message: PausedView {
            method: p.message.method.clone(),
            url: p.message.url.clone(),
            status_code: p.message.status_code,
            headers: p.message.headers.clone(),
            body: body_view(&p.message.body, &p.message.headers),
        },
    }
}

/// Each pause, how to end it, and how to start its timeout over.
type Waiting = HashMap<String, (PendingBreakpoint, oneshot::Sender<Decision>, Arc<Notify>)>;

/// Holds paused messages until decided. A pause resumes unchanged `timeout` after it began or was
/// last edited, so a forgotten one can't hang the app forever, and is dropped if the app gives up
/// on the request.
#[derive(Clone)]
pub struct BreakpointManager {
    pending: Arc<Mutex<Waiting>>,
    /// Arrival order, for the list.
    order: Arc<Mutex<Vec<String>>>,
    timeout: Duration,
    bus: Bus,
}

impl BreakpointManager {
    pub fn new(timeout: Duration, bus: Bus) -> Self {
        Self { pending: Default::default(), order: Default::default(), timeout, bus }
    }

    /// Pause until the UI decides. Item fields `id` and `createdAt` are filled in here.
    pub async fn wait(&self, flow_id: &str, phase: Phase, method: &str, url: &str, message: PausedMessage) -> Decision {
        let item = PendingBreakpoint {
            id: uuid::Uuid::new_v4().to_string(),
            flow_id: flow_id.into(),
            phase,
            created_at: now_ms(),
            method: method.into(),
            url: url.into(),
            message,
        };
        let id = item.id.clone();
        let (tx, mut rx) = oneshot::channel();
        let edited = Arc::new(Notify::new());
        self.pending.lock().unwrap().insert(id.clone(), (item.clone(), tx, edited.clone()));
        self.order.lock().unwrap().push(id.clone());
        emit(&self.bus, Event::BreakpointAdded(pending_view(&item)));

        // If the request is dropped while paused (the app gave up), take it off the list.
        struct Cleanup<'a>(&'a BreakpointManager, String);
        impl Drop for Cleanup<'_> {
            fn drop(&mut self) {
                self.0.take(&self.1);
            }
        }
        let _cleanup = Cleanup(self, id.clone());

        loop {
            tokio::select! {
                biased;
                decision = &mut rx => return decision.unwrap_or(Decision::Resume { message: None }),
                _ = edited.notified() => {}
                _ = tokio::time::sleep(self.timeout) => return Decision::Resume { message: None },
            }
        }
    }

    /// Someone is editing this pause: start its timeout over. False if it's no longer paused.
    pub fn touch(&self, id: &str) -> bool {
        match self.pending.lock().unwrap().get(id) {
            Some((_, _, edited)) => {
                edited.notify_one();
                true
            }
            None => false,
        }
    }

    /// Remove a pending item, announcing it. Returns its sender if it was still pending.
    fn take(&self, id: &str) -> Option<oneshot::Sender<Decision>> {
        let (_, tx, _) = self.pending.lock().unwrap().remove(id)?;
        self.order.lock().unwrap().retain(|o| o != id);
        emit(&self.bus, Event::BreakpointRemoved { id: id.to_string() });
        Some(tx)
    }

    pub fn decide(&self, id: &str, decision: Decision) -> bool {
        match self.take(id) {
            Some(tx) => {
                let _ = tx.send(decision);
                true
            }
            None => false,
        }
    }

    /// Resume everything unchanged (on quit and "Resume all").
    pub fn resume_all(&self) {
        let ids = self.order.lock().unwrap().clone();
        for id in ids {
            self.decide(&id, Decision::Resume { message: None });
        }
    }

    pub fn list(&self) -> Vec<PendingBreakpoint> {
        let pending = self.pending.lock().unwrap();
        self.order.lock().unwrap().iter().filter_map(|id| pending.get(id).map(|(p, ..)| p.clone())).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::bus;

    fn paused() -> PausedMessage {
        PausedMessage { method: None, url: None, status_code: None, headers: HeaderMap::new(), body: Bytes::from_static(b"hi") }
    }

    #[tokio::test]
    async fn waits_for_a_decision() {
        let m = BreakpointManager::new(Duration::from_secs(60), bus());
        let m2 = m.clone();
        let waiting = tokio::spawn(async move { m2.wait("f", Phase::Request, "GET", "https://h/", paused()).await });
        while m.list().is_empty() {
            tokio::task::yield_now().await;
        }
        let id = m.list()[0].id.clone();
        assert!(m.decide(&id, Decision::Abort));
        assert!(matches!(waiting.await.unwrap(), Decision::Abort));
        assert!(m.list().is_empty());
        assert!(!m.decide(&id, Decision::Abort));
    }

    #[tokio::test]
    async fn resumes_unchanged_after_the_timeout() {
        let m = BreakpointManager::new(Duration::from_millis(20), bus());
        assert!(matches!(m.wait("f", Phase::Response, "GET", "https://h/", paused()).await, Decision::Resume { message: None }));
        assert!(m.list().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn editing_a_pause_starts_its_timeout_over() {
        let m = BreakpointManager::new(Duration::from_secs(60), bus());
        let m2 = m.clone();
        let waiting = tokio::spawn(async move { m2.wait("f", Phase::Request, "GET", "https://h/", paused()).await });
        while m.list().is_empty() {
            tokio::task::yield_now().await;
        }
        let id = m.list()[0].id.clone();
        tokio::time::sleep(Duration::from_secs(50)).await;
        assert!(m.touch(&id));
        tokio::time::sleep(Duration::from_secs(50)).await;
        assert_eq!(m.list().len(), 1, "still paused 50s after the edit");
        tokio::time::sleep(Duration::from_secs(20)).await;
        assert!(m.list().is_empty());
        assert!(!m.touch(&id));
        assert!(matches!(waiting.await.unwrap(), Decision::Resume { message: None }));
    }

    #[tokio::test]
    async fn drops_a_pause_whose_request_went_away() {
        let m = BreakpointManager::new(Duration::from_secs(60), bus());
        let m2 = m.clone();
        let waiting = tokio::spawn(async move { m2.wait("f", Phase::Request, "GET", "https://h/", paused()).await });
        while m.list().is_empty() {
            tokio::task::yield_now().await;
        }
        waiting.abort();
        let _ = waiting.await;
        assert!(m.list().is_empty());
    }

    #[test]
    fn reads_decisions_from_the_ui() {
        let d: Decision = serde_json::from_str(r#"{"action":"resume","message":{"headers":{"X-A":"1"},"body":"aGk=","bodyBase64":true}}"#).unwrap();
        let Decision::Resume { message: Some(m) } = d else { panic!() };
        assert_eq!(&m.body_bytes().unwrap()[..], b"hi");
        assert!(m.headers.contains_key("x-a"));
        assert!(matches!(serde_json::from_str(r#"{"action":"abort"}"#).unwrap(), Decision::Abort));
    }
}
