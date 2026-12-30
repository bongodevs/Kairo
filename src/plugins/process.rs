use std::collections::HashSet;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, ChildStdout, Command};
use tokio::sync::{broadcast, mpsc, watch};
use tokio::task::JoinHandle;

use super::audio::{AudioBus, AudioFrame, AudioSubscription};
use crate::config::PluginConfig;
use crate::utils::locked;

const KIND_CONTROL: u8 = 0;
const KIND_AUDIO: u8 = 1;
const MAX_CONTROL_FRAME: usize = 64 * 1024;
const OUTBOUND_QUEUE: usize = 128;
const PROTOCOL_VERSION: u32 = 1;
const EXIT_GRACE: Duration = Duration::from_millis(500);

#[derive(Default)]
struct Subscriptions {
    all: bool,
    guilds: HashSet<u64>,
}

pub(crate) enum Outgoing {
    Control(Value),
    Audio(AudioFrame),
}

pub(crate) struct PluginProcess {
    name: String,
    tx: mpsc::Sender<Outgoing>,
    subscriptions: Mutex<Subscriptions>,
    audio_bus: Arc<AudioBus>,
    forwarder: Mutex<Option<JoinHandle<()>>>,
    version: Mutex<String>,
    shutdown_tx: watch::Sender<bool>,
    exit_rx: watch::Receiver<bool>,
    kill_tx: mpsc::Sender<()>,
}

impl PluginProcess {
    pub(crate) fn spawn(
        config: &PluginConfig,
        audio_bus: Arc<AudioBus>,
    ) -> Result<Arc<Self>, String> {
        let name = config.name.clone();
        let mut command = Command::new(&config.command);
        command
            .args(&config.args)
            .envs(&config.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child =
            command.spawn().map_err(|err| format!("spawn {}: {err}", config.command))?;
        let stdin = child.stdin.take().ok_or_else(|| String::from("missing stdin pipe"))?;
        let stdout = child.stdout.take().ok_or_else(|| String::from("missing stdout pipe"))?;
        let stderr = child.stderr.take().ok_or_else(|| String::from("missing stderr pipe"))?;

        let (tx, rx) = mpsc::channel(OUTBOUND_QUEUE);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (exit_tx, exit_rx) = watch::channel(false);
        let (kill_tx, kill_rx) = mpsc::channel::<()>(1);

        let plugin = Arc::new(Self {
            name,
            tx,
            subscriptions: Mutex::new(Subscriptions::default()),
            audio_bus,
            forwarder: Mutex::new(None),
            version: Mutex::new(String::from("unknown")),
            shutdown_tx: shutdown_tx.clone(),
            exit_rx,
            kill_tx,
        });

        spawn_writer(stdin, rx, shutdown_rx.clone());
        spawn_stderr(stderr, plugin.name.clone());
        spawn_waiter(child, plugin.name.clone(), shutdown_tx, exit_tx, kill_rx);
        spawn_reader(stdout, Arc::clone(&plugin));

        let init = json!({
            "type": "init",
            "protocol": PROTOCOL_VERSION,
            "name": config.name,
            "kairoVersion": env!("CARGO_PKG_VERSION"),
            "audio": {
                "codec": "pcm_s16le",
                "sampleRate": plugin.audio_bus.sample_rate(),
                "channels": 2,
                "frameDurationMs": plugin.audio_bus.frame_duration_ms(),
            },
            "config": config.config,
        });
        let _ = plugin.tx.try_send(Outgoing::Control(init));
        Ok(plugin)
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    pub(crate) fn version(&self) -> String {
        locked(&self.version).clone()
    }

    pub(crate) async fn wait_exit(&self) {
        let mut rx = self.exit_rx.clone();
        if *rx.borrow() {
            return;
        }
        loop {
            if rx.changed().await.is_err() || *rx.borrow() {
                return;
            }
        }
    }

    pub(crate) async fn shutdown(&self) {
        let _ = self.tx.try_send(Outgoing::Control(json!({ "type": "shutdown" })));
        let exited = tokio::time::timeout(EXIT_GRACE, self.wait_exit()).await.is_ok();
        if !exited {
            let _ = self.kill_tx.try_send(());
            let _ = tokio::time::timeout(EXIT_GRACE, self.wait_exit()).await;
        }
        let _ = self.shutdown_tx.send(true);
        if let Some(handle) = locked(&self.forwarder).take() {
            handle.abort();
        }
        self.audio_bus.deactivate_plugin(&self.name);
    }

    fn ensure_forwarder(self: &Arc<Self>) {
        let mut guard = locked(&self.forwarder);
        if guard.as_ref().is_some_and(|handle| !handle.is_finished()) {
            return;
        }
        let subscription = self.audio_bus.subscribe();
        let plugin = Arc::clone(self);
        let mut shutdown = self.shutdown_tx.subscribe();
        let name = self.name.clone();
        *guard = Some(tokio::spawn(async move {
            run_forwarder(plugin, subscription, &mut shutdown, name).await;
        }));
    }

    fn subscribe(self: &Arc<Self>, guild_id: Option<Value>) {
        match parse_target(guild_id) {
            Some(Target::All) => {
                locked(&self.subscriptions).all = true;
                self.audio_bus.activate_all(&self.name);
            }
            Some(Target::Guild(id)) => {
                locked(&self.subscriptions).guilds.insert(id);
                self.audio_bus.activate_guild(&self.name, id);
            }
            None => {
                tracing::warn!(plugin = %self.name, "ignoring invalid audio.subscribe guildId");
                return;
            }
        }
        self.ensure_forwarder();
    }

    fn unsubscribe(&self, guild_id: Option<Value>) {
        match parse_target(guild_id) {
            Some(Target::All) => {
                {
                    let mut subscriptions = locked(&self.subscriptions);
                    subscriptions.all = false;
                    subscriptions.guilds.clear();
                }
                self.audio_bus.deactivate_all(&self.name);
            }
            Some(Target::Guild(id)) => {
                locked(&self.subscriptions).guilds.remove(&id);
                self.audio_bus.deactivate_guild(&self.name, id);
            }
            None => {
                tracing::warn!(plugin = %self.name, "ignoring invalid audio.unsubscribe guildId");
            }
        }
    }
}

enum Target {
    All,
    Guild(u64),
}

fn parse_target(value: Option<Value>) -> Option<Target> {
    match value {
        None | Some(Value::Null) => Some(Target::All),
        Some(Value::String(text)) if text.eq_ignore_ascii_case("all") => Some(Target::All),
        Some(Value::String(text)) => text.parse::<u64>().ok().map(Target::Guild),
        Some(Value::Number(number)) => number.as_u64().map(Target::Guild),
        _ => None,
    }
}

#[derive(Deserialize)]
#[serde(tag = "type")]
enum PluginMessage {
    #[serde(rename = "ready")]
    Ready {
        #[serde(default)]
        version: Option<String>,
        #[serde(default)]
        #[allow(dead_code)]
        capabilities: Vec<String>,
    },
    #[serde(rename = "log")]
    Log {
        #[serde(default)]
        level: Option<String>,
        message: String,
    },
    #[serde(rename = "audio.subscribe")]
    AudioSubscribe {
        #[serde(rename = "guildId", default)]
        guild_id: Option<Value>,
    },
    #[serde(rename = "audio.unsubscribe")]
    AudioUnsubscribe {
        #[serde(rename = "guildId", default)]
        guild_id: Option<Value>,
    },
}

fn handle_message(plugin: &Arc<PluginProcess>, message: PluginMessage) {
    match message {
        PluginMessage::Ready { version, .. } => {
            if let Some(version) = version {
                *locked(&plugin.version) = version;
            }
            tracing::info!(plugin = %plugin.name, version = %plugin.version(), "plugin ready");
        }
        PluginMessage::Log { level, message } => {
            let level = level.as_deref().unwrap_or("info");
            tracing::info!(plugin = %plugin.name, level, "{message}");
        }
        PluginMessage::AudioSubscribe { guild_id } => plugin.subscribe(guild_id),
        PluginMessage::AudioUnsubscribe { guild_id } => plugin.unsubscribe(guild_id),
    }
}

async fn run_forwarder(
    plugin: Arc<PluginProcess>,
    mut subscription: AudioSubscription,
    shutdown: &mut watch::Receiver<bool>,
    name: String,
) {
    loop {
        tokio::select! {
            biased;
            result = shutdown.changed() => {
                if result.is_err() || *shutdown.borrow() {
                    break;
                }
            }
            frame = subscription.rx.recv() => match frame {
                Ok(frame) => {
                    let wanted = {
                        let subscriptions = locked(&plugin.subscriptions);
                        subscriptions.all || subscriptions.guilds.contains(&frame.guild_id)
                    };
                    if !wanted {
                        continue;
                    }
                    match plugin.tx.try_send(Outgoing::Audio(frame)) {
                        Ok(()) => {}
                        Err(mpsc::error::TrySendError::Full(_)) => {}
                        Err(mpsc::error::TrySendError::Closed(_)) => break,
                    }
                }
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    tracing::debug!(plugin = %name, skipped, "plugin audio queue lagged");
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    }
    plugin.audio_bus.deactivate_plugin(&name);
}

fn spawn_writer(
    stdin: ChildStdin,
    mut rx: mpsc::Receiver<Outgoing>,
    mut shutdown: watch::Receiver<bool>,
) {
    tokio::spawn(async move {
        let mut writer = stdin;
        loop {
            tokio::select! {
                biased;
                result = shutdown.changed() => {
                    if result.is_err() || *shutdown.borrow() {
                        break;
                    }
                }
                message = rx.recv() => {
                    let Some(message) = message else { break };
                    let result = match message {
                        Outgoing::Control(value) => write_control(&mut writer, &value).await,
                        Outgoing::Audio(frame) => write_audio(&mut writer, &frame).await,
                    };
                    if result.is_err() {
                        break;
                    }
                }
            }
        }
    });
}

fn spawn_stderr(stderr: tokio::process::ChildStderr, name: String) {
    tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            tracing::debug!(plugin = %name, "{line}");
        }
    });
}

fn spawn_waiter(
    mut child: tokio::process::Child,
    name: String,
    shutdown_tx: watch::Sender<bool>,
    exit_tx: watch::Sender<bool>,
    mut kill_rx: mpsc::Receiver<()>,
) {
    tokio::spawn(async move {
        let status = tokio::select! {
            status = child.wait() => status,
            _ = kill_rx.recv() => {
                let _ = child.start_kill();
                child.wait().await
            }
        };
        match status {
            Ok(status) => tracing::info!(plugin = %name, %status, "plugin exited"),
            Err(err) => tracing::warn!(plugin = %name, %err, "plugin wait failed"),
        }
        let _ = exit_tx.send(true);
        let _ = shutdown_tx.send(true);
    });
}

fn spawn_reader(stdout: ChildStdout, plugin: Arc<PluginProcess>) {
    tokio::spawn(async move {
        let mut reader = BufReader::new(stdout);
        loop {
            match read_frame(&mut reader, MAX_CONTROL_FRAME).await {
                Ok(Some((kind, payload))) => {
                    if kind != KIND_CONTROL {
                        tracing::warn!(plugin = %plugin.name, kind, "unexpected plugin frame kind");
                        continue;
                    }
                    match serde_json::from_slice::<PluginMessage>(&payload) {
                        Ok(message) => handle_message(&plugin, message),
                        Err(err) => {
                            tracing::warn!(plugin = %plugin.name, %err, "invalid plugin message");
                        }
                    }
                }
                Ok(None) => break,
                Err(err) => {
                    tracing::warn!(plugin = %plugin.name, %err, "plugin output read failed");
                    break;
                }
            }
        }
    });
}

async fn write_control<W: AsyncWrite + Unpin>(
    writer: &mut W,
    value: &Value,
) -> std::io::Result<()> {
    let payload = serde_json::to_vec(value).map_err(std::io::Error::other)?;
    write_frame(writer, KIND_CONTROL, &payload).await
}

async fn write_audio<W: AsyncWrite + Unpin>(
    writer: &mut W,
    frame: &AudioFrame,
) -> std::io::Result<()> {
    let mut payload = Vec::with_capacity(8 + frame.samples.len() * 2);
    payload.extend_from_slice(&frame.guild_id.to_be_bytes());
    for &sample in frame.samples.iter() {
        payload.extend_from_slice(&sample.to_le_bytes());
    }
    write_frame(writer, KIND_AUDIO, &payload).await
}

async fn write_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    kind: u8,
    payload: &[u8],
) -> std::io::Result<()> {
    let length = u32::try_from(payload.len() + 1)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "frame too large"))?;
    writer.write_all(&length.to_be_bytes()).await?;
    writer.write_all(&[kind]).await?;
    writer.write_all(payload).await?;
    writer.flush().await
}

async fn read_frame<R: AsyncRead + Unpin>(
    reader: &mut R,
    max_payload: usize,
) -> std::io::Result<Option<(u8, Vec<u8>)>> {
    let mut length = [0u8; 4];
    match reader.read_exact(&mut length).await {
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(err) => return Err(err),
    }
    let length = usize::try_from(u32::from_be_bytes(length))
        .map_err(|_| std::io::Error::other("invalid frame length"))?;
    if length == 0 || length > max_payload.saturating_add(1) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid frame length"));
    }
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body).await?;
    let kind = body[0];
    body.remove(0);
    Ok(Some((kind, body)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_subscription_targets() {
        assert!(matches!(parse_target(None), Some(Target::All)));
        assert!(matches!(parse_target(Some(json!("all"))), Some(Target::All)));
        assert!(matches!(parse_target(Some(json!("123"))), Some(Target::Guild(123))));
        assert!(matches!(parse_target(Some(json!(456))), Some(Target::Guild(456))));
        assert!(parse_target(Some(json!({}))).is_none());
    }
}
