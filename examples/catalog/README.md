# Play a catalog track in Discord

Build on the same OS and architecture as the server. From the repository root on Linux, stop Kairo before installing or replacing the library.

```sh
git submodule update --init --recursive
cargo build --locked -p kairo -p catalog
mkdir -p plugins
cp target/debug/libcatalog.so plugins/catalog.kai
```

Create `config.local.toml` for a bot on this machine. Replace the example URL with a public direct HTTPS audio file you have permission to play. The sample returns the same file for every full track and reports a fixed two-minute duration. The default URL is a placeholder.

```toml
[server]
address = "127.0.0.1"
port = 2333

[plugins]
autoScan = false

[[plugin]]
name = "catalog"
capabilities = ["sources"]

[plugin.config]
url = "https://example.org/your-track.opus"
mirror = false
```

Set `KAIRO_PASSWORD` in both terminals to the same secret you configure in the bot. Start `target/debug/kairo config.local.toml` in the first terminal. In the second, confirm that `catalog` appears in the plugin list and the identifier returns a track.

```sh
base=http://127.0.0.1:2333/v4
curl -fsS -H "Authorization: $KAIRO_PASSWORD" "$base/info"
curl -fsSG -H "Authorization: $KAIRO_PASSWORD" --data-urlencode identifier=catalog:full "$base/loadtracks"
```

Connect your bot's Lavalink v4 client to this node and have it join your voice channel with Connect and Speak permissions. The bot must receive voice state updates and forward Discord's voice credentials to the Kairo player. Pass `catalog:full` unchanged to the bot's play command. Some bots prepend a search prefix. In that case, with the bot connected and the player joined, set `SESSION_ID` to the Kairo WebSocket ready event's `sessionId` and `GUILD_ID` to the Discord server ID. Keep the WebSocket open.

```sh
curl -fsS -X PATCH -H "Authorization: $KAIRO_PASSWORD" -H 'Content-Type: application/json' \
  -d '{"track":{"identifier":"catalog:full"},"paused":false}' \
  "$base/sessions/$SESSION_ID/players/$GUILD_ID"
```

Listen for playback and check for a `TrackStartEvent`. If loading succeeded but playback fails, check the media URL and the player's `TrackExceptionEvent`. Kairo opens the file only at playback.
