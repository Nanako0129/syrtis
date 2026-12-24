using System.Runtime.InteropServices;
using System.Text.Json;
using System.Text.Json.Serialization;

namespace TokenBar.Interop;

public sealed class TbCoreException(string message) : Exception(message);

/// <summary>What a Cursor sync round is for; the int the core reads
/// (include/ctb.h, docs/cursor-sync.md): 0 Background (the 30-minute timer),
/// 1 Full Sync, 2 Quick Sync. The core treats any other value as Full.</summary>
public enum CursorSyncMode
{
    Background = 0,
    Full = 1,
    Quick = 2,
}

/// <summary>
/// Typed facade over the tb_core_ffi C ABI. Mirrors TBCore.swift in the macOS
/// repo: every entry point returns heap JSON that must be freed with tb_free
/// exactly once, wrapped in the envelope {"ok":true,"data":…} /
/// {"ok":false,"err":…} (tb_probe keeps its legacy top-level shape,
/// {"ok":true,"messages":N,"opencodeDb":{…}}; see <see cref="OpenCodeDbReport"/>).
/// Errors are the Rust fixed class strings, plus the C#-only
/// <c>timezoneUnavailable</c> from the four *Devices wrappers (even for a
/// local-only selection). All calls are blocking — invoke off the UI thread; AgentUsage() is also
/// network-bound (~30s worst case).
/// </summary>
public static class TbCore
{
    // Required-parameter enforcement mirrors Swift Decodable's strictness:
    // a wire payload missing a non-optional field fails the decode loudly
    // instead of silently binding 0/null (nullable DTO params carry `= null`
    // defaults, so omitted optionals still decode like Swift optionals).
    private static readonly JsonSerializerOptions JsonOpts = new(JsonSerializerDefaults.Web)
    {
        RespectRequiredConstructorParameters = true,
        RespectNullableAnnotations = true,
        Converters =
        {
            new JsonStringEnumConverter<FilterParityStatus>(allowIntegerValues: false),
            new JsonStringEnumConverter<PricingMode>(allowIntegerValues: false),
            new JsonStringEnumConverter<CostCoverage>(allowIntegerValues: false),
            new JsonStringEnumConverter<QuotaHistoryDurationSource>(allowIntegerValues: false),
            new JsonStringEnumConverter<QuotaHistorySampleOrigin>(allowIntegerValues: false),
        },
    };

    public static ProbeResult Probe()
    {
        var json = TakeString(NativeMethods.tb_probe());
        var probe = JsonSerializer.Deserialize<ProbeResult>(json, JsonOpts)
            ?? throw new TbCoreException("tb_probe returned null JSON");
        if (!probe.Ok)
        {
            throw new TbCoreException(probe.Err ?? "tb_probe reported ok=false");
        }

        return probe;
    }

    /// <summary>Contribution graph for <paramref name="year"/> (null = all
    /// time). Served from a &lt;=30s cache inside the cdylib when warm.</summary>
    public static UsagePayload Graph(string? year = null) =>
        Unwrap<UsagePayload>(NativeMethods.tb_graph(year));

    /// <summary>
    /// Contribution graph from the local scan for this call only. This is a
    /// blocking off-UI-thread operation; it bypasses outbound pricing
    /// resolution and the authoritative year-only graph cache.
    /// </summary>
    public static UsagePayload GraphLocalFirst(string? year = null) =>
        Unwrap<UsagePayload>(NativeMethods.tb_graph_local_first(year));

    /// <summary>
    /// Write to disk what the core still holds in memory. Call before a normal
    /// exit, off the UI thread: it takes the cache lock and rewrites the
    /// affected shards.
    /// </summary>
    public static void FlushCaches() => NativeMethods.tb_flush_caches();

    /// <summary>Contribution graph, always recomputed.</summary>
    public static UsagePayload RefreshGraph(string? year = null) =>
        Unwrap<UsagePayload>(NativeMethods.tb_refresh_graph(year));

    public static ModelReport ModelReport(string? year = null) =>
        Unwrap<ModelReport>(NativeMethods.tb_model_report(year));

    /// <summary>Per-hour report for <paramref name="year"/> (null = all time),
    /// restricted to <paramref name="clients"/> (null/empty = all clients).
    /// The core filters at the streaming scan, so a client slice yields
    /// accurate per-client totals for hours shared across clients (a
    /// downstream membership filter cannot — buckets fold all clients into
    /// one mixed total). NOTE: an empty selection therefore reaches the core
    /// as "all clients", not "no clients" — DashboardModel must publish an
    /// explicit empty report without calling this method.</summary>
    public static HourlyReport HourlyReport(string? year = null, IReadOnlyList<string>? clients = null) =>
        Unwrap<HourlyReport>(NativeMethods.tb_hourly_report(year, JoinClients(clients)));

    /// <summary>Per-agent report for <paramref name="year"/> (null = all
    /// time), restricted to <paramref name="clients"/> (null/empty = all
    /// clients). Scan-level filter, same rationale as
    /// <see cref="HourlyReport"/>.</summary>
    public static AgentsReport AgentsReport(string? year = null, IReadOnlyList<string>? clients = null) =>
        Unwrap<AgentsReport>(NativeMethods.tb_agents_report(year, JoinClients(clients)));

    /// <summary>
    /// Source configuration identity. Stable while the scan roots are; it
    /// changes when <c>tb_set_extra_scan_paths</c> replaces them, so read it
    /// after that call, not once per process. The full value is for cache
    /// binding only and must not be written to normal diagnostics or UI.
    /// </summary>
    public static string SourceContextId() =>
        ValidateSourceContextId(Unwrap<string>(NativeMethods.tb_source_context_id()));

    public static string ValidateSourceContextId(string value)
    {
        if (value is null || value.Length != 68 ||
            !value.StartsWith("sc1:", StringComparison.Ordinal))
        {
            throw new TbCoreException("source context ID has invalid format");
        }

        for (var index = 4; index < value.Length; index++)
        {
            var character = value[index];
            if (!((character >= '0' && character <= '9') ||
                  (character >= 'a' && character <= 'f')))
            {
                throw new TbCoreException("source context ID has invalid format");
            }
        }

        return value;
    }

    /// <summary>Source-generation-aware nil/full parity diagnostic for the
    /// hourly and Agents report filters.</summary>
    public static FilterParityProbe FilterParityProbe() =>
        Unwrap<FilterParityProbe>(NativeMethods.tb_filter_parity_probe());

    private static string? JoinClients(IReadOnlyList<string>? clients) =>
        clients is { Count: > 0 } ? string.Join(',', clients) : null;

    /// <summary>Live trace buckets over the trailing window (lazily re-parses
    /// at most every 10s inside the cdylib).</summary>
    public static IReadOnlyList<TraceBucket> UsageTrace(long windowSecs) =>
        Unwrap<IReadOnlyList<TraceBucket>>(NativeMethods.tb_usage_trace(windowSecs));

    /// <summary>Live tokens/min estimate (10-minute-window average).</summary>
    public static double TokensPerMin() =>
        Unwrap<TokensPerMin>(NativeMethods.tb_tokens_per_min()).Value;

    /// <summary>OAuth quota cards for codex/claude/antigravity/copilot.
    /// Network-bound; per-provider failures are reported in each snapshot's
    /// Error, not thrown.</summary>
    public static AgentUsagePayload AgentUsage() =>
        Unwrap<AgentUsagePayload>(NativeMethods.tb_agent_usage());

    /// <summary>Persisted quota-pace history, one entry per stored series.
    /// Disk-bound (call off the UI thread) and strictly read-only: unlike the
    /// recording path, this never quarantines, locks, or rewrites the store.
    /// A missing history file decodes as an empty list.</summary>
    public static IReadOnlyList<QuotaHistorySeries> QuotaHistory() =>
        Unwrap<IReadOnlyList<QuotaHistorySeries>>(NativeMethods.tb_quota_history());

    /// <summary>Per-message usage rows inside the absolute interval
    /// <c>[fromMs, untilMs)</c>. Expensive — scans the whole local corpus when
    /// the cdylib's cache is cold — and must be called off the UI thread. The
    /// cache is keyed by account and <c>fromMs</c>; <c>untilMs</c> is not
    /// quantised and is not part of the key. See <c>ctb.h</c>'s <c>tb_window_usage</c>
    /// for the cache shape this is built on. Always the primary Claude
    /// account (<c>accountKey</c> NULL).</summary>
    public static WindowUsage WindowUsage(long fromMs, long untilMs) =>
        WindowUsage(null, fromMs, untilMs);

    /// <summary><see cref="WindowUsage(long, long)"/> for one Claude account:
    /// <paramref name="accountKey"/> null is the primary (its window excludes
    /// every extra account's roots); otherwise an extra config directory
    /// exactly as the registry reports it on its <c>tb_agent_usage</c> card.
    /// A key with no registered roots is an error, never an empty window.</summary>
    public static WindowUsage WindowUsage(string? accountKey, long fromMs, long untilMs) =>
        Unwrap<WindowUsage>(NativeMethods.tb_window_usage(accountKey, fromMs, untilMs));

    /// <summary>Full-replace the extra Claude config directories
    /// (<c>CLAUDE_CONFIG_DIR</c> accounts) with <paramref name="directories"/>.
    /// Rejections come back by index with a fixed reason code; the input is
    /// never echoed, so neither the result nor an error carries a path.</summary>
    public static RootsResult SetClaudeConfigDirs(IReadOnlyList<string> directories) =>
        Unwrap<RootsResult>(NativeMethods.tb_set_claude_config_dirs(
            JsonSerializer.Serialize(directories, JsonOpts)));

    /// <summary>Whether appending <paramref name="candidate"/> to the saved
    /// list <paramref name="existing"/> would add a working extra Claude
    /// account: null, or the fixed reason code the registries would give.
    /// Changes no registry and reads only <c>&lt;home&gt;\.cc-mirror</c>,
    /// never the candidate.</summary>
    public static string? ValidateClaudeConfigDir(string candidate, IReadOnlyList<string> existing) =>
        Unwrap<ClaudeConfigDirCheck>(NativeMethods.tb_validate_claude_config_dir(
            JsonSerializer.Serialize(new { candidate, existing }, JsonOpts))).Reason;

    /// <summary>Full-replace the extra Claude scan roots (each account's
    /// <c>projects</c> and <c>transcripts</c>). The next report scans them and
    /// <see cref="SourceContextId"/> changes with them.</summary>
    public static RootsResult SetExtraClaudeScanPaths(IReadOnlyList<string> roots) =>
        SetExtraScanPaths(new Dictionary<string, IReadOnlyList<string>> { ["claude"] = roots });

    /// <summary>Full-replace the extra scan roots of every client
    /// (<c>claude</c>, <c>pi</c>, <c>dsh</c>): a client left out ends with
    /// none.</summary>
    public static RootsResult SetExtraScanPaths(IReadOnlyDictionary<string, IReadOnlyList<string>> roots) =>
        Unwrap<RootsResult>(NativeMethods.tb_set_extra_scan_paths(
            JsonSerializer.Serialize(roots, JsonOpts)));

    /// <summary>Replace the core's in-memory consent registry with
    /// <c>{"grok-bot":true}</c> or <c>{}</c> (see ctb.h). Local and cheap, no
    /// I/O. Throws <see cref="TbCoreException"/> on an error envelope.</summary>
    public static void SetKeychainConsent(string json) =>
        Unwrap<JsonElement>(NativeMethods.tb_set_keychain_consent(json));

    /// <summary>Full-replace the captured Antigravity accounts with
    /// <paramref name="json"/>, <c>[{"key","label"}]</c> exactly as Settings
    /// stores it. Holds no secret; a refused entry comes back by index with a
    /// fixed reason.</summary>
    public static RootsResult SetAntigravityAccounts(string json) =>
        Unwrap<RootsResult>(NativeMethods.tb_set_antigravity_accounts(json));

    /// <summary>Bind agy's current account for the next agent-usage fetches,
    /// <c>{"key","marker"}</c> or <c>{"key":null}</c> to clear (ctb.h). Holds
    /// no secret. Throws <see cref="TbCoreException"/> with a fixed code on a
    /// refused input, after the core has cleared its binding.</summary>
    public static void SetAntigravityBinding(string json) =>
        Unwrap<JsonElement>(NativeMethods.tb_set_antigravity_binding(json));

    /// <summary>Allow or forbid the primary Antigravity card's OAuth routes
    /// (Tier 2, macOS #596/#605, ctb.h); it does not gate the agy CLI. Off in
    /// every new process. An atomic store in the core; no I/O.</summary>
    public static void SetAntigravityRemoteFallback(bool allowed) =>
        Unwrap<JsonElement>(NativeMethods.tb_set_antigravity_remote_fallback(GateJson(allowed)));

    /// <summary>Allow or forbid the primary Antigravity card's local IDE route
    /// (Tier 1, ctb.h <c>tb_set_antigravity_local_ide_rpc</c>). Off in every
    /// new process. An atomic store in the core; no I/O.</summary>
    public static void SetAntigravityLocalIdeRpc(bool allowed) =>
        Unwrap<JsonElement>(NativeMethods.tb_set_antigravity_local_ide_rpc(GateJson(allowed)));

    /// <summary>Allow or forbid Antigravity captured accounts (Tier 3, ctb.h
    /// <c>tb_set_antigravity_captured_accounts_enabled</c>): capture,
    /// automatic capture, per-account polling and the bound substitution. Off
    /// in every new process. An atomic store in the core; no I/O.</summary>
    public static void SetAntigravityCapturedAccountsEnabled(bool allowed) =>
        Unwrap<JsonElement>(NativeMethods.tb_set_antigravity_captured_accounts_enabled(GateJson(allowed)));

    private static string GateJson(bool allowed) =>
        allowed ? """{"allowed":true}""" : """{"allowed":false}""";

    /// <summary>Copy agy's current Google login into Syrtis's own Credential
    /// Manager entry, after a refresh at Google: with a stored id_token, the
    /// client named by its aud, the secrets found next to that client id
    /// tried until one is accepted; for agy 1.4.x's login (no id_token), the
    /// candidate clients tried in turn until one succeeds. Both stop on a
    /// transport failure (<c>refresh_unreachable</c>), which includes HTTP 429
    /// and 5xx answers even with an OAuth error body. The agy 1.4.x search
    /// goes on only after an OAuth error answer; it stops on a 2xx without
    /// access_token, even one carrying an error field
    /// (<c>invalid_credential_format</c>), or an answer that is not
    /// an OAuth one (<c>refresh_unreachable</c>). On the stored-id_token path a
    /// non-OAuth answer is reported as <c>refresh_rejected</c> (unchanged), and
    /// every secret answering invalid_client or unauthorized_client as
    /// <c>oauth_client_rejected</c>. A
    /// response without a usable id_token fails with
    /// <c>invalid_credential_format</c>. Blocking, network. Throws
    /// <see cref="TbCoreException"/> carrying a fixed code (ctb.h). Does not
    /// register the account.</summary>
    public static AntigravityAccount AntigravityCapture() =>
        Unwrap<AntigravityAccount>(NativeMethods.tb_antigravity_capture());

    /// <summary>agy's login marker (its credential's LastWritten as a decimal
    /// FILETIME, or <c>absent</c>); attributes only, no secret.</summary>
    public static string AntigravityLoginMarker() =>
        Unwrap<AntigravityMarker>(NativeMethods.tb_antigravity_login_marker()).Marker;

    /// <summary>One automatic capture; <paramref name="removedKeys"/> are
    /// never stored: skipped before any request when agy's login carries an
    /// id_token; for agy 1.4.x's login (no id_token), after the token was
    /// refreshed with each candidate client until one succeeded, and before
    /// the write. Blocking, network.</summary>
    public static AntigravityAutoCaptureResult AntigravityAutoCapture(IReadOnlyList<string> removedKeys) =>
        Unwrap<AntigravityAutoCaptureResult>(NativeMethods.tb_antigravity_auto_capture(
            JsonSerializer.Serialize(removedKeys, JsonOpts)));

    /// <summary>Delete one captured account's Credential Manager entry and
    /// cached access token. Never revokes at Google.</summary>
    public static void AntigravityRemove(string key) =>
        Unwrap<AntigravityRemoved>(NativeMethods.tb_antigravity_remove(key));

    /// <summary>Whether one captured account's Credential Manager entry
    /// exists on this PC (<c>present</c>, <c>absent</c> or <c>failed</c>):
    /// existence only, no secret crosses. Blocking: call off the UI thread
    /// with a time limit.</summary>
    public static string AntigravityAccountPresence(string key) =>
        Unwrap<AntigravityPresence>(NativeMethods.tb_antigravity_account_presence(key)).Presence;

    /// <summary>Configure Cursor desktop sync (in-memory, default off: re-apply
    /// at launch) with a <see cref="CursorSyncRequest.Json"/> payload. The
    /// native side chooses every directory. Turning sync off deletes Syrtis's
    /// synced usage; when that cleanup cannot finish this throws
    /// <see cref="TbCoreException"/> <c>cleanupFailed</c> and sync is off all
    /// the same. A refused on push throws its fixed code (the caller stops
    /// syncing: <c>configRejected</c>). Disk-bound: call off the UI thread.</summary>
    public static CursorSyncConfig SetCursorSync(string json) =>
        Unwrap<CursorSyncConfig>(NativeMethods.tb_set_cursor_sync(json));

    /// <summary>Turn the Cursor quota provider on or off
    /// (<c>tb_set_cursor_quota</c>, <c>{"enabled":bool}</c>). Off in every
    /// new process; an atomic store in the core (off also drops the cached
    /// Cursor cards), no I/O. A refused payload leaves it off and throws
    /// <see cref="TbCoreException"/> <c>cursor_quota_invalid</c>.</summary>
    public static void SetCursorQuota(bool enabled) =>
        Unwrap<JsonElement>(NativeMethods.tb_set_cursor_quota(
            enabled ? """{"enabled":true}""" : """{"enabled":false}"""));

    /// <summary>Add-time check for a Cursor profile folder: validate-only,
    /// metadata only (no database is opened), never echoes a path. Call off
    /// the UI thread.</summary>
    public static CursorProfileValidation ValidateCursorProfile(string root, IReadOnlyList<string> existing) =>
        Unwrap<CursorProfileValidation>(NativeMethods.tb_validate_cursor_profile(
            CursorSyncRequest.ValidationJson(root, existing)));

    /// <summary>One Cursor sync now. Blocking (SQLite read + network, up to
    /// 45 minutes): never on the UI thread. Single-flight.</summary>
    public static CursorSyncStatus CursorSync(CursorSyncMode mode) =>
        Unwrap<CursorSyncStatus>(NativeMethods.tb_cursor_sync(NativeMode(mode)));

    /// <summary>The int <c>tb_cursor_sync</c> receives for <paramref name="mode"/>
    /// (explicit, so reordering the enum cannot change what the core is told).</summary>
    public static int NativeMode(CursorSyncMode mode) => mode switch
    {
        CursorSyncMode.Background => 0,
        CursorSyncMode.Quick => 2,
        _ => 1,
    };

    /// <summary>Whether Cursor desktop's state.vscdb exists (metadata only).</summary>
    public static bool CursorPresent() =>
        Unwrap<CursorPresence>(NativeMethods.tb_cursor_present()).Present;

    // ---- Remote-usage agent (ctb.h). EVERY call below blocks: never call on
    // the UI thread (RemotePairPoll up to 960 s, no cancellation). Errors
    // throw TbCoreException whose Message is the fixed class string
    // (notRunning, invalid, unsupported, sourceContextUnavailable, panic, ...).
    // The *Devices wrappers add one C#-only class, timezoneUnavailable.

    /// <summary>Start the agent on its real root (<c>home_override</c> is
    /// always NULL; anything else is <c>unsupported</c>). Blocking.</summary>
    public static RemoteAgentStatus RemoteStart() =>
        Unwrap<RemoteAgentStatus>(NativeMethods.tb_remote_start(null));

    /// <summary>Blocking.</summary>
    public static RemoteAgentStatus RemoteStop() =>
        Unwrap<RemoteAgentStatus>(NativeMethods.tb_remote_stop());

    /// <summary>Blocking.</summary>
    public static RemoteAgentStatus RemoteStatus() =>
        Unwrap<RemoteAgentStatus>(NativeMethods.tb_remote_status());

    /// <summary>Blocking.</summary>
    public static void RemoteSetSharing(bool enabled) =>
        Nothing(NativeMethods.tb_remote_sharing_set(enabled ? 1 : 0));

    /// <summary>Blocking. <paramref name="nodeLabel"/> null = none.</summary>
    public static RemoteAgentStatus RemoteListenConfigure(string host, int port, string? nodeLabel) =>
        Unwrap<RemoteAgentStatus>(NativeMethods.tb_remote_listen_configure(host, port, nodeLabel));

    /// <summary>Blocking.</summary>
    public static RemoteScopeDisclosure RemoteScopeDisclosure() =>
        Unwrap<RemoteScopeDisclosure>(NativeMethods.tb_remote_scope_disclosure());

    /// <summary>Approve the scope the owner was shown. Pass the
    /// <see cref="RemoteScopeDisclosure.OwnerInputsSha256"/> of that
    /// disclosure, exactly: no default, no disclosure read here, no retry. A
    /// mismatch throws <c>invalid</c> and writes nothing (R1/R4). Blocking.</summary>
    public static void RemoteScopeApprove(string ownerInputsSha256) =>
        Nothing(NativeMethods.tb_remote_scope_approve(ownerInputsSha256));

    /// <summary>The result's <c>PairUrl</c> is a secret: never log it. Blocking.</summary>
    public static RemoteOffer RemoteOfferCreate(long ttlSeconds) =>
        Unwrap<RemoteOffer>(NativeMethods.tb_remote_offer_create(ttlSeconds));

    /// <summary>Blocking.</summary>
    public static void RemoteOfferCancel(string offerId) =>
        Nothing(NativeMethods.tb_remote_offer_cancel(offerId));

    /// <summary>Blocking.</summary>
    public static IReadOnlyList<RemotePending> RemotePendingList() =>
        Unwrap<IReadOnlyList<RemotePending>>(NativeMethods.tb_remote_pending_list());

    /// <summary>By id, never by list index (R5); v1 of the protocol always
    /// uses SAS generation 1. Blocking.</summary>
    public static void RemoteApprove(string pendingId, long sasGeneration = 1) =>
        Nothing(NativeMethods.tb_remote_approve(pendingId, sasGeneration));

    /// <summary>By id, never by list index (R5). Blocking.</summary>
    public static void RemoteReject(string pendingId, long sasGeneration = 1) =>
        Nothing(NativeMethods.tb_remote_reject(pendingId, sasGeneration));

    /// <summary>Blocking.</summary>
    public static IReadOnlyList<RemoteGrant> RemoteGrants() =>
        Unwrap<IReadOnlyList<RemoteGrant>>(NativeMethods.tb_remote_grants());

    /// <summary>Blocking.</summary>
    public static void RemoteRevoke(string grantId) =>
        Nothing(NativeMethods.tb_remote_revoke(grantId));

    /// <summary>Where <see cref="RemotePairClaim"/> would connect; parses
    /// only. Blocking.</summary>
    public static RemotePairDestination RemotePairDestination(string pairUrl) =>
        Unwrap<RemotePairDestination>(NativeMethods.tb_remote_pair_destination(pairUrl));

    /// <summary>Blocking (connects).</summary>
    public static RemoteClaim RemotePairClaim(string pairUrl) =>
        Unwrap<RemoteClaim>(NativeMethods.tb_remote_pair_claim(pairUrl));

    /// <summary>Blocks up to 960 s waiting for the producer's approval, no
    /// cancellation: never on the UI thread.</summary>
    public static RemotePaired RemotePairPoll(long handle) =>
        Unwrap<RemotePaired>(NativeMethods.tb_remote_pair_poll(handle));

    /// <summary>Blocking.</summary>
    public static IReadOnlyList<RemotePeer> RemotePeers() =>
        Unwrap<IReadOnlyList<RemotePeer>>(NativeMethods.tb_remote_peers());

    /// <summary>Blocking.</summary>
    public static void RemotePeerRemove(string producerStatic) =>
        Nothing(NativeMethods.tb_remote_peer_remove(producerStatic));

    // ---- Device-aware pages. Blocking (Refresh pulls every selected
    // producer). The timezone is always this process's, as an IANA id. Every
    // *Devices wrapper can throw TbCoreException "timezoneUnavailable": a
    // C#-only class (not from Rust), raised before the native call even for a
    // local-only selection (see LocalIanaTimeZoneId).

    public static DeviceAwarePayload<UsagePayload> GraphDevices(
        string? year, DeviceSelection selection, DeviceFetchMode mode) =>
        DecodeDevices<UsagePayload>(NativeMethods.tb_graph_devices(
            year, SelectionJson(selection), LocalIanaTimeZoneId(), ModeString(mode)));

    public static DeviceAwarePayload<ModelReport> ModelReportDevices(
        string? year, DeviceSelection selection, DeviceFetchMode mode) =>
        DecodeDevices<ModelReport>(NativeMethods.tb_model_report_devices(
            year, SelectionJson(selection), LocalIanaTimeZoneId(), ModeString(mode)));

    public static DeviceAwarePayload<HourlyReport> HourlyReportDevices(
        string? year, IReadOnlyList<string>? clients, DeviceSelection selection, DeviceFetchMode mode) =>
        DecodeDevices<HourlyReport>(NativeMethods.tb_hourly_report_devices(
            year, JoinClients(clients), SelectionJson(selection), LocalIanaTimeZoneId(), ModeString(mode)));

    public static DeviceAwarePayload<AgentsReport> AgentsReportDevices(
        string? year, IReadOnlyList<string>? clients, DeviceSelection selection, DeviceFetchMode mode) =>
        DecodeDevices<AgentsReport>(NativeMethods.tb_agents_report_devices(
            year, JoinClients(clients), SelectionJson(selection), LocalIanaTimeZoneId(), ModeString(mode)));

    /// <summary>The page body and the device keys, both read from the one
    /// <c>data</c> object. Pure; split out for the fixture tests.</summary>
    public static DeviceAwarePayload<T> DecodeDeviceEnvelope<T>(string json)
    {
        var data = DecodeEnvelope<JsonElement>(json);
        var body = data.Deserialize<T>(JsonOpts)
            ?? throw new TbCoreException("FFI envelope 'data' decoded to null");
        var overlay = data.Deserialize<DeviceOverlay>(JsonOpts)
            ?? throw new TbCoreException("FFI envelope 'data' decoded to null");
        return new DeviceAwarePayload<T>(
            body, overlay.Devices, overlay.DuplicateWarning, overlay.Saturated, overlay.RemoteRangeLimited);
    }

    private static DeviceAwarePayload<T> DecodeDevices<T>(nint ptr) => DecodeDeviceEnvelope<T>(TakeString(ptr));

    private static string SelectionJson(DeviceSelection selection) =>
        JsonSerializer.Serialize(selection, JsonOpts);

    private static string ModeString(DeviceFetchMode mode) =>
        mode == DeviceFetchMode.Cached ? "cached" : "refresh";

    /// <summary>The IANA id of <paramref name="zone"/> (default: the local
    /// zone), which Rust needs: a Windows id would make the core mark every
    /// producer <c>incompatible</c>. An IANA-id zone is returned as is;
    /// otherwise the Windows id is converted through ICU. When conversion is
    /// impossible, or Windows DST adjustment is off for a zone whose IANA
    /// counterpart observes DST, this THROWS <see cref="TbCoreException"/>
    /// <c>timezoneUnavailable</c> rather than guess a zone (a wrong one would
    /// merge two zones' hour slots).</summary>
    public static string LocalIanaTimeZoneId(TimeZoneInfo? zone = null)
    {
        if (zone is null)
        {
            // TimeZoneInfo.Local is cached for the process; Rust reads the
            // current system zone on every call, so re-read it here.
            TimeZoneInfo.ClearCachedData();
            zone = TimeZoneInfo.Local;
        }

        if (zone.HasIanaId)
        {
            return zone.Id;
        }

        if (TimeZoneInfo.TryConvertWindowsIdToIanaId(zone.Id, out var iana) && !string.IsNullOrEmpty(iana))
        {
            // "Adjust for daylight saving time" off: Windows runs the zone on
            // standard time all year while the IANA zone would shift, so Rust
            // would bucket hours differently from this PC. Refuse.
            if (!zone.SupportsDaylightSavingTime &&
                TimeZoneInfo.FindSystemTimeZoneById(iana).SupportsDaylightSavingTime)
            {
                throw new TbCoreException("timezoneUnavailable");
            }

            return iana;
        }

        throw new TbCoreException("timezoneUnavailable");
    }

    private static void Nothing(nint ptr) => Unwrap<JsonElement>(ptr);

    /// <summary>
    /// Decodes the standard FFI envelope, returning the payload or throwing
    /// the embedded error. Pure logic, split out (like TBCore.decodeEnvelope)
    /// so the contract is unit-testable without the native library.
    /// </summary>
    public static T DecodeEnvelope<T>(string json)
    {
        using var doc = ParseOrThrow(json);
        var root = doc.RootElement;
        if (root.ValueKind != JsonValueKind.Object ||
            !root.TryGetProperty("ok", out var ok) ||
            ok.ValueKind is not (JsonValueKind.True or JsonValueKind.False))
        {
            throw new TbCoreException("FFI envelope missing boolean 'ok'");
        }

        if (ok.ValueKind == JsonValueKind.False)
        {
            var err = root.TryGetProperty("err", out var e) && e.ValueKind == JsonValueKind.String
                ? e.GetString()!
                : "unknown FFI error";
            throw new TbCoreException(err);
        }

        if (!root.TryGetProperty("data", out var data))
        {
            throw new TbCoreException("FFI envelope ok=true but missing 'data'");
        }

        return data.Deserialize<T>(JsonOpts)
            ?? throw new TbCoreException("FFI envelope 'data' decoded to null");
    }

    internal static T Unwrap<T>(nint ptr) => DecodeEnvelope<T>(TakeString(ptr));

    private static JsonDocument ParseOrThrow(string json)
    {
        try
        {
            return JsonDocument.Parse(json);
        }
        catch (JsonException ex)
        {
            throw new TbCoreException($"FFI returned malformed JSON: {ex.Message}");
        }
    }

    // Reads the returned heap JSON and frees it exactly once (TBCore.swift's
    // takeBytes counterpart) — the single legal consumer of a tb_* pointer.
    private static string TakeString(nint ptr)
    {
        if (ptr == 0)
        {
            throw new TbCoreException("FFI returned NULL");
        }

        try
        {
            return Marshal.PtrToStringUTF8(ptr)
                ?? throw new TbCoreException("FFI returned invalid UTF-8");
        }
        finally
        {
            NativeMethods.tb_free(ptr);
        }
    }
}

public sealed record ProbeResult(
    [property: JsonPropertyName("ok")] bool Ok,
    // The legacy error shape {"ok":false,"err":…} carries no messages field.
    [property: JsonPropertyName("messages")] long Messages = 0,
    [property: JsonPropertyName("err")] string? Err = null,
    [property: JsonPropertyName("opencodeDb")] OpenCodeDbReport? OpencodeDb = null);

/// <summary>
/// What the last read of the user's OpenCode DB settings found. SettingsFile is
/// absent | ok | tooLarge | unreadable | invalidJson. Issue reasons are
/// notAbsolute | emptyEnv (both withheld from the engine) | badFileName |
/// missing (handed over, the engine probably skips them); Index is the zero-based position within the
/// source's list ("env" or "file"). No path crosses the ABI. Only Smoke and
/// tests call Probe(); the app UI does not surface this (deferred decision).
/// </summary>
public sealed record OpenCodeDbReport(
    [property: JsonPropertyName("settingsFile")] string SettingsFile,
    [property: JsonPropertyName("handedToEngine")] int HandedToEngine,
    [property: JsonPropertyName("issues")] IReadOnlyList<OpenCodeDbIssue> Issues);

public sealed record OpenCodeDbIssue(
    [property: JsonPropertyName("source")] string Source,
    [property: JsonPropertyName("index")] int Index,
    [property: JsonPropertyName("reason")] string Reason);
