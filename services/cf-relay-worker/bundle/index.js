import { RoomRelayDO } from './room.js';

export { RoomRelayDO };

const IDENTIFIER_RE = /^[A-Za-z0-9_-]{1,128}$/;

function jsonResponse(body, status = 200) {
  return new Response(JSON.stringify(body), {
    status,
    headers: {
      'content-type': 'application/json; charset=utf-8',
      'cache-control': 'no-store',
    },
  });
}

function constantTimeEqualBytes(a, b) {
  const maxLen = Math.max(a.length, b.length);
  let diff = a.length ^ b.length;
  for (let i = 0; i < maxLen; i += 1) {
    const ba = i < a.length ? a[i] : 0;
    const bb = i < b.length ? b[i] : 0;
    diff |= ba ^ bb;
  }
  return diff === 0;
}

async function verifyBearerAuth(request, url, expectedToken) {
  if (!expectedToken || !expectedToken.trim()) {
    return true;
  }
  const authHeader = request.headers.get('Authorization') || '';
  let provided = '';
  if (authHeader.toLowerCase().startsWith('bearer ')) {
    provided = authHeader.slice(7).trim();
  } else {
    provided = (url.searchParams.get('token') || '').trim();
  }
  if (!provided) {
    return false;
  }
  const enc = new TextEncoder();
  const [da, db] = await Promise.all([
    crypto.subtle.digest('SHA-256', enc.encode(provided)),
    crypto.subtle.digest('SHA-256', enc.encode(expectedToken.trim())),
  ]);
  return constantTimeEqualBytes(new Uint8Array(da), new Uint8Array(db));
}

export default {
  async fetch(request, env) {
    const url = new URL(request.url);

    if (request.method === 'GET' && (url.pathname === '/health' || url.pathname === '/healthz')) {
      return jsonResponse({ status: 'ok', service: 'tactinput-cf-relay' }, 200);
    }

    let roomId = null;
    if (url.pathname === '/ws') {
      roomId = url.searchParams.get('room');
    } else if (url.pathname.startsWith('/ws/')) {
      roomId = url.pathname.slice(4);
    } else {
      return jsonResponse({ error: 'NOT_FOUND' }, 404);
    }

    if (!roomId || !IDENTIFIER_RE.test(roomId)) {
      return jsonResponse({ error: 'INVALID_ROOM' }, 400);
    }

    const deviceId = url.searchParams.get('device');
    if (deviceId !== null && deviceId !== '' && !IDENTIFIER_RE.test(deviceId)) {
      return jsonResponse({ error: 'INVALID_DEVICE' }, 400);
    }

    const authorized = await verifyBearerAuth(request, url, env.RELAY_TOKEN);
    if (!authorized) {
      return new Response('unauthorized', { status: 401 });
    }

    if ((request.headers.get('Upgrade') || '').toLowerCase() !== 'websocket') {
      return new Response('expected WebSocket upgrade', { status: 426 });
    }

    const id = env.ROOM_HUB.idFromName(roomId);
    const stub = env.ROOM_HUB.get(id);
    return stub.fetch(request);
  },
};
