using System.Text.Json;
using TokenBar.Interop;

namespace TokenBar.Core;

/// <summary>
/// The Cursor quota switch (macOS #602 <c>CursorQuota</c>; plan
/// <c>port/plan.md</c> slice A2). Default off. The core switch
/// (<c>tb_set_cursor_quota</c>) is in-memory and off at every launch, so the
/// stored choice is pushed at launch, before the first quota poll
/// (<see cref="ApplyAtLaunch"/>, App.StartCursorQuota), and on every change
/// (<see cref="Set"/>).
/// <para>
/// R4: the choice and the account e-mails live only in the machine-bound
/// store (<see cref="Store"/>, the Antigravity store under
/// <c>%LOCALAPPDATA%</c>), never in the roaming settings: turning it on on
/// one PC must not make another PC read its Cursor sign-in.
/// </para>
/// <para>
/// R3: the core is told "on" only in a user run
/// (<see cref="CursorSync.IsUserRuntime"/>) with the stored choice on.
/// </para>
/// <para>
/// R5: every agent-usage payload passes <see cref="Publish"/> in the one
/// shared fetch (<see cref="AgentUsageFetchCoordinator.Shared"/>) before any
/// consumer sees it: while the switch is off it carries no Cursor card and no
/// e-mail is remembered. A payload a consumer already holds goes through
/// <see cref="DropCursorWhileOff"/> on the switch's epoch change, so turning
/// it off hides the Cursor cards at once even if the refetch fails.
/// </para>
/// </summary>
public static class CursorQuotaGate
{
    public const string Key = "tokenbar.cursor.quotaEnabled";

    public const string ClientId = "cursor";

    /// <summary>The snapshot source the core publishes for a sealed Cursor
    /// sign-in it may not open (<c>agent_usage.rs cursor_failure_source</c>).</summary>
    public const string NeedsKeySource = "cursor-needs-key";

    /// <summary>The machine-bound store this process reads and writes (set at
    /// launch to <c>AppSettings.Antigravity</c>). Until then an empty
    /// in-memory store: off, so a payload published before launch wiring
    /// carries no Cursor card.</summary>
    public static SettingsStore Store { get; set; } = SettingsStore.InMemory();

    /// <summary>Serializes a change against a publication, so a poll that
    /// read "on" cannot write e-mails back after the switch went off and
    /// cleared them.</summary>
    private static readonly object Gate = new();

    /// <summary>The stored choice; off when absent or not a bool.</summary>
    public static bool IsOn(SettingsStore store) => store.GetBool(Key, false);

    /// <summary>What the core is told (R3): the stored choice, and never in a
    /// non-user run (startup probe, icon dump, harnesses).</summary>
    public static bool CoreEnabled(SettingsStore store, IEnumerable<string> arguments) =>
        CursorSync.IsUserRuntime(arguments) && IsOn(store);

    /// <summary>The launch push. With the stored choice off the remembered
    /// e-mails are removed (macOS <c>CursorQuota.apply</c>).</summary>
    public static void ApplyAtLaunch(
        SettingsStore store, IEnumerable<string> arguments, Action<bool> push, Action<string> log)
    {
        lock (Gate)
        {
            if (!IsOn(store))
            {
                CursorAccountEmails.Clear(store);
            }

            PushOrTurnOff(store, CoreEnabled(store, arguments), push, log);
        }
    }

    /// <summary>A change from Settings (no confirmation, as macOS). Off
    /// reaches the core before the store and clears the e-mails; on is stored
    /// first and then pushed, and a refused push stores off again, so the
    /// switch never reads on while the core is off (and keeps no e-mail).
    /// Then both quota consumers drop the Cursor cards they hold if it is off
    /// and refetch (<see cref="QuotaEpoch.Signal"/>; a payload fetched before
    /// the change is discarded). Returns the stored choice after the change.</summary>
    public static bool Set(
        SettingsStore store, bool on, IEnumerable<string> arguments, Action<bool> push, Action<string> log)
    {
        lock (Gate)
        {
            if (on)
            {
                store.SetBool(Key, true);
                PushOrTurnOff(store, CoreEnabled(store, arguments), push, log);
            }
            else
            {
                // A throwing off push still leaves the core off (fail-closed
                // setter), so the store follows it.
                Push(push, false, log);
                store.SetBool(Key, false);
                CursorAccountEmails.Clear(store);
            }
        }

        QuotaEpoch.Signal();
        return IsOn(store);
    }

    /// <summary>R5, the publication guard: the shared fetch's result as the
    /// consumers may see it. Switch off: every <c>cursor</c> card dropped and
    /// nothing remembered (a poll that finishes after the switch went off
    /// publishes and writes nothing of Cursor's). Switch on: the Cursor
    /// e-mails are remembered before any view labels an account.</summary>
    public static AgentUsagePayload Publish(AgentUsagePayload payload, SettingsStore store)
    {
        lock (Gate)
        {
            if (!IsOn(store))
            {
                return WithoutCursor(payload);
            }

            CursorAccountEmails.Remember(payload, store);
            return payload;
        }
    }

    /// <summary>A payload a consumer already holds, as it may still be shown
    /// after the switch changed: switch off, every <c>cursor</c> card dropped
    /// and every other provider's card kept; otherwise (or with no Cursor
    /// card) the same instance. Writes nothing. The quota consumers run their
    /// cached payload through it on every <see cref="QuotaEpoch"/> change
    /// (<see cref="QuotaPoller"/>'s <c>epochChanged</c>), so turning the switch
    /// off removes the Cursor cards at once, not at the next successful fetch
    /// (a failed fetch keeps the cached payload).</summary>
    public static AgentUsagePayload DropCursorWhileOff(AgentUsagePayload payload, SettingsStore store) =>
        IsOn(store) ? payload : WithoutCursor(payload);

    private static AgentUsagePayload WithoutCursor(AgentUsagePayload payload) =>
        payload.Agents.Any(static a => a.ClientId == ClientId)
            ? payload with { Agents = [.. payload.Agents.Where(static a => a.ClientId != ClientId)] }
            : payload;

    /// <summary>The needs-key card's line: the key is read only while Cursor
    /// sync is on (D2), so the line depends on what the sync switch shows.
    /// <paramref name="syncStore"/> is the store the sync preferences live in
    /// (the roaming <c>AppSettings.Store</c>).</summary>
    public static string NeedsKeyLine(SettingsStore syncStore) =>
        CursorSync.ToggleShowsOn(CursorSync.Enabled(syncStore), CursorSync.NoticeAcknowledged(syncStore))
            ? Copy.NeedsKeySyncOn
            : Copy.NeedsKeySyncOff;

    /// <summary>A refused "on" push stores off again and, as every turn to
    /// off does, removes the remembered e-mails (they may be from an earlier
    /// session); a push that succeeds keeps them.</summary>
    private static void PushOrTurnOff(SettingsStore store, bool on, Action<bool> push, Action<string> log)
    {
        if (!Push(push, on, log) && on)
        {
            store.SetBool(Key, false);
            CursorAccountEmails.Clear(store);
        }
    }

    private static bool Push(Action<bool> push, bool on, Action<string> log)
    {
        try
        {
            push(on);
            return true;
        }
        catch (Exception ex)
        {
            log($"cursorQuota push failed: {ex.GetType().Name}");
            return false;
        }
    }

    /// <summary>Approved copy (plan "UI strings", Windows wording). The
    /// English text is the catalog key.</summary>
    public static class Copy
    {
        public const string Toggle = "Cursor quota";
        public const string Caption =
            "Off by default. When on, Syrtis reads your Cursor plan and usage from cursor.com with the Cursor sign-in on this PC, each time quotas refresh.";
        public const string NeedsKeySyncOn =
            "Cursor stores its sign-in encrypted. Allow reading Cursor's encrypted sign-in in Settings › Accounts › Cursor.";
        public const string NeedsKeySyncOff =
            "Cursor stores its sign-in encrypted. To read it, turn on Cursor sync in Settings › Accounts › Cursor and allow reading Cursor's encrypted sign-in.";
        /// <summary>The core's window label for <c>cycle.v1</c>
        /// (<c>weekly.v1</c> is the existing "Weekly").</summary>
        public const string BillingCycle = "Billing cycle";
        /// <summary>A keyed Cursor account with no remembered e-mail, and
        /// every keyed Cursor account on a public surface
        /// (<see cref="AccountLabel"/>).</summary>
        public const string Account = "Cursor account";
        public const string AccountNumbered = "Cursor account {0}";

        public static readonly string[] All =
            [Toggle, Caption, NeedsKeySyncOn, NeedsKeySyncOff, BillingCycle, Account, AccountNumbered];
    }
}

/// <summary>
/// Cursor account key → login e-mail (macOS #602 <c>CursorAccountEmails</c>,
/// decision D3). The key is an opaque installation digest that is never
/// shown; the e-mail is only for labels the user opens
/// (<see cref="AccountLabel.Of(AccountIdentity, AgentUsagePayload?, bool)"/>).
/// Kept in the machine-bound store so the first paint after a relaunch is not
/// "Cursor account"; written only through <see cref="CursorQuotaGate.Publish"/>
/// while the switch is on, and removed when it goes off.
/// </summary>
public static class CursorAccountEmails
{
    public const string Key = "tokenbar.cursor.accountEmails";

    public static IReadOnlyDictionary<string, string> Load(SettingsStore store)
    {
        try
        {
            if (store.GetString(Key) is { } raw
                && JsonSerializer.Deserialize<Dictionary<string, string>>(raw) is { } map)
            {
                return map;
            }
        }
        catch (JsonException)
        {
            // A damaged value reads as empty; the next remembered e-mail
            // replaces it.
        }

        return new Dictionary<string, string>();
    }

    public static string? Email(SettingsStore store, string key) =>
        Load(store).GetValueOrDefault(key);

    /// <summary>Upsert the e-mails of keyed Cursor cards. A missing or blank
    /// e-mail is ignored, so a failed <c>auth/me</c> cannot wipe a known
    /// address. Call only through <see cref="CursorQuotaGate.Publish"/>.</summary>
    internal static void Remember(AgentUsagePayload payload, SettingsStore store)
    {
        var map = new Dictionary<string, string>(Load(store), StringComparer.Ordinal);
        var changed = false;
        foreach (var agent in payload.Agents)
        {
            if (agent.ClientId == CursorQuotaGate.ClientId
                && agent.Account.AccountKey is { } key
                && agent.Identity?.Email?.Trim() is { } email
                && email.Contains('@')
                && (!map.TryGetValue(key, out var known) || known != email))
            {
                map[key] = email;
                changed = true;
            }
        }

        if (changed)
        {
            store.SetString(Key, JsonSerializer.Serialize(map));
        }
    }

    internal static void Clear(SettingsStore store) => store.Remove(Key);
}
