//! Session and live bridge lookup. Only sessions have aliases.
use std::{collections::HashMap, sync::Arc, time::Instant};

use anyhow::{Context, Result, ensure};
use termshare_core::{ids::BridgeId, lifecycle::RETENTION};
use tokio::sync::Mutex;

use super::session::Handle;
use crate::ipc::wire::BridgeInfo;

const MAX_LIVE: usize = 8;
const MAX_EXITED: usize = 8;

#[derive(Default)]
pub struct Registry {
    pub sessions: Vec<Arc<Handle>>,
    bridges: HashMap<BridgeId, (String, Instant)>,
    closing: bool,
}

impl Registry {
    pub fn register(&mut self, label: String) -> BridgeId {
        let id = BridgeId::random();
        self.bridges.insert(id, (label, Instant::now()));
        id
    }

    pub fn disconnect(&mut self, id: BridgeId) {
        self.bridges.remove(&id);
        for session in &self.sessions {
            session.revoke(id);
        }
    }

    pub fn agents(&self) -> Vec<BridgeInfo> {
        let mut agents: Vec<_> = self
            .bridges
            .iter()
            .map(|(&id, (label, start))| BridgeInfo {
                bridge_id: id.0.to_string(),
                label: label.clone(),
                age_secs: start.elapsed().as_secs(),
                grants: self
                    .sessions
                    .iter()
                    .filter_map(|s| s.grant_info(id))
                    .collect(),
            })
            .collect();
        agents.sort_by(|a, b| a.bridge_id.cmp(&b.bridge_id));
        agents
    }

    pub fn bridge(&self, selector: &str) -> Result<BridgeId> {
        let prefix = selector.to_ascii_lowercase();
        let mut matches = self
            .bridges
            .keys()
            .filter(|id| matches_id(&id.0.to_string(), &prefix));
        let id = *matches
            .next()
            .context("bridge not found, use the ID from 'termshare agents'")?;
        ensure!(
            matches.next().is_none(),
            "ambiguous bridge, use its full ID"
        );
        Ok(id)
    }

    fn retain(&mut self, keep: impl Fn(&Handle) -> bool) {
        self.sessions.retain(|session| {
            if keep(session) {
                return true;
            }
            for bridge in self.bridges.keys() {
                session.revoke(*bridge);
            }
            false
        });
    }

    pub fn prune(&mut self) {
        self.retain(|session| session.finished().is_none_or(|at| at.elapsed() < RETENTION));
        let mut exited: Vec<_> = self
            .sessions
            .iter()
            .filter_map(|s| s.finished().map(|at| (at, s.id.clone())))
            .collect();
        exited.sort_unstable();
        for (_, id) in exited.iter().rev().skip(MAX_EXITED) {
            self.retain(|session| session.id != *id);
        }
    }

    pub fn check_create(&mut self, name: &str) -> Result<()> {
        ensure!(!self.closing, "daemon is shutting down");
        self.prune();
        let live = self.sessions.iter().filter(|s| s.finished().is_none());
        ensure!(!live.clone().any(|s| s.name == name), "session name in use");
        ensure!(live.count() < MAX_LIVE, "live session limit reached");
        Ok(())
    }

    pub fn insert(&mut self, session: Arc<Handle>) {
        // Never retire an old alias until its replacement has started.
        self.retain(|s| s.name != session.name);
        self.sessions.push(session);
    }

    pub fn by_id(&self, id: &str) -> Result<Arc<Handle>> {
        self.sessions
            .iter()
            .find(|s| s.id == id)
            .cloned()
            .context("session not found")
    }

    pub fn lookup(&self, selector: &str) -> Result<Arc<Handle>> {
        let prefix = selector.to_ascii_lowercase();
        let mut matches = self
            .sessions
            .iter()
            .filter(|s| s.name == selector || matches_id(&s.id, &prefix));
        let session = matches.next().context("session not found")?;
        ensure!(
            matches.next().is_none(),
            "ambiguous session, use its full ID"
        );
        Ok(session.clone())
    }
}

fn matches_id(id: &str, prefix: &str) -> bool {
    prefix.len() >= 8
        && (id.starts_with(prefix)
            || (prefix.bytes().all(|b| b.is_ascii_hexdigit())
                && id.replace('-', "").starts_with(prefix)))
}

pub async fn shutdown(registry: &Mutex<Registry>, force: bool) -> Result<()> {
    let sessions = {
        let mut registry = registry.lock().await;
        ensure!(!registry.closing, "shutdown already in progress");
        ensure!(
            force || registry.sessions.iter().all(|s| s.finished().is_some()),
            "sessions still active, use 'daemon stop --force' to terminate them"
        );
        registry.closing = true;
        registry.sessions.clone()
    };
    for session in &sessions {
        session.request_stop();
    }
    for session in sessions {
        if let Err(error) = session.wait().await {
            registry.lock().await.closing = false;
            return Err(error);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn prefixes_require_eight_hex_digits() {
        let id = "39dcff04-b943-42d7-aac7-d4cb100a1aff";
        assert!(matches_id(id, id));
        assert!(matches_id(id, "39dcff04b943"));
        assert!(matches_id(id, "39dcff04-b9"));
        assert!(!matches_id(id, "39dcff0"));
    }
}
