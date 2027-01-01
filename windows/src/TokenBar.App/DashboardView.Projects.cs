using Microsoft.UI;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using TokenBar.Core;
using TokenBar.Interop;

// TokenBar.Core also has a Grid (the year grid); this file means the XAML one.
using Grid = Microsoft.UI.Xaml.Controls.Grid;

namespace TokenBar.App;

// The Projects lens (macOS ProjectsView): what each project folder used. One row
// per project, opened for its folder and its models.
public sealed partial class DashboardView
{
    /// <summary>Of a row's second line and of what an opened row shows: past the
    /// chevron (10) and its gap (6).</summary>
    private const double ProjectIndent = 16;

    private UIElement BuildProjects(DashboardModel.Snapshot snapshot)
    {
        var authoritative = snapshot.CostAuthoritative;
        var content = new StackPanel { Spacing = 10 };
        content.Children.Add(Ui.Row(ProjectsRangePills(), SplitWorktrees()));
        if (snapshot.Projects is not { } report)
        {
            content.Children.Add(Ui.Dim((snapshot.ProjectsOutcome == WindowEquivalence.FetchOutcome.Failed
                ? "Project usage could not be read. It will be retried."
                : "Loading project data…").Localized()));
            return Ui.Card(ProjectsLens.Title(authoritative), content);
        }

        var listed = ProjectsLens.List(report, authoritative);
        if (report.Entries.Count == 0)
        {
            content.Children.Add(Ui.Dim("No usage in this range".Localized()));
        }

        var colors = SliceColors(snapshot);
        foreach (var entry in listed.Projects.Take(_allProjects ? int.MaxValue : ProjectsLens.FirstProjects))
        {
            content.Children.Add(ProjectRow(entry, listed, colors, authoritative));
        }

        var rest = listed.Projects.Skip(ProjectsLens.FirstProjects).ToList();
        if (!_allProjects && rest.Count > 0)
        {
            var label = "Show {0} more".Localized(rest.Count);
            content.Children.Add(PlainButton(
                ProjectSumRow(Ui.Dim(label, 10), ProjectsLens.Sum(rest), authoritative), label, string.Empty,
                () => _allProjects = true));
        }

        if (listed.Others.Count > 0)
        {
            content.Children.Add(new Border
            {
                Height = 1,
                Background = (Brush)Application.Current.Resources["DividerStrokeColorDefaultBrush"],
            });
            foreach (var entry in listed.Others)
            {
                content.Children.Add(ProjectSumRow(
                    Ui.Dim(ProjectsLens.OtherName(entry), 10), (entry.Total, entry.Cost), authoritative));
            }
        }

        return Ui.Card(
            ProjectsLens.Title(authoritative), content,
            ProjectsLens.Header(report, listed, authoritative, _model?.SplitWorktrees == true));
    }

    private StackPanel ProjectsRangePills()
    {
        var row = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 2 };
        foreach (var range in Enum.GetValues<ProjectsRange>())
        {
            var pill = LensPill(ProjectsLens.Label(range, _model?.Year), _model?.ProjectsRange == range);
            pill.Click += (_, _) =>
            {
                if (_model?.ProjectsRange != range)
                {
                    AskForProjects(range, _model?.SplitWorktrees == true);
                }
            };
            KeepsFocus(pill, $"range {range}");
            row.Children.Add(pill);
        }

        return row;
    }

    private CheckBox SplitWorktrees()
    {
        var check = new CheckBox
        {
            Content = Ui.Dim("Split worktrees".Localized(), 10),
            IsChecked = _model?.SplitWorktrees == true,
            MinWidth = 0,
            MinHeight = 0,
            Padding = new Thickness(6, 0, 0, 0),
            VerticalAlignment = VerticalAlignment.Center,
            VerticalContentAlignment = VerticalAlignment.Center,
        };
        check.Click += (_, _) => AskForProjects(_model?.ProjectsRange ?? default, check.IsChecked == true);
        KeepsFocus(check, "split");
        return check;
    }

    private void AskForProjects(ProjectsRange range, bool splitWorktrees)
    {
        _model?.SetProjects(range, splitWorktrees);
        // The answer is published later; until then the rows of what was asked
        // before would stand under the new choice.
        _snapshot = _snapshot! with { Projects = null, ProjectsAttempted = false };
        RenderContent(animated: false);
    }

    private StackPanel ProjectRow(
        ProjectEntry entry, ProjectsLens.Listed listed, ModelColorMap colors, bool authoritative)
    {
        var open = _openProject == entry.Key;
        var head = new StackPanel { Spacing = 4 };
        head.Children.Add(ProjectSumRow(ProjectName(entry, open), (entry.Total, entry.Cost), authoritative, 11));

        var share = Ui.Text(ProjectsLens.Share(entry, listed, authoritative), 10, 0.5);
        share.MinWidth = 36;
        share.TextAlignment = TextAlignment.Right;
        var bar = Ui.ShareBar(ProjectsLens.Measure(entry, authoritative) / listed.Scale, "#3b82f6");
        bar.VerticalAlignment = VerticalAlignment.Center;
        var barRow = Ui.Row(bar, share);
        barRow.Margin = new Thickness(ProjectIndent, 0, 0, 0);
        head.Children.Add(barRow);
        var block = new StackPanel { Spacing = 4 };
        block.Children.Add(PlainButton(
            head, entry.Title, entry.Key, () => _openProject = open ? null : entry.Key));
        if (open)
        {
            block.Children.Add(ProjectDetails(entry, colors, authoritative));
        }

        return block;
    }

    /// <summary>A whole row as a button, so the keyboard and a screen reader
    /// reach it. Its hover fill extends past the text; the margin takes that
    /// back, so the row stays where a plain one would be.</summary>
    private Button PlainButton(UIElement content, string name, string key, Action change)
    {
        var button = new Button
        {
            Content = content,
            Background = new SolidColorBrush(Colors.Transparent),
            BorderThickness = new Thickness(0),
            Padding = new Thickness(4, 2, 4, 2),
            Margin = new Thickness(-4, -2, -4, -2),
            HorizontalAlignment = HorizontalAlignment.Stretch,
            HorizontalContentAlignment = HorizontalAlignment.Stretch,
        };
        Microsoft.UI.Xaml.Automation.AutomationProperties.SetName(button, name);
        KeepsFocus(button, $"row {key}");
        button.Click += (_, _) =>
        {
            change();
            RenderContent(animated: false);
        };
        return button;
    }

    private sealed record FocusKey(string Value);

    /// <summary>Every draw replaces the whole page, after a click and after each
    /// refresh, and the keyboard focus would go to some other button. The control
    /// drawn with the same key takes it over.</summary>
    private void KeepsFocus(Control control, string key)
    {
        control.Tag = new FocusKey(key);
        if (_keptFocus is not { } kept || kept.Key != key)
        {
            return;
        }

        _keptFocusClaimed = true;
        void Refocus(object sender, RoutedEventArgs e)
        {
            control.Loaded -= Refocus;
            _keptFocus = null;
            _ = control.Focus(kept.State);
        }

        control.Loaded += Refocus;
    }

    /// <summary>Before a draw: note which control has the focus. While the last
    /// one is drawn but not loaded, the focus is only parked on another control,
    /// so that one is not asked.</summary>
    private void TakeKeptFocus()
    {
        _keptFocusClaimed = false;
        if (_keptFocus is null
            && ContentHost.XamlRoot is { } root
            && FocusManager.GetFocusedElement(root) is Control { Tag: FocusKey key } control
            && control.FocusState != FocusState.Unfocused)
        {
            _keptFocus = (key.Value, control.FocusState);
        }
    }

    /// <summary>Chevron, name and the clients, most tokens first. The name trims
    /// and the icons stay beside it.</summary>
    private static Grid ProjectName(ProjectEntry entry, bool open)
    {
        var name = new Grid
        {
            ColumnSpacing = 6,
            HorizontalAlignment = HorizontalAlignment.Left,
            VerticalAlignment = VerticalAlignment.Center,
        };
        name.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(10) });
        name.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        name.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        name.Children.Add(new FontIcon
        {
            Glyph = open ? "\uE70D" : "\uE76C", // ChevronDown, ChevronRight
            FontSize = 8,
            Opacity = 0.5,
        });
        var text = Ui.MiddleText(entry.Title, 11);
        Grid.SetColumn(text, 1);
        name.Children.Add(text);
        var icons = new StackPanel
        {
            Orientation = Orientation.Horizontal,
            Spacing = 3,
            VerticalAlignment = VerticalAlignment.Center,
        };
        foreach (var client in entry.Clients.Take(ProjectsLens.MostClients))
        {
            icons.Children.Add(AgentIcon.Create(client, 12));
        }

        Grid.SetColumn(icons, 2);
        name.Children.Add(icons);
        return name;
    }

    private static StackPanel ProjectDetails(ProjectEntry entry, ModelColorMap colors, bool authoritative)
    {
        var details = new StackPanel { Spacing = 4, Margin = new Thickness(ProjectIndent, 2, 0, 4) };
        var counts = "{0} msgs".Localized(entry.Messages);
        if (entry.Worktrees > 0)
        {
            counts = (entry.Worktrees == 1 ? "{0} worktree" : "{0} worktrees").Localized(entry.Worktrees)
                + " · " + counts;
        }

        // With the separator the user knows, unless the record is from another
        // system (WSL, or a synced folder).
        var path = entry.Path ?? "";
        if (path.StartsWith("//", StringComparison.Ordinal) || path.IndexOf(':') == 1)
        {
            path = path.Replace('/', '\\');
        }

        var where = Ui.MiddleText(path, 10, 0.5);
        if (path.Length > 0)
        {
            HoverTip.Attach(where, () => path);
        }

        details.Children.Add(Ui.Row(where, Ui.Text(counts, 10, 0.5)));
        foreach (var model in entry.Models.Take(ProjectsLens.FirstModels))
        {
            details.Children.Add(ProjectSumRow(
                ProjectModelName(model.Model, colors.Color(model.Provider, model.Model)),
                (model.Total, model.Cost), authoritative));
        }

        var rest = entry.Models.Skip(ProjectsLens.FirstModels).ToList();
        if (rest.Count > 0)
        {
            details.Children.Add(ProjectSumRow(
                ProjectModelName(
                    (rest.Count == 1 ? "{0} other model" : "{0} other models").Localized(rest.Count), "#8e8e93"),
                ProjectsLens.Sum(rest), authoritative));
        }

        return details;
    }

    private static Grid ProjectModelName(string model, string color)
    {
        var name = new Grid { ColumnSpacing = 6 };
        name.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        name.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        name.Children.Add(Ui.Disc(color, 6));
        var text = Ui.MiddleText(model, 10, 0.85);
        Grid.SetColumn(text, 1);
        name.Children.Add(text);
        return name;
    }

    /// <summary>Tokens and cost in two columns that line up over all rows.</summary>
    private static Grid ProjectSumRow(
        UIElement name, (long Total, double Cost) sum, bool authoritative, double size = 10)
    {
        var tokens = Ui.Text(Format.CompactTokens(sum.Total), size, 0.6);
        var cost = Ui.Text(CostSurfaceProjection.CostText(sum.Total, sum.Cost, authoritative), size, 0.9);
        cost.MinWidth = 62;
        cost.TextAlignment = TextAlignment.Right;
        var amounts = new StackPanel
        {
            Orientation = Orientation.Horizontal,
            Spacing = 6,
            VerticalAlignment = VerticalAlignment.Center,
        };
        amounts.Children.Add(tokens);
        amounts.Children.Add(cost);
        return Ui.Row(name, amounts);
    }
}
