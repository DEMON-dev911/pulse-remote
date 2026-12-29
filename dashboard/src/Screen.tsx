import { useEffect, useRef, useState } from "react";
import { toScreen } from "./geometry.ts";
import { openSession } from "./session.ts";

const FRAME = 1;
const PIXELS_PER_SCROLL_STEP = 50;

export default function Screen({ device }: { device: string }) {
  const [attempt, setAttempt] = useState(0);
  const [control, setControl] = useState(false);
  const [fps, setFps] = useState(10);
  const [width, setWidth] = useState(1280);
  const [quality, setQuality] = useState(60);
  const [notice, setNotice] = useState("");
  const [ended, setEnded] = useState("");
  const [live, setLive] = useState(false);
  const [ready, setReady] = useState(false);
  const stage = useRef<HTMLDivElement>(null);
  const canvas = useRef<HTMLCanvasElement>(null);
  const session = useRef<ReturnType<typeof openSession>>(null);
  const held = useRef(new Set<string>());
  const dragging = useRef(false);

  const send = (msg: object) => session.current?.send(msg);
  const input = (event: object) => {
    if (control) send({ type: "input", ...event });
  };

  useEffect(() => {
    let decoding = false;
    setEnded("");
    setNotice("");
    setControl(false);
    setLive(false);
    setReady(false);
    const s = openSession(device, {
      open: () => setReady(true),
      binary: async (kind, jpeg) => {
        // Skip frames that arrive while the last one is still decoding.
        if (kind !== FRAME || decoding) return;
        decoding = true;
        try {
          const image = await createImageBitmap(new Blob([jpeg], { type: "image/jpeg" }));
          const c = canvas.current;
          if (c) {
            if (c.width !== image.width || c.height !== image.height) Object.assign(c, { width: image.width, height: image.height });
            c.getContext("2d")!.drawImage(image, 0, 0);
            setLive(true);
          }
          image.close();
        } finally {
          decoding = false;
        }
      },
      message: (m) => {
        if (m.type === "error") {
          setNotice(m.message ?? "Something went wrong on the device.");
          setControl(false);
        }
      },
      ended: (why) => {
        setEnded(why);
        setControl(false);
        setReady(false);
      },
    });
    session.current = s;
    return () => s.close();
  }, [device, attempt]);

  // Frames are only requested while this tab is actually on screen.
  useEffect(() => {
    if (!ready) return;
    const update = () => send(document.hidden ? { type: "unwatch" } : { type: "watch", fps, width, quality });
    update();
    document.addEventListener("visibilitychange", update);
    return () => document.removeEventListener("visibilitychange", update);
  }, [ready, fps, width, quality]);

  const releaseKeys = () => {
    for (const code of held.current) send({ type: "input", event: "keyup", code });
    held.current.clear();
  };

  const toggleControl = (on: boolean) => {
    if (!on) releaseKeys();
    setNotice("");
    setControl(on);
    send({ type: "control", on });
    if (on) canvas.current?.focus();
  };

  const at = (e: { clientX: number; clientY: number }, clamp = false) => {
    const c = canvas.current!;
    return toScreen(c.getBoundingClientRect(), c.width, c.height, e.clientX, e.clientY, clamp);
  };

  // React registers wheel listeners as passive, which cannot stop the page from scrolling.
  useEffect(() => {
    const c = canvas.current;
    if (!c || !control) return;
    let x = 0;
    let y = 0;
    const wheel = (e: WheelEvent) => {
      e.preventDefault();
      const unit = e.deltaMode === 1 ? PIXELS_PER_SCROLL_STEP : 1;
      x += e.deltaX * unit;
      y += e.deltaY * unit;
      const dx = Math.trunc(x / PIXELS_PER_SCROLL_STEP);
      const dy = Math.trunc(y / PIXELS_PER_SCROLL_STEP);
      if (dx || dy) input({ event: "scroll", dx, dy });
      x -= dx * PIXELS_PER_SCROLL_STEP;
      y -= dy * PIXELS_PER_SCROLL_STEP;
    };
    c.addEventListener("wheel", wheel, { passive: false });
    return () => c.removeEventListener("wheel", wheel);
  }, [control]);

  let lastMove = 0;

  return (
    <div ref={stage} className="flex min-h-0 flex-1 flex-col gap-3 bg-black">
      <div className="flex flex-wrap items-center gap-3">
        <div role="group" aria-label="Input mode" className="flex gap-1">
          <button className={control ? "btn" : "btn-primary"} aria-pressed={!control} onClick={() => toggleControl(false)}>
            View only
          </button>
          <button
            className={control ? "btn-primary" : "btn"}
            aria-pressed={control}
            disabled={!ready}
            onClick={() => toggleControl(true)}
          >
            Allow control
          </button>
        </div>
        <label className="flex items-center gap-2 text-sm text-cyan-300/70">
          Resolution
          <select className="field" value={width} onChange={(e) => setWidth(+e.target.value)}>
            <option value={960}>960 wide</option>
            <option value={1280}>1280 wide</option>
            <option value={1920}>1920 wide</option>
            <option value={0}>Native</option>
          </select>
        </label>
        <label className="flex items-center gap-2 text-sm text-cyan-300/70">
          FPS
          <select className="field" value={fps} onChange={(e) => setFps(+e.target.value)}>
            {[2, 5, 10, 15, 30].map((n) => (
              <option key={n}>{n}</option>
            ))}
          </select>
        </label>
        <label className="flex items-center gap-2 text-sm text-cyan-300/70">
          Quality
          <select className="field" value={quality} onChange={(e) => setQuality(+e.target.value)}>
            <option value={40}>Low</option>
            <option value={60}>Medium</option>
            <option value={80}>High</option>
          </select>
        </label>
        <button
          className="btn ml-auto"
          onClick={() => (document.fullscreenElement ? document.exitFullscreen() : stage.current?.requestFullscreen())}
        >
          Full screen
        </button>
      </div>

      {notice && !ended && (
        <p role="alert" className="rounded-md border border-amber-400/50 p-2 text-sm text-amber-200">
          {notice}
        </p>
      )}
      {ended && (
        <div role="alert" className="flex items-center gap-3 rounded-md border border-red-400/50 p-2 text-sm text-red-200">
          {ended}
          <button className="btn" onClick={() => setAttempt((n) => n + 1)}>
            Reconnect
          </button>
        </div>
      )}

      <div className="panel relative min-h-0 flex-1 overflow-hidden">
        {!live && !ended && <p className="absolute inset-0 grid place-items-center text-cyan-300/60">Waiting for the first frame…</p>}
        <canvas
          ref={canvas}
          tabIndex={0}
          aria-label="Remote screen"
          className={`absolute inset-0 h-full w-full touch-none object-contain ${control ? "cursor-crosshair outline-2 -outline-offset-2 outline-cyan-400" : ""}`}
          onPointerDown={(e) => {
            const p = at(e);
            if (!control || !p) return;
            e.preventDefault();
            e.currentTarget.focus();
            e.currentTarget.setPointerCapture(e.pointerId);
            dragging.current = true;
            input({ event: "down", button: e.button, ...p });
          }}
          onPointerUp={(e) => {
            const p = at(e, true);
            if (!dragging.current || !p) return;
            dragging.current = false;
            input({ event: "up", button: e.button, ...p });
          }}
          onPointerMove={(e) => {
            const p = at(e, dragging.current);
            if (!control || !p || e.timeStamp - lastMove < 30) return;
            lastMove = e.timeStamp;
            input({ event: "move", ...p });
          }}
          onContextMenu={(e) => control && e.preventDefault()}
          onKeyDown={(e) => {
            if (!control) return;
            e.preventDefault();
            held.current.add(e.code);
            input({ event: "keydown", key: e.key, code: e.code, shortcut: e.ctrlKey || e.metaKey });
          }}
          onKeyUp={(e) => {
            if (!control) return;
            e.preventDefault();
            held.current.delete(e.code);
            input({ event: "keyup", code: e.code });
            // macOS browsers swallow key-ups while Command is held.
            if (e.key === "Meta") releaseKeys();
          }}
          onBlur={releaseKeys}
        />
      </div>
    </div>
  );
}
