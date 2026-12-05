import http from "node:http";

const PORT = Number(process.env.ZALO_BRIDGE_PORT || process.env.PORT || 8787);
const BRIDGE_TOKEN = process.env.ZALO_BRIDGE_TOKEN || "";

let zcaModule = null;
try {
  zcaModule = await import("zca-js");
} catch {
  // Runs in lightweight HTTP bridge mode when zca-js is not installed yet.
}

const sessionState = {
  connected: false,
  authenticated: false,
  sessionId: null,
  zaloUserId: null,
  displayName: null,
  avatarUrl: null,
  updatedAt: new Date().toISOString(),
};

const inboundQueue = [];

function sendJson(res, statusCode, data) {
  res.writeHead(statusCode, { "Content-Type": "application/json; charset=utf-8" });
  res.end(JSON.stringify(data));
}

async function readJsonBody(req) {
  const chunks = [];
  for await (const chunk of req) {
    chunks.push(chunk);
  }
  const raw = Buffer.concat(chunks).toString("utf8").trim();
  if (!raw) return {};
  return JSON.parse(raw);
}

const server = http.createServer(async (req, res) => {
  const url = new URL(req.url || "/", `http://127.0.0.1:${PORT}`);
  const method = (req.method || "GET").toUpperCase();

  if (BRIDGE_TOKEN) {
    const authHeader = req.headers.authorization || "";
    const tokenHeader = req.headers["x-bridge-token"] || "";
    if (authHeader !== `Bearer ${BRIDGE_TOKEN}` && tokenHeader !== BRIDGE_TOKEN) {
      return sendJson(res, 401, { error: "Unauthorized bridge request" });
    }
  }

  try {
    if (method === "GET" && url.pathname === "/health") {
      return sendJson(res, 200, {
        ok: true,
        service: "ai-opc-zalo-bridge",
        zcaLoaded: Boolean(zcaModule),
      });
    }

    if (method === "GET" && url.pathname === "/status") {
      return sendJson(res, 200, {
        ...sessionState,
        mode: zcaModule ? "zca-js" : "bridge-standby",
      });
    }

    if (method === "GET" && url.pathname === "/check-session") {
      return sendJson(res, 200, {
        authenticated: sessionState.authenticated,
        session: sessionState,
      });
    }

    if (method === "POST" && url.pathname === "/manual-login") {
      const body = await readJsonBody(req);
      sessionState.connected = true;
      sessionState.authenticated = true;
      sessionState.sessionId = body.sessionId || `zalo-bridge-${Date.now()}`;
      sessionState.zaloUserId = body.zaloUserId || body.userId || null;
      sessionState.displayName = body.displayName || "Zalo Founder";
      sessionState.updatedAt = new Date().toISOString();
      return sendJson(res, 200, { status: "OK", session: sessionState });
    }

    if (method === "POST" && url.pathname === "/logout") {
      sessionState.connected = false;
      sessionState.authenticated = false;
      sessionState.sessionId = null;
      sessionState.zaloUserId = null;
      sessionState.displayName = null;
      sessionState.updatedAt = new Date().toISOString();
      return sendJson(res, 200, { status: "OK", loggedOut: true });
    }

    if (method === "POST" && url.pathname === "/webhook") {
      const body = await readJsonBody(req);
      if (body.text || body.message) {
        inboundQueue.push({
          id: body.id || `msg-${Date.now()}`,
          chatId: body.chatId || body.senderId || body.zaloUserId || "unknown",
          text: body.text || body.message,
          receivedAt: new Date().toISOString(),
        });
      }
      return sendJson(res, 200, { received: true, queued: inboundQueue.length });
    }

    if (method === "GET" && (url.pathname === "/messages" || url.pathname === "/inbound")) {
      const items = inboundQueue.splice(0, inboundQueue.length);
      return sendJson(res, 200, { messages: items });
    }

    if (method === "POST" && url.pathname === "/send") {
      const body = await readJsonBody(req);
      if (!body.chatId || !body.text) {
        return sendJson(res, 400, { error: "chatId and text are required" });
      }
      return sendJson(res, 200, {
        sent: true,
        mode: zcaModule ? "zca-js" : "bridge-simulated",
        chatId: body.chatId,
      });
    }

    return sendJson(res, 404, { error: `Unknown bridge route: ${method} ${url.pathname}` });
  } catch (err) {
    return sendJson(res, 500, { error: err instanceof Error ? err.message : String(err) });
  }
});

server.listen(PORT, "127.0.0.1", () => {
  console.log(`[zalo-bridge] listening on http://127.0.0.1:${PORT} (zca-js=${Boolean(zcaModule)})`);
});
