import { useCallback, useEffect, useState, type FormEvent } from "react";
import Screen from "./Screen";
import Terminal from "./Terminal";

type Device = {
  id: string;
  hostname: string;
  os: string;
  last_seen: number;
  online: boolean;
  stats: { cpu: number; mem_used: number; mem_total: number; uptime: number } | null;
};
type Tab = "screen" | "terminal";

const gb = (bytes: number) => (bytes / 1024 ** 3).toFixed(1);

function duration(seconds: number) {
  const m = Math.floor(seconds / 60);
  if (m < 60) return `${m}m`;
  const h = Math.floor(m / 60);
  return h < 24 ? `${h}h ${m % 60}m` : `${Math.floor(h / 24)}d ${h % 24}h`;
}

const ago = (unix: number) => `${duration(Math.max(0, Date.now() / 1000 - unix))} ago`;

function Bar({ label, percent, detail }: { label: string; percent: number; detail: string }) {
  return (
    <div>
      <div className="mb-1 flex justify-between text-xs text-cyan-300/70">
        <span>{label}</span>
        <span className="tabular-nums">{detail}</span>
      </div>
      <div
        className="h-1.5 overflow-hidden rounded-full bg-cyan-950"
        role="progressbar"
        aria-label={label}
        aria-valuenow={Math.round(percent)}
        aria-valuemin={0}
        aria-valuemax={100}
      >
        <div className={`h-full ${percent > 85 ? "bg-amber-400" : "bg-cyan-400"}`} style={{ width: `${percent}%` }} />
      </div>
    </div>
  );
}

function Login({ done }: { done: () => void }) {
  const [password, setPassword] = useState("");
  const [error, setError] = useState("");
  const submit = async (e: FormEvent) => {
    e.preventDefault();
    const r = await fetch("/api/login", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ password }),
    }).catch(() => null);
    if (r?.ok) done();
    else if (r?.status === 429) setError("Too many attempts. Wait 30 seconds.");
    else setError(r ? "Wrong password." : "The hub is unreachable.");
  };
  return (
    <main className="grid min-h-dvh place-items-center p-6">
      <form onSubmit={submit} className="panel flex w-full max-w-sm flex-col gap-4 p-6">
        <h1 className="text-xl font-semibold text-cyan-300">Pulse Remote</h1>
        <label className="flex flex-col gap-1 text-sm">
          Dashboard password
          <input
            className="field"
            type="password"
            autoComplete="current-password"
            autoFocus
            required
            value={password}
            onChange={(e) => setPassword(e.target.value)}
          />
        </label>
        {error && (
          <p role="alert" className="text-sm text-red-300">
            {error}
          </p>
        )}
        <button className="btn-primary">Sign in</button>
        <p className="text-xs text-cyan-300/60">Printed by `pulse-hub start` the first time. Reset with `pulse-hub password`.</p>
      </form>
    </main>
  );
}

function Card({ device, open, remove }: { device: Device; open: (tab: Tab) => void; remove: () => void }) {
  const s = device.stats;
  return (
    <article className="panel flex flex-col gap-4 p-4">
      <header className="flex items-start justify-between gap-3">
        <div className="min-w-0">
          <h2 className="truncate font-semibold">{device.hostname}</h2>
          <p className="truncate text-xs text-cyan-300/60">{device.os}</p>
        </div>
        <span className={`flex shrink-0 items-center gap-1.5 text-xs ${device.online ? "text-cyan-300" : "text-zinc-500"}`}>
          <span className={`size-2 rounded-full ${device.online ? "bg-cyan-400 shadow-[0_0_8px] shadow-cyan-400" : "bg-zinc-600"}`} />
          {device.online ? "Online" : "Offline"}
        </span>
      </header>
      {s ? (
        <div className="flex flex-col gap-3">
          <Bar label="CPU" percent={s.cpu} detail={`${Math.round(s.cpu)}%`} />
          <Bar label="RAM" percent={(100 * s.mem_used) / s.mem_total} detail={`${gb(s.mem_used)} / ${gb(s.mem_total)} GB`} />
        </div>
      ) : (
        <p className="text-sm text-zinc-500">No live data.</p>
      )}
      <div className="flex items-center justify-between text-xs text-cyan-300/60">
        <span>{device.online && s ? `Up ${duration(s.uptime)}` : `Last seen ${ago(device.last_seen)}`}</span>
        <button className="cursor-pointer underline-offset-2 hover:text-red-300 hover:underline" onClick={remove}>
          Remove
        </button>
      </div>
      <div className="mt-auto flex flex-wrap gap-2">
        <button className="btn-primary" disabled={!device.online} onClick={() => open("screen")}>
          Connect screen
        </button>
        <button className="btn" disabled={!device.online} onClick={() => open("terminal")}>
          Open terminal
        </button>
      </div>
    </article>
  );
}

function DeviceView({ device, first, back }: { device: Device; first: Tab; back: () => void }) {
  const [tab, setTab] = useState<Tab>(first);
  const [usedTerminal, setUsedTerminal] = useState(first === "terminal");
  return (
    <main className="flex h-dvh flex-col gap-3 p-4">
      <nav className="flex flex-wrap items-center gap-2">
        <button className="btn" onClick={back}>
          ← Devices
        </button>
        <h1 className="mr-4 font-semibold">{device.hostname}</h1>
        {(["screen", "terminal"] as const).map((t) => (
          <button
            key={t}
            className={tab === t ? "btn-primary" : "btn"}
            aria-pressed={tab === t}
            onClick={() => {
              setTab(t);
              if (t === "terminal") setUsedTerminal(true);
            }}
          >
            {t === "screen" ? "Screen" : "Terminal"}
          </button>
        ))}
      </nav>
      {/* Leaving the screen tab ends capture. The terminal stays mounted so the shell survives. */}
      {tab === "screen" && <Screen device={device.id} />}
      {usedTerminal && (
        <div className={tab === "terminal" ? "flex min-h-0 flex-1 flex-col" : "hidden"}>
          <Terminal device={device.id} />
        </div>
      )}
    </main>
  );
}

export default function App() {
  const [auth, setAuth] = useState<"unknown" | "out" | "in">("unknown");
  const [devices, setDevices] = useState<Device[]>([]);
  const [error, setError] = useState("");
  const [token, setToken] = useState("");
  const [viewing, setViewing] = useState<{ device: Device; tab: Tab } | null>(null);

  const api = useCallback(async (path: string, method = "GET") => {
    const r = await fetch(path, { method }).catch(() => null);
    if (r?.status === 401) {
      setAuth("out");
      setViewing(null);
      return null;
    }
    if (!r?.ok) {
      setError(r ? `The hub returned an error (${r.status}).` : "The hub is unreachable.");
      return null;
    }
    setError("");
    return r;
  }, []);

  const refresh = useCallback(async () => {
    const r = await api("/api/devices");
    if (!r) return;
    setDevices(await r.json());
    setAuth("in");
  }, [api]);

  useEffect(() => {
    if (auth === "out") return;
    refresh();
    const timer = setInterval(refresh, 3000);
    return () => clearInterval(timer);
  }, [auth, refresh]);

  if (auth === "out") return <Login done={() => setAuth("in")} />;
  if (auth === "unknown") return <p className="p-6 text-cyan-300/60">{error || "Loading…"}</p>;
  if (viewing) return <DeviceView device={viewing.device} first={viewing.tab} back={() => setViewing(null)} />;

  const online = devices.filter((d) => d.online).length;
  return (
    <main className="mx-auto max-w-6xl p-6">
      <header className="mb-6 flex flex-wrap items-center gap-3">
        <div className="mr-auto">
          <h1 className="text-2xl font-semibold text-cyan-300">Pulse Remote</h1>
          <p className="text-sm text-cyan-300/60">
            {online} of {devices.length} online
          </p>
        </div>
        <button
          className="btn-primary"
          onClick={async () => {
            const r = await api("/api/tokens", "POST");
            if (r) setToken((await r.json()).token);
          }}
        >
          Add laptop
        </button>
        <button className="btn" onClick={async () => (await api("/api/logout", "POST")) && setAuth("out")}>
          Sign out
        </button>
      </header>

      {error && (
        <p role="alert" className="mb-4 rounded-md border border-red-400/50 p-3 text-sm text-red-200">
          {error}
        </p>
      )}
      {token && (
        <section className="panel mb-6 p-4">
          <p className="mb-2 text-sm">Run this on the new laptop within 10 minutes. The code works once.</p>
          <code className="block overflow-x-auto rounded bg-black p-3 text-sm text-cyan-300">
            pulse-agent pair --hub {location.protocol === "https:" ? "wss" : "ws"}://{location.host} --token {token}
          </code>
          <button className="btn mt-3" onClick={() => setToken("")}>
            Done
          </button>
        </section>
      )}

      {devices.length === 0 ? (
        <p className="panel p-8 text-center text-cyan-300/70">No laptops paired yet. Choose “Add laptop” to get a pairing command.</p>
      ) : (
        <div className="grid gap-4 sm:grid-cols-2 lg:grid-cols-3">
          {devices.map((d) => (
            <Card
              key={d.id}
              device={d}
              open={(tab) => setViewing({ device: d, tab })}
              remove={async () => {
                if (!confirm(`Remove ${d.hostname}? It will need a new pairing token to come back.`)) return;
                await api(`/api/devices/${d.id}`, "DELETE");
                refresh();
              }}
            />
          ))}
        </div>
      )}
    </main>
  );
}
