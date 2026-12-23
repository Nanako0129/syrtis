using System.Text.RegularExpressions;
using TokenBar.Interop;

namespace TokenBar.Core;

/// <summary>
/// The Factory API key in Settings → Accounts → Factory, which the Droid quota
/// card needs (macOS <c>FactoryAPIKey.swift</c> and the state its
/// <c>factoryAPIKeySection</c> keeps). The key itself is never held here: it is
/// passed through <see cref="Save"/> to the core, which keeps it in Windows
/// Credential Manager. Nothing about it is written to the settings file or a
/// log.
/// <para>Call the members from one thread (the UI thread); the native calls run
/// on the thread pool, and <see cref="Changed"/> is raised where the caller's
/// context resumes.</para>
/// </summary>
public sealed partial class FactoryKey(
    Func<string> nativeStatus, Action<string> nativeStore, Action nativeRemove, Action refreshQuota)
{
    public enum KeyStatus
    {
        Absent,
        Present,

        /// <summary>Credential Manager could not be asked, for a reason other
        /// than a missing item.</summary>
        Unreadable,
    }

    /// <summary>The production wiring. <see cref="QuotaEpoch.Signal"/> makes
    /// the Droid card follow a save or removal now, not at the next poll.</summary>
    public static FactoryKey Shared { get; } = new(
        FactoryKeyNative.Status, FactoryKeyNative.Store, FactoryKeyNative.Remove, QuotaEpoch.Signal);

    private int _statusRequest;

    public KeyStatus Status { get; private set; }

    public bool Busy { get; private set; }

    /// <summary>The line under the field: an English source string from
    /// <see cref="Copy"/>, or null.</summary>
    public string? Message { get; private set; }

    public event Action? Changed;

    /// <summary>The characters a Factory API key uses. The core applies the
    /// same rule again before it stores one.</summary>
    public static bool IsWellFormed(string key) => KeyShape().IsMatch(key.Trim());

    [GeneratedRegex(@"\A[A-Za-z0-9_-]{20,256}\z")]
    private static partial Regex KeyShape();

    /// <summary>Ask again whether a key is stored. Skipped while a save or
    /// removal runs: that one ends with its own check, and its message must
    /// stay.</summary>
    public Task Reload() => Busy ? Task.CompletedTask : ReloadStatus();

    private async Task ReloadStatus()
    {
        // Only the latest request may land: the page's first check can still
        // be out when a save or removal has already asked again.
        var request = ++_statusRequest;
        var status = await Task.Run(() =>
        {
            try
            {
                return nativeStatus() switch
                {
                    "present" => KeyStatus.Present,
                    "absent" => KeyStatus.Absent,
                    _ => KeyStatus.Unreadable,
                };
            }
            catch (Exception)
            {
                return KeyStatus.Unreadable;
            }
        });
        if (request != _statusRequest)
        {
            return;
        }

        Status = status;
        Message = status == KeyStatus.Unreadable ? Copy.Unreadable : null;
        Changed?.Invoke();
    }

    /// <summary>Store <paramref name="key"/>. True when it was
    /// stored.</summary>
    public Task<bool> Save(string key) => IsWellFormed(key)
        ? Run(() => nativeStore(key.Trim()), Copy.SaveFailed)
        : Task.FromResult(false);

    /// <summary>The Save button and Enter: save what was typed, then empty the
    /// field with <paramref name="clear"/> whether or not it worked, so a key
    /// does not stay in the window. Input that is refused before a save (not
    /// the key's shape, or an action is running) is left for the user.</summary>
    public async Task SaveTyped(string typed, Action clear)
    {
        if (Busy || !IsWellFormed(typed))
        {
            return;
        }

        try
        {
            await Save(typed);
        }
        finally
        {
            clear();
        }
    }

    public Task<bool> Remove() => Run(nativeRemove, Copy.RemoveFailed);

    private async Task<bool> Run(Action native, string failed)
    {
        if (Busy)
        {
            return false;
        }

        Busy = true;
        Changed?.Invoke();
        var done = await Task.Run(() =>
        {
            try
            {
                native();
                return true;
            }
            catch (Exception)
            {
                return false; // the sentence says it; nothing is logged
            }
        });
        await ReloadStatus();
        if (!done)
        {
            Message = failed;
        }

        Busy = false;
        Changed?.Invoke();
        refreshQuota();
        return done;
    }

    /// <summary>macOS <c>AccountsCopy.factory*</c>, with Windows Credential
    /// Manager in place of the Keychain. The details state where the key is
    /// stored and under which name, that it is not logged, where it is sent,
    /// and how much it can do; keep them true to <c>agent_factory.rs</c>.</summary>
    public static class Copy
    {
        /// <summary>A product name: not translated.</summary>
        public const string Header = "Factory";
        public const string Summary = "A Factory API key shows Droid's plan limits.";
        public const string HowTo =
            "Create an API key in Factory's settings (app.factory.ai/settings/api-keys) and paste it here. Syrtis stores it in Windows Credential Manager as com.nyanako.tokenbar.factory-api-key and doesn't log it. Outside Credential Manager, Syrtis keeps only a one-way fingerprint of the key to tell accounts apart.";
        public const string Transport =
            "To show the limits, Syrtis sends the key to api.factory.ai each time the quota refreshes. The key can act as your Factory account, so delete it in Factory's settings when you no longer need it.";
        public const string Placeholder = "Paste API key";
        public const string Save = "Save";
        public const string Saved = "API key saved";
        public const string Remove = "Remove";
        public const string Malformed = "This doesn't look like a Factory API key.";
        public const string SaveFailed = "The key may not have been saved to Windows Credential Manager.";
        public const string RemoveFailed = "Syrtis couldn't remove the key from Windows Credential Manager.";
        public const string Unreadable = "Syrtis couldn't check Windows Credential Manager for a saved key.";

        /// <summary>The window names the card shows (<c>agent_factory.rs</c>
        /// <c>map_tiers</c>).</summary>
        public static IReadOnlyList<string> WindowLabels =>
            ["Standard 5h", "Standard Weekly", "Standard Monthly", "Core 5h", "Core Weekly", "Core Monthly"];

        public static IEnumerable<(string Text, bool Heading)> InfoRows() => [(HowTo, false), (Transport, false)];

        public static IReadOnlyList<string> All =>
            [Summary, HowTo, Transport, Placeholder, Save, Saved, Remove, Malformed, SaveFailed, RemoveFailed,
                Unreadable, .. WindowLabels];
    }
}
