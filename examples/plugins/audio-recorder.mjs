// Minimal Kairo audio plugin: subscribes to the guild in [plugins.config]
// and stores the mixed PCM as raw s16le, 48 kHz stereo.
//
// Configure in config.toml:
//   [[plugins]]
//   name = "recorder"
//   command = "node"
//   args = ["examples/plugins/audio-recorder.mjs"]
//   [plugins.config]
//   guildId = "123456789012345678"
//   output = "audio.pcm"
import fs from 'node:fs';

const CONTROL = 0;
const AUDIO = 1;
let output = null;
let pending = Buffer.alloc(0);
let outputPath = 'audio.pcm';
let frames = 0;
let bytes = 0;

function send(message) {
  const payload = Buffer.from(JSON.stringify(message), 'utf8');
  const header = Buffer.alloc(5);
  header.writeUInt32BE(payload.length + 1, 0);
  header[4] = CONTROL;
  process.stdout.write(Buffer.concat([header, payload]));
}

function finish() {
  if (!output) process.exit(0);
  output.end(() => {
    console.error(`[audio-recorder] ${frames} frames (${bytes} bytes) -> ${outputPath}`);
    process.exit(0);
  });
}

process.stdin.on('data', (chunk) => {
  pending = Buffer.concat([pending, chunk]);
  while (pending.length >= 4) {
    const length = pending.readUInt32BE(0);
    if (length === 0 || pending.length < 4 + length) break;
    const kind = pending[4];
    const payload = pending.subarray(5, 4 + length);
    pending = pending.subarray(4 + length);
    if (kind === CONTROL) {
      const message = JSON.parse(payload.toString('utf8'));
      if (message.type === 'init') {
        outputPath = message.config?.output ?? outputPath;
        output = fs.createWriteStream(outputPath);
        send({ type: 'ready', name: 'audio-recorder', version: '1.0.0', capabilities: ['audio'] });
        send({ type: 'audio.subscribe', guildId: message.config?.guildId ?? null });
      } else if (message.type === 'shutdown') {
        finish();
      }
    } else if (kind === AUDIO) {
      if (!output || payload.length <= 8) continue;
      // 8-byte big-endian guild id followed by s16le interleaved stereo PCM.
      const pcm = payload.subarray(8);
      output.write(pcm);
      frames += 1;
      bytes += pcm.length;
    }
  }
});

process.stdin.on('end', finish);
