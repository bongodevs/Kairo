use std::future::Future;

use tokio::sync::mpsc;

use super::disconnect::{CLOSE_RECONNECT, CLOSE_SESSION_LOST, Disconnect};
use super::error::ConnectionError;
use super::path::{Path, transport};
use super::session::Session;
use super::wire::{initial_speaking, select_protocol, sink_wants, video_announcement};
use crate::config::VoiceConfig;
use crate::gateway::{
    Gateway, GatewayError, GatewaySocket, Intro, Opening, Socket, VoiceTarget, acked,
    reconnect_delay,
};
use crate::sender::{Command, FrameSource, Media};

impl<S: Socket> super::Connection<S> {
    pub(super) async fn pump_retrying<T: FrameSource, R: Redial<S>>(
        &mut self,
        source: &mut T,
        redial: &mut R,
    ) -> Result<Disconnect, ConnectionError> {
        let mut closing = match self.pump(source).await {
            Ok(close) => close,
            Err(ConnectionError::AlreadyRun) => return Err(ConnectionError::AlreadyRun),
            Err(err) => closing_after(err),
        };
        loop {
            let seq_ack = acked(self.heartbeat.seq_ack);
            let Some(intro) = self.session.retry.attempt(closing.code, seq_ack) else {
                self.controls = None;
                return Ok(closing);
            };
            let delay = reconnect_delay(self.session.retry.attempts().saturating_sub(1));
            tracing::debug!(
                code = closing.code,
                reason = %closing.reason,
                remote = closing.by_remote,
                ?intro,
                ?delay,
                "voice gateway closed, backing off before reconnect"
            );
            let controls = self.controls.as_mut().ok_or(ConnectionError::AlreadyRun)?;
            if let Waiting::Close(close) = while_controlled(
                tokio::time::sleep(delay),
                controls,
                &mut self.session,
                &mut self.media,
            )
            .await
                && close.code != CLOSE_RECONNECT
            {
                self.controls = None;
                return Ok(close);
            }
            if closing.code == CLOSE_SESSION_LOST {
                tracing::info!(
                    code = closing.code,
                    reason = %closing.reason,
                    remote = closing.by_remote,
                    ?intro,
                    "voice gateway session lost, dialing another one"
                );
            } else {
                tracing::warn!(
                    code = closing.code,
                    reason = %closing.reason,
                    remote = closing.by_remote,
                    ?intro,
                    "voice gateway closed, dialing another one"
                );
            }
            let target = self.target.clone();
            let controls = self.controls.as_mut().ok_or(ConnectionError::AlreadyRun)?;
            let reopened = while_controlled(
                redial.redial(&target, intro),
                controls,
                &mut self.session,
                &mut self.media,
            )
            .await;
            closing = match reopened {
                Waiting::Close(close) if close.code == CLOSE_RECONNECT => {
                    closing = close;
                    continue;
                }
                Waiting::Close(close) => {
                    self.controls = None;
                    return Ok(close);
                }
                Waiting::Done(Err(failure)) => {
                    if failure.saw_ready {
                        self.session.retry.saw_ready();
                    }
                    closing_after(failure.err)
                }
                Waiting::Done(Ok(Reopened::Resumed(gateway))) => match self.resume(gateway).await {
                    Err(err) => closing_after(err),
                    Ok(()) => match self.pump(source).await {
                        Ok(close) => close,
                        Err(err) => closing_after(err),
                    },
                },
                Waiting::Done(Ok(Reopened::Ready(gateway, path))) => {
                    match self.rebind(gateway, path).await {
                        Err(err) => closing_after(err),
                        Ok(()) => match self.pump(source).await {
                            Ok(close) => close,
                            Err(err) => closing_after(err),
                        },
                    }
                }
            };
        }
    }

    pub(super) async fn rebind(
        &mut self,
        gateway: Gateway<S>,
        path: Path,
    ) -> Result<(), ConnectionError> {
        let (mut socket, mut heartbeat, pending) = gateway.split();
        heartbeat.inherit_ping(&self.heartbeat);
        socket.send_text(select_protocol(&path)?).await?;
        socket.send_text(initial_speaking(path.ssrc)?).await?;
        socket.send_text(video_announcement(path.ssrc)?).await?;
        if self.session.needs_deafen_sync(self.config.deafened) {
            socket.send_text(sink_wants(self.session.deafened, std::iter::empty())?).await?;
        }
        self.socket = socket;
        self.heartbeat = heartbeat;
        self.pending.extend(pending);
        self.session.rebind(&self.target, path.mode, path.ssrc);
        let was_armed = self.media.pacing.deadline().is_some();
        self.media.rebind(path.ssrc);
        if was_armed {
            self.media.pacing.arm();
        }
        self.udp = path.udp;
        self.local = path.local;
        Ok(())
    }

    async fn resume(&mut self, gateway: Gateway<S>) -> Result<(), ConnectionError> {
        let (mut socket, mut heartbeat, pending) = gateway.split();
        heartbeat.inherit_ping(&self.heartbeat);
        for reply in self.session.resumed_announcements()? {
            reply.send(&mut socket).await?;
        }
        self.socket = socket;
        self.heartbeat = heartbeat;
        self.pending.extend(pending);
        self.media.resume();
        Ok(())
    }
}

enum Waiting<T> {
    Done(T),
    Close(Disconnect),
}

async fn while_controlled<F: Future>(
    future: F,
    controls: &mut mpsc::Receiver<Command>,
    session: &mut Session,
    media: &mut Media,
) -> Waiting<F::Output> {
    tokio::pin!(future);
    loop {
        tokio::select! {
            result = &mut future => return Waiting::Done(result),
            Some(command) = controls.recv() => {
                if let Some(close) = session.while_offline(command, media) {
                    return Waiting::Close(close);
                }
            }
        }
    }
}

pub(super) enum Reopened<S> {
    Resumed(Gateway<S>),
    Ready(Gateway<S>, Path),
}

pub(super) struct RedialError {
    pub(super) err: ConnectionError,
    pub(super) saw_ready: bool,
}

impl From<GatewayError> for RedialError {
    fn from(err: GatewayError) -> Self {
        Self { err: err.into(), saw_ready: false }
    }
}

impl From<ConnectionError> for RedialError {
    fn from(err: ConnectionError) -> Self {
        Self { err, saw_ready: false }
    }
}

pub(super) trait Redial<S> {
    fn redial(
        &mut self,
        target: &VoiceTarget,
        intro: Intro,
    ) -> impl std::future::Future<Output = Result<Reopened<S>, RedialError>>;
}

pub(super) struct Network {
    pub(super) config: VoiceConfig,
}

pub(super) async fn open_reopened<S: Socket>(
    mut gateway: Gateway<S>,
    intro: Intro,
    config: &VoiceConfig,
) -> Result<Reopened<S>, RedialError> {
    match (intro, gateway.opening().clone()) {
        (Intro::Resume(_), Opening::Resumed) => Ok(Reopened::Resumed(gateway)),
        (_, Opening::Ready(ready)) => {
            let path = gateway
                .drive_while(transport(&ready, config))
                .await
                .map_err(|err| RedialError { err, saw_ready: true })?;
            Ok(Reopened::Ready(gateway, path))
        }
        (Intro::Identify, Opening::Resumed) => Err(RedialError::from(GatewayError::Protocol(
            "identify was acknowledged as a resume".into(),
        ))),
    }
}

impl Redial<GatewaySocket> for Network {
    async fn redial(
        &mut self,
        target: &VoiceTarget,
        intro: Intro,
    ) -> Result<Reopened<GatewaySocket>, RedialError> {
        let gateway = Gateway::connect(target, intro, &self.config).await?;
        open_reopened(gateway, intro, &self.config).await
    }
}

fn closing_after(err: ConnectionError) -> Disconnect {
    let err = match err {
        ConnectionError::Gateway(GatewayError::CloseFrame { code, reason }) => {
            return Disconnect::remote(code, reason);
        }
        err => err,
    };
    let connect_failed = matches!(
        err,
        ConnectionError::Gateway(
            GatewayError::Connect(_) | GatewayError::Timeout | GatewayError::Closed
        )
    );
    if connect_failed {
        Disconnect::abnormal(err.to_string())
    } else {
        Disconnect::internal(err.to_string())
    }
}
