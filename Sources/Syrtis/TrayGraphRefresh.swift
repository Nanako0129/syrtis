import TokenBarCore

/// Keep whole graphs so a visibility edit applies to every comparison (#636).
struct TrayGraphRefresh {
    private(set) var lastGraph: UsagePayload?
    private var lastRoots: String?
    private var held: UsagePayload?
    private var holds = 0
    private static let maxHolds = 3

    // A cache hit could simply repeat the partial scan.
    var needsFullScan: Bool { held != nil }

    mutating func receive(
        _ graph: UsagePayload?, roots: String, currentRoots: String, hidden: Set<String>
    ) {
        // A stale first result can still populate an otherwise empty tray.
        guard let graph, lastGraph == nil || roots == currentRoots else { return }

        func visible(_ payload: UsagePayload) -> Int64 {
            payload.trayTotals(hidden: hidden, today: "").totalTokens
        }
        if let lastGraph, roots == lastRoots, holds < Self.maxHolds {
            let previous = visible(lastGraph)
            let incoming = visible(graph)
            if incoming < previous, !Self.close(incoming, to: previous),
               held.map({ !Self.close(incoming, to: visible($0)) }) ?? true {
                held = graph
                holds += 1
                return
            }
        }
        lastGraph = graph
        lastRoots = roots
        held = nil
        holds = 0
    }

    // Strictly below 5%, rounding the threshold up without multiplication.
    private static func close(_ value: Int64, to reference: Int64) -> Bool {
        guard reference > 0 else { return value == reference }
        guard value >= 0 else { return false }
        return abs(value - reference) <= (reference - 1) / 20
    }
}
