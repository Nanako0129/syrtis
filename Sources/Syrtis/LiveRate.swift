import Foundation
import TokenBarCore

/// Shared rate policy for every UI surface. Hidden clients are removed from
/// the live trace when necessary; otherwise the injected source's raw rate is
/// used unchanged.
enum LiveRate {
    /// The rate to display, with hidden clients excluded.
    ///
    /// Takes the source's own figure whenever nothing is hidden, which is both
    /// the common case and the cheap one: `tokensPerMin()` is a single value,
    /// while excluding a client means pulling a 10-minute trace and re-summing
    /// it here, because a rate that has already been aggregated cannot have a
    /// client subtracted from it afterwards.
    ///
    /// The hidden set comes from `hiddenTabClients()`, so hiding a grouped tab
    /// removes every client under it rather than only the id that was stored.
    static func current(source: any UsageDataSource) async throws -> Double {
        let hidden = ClientRegistry.hiddenTabClients()
        guard !hidden.isEmpty else { return try await source.tokensPerMin() }
        let rows = try await source.usageTrace(windowSecs: 600)
        return TraceBucket.totalRate(rows, hidden: hidden)
    }

    /// Derives the displayed live token rate from the 10-minute trace buckets
    /// fetched by `DashboardModel.pollTrace()`. Returns `nil` before a trace
    /// fetch succeeds or after a failed fetch, and `0` only when a settled
    /// trace has no visible activity.
    ///
    /// When no clients are hidden, folds integer `tokens` with saturating Int64
    /// addition and computes `Double(Float(total) / 10.0)` so rounding matches
    /// `tb_tokens_per_min` (`rate_in_window(600)`) bit-for-bit rather than
    /// summing pre-rounded per-bucket floats.
    nonisolated static func derivedTokensPerMin(
        trace: [TraceBucket]?,
        hidden: Set<String>
    ) -> Double? {
        guard let trace else { return nil }
        guard hidden.isEmpty else {
            return TraceBucket.totalRate(trace, hidden: hidden)
        }
        let totalTokens = trace.reduce(Int64(0)) { $0.saturatingAdding($1.tokens) }
        return Double(Float(totalTokens) / Float(10.0))
    }
}
