// Contract scaffold — requires Xcode iOS target (no iOS project exists in this repo yet)
// Issue #141: Reference Swift App Intents + WidgetKit timeline contract.
//
// Security invariants:
// - ZERO auth tokens or credentials in deep-link URLs.
// - ZERO secrets, approval codes, pair codes, or chat transcripts in WidgetKit entries or push payloads.
// - Reuse the paired device's Keychain credentials via the gateway API client inside the app.
// - Real gateway scopes only: `read_approvals`, `decide_approvals`, `owner_session`.
// - Deep links NEVER auto-execute mutations (`autoExecute = false`).
// - Notification actions MUST use `UNNotificationActionOptions.authenticationRequired` + `.foreground`
//   and require BOTH exact `payload_hash` and single-use `code` for `POST /api/phone/approvals/{id}/decide`.
// - Respect Local Only by default on Quick Ask and Share Sheet routing.

import Foundation

public enum HarnessDeviceScope: String, Codable {
    case readApprovals = "read_approvals"
    case decideApprovals = "decide_approvals"
    case ownerSession = "owner_session"
}

public enum HarnessIntentAction: String, Codable {
    case quickAsk = "quick_ask"
    case approvePending = "approve_pending"
    case shareToHarness = "share_to_harness"
    case watchLater = "watch_later"

    public var requiredScope: HarnessDeviceScope {
        switch self {
        case .quickAsk, .shareToHarness, .watchLater:
            return .ownerSession
        case .approvePending:
            return .readApprovals
        }
    }

    /// Build a strictly token-free `harness://intent/<action>` URL.
    public func makeDeepLink(cardId: String? = nil, kind: String? = nil, localOnly: Bool = true) -> URL? {
        var components = URLComponents()
        components.scheme = "harness"
        components.host = "intent"
        components.path = "/\(rawValue)"

        var items: [URLQueryItem] = []
        switch self {
        case .quickAsk:
            items.append(URLQueryItem(name: "privacy", value: localOnly ? "local_only" : "standard"))
        case .approvePending:
            if let cardId, cardId.range(of: "\\A[A-Za-z0-9_-]{1,64}\\z", options: .regularExpression) != nil {
                items.append(URLQueryItem(name: "card_id", value: cardId))
            }
        case .shareToHarness:
            if let kind, ["text", "url", "file_ref"].contains(kind) {
                items.append(URLQueryItem(name: "kind", value: kind))
            }
            items.append(URLQueryItem(name: "privacy", value: localOnly ? "local_only" : "standard"))
        case .watchLater:
            if let kind, ["text", "url", "file_ref"].contains(kind) {
                items.append(URLQueryItem(name: "kind", value: kind))
            }
        }
        if !items.isEmpty {
            components.queryItems = items
        }
        return components.url
    }
}

/// WidgetKit timeline entry contract (no secrets, no transcripts, honest nil for unreadable counts).
/// Reads `GET /api/inbox/lanes` (`owner_session`; approval-only Device tokens receive 403).
public struct HarnessWidgetEntry {
    public let date: Date
    public let waitingCount: Int?
    public let workingCount: Int?
    public let localOnly: Bool
    public let deepLink: URL?

    public init(date: Date, waitingCount: Int?, workingCount: Int?, localOnly: Bool = true) {
        self.date = date
        self.waitingCount = waitingCount
        self.workingCount = workingCount
        self.localOnly = localOnly
        self.deepLink = HarnessIntentAction.approvePending.makeDeepLink()
    }
}

/// Notification action IDs mirroring `web/src/mobile/os/intents.ts`.
/// Register each action with `UNNotificationActionOptions.authenticationRequired` and `.foreground`
/// so no approval/deny/reply action executes from a locked notification shade.
public enum HarnessNotificationAction: String, Codable {
    case approveExactHash = "approve_exact_hash"
    case deny = "deny"
    case quickReply = "quick_reply"

    public var requiredScope: HarnessDeviceScope {
        switch self {
        case .approveExactHash, .deny:
            return .decideApprovals
        case .quickReply:
            return .ownerSession
        }
    }
}

// Xcode integration note:
// Conform `QuickAskIntent`, `ApprovePendingIntent`, `WatchLaterIntent` to `AppIntent`
// and `HarnessWidgetProvider` to `TimelineProvider` once an iOS target is added.
