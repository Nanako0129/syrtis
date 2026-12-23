namespace TokenBar.App;

/// <summary>
/// The Settings copy for extra Claude accounts. Every claim is checked against
/// <c>agent_usage.rs</c> (credential read, the renewal at platform.claude.com
/// and its write-back, the three api.anthropic.com requests, the header probe's
/// model, prompt, token cap and 300 s cache,
/// <c>claude_account_requests</c>' primary profile lookup) and against the
/// registries' path rule; change them together. Kept out of SettingsWindow.cs,
/// which no test project compiles, so the reason mapping and the translations
/// can be asserted.
/// </summary>
internal static class ClaudeAccountsCopy
{
    /// <summary>The section header on the Accounts page: a product name, so it
    /// is not translated.</summary>
    internal const string Header = "Claude";

    /// <summary>The one line kept under the header; everything else is behind
    /// the info button (<see cref="Info"/>).</summary>
    internal const string Summary = "Extra accounts join your totals.";

    internal const string Add = "Add config dir…";

    internal const string Remove = "Remove";

    /// <summary>The Remove button's accessible name: which folder it removes.
    /// Same string as the Antigravity section's, already translated.</summary>
    internal const string RemoveNamed = "Remove {0}";

    internal const string Missing =
        "Folder not found. Kept in case the drive is disconnected or the path needs fixing.";

    internal const string HowTo =
        "For another Claude account, run Claude Code with CLAUDE_CONFIG_DIR set to its own "
        + "folder and add that folder here. Each folder you add gets its own Claude card, and "
        + "its usage also joins your totals.";

    internal const string Reads =
        "For each folder, Syrtis reads the sign-in in .credentials.json and the transcripts under projects and transcripts. It keeps no copy of the token, only a one-way fingerprint to tell accounts apart. The folder path is saved in Syrtis's settings file.";

    internal const string Transport =
        "The access token is sent only to api.anthropic.com, in requests that identify as Claude Code, for that account's usage and profile. Once it has expired, Syrtis sends the refresh token to platform.claude.com for a new one and writes the new sign-in back into the same .credentials.json file. If the sign-in can't read its usage, Syrtis sends one real request to Claude Haiku instead (a fixed one-word prompt, 1 output token, counted against that account), usually no more than once every 5 minutes. With any folder added, your main account's profile is also looked up.";

    internal const string Locations =
        "A folder on a network drive is read over the network on every refresh. Network paths (\\\\server\\share) can't be added, and folders inside WSL can't be added yet.";

    internal const string RemoveMeans =
        "Remove only stops Syrtis reading the folder. The folder and its sign-in stay as they are, nothing is revoked at Anthropic, and the card's history is kept: adding the same folder again continues it.";

    /// <summary>The explanations behind the info button, in reading order.
    /// Nothing the section used to say inline is dropped: how to add an account,
    /// what is read, where the token is sent, and what Remove does.</summary>
    internal static readonly string[] Info = [HowTo, Reads, Transport, Locations, RemoveMeans];

    internal static IEnumerable<(string Text, bool Heading)> InfoRows() =>
        Info.Select(text => (text, false));

    /// <summary>One sentence per fixed reason code the native registries and
    /// <c>tb_validate_claude_config_dir</c> return (<c>ctb.h</c>); an unknown
    /// code gets the generic sentence.</summary>
    internal static string Reason(string code) => code switch
    {
        "checkFailed" => "Syrtis couldn't check this folder. Try again, or restart Syrtis.",
        "homeDirectory" => "That's your user folder. Pick the Claude config folder inside it.",
        "overlappingRoot" => "That folder overlaps the projects or transcripts folder of a folder you already added.",
        "defaultConfigDir" => "That folder overlaps your main Claude account's folder, which is already shown.",
        "primaryScanRoot" => "This folder can't be used: it is, contains or sits inside folders Syrtis already reads for your main Claude account.",
        "duplicate" => "Already added.",
        "unsupportedPath" => "Only a full folder path that starts with a drive letter, like D:\\folder, can be added. Network paths can't, and WSL paths can't yet.",
        "rootDirectory" => "A drive's root can't be added.",
        "invalidComponent" => "Windows can't open this path as written.",
        "limitExceeded" => "Up to 8 folders can be added.",
        "notDirectory" => "This isn't a folder.",
        _ => "This folder can't be added.",
    };

    internal static readonly string[] ReasonCodes =
    [
        "checkFailed", "homeDirectory", "overlappingRoot", "defaultConfigDir", "primaryScanRoot", "duplicate", "unsupportedPath", "rootDirectory",
        "invalidComponent", "limitExceeded", "notDirectory", "empty",
    ];

    internal static IEnumerable<string> All() =>
        [Summary, Add, Remove, RemoveNamed, Missing, .. Info,
            .. ReasonCodes.Select(Reason)];
}
