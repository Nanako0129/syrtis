using TokenBar.App;

namespace TokenBar.Core.Tests;

/// <summary>
/// The Accounts settings page keeps one short line per section and moves every
/// other explanation behind the info button. SettingsWindow compiles under no
/// test project, so these pin the rows the flyouts render: nothing the sections
/// used to say inline was dropped, the privacy and storage facts are still
/// there, and the automatic-capture group is last under its own heading.
/// </summary>
public class AccountsPageCopyTests
{
    private static List<(string Text, bool Heading)> AgyRows(bool? captureEnabled) =>
        AntigravityAccountsCopy.InfoRows(captureEnabled).ToList();

    // The Antigravity line is the macOS #605 sentence (62 characters without
    // its ACP part), so its cap is that length; Claude's stays at 60.
    [Fact]
    public void EachSectionKeepsOneShortLine()
    {
        foreach (var (summary, cap) in new[] { (ClaudeAccountsCopy.Summary, 60), (AntigravityAccountsCopy.Summary, 62) })
        {
            Assert.DoesNotContain('\n', summary);
            Assert.True(summary.Length <= cap, summary);
        }

        Assert.DoesNotContain(ClaudeAccountsCopy.Summary, ClaudeAccountsCopy.InfoRows().Select(r => r.Text));
        Assert.DoesNotContain(AntigravityAccountsCopy.Summary, AgyRows(true).Select(r => r.Text));
    }

    // The five hints the Claude section showed inline before the move.
    [Fact]
    public void ClaudeInfoHoldsEveryFormerInlineHint() =>
        Assert.Equal(
            [(ClaudeAccountsCopy.HowTo, false), (ClaudeAccountsCopy.Reads, false),
                (ClaudeAccountsCopy.Transport, false), (ClaudeAccountsCopy.Locations, false),
                (ClaudeAccountsCopy.RemoveMeans, false)],
            ClaudeAccountsCopy.InfoRows());

    // Automatic capture on: the four general paragraphs, then the toggle's
    // heading and its WhenOn paragraph, last.
    [Theory]
    [InlineData(true)]
    [InlineData(null)] // no controller counts as on
    public void AntigravityRowsWhileCaptureIsOn(bool? enabled) =>
        Assert.Equal(
            [(AntigravityAccountsCopy.HowTo, false), (AntigravityAccountsCopy.Reads, false),
                (AntigravityAccountsCopy.RemoveMeans, false), (AntigravityAccountsCopy.TwiceFromIde, false),
                (AntigravityAccountsCopy.Toggle, true), (AntigravityAccountsCopy.WhenOn, false)],
            AgyRows(enabled));

    // Off: the same rows, plus the off-only note as the last paragraph of the
    // toggle's group. No paragraph of the former inline set is lost either way.
    [Fact]
    public void AntigravityRowsWhileCaptureIsOffAddTheNoteInsideTheToggleGroup()
    {
        var on = AgyRows(true);
        var off = AgyRows(false);

        Assert.Equal(on.Append((AntigravityAccountsCopy.MergeOnlyUntilRefresh, false)), off);
        Assert.DoesNotContain(on, r => r.Text == AntigravityAccountsCopy.MergeOnlyUntilRefresh);

        foreach (var rows in new[] { on, off })
        {
            Assert.Single(rows, r => r.Heading);
            var heading = rows.FindIndex(r => r.Heading);
            Assert.Equal(AntigravityAccountsCopy.Toggle, rows[heading].Text);
            // The heading starts the last group: only toggle paragraphs follow it.
            Assert.Equal(AntigravityAccountsCopy.WhenOn, rows[heading + 1].Text);
            Assert.All(rows.Skip(heading + 1), r => Assert.Contains(
                r.Text, new[] { AntigravityAccountsCopy.WhenOn, AntigravityAccountsCopy.MergeOnlyUntilRefresh }));
        }

        var former = new[]
        {
            AntigravityAccountsCopy.WhenOn, AntigravityAccountsCopy.HowTo, AntigravityAccountsCopy.Reads,
            AntigravityAccountsCopy.RemoveMeans, AntigravityAccountsCopy.TwiceFromIde,
            AntigravityAccountsCopy.MergeOnlyUntilRefresh,
        };
        Assert.Empty(former.Except(off.Select(r => r.Text)));
    }

    // Where a credential goes, where it is kept, and what Remove does must stay
    // reachable from the page.
    [Theory]
    [InlineData(true)]
    [InlineData(false)]
    public void PrivacyAndStorageFactsStayInTheInfo(bool captureEnabled)
    {
        var claude = string.Join('\n', ClaudeAccountsCopy.InfoRows().Select(r => r.Text));
        Assert.Contains("api.anthropic.com", claude);
        Assert.Contains("nothing is revoked at Anthropic", claude);
        Assert.Contains("sends the refresh token to platform.claude.com", claude);
        Assert.Contains("writes the new sign-in back into the same .credentials.json file", claude);
        Assert.DoesNotContain("never refreshes", claude);

        var antigravity = string.Join('\n', AgyRows(captureEnabled).Select(r => r.Text));
        Assert.Contains("Windows Credential Manager", antigravity);
        Assert.Contains("Google's token service", antigravity);
        Assert.Contains("deletes only the copy on this PC", antigravity);
        Assert.Contains("revoke access", antigravity);
    }

    [Fact]
    public void CursorKeepsOneLineAndItsPrivacyParagraphInTheInfo()
    {
        Assert.DoesNotContain('\n', SettingsCopy.CursorSummary);
        Assert.True(SettingsCopy.CursorSummary.Length <= 60);
        Assert.Equal([(CursorSync.Copy.Privacy, false)], CursorSync.Copy.InfoRows());
        Assert.Contains(SettingsCopy.CursorSummary, SettingsCopy.All); // checked in both tables

        // Reads the Cursor login; sends only to Cursor's usage service; what is
        // stored; the login is not stored; turning off deletes the usage.
        var privacy = CursorSync.Copy.Privacy;
        Assert.Contains("reads the login of the Cursor app", privacy);
        Assert.Contains("only to Cursor's usage service (cursor.com)", privacy);
        Assert.Contains("date, model, token counts, cost and conversation ID", privacy);
        Assert.Contains("the login itself is never saved or logged", privacy);
        Assert.Contains("Turning this off deletes the downloaded usage", privacy);
    }

    // The translation tests walk All(); everything the flyouts render must be in it.
    [Fact]
    public void TranslationCheckCoversTheNewStrings()
    {
        Assert.Subset(
            ClaudeAccountsCopy.All().ToHashSet(),
            ClaudeAccountsCopy.InfoRows().Select(r => r.Text).Append(ClaudeAccountsCopy.Summary).ToHashSet());
        Assert.Subset(
            AntigravityAccountsCopy.All().ToHashSet(),
            AgyRows(false).Select(r => r.Text).Append(AntigravityAccountsCopy.Summary).ToHashSet());
        // macOS #605: the default-route note, then per switch its label, its
        // caption (also the question's body) and the question, plus the resume
        // sentence and the paused line; and the new error sentence.
        Assert.Equal(12, AntigravityAccountsCopy.Tiers.Distinct().Count());
        Assert.Subset(AntigravityAccountsCopy.All().ToHashSet(), AntigravityAccountsCopy.Tiers.ToHashSet());
        Assert.Contains(
            AntigravityAccountsCopy.Message(AntigravityAutoCapture.CapturedAccountsDisabled), AntigravityAccountsCopy.All());
        Assert.Contains(SettingsCopy.AccountsPage, SettingsCopy.All);
        Assert.Contains(SettingsCopy.MoreInfo, SettingsCopy.All);
    }

    // Windows wording of the macOS #605 copy: no Mac, no keychain; and no ACP
    // in the summary or the default-route note (this app does not use agy acp).
    [Fact]
    public void TheAntigravityCopyIsWrittenForWindows()
    {
        foreach (var text in AntigravityAccountsCopy.All())
        {
            Assert.DoesNotMatch(@"\bMac\b", text);
            Assert.DoesNotContain("keychain", text, StringComparison.OrdinalIgnoreCase);
        }

        Assert.Contains("agy's login in Credential Manager", AntigravityAccountsCopy.CapturedGateCaption);
        Assert.Contains("agy's Credential Manager entry", AntigravityAccountsCopy.CompliantNote);
        // No interval: with the flyout closed the tray polls every 300 s. And
        // the default route reads agy's login too, so Capture is what copies it.
        Assert.DoesNotContain("once a minute", AntigravityAccountsCopy.CompliantNote, StringComparison.OrdinalIgnoreCase);
        Assert.Contains("is only copied when you press Capture", AntigravityAccountsCopy.CapturedGateCaption);
        Assert.Contains("the default agy route also reads that entry before each agy run", AntigravityAccountsCopy.CapturedGateCaption);
        foreach (var text in new[] { AntigravityAccountsCopy.Summary, AntigravityAccountsCopy.CompliantNote })
        {
            Assert.DoesNotContain("ACP", text, StringComparison.OrdinalIgnoreCase);
        }
    }
}
