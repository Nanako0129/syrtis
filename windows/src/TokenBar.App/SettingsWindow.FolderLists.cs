using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using TokenBar.Core;
// TokenBar.Core.Grid collides with the XAML Grid (as in SettingsWindow.cs).
using Grid = Microsoft.UI.Xaml.Controls.Grid;

namespace TokenBar.App;

// Accounts page → the folder lists: "Claude", "Pi" and "DeepSeek Harness"
// (macOS SettingsPanel claude/pi/dshExtraRootsSection), one control for all
// three. Saving a list is the whole action: App's store observer queues the
// push (ClaudeRootsPusher), which also refreshes the dashboard when it lands.
public sealed partial class SettingsWindow
{
    /// <summary>What one list does differently; the rest is the same code.</summary>
    private sealed class FolderList
    {
        public required string AddLabel { get; init; }
        public required Func<SettingsStore, IReadOnlyList<string>> Load { get; init; }
        public required Action<SettingsStore, IReadOnlyList<string>> Save { get; init; }

        /// <summary>The localized sentence refusing this add, or null. Blocking
        /// native call: run off the UI thread.</summary>
        public required Func<string, IReadOnlyList<string>, string?> Refusal { get; init; }

        /// <summary>Whether a saved folder may be checked for existence.</summary>
        public required Func<string, bool> MayCheckExists { get; init; }

        /// <summary>Localized reasons under single rows, by index.</summary>
        public Func<IReadOnlyList<string>, IReadOnlyDictionary<int, string>> RowReasons { get; init; } =
            _ => new Dictionary<int, string>();

        /// <summary>Localized lines under the whole list.</summary>
        public Func<IReadOnlyList<string>, IEnumerable<string>> Footer { get; init; } = _ => [];

        public string? Notice { get; set; }
        public FolderSection? Section { get; set; }
    }

    private readonly FolderList _claudeFolders = new()
    {
        AddLabel = ClaudeAccountsCopy.Add,
        Load = ClaudeExtraRoots.Load,
        Save = ClaudeExtraRoots.Save,
        Refusal = (path, dirs) => ClaudeExtraRoots.UiRejection(path, dirs) is { } code
            ? ClaudeAccountsCopy.Reason(code).Localized()
            : null,
        MayCheckExists = ClaudeExtraRoots.MayCheckExists,
        RowReasons = dirs =>
        {
            // Reasons belong to the list the last push read; a list changed
            // since then shows none until its own push lands.
            var last = ClaudeExtraRoots.Shared?.Last;
            return last is not null && last.Dirs.SequenceEqual(dirs)
                ? last.Rejected.ToDictionary(r => r.Key, r => ClaudeAccountsCopy.Reason(r.Value).Localized())
                : new Dictionary<int, string>();
        },
    };

    private readonly FolderList _piFolders = ScanFolderList(ExtraScanRoots.PiKey, ExtraScanRoots.PiClientId);
    private readonly FolderList _dshFolders = ScanFolderList(ExtraScanRoots.DshKey, ExtraScanRoots.DshClientId);
    private bool _foldersSubscribed;

    private static FolderList ScanFolderList(string key, string client) => new()
    {
        AddLabel = ScanFoldersCopy.Add,
        Load = store => ExtraScanRoots.Load(store, key),
        Save = (store, dirs) => ExtraScanRoots.Save(store, key, dirs),
        Refusal = (path, dirs) =>
            ExtraScanRoots.Refusal(path, dirs, ExtraScanRoots.Home, CoreReason) is { } code
                ? ScanFoldersCopy.Reason(code).Localized()
                : null,
        MayCheckExists = dir => ExtraScanRoots.ShapeRefusal(dir, CoreReason) is null,
        Footer = dirs => ScanFoldersCopy.Hints(ExtraScanRoots.Hint(ClaudeExtraRoots.Shared?.Last, client, dirs)),
    };

    private static string? CoreReason(string path) => ClaudeExtraRoots.UiRejection(path, []);

    /// <summary>Everything one page build owns. Rebuild() makes a new body
    /// (every Present and some store keys), and a handler of an older build
    /// may still be running; each handler captures its own section and touches
    /// only that, so a stale one is inert and the window's Fill uses
    /// <see cref="FolderList.Section"/>.</summary>
    private sealed class FolderSection(FolderList list)
    {
        public FolderList Spec { get; } = list;
        public StackPanel Body { get; } = new() { Spacing = 6 };
        public List<FolderRow> Rows { get; } = [];
        public Button Add { get; } = new()
        {
            Content = list.AddLabel.Localized(),
            FontSize = 12,
            Padding = new Thickness(8, 3, 8, 4),
        };
        public TextBlock Notice { get; } = Ui.Dim("", 11);
        public TextBlock Footer { get; } = Ui.Dim("", 11);
    }

    /// <summary>One saved directory's row, kept across redraws (MA-43): the
    /// controls are updated in place so a focused Remove button survives a
    /// push or another row's removal.</summary>
    private sealed record FolderRow(
        string Key, string Dir, StackPanel Panel, FontIcon Missing, Button Remove, TextBlock Why);

    private StackPanel BuildScanFolders(SettingsStore store, FolderList list)
    {
        var section = list.Section = new FolderSection(list);
        section.Add.Click += async (_, _) => await AddFolder(store, section);
        section.Notice.Foreground = Ui.BrushFromHex(DashboardView.PaceOrange);
        section.Notice.Visibility = Visibility.Collapsed;
        section.Body.Children.Add(section.Add);
        section.Body.Children.Add(section.Notice);
        section.Body.Children.Add(section.Footer);
        if (!_foldersSubscribed && ClaudeExtraRoots.Shared is { } pusher)
        {
            // The window is hidden, never closed, so one subscription lives as
            // long as the app.
            _foldersSubscribed = true;
            pusher.Pushed += _ => DispatcherQueue.TryEnqueue(() =>
            {
                foreach (var current in new[] { _claudeFolders, _piFolders, _dshFolders })
                {
                    if (current.Section is { } shown)
                    {
                        FillFolders(store, shown);
                    }
                }
            });
        }

        FillFolders(store, section);
        return section.Body;
    }

    // Updates the rows in place: a row that stays keeps its controls (and so
    // keyboard focus); a row that goes hands focus to a neighbour first; only a
    // new directory builds controls (MA-43).
    private void FillFolders(SettingsStore store, FolderSection section)
    {
        var list = section.Spec;
        var body = section.Body;
        var add = section.Add;
        var noticeText = section.Notice;
        var rows = section.Rows;

        var dirs = list.Load(store);
        var keys = SectionRows.Keys(dirs);
        var rejected = list.RowReasons(dirs);

        var focused = rows.FirstOrDefault(r => r.Remove.FocusState != FocusState.Unfocused);
        var (move, to) = SectionRows.FocusHandoff([.. rows.Select(r => r.Key)], keys, focused?.Key);
        if (move && focused is not null)
        {
            Control target = to is not null ? rows.First(r => r.Key == to).Remove : add;
            MoveFocusBeforeHiding(focused.Remove, false, target);
        }

        foreach (var gone in rows.Where(r => !keys.Contains(r.Key)).ToList())
        {
            body.Children.Remove(gone.Panel);
            rows.Remove(gone);
        }

        for (var i = 0; i < dirs.Count; i++)
        {
            var row = rows.FirstOrDefault(r => r.Key == keys[i]) ?? NewFolderRow(store, section, keys[i], dirs[i]);
            if (body.Children.IndexOf(row.Panel) != i)
            {
                body.Children.Remove(row.Panel);
                body.Children.Insert(i, row.Panel);
            }

            if (rejected.TryGetValue(i, out var reason))
            {
                row.Why.Text = reason;
                row.Why.Visibility = Visibility.Visible;
            }
            else
            {
                row.Why.Visibility = Visibility.Collapsed;
            }

            var dir = dirs[i];
            // Off the UI thread: a stat on a stalled network drive can block.
            // Only a path the registries accept is stat-ed (MayCheckExists):
            // never a UNC/WSL, rooted or drive-relative one, which already
            // shows its refusal reason.
            _ = Task.Run(() => !list.MayCheckExists(dir) || Directory.Exists(dir)).ContinueWith(
                exists =>
                {
                    if (exists.IsCompletedSuccessfully)
                    {
                        DispatcherQueue.TryEnqueue(() =>
                            row.Missing.Visibility = exists.Result ? Visibility.Collapsed : Visibility.Visible);
                    }
                },
                TaskScheduler.Default);
        }

        noticeText.Text = list.Notice ?? "";
        noticeText.Visibility = list.Notice is null ? Visibility.Collapsed : Visibility.Visible;
        section.Footer.Text = string.Join('\n', list.Footer(dirs));
        section.Footer.Visibility = section.Footer.Text.Length == 0 ? Visibility.Collapsed : Visibility.Visible;
    }

    private FolderRow NewFolderRow(SettingsStore store, FolderSection section, string key, string dir)
    {
        var list = section.Spec;
        var grid = new Grid { ColumnSpacing = 6 };
        grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        grid.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        grid.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });

        var path = Ui.Text(dir, 12);
        path.TextTrimming = TextTrimming.CharacterEllipsis;
        path.VerticalAlignment = VerticalAlignment.Center;
        ToolTipService.SetToolTip(path, dir);
        grid.Children.Add(path);

        var missing = new FontIcon
        {
            Glyph = "\uE7BA", // Warning
            FontSize = 12,
            Foreground = Ui.BrushFromHex(DashboardView.PaceOrange),
            Visibility = Visibility.Collapsed,
            VerticalAlignment = VerticalAlignment.Center,
        };
        ToolTipService.SetToolTip(missing, ClaudeAccountsCopy.Missing.Localized());
        Grid.SetColumn(missing, 1);
        grid.Children.Add(missing);

        var remove = new Button
        {
            Content = ClaudeAccountsCopy.Remove.Localized(),
            FontSize = 11,
            Padding = new Thickness(7, 2, 7, 3),
        };
        // Every row's button reads "Remove"; the accessible name says which.
        Microsoft.UI.Xaml.Automation.AutomationProperties.SetName(
            remove, ClaudeAccountsCopy.RemoveNamed.Localized(dir));
        remove.Click += (_, _) =>
        {
            var next = list.Load(store).ToList();
            if (next.IndexOf(dir) is var index and >= 0)
            {
                next.RemoveAt(index);
                list.Notice = null;
                list.Save(store, next);
                FillFolders(store, section);
            }
        };
        Grid.SetColumn(remove, 2);
        grid.Children.Add(remove);

        var why = Ui.Dim("", 11);
        why.Foreground = Ui.BrushFromHex(DashboardView.PaceOrange);
        why.Visibility = Visibility.Collapsed;

        var panel = new StackPanel { Spacing = 6 };
        panel.Children.Add(grid);
        panel.Children.Add(why);
        var row = new FolderRow(key, dir, panel, missing, remove, why);
        section.Rows.Add(row);
        return row;
    }

    private async Task AddFolder(SettingsStore store, FolderSection section)
    {
        var list = section.Spec;
        var picker = new Windows.Storage.Pickers.FolderPicker();
        picker.FileTypeFilter.Add("*");
        WinRT.Interop.InitializeWithWindow.Initialize(
            picker, WinRT.Interop.WindowNative.GetWindowHandle(this));
        Windows.Storage.StorageFolder? folder;
        try
        {
            folder = await picker.PickSingleFolderAsync();
        }
        catch (Exception ex)
        {
            DevLog.Write($"folderList picker failed: {ex.GetType().Name}");
            return;
        }

        if (folder?.Path is not { Length: > 0 } path)
        {
            return;
        }

        // The check is a blocking native call, so it runs off the UI thread;
        // a Remove during that await changes the list, so check again against
        // the list that will actually be saved.
        IReadOnlyList<string> dirs;
        string? refusal;
        do
        {
            dirs = list.Load(store);
            var checkedList = dirs;
            refusal = await Task.Run(() => list.Refusal(path, checkedList));
        }
        while (!list.Load(store).SequenceEqual(dirs));

        list.Notice = refusal;
        if (refusal is null)
        {
            list.Save(store, [.. dirs, path]);
        }

        FillFolders(store, section);
    }
}
