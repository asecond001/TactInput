import Foundation

/// One-click Cloudflare Workers zero-knowledge WebSocket relay provisioner (Host App only).
/// Mirrors PC `apps/windows-app/src/sync_provision.rs` Cloudflare API mode using `URLSession`.
enum CloudflareRelayProvisioner {
    static let defaultWorkerScriptName = "tactinput-relay-worker"
    static let workerCompatibilityDate = "2026-03-01"
    private static let cfApiBase = "https://api.cloudflare.com/client/v4"

    enum ProvisionStep: Sendable {
        case preparing
        case resolvingAccount
        case deploying
        case writingSecret
        case verifyingHealth

        var statusLabel: String {
            switch self {
            case .preparing: return "正在准备 Cloudflare Relay Worker 部署包..."
            case .resolvingAccount: return "正在识别 Cloudflare Account ID 与 workers.dev 域名..."
            case .deploying: return "正在上传 TactInput 零知识中继 Worker..."
            case .writingSecret: return "正在写入 RELAY_TOKEN 安全凭证并启用域名..."
            case .verifyingHealth: return "正在验证云端中继连通性 (/health)..."
            }
        }
    }

    struct ProvisionedWorkerArtifacts: Equatable, Sendable {
        let workerName: String
        let httpURL: String
        let wsURL: String
        let relayToken: String
        let roomSecret: String
        let healthOK: Bool
    }

    enum ProvisionError: LocalizedError {
        case message(String)

        var errorDescription: String? {
            switch self {
            case let .message(msg): return msg
            }
        }
    }

    static let embeddedRelayIndexJS: String = #"""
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
"""#

    static let embeddedRelayRoomJS: String = #"""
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
"""#

    static func normalizeWorkerScriptName(_ raw: String?) throws -> String {
        let trimmed = raw?.trimmingCharacters(in: .whitespacesAndNewlines)
        let candidate = (trimmed?.isEmpty == false ? trimmed! : defaultWorkerScriptName).lowercased()
        let validChars = candidate.unicodeScalars.allSatisfy {
            ($0.value >= 97 && $0.value <= 122) || ($0.value >= 48 && $0.value <= 57) || $0 == "-"
        }
        guard candidate.count <= 63,
              validChars,
              !candidate.hasPrefix("-"),
              !candidate.hasSuffix("-") else {
            throw ProvisionError.message("Worker 名称仅允许小写字母、数字和连字符，且须以字母/数字开头和结尾")
        }
        return candidate
    }

    static func toRelayWebSocketURL(_ raw: String) throws -> String {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines).trimmingCharacters(in: CharacterSet(charactersIn: "/"))
        guard !trimmed.isEmpty else {
            throw ProvisionError.message("中继 URL 不能为空")
        }
        let wsBase: String
        if trimmed.lowercased().hasPrefix("https://") {
            wsBase = "wss://" + String(trimmed.dropFirst("https://".count))
        } else if trimmed.lowercased().hasPrefix("http://") {
            wsBase = "ws://" + String(trimmed.dropFirst("http://".count))
        } else if trimmed.lowercased().hasPrefix("wss://") || trimmed.lowercased().hasPrefix("ws://") {
            wsBase = trimmed
        } else {
            wsBase = "wss://" + trimmed
        }
        return wsBase.lowercased().hasSuffix("/ws") ? wsBase : "\(wsBase)/ws"
    }

    static func provision(
        cfApiToken: String,
        workerName rawWorkerName: String?,
        cfAccountId: String?,
        existingRelayToken: String?,
        existingRoomSecret: String?,
        onStep: @MainActor @Sendable (ProvisionStep) -> Void
    ) async throws -> ProvisionedWorkerArtifacts {
        await onStep(.preparing)
        let apiToken = cfApiToken.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !apiToken.isEmpty else {
            throw ProvisionError.message("请填写 Cloudflare API 令牌")
        }
        let workerName = try normalizeWorkerScriptName(rawWorkerName)
        let relayToken: String = {
            if let t = existingRelayToken?.trimmingCharacters(in: .whitespacesAndNewlines), !t.isEmpty {
                return t
            }
            return String(TactCoreBridge.generateRoomSecret().prefix(48))
        }()
        let roomSecret: String = {
            if let s = existingRoomSecret?.trimmingCharacters(in: .whitespacesAndNewlines), !s.isEmpty {
                return s
            }
            return TactCoreBridge.generateRoomSecret()
        }()

        await onStep(.resolvingAccount)
        let explicitAcc = cfAccountId?.trimmingCharacters(in: .whitespacesAndNewlines)
        let accountId: String
        if let acc = explicitAcc, !acc.isEmpty {
            accountId = acc
        } else {
            let (status, body) = try await request(
                method: "GET",
                url: "\(cfApiBase)/accounts?per_page=5",
                bearerToken: apiToken
            )
            let json = try parseCfSuccessJSON(status: status, body: body)
            if let first = (json["result"] as? [[String: Any]])?.first,
               let id = (first["id"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines),
               !id.isEmpty {
                accountId = id
            } else {
                throw ProvisionError.message("无法识别 Cloudflare Account ID，请确认 API 令牌包含 Account:Read 与 Workers Scripts:Edit 权限")
            }
        }

        let subdomainURL = "\(cfApiBase)/accounts/\(accountId)/workers/subdomain"
        let (subStatus, subBody) = try await request(
            method: "GET",
            url: subdomainURL,
            bearerToken: apiToken
        )
        let existingSubdomain: String?
        if (200..<300).contains(subStatus) {
            let parsed = try parseCfSuccessJSON(status: subStatus, body: subBody)
            let sub = ((parsed["result"] as? [String: Any])?["subdomain"] as? String)?
                .trimmingCharacters(in: .whitespacesAndNewlines)
            existingSubdomain = (sub?.isEmpty == false) ? sub : nil
        } else if subStatus == 404 {
            existingSubdomain = nil
        } else {
            throw ProvisionError.message("读取 workers.dev 子域名失败 (\(parseCfV4Error(status: subStatus, body: subBody)))")
        }

        let subdomain: String
        if let existingSubdomain {
            subdomain = existingSubdomain
        } else {
            let suffix = String(
                accountId.lowercased().filter { $0.isASCII && ($0.isLetter || $0.isNumber) }.prefix(8)
            )
            let candidate = "tactinput-\(suffix)"
            let putBody = try JSONSerialization.data(withJSONObject: ["subdomain": candidate])
            let (putStatus, putResp) = try await request(
                method: "PUT",
                url: subdomainURL,
                bearerToken: apiToken,
                contentType: "application/json",
                body: putBody
            )
            if (200..<300).contains(putStatus) {
                let parsed = try? parseCfSuccessJSON(status: putStatus, body: putResp)
                let resolved = ((parsed?["result"] as? [String: Any])?["subdomain"] as? String)?
                    .trimmingCharacters(in: .whitespacesAndNewlines)
                subdomain = (resolved?.isEmpty == false) ? resolved! : candidate
            } else {
                throw ProvisionError.message("请先在 Cloudflare 控制台 Workers & Pages 中激活一次默认 workers.dev 子域名后重试")
            }
        }

        let settingsURL = "\(cfApiBase)/accounts/\(accountId)/workers/scripts/\(workerName)/settings"
        let (settingsStatus, settingsBody) = try await request(
            method: "GET",
            url: settingsURL,
            bearerToken: apiToken
        )
        let alreadyMigrated: Bool = {
            guard settingsStatus == 200,
                  let data = settingsBody.data(using: .utf8),
                  let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
                  let tag = (obj["result"] as? [String: Any])?["migration_tag"] as? String else {
                return false
            }
            return !tag.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        }()

        await onStep(.deploying)
        let scriptURL = "\(cfApiBase)/accounts/\(accountId)/workers/scripts/\(workerName)"
        let boundary = "----TactInputRelayBoundary\(TactCoreBridge.generateRoomSecret().prefix(16))"
        let contentType = "multipart/form-data; boundary=\(boundary)"

        let includeMigration = !alreadyMigrated
        let meta = try buildWorkerMetadataJSON(relayToken: relayToken, includeMigration: includeMigration)
        let payload = buildWorkerMultipartBody(
            boundary: boundary,
            metadataJSON: meta,
            indexJS: embeddedRelayIndexJS,
            roomJS: embeddedRelayRoomJS
        )

        var (uploadStatus, uploadBody) = try await request(
            method: "PUT",
            url: scriptURL,
            bearerToken: apiToken,
            contentType: contentType,
            body: payload
        )
        if includeMigration && isMigrationPreconditionError(status: uploadStatus, body: uploadBody) {
            let retryMeta = try buildWorkerMetadataJSON(relayToken: relayToken, includeMigration: false)
            let retryPayload = buildWorkerMultipartBody(
                boundary: boundary,
                metadataJSON: retryMeta,
                indexJS: embeddedRelayIndexJS,
                roomJS: embeddedRelayRoomJS
            )
            (uploadStatus, uploadBody) = try await request(
                method: "PUT",
                url: scriptURL,
                bearerToken: apiToken,
                contentType: contentType,
                body: retryPayload
            )
        }
        _ = try parseCfSuccessJSON(status: uploadStatus, body: uploadBody)

        await onStep(.writingSecret)
        let enableURL = "\(cfApiBase)/accounts/\(accountId)/workers/scripts/\(workerName)/subdomain"
        let enableBody = try JSONSerialization.data(withJSONObject: ["enabled": true])
        let (enableStatus, enableResp) = try await request(
            method: "POST",
            url: enableURL,
            bearerToken: apiToken,
            contentType: "application/json",
            body: enableBody
        )
        _ = try parseCfSuccessJSON(status: enableStatus, body: enableResp)

        let httpURL = "https://\(workerName).\(subdomain).workers.dev"
        let wsURL = try toRelayWebSocketURL(httpURL)

        await onStep(.verifyingHealth)
        let healthURL = "\(httpURL)/health"
        let healthOK: Bool
        if let (st, _) = try? await request(method: "GET", url: healthURL, bearerToken: nil) {
            healthOK = (200..<300).contains(st)
        } else {
            healthOK = false
        }

        return ProvisionedWorkerArtifacts(
            workerName: workerName,
            httpURL: httpURL,
            wsURL: wsURL,
            relayToken: relayToken,
            roomSecret: roomSecret,
            healthOK: healthOK
        )
    }

    private static func buildWorkerMetadataJSON(relayToken: String, includeMigration: Bool) throws -> String {
        var meta: [String: Any] = [
            "main_module": "index.js",
            "compatibility_date": workerCompatibilityDate,
            "bindings": [
                [
                    "type": "durable_object_namespace",
                    "name": "ROOM_HUB",
                    "class_name": "RoomRelayDO",
                ],
                [
                    "type": "secret_text",
                    "name": "RELAY_TOKEN",
                    "text": relayToken,
                ],
            ],
        ]
        if includeMigration {
            meta["migrations"] = [
                "new_tag": "v1",
                "new_sqlite_classes": ["RoomRelayDO"],
            ]
        }
        let data = try JSONSerialization.data(withJSONObject: meta)
        guard let json = String(data: data, encoding: .utf8) else {
            throw ProvisionError.message("编码 Worker 元数据失败")
        }
        return json
    }

    private static func buildWorkerMultipartBody(
        boundary: String,
        metadataJSON: String,
        indexJS: String,
        roomJS: String
    ) -> Data {
        var body = Data()
        func pushPart(header: String, content: String) {
            body.append(Data("--\(boundary)\r\n\(header)\r\n\r\n\(content)\r\n".utf8))
        }
        pushPart(
            header: "Content-Disposition: form-data; name=\"metadata\"\r\nContent-Type: application/json",
            content: metadataJSON
        )
        pushPart(
            header: "Content-Disposition: form-data; name=\"index.js\"; filename=\"index.js\"\r\nContent-Type: application/javascript+module",
            content: indexJS
        )
        pushPart(
            header: "Content-Disposition: form-data; name=\"room.js\"; filename=\"room.js\"\r\nContent-Type: application/javascript+module",
            content: roomJS
        )
        body.append(Data("--\(boundary)--\r\n".utf8))
        return body
    }

    private static func parseCfV4Error(status: Int, body: String) -> String {
        if let data = body.data(using: .utf8),
           let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
           let errors = obj["errors"] as? [[String: Any]],
           let msg = errors.first?["message"] as? String {
            return "HTTP \(status): \(msg)"
        }
        return "HTTP \(status)"
    }

    private static func parseCfSuccessJSON(status: Int, body: String) throws -> [String: Any] {
        guard (200..<300).contains(status) else {
            throw ProvisionError.message(parseCfV4Error(status: status, body: body))
        }
        guard let data = body.data(using: .utf8),
              let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else {
            throw ProvisionError.message("解析 Cloudflare 响应失败")
        }
        if let ok = obj["success"] as? Bool, !ok {
            throw ProvisionError.message(parseCfV4Error(status: status, body: body))
        }
        return obj
    }

    private static func isMigrationPreconditionError(status: Int, body: String) -> Bool {
        guard status == 400 || status == 412 else { return false }
        let lower = body.lowercased()
        return body.contains("10090") || lower.contains("migration") || lower.contains("already exists")
    }

    private static func request(
        method: String,
        url urlString: String,
        bearerToken: String?,
        contentType: String? = nil,
        body: Data? = nil
    ) async throws -> (Int, String) {
        guard let url = URL(string: urlString) else {
            throw ProvisionError.message("无效请求地址：\(urlString)")
        }
        var req = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 45)
        req.httpMethod = method
        if let bearerToken, !bearerToken.isEmpty {
            req.setValue("Bearer \(bearerToken)", forHTTPHeaderField: "Authorization")
        }
        if let contentType {
            req.setValue(contentType, forHTTPHeaderField: "Content-Type")
        }
        if let body {
            req.httpBody = body
        }
        let (data, resp) = try await URLSession.shared.data(for: req)
        let status = (resp as? HTTPURLResponse)?.statusCode ?? 0
        let text = String(data: data, encoding: .utf8) ?? ""
        return (status, text)
    }
}
