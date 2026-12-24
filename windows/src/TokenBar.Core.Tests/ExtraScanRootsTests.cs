using TokenBar.App;
using TokenBar.Interop;

namespace TokenBar.Core.Tests;

/// <summary>The additional Pi and DSH folders: the add rule, normalization,
/// persistence, the shared scan payload and the hints. The drive-path rule
/// itself is Rust's (<c>extra_scan_paths.rs</c>), faked here by its codes.</summary>
public class ExtraScanRootsTests
{
    private const string Home = @"C:\Users\Me";

    private static SettingsStore TempStore() =>
        new(Path.Combine(Path.GetTempPath(), "tokenbar-tests", Guid.NewGuid().ToString("N"), "settings.json"));

    private static string? Add(string path, params string[] existing) =>
        ExtraScanRoots.Refusal(path, existing, Home, _ => null);

    [Theory]
    [InlineData(@"C:\Users\Me")]
    [InlineData("c:/users/me/")]
    [InlineData(@"C:\Users")]
    public void HomeAndTheFoldersAboveItAreRefused(string path) => Assert.Equal("home_or_ancestor", Add(path));

    [Theory]
    [InlineData(@"C:\Users\Me\.pi\agent\sessions")]
    [InlineData(@"C:\Users\Me2")]
    [InlineData(@"C:\Users\M")]
    [InlineData(@"D:\Users\Me")]
    public void OtherFoldersAreAccepted(string path) => Assert.Null(Add(path));

    [Fact]
    public void AListedFolderIsRefusedInAnotherSpellingButAnOverlapIsNot()
    {
        Assert.Equal("duplicate", Add("d:/Exports//pi/", @"D:\exports\pi"));
        Assert.Null(Add(@"D:\exports\pi\inner", @"D:\exports\pi"));
        Assert.Null(Add(@"D:\exports", @"D:\exports\pi"));
    }

    [Theory]
    [InlineData("unsupportedPath")]
    [InlineData("rootDirectory")]
    [InlineData("invalidComponent")]
    [InlineData("checkFailed")]
    public void TheCoreShapeCodesRefuse(string code) =>
        Assert.Equal(code, ExtraScanRoots.Refusal(@"D:\x", [], Home, _ => code));

    [Theory]
    [InlineData("homeDirectory")]
    [InlineData("defaultConfigDir")]
    public void TheClaudeOnlyCodesDoNotRefuse(string code) =>
        Assert.Null(ExtraScanRoots.Refusal(@"D:\x", [], Home, _ => code));

    [Theory]
    [InlineData(@"d:/a//b/.\c\", @"d:\a\b\c")]
    [InlineData(@"C:\", @"C:\")]
    [InlineData(@"\\server\share\", @"\\server\share\")]
    public void OnlyADrivePathIsRewritten(string raw, string expected) =>
        Assert.Equal(expected, ExtraScanRoots.Standardize(raw));

    [Fact]
    public void SavedListsUseTheMacKeysStandardizedAndUniqueInOrder()
    {
        var store = TempStore();
        ExtraScanRoots.Save(store, ExtraScanRoots.PiKey, [@"E:\b\", "D:/a", @"d:\A"]);

        Assert.Equal("tokenbar.pi.extraRoots", ExtraScanRoots.PiKey);
        Assert.Equal("tokenbar.dsh.extraRoots", ExtraScanRoots.DshKey);
        Assert.Equal("[\"E:\\\\b\",\"D:\\\\a\"]", store.GetString(ExtraScanRoots.PiKey));
        Assert.False(ExtraScanRoots.Load(store, ExtraScanRoots.DshKey).Any());
        Assert.True(ExtraScanRoots.Load(store).Any);
    }

    [Fact]
    public void ThePayloadKeepsClaudeAndAddsOnlyNonEmptyClients()
    {
        var alone = ExtraScanRoots.Payload([@"D:\c\projects"], ExtraFolders.None);
        Assert.Equal(["claude"], alone.Keys);

        var all = ExtraScanRoots.Payload([], new([@"D:\p", "d:/P/"], [@"D:\d"]));
        Assert.Equal(["claude", "pi", "dsh"], all.Keys);
        Assert.Empty(all["claude"]);
        Assert.Equal([@"D:\p"], all["pi"]);
        Assert.Equal([@"D:\d"], all["dsh"]);
    }

    /// <summary>One report carries every client's indexes: a Pi or DSH refusal
    /// must not be read as a Claude directory's, and each list gets only its
    /// own counts.</summary>
    [Fact]
    public void APushSendsTheFoldersAndKeepsEachClientsReport()
    {
        ExtraFolders saved = new([@"D:\p", @"D:\q"], [@"D:\d"]);
        ExtraFolders? sent = null;
        ClaudeRootsPusher pusher = null!;
        pusher = new ClaudeRootsPusher(
            () => [@"D:\c"],
            dirs => new RootsResult(dirs.Count, []),
            _ =>
            {
                sent = pusher.Folders;
                return new RootsResult(
                    3,
                    [new RootRejection(1, "notDirectory", "pi")],
                    [new RootRejection(0, "unreadable", "pi"), new RootRejection(0, "unreadable", "dsh")]);
            },
            _ => { })
        {
            LoadFolders = () => saved,
        };

        Assert.True(pusher.Request().Wait(TimeSpan.FromSeconds(10)));

        Assert.Same(saved, sent);
        Assert.Empty(pusher.Last!.Rejected);
        Assert.Equal(new ScanFolderHint(1, 1, 1), ExtraScanRoots.Hint(pusher.Last, "pi", saved.Pi));
        Assert.Equal(new ScanFolderHint(1, 0, 1), ExtraScanRoots.Hint(pusher.Last, "dsh", saved.Dsh));
        Assert.Null(ExtraScanRoots.Hint(pusher.Last, "pi", [@"D:\p"]));
    }

    /// <summary>A refused Claude root makes a second push. The registry then
    /// holds that one, so its report is the one the lists show.</summary>
    [Fact]
    public void AfterASecondPushItsReportIsShown()
    {
        ExtraFolders saved = new([@"D:\p"], []);
        var pushes = 0;
        var pusher = new ClaudeRootsPusher(
            () => [@"D:\c"],
            dirs => new RootsResult(dirs.Count, []),
            _ => ++pushes == 1
                ? new RootsResult(2, [new RootRejection(0, "notDirectory", "claude")])
                : new RootsResult(1, [], [new RootRejection(0, "unreadable", "pi")]),
            _ => { })
        {
            LoadFolders = () => saved,
        };

        Assert.True(pusher.Request().Wait(TimeSpan.FromSeconds(10)));

        Assert.Equal(2, pushes);
        Assert.Equal("notDirectory", pusher.Last!.Rejected[0]);
        Assert.Equal(new ScanFolderHint(1, 0, 1), ExtraScanRoots.Hint(pusher.Last, "pi", saved.Pi));
    }

    [Theory]
    [InlineData("zh-Hant")]
    [InlineData("zh-Hans")]
    public void EveryFolderStringIsTranslated(string language)
    {
        Localization.Load(language, AppContext.BaseDirectory);
        try
        {
            foreach (var english in ScanFoldersCopy.All())
            {
                Assert.NotEqual(english, english.Localized());
            }
        }
        finally
        {
            Localization.Load("en", AppContext.BaseDirectory);
        }
    }
}
