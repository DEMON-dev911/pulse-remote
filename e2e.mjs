// End-to-end check on loopback with throwaway data directories. Never injects mouse or keyboard input.
// Run: npm run build && node e2e.mjs
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { toScreen } from "./dashboard/src/geometry.ts";

// geometry: a 1000x500 image letterboxed in a 1000x1000 box occupies y 250..750
const box = { left: 0, top: 0, width: 1000, height: 1000 };
assert.deepEqual(toScreen(box, 1000, 500, 500, 500), { x: 0.5, y: 0.5 });
assert.equal(toScreen(box, 1000, 500, 500, 100), null);
assert.deepEqual(toScreen(box, 1000, 500, 500, 100, true), { x: 0.5, y: 0 });

const exe = (n) => join("target", "release", process.platform === "win32" ? `${n}.exe` : n);
const tmp = mkdtempSync(join(tmpdir(), "pulse-e2e-"));
const env = { ...process.env, PULSE_HUB_DIR: join(tmp, "hub"), PULSE_AGENT_DIR: join(tmp, "agent") };
const children = [];
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function until(what, check, ms = 15000) {
  for (const end = Date.now() + ms; Date.now() < end; await sleep(100)) {
    const v = await check();
    if (v) return v;
  }
  throw new Error(`timed out waiting for ${what}`);
}
function start(bin, args, extra = {}) {
  const p = spawn(exe(bin), args, { env: { ...env, ...extra }, stdio: ["ignore", "pipe", "pipe"] });
  p.out = "";
  p.stdout.on("data", (d) => (p.out += d));
  p.stderr.on("data", (d) => (p.out += d));
  children.push(p);
  return p;
}
const run = (bin, ...args) => execFileSync(exe(bin), args, { env, encoding: "utf8" });
const ok = (m) => console.log(`ok - ${m}`);

try {
  const hub = start("pulse-hub", ["start", "--port", "0"]);
  const [, port] = await until("hub", () => hub.out.match(/Dashboard: http:\/\/127\.0\.0\.1:(\d+)/));
  const [, password] = await until("password", () => hub.out.match(/Password:\s+([0-9a-f]{32})/));
  const base = `http://127.0.0.1:${port}`;

  assert.throws(() => execFileSync(exe("pulse-hub"), ["start", "--bind", "0.0.0.0"], { env, stdio: "pipe" }), /allow-public/);
  ok("public bind refused");

  const page = await fetch(base);
  assert.equal(page.status, 200);
  assert.match(await page.text(), /Pulse Remote/);
  ok("dashboard is served by the hub");

  assert.equal((await fetch(`${base}/api/devices`)).status, 401);
  const login = (pw) =>
    fetch(`${base}/api/login`, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ password: pw }) });
  assert.equal((await login("nope")).status, 401);
  const res = await login(password);
  assert.equal(res.status, 204);
  const set = res.headers.get("set-cookie");
  assert.match(set, /HttpOnly; SameSite=Strict/);
  const cookie = set.split(";")[0];
  const api = (path, method = "GET", headers = {}) => fetch(base + path, { method, headers: { cookie, ...headers } });
  assert.equal((await api("/api/tokens", "POST", { origin: "http://evil.example" })).status, 403);
  ok("auth and origin checks");

  const token = run("pulse-hub", "token", "new").match(/\b[0-9a-f]{32}\b/)[0];
  const agent = start("pulse-agent", ["pair", "--hub", `ws://127.0.0.1:${port}`, "--token", token]);
  const device = await until("device online", async () => (await (await api("/api/devices")).json()).find((d) => d.online && d.stats));
  assert.ok(device.stats.mem_total > 0 && device.hostname);
  if (process.platform !== "win32") assert.equal(statSync(join(env.PULSE_AGENT_DIR, "config.json")).mode & 0o777, 0o600);
  ok(`paired and reporting telemetry (${device.os})`);

  assert.throws(() =>
    execFileSync(exe("pulse-agent"), ["pair", "--hub", `ws://127.0.0.1:${port}`, "--token", token], {
      env: { ...env, PULSE_AGENT_DIR: join(tmp, "agent2") },
      stdio: "pipe",
    }),
  );
  ok("pairing token cannot be reused");

  function viewer(headers = { cookie }) {
    const ws = new WebSocket(`ws://127.0.0.1:${port}/ws/dashboard?device=${device.id}`, { headers });
    ws.binaryType = "arraybuffer";
    const v = { ws, text: "", frame: null, messages: [], closed: false, send: (m) => ws.send(JSON.stringify(m)) };
    ws.onmessage = (e) => {
      if (typeof e.data === "string") return v.messages.push(JSON.parse(e.data));
      const b = Buffer.from(e.data);
      if (b[0] === 1) v.frame = b.subarray(1);
      if (b[0] === 2) v.text += b.subarray(1).toString();
    };
    ws.onclose = () => (v.closed = true);
    v.opened = new Promise((r) => ((ws.onopen = () => r(true)), (ws.onerror = () => r(false))));
    return v;
  }
  assert.equal(await viewer({}).opened, false);
  assert.equal(await viewer({ cookie, origin: "http://evil.example" }).opened, false);
  ok("dashboard socket rejects missing cookie and foreign origin");

  const v = viewer();
  assert.ok(await v.opened);
  v.send({ type: "term_open", cols: 80, rows: 24 });
  v.send({ type: "term_input", data: "echo pulse-$((6*7))\r" });
  await until("terminal output", () => v.text.includes("pulse-42"));
  ok("remote terminal round trip");

  v.send({ type: "term_input", data: "seq 1 1000000; echo flood-$((6*7))\r" });
  await until("flood to finish", () => v.text.includes("flood-42"), 60000);
  assert.ok(!v.closed && v.text.includes("\n999999\r"));
  ok("heavy terminal output arrives without dropping the session");

  v.send({ type: "term_input", data: "trap '' HUP; nohup sleep 300 >/dev/null 2>&1 & echo job-${!}-end\r" });
  const [, jobPid] = await until("background job", () => v.text.match(/job-(\d+)-end/));
  v.send({ type: "term_input", data: "echo pid-$$-end\r" });
  const [, shellPid] = await until("shell pid", () => v.text.match(/pid-(\d+)-end/));
  const alive = (pid) => {
    try {
      return process.kill(Number(pid), 0);
    } catch {
      return false;
    }
  };
  const passing = viewer();
  await passing.opened;
  await until("second session", () => /Active sessions: 2/.test(run("pulse-agent", "status")));
  passing.ws.close();
  await until("closed viewer to leave", () => /Active sessions: 1/.test(run("pulse-agent", "status")));
  ok("closing a viewer ends its session");

  v.send({ type: "watch", fps: 5, width: 640, quality: 50 });
  await until("a frame or a permission error", () => v.frame || v.messages.find((m) => m.type === "error"));
  if (v.frame) {
    assert.deepEqual([...v.frame.subarray(0, 2)], [0xff, 0xd8]);
    ok(`screen streaming (${v.frame.length} byte JPEG)`);
  } else {
    console.log(`SKIP - screen streaming: ${v.messages.find((m) => m.type === "error").message}`);
  }

  const indicator = () => {
    try {
      // Only this agent's child: a demo agent may be showing its own indicator.
      const agentPid = run("pulse-agent", "status").match(/pid (\d+)/)[1];
      return execFileSync("pgrep", ["-P", agentPid, "-f", "PulseTarget"], { encoding: "utf8" }).trim();
    } catch {
      return "";
    }
  };
  if (process.platform === "darwin") await until("menu bar indicator", indicator);
  assert.match(run("pulse-agent", "status"), /Active sessions: 1/);
  run("pulse-agent", "disconnect");
  await until("revocation", () => v.closed);
  assert.ok(v.messages.some((m) => m.type === "revoked"));
  await until("shell to be killed", () => !alive(shellPid));
  await until("background job to be killed", () => !alive(jobPid));
  const blocked = viewer();
  await until("new session refused", () => blocked.closed || blocked.messages.some((m) => m.type === "revoked"));
  assert.match(run("pulse-agent", "status"), /Kill switch is ON[\s\S]*Active sessions: 0/);
  blocked.ws.close();
  run("pulse-agent", "stop");
  await until("agent exit", () => agent.exitCode !== null);
  run("pulse-agent", "start");
  assert.match(run("pulse-agent", "status"), /Kill switch is ON/);
  run("pulse-agent", "resume");
  ok("kill switch revokes, blocks, and resumes");
  if (process.platform === "darwin") {
    await until("indicator removed", () => !indicator(), 5000).catch((e) => {
      console.log(execFileSync("sh", ["-c", "ps -Ao pid,ppid,etime,stat,command | grep -i [P]ulseTarget | cut -c1-140"], { encoding: "utf8" }));
      throw e;
    });
    ok("menu bar indicator appears during a session and goes away with it");
  }

  run("pulse-agent", "stop");
  assert.match(run("pulse-agent", "start"), /background/);
  await until("background online", () => /Connected: yes/.test(run("pulse-agent", "status")));
  ok("background start, status and stop");

  const temp = (await login(password)).headers.get("set-cookie").split(";")[0];
  await until("agent online", async () => (await (await api("/api/devices")).json())[0].online);
  const signedOut = viewer({ cookie: temp });
  assert.ok(await signedOut.opened);
  await fetch(`${base}/api/logout`, { method: "POST", headers: { cookie: temp } });
  await until("sign-out to close the socket", () => signedOut.closed);
  ok("signing out closes open sessions");

  hub.kill();
  await sleep(1000);
  const hub2 = start("pulse-hub", ["start", "--port", port]);
  await until("hub back", () => hub2.out.includes("running"));
  await until("agent reconnect", () => /Connected: yes/.test(run("pulse-agent", "status")), 40000);
  ok("agent reconnects after a hub restart");
  assert.equal((await login(password)).status, 204);
  const cookie2 = (await login(password)).headers.get("set-cookie").split(";")[0];
  const api2 = (path, method = "GET") => fetch(base + path, { method, headers: { cookie: cookie2 } });

  assert.equal((await api2(`/api/devices/${device.id}`, "DELETE")).status, 204);
  await until("removed device to exit", () => /Stopped/.test(run("pulse-agent", "status")));
  ok("removed device is refused and its agent exits");

  // 10.255.255.1 is unroutable, so the connect attempt hangs until its timeout.
  run("pulse-agent", "stop");
  writeFileSync(join(env.PULSE_AGENT_DIR, "config.json"), JSON.stringify({ hub: "ws://10.255.255.1:9", device_id: "x", device_token: "x" }));
  run("pulse-agent", "start");
  const asked = Date.now();
  assert.match(run("pulse-agent", "stop"), /Stopped/);
  assert.ok(Date.now() - asked < 3000);
  ok("stop works while the hub is unreachable");

  assert.match(run("pulse-agent", "disconnect"), /blocked until/);
  run("pulse-agent", "start");
  assert.match(run("pulse-agent", "status"), /Kill switch is ON/);
  run("pulse-agent", "stop");
  run("pulse-agent", "resume");
  ok("kill switch can be armed while the agent is stopped");

  const events = (await (await api2("/api/logs")).json()).map((l) => l.event);
  for (const e of ["paired", "agent online", "terminal opened", "device removed"]) assert.ok(events.includes(e), e);
  ok("connection log");

  for (let i = 0; i < 5; i++) await login("nope");
  assert.equal((await login(password)).status, 429);
  ok("login lockout");
  const audit = readFileSync(join(env.PULSE_AGENT_DIR, "audit.log"), "utf8");
  assert.match(audit, /^\[\d{4}-\d\d-\d\d \d\d:\d\d:\d\d UTC\] /m);
  for (const e of ["dashboard connected", "OPENED A TERMINAL", "KILL SWITCH"]) assert.ok(audit.includes(e), e);
  assert.match(run("pulse-agent", "uninstall"), /Removed the background service/);
  assert.ok(!existsSync(join(env.PULSE_AGENT_DIR, "config.json")));
  ok("audit log and uninstall");
  console.log("\nAll checks passed.");
} catch (e) {
  console.error(e);
  for (const c of children) console.error(`--- ${c.spawnargs.join(" ")}\n${c.out}`);
  process.exitCode = 1;
} finally {
  try {
    run("pulse-agent", "uninstall");
  } catch {}
  for (const c of children) c.kill();
  await sleep(300);
  rmSync(tmp, { recursive: true, force: true });
}
