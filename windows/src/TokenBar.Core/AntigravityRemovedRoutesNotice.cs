namespace TokenBar.Core;

/// <summary>
/// The one-time notice inside the Antigravity quota card for a PC that had the
/// local IDE route or the OAuth direct route on. Both routes and their
/// switches are gone; the stored keys are read only here, and the button
/// removes them. Nothing writes them.
/// </summary>
public static class AntigravityRemovedRoutesNotice
{
    public const string LocalIdeKey = "tokenbar.antigravity.localIdeRpc";

    public const string OAuthDirectKey = "tokenbar.antigravity.remoteFallback";

    public const string Text =
        "Syrtis now reads this card with agy only. “Read from running Antigravity IDE” and “Use OAuth direct internal API” were removed. If you see no quota here, install agy and sign in to it.";

    public const string Dismiss = "Got it";

    public static bool Shown(bool localIde, bool oauthDirect) => localIde || oauthDirect;

    /// <summary><paramref name="store"/> is the machine-bound Antigravity
    /// store (AppSettings.Antigravity), where the switches were kept.</summary>
    public static bool Shown(SettingsStore store) =>
        Shown(store.GetBool(LocalIdeKey, false), store.GetBool(OAuthDirectKey, false));

    public static void Remove(SettingsStore store)
    {
        store.Remove(LocalIdeKey);
        store.Remove(OAuthDirectKey);
    }
}
