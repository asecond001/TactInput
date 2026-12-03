export class RoomRelayDO {
  constructor(state, env) {
    this.ctx = state;
    this.env = env;
  }

  async fetch(request) {
    if ((request.headers.get('Upgrade') || '').toLowerCase() !== 'websocket') {
      return new Response('expected WebSocket upgrade', { status: 426 });
    }

    const pair = new WebSocketPair();
    const [client, server] = Object.values(pair);

    // Zero-knowledge relay: accept Hibernatable WebSocket without persisting or logging payloads.
    this.ctx.acceptWebSocket(server);
    return new Response(null, { status: 101, webSocket: client });
  }

  async webSocketMessage(ws, message) {
    const peers = this.ctx.getWebSockets();
    for (const peer of peers) {
      if (peer === ws) {
        continue;
      }
      try {
        peer.send(message);
      } catch {
        try {
          peer.close(1011, 'peer send failed');
        } catch {
          // Ignore already closed socket
        }
      }
    }
  }

  async webSocketClose(ws, code, reason) {
    try {
      ws.close(code || 1000, reason || '');
    } catch {
      // Ignore already closed socket
    }
  }

  async webSocketError(ws) {
    try {
      ws.close(1011, 'socket error');
    } catch {
      // Ignore already closed socket
    }
  }
}
