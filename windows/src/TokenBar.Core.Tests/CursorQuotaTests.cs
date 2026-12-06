using System.Text.Json;
using System.Text.RegularExpressions;
using TokenBar.Core;
using TokenBar.Interop;
using Xunit;

namespace TokenBar.Core.Tests;

/// <summary>
/// Plan <c>port/plan.md</c> slice A2 (macOS #602): the Cursor quota switch,
/// its publication guard, the remembered account e-mails, the account labels
/// and the card layer. R3, R4 and R5 are the security review's acceptance
/// criteria. Every store is under a fresh temp folder; no test turns the
/// native switch on (a parallel provider poll would then read the real
/// Cursor login).
/// </summary>
public class CursorQuotaTests
{
    public CursorQuotaTests() => Localization.Load("en", AppContext.BaseDirectory);

    // Installation digests, as the core publishes them (R8): never shown.
    private const string KeyA = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    private const string KeyB = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    private const string EmailA = "a@example.com";

    private static readonly string[] UserRun = ["Syrtis.exe"];
    private static readonly Action<string> NoLog = _ => { };

    private static SettingsStore TempStore() =>
        new(Path.Combine(Path.GetTempPath(), "tokenbar-tests", Guid.NewGuid().ToString("N"), "antigravity.json"));

    private static SettingsStore StoredOn()
    {
        var store = TempStore();
        store.SetBool(CursorQuotaGate.Key, true);
        return store;
    }

    private static AgentUsageSnapshot Cursor(string? key, string? email = EmailA, string source = "oauth") =>
        new("cursor", source, "2026-12-06T00:00:00Z",
            [new UsageWindow("Weekly", 20, 80, CardId: "weekly.v1")],
            Identity: new AgentIdentity(email, "Pro"), AccountKey: key);

    private static AgentUsageSnapshot Claude() =>
        new("claude", "oauth", "2026-12-06T00:00:00Z",
            [new UsageWindow("Session", 20, 80, CardId: "session.v1")]);

    private static AgentUsagePayload Payload(params AgentUsageSnapshot[] agents) => new("now", agents);

    // ---- Switch (item 2, R3, R4) ------------------------------------------

    // Default off: nothing stored reads off and the launch pushes off.
    [Fact]
    public void TheSwitchIsOffByDefaultAndTheLaunchPushesOff()
    {
        var store = TempStore();
        var pushed = new List<bool>();

        CursorQuotaGate.ApplyAtLaunch(store, UserRun, pushed.Add, NoLog);

        Assert.False(CursorQuotaGate.IsOn(store));
        Assert.Equal([false], pushed);
        // Control: stored on in a user run is pushed on.
        pushed.Clear();
        CursorQuotaGate.ApplyAtLaunch(StoredOn(), UserRun, pushed.Add, NoLog);
        Assert.Equal([true], pushed);
    }

    // R3: in a non-user run (startup probe, icon dump, harnesses) the core is
    // told off even with the stored choice on, at launch and on a change.
    [Fact]
    public void ANonUserRunPushesOffEvenWhenStoredOn()
    {
        foreach (var flag in DiscordPresence.TestArguments)
        {
            string[] args = ["Syrtis.exe", flag];
            var pushed = new List<bool>();
            CursorQuotaGate.ApplyAtLaunch(StoredOn(), args, pushed.Add, NoLog);
            CursorQuotaGate.Set(TempStore(), true, args, pushed.Add, NoLog);
            Assert.Equal([false, false], pushed);
            Assert.False(CursorQuotaGate.CoreEnabled(StoredOn(), args));
        }

        Assert.True(CursorQuotaGate.CoreEnabled(StoredOn(), UserRun));
    }

    // R3 second half: off reaches the core while the store still says on, and
    // the store then says off.
    [Fact]
    public void TurningOffPushesBeforeTheStoreIsWritten()
    {
        var store = StoredOn();
        var storedAtPush = new List<bool>();

        var after = CursorQuotaGate.Set(store, false, UserRun, on =>
        {
            Assert.False(on);
            storedAtPush.Add(CursorQuotaGate.IsOn(store));
        }, NoLog);

        Assert.Equal([true], storedAtPush);
        Assert.False(after);
        Assert.False(store.GetBool(CursorQuotaGate.Key, true));
    }

    // On is stored, then pushed; a refused push stores off again, so the
    // switch never reads on while the core is off.
    [Fact]
    public void TurningOnStoresFirstAndARefusedPushLeavesItOff()
    {
        var store = TempStore();
        var storedAtPush = new List<bool>();
        Assert.True(CursorQuotaGate.Set(store, true, UserRun, on =>
        {
            Assert.True(on);
            storedAtPush.Add(CursorQuotaGate.IsOn(store));
        }, NoLog));
        Assert.Equal([true], storedAtPush);

        var refused = TempStore();
        var logged = new List<string>();
        Assert.False(CursorQuotaGate.Set(
            refused, true, UserRun, _ => throw new TbCoreException("cursor_quota_invalid"), logged.Add));
        Assert.False(CursorQuotaGate.IsOn(refused));
        Assert.Equal(["cursorQuota push failed: TbCoreException"], logged);
    }

    // R4: the roaming settings never carry the switch or the e-mails to this
    // PC's store (the one-time Antigravity move copies a fixed list; the move
    // running is the control).
    [Fact]
    public void TheSwitchAndTheEmailsAreNeverMovedFromRoaming()
    {
        var dir = Path.Combine(Path.GetTempPath(), "tokenbar-tests", Guid.NewGuid().ToString("N"));
        var roaming = new SettingsStore(Path.Combine(dir, "roaming", "settings.json"));
        roaming.SetBool(CursorQuotaGate.Key, true);
        roaming.SetString(CursorAccountEmails.Key, JsonSerializer.Serialize(
            new Dictionary<string, string> { [KeyA] = EmailA }));

        var local = AntigravityLocalSettings.Open(
            Path.Combine(dir, "local", "antigravity.json"), roaming,
            _ => AntigravityLocalSettings.Absent, NoLog);

        Assert.True(local.GetBool(AntigravityLocalSettings.MigratedKey, false), "the move ran");
        Assert.Null(local.GetNullableBool(CursorQuotaGate.Key));
        Assert.False(CursorQuotaGate.IsOn(local));
        Assert.Empty(CursorAccountEmails.Load(local));
    }

    // ---- Publication guard and e-mails (items 3, 4, R5) --------------------

    // R5: off, the payload consumers see has no Cursor card and nothing is
    // remembered. On (the control) the card stays and its e-mail is kept.
    [Fact]
    public void ThePublicationGuardDropsCursorCardsAndRemembersNothingWhileOff()
    {
        var payload = Payload(Claude(), Cursor(KeyA), Cursor(KeyB, "b@example.com"));

        var off = TempStore();
        var published = CursorQuotaGate.Publish(payload, off);
        Assert.Equal(["claude"], published.Agents.Select(a => a.ClientId));
        Assert.Null(off.GetString(CursorAccountEmails.Key));

        var on = StoredOn();
        published = CursorQuotaGate.Publish(payload, on);
        Assert.Equal(["claude", "cursor", "cursor"], published.Agents.Select(a => a.ClientId));
        Assert.Equal(EmailA, CursorAccountEmails.Email(on, KeyA));
        Assert.Equal("b@example.com", CursorAccountEmails.Email(on, KeyB));
    }

    // A poll that comes back without an e-mail (auth/me failed) does not wipe
    // a known one; a primary card (no key) is not remembered.
    [Fact]
    public void AMissingEmailKeepsTheKnownOneAndAPrimaryIsNotRemembered()
    {
        var store = StoredOn();
        CursorQuotaGate.Publish(Payload(Cursor(KeyA)), store);
        CursorQuotaGate.Publish(Payload(Cursor(KeyA, email: null), Cursor(null, "p@example.com")), store);

        var map = CursorAccountEmails.Load(store);
        Assert.Single(map);
        Assert.Equal(EmailA, map[KeyA]);
    }

    // D3: turning off clears the e-mails, and a poll that finishes after the
    // switch went off neither publishes Cursor cards nor writes them back.
    [Fact]
    public void TurningOffClearsTheEmailsAndALatePollDoesNotWriteThemBack()
    {
        var store = StoredOn();
        var late = Payload(Cursor(KeyA));
        CursorQuotaGate.Publish(late, store);
        Assert.Equal(EmailA, CursorAccountEmails.Email(store, KeyA));

        CursorQuotaGate.Set(store, false, UserRun, _ => { }, NoLog);
        Assert.Null(CursorAccountEmails.Email(store, KeyA));

        Assert.Empty(CursorQuotaGate.Publish(late, store).Agents);
        Assert.Null(store.GetString(CursorAccountEmails.Key));
    }

    // macOS CursorQuota.apply: a launch with the switch off removes e-mails
    // left from before; with it on they stay.
    [Fact]
    public void ALaunchWithTheSwitchOffClearsRememberedEmails()
    {
        var on = StoredOn();
        CursorQuotaGate.Publish(Payload(Cursor(KeyA)), on);
        CursorQuotaGate.ApplyAtLaunch(on, UserRun, _ => { }, NoLog);
        Assert.Equal(EmailA, CursorAccountEmails.Email(on, KeyA));

        on.SetBool(CursorQuotaGate.Key, false);
        CursorQuotaGate.ApplyAtLaunch(on, UserRun, _ => { }, NoLog);
        Assert.Null(CursorAccountEmails.Email(on, KeyA));
    }

    // A launch with the switch stored on whose push fails stores off again,
    // and an off switch keeps no e-mail: the ones remembered in an earlier
    // session are removed. The control above (a push that succeeds) keeps
    // them. Mutation: drop the CursorAccountEmails.Clear in PushOrTurnOff.
    [Fact]
    public void ARefusedLaunchPushTurnsOffAndRemovesRememberedEmails()
    {
        var store = StoredOn();
        CursorQuotaGate.Publish(Payload(Cursor(KeyA)), store);
        Assert.Equal(EmailA, CursorAccountEmails.Email(store, KeyA));

        CursorQuotaGate.ApplyAtLaunch(
            store, UserRun, _ => throw new TbCoreException("cursor_quota_invalid"), NoLog);

        Assert.False(CursorQuotaGate.IsOn(store));
        Assert.Null(store.GetString(CursorAccountEmails.Key));
    }

    // The filter each quota consumer runs its cached payload through on
    // an epoch change: off, the Cursor cards go and the other providers'
    // cards stay (the same instances); on, or with no Cursor card, the cached
    // payload is returned as is. Nothing is written either way.
    // Mutation: return the payload unchanged while off.
    [Fact]
    public void DropCursorWhileOffRemovesOnlyCursorCardsAndWritesNothing()
    {
        var claude = Claude();
        var cached = Payload(claude, Cursor(KeyA), Cursor(KeyB, "b@example.com"));

        var off = TempStore();
        var shown = CursorQuotaGate.DropCursorWhileOff(cached, off);
        Assert.Equal(["claude"], shown.Agents.Select(a => a.ClientId));
        Assert.Same(claude, shown.Agents[0]);
        Assert.Null(off.GetString(CursorAccountEmails.Key));

        var on = StoredOn();
        Assert.Same(cached, CursorQuotaGate.DropCursorWhileOff(cached, on));
        Assert.Null(on.GetString(CursorAccountEmails.Key));
        var noCursor = Payload(claude);
        Assert.Same(noCursor, CursorQuotaGate.DropCursorWhileOff(noCursor, off));
    }

    // Through QuotaPoller, as TrayFeed and DashboardModel wire it: turning
    // the switch off posts the consumer's re-filter at once, so a held
    // payload loses its Cursor cards although the refetch fails (a failed
    // fetch, null, keeps what is held). Control: before the change the held
    // payload still has them. Mutation: QuotaPoller not posting epochChanged.
    [Fact]
    public void TurningOffHidesHeldCursorCardsEvenWhenTheRefetchFails()
    {
        var store = StoredOn();
        var held = CursorQuotaGate.Publish(Payload(Claude(), Cursor(KeyA)), store);
        var posted = new List<Action>();
        using var poller = new QuotaPoller(
            () => Task.FromResult<AgentUsagePayload?>(null),
            action => { lock (posted) { posted.Add(action); } },
            payload => { if (payload is not null) { held = payload; } },
            epochChanged: () => held = CursorQuotaGate.DropCursorWhileOff(held, store));
        Assert.Equal(["claude", "cursor"], held.Agents.Select(a => a.ClientId));

        CursorQuotaGate.Set(store, false, UserRun, _ => { }, NoLog);

        // The re-filter is posted synchronously by the signal; the failed
        // refetch's apply may land too (it keeps the held payload).
        Action[] batch;
        lock (posted)
        {
            Assert.NotEmpty(posted);
            batch = [.. posted];
        }

        foreach (var action in batch)
        {
            action();
        }

        Assert.Equal(["claude"], held.Agents.Select(a => a.ClientId));
    }

    // ---- Account labels (item 6) -------------------------------------------

    private static T WithCursorEmails<T>(SettingsStore store, Func<T> body)
    {
        var previous = AccountLabel.CursorEmail;
        AccountLabel.CursorEmail = key => CursorAccountEmails.Email(store, key);
        try
        {
            return body();
        }
        finally
        {
            AccountLabel.CursorEmail = previous;
        }
    }

    private static readonly Regex Hex64 = new("[0-9a-f]{64}");

    [Fact]
    public void AKeyedCursorAccountIsLabelledWithItsRememberedEmail()
    {
        var store = StoredOn();
        var payload = CursorQuotaGate.Publish(Payload(Cursor(KeyA), Cursor(KeyB, email: null)), store);

        var (a, b) = WithCursorEmails(store, () => (
            AccountLabel.Of(AccountIdentity.Of("cursor", KeyA), payload),
            AccountLabel.Of(AccountIdentity.Of("cursor", KeyB), payload)));

        Assert.Equal($"Cursor · {EmailA}", a);
        // No e-mail yet: a generic label, never the digest.
        Assert.Equal("Cursor account 2", b);
        Assert.DoesNotMatch(Hex64, b);
    }

    [Fact]
    public void DetailNeverReturnsTheCursorKey()
    {
        var store = StoredOn();
        CursorQuotaGate.Publish(Payload(Cursor(KeyA)), store);

        var detail = WithCursorEmails(store, () => AccountLabel.Detail(AccountIdentity.Of("cursor", KeyA)));

        Assert.Null(detail);
        // Control: a config-dir account's tooltip is still its path.
        Assert.Equal(@"C:\work\.claude", AccountLabel.Detail(AccountIdentity.Of("claude", @"C:\work\.claude")));
    }

    // The tray tooltip is readable by a passer-by: never an e-mail, never the
    // digest, even with the e-mail remembered.
    [Fact]
    public void OfPublicCarriesNoEmailAndNoKey()
    {
        var store = StoredOn();
        var payload = CursorQuotaGate.Publish(Payload(Cursor(KeyA), Cursor(KeyB)), store);

        var labels = WithCursorEmails(store, () => new[]
        {
            AccountLabel.OfPublic(AccountIdentity.Of("cursor", KeyA), payload),
            AccountLabel.OfPublic(AccountIdentity.Of("cursor", KeyB), payload),
            AccountLabel.OfPublic(AccountIdentity.Of("cursor", KeyA)),
        });

        Assert.Equal(["Cursor account 1", "Cursor account 2", "Cursor account"], labels);
        Assert.All(labels, label =>
        {
            Assert.DoesNotContain('@', label);
            Assert.DoesNotMatch(Hex64, label);
        });
    }

    // ---- Card layer (item 5) -----------------------------------------------

    private static readonly IReadOnlySet<string> None = new HashSet<string>();

    private static IReadOnlyList<string> Rows(IReadOnlyList<AgentUsageSnapshot> all, string[] requested, bool multiClient) =>
        [.. LimitsPlaceholders.Rows(all, all, requested, multiClient, None, None)
            .Select(r => r.Snapshot is null ? $"{r.ClientId}?"
                : r.IsPrimary ? r.ClientId : $"{r.ClientId}#{r.Snapshot.Account.AccountKey}")];

    // Two Cursor logins: every card keyed, no primary. Its own tab and the
    // Overview list both accounts, and no main (primary or placeholder) card
    // is drawn above them (macOS rowClientIds / expandedWithExtraAccounts).
    [Fact]
    public void AKeyedOnlyCursorClientIsShownWithoutAMainCard()
    {
        AgentUsageSnapshot[] agents = [Cursor(KeyA), Cursor(KeyB)];
        string[] expected = [$"cursor#{KeyA}", $"cursor#{KeyB}"];

        Assert.Equal(expected, Rows(agents, ["cursor"], multiClient: false));
        Assert.Equal(expected, Rows(agents, ["cursor"], multiClient: true));
        Assert.False(LimitsCardFilter.HidesClientCard(agents, ["cursor"], None, attempted: true));
        // One login: the primary card, which is the main card.
        Assert.Equal(["cursor"], Rows([Cursor(null)], ["cursor"], multiClient: false));
        // Control: another client's keyed-only card keeps today's rule.
        Assert.Empty(Rows([Who("copilot", KeyA)], ["copilot"], multiClient: false));
    }

    private static AgentUsageSnapshot Who(string clientId, string key) =>
        new(clientId, "oauth", "2026-12-06T00:00:00Z", [], AccountKey: key);

    // A sealed sign-in the quota path may not open: a prompt, not an error.
    [Fact]
    public void ANeedsKeyCardIsASetUpPrompt()
    {
        var card = Cursor(KeyA, source: CursorQuotaGate.NeedsKeySource) with
        {
            Windows = [],
            Error = "Cursor sign-in is encrypted and no key is held.",
        };

        Assert.True(card.IsSetupPlaceholder);
        Assert.Equal(new LimitsBadge("Set up", LimitsTone.Secondary), AgentLimitsText.StatusBadge(card, isLive: false));
    }

    // The line names the step still missing: only Allow while Cursor sync is
    // on, turning sync on too while it is off (or its notice is unanswered,
    // so it does not run).
    [Fact]
    public void TheNeedsKeySentenceFollowsTheSyncSwitch()
    {
        var syncOn = TempStore();
        syncOn.SetBool(CursorSync.EnabledKey, true);
        syncOn.SetBool(CursorSync.NoticeKey, true);
        Assert.Equal(CursorQuotaGate.Copy.NeedsKeySyncOn, CursorQuotaGate.NeedsKeyLine(syncOn));

        var unanswered = TempStore();
        Assert.Equal(CursorQuotaGate.Copy.NeedsKeySyncOff, CursorQuotaGate.NeedsKeyLine(unanswered));

        var syncOff = TempStore();
        syncOff.SetBool(CursorSync.EnabledKey, false);
        syncOff.SetBool(CursorSync.NoticeKey, true);
        Assert.Equal(CursorQuotaGate.Copy.NeedsKeySyncOff, CursorQuotaGate.NeedsKeyLine(syncOff));
    }

    // ---- Interop (item 1) --------------------------------------------------

    // The real export through the P/Invoke, off only: the payload is one the
    // core accepts (a wrong field would be cursor_quota_invalid).
    [Fact]
    public void TheNativeSetterAcceptsOff() => TbCore.SetCursorQuota(false);

    // ---- Strings (item 8) --------------------------------------------------

    // Plan "UI strings", user-approved 2026-12-06. zh-Hans of the two
    // needs-key sentences and the account labels were not in that list.
    private static readonly Dictionary<string, (string Hant, string? Hans)> Approved = new()
    {
        [CursorQuotaGate.Copy.Toggle] = ("Cursor 額度", "Cursor 额度"),
        [CursorQuotaGate.Copy.Caption] = (
            "預設關閉。開啟後，每次更新額度時，Syrtis 會用這台電腦上的 Cursor 登入資訊向 cursor.com 讀取方案與用量。",
            "默认关闭。开启后，每次刷新额度时，Syrtis 会使用这台电脑上的 Cursor 登录信息从 cursor.com 读取套餐和用量。"),
        [CursorQuotaGate.Copy.NeedsKeySyncOn] = (
            "Cursor 以加密方式儲存登入資訊。請到 設定 › 帳號 › Cursor 允許讀取 Cursor 的加密登入。", null),
        [CursorQuotaGate.Copy.NeedsKeySyncOff] = (
            "Cursor 以加密方式儲存登入資訊。要讀取它，請到 設定 › 帳號 › Cursor 開啟 Cursor 同步並允許讀取 Cursor 的加密登入。", null),
        [CursorQuotaGate.Copy.BillingCycle] = ("計費週期", "计费周期"),
    };

    private static Dictionary<string, string> Catalog(string tag) =>
        JsonSerializer.Deserialize<Dictionary<string, string>>(
            File.ReadAllText(Path.Combine(AppContext.BaseDirectory, $"strings-{tag}.json")))!;

    [Fact]
    public void EveryNewStringIsInBothTablesAndTheApprovedOnesVerbatim()
    {
        var hant = Catalog("zh-Hant");
        var hans = Catalog("zh-Hans");
        foreach (var en in CursorQuotaGate.Copy.All.Append("Weekly").Append("Set up"))
        {
            foreach (var table in new[] { hant, hans })
            {
                Assert.True(table.TryGetValue(en, out var value), en);
                Assert.False(string.IsNullOrWhiteSpace(value), en);
                Assert.NotEqual(en, value);
                Assert.Equal(en.Contains("{0}"), value.Contains("{0}"));
            }
        }

        foreach (var (en, (zhHant, zhHans)) in Approved)
        {
            Assert.Equal(zhHant, hant[en]);
            if (zhHans is not null)
            {
                Assert.Equal(zhHans, hans[en]);
            }
        }

        // Windows wording: no Mac, no Keychain.
        Assert.All(CursorQuotaGate.Copy.All, en =>
        {
            Assert.DoesNotMatch(@"\bMac\b", en);
            Assert.DoesNotContain("Keychain", en, StringComparison.OrdinalIgnoreCase);
        });
    }
}
