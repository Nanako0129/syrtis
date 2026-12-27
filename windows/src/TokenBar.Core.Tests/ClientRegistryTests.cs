using Xunit;

namespace TokenBar.Core.Tests;

public class ClientRegistryTests : IDisposable
{
    private readonly string _dir = Path.Combine(
        Path.GetTempPath(), "tokenbar-tests", Guid.NewGuid().ToString("N"));

    private SettingsStore NewStore() => new(Path.Combine(_dir, "settings.json"));

    public void Dispose()
    {
        try
        {
            Directory.Delete(_dir, recursive: true);
        }
        catch
        {
        }
    }

    [Fact]
    public void KnownClientHasBrandStyle()
    {
        var style = ClientRegistry.Style("claude");
        Assert.Equal("Claude Code", style.DisplayName);
        Assert.Equal("#d97706", style.Color);
    }

    [Fact]
    public void UnknownClientTitleCasesWithGreyDisc()
    {
        var style = ClientRegistry.Style("mystery");
        Assert.Equal("Mystery", style.DisplayName);
        Assert.Equal("#6b7280", style.Color);
    }

    [Theory]
    [InlineData("claude", "Claude")]       // " Code" dropped
    [InlineData("codex", "Codex")]         // no suffix to drop (not surface-scoped)
    [InlineData("cursor", "Cursor")]       // no suffix to drop (not surface-scoped)
    [InlineData("amp", "Amp")]             // no suffix
    [InlineData("antigravity-cli", "Antigravity CLI")] // base collides with the IDE client
    public void ShortNameDropsFormFactorSafely(string id, string expected) =>
        Assert.Equal(expected, ClientRegistry.ShortName(id));

    // --- Tabs order & visibility delta ---

    [Fact]
    public void GrokBuildIsRegistered()
    {
        var style = ClientRegistry.Style("grok");
        Assert.Equal("Grok Build", style.DisplayName);
        Assert.Equal("#1f2937", style.Color);
    }

    [Fact]
    public void AllIdsAreSortedAndIncludeGrok()
    {
        var ids = ClientRegistry.AllIds;
        Assert.Contains("grok", ids);
        Assert.Equal(ids.OrderBy(x => x, StringComparer.Ordinal), ids);
    }

    // Both carry the same grey the unregistered fallback uses, so Style()
    // alone cannot tell a registered "junie" from an unregistered one. The
    // display name can: the fallback only upper-cases the first letter, so an
    // unregistered "opencodereview" would render "Opencodereview".
    [Theory]
    [InlineData("junie", "Junie")]
    [InlineData("opencodereview", "OpenCodeReview")]
    public void NewClientsAreRegisteredWithTheirOwnCasing(string id, string expected)
    {
        Assert.Contains(id, ClientRegistry.AllIds);
        Assert.Equal(expected, ClientRegistry.Style(id).DisplayName);
    }

    // Every client the pinned engine can emit is registered, so none renders
    // through the title-cased grey fallback. The list is kept equal to the
    // engine's ClientId::ALL by tb_core_ffi's engine_client_ids_match_the_fixture.
    [Fact]
    public void EveryEngineClientIsRegistered()
    {
        var path = Path.Combine(AppContext.BaseDirectory, "Fixtures", "engine-client-ids.json");
        using var doc = System.Text.Json.JsonDocument.Parse(File.ReadAllText(path));
        var ids = doc.RootElement.GetProperty("ids").EnumerateArray()
            .Select(id => id.GetString()!).ToList();

        // Control: an empty list must not pass vacuously.
        Assert.True(ids.Count >= 38, $"engine client list has {ids.Count} ids");
        Assert.Empty(ids.Except(ClientRegistry.AllIds));
        // A client that only has a quota is registered and never an engine one.
        Assert.Empty(ids.Intersect(ClientRegistry.QuotaOnlyIds));
        Assert.Empty(ClientRegistry.QuotaOnlyIds.Except(ClientRegistry.AllIds));
    }

    [Fact]
    public void PerplexityOnlyHasAQuota()
    {
        Assert.Equal(new ClientStyle("perplexity", "Perplexity", "#20808d"), ClientRegistry.Style("perplexity"));
        Assert.Equal(["perplexity"], ClientRegistry.QuotaOnlyIds);
    }

    // Nothing about usage names it: not the Discord picker before the first
    // scan, not a selection stored for it, not a request to another device.
    [Theory]
    [InlineData("")]
    [InlineData("perplexity")]
    public void AClientThatOnlyHasAQuotaIsInNoListAboutUsage(string stored)
    {
        DiscordPresence.Selection selection =
            stored.Length == 0 ? new DiscordPresence.Selection.MostUsed() : new DiscordPresence.Selection.Only(stored);
        var picker = DiscordPresence.SelectableClients(null, "", "", selection);
        Assert.Contains("kiro", picker);
        Assert.DoesNotContain("perplexity", picker);

        var request = global::TokenBar.App.DeviceOverlayRequests.ClientsArgument(null, new HashSet<string> { "claude" })!;
        Assert.Contains("kiro", request);
        Assert.DoesNotContain("perplexity", request);
    }

    // Each carries its own brand color, unlike the grey the unregistered
    // fallback uses, so removing an entry changes Style() even where the
    // fallback's title-casing would reproduce the name ("kimchi" → "Kimchi").
    [Theory]
    [InlineData("zcode", "ZCode", "#3b5bdb")]
    [InlineData("augment", "Augment Code", "#9333ea")]
    [InlineData("hindsight", "Hindsight", "#0891b2")]
    [InlineData("muse", "Muse Code", "#0064e0")]
    [InlineData("reasonix", "Reasonix", "#808000")]
    [InlineData("kimchi", "Kimchi", "#7f1d1d")]
    [InlineData("senpi", "Senpi", "#2f6f63")]
    [InlineData("omp", "Oh My Pi", "#d946ef")]
    [InlineData("dsh", "DeepSeek Harness", "#001259")]
    [InlineData("antigravity-extension", "Antigravity Extension", "#0369a1")]
    public void EngineSyncClientsAreRegisteredWithUpstreamStyle(string id, string name, string color)
    {
        Assert.Contains(id, ClientRegistry.AllIds);
        Assert.Equal(new ClientStyle(id, name, color), ClientRegistry.Style(id));
    }

    [Theory]
    [InlineData("claude-code", "claude")]
    [InlineData("codex-cli", "codex")]
    [InlineData("gemini-cli", "gemini")]
    [InlineData("antigravity-cli", "antigravity-cli")] // NOT folded — distinct client
    [InlineData("antigravity-extension", "antigravity-extension")] // NOT folded — distinct client
    [InlineData("amp", "amp")]
    public void CanonicalClientAliasesExplicitOnly(string id, string expected) =>
        Assert.Equal(expected, ClientRegistry.CanonicalClient(id));

    [Fact]
    public void ParseIdSetAndListTolerateEmptyAndBlanks()
    {
        Assert.Empty(ClientRegistry.ParseIdSet(""));
        Assert.Empty(ClientRegistry.ParseIdList(""));
        Assert.Equal(new HashSet<string> { "a", "b" }, ClientRegistry.ParseIdSet("a,,b"));
        Assert.Equal(["a", "b", "c"], ClientRegistry.ParseIdList("a,b,c"));
    }

    [Fact]
    public void QuotaExcludedIsUnionOfHiddenAndLimitsHidden()
    {
        var store = NewStore();
        store.SetString(ClientRegistry.TabHiddenKey, "claude,codex");
        store.SetString(ClientRegistry.LimitsHiddenKey, "codex,gemini");

        Assert.Equal(
            new HashSet<string> { "claude", "codex", "gemini" },
            ClientRegistry.QuotaExcludedClients(store));
    }

    /// <summary>The Settings switch writes what every reader parses: hiding
    /// adds the id (sorted, comma-joined as macOS stores it), showing removes
    /// only that id, and a fresh store reads the same set back.</summary>
    [Fact]
    public void SetLimitsHiddenRoundTripsThroughTheReaders()
    {
        var store = NewStore();
        ClientRegistry.SetLimitsHidden(store, "gemini", hidden: true);
        ClientRegistry.SetLimitsHidden(store, "codex", hidden: true);
        Assert.Equal("codex,gemini", store.GetString(ClientRegistry.LimitsHiddenKey));

        ClientRegistry.SetLimitsHidden(store, "gemini", hidden: false);
        ClientRegistry.SetLimitsHidden(store, "claude", hidden: false);
        var reread = NewStore();
        Assert.Equal(new HashSet<string> { "codex" }, ClientRegistry.HiddenLimitsClients(reread));
        Assert.Contains("codex", ClientRegistry.QuotaExcludedClients(reread));
    }

    [Fact]
    public void KnownLimitsClientsDedupesKeepingPresentThenQuotaOrder()
    {
        // present carries claude+codex; only codex has a known limit (quota),
        // claude is offered via placeholder; antigravity is quota-only.
        var known = ClientRegistry.KnownLimitsClients(
            present: ["claude", "codex", "mux"],
            quotaIds: ["codex", "antigravity"],
            placeholders: new HashSet<string> { "claude" });

        // mux has neither placeholder nor quota → dropped. codex appears once.
        Assert.Equal(["claude", "codex", "antigravity"], known);
    }

    [Fact]
    public void OrderedClientsSortsBySavedOrderAppendingUnknownStably()
    {
        var ordered = ClientRegistry.OrderedClients(
            ["gemini", "claude", "codex", "amp"], orderRaw: "codex,claude");
        // codex, claude by saved order; gemini, amp keep their incoming order.
        Assert.Equal(["codex", "claude", "gemini", "amp"], ordered);
    }

    [Fact]
    public void OrderedClientsWithEmptyOrderIsIdentity() =>
        Assert.Equal(["b", "a"], ClientRegistry.OrderedClients(["b", "a"], orderRaw: ""));

    [Fact]
    public void DisplayClientsFiltersHiddenThenOrders()
    {
        var display = ClientRegistry.DisplayClients(
            present: ["gemini", "claude", "codex"], hiddenRaw: "gemini", orderRaw: "codex,claude");
        Assert.Equal(["codex", "claude"], display);
    }

    [Fact]
    public void DisplayClientsStoreOverloadReadsBothKeys()
    {
        var store = NewStore();
        store.SetString(ClientRegistry.TabHiddenKey, "gemini");
        store.SetString(ClientRegistry.TabOrderKey, "codex,claude");

        Assert.Equal(
            ["codex", "claude"],
            ClientRegistry.DisplayClients(["gemini", "claude", "codex"], store));
    }

    [Fact]
    public void ResolveSelectionCanonicalizesPresentAndDefaultsToOverview()
    {
        var selection = ClientRegistry.ResolveSelection(
            present: ["claude-code", "claude", "codex-cli"],
            quotaIds: [],
            hiddenRaw: "",
            orderRaw: "codex,claude",
            activeTab: null);

        Assert.Equal(ClientRegistry.OverviewTab, selection.ActiveTab);
        Assert.Equal(["codex", "claude"], selection.DisplayClients);
        Assert.Equal(selection.DisplayClients, selection.SelectedClients);
    }

    [Fact]
    public void ResolveSelectionKeepsVisibleCanonicalActiveClient()
    {
        var selection = ClientRegistry.ResolveSelection(
            present: ["claude", "codex"],
            quotaIds: [],
            hiddenRaw: "",
            orderRaw: "",
            activeTab: "codex-cli");

        Assert.Equal("codex", selection.ActiveTab);
        Assert.Equal(["codex"], selection.SelectedClients);
    }

    [Fact]
    public void ResolveSelectionNormalizesHiddenOrMissingActiveClientToOverview()
    {
        var hidden = ClientRegistry.ResolveSelection(
            present: ["claude", "codex"],
            quotaIds: [],
            hiddenRaw: "codex",
            orderRaw: "",
            activeTab: "codex");
        var missing = ClientRegistry.ResolveSelection(
            present: ["claude", "codex"],
            quotaIds: [],
            hiddenRaw: "",
            orderRaw: "",
            activeTab: "gemini");

        Assert.Equal(ClientRegistry.OverviewTab, hidden.ActiveTab);
        Assert.Equal(["claude"], hidden.SelectedClients);
        Assert.Equal(ClientRegistry.OverviewTab, missing.ActiveTab);
        Assert.Equal(["claude", "codex"], missing.SelectedClients);
    }

    [Fact]
    public void ResolveSelectionKeepsAllHiddenAsEmptyOverview()
    {
        var selection = ClientRegistry.ResolveSelection(
            present: ["claude", "codex"],
            quotaIds: [],
            hiddenRaw: "claude,codex",
            orderRaw: "",
            activeTab: "codex");

        Assert.Equal(ClientRegistry.OverviewTab, selection.ActiveTab);
        Assert.Empty(selection.DisplayClients);
        Assert.Empty(selection.SelectedClients);
    }

    [Fact]
    public void ResolveSelectionReorderDoesNotChangeActiveMembership()
    {
        var selection = ClientRegistry.ResolveSelection(
            present: ["claude", "codex", "gemini"],
            quotaIds: [],
            hiddenRaw: "",
            orderRaw: "gemini,claude,codex",
            activeTab: "codex");

        Assert.Equal(["gemini", "claude", "codex"], selection.DisplayClients);
        Assert.Equal("codex", selection.ActiveTab);
        Assert.Equal(["codex"], selection.SelectedClients);
    }

    [Fact]
    public void ResolveSelectionStoreOverloadReadsOnlyTabKeys()
    {
        var store = NewStore();
        store.SetString(ClientRegistry.TabHiddenKey, "gemini");
        store.SetString(ClientRegistry.TabOrderKey, "codex,claude");
        store.SetString(ClientRegistry.ActiveTabKey, "codex");
        store.SetString(ClientRegistry.LimitsHiddenKey, "codex");

        var selection = ClientRegistry.ResolveSelection(
            ["gemini", "claude", "codex"], quotaIds: [], store);

        Assert.Equal(["codex", "claude"], selection.DisplayClients);
        Assert.Equal("codex", selection.ActiveTab);
        Assert.Equal(["codex"], selection.SelectedClients);
    }

    // --- Grouped tabs (Antigravity IDE + CLI) & quota-only tab sources ---

    [Fact]
    public void TabClientsAddsConfiguredQuotaOnlySourcesAndFoldsAntigravity()
    {
        // present carries local usage (claude, antigravity-cli); quotaIds adds
        // a configured quota-only source (copilot) and antigravity's own
        // quota card — the CLI and the IDE client fold onto one "antigravity"
        // tab rather than emitting two.
        var tabs = ClientRegistry.TabClients(
            present: ["claude", "antigravity-cli"],
            quotaIds: ["antigravity", "copilot"]);

        Assert.Equal(["claude", "antigravity", "copilot"], tabs);
    }

    [Theory]
    [InlineData("antigravity-cli", "antigravity")]
    [InlineData("antigravity-extension", "antigravity")]
    [InlineData("antigravity", "antigravity")]
    [InlineData("claude", "claude")]
    public void QuotaOwnerFoldsTheAntigravityFamilyToTheIdeSubscription(string id, string expected) =>
        Assert.Equal(expected, ClientRegistry.QuotaOwner(id));

    [Fact]
    public void TabSliceAndLabelIdentifyTheAntigravityGroup()
    {
        Assert.Equal(["antigravity", "antigravity-cli", "antigravity-extension"], ClientRegistry.TabSlice("antigravity"));
        Assert.Equal(["claude"], ClientRegistry.TabSlice("claude"));
        Assert.Equal("Antigravity", ClientRegistry.TabLabel("antigravity"));
        Assert.Equal("Claude", ClientRegistry.TabLabel("claude")); // ShortName fallback
        Assert.Equal("Antigravity", ClientRegistry.TabDisplayName("antigravity"));
        Assert.Equal("Claude Code", ClientRegistry.TabDisplayName("claude")); // full Style name
    }

    // W6a: Grok Build (local usage) and Grok Bot (weekly quota only) share
    // one "Grok Build & Bot" tab, as on macOS; grok-bot keeps its own style.
    [Fact]
    public void GrokBuildAndBotShareOneTab()
    {
        Assert.Equal(["grok", "grok-bot"], ClientRegistry.TabSlice("grok"));
        Assert.Equal("Grok Build & Bot", ClientRegistry.TabLabel("grok"));
        Assert.Equal("Grok Build & Bot", ClientRegistry.TabDisplayName("grok"));
        Assert.Equal(new ClientStyle("grok-bot", "Grok Bot", "#000000"), ClientRegistry.Style("grok-bot"));
        Assert.Equal(
            ["claude", "grok"],
            ClientRegistry.TabClients(present: ["claude"], quotaIds: ["grok-bot"]));
    }

    // Engine #69: Grok Bot usage arrives as a usage client "grok-bot" (it used
    // to be a `cursor` row). It folds into the Grok tab, is selected with the
    // grouped slice there, and no longer needs Cursor's tab.
    // This pins existing tab behavior (it passes on origin/main as well); it is
    // not an engine-pin detector. The Rust model_report test is that.
    [Fact]
    public void GrokBotUsageClientFoldsIntoTheGrokTabNotCursor()
    {
        Assert.Equal(["grok", "claude"], ClientRegistry.TabClients(present: ["grok-bot", "claude"], quotaIds: []));
        var selection = ClientRegistry.ResolveSelection(["grok-bot", "claude"], [], "", "", "grok");
        Assert.Equal("grok", selection.ActiveTab);
        Assert.Equal(["grok", "grok-bot"], selection.SelectedClients);
        Assert.DoesNotContain("cursor", selection.DisplayClients);
    }

    [Fact]
    public void HidingTheGrokTabHidesGrokBotToo()
    {
        Assert.Equal(
            new HashSet<string> { "grok", "grok-bot" },
            ClientRegistry.HiddenTabClients(new HashSet<string> { "grok" }));
        var store = NewStore();
        store.SetString(ClientRegistry.TabHiddenKey, "grok");
        Assert.Contains("grok-bot", ClientRegistry.QuotaExcludedClients(store));
    }

    [Fact]
    public void HiddenTabClientsFoldsALegacyMemberEntryOntoTheGroupAndExpandsBack()
    {
        // Legacy: only "antigravity-cli" was ever stored (from before the
        // fold existed). It must still exclude the group's tab id.
        var fromMember = ClientRegistry.HiddenTabClients(
            new HashSet<string> { "antigravity-cli" });
        Assert.Equal(
            new HashSet<string> { "antigravity", "antigravity-cli", "antigravity-extension" }, fromMember);

        // Fresh: the tab id was stored directly. It must still expand to
        // cover the CLI's usage rows.
        var fromTab = ClientRegistry.HiddenTabClients(new HashSet<string> { "antigravity" });
        Assert.Equal(new HashSet<string> { "antigravity", "antigravity-cli", "antigravity-extension" }, fromTab);

        // An ungrouped id passes through unchanged in both directions.
        Assert.Equal(new HashSet<string> { "claude" }, ClientRegistry.HiddenTabClients(
            new HashSet<string> { "claude" }));
    }

    [Fact]
    public void QuotaExcludedClientsFoldsTabHiddenMemberEntryOntoTheGroup()
    {
        var store = NewStore();
        store.SetString(ClientRegistry.TabHiddenKey, "antigravity-cli");
        Assert.Contains("antigravity", ClientRegistry.QuotaExcludedClients(store));
    }

    [Fact]
    public void QuotaExcludedClientsKeepsLimitsHiddenMemberSpecific()
    {
        // Limits-hidden must NOT fold: hiding only the CLI's limits card must
        // not also exclude the IDE client's quota card.
        var store = NewStore();
        store.SetString(ClientRegistry.LimitsHiddenKey, "antigravity-cli");
        Assert.DoesNotContain("antigravity", ClientRegistry.QuotaExcludedClients(store));
    }

    [Fact]
    public void TabOrderFoldsMemberIdsToTheGroupDeduped()
    {
        Assert.Equal(
            ["claude", "antigravity", "codex"],
            ClientRegistry.TabOrder("claude,antigravity-cli,antigravity,codex"));
    }

    [Fact]
    public void UnhidingTheAntigravityTabRestoresItToTheRow()
    {
        var store = NewStore();
        store.SetString(ClientRegistry.TabHiddenKey, "antigravity-cli");

        // Still resolvable as hidden beforehand.
        Assert.Contains("antigravity", ClientRegistry.HiddenTabClients(store));

        // Un-hide by clearing every member of the group, as the Settings
        // toggle does.
        store.SetString(ClientRegistry.TabHiddenKey, "");
        var tabs = ClientRegistry.DisplayClients(
            ClientRegistry.TabClients(present: [], quotaIds: ["antigravity"]), store);
        Assert.Contains("antigravity", tabs);
    }

    [Fact]
    public void ResolveSelectionForOverviewIsPresentUsageMinusHiddenNotTheTabRow()
    {
        // present = local usage clients only (antigravity-cli carries usage,
        // not the IDE's "antigravity"); configured = a quota-only source
        // (copilot) with no usage lens of its own.
        var selection = ClientRegistry.ResolveSelection(
            present: ["claude", "antigravity-cli"],
            quotaIds: ["copilot"],
            hiddenRaw: "",
            orderRaw: "",
            activeTab: null);

        Assert.Equal(ClientRegistry.OverviewTab, selection.ActiveTab);
        // Tab row: usage ∪ configured, grouped.
        Assert.Equal(["claude", "antigravity", "copilot"], selection.DisplayClients);
        // Overview selection: present usage clients only — never a quota-only
        // id with no usage lens.
        Assert.Equal(["claude", "antigravity-cli"], selection.SelectedClients);
        Assert.DoesNotContain("copilot", selection.SelectedClients);

        // With the Antigravity tab hidden, Overview drops both members.
        var withHiddenGroup = ClientRegistry.ResolveSelection(
            present: ["claude", "antigravity-cli"],
            quotaIds: ["copilot"],
            hiddenRaw: "antigravity",
            orderRaw: "",
            activeTab: null);
        Assert.DoesNotContain("antigravity-cli", withHiddenGroup.SelectedClients);
        Assert.DoesNotContain("antigravity", withHiddenGroup.DisplayClients);
    }

    [Fact]
    public void ResolveSelectionOnTheGroupedTabSelectsBothMembers()
    {
        var selection = ClientRegistry.ResolveSelection(
            present: ["claude", "antigravity-cli"],
            quotaIds: ["antigravity"],
            hiddenRaw: "",
            orderRaw: "",
            activeTab: "antigravity-cli"); // legacy stored id still resolves

        Assert.Equal("antigravity", selection.ActiveTab);
        Assert.Equal(["antigravity", "antigravity-cli", "antigravity-extension"], selection.SelectedClients);
    }

    [Fact]
    public void ResolveSelectionQuotaOnlyActiveTabFallsBackToOverviewUntilConfigured()
    {
        // The active tab names a quota-only provider that has not been
        // reported configured yet (quotaIds empty pre-attempt) — it cannot
        // resolve, so the render falls back to Overview.
        var beforeConfigured = ClientRegistry.ResolveSelection(
            present: ["claude"],
            quotaIds: [],
            hiddenRaw: "",
            orderRaw: "",
            activeTab: "copilot");
        Assert.Equal(ClientRegistry.OverviewTab, beforeConfigured.ActiveTab);

        // Once the quota payload lists it configured, the same stored tab id
        // resolves normally.
        var afterConfigured = ClientRegistry.ResolveSelection(
            present: ["claude"],
            quotaIds: ["copilot"],
            hiddenRaw: "",
            orderRaw: "",
            activeTab: "copilot");
        Assert.Equal("copilot", afterConfigured.ActiveTab);
        Assert.Equal(["copilot"], afterConfigured.SelectedClients);
    }

    [Theory]
    [InlineData("a", "c", "b,c,a,d")] // drag down: insert after target
    [InlineData("d", "b", "a,d,b,c")] // drag up: insert before target
    [InlineData("a", "a", "a,b,c,d")] // same id: unchanged
    public void ReorderIsDirectionAware(string from, string to, string expected)
    {
        var result = ClientRegistry.Reorder(["a", "b", "c", "d"], from, to);
        Assert.Equal(expected.Split(','), result);
    }

    [Fact]
    public void MergeReorderPreservesOffscreenPositions()
    {
        // full universe a..e; visible subset only a,c,e (b,d hidden off-screen).
        // Drag a after e within the visible subset → a,c,e becomes c,e,a.
        var merged = ClientRegistry.MergeReorder(
            full: ["a", "b", "c", "d", "e"], visible: ["a", "c", "e"], from: "a", to: "e");
        // b stays at slot 1, d stays at slot 3; visible slots refill c,e,a.
        Assert.Equal(["c", "b", "e", "d", "a"], merged);
    }

    [Fact]
    public void MigrateLegacyOrderKeyFoldsOnceThenIsIdempotent()
    {
        var store = NewStore();
        store.SetString("tokenbar.limits.order", "codex,claude");

        ClientRegistry.MigrateLegacyOrderKey(store);
        Assert.Equal("codex,claude", store.GetString(ClientRegistry.TabOrderKey));

        // Idempotent: a second run must not overwrite a user-changed new value.
        store.SetString(ClientRegistry.TabOrderKey, "claude");
        ClientRegistry.MigrateLegacyOrderKey(store);
        Assert.Equal("claude", store.GetString(ClientRegistry.TabOrderKey));
    }
}
