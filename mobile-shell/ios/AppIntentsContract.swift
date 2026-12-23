// Contract scaffold — requires Xcode iOS target (no iOS project exists in this repo yet)
// Issue #141: Reference Swift App Intents + WidgetKit timeline contract.
//
// Rules:
// - ZERO auth tokens or sign-in details in links.
// - Links may ONLY ask for `local_only` privacy (never less).
// - Native code passes raw shared text on and never routes or sends by itself.
// - Owner sign-in is NEVER stored on a phone.
// - Phone pairing covers only health checks and the two approval routes;
//   everything else needs a new narrow scope decided separately.
// - Approval code is shown only on the computer, so a notification cannot
//   finish an approval by itself. Card text and fingerprint always come from
//   the list just read from the computer; an unknown card_id opens the list.
// - Push is off until the owner turns it on. Only a fixed generic line such as
//   "Something is waiting in TOOL" may pass Apple push servers.
// - Register notification actions with `.authenticationRequired` and `.foreground`.

import Foundation

public enum HarnessDeviceScope: String, Codable {
    case readApprovals = "read_approvals"
    case decideApprovals = "decide_approvals"
    case needsNewScope = "needs_new_scope"
}

public enum HarnessIntentAction: String, Codable {
    case quickAsk = "quick_ask"
    case approvePending = "approve_pending"
    case shareToHarness = "share_to_harness"
    case watchLater = "watch_later"

    public var requiredScope: HarnessDeviceScope {
        switch self {
        case .approvePending:
            return .readApprovals
        case .quickAsk, .shareToHarness, .watchLater:
            return .needsNewScope
        }
    }

    /// Build a strictly token-free, `local_only` `harness://intent/<action>` link.
    /// Native code always opens the app and never runs actions automatically.
    public func makeDeepLink(cardId: String? = nil, kind: String? = nil) -> URL? {
        var components = URLComponents()
        components.scheme = "harness"
        components.host = "intent"
        components.path = "/\(rawValue)"

        var items: [URLQueryItem] = []
        switch self {
        case .quickAsk:
            items.append(URLQueryItem(name: "privacy", value: "local_only"))
        case .approvePending:
            if let cardId, cardId.range(of: "\\A[A-Za-z0-9_-]{1,64}\\z", options: .regularExpression) != nil {
                items.append(URLQueryItem(name: "card_id", value: cardId))
            }
        case .shareToHarness:
            if let kind, ["text", "url", "file_ref"].contains(kind) {
                items.append(URLQueryItem(name: "kind", value: kind))
            }
            items.append(URLQueryItem(name: "privacy", value: "local_only"))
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

/// WidgetKit timeline entry contract (nil when counts cannot be read; never fakes 0).
public struct HarnessWidgetEntry {
    public let date: Date
    public let waitingCount: Int?
    public let workingCount: Int?
    public let deepLink: URL?

    public init(date: Date, waitingCount: Int?, workingCount: Int?) {
        self.date = date
        self.waitingCount = waitingCount
        self.workingCount = workingCount
        self.deepLink = HarnessIntentAction.approvePending.makeDeepLink()
    }
}

/// Notification action IDs mirroring `web/src/mobile/os/intents.ts`.
public enum HarnessNotificationAction: String, Codable {
    case approveExactHash = "approve_exact_hash"
    case deny = "deny"
    case quickReply = "quick_reply"

    public var requiredScope: HarnessDeviceScope {
        switch self {
        case .approveExactHash, .deny:
            return .decideApprovals
        case .quickReply:
            return .needsNewScope
        }
    }
}
