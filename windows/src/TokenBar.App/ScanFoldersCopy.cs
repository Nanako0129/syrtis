using TokenBar.Core;

namespace TokenBar.App;

/// <summary>
/// The Settings copy for the additional Pi and DeepSeek Harness folders, in the
/// macOS wording (<c>AccountsCopy</c>). The add button, Remove and the missing
/// mark are <see cref="ClaudeAccountsCopy"/>'s control texts, except the
/// button's label.
/// </summary>
internal static class ScanFoldersCopy
{
    internal const string PiHeader = "Pi";
    internal static string DshHeader => ClientRegistry.Style(ExtraScanRoots.DshClientId).DisplayName;
    internal const string PiSummary = "Add another Pi sessions folder; its usage joins your totals.";
    internal const string PiFiles = "Folders of Pi session JSONL files. Usage-only exports from headless runs count too.";
    internal const string PiCounts = "Only assistant usage counts. Folders aren't shown separately.";
    internal const string DshSummary = "Add another DSH home's sessions folder; its usage joins your totals.";
    internal const string DshDetails =
        "Example: <DSH_HOME>/sessions. Homes aren't shown separately, and a session found in two folders counts once.";
    internal const string Add = "Add folder…";
    internal const string Unreadable = "{0} of {1} folders can't be read right now; Syrtis will retry on the next scan.";
    internal const string Rejected = "{0} path(s) can't be scanned and weren't added.";

    internal static IEnumerable<(string Text, bool Heading)> PiInfoRows() => [(PiFiles, false), (PiCounts, false)];

    internal static IEnumerable<(string Text, bool Heading)> DshInfoRows() => [(DshDetails, false)];

    /// <summary>One sentence per <see cref="ExtraScanRoots.Refusal"/> code. The
    /// path-shape ones are the Claude list's, which the same core rule
    /// produces.</summary>
    internal static string Reason(string code) => code switch
    {
        "empty" => "This folder can't be used: no folder was chosen.",
        "home_or_ancestor" => "This folder can't be used: it is your home folder or contains it.",
        "duplicate" => "This folder can't be used: it is already in the list.",
        "unsupportedPath" or "rootDirectory" or "invalidComponent" => ClaudeAccountsCopy.Reason(code),
        _ => "This folder can't be used: Syrtis couldn't check it.",
    };

    /// <summary>The localized lines under a list, as macOS shows them.</summary>
    internal static IEnumerable<string> Hints(ScanFolderHint? hint)
    {
        if (hint is { Unreadable: > 0 })
        {
            yield return Unreadable.Localized(hint.Unreadable, hint.Registered);
        }

        if (hint is { Rejected: > 0 })
        {
            yield return Rejected.Localized(hint.Rejected);
        }
    }

    internal static IEnumerable<string> All() =>
        [PiSummary, PiFiles, PiCounts, DshSummary, DshDetails, Add, Unreadable, Rejected,
            .. new[] { "empty", "home_or_ancestor", "duplicate", "unsupportedPath", "rootDirectory", "invalidComponent", "checkFailed" }
                .Select(Reason)];
}
