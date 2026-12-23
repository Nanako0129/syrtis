namespace TokenBar.Core;

/// <summary>
/// The three Antigravity routes that are off unless the user confirms them in
/// Settings (macOS #605 <c>AntigravityGate</c>; ctb.h): Tier 1
/// <see cref="LocalIdeRpc"/>, Tier 2 <see cref="RemoteFallback"/> (the v1.5.0
/// switch, same key and stored value) and Tier 3 <see cref="CapturedAccounts"/>.
/// Each core flag starts off in every process, so the stored choices are
/// pushed at launch, before the first quota poll
/// (App.StartAntigravityAccounts, <see cref="ApplyAtLaunch"/>), and on every
/// change.
/// <para>
/// Kept only in the machine-bound Antigravity store (AppSettings.Antigravity),
/// never in the roaming store, and not carried by
/// <see cref="AntigravityLocalSettings"/>'s one-time move: a choice made on
/// one PC must not turn a route on for another.
/// </para>
/// </summary>
public sealed class AntigravityGate
{
    public static readonly AntigravityGate LocalIdeRpc =
        new("tokenbar.antigravity.localIdeRpc", "antigravityLocalIdeRpc");

    public static readonly AntigravityGate RemoteFallback =
        new("tokenbar.antigravity.remoteFallback", "antigravityRemoteFallback");

    public static readonly AntigravityGate CapturedAccounts =
        new("tokenbar.antigravity.capturedAccountsEnabled", "antigravityCapturedAccounts");

    private readonly string _logName;

    private AntigravityGate(string key, string logName)
    {
        Key = key;
        _logName = logName;
    }

    public string Key { get; }

    /// <summary>The stored choice; off when absent or not a bool. A plain
    /// read (not the <c>Persists &amp;&amp;</c> form automatic capture uses):
    /// the running core already holds whatever this returned when it was
    /// pushed, and an in-memory store still answers what this session set.</summary>
    public bool IsOn(SettingsStore store) => store.GetBool(Key, false);

    /// <summary>The launch push: the stored choice, read by
    /// <see cref="IsOn"/>. A push that throws is logged by type only and
    /// leaves the core at its default, off.</summary>
    public void Apply(SettingsStore store, Action<bool> push, Action<string> log) =>
        Push(push, IsOn(store), log);

    /// <summary>All three launch pushes, in the macOS order.</summary>
    public static void ApplyAtLaunch(
        SettingsStore store,
        Action<bool> localIdeRpc,
        Action<bool> remoteFallback,
        Action<bool> capturedAccounts,
        Action<string> log)
    {
        LocalIdeRpc.Apply(store, localIdeRpc, log);
        RemoteFallback.Apply(store, remoteFallback, log);
        CapturedAccounts.Apply(store, capturedAccounts, log);
    }

    /// <summary>A change from Settings, made only after the user confirmed
    /// turning it on. Off reaches the core before the store, on reaches it
    /// after, so neither order leaves the core on while the store says off.
    /// Then the quota cards refresh, as after an account change.</summary>
    public void Set(SettingsStore store, bool on, Action<bool> push, Action<string> log)
    {
        if (on)
        {
            store.SetBool(Key, true);
            Push(push, IsOn(store), log);
        }
        else
        {
            Push(push, false, log);
            store.SetBool(Key, false);
        }

        AntigravityAccounts.RaiseChanged();
    }

    private void Push(Action<bool> push, bool on, Action<string> log)
    {
        try
        {
            push(on);
        }
        catch (Exception ex)
        {
            log($"{_logName} push failed: {ex.GetType().Name}");
        }
    }
}
