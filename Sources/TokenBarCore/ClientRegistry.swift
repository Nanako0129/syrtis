import Foundation

// Client (agent) display registry, ported from the Tauri app's
// src/lib/clients.ts. SVG icons are not ported yet (later phase); this carries
// the display name + brand disc color used by chart legends and model rows.

public struct ClientStyle: Sendable {
    public let id: String
    public let displayName: String
    /// Brand disc color, hex.
    public let color: String
}

public enum ClientRegistry {
    static let entries: [String: (displayName: String, color: String)] = [
        "claude": ("Claude Code", "#d97706"),
        "openclaw": ("OpenClaw", "#dc2626"),
        "gemini": ("Gemini CLI", "#60a5fa"),
        // The `opencode` client also carries the OpenCode Go subscription quota
        // card (ported from mana.bar's OpenCodeGoProvider), fed by the
        // opencode-go api key in opencode's credential store (v2 SQLite, else v1
        // auth.json). No separate client id, mirroring how the Copilot quota
        // feeds the `copilot` tab.
        "opencode": ("OpenCode", "#1f2937"),
        // No form-factor suffix on these three: their sources are not
        // surface-scoped. `codex` reads ~/.codex/sessions, written by Codex
        // Desktop / the IDE extension / the CLI alike (a 1733-file sample was
        // 70% "Codex Desktop", 4% CLI). `copilot` merges the CLI/VS Code OTel
        // export with the desktop app's ~/.copilot/data.db. `cursor` is not a
        // session parser at all — it reads Cursor's account usage export CSV,
        // which bills IDE, cursor-agent and cloud agents into one ledger. The one
        // split is engine #69: events whose model starts with `grok-bot` are
        // logged under `grok-bot` instead.
        "codex": ("Codex", "#9ca3af"),
        "copilot": ("Copilot", "#1f2937"),
        "cursor": ("Cursor", "#0ea5e9"),
        "amp": ("Amp", "#10b981"),
        "droid": ("Droid", "#22c55e"),
        "hermes": ("Hermes", "#a78bfa"),
        "pi": ("Pi", "#f472b6"),
        "kimi": ("Kimi", "#fbbf24"),
        "junie": ("Junie", "#6b7280"),
        "opencodereview": ("OpenCodeReview", "#6b7280"),
        "qwen": ("Qwen CLI", "#7c3aed"),
        "roocode": ("Roo Code", "#ef4444"),
        "kilocode": ("KiloCode", "#f97316"),
        "kilo": ("Kilo CLI", "#f59e0b"),
        "mux": ("Mux", "#06b6d4"),
        "crush": ("Crush", "#ec4899"),
        "synthetic": ("Synthetic", "#64748b"),
        "goose": ("Goose", "#14b8a6"),
        "codebuff": ("Codebuff", "#8b5cf6"),
        "antigravity": ("Antigravity", "#3b82f6"),
        "zed": ("Zed", "#084fff"),
        "kiro": ("Kiro", "#9046ff"),
        "trae": ("Trae", "#ef4444"),
        "warp": ("Warp", "#01a4ff"),
        "cline": ("Cline", "#5b8def"),
        "antigravity-cli": ("Antigravity CLI", "#6366f1"),
        "jcode": ("Jcode", "#84cc16"),
        "micode": ("MiMo Code", "#fb923c"),
        "gjc": ("gjc", "#e11d48"),
        "grok": ("Grok Build", "#1f2937"),
        "grok-bot": ("Grok Bot", "#000000"),
        // Names and colors follow upstream tokscale's frontend constants
        // (packages/frontend/src/lib/constants.ts at fe72e1f9), except where
        // upstream's color repeats an existing client's here: two clients
        // with one color are indistinguishable in legends and tabs. Those
        // take a replacement at least ΔE76 22 from every registered color.
        "zcode": ("ZCode", "#3b5bdb"),
        "augment": ("Augment Code", "#9333ea"),
        "hindsight": ("Hindsight", "#0891b2"),
        "muse": ("Muse Code", "#0064e0"),
        // Upstream #6366f1 is antigravity-cli's.
        "reasonix": ("Reasonix", "#808000"),
        // Upstream #14b8a6 is goose's.
        "kimchi": ("Kimchi", "#7f1d1d"),
        // Upstream labels it "Senpi (OmO Native)"; Syrtis names the client
        // only, since the engine reads the base client and not OmO's children.
        "senpi": ("Senpi", "#2f6f63"),
        // Upstream #e11d48 is gjc's; fuchsia sits near the logo's pink-violet.
        "omp": ("Oh My Pi", "#d946ef"),
        // Vendor-local engine client (no upstream color). DeepSeek's #4d6bfe
        // sits 6.3 ΔE76 from antigravity-cli; navy keeps every client >= 22.
        "dsh": ("DeepSeek Harness", "#001259"),
        // Vendor-local engine client (tokscale-core UPSTREAM.md, no upstream
        // color). Antigravity family, so blue; sky-700 measures 23.7 ΔE76 from
        // the nearest registered color, above the 22 floor.
        "antigravity-extension": ("Antigravity Extension", "#0369a1"),
        // Quota only (`quotaOnlyIds`). Perplexity's own turquoise, although it
        // measures 13.3 ΔE76 from Hindsight: the floor of 22 keeps clients
        // apart in usage legends, and this one has no usage to draw there.
        "perplexity": ("Perplexity", "#20808d"),
    ]

    /// Clients with a quota card and no usage: nothing on this computer says
    /// what they spent.
    static let quotaOnlyIds: Set<String> = ["perplexity"]

    /// `allIds` without the clients that only have a quota: the list for
    /// anything about usage, such as a request to another device or the Discord
    /// client picker. Demo fixtures use it so every usage surface renders the
    /// same client set.
    public static var usageIds: [String] { allIds.filter { !quotaOnlyIds.contains($0) } }

    /// Every registered client id, sorted.
    public static var allIds: [String] { entries.keys.sorted() }

    public static func style(_ id: String) -> ClientStyle {
        if let entry = entries[id] {
            return ClientStyle(id: id, displayName: entry.displayName, color: entry.color)
        }
        // Fallback: title-case the id, neutral grey disc.
        let displayName = id.prefix(1).uppercased() + id.dropFirst()
        return ClientStyle(id: id, displayName: displayName, color: "#6b7280")
    }

    /// Display name with the trailing form-factor word dropped, as the chart
    /// legend does ("Claude Code" → "Claude").
    public static func shortName(_ id: String) -> String {
        let name = style(id).displayName
        let registeredNames = Set(entries.values.map { $0.displayName })
        for suffix in [" CLI", " Code"] where name.hasSuffix(suffix) {
            let base = String(name.dropLast(suffix.count))
            // Don't collapse onto a base that is itself another client's full
            // name — e.g. "Antigravity CLI" must stay distinct from the IDE
            // client "Antigravity".
            if !registeredNames.contains(base) {
                return base
            }
        }
        return name
    }

    // MARK: - Tab bar display order & visibility (new for tabs improvement)

    public static let tabOrderKey = "tokenbar.tabs.order"
    public static let tabHiddenKey = "tokenbar.tabs.hidden"
    /// Independent from `tabHiddenKey`: hides a client's Agent-limits quota
    /// card only, leaving its top tab (and cost/token/model data) visible.
    /// Added for accounts whose plan has no OAuth quota (e.g. Claude Console).
    public static let limitsHiddenKey = "tokenbar.limits.hidden"

    /// Canonicalize a live-tail client id to the registry's short id. The
    /// usage trace reports raw ids (`claude-code`, `codex-cli`, `gemini-cli`)
    /// while the hidden set, quota snapshots, and registry all key on short ids
    /// (`claude`, `codex`, `gemini`). EXPLICIT aliases only — no generic `-cli`
    /// suffix rule: `antigravity-cli` is a registered client id distinct from
    /// the `antigravity` IDE, so stripping `-cli` would conflate the two (hiding
    /// one would mis-target the other). Single source shared by the trace
    /// deny-filters and `AgentLimitsCard.normalizeTraceClient` (which layers its
    /// own generic `-cli` fold on top for quota-card attribution).
    public static func canonicalClient(_ id: String) -> String {
        switch id {
        case "claude-code": return "claude"
        case "codex-cli": return "codex"
        case "gemini-cli": return "gemini"
        default: return id
        }
    }

    /// The client whose quota snapshot a client's usage is served by, where the
    /// two identities differ. `antigravity-cli` and `antigravity-extension` are
    /// registered clients in their own right — process identity, tab, icon and
    /// preferences all stay distinct — but they draw on the `antigravity`
    /// subscription and the quota views fold them that way. Anything reasoning about which subscription a
    /// client's tokens consume has to fold it too, or it will conclude the CLI
    /// owns no subscription at all.
    public static func quotaOwner(_ id: String) -> String {
        antigravityQuotaMembers.contains(id) ? "antigravity" : id
    }

    /// Antigravity-family clients that spend the `antigravity` subscription:
    /// the CLI and the extension (IDE conversations DB), both separate engine
    /// clients with their own display, neither with a quota snapshot.
    private static let antigravityQuotaMembers: Set<String> = [
        "antigravity-cli", "antigravity-extension",
    ]

    /// The registered client behind an opencode subscription label. opencode
    /// reports which providers it is authed against as display labels rather
    /// than ids (`agent_usage.rs` builds them in `subscription_label`), so a
    /// consumer that needs the id must map them back here.
    /// The four labels `subscription_label` renames outright, and the client
    /// each names. Everything else it emits is a capitalized provider key, which
    /// cannot be resolved from this table alone. Kept as data rather than a
    /// `switch` so a caller can tell a rename from a passthrough — three of the
    /// four lowercase to their own id, so comparing the result against
    /// `label.lowercased()` cannot make that distinction.
    public static let subscriptionLabelAliases: [String: String] = [
        "Codex": "codex",
        "Claude": "claude",
        "Copilot": "copilot",
        "Gemini": "antigravity",
    ]

    public static func clientId(forSubscriptionLabel label: String) -> String {
        subscriptionLabelAliases[label] ?? label.lowercased()
    }

    /// Parses the comma-separated id form persisted by the tab order/hidden
    /// defaults into a set, tolerating an empty string. Single source of the
    /// CSV split so callers (and the reactive views, which pass their observed
    /// @AppStorage string) all agree on the shape.
    public static func parseIdSet(_ raw: String) -> Set<String> {
        Set(raw.isEmpty ? [] : raw.split(separator: ",").map(String.init))
    }

    /// Ordered variant of `parseIdSet` — keeps the saved sequence for callers
    /// that need positions (reorder/order sorting), not just membership.
    public static func parseIdList(_ raw: String) -> [String] {
        raw.isEmpty ? [] : raw.split(separator: ",").map(String.init)
    }

    /// Returns the set of client ids that the user has hidden from the top tabs (and now also from Agent limits cards).
    public static func hiddenClients() -> Set<String> {
        parseIdSet(UserDefaults.standard.string(forKey: tabHiddenKey) ?? "")
    }

    /// Returns the set of client ids whose Agent-limits card the user has
    /// hidden, independent of top-tab visibility.
    public static func hiddenLimitsClients() -> Set<String> {
        parseIdSet(UserDefaults.standard.string(forKey: limitsHiddenKey) ?? "")
    }

    /// Clients excluded from the menu-bar quota AUTO pick: tab-hidden ∪
    /// limits-hidden. A client hidden from either surface must not drive the
    /// tray quota % (an explicit tray selection is honored separately).
    public static func quotaExcludedClients() -> Set<String> {
        quotaExcludedClients(tabHidden: hiddenClients(), limitsHidden: hiddenLimitsClients())
    }

    /// Only tab visibility applies to the whole group. Quota switches remain
    /// independent for each member (e.g. hiding Build's quota keeps Bot).
    public static func quotaExcludedClients(
        tabHidden: Set<String>, limitsHidden: Set<String>
    ) -> Set<String> {
        hiddenTabClients(tabHidden).union(limitsHidden)
    }

    // MARK: - Grouped tabs

    /// Tabs that group more than one client id under a single top tab, each
    /// member keeping its own quota card and usage identity. Single table backing `tabSlice`, `tabClients`, and
    /// `tabLabel` — three separate ternaries is how a second group (Antigravity
    /// IDE + CLI, alongside Grok Build + Bot) would drift from the first.
    private static let tabGroups: [String: (members: [String], label: String)] = [
        "grok": (["grok", "grok-bot"], "Grok Build & Bot"),
        // Just "Antigravity", not "Antigravity IDE & CLI": read on the running
        // popover, the longer form crowded a tab row that already scrolls, and
        // "IDE" is a word neither member's display name uses. Grok keeps the
        // two-part form because "Grok Build" and "Grok Bot" are both product
        // names a user would look for; nobody looks for "Antigravity IDE".
        "antigravity": (["antigravity", "antigravity-cli", "antigravity-extension"], "Antigravity"),
    ]

    /// Reverse lookup built once: a group member's id -> the tab id it folds
    /// into (a group's own tab id maps to itself). Backs `tabClients`.
    private static let memberToTabId: [String: String] = tabGroups.reduce(into: [:]) {
        out, entry in
        for member in entry.value.members { out[member] = entry.key }
    }

    /// Client ids behind a top tab. The "grok" tab is a group: Grok Build
    /// (local CLI session logs) and Grok Bot (its own quota, plus the usage
    /// engine #69 splits out of Cursor's ledger) are different data sources shown as two sections under one tab. Same
    /// arrangement for "antigravity": the CLI carries the usage, the IDE
    /// client carries the quota.
    public static func tabSlice(_ id: String) -> [String] {
        tabGroups[id]?.members ?? [id]
    }

    /// Navigation includes configured quota sources even without local usage.
    /// Group members share one tab but retain their provider identities below it.
    public static func tabClients(present: [String], quotaIds: [String]) -> [String] {
        var seen = Set<String>()
        return (present + quotaIds).map { memberToTabId[$0] ?? $0 }
            .filter { seen.insert($0).inserted }
    }

    /// Quota curves use provider ids, never the grouped navigation ids alone.
    /// Keep local clients for loading/error cards and add quota-only providers.
    /// A present client is folded to the subscription it spends (`quotaOwner`)
    /// before slicing, so `antigravity-cli` with local records brings its whole
    /// group: otherwise, before the first payload or with Antigravity
    /// unconfigured, the tab's card fell to `antigravity-cli`, which has no
    /// quota history (Windows #219). Not to its tab: once engine #69 made Grok
    /// Bot's usage local, folding `grok-bot` to `grok` put the tab id itself in
    /// the list and a Bot-only user's Grok tab drew Grok Build's card, which has
    /// no window (same fix as Syrtis-Windows #246, 0956928).
    public static func quotaClients(
        present: [String], quotaIds: [String], tabHidden: Set<String>,
        orderRaw: String
    ) -> [String] {
        let hidden = hiddenTabClients(tabHidden)
        var seen = Set<String>()
        let ids = (present.map(quotaOwner).flatMap(tabSlice) + quotaIds)
            .filter { !hidden.contains($0) && seen.insert($0).inserted }
        return orderedClients(ids, orderRaw: orderRaw)
    }

    /// Tab-bar and single-client-titles label. Only a grouped tab differs
    /// from its short name; every other tab keeps `shortName`.
    public static func tabLabel(_ id: String) -> String {
        tabGroups[id]?.label ?? shortName(id)
    }

    /// Card titles retain the full client name for ordinary tabs.
    public static func tabDisplayName(_ id: String) -> String {
        tabSlice(id).count > 1 ? tabLabel(id) : style(id).displayName
    }

    /// Expand a hidden set so group members follow their tab: hiding the
    /// "grok" tab also hides the "grok-bot" row (which has no tab
    /// of its own to hide), and likewise "antigravity" / "antigravity-cli".
    /// Explicit member entries (e.g. "grok-bot" alone) pass through unchanged,
    /// so an independent limits-toggle on a member row keeps working.
    public static func withGroupMembers(_ ids: Set<String>) -> Set<String> {
        var out = ids
        for id in ids {
            if let group = tabGroups[id] { out.formUnion(group.members) }
        }
        return out
    }

    /// The superset of client ids that can show a row in the multi-agent
    /// Agent-limits card: `present` clients that carry a known limit
    /// (a placeholder row or a live quota snapshot), unioned with every client
    /// that has a quota snapshot right now. Some agents (e.g. Antigravity)
    /// report OAuth quota with no local session logs, so they are absent from
    /// `present` yet must still be offered a management row. `quotaIds` is the
    /// ordered list of snapshot client ids; `placeholders` the ids rendered
    /// with a placeholder row even without a snapshot. Pure — the View layer
    /// passes plain arrays/sets so TokenBarCore imports no UI types.
    public static func knownLimitsClients(
        present: [String], quotaIds: [String], placeholders: Set<String>
    ) -> [String] {
        let quotaSet = Set(quotaIds)
        func known(_ id: String) -> Bool { placeholders.contains(id) || quotaSet.contains(id) }
        var seen = Set<String>()
        // `flatMap(tabSlice)` for the same reason `quotaClients` does it: a
        // grouped tab is one id here and several rows on screen. With Grok
        // Build present locally and Grok Bot signed out, the card renders the
        // Bot's setup row (it has a placeholder) while an unexpanded `present`
        // offered no `grok-bot` toggle to hide it — the user could only hide
        // the whole Grok tab or every limits card. Expanding is idempotent, so
        // a caller that already sliced loses nothing.
        return (present.flatMap(tabSlice).filter(known) + quotaIds)
            .filter { seen.insert($0).inserted }
    }

    /// Sorts `ids` by the user's saved tab order (`tabOrderKey`), appending
    /// ids not yet in the saved order at the end in their incoming order.
    public static func orderedClients(_ ids: [String]) -> [String] {
        orderedClients(ids, orderRaw: UserDefaults.standard.string(forKey: tabOrderKey) ?? "")
    }

    /// Reactive overload: sorts against an explicitly-passed saved order string
    /// so a SwiftUI view that observes the @AppStorage raw re-renders when the
    /// order changes (the zero-arg variant reads UserDefaults for non-view
    /// callers and never invalidates a body on its own).
    /// The saved order read as TAB ids — the ordering counterpart of
    /// `hiddenTabClients`, and for the same reason.
    ///
    /// `tokenbar.tabs.order` can hold `antigravity-cli` from when the CLI had a
    /// tab of its own. `orderedClients` matches entries by exact id, so that
    /// entry supplies no position for the `antigravity` tab the row now emits
    /// and the tab lands at the end — the user's saved arrangement quietly
    /// rearranges itself on upgrade.
    ///
    /// Deliberately NOT folded inside `orderedClients`: four of its callers
    /// order MEMBER ids rather than tab ids (the limits card's rows, the
    /// Settings list, the tray, the Discord client list), and there both
    /// Antigravity members must keep distinct positions. Folding there would
    /// collapse them onto one index and leave their relative order to a
    /// tie-break.
    ///
    /// Deduplicated after folding: a saved order naming both members yields the
    /// same tab twice, and the first occurrence is the position to honour.
    static func tabOrder(_ raw: String) -> [String] {
        var seen = Set<String>()
        return parseIdList(raw)
            .map { memberToTabId[$0] ?? $0 }
            .filter { seen.insert($0).inserted }
    }

    /// Reactive overload: sorts against an explicitly-passed saved order string
    /// so a SwiftUI view that observes the @AppStorage raw re-renders when the
    /// order changes (the zero-arg variant reads UserDefaults for non-view
    /// callers and never invalidates a body on its own).
    ///
    /// Takes the saved ids as stored. Callers ordering TAB ids want
    /// `tabOrder(_:)` folded in first, which `displayClients` does; callers
    /// ordering MEMBER ids — the limits card's rows, the Settings list, the
    /// tray, the Discord client list — must not, because each member holds its
    /// own saved position there.
    public static func orderedClients(_ ids: [String], orderRaw: String) -> [String] {
        orderedClients(ids, order: parseIdList(orderRaw))
    }

    /// The sort itself, over an already-parsed order.
    ///
    /// Split from the string form so a caller can transform the saved list
    /// before it is applied without paying a re-parse or re-joining it into a
    /// CSV. `displayClients` is that caller: it folds grouped members onto
    /// their tab id first, and folding a string would mean splitting it, mapping
    /// it, joining it, and splitting it again.
    ///
    /// Ids absent from `order` sort last and keep their incoming relative
    /// order, so a newly discovered client appears at the end rather than at an
    /// arbitrary position.
    static func orderedClients(_ ids: [String], order: [String]) -> [String] {
        guard !order.isEmpty else { return ids }
        return ids.sorted { a, b in
            let ia = order.firstIndex(of: a) ?? Int.max
            let ib = order.firstIndex(of: b) ?? Int.max
            if ia == ib {
                // Preserve relative order among items with no explicit position.
                return ids.firstIndex(of: a)! < ids.firstIndex(of: b)!
            }
            return ia < ib
        }
    }

    /// Returns the subset of `present` clients to show in the top tab bar,
    /// filtered by hidden list and sorted according to the user's saved order.
    /// Clients not yet in the saved order are appended at the end (so newly
    /// discovered agents become visible without breaking existing custom order).
    public static func displayClients(present: [String]) -> [String] {
        let hidden = hiddenTabClients()
        return orderedClients(
            present.filter { !hidden.contains($0) },
            order: tabOrder(UserDefaults.standard.string(forKey: tabOrderKey) ?? ""))
    }

    /// The one reading of `tokenbar.tabs.hidden` every tab-visibility consumer
    /// takes, closed over both directions of the grouping.
    ///
    /// The stored value cannot be compared raw, because its consumers do not all
    /// compare it against the same kind of id:
    ///
    /// - against TAB ids — the tab row, and the guard that drops a hidden tab
    ///   back to Overview. These need the GROUP id present. An upgrading user
    ///   has `antigravity-cli` stored from when the CLI had its own tab, and the
    ///   tab row now emits `antigravity`, so a raw comparison silently returns a
    ///   tab the user hid.
    /// - against CLIENT ids — usage lenses, the year filter, the tray totals,
    ///   the live rate, the trace. These need EVERY MEMBER present. A fresh hide
    ///   stores `antigravity`, so a raw comparison leaves `antigravity-cli`'s
    ///   tokens in totals the user has hidden the tab for.
    ///
    /// Folding members to their group and then expanding back to all members
    /// satisfies both: the result carries the group id and every member id, so
    /// either kind of lookup hits. Idempotent, and a no-op for every ungrouped
    /// client.
    ///
    /// Grok has the same shape: since engine #69, `grok-bot` publishes usage
    /// too, so its contribution rows rely on this expansion exactly as
    /// `antigravity-cli`'s do. Antigravity is where the omission first showed.
    ///
    /// Tab visibility only. `limitsHidden` stays member-specific in both
    /// directions — each member keeps its own quota card under the shared tab,
    /// so folding there would make hiding one member's card hide the other's.
    public static func hiddenTabClients(_ raw: Set<String>) -> Set<String> {
        withGroupMembers(Set(raw.map { memberToTabId[$0] ?? $0 }))
    }

    /// `hiddenTabClients` over the stored value, for the non-view callers that
    /// read UserDefaults directly.
    public static func hiddenTabClients() -> Set<String> {
        hiddenTabClients(hiddenClients())
    }

    /// The stored hidden set after a tab switch is flipped to `visible`.
    ///
    /// The switch reads through `hiddenTabClients`, so its write has to be the
    /// inverse of that reading. Removing only `id` left a pre-grouping member id
    /// in place: with `antigravity-cli` stored from before the IDE and CLI
    /// shared one tab, turning the Antigravity switch back on removed
    /// `antigravity`, and the fold immediately hid the group again. Clearing the
    /// whole slice in both directions makes the write idempotent and converges
    /// the stored form on the tab id the switch reads. Members are re-added as
    /// the tab id when hiding, so `antigravity-cli` cannot sit in the set as a
    /// second, stale spelling of the same hidden tab.
    ///
    /// `id` may name the tab or any member of its group; it is folded to the tab
    /// first, so a caller holding a member id cannot write a second spelling of
    /// the same tab.
    public static func updatingTabVisibility(
        _ hidden: Set<String>, tab id: String, visible: Bool
    ) -> Set<String> {
        let tab = memberToTabId[id] ?? id
        var out = hidden
        out.subtract(tabSlice(tab))
        if !visible { out.insert(tab) }
        return out
    }

    /// Reactive overload of `displayClients`: takes the observed hidden/order
    /// raw strings so a SwiftUI view (e.g. the settings live preview) re-renders
    /// the instant the user toggles a tab or reorders, instead of waiting for
    /// the next poller tick to re-read UserDefaults.
    public static func displayClients(
        present: [String], hiddenRaw: String, orderRaw: String
    ) -> [String] {
        let hidden = hiddenTabClients(parseIdSet(hiddenRaw))
        return orderedClients(
            present.filter { !hidden.contains($0) }, order: tabOrder(orderRaw))
    }

    /// Direction-aware reorder helper (drag down inserts after, up before).
    /// Mirrors the logic used in AgentLimitsCard.
    public static func reorder(_ list: [String], from: String, to: String) -> [String] {
        guard let fromI = list.firstIndex(of: from),
              let toI = list.firstIndex(of: to),
              fromI != toI
        else { return list }

        var out = list.filter { $0 != from }
        let anchor = out.firstIndex(of: to)!
        out.insert(from, at: fromI < toI ? anchor + 1 : anchor)
        return out
    }

    /// Reorder a `visible` subset while preserving the positions of every id in
    /// `full` that isn't part of that subset. The drag operates on `visible`
    /// (e.g. the quota cards actually on screen — a subset that excludes hidden
    /// and non-quota clients), yet the saved order key drives the whole tab
    /// universe: writing only the reordered visible sequence would silently
    /// drop every off-screen id from the shared order. This recomputes the
    /// visible sequence, then rebuilds the full order by refilling the visible
    /// slots in their new order and leaving non-visible ids exactly where they
    /// were. Visible ids absent from `full` are appended at the end (the
    /// existing "newly discovered agent" semantics).
    public static func mergeReorder(
        full: [String], visible: [String], from: String, to: String
    ) -> [String] {
        let newVisible = reorder(visible, from: from, to: to)
        let visibleSet = Set(visible)
        var queue = newVisible[...]
        var out: [String] = []
        for id in full {
            if visibleSet.contains(id) {
                // Refill this visible slot with the next id from the reordered
                // sequence. `queue` starts as a permutation of `visible`, so it
                // has at least as many ids as there are visible slots in `full`.
                if let next = queue.first {
                    queue = queue.dropFirst()
                    out.append(next)
                }
            } else {
                out.append(id)
            }
        }
        // Visible ids that weren't already positioned in `full` land at the end.
        out.append(contentsOf: queue)
        return out
    }

    /// One-time migration: the Agent-limits drag order used to persist under
    /// "tokenbar.limits.order". It now shares `tabOrderKey` with the client tab
    /// bar, so fold an existing legacy value across once — otherwise upgrading
    /// users would silently lose their saved card arrangement. Idempotent: only
    /// fires when the new key is unset and a non-empty legacy value exists.
    public static func migrateLegacyOrderKey() {
        let defaults = UserDefaults.standard
        let legacyKey = "tokenbar.limits.order"
        guard defaults.object(forKey: tabOrderKey) == nil,
              let legacy = defaults.string(forKey: legacyKey),
              !legacy.isEmpty
        else { return }
        defaults.set(legacy, forKey: tabOrderKey)
    }
}
