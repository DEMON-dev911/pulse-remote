import { FitAddon } from "@xterm/addon-fit";
import { Terminal as XTerm } from "@xterm/xterm";
import { useEffect, useRef, useState } from "react";
import { openSession } from "./session.ts";

const TERM = 2;

export default function Terminal({ device }: { device: string }) {
  const [attempt, setAttempt] = useState(0);
  const [ended, setEnded] = useState("");
  const host = useRef<HTMLDivElement>(null);

  useEffect(() => {
    setEnded("");
    const term = new XTerm({
      cursorBlink: true,
      fontSize: 13,
      fontFamily: "ui-monospace, SFMono-Regular, Menlo, Consolas, monospace",
      theme: { background: "#000000", foreground: "#cffafe", cursor: "#22d3ee", selectionBackground: "#155e75" },
    });
    const fit = new FitAddon();
    term.loadAddon(fit);
    term.open(host.current!);
    fit.fit();

    const session = openSession(device, {
      open: (send) => {
        send({ type: "term_open", cols: term.cols, rows: term.rows });
        term.focus();
      },
      // Raw bytes: xterm reassembles UTF-8 characters split across messages.
      binary: (kind, data) => {
        if (kind === TERM) term.write(data);
      },
      message: (m) => {
        if (m.type === "term_exit") term.write("\r\n[shell exited]\r\n");
        if (m.type === "error") setEnded(m.message ?? "The terminal failed.");
      },
      ended: setEnded,
    });

    term.onData((data) => session.send({ type: "term_input", data }));
    term.onResize(({ cols, rows }) => session.send({ type: "term_resize", cols, rows }));
    const resize = new ResizeObserver(() => {
      // A hidden tab has no size to fit to.
      if (host.current?.offsetParent) fit.fit();
    });
    resize.observe(host.current!);

    return () => {
      resize.disconnect();
      session.close();
      term.dispose();
    };
  }, [device, attempt]);

  return (
    <div className="flex min-h-0 flex-1 flex-col gap-3">
      {ended && (
        <div role="alert" className="flex items-center gap-3 rounded-md border border-red-400/50 p-2 text-sm text-red-200">
          {ended}
          <button className="btn" onClick={() => setAttempt((n) => n + 1)}>
            Reconnect
          </button>
        </div>
      )}
      <div className="panel min-h-0 flex-1 p-2">
        <div ref={host} className="h-full" />
      </div>
    </div>
  );
}
