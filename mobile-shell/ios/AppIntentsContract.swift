// Contract scaffold — requires Xcode iOS target
// Issue #141: Reference Swift App Intents + WidgetKit timeline contract.
//
// Security invariants:
// - ZERO auth tokens or credentials in deep-link URLs.
// - ZERO secrets, approval codes, or chat transcripts in WidgetKit entries or push payloads.
// - Reuse the paired device's Keychain credentials via the gateway API client inside the app.
// - Respect Local Only by default on Quick Ask and Share Sheet routing.

import Foundation

public enum HarnessDeviceScope: String, Codable {
    case readInbox = "read_inbox"
    case approveOnly = "approve_only"
    case shareCapture = "share_capture"
}

public enum HarnessIntentAction: String, Codable {
    case quickAsk = "quick_ask"
    case approvePending = "approve_pending"
    case shareToHarness = "share_to_harness"
    case watchLater = "watch_later"

    public var requiredScope: HarnessDeviceScope {
        switch self {
        case .quickAsk, .shareToHarness, .watchLater:
            return .shareCapture
        case .approvePending:
            return .approveOnly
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
            if let cardId, cardId.range(of: "^[A-Za-z0-9_-]{1,64}$", options: .regularExpression) != nil {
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
public enum HarnessNotificationAction: String, Codable {
    case approveExactHash = "approve_exact_hash"
    case deny = "deny"
    case quickReply = "quick_reply"
}

// Xcode integration note:
// Conform `QuickAskIntent`, `ApprovePendingIntent`, `WatchLaterIntent` to `AppIntent`
// and `HarnessWidgetProvider` to `TimelineProvider` once an iOS target is added.
