using System.Text.Json;
using TokenBar.Interop;

namespace TokenBar.Core.Tests;

/// <summary>The Factory API key section (macOS SettingsPanel
/// factoryAPIKeySection and SelfTest's ACCOUNTS-PAGE Factory rows). The native
/// calls are stand-ins: no test reads or writes Credential Manager.</summary>
public class FactoryKeyTests
{
    private static readonly string Key = "fk-" + new string('a', 40);

    private string _stored = "absent";
    private bool _refuse;
    private readonly List<string> _calls = [];

    private FactoryKey Make() => new(
        () =>
        {
            _calls.Add("status");
            return _stored;
        },
        key =>
        {
            _calls.Add($"store {key}");
            if (_refuse)
            {
                throw new TbCoreException("credential_write_failed");
            }

            _stored = "present";
        },
        () =>
        {
            _calls.Add("remove");
            if (_refuse)
            {
                throw new TbCoreException("credential_delete_failed");
            }

            _stored = "absent";
        },
        () => _calls.Add("refresh"));

    // The macOS selftest's inputs, plus both length bounds.
    [Fact]
    public void OnlyTheKeyShapeIsAccepted()
    {
        Assert.True(FactoryKey.IsWellFormed(Key));
        Assert.True(FactoryKey.IsWellFormed("  fk-" + string.Concat(Enumerable.Repeat("A1_", 10)) + "\n"));
        Assert.True(FactoryKey.IsWellFormed(new string('a', 20)));
        Assert.True(FactoryKey.IsWellFormed(new string('a', 256)));
        foreach (var bad in new[]
        {
            "", "fk-short", new string('a', 19), new string('a', 257), Key + "\" -w x", Key + " tail",
            Key + "\nX-Other: 1", Key + "\u00e9",
        })
        {
            Assert.False(FactoryKey.IsWellFormed(bad), bad);
        }
    }

    [Theory]
    [InlineData("present", FactoryKey.KeyStatus.Present, null)]
    [InlineData("absent", FactoryKey.KeyStatus.Absent, null)]
    [InlineData("unreadable", FactoryKey.KeyStatus.Unreadable, FactoryKey.Copy.Unreadable)]
    [InlineData("something new", FactoryKey.KeyStatus.Unreadable, FactoryKey.Copy.Unreadable)]
    public async Task TheStatusDecidesTheRowAndTheMessage(string answer, FactoryKey.KeyStatus status, string? message)
    {
        _stored = answer;
        var key = Make();
        await key.Reload();
        Assert.Equal(status, key.Status);
        Assert.Equal(message, key.Message);
    }

    [Fact]
    public async Task ACheckThatThrowsIsUnreadable()
    {
        var key = new FactoryKey(() => throw new TbCoreException("x"), _ => { }, () => { }, () => { });
        await key.Reload();
        Assert.Equal(FactoryKey.KeyStatus.Unreadable, key.Status);
    }

    [Fact]
    public async Task SavingStoresTheTrimmedKeyThenChecksThenRefreshes()
    {
        var key = Make();
        Assert.True(await key.Save($"  {Key}\n"));
        Assert.Equal([$"store {Key}", "status", "refresh"], _calls);
        Assert.Equal(FactoryKey.KeyStatus.Present, key.Status);
        Assert.Null(key.Message);
        Assert.False(key.Busy);

        _calls.Clear();
        Assert.True(await key.Remove());
        Assert.Equal(["remove", "status", "refresh"], _calls);
        Assert.Equal(FactoryKey.KeyStatus.Absent, key.Status);
    }

    [Fact]
    public async Task AMalformedKeyIsNotSentToTheCore()
    {
        Assert.False(await Make().Save("fk-short"));
        Assert.Empty(_calls);
    }

    // A key does not stay in the window, saved or not; refused input does.
    [Theory]
    [InlineData(false)]
    [InlineData(true)]
    public async Task TheFieldIsEmptiedAfterEverySave(bool refuse)
    {
        _refuse = refuse;
        var key = Make();
        var cleared = 0;
        await key.SaveTyped("fk-short", () => cleared++);
        Assert.Equal(0, cleared);
        await key.SaveTyped(Key, () => cleared++);
        Assert.Equal(1, cleared);
        Assert.Contains($"store {Key}", _calls);
        Assert.Equal(refuse ? FactoryKey.Copy.SaveFailed : null, key.Message);
    }

    // The failure sentence is set after the check that follows it, which
    // would otherwise clear it.
    [Fact]
    public async Task AFailureKeepsItsSentence()
    {
        _refuse = true;
        var key = Make();
        Assert.False(await key.Save(Key));
        Assert.Equal(FactoryKey.Copy.SaveFailed, key.Message);
        Assert.Equal(FactoryKey.KeyStatus.Absent, key.Status);

        _stored = "present";
        Assert.False(await key.Remove());
        Assert.Equal(FactoryKey.Copy.RemoveFailed, key.Message);
        Assert.Equal(FactoryKey.KeyStatus.Present, key.Status);
    }

    // The page's first check, still out when a save finishes, must not put the
    // empty field back while the key is stored.
    [Fact]
    public async Task ALateFirstCheckDoesNotOverwriteASave()
    {
        using var release = new ManualResetEventSlim();
        var checks = 0;
        var key = new FactoryKey(
            () =>
            {
                if (Interlocked.Increment(ref checks) == 1)
                {
                    release.Wait();
                    return "absent";
                }

                return "present";
            },
            _ => { }, () => { }, () => { });
        var first = key.Reload();
        // The first check holds its thread before the save's own one starts.
        Assert.True(SpinWait.SpinUntil(() => Volatile.Read(ref checks) == 1, TimeSpan.FromSeconds(10)));
        Assert.True(await key.Save(Key));
        release.Set();
        await first;
        Assert.Equal(FactoryKey.KeyStatus.Present, key.Status);
    }

    [Fact]
    public async Task OneActionRunsAtATime()
    {
        using var release = new ManualResetEventSlim();
        var stores = 0;
        var key = new FactoryKey(
            () => "present",
            _ =>
            {
                Interlocked.Increment(ref stores);
                release.Wait();
            },
            () => { }, () => { });
        var saving = key.Save(Key);
        Assert.True(key.Busy);
        // Started before the release and awaited after it, so a second action
        // that does run fails this test instead of hanging it.
        var second = key.Save(Key);
        var removal = key.Remove();
        release.Set();
        Assert.False(await second);
        Assert.False(await removal);
        Assert.True(await saving);
        Assert.Equal(1, stores);
    }

    // The core refuses the same input on its own, before Credential Manager,
    // with a fixed code. Only refused input is used here.
    [Fact]
    public void TheCoreRefusesAMalformedKeyWithoutEchoingIt()
    {
        var error = Assert.Throws<TbCoreException>(() => FactoryKeyNative.Store("SENTINEL short"));
        Assert.Equal("invalid_key", error.Message);
    }

    // macOS "ACCOUNTS-PAGE Factory details state the Keychain item, logging,
    // destination, timing and scope of the key", for Windows.
    [Fact]
    public void TheDetailsStateWhereTheKeyIsKeptAndSent()
    {
        var info = string.Join('\n', FactoryKey.Copy.InfoRows().Select(r => r.Text));
        foreach (var fact in new[]
        {
            "Windows Credential Manager", "com.nyanako.tokenbar.factory-api-key", "doesn't log", "api.factory.ai",
            "each time the quota refreshes", "app.factory.ai/settings/api-keys", "act as your Factory account",
            "one-way fingerprint",
        })
        {
            Assert.Contains(fact, info);
        }

        Assert.All(FactoryKey.Copy.All, en =>
        {
            Assert.DoesNotMatch(@"\bMac\b", en);
            Assert.DoesNotContain("Keychain", en, StringComparison.OrdinalIgnoreCase);
        });
    }

    // The texts both apps share are compared with the Mac tables by
    // MacTranslationParityTests; this one covers the Windows-only sentences.
    [Theory]
    [InlineData("zh-Hant", "Windows 認證管理員")]
    [InlineData("zh-Hans", "Windows 凭据管理器")]
    public void EveryStringIsTranslated(string tag, string manager)
    {
        var table = JsonSerializer.Deserialize<Dictionary<string, string>>(
            File.ReadAllText(Path.Combine(AppContext.BaseDirectory, $"strings-{tag}.json")))!;
        foreach (var en in FactoryKey.Copy.All)
        {
            Assert.True(table.TryGetValue(en, out var value), en);
            Assert.NotEqual(en, value);
            if (en.Contains("Windows Credential Manager"))
            {
                Assert.Contains(manager, value);
            }
        }
    }
}
