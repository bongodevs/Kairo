use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::{Notify, mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep, sleep_until};

use crate::players::{GuildId, GuildPlayer, PlayerRegistry, PlayerRuntime};
use crate::utils::locked;

const DEFAULT_RESUME_TIMEOUT: i64 = 60;
const MAX_RESUME_BACKLOG: usize = 64;

#[derive(Clone)]
pub(crate) struct SessionSink {
    pub(crate) messages: mpsc::Sender<String>,
    pub(crate) updates: Arc<UpdateQueue>,
    pub(crate) cancel: watch::Sender<Option<String>>,
}

#[derive(Default)]
pub(crate) struct UpdateQueue {
    pending: Mutex<HashMap<GuildId, String>>,
    notify: Notify,
}

impl UpdateQueue {
    pub(crate) fn push(&self, guild_id: GuildId, message: String) {
        locked(&self.pending).insert(guild_id, message);
        self.notify.notify_one();
    }

    pub(crate) fn drain(&self) -> Vec<String> {
        std::mem::take(&mut *locked(&self.pending)).into_values().collect()
    }

    pub(crate) async fn notified(&self) {
        self.notify.notified().await;
    }
}

#[derive(Clone)]
struct Session {
    user_id: u64,
    players: u32,
    playing_players: u32,
    registry: Arc<PlayerRegistry>,
    outbound: Option<SessionSink>,
    resuming: bool,
    timeout: i64,
    resume_deadline: Option<Instant>,
    backlog: VecDeque<String>,
}

impl Session {
    fn new(user_id: u64, timeout: i64) -> Self {
        Self {
            user_id,
            players: 0,
            playing_players: 0,
            registry: Arc::new(PlayerRegistry::default()),
            outbound: None,
            resuming: false,
            timeout,
            resume_deadline: None,
            backlog: VecDeque::new(),
        }
    }

    fn push_backlog(&mut self, message: String) {
        if !self.resuming {
            return;
        }
        if self.backlog.len() >= MAX_RESUME_BACKLOG {
            self.backlog.pop_front();
        }
        self.backlog.push_back(message);
    }
}

struct Paused {
    session: Session,
    expiry: JoinHandle<()>,
}

#[derive(Default)]
struct Sessions {
    open: HashMap<String, Session>,
    paused: HashMap<String, Paused>,
}

pub(crate) struct SessionStore {
    inner: Mutex<Sessions>,
    cleanup: AtomicUsize,
    idle: Notify,
    default_timeout: i64,
}

impl Default for SessionStore {
    fn default() -> Self {
        Self::new(DEFAULT_RESUME_TIMEOUT as u64)
    }
}

pub(crate) struct ClosedPlayers {
    store: Arc<SessionStore>,
    players: Vec<Arc<GuildPlayer>>,
}

struct CleanupGuard(Arc<SessionStore>);

impl Drop for CleanupGuard {
    fn drop(&mut self) {
        self.0.finish_cleanup();
    }
}

impl ClosedPlayers {
    pub(crate) async fn shutdown(self) {
        let _guard = CleanupGuard(Arc::clone(&self.store));
        for player in self.players {
            player.shutdown().await;
        }
    }
}

impl SessionStore {
    pub(crate) fn new(default_timeout: u64) -> Self {
        Self {
            inner: Mutex::new(Sessions::default()),
            cleanup: AtomicUsize::new(0),
            idle: Notify::new(),
            default_timeout: i64::try_from(default_timeout).unwrap_or(i64::MAX),
        }
    }

    pub(crate) fn reserve_for(&self, session_id: &str, user_id: u64) -> bool {
        let mut sessions = locked(&self.inner);
        if sessions.open.contains_key(session_id) || sessions.paused.contains_key(session_id) {
            return false;
        }
        sessions.open.insert(session_id.to_owned(), Session::new(user_id, self.default_timeout));
        true
    }

    pub(crate) fn attach_sink(&self, session_id: &str, sink: SessionSink) -> bool {
        let mut sessions = locked(&self.inner);
        if let Some(session) = sessions.open.get_mut(session_id) {
            session.outbound = Some(sink);
            session.resume_deadline = None;
            return true;
        }
        false
    }

    pub(crate) fn begin_resume(&self, session_id: &str) -> bool {
        let mut sessions = locked(&self.inner);
        let Some(paused) = sessions.paused.remove(session_id) else {
            return false;
        };
        paused.expiry.abort();
        sessions.open.insert(session_id.to_owned(), paused.session);
        true
    }

    pub(crate) fn take_backlog(&self, session_id: &str) -> Vec<String> {
        let mut sessions = locked(&self.inner);
        let Some(session) = sessions.open.get_mut(session_id) else {
            return Vec::new();
        };
        session.backlog.drain(..).collect()
    }

    pub(crate) fn set_resume(
        &self,
        session_id: &str,
        resuming: Option<bool>,
        timeout: Option<i64>,
    ) -> Option<(bool, i64)> {
        let mut sessions = locked(&self.inner);
        let session = sessions.open.get_mut(session_id)?;
        if let Some(r) = resuming {
            session.resuming = r;
        }
        if let Some(t) = timeout {
            session.timeout = t;
        }
        Some((session.resuming, session.timeout))
    }

    pub(crate) fn user_id(&self, session_id: &str) -> Option<u64> {
        locked(&self.inner).open.get(session_id).map(|s| s.user_id)
    }

    pub(crate) fn list_players(&self, session_id: &str) -> Option<Vec<Arc<GuildPlayer>>> {
        locked(&self.inner).open.get(session_id).map(|s| s.registry.list())
    }

    pub(crate) fn open_players(&self) -> Vec<Arc<GuildPlayer>> {
        locked(&self.inner).open.values().flat_map(|s| s.registry.list()).collect()
    }

    pub(crate) fn visit_players(&self, mut f: impl FnMut(&GuildPlayer)) {
        let registries: Vec<Arc<PlayerRegistry>> = {
            let sessions = locked(&self.inner);
            sessions
                .open
                .values()
                .chain(sessions.paused.values().map(|p| &p.session))
                .map(|s| Arc::clone(&s.registry))
                .collect()
        };
        for registry in registries {
            registry.for_each(&mut f);
        }
    }

    pub(crate) fn session_counts(&self) -> (usize, usize) {
        let sessions = locked(&self.inner);
        (sessions.open.len(), sessions.paused.len())
    }

    pub(crate) fn get_player(
        &self,
        session_id: &str,
        guild_id: GuildId,
    ) -> Option<Arc<GuildPlayer>> {
        locked(&self.inner).open.get(session_id)?.registry.get(guild_id)
    }

    pub(crate) fn get_or_create_player(
        &self,
        session_id: &str,
        guild_id: GuildId,
        runtime: PlayerRuntime,
    ) -> Option<Arc<GuildPlayer>> {
        let mut sessions = locked(&self.inner);
        let session = sessions.open.get_mut(session_id)?;
        let (player, created) = session.registry.get_or_create(guild_id, runtime);
        if created {
            (session.players, session.playing_players) = session.registry.counts();
        }
        Some(player)
    }

    pub(crate) fn discard_failed_join(&self, session_id: &str, player: &Arc<GuildPlayer>) -> bool {
        let mut sessions = locked(&self.inner);
        let session = match sessions.open.get_mut(session_id) {
            Some(session) => session,
            None => match sessions.paused.get_mut(session_id) {
                Some(paused) => &mut paused.session,
                None => return false,
            },
        };
        if !session.registry.discard_failed_join(player) {
            return false;
        }
        (session.players, session.playing_players) = session.registry.counts();
        true
    }

    pub(crate) fn remove_player(
        &self,
        session_id: &str,
        guild_id: GuildId,
    ) -> Option<Arc<GuildPlayer>> {
        let removed = locked(&self.inner).open.get(session_id)?.registry.remove(guild_id);
        if removed.is_some() {
            self.recount(session_id);
        }
        removed
    }

    pub(crate) fn set_player_playing(&self, session_id: &str, _guild_id: GuildId, _playing: bool) {
        self.recount(session_id);
    }

    fn recount(&self, session_id: &str) {
        let mut sessions = locked(&self.inner);
        if let Some(session) = sessions.open.get_mut(session_id) {
            (session.players, session.playing_players) = session.registry.counts();
        }
    }

    pub(crate) fn player_totals(&self) -> (u32, u32) {
        let sessions = locked(&self.inner);
        let mut total = 0u32;
        let mut playing = 0u32;
        for session in sessions.open.values() {
            total = total.saturating_add(session.players);
            playing = playing.saturating_add(session.playing_players);
        }
        for paused in sessions.paused.values() {
            total = total.saturating_add(paused.session.players);
            playing = playing.saturating_add(paused.session.playing_players);
        }
        (total, playing)
    }

    pub(crate) fn send_update(&self, session_id: &str, guild_id: GuildId, message: String) {
        let sink = locked(&self.inner).open.get(session_id).and_then(|s| s.outbound.clone());
        if let Some(sink) = sink {
            sink.updates.push(guild_id, message);
        }
    }

    pub(crate) async fn send_lifecycle(&self, session_id: &str, message: String) {
        let tx = {
            let mut sessions = locked(&self.inner);
            if let Some(session) = sessions.open.get_mut(session_id) {
                match session.outbound.as_ref() {
                    Some(sink) => Some(sink.messages.clone()),
                    None => {
                        session.push_backlog(message);
                        return;
                    }
                }
            } else {
                if let Some(paused) = sessions.paused.get_mut(session_id) {
                    paused.session.push_backlog(message);
                }
                return;
            }
        };
        if let Some(tx) = tx
            && let Err(mpsc::error::SendError(unsent)) = tx.send(message).await
        {
            let mut sessions = locked(&self.inner);
            if let Some(session) = sessions.open.get_mut(session_id) {
                session.push_backlog(unsent);
            } else if let Some(paused) = sessions.paused.get_mut(session_id) {
                paused.session.push_backlog(unsent);
            }
        }
    }

    pub(crate) fn try_send_stuck(&self, session_id: &str, message: String) -> bool {
        let mut sessions = locked(&self.inner);
        if let Some(session) = sessions.open.get_mut(session_id) {
            let message = if let Some(sink) = session.outbound.as_ref() {
                match sink.messages.try_send(message) {
                    Ok(()) => return true,
                    Err(mpsc::error::TrySendError::Full(_)) => return false,
                    Err(mpsc::error::TrySendError::Closed(message)) => message,
                }
            } else {
                message
            };
            session.push_backlog(message);
        } else if let Some(paused) = sessions.paused.get_mut(session_id) {
            paused.session.push_backlog(message);
        }
        true
    }

    pub(crate) fn close_or_pause(
        self: &Arc<Self>,
        session_id: &str,
        unsent: Vec<String>,
    ) -> Option<ClosedPlayers> {
        let mut sessions = locked(&self.inner);
        let mut session = sessions.open.remove(session_id)?;
        session.outbound = None;
        if session.resuming {
            for msg in unsent {
                session.push_backlog(msg);
            }
            let window = Duration::from_secs(u64::try_from(session.timeout).unwrap_or(0));
            let deadline = *session.resume_deadline.get_or_insert_with(|| sleep(window).deadline());
            let store = Arc::clone(self);
            let id = session_id.to_owned();
            let expiry = tokio::spawn(async move {
                sleep_until(deadline).await;
                let players = {
                    let mut sessions = locked(&store.inner);
                    sessions.paused.remove(&id).map(|p| p.session.registry.drain())
                };
                if let Some(players) = players {
                    for p in players {
                        p.shutdown().await;
                    }
                }
            });
            sessions.paused.insert(session_id.to_owned(), Paused { session, expiry });
            None
        } else {
            let players = session.registry.drain();
            self.cleanup.fetch_add(1, Ordering::AcqRel);
            Some(ClosedPlayers { store: Arc::clone(self), players })
        }
    }

    pub(crate) async fn shutdown_all(self: &Arc<Self>) {
        let (sinks, registries) = {
            let mut sessions = locked(&self.inner);
            let mut sinks = Vec::new();
            let mut registries = Vec::new();
            for (_, mut session) in sessions.open.drain() {
                if let Some(sink) = session.outbound.take() {
                    sinks.push(sink);
                }
                registries.push(session.registry);
            }
            for (_, paused) in sessions.paused.drain() {
                paused.expiry.abort();
                registries.push(paused.session.registry);
            }
            (sinks, registries)
        };
        for sink in sinks {
            let _ = sink.cancel.send(Some(String::from("shutting down")));
        }
        for registry in registries {
            for player in registry.drain() {
                player.shutdown().await;
            }
        }
        while self.cleanup.load(Ordering::Acquire) > 0 {
            self.idle.notified().await;
        }
    }

    fn finish_cleanup(&self) {
        if self.cleanup.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.idle.notify_waiters();
        }
    }
}
