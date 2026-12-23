using System.Text.Json;
using System.Text.RegularExpressions;

namespace TokenBar.Core.Tests;

/// <summary>One product, one wording: an English string that both apps show
/// must have the same translation in both. The Mac tables are read from the
/// repository's Sources/, the Windows tables from the build output.</summary>
public class MacTranslationParityTests
{
    // Keys whose Windows translation differs on purpose. Add one only with the
    // reason; remove it when the Mac text follows.
    private static readonly Dictionary<string, string[]> Intended = new()
    {
        ["zh-Hant"] =
        [
            // Windows wording is the better one; macOS is to follow.
            "Burning fastest",
            "Show as used",
            "Total tokens",
            // Credential texts, left as each platform shipped them.
            "Remove deletes only the copy on this PC. Google still accepts it until you revoke access in Google Account → third-party access, which also signs Antigravity out of that account.",
            "Cursor stores its sign-in encrypted. Syrtis needs your permission to read it.",
        ],
        ["zh-Hans"] =
        [
            // macOS words the singular and the plural differently; Windows
            // uses the singular's text for both. macOS is to follow.
            "{0} active days",
            // Credential text, left as each platform shipped it.
            "Cursor stores its sign-in encrypted. Syrtis needs your permission to read it.",
        ],
    };

    [Theory]
    [InlineData("zh-Hant")]
    [InlineData("zh-Hans")]
    public void SharedKeysAreTranslatedAsOnMacOS(string language)
    {
        var mac = MacTable(language);
        var windows = JsonSerializer.Deserialize<Dictionary<string, string>>(File.ReadAllText(
            Path.Combine(AppContext.BaseDirectory, $"strings-{language}.json")))!;
        var shared = windows.Keys.Where(mac.ContainsKey).ToList();
        // A path or parser mistake would otherwise pass with nothing compared.
        Assert.True(shared.Count > 400, $"only {shared.Count} shared keys");

        var different = shared
            .Where(key => !mac[key].Contains(windows[key]))
            .Order(StringComparer.Ordinal)
            .ToList();

        Assert.Equal(Intended[language].Order(StringComparer.Ordinal), different);
    }

    /// <summary>Mac strings in the Windows spelling: <c>{0}</c> format
    /// arguments and "this PC". Two Mac keys can collapse to one Windows key
    /// (<c>%@</c> and <c>%lld</c>), so each key keeps every translation.</summary>
    private static Dictionary<string, HashSet<string>> MacTable(string language)
    {
        var directory = new DirectoryInfo(AppContext.BaseDirectory);
        var relative = Path.Combine(
            "Sources", "Syrtis", "Resources", "Localizations", $"{language}.lproj",
            "Localizable.strings");
        while (directory is not null && !File.Exists(Path.Combine(directory.FullName, relative)))
        {
            directory = directory.Parent;
        }

        Assert.NotNull(directory);
        var table = new Dictionary<string, HashSet<string>>(StringComparer.Ordinal);
        foreach (Match entry in Regex.Matches(
            File.ReadAllText(Path.Combine(directory.FullName, relative)),
            """^"((?:\\.|[^"\\])*)"\s*=\s*"((?:\\.|[^"\\])*)";""",
            RegexOptions.Multiline))
        {
            var key = AsWindows(entry.Groups[1].Value);
            if (!table.TryGetValue(key, out var values))
            {
                table[key] = values = new HashSet<string>(StringComparer.Ordinal);
            }

            values.Add(AsWindows(entry.Groups[2].Value));
        }

        return table;
    }

    private static string AsWindows(string value)
    {
        value = Regex.Replace(value, @"\\(.)", m => m.Groups[1].Value == "n" ? "\n" : m.Groups[1].Value);
        var next = 0;
        value = Regex.Replace(value, @"%%|%(?:(\d+)\$)?(?:@|lld)", m =>
            m.Value == "%%" ? "%"
            : m.Groups[1].Success ? $"{{{int.Parse(m.Groups[1].Value) - 1}}}"
            : $"{{{next++}}}");
        // "這台 Mac 上" reads "這台電腦上": the space belonged to the Latin word.
        value = Regex.Replace(value, "(這|这)台 Mac ?", m => m.Groups[1].Value == "這" ? "這台電腦" : "这台电脑");
        return value.Replace("this Mac", "this PC").Replace("This Mac", "This PC");
    }
}
