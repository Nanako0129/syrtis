using TokenBar.Core;

namespace TokenBar.App;

/// <summary>
/// The Settings copy for captured Antigravity accounts (macOS SettingsPanel
/// antigravityAccountsSection, 945dbcc2, with Windows Credential Manager in
/// place of the login keychain). Each claim is checked against
/// <c>agent_antigravity.rs</c>'s captured-account section (what is read, where
/// the copy is kept, where it is sent, what Remove does); change them
/// together. Kept out of SettingsWindow so the error map and the translations
/// can be asserted.
/// </summary>
internal static class AntigravityAccountsCopy
{
    /// <summary>The section header on the Accounts page: a product name, so it
    /// is not translated.</summary>
    internal const string Header = "Antigravity";

    /// <summary>The one line kept under the header; everything else is behind
    /// the info button (<see cref="Info"/>). macOS #605 wording without the
    /// ACP part.</summary>
    // The macOS #605 wording mentioned ACP; this app does not use agy acp (every ACP session leaves a conversation database in agy's data folder).
    internal const string Summary = "Uses agy CLI (-p) by default; risky routes are off by default.";

    /// <summary>The first line of the section body: what the default route
    /// (Tier 0, always on) does. macOS #605 wording with Windows' Credential
    /// Manager, without the ACP part, and with no interval: with the flyout closed
    /// only <c>TrayFeed</c>'s 300 s tick polls.</summary>
    // The macOS #605 wording mentioned ACP; this app does not use agy acp (every ACP session leaves a conversation database in agy's data folder).
    internal const string CompliantNote =
        "Default: Syrtis checks agy's Credential Manager entry and queries quota via agy -p /usage, without opening the Antigravity IDE.";

    internal const string Capture = "Capture current agy login";

    internal const string Capturing = "Capturing…";

    internal const string Remove = "Remove";

    /// <summary>The Remove button's accessible name: which account it removes.</summary>
    internal const string RemoveNamed = "Remove {0}";

    internal const string Toggle = "Capture accounts agy signs into automatically";

    internal const string Paused =
        "Automatic capture is paused because Credential Manager didn't answer. Press Capture to resume.";

    /// <summary>Shown only while automatic capture is off (macOS 2da830c9).
    /// "usually within an hour": measured on the Windows test machine
    /// (2026-10-04, 13 samples over 2 h): agy rewrote gemini:antigravity's
    /// LastWritten every hour at the same minute (18:43:47, 19:43:47,
    /// 20:43:47 UTC), plus one extra write about two minutes before each
    /// (19:41:25, 20:41:05). Text: shared Mac/Windows spec §6 (approved
    /// 2026-10-08) — plan E reads the primary through the captured sign-in
    /// only while automatic capture keeps the binding fresh. macOS #605
    /// wording: the substitution needs <see cref="RemoteToggle"/> and
    /// <see cref="CapturedGateToggle"/> on, and is used only when agy cannot
    /// answer.</summary>
    internal const string MergeOnlyUntilRefresh =
        "Turn this on to keep reading agy's current account through its captured sign-in. While both “Use OAuth direct internal API (Cloud Code)” and “Multi-account capture & polling (Account Pooling)” are on, that account appears in place of the main card as an OAUTH card only when agy cannot answer; otherwise the main card shows agy's result. With this off, a Capture lasts only until agy next refreshes its sign-in (usually within an hour).";

    // macOS #605: the three switches for the routes that are off by default.
    // Each caption is also its confirmation's message; the buttons reuse
    // ConfirmCancel / ConfirmOk. Windows wording: "agy's keychain login" ->
    // "agy's login in Credential Manager"; nothing else reworded.

    // Tier 1.
    internal const string LocalIdeToggle = "Read from running Antigravity IDE (internal local RPC)";

    internal const string LocalIdeCaption =
        "Off by default. When on, Syrtis asks the running Antigravity IDE before agy; when the IDE answers, the card shows the account, plan and pace. It reads the running Antigravity language server's CSRF token from process arguments and calls its local internal RPC (not headless -p). With Antigravity 2.38 the language server no longer receives that token as an argument, so there Syrtis falls back to agy.";

    internal const string LocalIdeConfirmTitle = "Enable local IDE internal RPC?";

    // Tier 2: the v1.5.0 switch, renamed (same stored value).
    internal const string RemoteToggle = "Use OAuth direct internal API (Cloud Code)";

    internal const string RemoteCaption =
        "Off by default. Reads and writes back Antigravity's oauth_creds.json, scans local binaries for OAuth client secrets, sends the refresh token to Google, spoofs the Antigravity User-Agent, and calls Google's internal v1internal endpoints directly. Google's Antigravity terms say that using third-party software to access the service can lead to account suspension.";

    internal const string RemoteConfirmTitle = "Enable OAuth internal API?";

    // Tier 3.
    internal const string CapturedGateToggle = "Multi-account capture & polling (Account Pooling)";

    internal const string CapturedGateCaption =
        "Off by default. Turning this on enables Capture, automatic capture, and polling of saved accounts via Google OAuth and Cloud Code internal APIs (using OAuth client secrets scanned from local binaries); agy's login in Credential Manager is only copied when you press Capture or while automatic capture is on (the default agy route also reads that entry before each agy run, to see that agy is signed in). Google's Antigravity terms say that using third-party software to access the service can lead to account suspension.";

    internal const string CapturedGateConfirmTitle = "Enable multi-account capture and polling?";

    /// <summary>Added to the Tier 3 confirmation while automatic capture is
    /// stored on (only reachable in the upgrade state:
    /// <see cref="AntigravityAutoCapture.SetCapturedAccounts"/>).</summary>
    internal const string CapturedGateAutoCaptureResume =
        "Automatic capture was previously enabled and will resume immediately when you turn this on.";

    /// <summary>Under the account rows while Tier 3 is off.</summary>
    internal const string CapturedAccountsPaused = "Multi-account polling is paused while this switch is off.";

    /// <summary>Every tier string (macOS <c>AccountsCopy.antigravityRemote</c>).</summary>
    internal static readonly string[] Tiers =
    [
        CompliantNote,
        LocalIdeToggle, LocalIdeCaption, LocalIdeConfirmTitle,
        RemoteToggle, RemoteCaption, RemoteConfirmTitle,
        CapturedGateToggle, CapturedGateCaption, CapturedGateConfirmTitle,
        CapturedGateAutoCaptureResume, CapturedAccountsPaused,
    ];

    internal const string WhenOn =
        "When on, Syrtis copies the sign-in of each account agy signs into to Windows Credential Manager: once when you turn this on, then each time agy rewrites its saved sign-in (including its routine refresh). Turning it off keeps the copies. An account you remove while this is on stays removed until you sign agy in to it and press Capture.";

    internal const string HowTo =
        "To add another Google account:\n1. Sign agy in to that account.\n2. Press Capture current agy login.\n3. Sign agy back in to your main account.";

    internal const string Reads =
        "Capture reads agy's saved Google sign-in once when you press the button, and, while automatic capture is on, again each time agy rewrites its saved sign-in. Windows does not ask before Syrtis reads it. The copy is kept in Windows Credential Manager for your user on this PC. Syrtis uses it only with Google's token service and Cloud Code quota service, and its requests identify as Antigravity.";

    internal const string RemoveMeans =
        "Remove deletes only the copy on this PC. Google still accepts it until you revoke access in Google Account → third-party access, which also signs Antigravity out of that account.";

    internal const string TwiceFromIde =
        "If Antigravity's own sign-in (not agy) supplies the main card, the same account can appear twice.";

    /// <summary>The explanations behind the info button that do not depend on
    /// the automatic-capture toggle, in reading order.</summary>
    internal static readonly string[] Info = [HowTo, Reads, RemoveMeans, TwiceFromIde];

    /// <summary>The info flyout's rows. The toggle's group comes last, under the
    /// toggle's own label (<see cref="Toggle"/>) as a heading, so nothing after
    /// the heading reads as being about anything else: <see cref="WhenOn"/>,
    /// then <see cref="MergeOnlyUntilRefresh"/> only while automatic capture is
    /// off (as on macOS). <paramref name="captureEnabled"/> is the controller's
    /// <c>IsEnabled</c>; null (no controller) counts as on, and the section body
    /// is empty then anyway.</summary>
    internal static IEnumerable<(string Text, bool Heading)> InfoRows(bool? captureEnabled)
    {
        foreach (var text in Info)
        {
            yield return (text, false);
        }

        yield return (Toggle, true);
        yield return (WhenOn, false);
        if (captureEnabled == false)
        {
            yield return (MergeOnlyUntilRefresh, false);
        }
    }

    internal const string ConfirmTitle = "Turn on automatic capture?";

    internal const string ConfirmBody =
        "Syrtis captures agy's current account now, and each time agy rewrites its saved sign-in it copies that account to Windows Credential Manager without asking again. Accounts you remove while this is on stay removed until you sign agy in to them and press Capture. Google's Antigravity terms say that using third-party software to access the service can lead to account suspension.";

    internal const string ConfirmOk = "Turn on";

    internal const string ConfirmCancel = "Cancel";

    internal const string Generic = "Something went wrong. Try again.";

    /// <summary>A short sentence for a capture or remove failure. The core's
    /// error is a fixed code naming no account; it is mapped here and never
    /// shown raw (macOS <c>AntigravityAccounts.message(for:)</c>).</summary>
    internal static string Message(string? code) => code switch
    {
        "agy_not_signed_in" => "Couldn't read agy's login. Check that agy is signed in.",
        "agy_login_unreadable" => "agy's saved login is in a format Syrtis doesn't recognize.",
        "agy_login_missing_identity" =>
            "agy's saved login doesn't say which Google account it is. Sign agy in again, then try again.",
        "oauth_client_not_found" => "Couldn't match this login to the installed Antigravity or agy.",
        "oauth_client_rejected" or "refresh_rejected" =>
            "Google didn't accept this login. Sign agy in again, then try again.",
        "refresh_unreachable" => "Google couldn't be reached right now. Try again later.",
        "account_mismatch" => "Google answered for a different account. Nothing was saved.",
        "invalid_credential_format" => "The login had an unexpected format. Nothing was saved.",
        "keychain_write_failed" => "Couldn't save to Windows Credential Manager.",
        AntigravityAutoCapture.KeychainDeleteFailed => "Couldn't delete the copy from Windows Credential Manager.",
        // The app's own code, shown while this session's Antigravity settings cannot be
        // saved: the move or the load failed at launch, or a save failed
        // later (AntigravityAutoCapture.SettingsUnavailable).
        AntigravityAutoCapture.SettingsUnavailable =>
            "Syrtis can't save its Antigravity settings on this PC right now, so Capture, automatic capture and Remove are off until Syrtis restarts.",
        AntigravityAutoCapture.AccountListUpdateFailed =>
            "Syrtis couldn't update its account list, so nothing was removed. Try again.",
        AntigravityAutoCapture.CapturedAccountsDisabled => "Turn on multi-account capture & polling first.",
        _ => Generic,
    };

    /// <summary>Every error code ctb.h lists for <c>tb_antigravity_capture</c>
    /// and <c>tb_antigravity_remove</c> (<c>invalid_key</c> is never shown:
    /// Remove treats it as removed), plus the app's own
    /// <c>settings_unavailable</c> and <c>account_list_update_failed</c>.</summary>
    internal static readonly string[] Codes =
    [
        "agy_not_signed_in", "agy_login_unreadable", "agy_login_missing_identity",
        "oauth_client_not_found", "oauth_client_rejected", "refresh_rejected",
        "refresh_unreachable", "account_mismatch", "invalid_credential_format",
        "keychain_write_failed", AntigravityAutoCapture.KeychainDeleteFailed,
        AntigravityAutoCapture.SettingsUnavailable, AntigravityAutoCapture.AccountListUpdateFailed,
        AntigravityAutoCapture.CapturedAccountsDisabled,
    ];

    internal static IEnumerable<string> All() =>
        [Summary, "Antigravity account", "Antigravity account {0}", Capture, Capturing, Remove, RemoveNamed, Toggle, Paused, MergeOnlyUntilRefresh,
            WhenOn, .. Info, ConfirmTitle, ConfirmBody, ConfirmOk,
            ConfirmCancel, .. Tiers, Generic, .. Codes.Select(Message)];
}
