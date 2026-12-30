// Differential REST/WS check of a Kairo node against a reference Lavalink v4 node.
// Usage: node scripts/conformance.mjs REF_URL KAIRO_URL PASSWORD AUDIO_FILE
const [REF, SUT, PW, FILE] = process.argv.slice(2);
if (!FILE) throw new Error("usage: conformance.mjs REF_URL KAIRO_URL PASSWORD AUDIO_FILE");
const GUILD = "817327181659111454";
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// Structure only: keys and JSON types, so ids, times and versions don't count as differences.
function shape(v, path = "$", out = new Map()) {
  const type = v === null ? "null" : Array.isArray(v) ? "array" : typeof v;
  out.set(path, type);
  if (type === "array" && v.length) shape(v[0], `${path}[]`, out);
  if (type === "object") for (const k of Object.keys(v)) shape(v[k], `${path}.${k}`, out);
  return out;
}
function diff(a, b) {
  const x = shape(a), y = shape(b), out = [];
  for (const [p, t] of x) {
    if (!y.has(p)) out.push(`missing ${p} (${t})`);
    else if (y.get(p) !== t) out.push(`type ${p}: ref=${t} kairo=${y.get(p)}`);
  }
  for (const [p, t] of y) if (!x.has(p)) out.push(`extra ${p} (${t})`);
  return out;
}

async function connect(base) {
  const events = [];
  const ws = new WebSocket(base.replace("http", "ws") + "/v4/websocket", {
    headers: { Authorization: PW, "User-Id": "1000000000000000000", "Client-Name": "conformance/1" },
  });
  ws.onmessage = (m) => events.push(JSON.parse(m.data));
  await new Promise((res, rej) => { ws.onopen = res; ws.onerror = () => rej(new Error(`ws ${base}`)); });
  for (let i = 0; i < 50 && !events.some((e) => e.op === "ready"); i++) await sleep(100);
  const ready = events.find((e) => e.op === "ready");
  if (!ready) throw new Error(`no ready from ${base}`);
  return { base, ws, events, sid: ready.sessionId, ready };
}

async function call(node, method, path, body, auth = PW) {
  const headers = {};
  if (auth !== null) headers.Authorization = auth;
  if (body !== undefined) headers["Content-Type"] = "application/json";
  let res, text;
  try {
    res = await fetch(node.base + path.replace("{sid}", node.sid), {
      method, headers, body: typeof body === "string" ? body : body && JSON.stringify(body),
      signal: AbortSignal.timeout(20000),
    });
    text = await res.text();
  } catch (err) {
    console.error(`${method} ${path.slice(0, 80)} on ${node.base}: ${err.name}`);
    return { status: 0, text: err.name };
  }
  let json;
  try { json = JSON.parse(text); } catch {}
  return { status: res.status, text, json };
}

let pass = 0;
const failures = [];
function report(name, problems) {
  if (problems.length) failures.push({ name, problems });
  else pass++;
}
const ref = await connect(REF), sut = await connect(SUT);
report("ws ready", diff(ref.ready, sut.ready));

// values: dotted paths in the JSON body whose value (not just type) must match.
async function check(name, method, path, { body, auth, values = [], refBody, sutBody, errorBody = true } = {}) {
  const a = await call(ref, method, path, refBody ?? body, auth);
  const b = await call(sut, method, path, sutBody ?? body, auth);
  const problems = [];
  if (a.status !== b.status) problems.push(`status ref=${a.status} kairo=${b.status} ${b.text.slice(0, 160)}`);
  else if (a.json !== undefined && (a.status < 400 || errorBody)) {
    if (b.json === undefined) problems.push(`kairo body is not JSON: ${b.text.slice(0, 160)}`);
    else {
      problems.push(...diff(a.json, b.json));
      for (const key of values) {
        const get = (o) => JSON.stringify(key.split(".").reduce((v, k) => v?.[k], o));
        if (get(a.json) !== get(b.json)) problems.push(`value ${key}: ref=${get(a.json)} kairo=${get(b.json)}`);
      }
    }
  }
  report(name, problems);
  return [a, b];
}

await check("version", "GET", "/version");
await check("info", "GET", "/v4/info");
await check("stats", "GET", "/v4/stats");
await check("no auth", "GET", "/v4/info", { auth: null });
await check("wrong auth", "GET", "/v4/info", { auth: "nope" });
await check("unknown route", "GET", "/v4/nope");

const load = "/v4/loadtracks?identifier=" + encodeURIComponent(FILE);
const [la, lb] = await check("loadtracks local", "GET", load, {
  values: ["loadType", "data.info.title", "data.info.author", "data.info.length", "data.info.identifier",
    "data.info.isSeekable", "data.info.isStream", "data.info.uri", "data.info.sourceName"],
});
await check("loadtracks missing file", "GET", "/v4/loadtracks?identifier=%2Fnope%2Fx.wav", { values: ["loadType"] });
await check("loadtracks no identifier", "GET", "/v4/loadtracks");

const enc = la.json?.data?.encoded, sutEnc = lb.json?.data?.encoded;
const q = encodeURIComponent(enc);
await check("decodetrack (ref-encoded on both)", "GET", `/v4/decodetrack?encodedTrack=${q}`,
  { values: ["info.identifier", "info.length", "info.sourceName", "info.title"] });
const back = await call(ref, "GET", `/v4/decodetrack?encodedTrack=${encodeURIComponent(sutEnc)}`);
report("ref decodes kairo-encoded", back.status === 200 ? [] : [`status ${back.status}`]);
await check("decodetracks", "POST", "/v4/decodetracks", { body: [enc, enc] });
await check("decodetrack invalid", "GET", "/v4/decodetrack?encodedTrack=garbage");

await check("session patch", "PATCH", "/v4/sessions/{sid}", { body: { resuming: true, timeout: 30 }, values: ["resuming", "timeout"] });
await check("session patch off", "PATCH", "/v4/sessions/{sid}", { body: { resuming: false }, values: ["resuming", "timeout"] });
await check("players empty", "GET", "/v4/sessions/{sid}/players");
await check("player missing", "GET", `/v4/sessions/{sid}/players/${GUILD}`);
await check("unknown session", "GET", "/v4/sessions/nosuchsession/players");

const player = `/v4/sessions/{sid}/players/${GUILD}`;
const values = ["guildId", "volume", "paused", "track.info.identifier", "state.connected", "filters"];
const patch = (name, body, extra = {}) => check(name, "PATCH", player, { body, values, ...extra });
ref.events.length = sut.events.length = 0;
await patch("play", { track: { encoded: enc, userData: { a: 1 } } }, { sutBody: { track: { encoded: sutEnc, userData: { a: 1 } } } });
await sleep(1500);
await patch("pause", { paused: true });
await patch("volume", { volume: 50 });
await patch("seek", { position: 3000 });
await patch("endTime", { endTime: 8000 });
await patch("filters", { filters: { volume: 0.8, timescale: { speed: 1.1 }, equalizer: [{ band: 0, gain: 0.2 }] } });
await patch("clear filters", { filters: {} });
await patch("volume out of range", { volume: 5000 });
await patch("negative position", { position: -1 });
await patch("bad json", "{");
await check("noReplace", "PATCH", player + "?noReplace=true", { refBody: { track: { encoded: enc } }, sutBody: { track: { encoded: sutEnc } }, values });
await check("get player", "GET", player, { values });
await patch("stop", { track: { encoded: null } });
await sleep(1000);
await patch("play by identifier", { track: { identifier: FILE }, paused: false });
await sleep(500);
await check("list players", "GET", "/v4/sessions/{sid}/players");
await check("destroy", "DELETE", player);
await sleep(1000);

const summary = (node) => node.events.filter((e) => e.op === "event").map((e) => `${e.type}${e.reason ? ":" + e.reason : ""}`);
const ea = summary(ref), eb = summary(sut);
report("event sequence", ea.join() === eb.join() ? [] : [`ref=${ea} kairo=${eb}`]);
for (const type of ["TrackStartEvent", "TrackEndEvent"]) {
  const a = ref.events.find((e) => e.type === type), b = sut.events.find((e) => e.type === type);
  report(type, a && b ? diff(a, b) : [`ref=${!!a} kairo=${!!b}`]);
}
await check("routeplanner status", "GET", "/v4/routeplanner/status");
await check("routeplanner free all", "POST", "/v4/routeplanner/free/all");

ref.ws.close();
sut.ws.close();
for (const f of failures) console.log(`FAIL ${f.name}\n  ${f.problems.slice(0, 12).join("\n  ")}`);
console.log(`\n${pass} passed, ${failures.length} differ`);
process.exit(failures.length ? 1 : 0);