namespace TokenBar.Core;

/// <summary>
/// Whether the primary Antigravity card may use Google sign-in or agy while
/// the IDE is not running (macOS #596 <c>AntigravityRemoteFallback</c>, ctb.h
/// <c>tb_set_antigravity_remote_fallback</c>). Off unless the user confirms it
/// in Settings. The core flag starts off in every process, so the stored
/// choice is pushed at launch, before the first quota poll
/// (App.StartAntigravityAccounts), and on every change.
/// <para>
/// Kept only in the machine-bound Antigravity store (AppSettings.Antigravity),
/// never in the roaming store, and not carried by
/// <see cref="AntigravityLocalSettings"/>'s one-time move: a choice made on
/// one PC must not turn the routes on for another.
/// </para>
/// </summary>
public static class AntigravityRemoteFallback
{
    public const string Key = "tokenbar.antigravity.remoteFallback";

    /// <summary>The stored choice; off when absent or not a bool. A plain
    /// read (not the <c>Persists &amp;&amp;</c> form automatic capture uses):
    /// the running core already holds whatever this returned when it was
    /// pushed, and an in-memory store still answers what this session set.</summary>
    public static bool IsOn(SettingsStore store) => store.GetBool(Key, false);

    /// <summary>The launch push: the stored choice, read by
    /// <see cref="IsOn"/>. A push that throws is logged by type only and
    /// leaves the core at its default, off.</summary>
    public static void Apply(SettingsStore store, Action<bool> push, Action<string> log) =>
        Push(push, IsOn(store), log);

    /// <summary>A change from Settings, made only after the user confirmed
    /// turning it on. Off reaches the core before the store, on reaches it
    /// after, so neither order leaves the core on while the store says off.
    /// Then the quota cards refresh, as after an account change.</summary>
    public static void Set(SettingsStore store, bool on, Action<bool> push, Action<string> log)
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

    private static void Push(Action<bool> push, bool on, Action<string> log)
    {
        try
        {
            push(on);
        }
        catch (Exception ex)
        {
            log($"antigravityRemoteFallback push failed: {ex.GetType().Name}");
        }
    }
}
