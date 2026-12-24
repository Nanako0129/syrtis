using TokenBar.Interop;

namespace TokenBar.Core;

/// <summary>The Pi and DeepSeek Harness folders as one push reads them.</summary>
public sealed record ExtraFolders(IReadOnlyList<string> Pi, IReadOnlyList<string> Dsh)
{
    public static ExtraFolders None { get; } = new([], []);

    public bool Any => Pi.Count > 0 || Dsh.Count > 0;
}

/// <summary>One client's share of a push's report, for the hints under its
/// list (macOS <c>ExtraScanRoots.ClientHint</c>).</summary>
public sealed record ScanFolderHint(int Unreadable, int Rejected, int Registered);

/// <summary>
/// The additional Pi and DeepSeek Harness (<c>dsh</c>) session folders: the
/// saved lists, the add rule, and the one scan-root payload they share with
/// Claude (the setter is full-replace). Port of macOS
/// <c>ExtraScanRoots.swift</c>. Both lists walk a folder recursively, so the
/// home folder and every folder above it are refused; a folder may overlap
/// another, because the engine counts a session once.
/// </summary>
public static class ExtraScanRoots
{
    /// <summary>Same keys and shape as macOS: a string holding a JSON array of
    /// paths.</summary>
    public const string PiKey = "tokenbar.pi.extraRoots";
    public const string DshKey = "tokenbar.dsh.extraRoots";
    public const string PiClientId = "pi";
    public const string DshClientId = "dsh";

    public static IReadOnlyList<string> Load(SettingsStore store, string key) =>
        ClaudeExtraRoots.LoadList(store, key);

    public static ExtraFolders Load(SettingsStore store) => new(Load(store, PiKey), Load(store, DshKey));

    public static void Save(SettingsStore store, string key, IReadOnlyList<string> dirs) =>
        ClaudeExtraRoots.SaveList(store, key, Unique(dirs));

    /// <summary>One spelling per folder: backslashes, no repeated or trailing
    /// separator, no <c>.</c> component (macOS <c>standardizingPath</c>). Only a
    /// drive path is rewritten; anything else is left for <see cref="Refusal"/>
    /// to refuse as written. Case is kept, and links are not resolved.</summary>
    public static string Standardize(string path)
    {
        if (path.Length < 3 || !char.IsAsciiLetter(path[0]) || path[1] != ':' || path[2] is not ('\\' or '/'))
        {
            return path;
        }

        var parts = path[3..]
            .Split(['\\', '/'], StringSplitOptions.RemoveEmptyEntries)
            .Where(part => part != ".");
        return path[..2] + "\\" + string.Join('\\', parts);
    }

    private static IReadOnlyList<string> Unique(IEnumerable<string> dirs) =>
        [.. dirs.Select(Standardize).Distinct(StringComparer.OrdinalIgnoreCase)];

    /// <summary>The home folder the core uses: <c>HOME</c> when set, else the
    /// user profile.</summary>
    public static string Home =>
        Environment.GetEnvironmentVariable("HOME") is { Length: > 0 } home
            ? home
            : Environment.GetFolderPath(Environment.SpecialFolder.UserProfile);

    // The core's answers that are about the path's own shape. Its other codes
    // are rules of the Claude list only.
    private static readonly string[] ShapeCodes =
        ["empty", "unsupportedPath", "rootDirectory", "invalidComponent", "checkFailed"];

    /// <summary>Why <paramref name="path"/> is not a folder the scan registry
    /// takes, or null. <paramref name="coreReason"/> is the core's check of a
    /// path on its own (<see cref="ClaudeExtraRoots.UiRejection"/>), so the
    /// drive-path rule stays in Rust. Touches no filesystem.</summary>
    public static string? ShapeRefusal(string path, Func<string, string?> coreReason) =>
        coreReason(path) is { } code && ShapeCodes.Contains(code) ? code : null;

    /// <summary>Why adding <paramref name="path"/> after
    /// <paramref name="existing"/> is refused, or null: the path's shape, then
    /// home or a folder above it, then a folder already listed (compared
    /// without case). Blocking through <paramref name="coreReason"/>: call off
    /// the UI thread.</summary>
    public static string? Refusal(
        string path, IReadOnlyList<string> existing, string home, Func<string, string?> coreReason)
    {
        var dir = Standardize(path);
        if (dir.Length == 0)
        {
            return "empty";
        }

        if (ShapeRefusal(dir, coreReason) is { } shape)
        {
            return shape;
        }

        var folder = dir.TrimEnd('\\') + "\\";
        if (home.Length > 0
            && (Standardize(home).TrimEnd('\\') + "\\").StartsWith(folder, StringComparison.OrdinalIgnoreCase))
        {
            return "home_or_ancestor";
        }

        return existing.Select(Standardize).Contains(dir, StringComparer.OrdinalIgnoreCase) ? "duplicate" : null;
    }

    /// <summary>The whole scan registry: Claude's roots always, Pi and DSH only
    /// when they have folders (an absent client already means none).</summary>
    public static IReadOnlyDictionary<string, IReadOnlyList<string>> Payload(
        IReadOnlyList<string> claudeRoots, ExtraFolders folders)
    {
        var payload = new Dictionary<string, IReadOnlyList<string>> { [ClaudeExtraRoots.ClientId] = claudeRoots };
        if (folders.Pi.Count > 0)
        {
            payload[PiClientId] = Unique(folders.Pi);
        }

        if (folders.Dsh.Count > 0)
        {
            payload[DshClientId] = Unique(folders.Dsh);
        }

        return payload;
    }

    /// <summary>The hint for <paramref name="client"/>'s list, or null when the
    /// last push read a different list than <paramref name="dirs"/>.</summary>
    public static ScanFolderHint? Hint(ClaudeRootsPush? push, string client, IReadOnlyList<string> dirs)
    {
        if (push?.Scan is not { } scan
            || !(client == PiClientId ? push.Folders.Pi : push.Folders.Dsh).SequenceEqual(dirs))
        {
            return null;
        }

        var rejected = scan.Rejected.Count(r => r.Client == client);
        return new ScanFolderHint(
            scan.Unreadable?.Count(r => r.Client == client) ?? 0,
            rejected,
            Math.Max(Unique(dirs).Count - rejected, 0));
    }
}
