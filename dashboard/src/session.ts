/** One dashboard session on one device. It is never reopened automatically, so a revoke stays revoked. */
export function openSession(
  device: string,
  handlers: {
    open: (send: (msg: object) => void) => void;
    binary: (kind: number, payload: Uint8Array<ArrayBuffer>) => void;
    message?: (msg: { type: string; message?: string }) => void;
    ended: (why: string) => void;
  },
) {
  const scheme = location.protocol === "https:" ? "wss" : "ws";
  const ws = new WebSocket(`${scheme}://${location.host}/ws/dashboard?device=${encodeURIComponent(device)}`);
  ws.binaryType = "arraybuffer";
  let why = "Disconnected from the device.";
  let closedByUs = false;
  const send = (msg: object) => {
    if (ws.readyState === WebSocket.OPEN) ws.send(JSON.stringify(msg));
  };
  ws.onopen = () => handlers.open(send);
  ws.onmessage = (e) => {
    if (typeof e.data !== "string") {
      const bytes = new Uint8Array(e.data as ArrayBuffer);
      handlers.binary(bytes[0], bytes.subarray(1));
      return;
    }
    const msg = JSON.parse(e.data);
    if (msg.type === "revoked") {
      why = "Session revoked on the device (kill switch).";
      ws.close();
    } else {
      if (msg.type === "error") why = msg.message;
      handlers.message?.(msg);
    }
  };
  ws.onclose = () => {
    if (!closedByUs) handlers.ended(why);
  };
  return {
    send,
    close() {
      closedByUs = true;
      ws.close();
    },
  };
}
