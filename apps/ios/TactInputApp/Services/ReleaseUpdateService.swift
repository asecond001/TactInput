import Foundation

public struct ReleaseManifest: Codable, Equatable, Sendable {
    public let version: String
    public let tag: String
    public let published_at: String
    public let notes: String
    public let installer_name: String
    public let installer_url: String
    public let installer_sha256: String
    public let installer_size: UInt64
}

public enum UpdateCheckOutcome: Equatable, Sendable {
    case upToDate(current: String, latest: String)
    case updateAvailable(ReleaseManifest)
}

/// Official release checker mirroring PC `apps/windows-app/src/updater.rs`.
public enum ReleaseUpdateService {
    private struct GitHubAsset: Decodable {
        let name: String
        let browser_download_url: String
        let size: UInt64?
    }

    private struct GitHubRelease: Decodable {
        let tag_name: String
        let published_at: String?
        let body: String?
        let assets: [GitHubAsset]?
    }

    public static func checkForUpdate(
        currentVersion: String,
        manifestURL: String?,
        githubRepo: String
    ) async throws -> UpdateCheckOutcome {
        let manifest = try await fetchManifest(manifestURL: manifestURL, githubRepo: githubRepo)
        if compareSemver(manifest.version, isNewerThan: currentVersion) {
            return .updateAvailable(manifest)
        }
        return .upToDate(current: normalizeSemver(currentVersion), latest: normalizeSemver(manifest.version))
    }

    public static func fetchManifest(manifestURL: String?, githubRepo: String) async throws -> ReleaseManifest {
        let trimmedURL = manifestURL?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        if !trimmedURL.isEmpty {
            guard let url = URL(string: trimmedURL) else {
                throw URLError(.badURL)
            }
            let (data, _) = try await URLSession.shared.data(from: url)
            if let direct = try? JSONDecoder().decode(ReleaseManifest.self, from: data) {
                return direct
            }
            let gh = try JSONDecoder().decode(GitHubRelease.self, from: data)
            return try await resolveGitHubRelease(gh)
        }

        let cleanRepo = githubRepo.trimmingCharacters(in: CharacterSet(charactersIn: "/ "))
        let repo = cleanRepo.isEmpty ? TactAppGroup.defaultGitHubRepo : cleanRepo
        guard let apiURL = URL(string: "https://api.github.com/repos/\(repo)/releases/latest") else {
            throw URLError(.badURL)
        }
        var request = URLRequest(url: apiURL)
        request.setValue("application/vnd.github+json", forHTTPHeaderField: "Accept")
        request.setValue("TactInput-iOS/\(TactAppGroup.appVersion)", forHTTPHeaderField: "User-Agent")
        let (data, response) = try await URLSession.shared.data(for: request)
        if let http = response as? HTTPURLResponse, !(200...299).contains(http.statusCode) {
            throw NSError(domain: "ReleaseUpdateService", code: http.statusCode, userInfo: [NSLocalizedDescriptionKey: "GitHub API HTTP \(http.statusCode)"])
        }
        let gh = try JSONDecoder().decode(GitHubRelease.self, from: data)
        return try await resolveGitHubRelease(gh)
    }

    private static func resolveGitHubRelease(_ release: GitHubRelease) async throws -> ReleaseManifest {
        let assets = release.assets ?? []
        if let manifestAsset = assets.first(where: { $0.name.caseInsensitiveCompare("manifest.json") == .orderedSame }),
           let url = URL(string: manifestAsset.browser_download_url) {
            let (data, _) = try await URLSession.shared.data(from: url)
            return try JSONDecoder().decode(ReleaseManifest.self, from: data)
        }

        let version = normalizeSemver(release.tag_name)
        var sha = String(repeating: "0", count: 64)
        if let sumsAsset = assets.first(where: { $0.name.caseInsensitiveCompare("SHA256SUMS.txt") == .orderedSame }),
           let sumsURL = URL(string: sumsAsset.browser_download_url),
           let (sumsData, _) = try? await URLSession.shared.data(from: sumsURL),
           let sumsText = String(data: sumsData, encoding: .utf8),
           let firstHash = sumsText.split(whereSeparator: \.isNewline).first?.split(whereSeparator: \.isWhitespace).first,
           firstHash.count == 64 {
            sha = String(firstHash).lowercased()
        }

        let targetAsset = assets.first
        return ReleaseManifest(
            version: version,
            tag: release.tag_name,
            published_at: release.published_at ?? "",
            notes: release.body ?? "",
            installer_name: targetAsset?.name ?? "TactInput-iOS-\(version)",
            installer_url: targetAsset?.browser_download_url ?? "https://github.com/\(TactAppGroup.defaultGitHubRepo)/releases/tag/\(release.tag_name)",
            installer_sha256: sha,
            installer_size: targetAsset?.size ?? 0
        )
    }

    public static func normalizeSemver(_ raw: String) -> String {
        raw.trimmingCharacters(in: .whitespacesAndNewlines)
            .trimmingCharacters(in: CharacterSet(charactersIn: "vV"))
    }

    public static func compareSemver(_ candidate: String, isNewerThan current: String) -> Bool {
        let a = normalizeSemver(candidate).split(separator: "-").first?.split(separator: ".").compactMap { Int($0) } ?? []
        let b = normalizeSemver(current).split(separator: "-").first?.split(separator: ".").compactMap { Int($0) } ?? []
        let count = max(a.count, b.count)
        for i in 0..<count {
            let av = i < a.count ? a[i] : 0
            let bv = i < b.count ? b[i] : 0
            if av != bv { return av > bv }
        }
        return false
    }
}
