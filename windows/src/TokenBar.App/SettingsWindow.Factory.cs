using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using TokenBar.Core;
// TokenBar.Core.Grid collides with the XAML Grid (as in SettingsWindow.cs).
using Grid = Microsoft.UI.Xaml.Controls.Grid;

namespace TokenBar.App;

// Accounts page → "Factory" (macOS SettingsPanel factoryAPIKeySection): the API
// key the Droid quota card reads. FactoryKey does everything; this draws it.
public sealed partial class SettingsWindow
{
    private bool _factorySubscribed;
    private FactorySection? _factory;

    /// <summary>One page build's controls. Built once and updated in place; a
    /// Rebuild() makes a new set, and a handler of an older one touches only
    /// its own.</summary>
    private sealed class FactorySection
    {
        public StackPanel Body { get; } = new() { Spacing = 6 };
        public Grid Entry { get; } = KeyRow();
        public PasswordBox Input { get; } = new()
        {
            // Masked, with no reveal button: the key can act as the account.
            PasswordRevealMode = PasswordRevealMode.Hidden,
            FontSize = 12,
            PlaceholderText = FactoryKey.Copy.Placeholder.Localized(),
        };
        public Button Save { get; } = SmallButton(FactoryKey.Copy.Save);
        public TextBlock Malformed { get; } = Hint(FactoryKey.Copy.Malformed.Localized());
        public Grid Stored { get; } = KeyRow();
        public Button Remove { get; } = SmallButton(FactoryKey.Copy.Remove);
        public TextBlock Message { get; } = Hint("");

        private static Grid KeyRow()
        {
            var row = new Grid { ColumnSpacing = 6 };
            row.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
            row.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
            return row;
        }
    }

    private StackPanel BuildFactoryKey()
    {
        var key = FactoryKey.Shared;
        var section = _factory = new FactorySection();

        AutomationProperties.SetName(section.Input, FactoryKey.Copy.Placeholder.Localized());
        section.Input.PasswordChanged += (_, _) => FillFactoryKey(section);
        section.Input.KeyDown += (_, e) =>
        {
            if (e.Key == Windows.System.VirtualKey.Enter && !e.KeyStatus.WasKeyDown)
            {
                e.Handled = true;
                SaveFactoryKey(section);
            }
        };
        section.Save.Click += (_, _) => SaveFactoryKey(section);
        Grid.SetColumn(section.Save, 1);
        section.Entry.Children.Add(section.Input);
        section.Entry.Children.Add(section.Save);

        var saved = Ui.Text(FactoryKey.Copy.Saved.Localized(), 12);
        saved.VerticalAlignment = VerticalAlignment.Center;
        // "Remove" alone does not say of what.
        AutomationProperties.SetName(
            section.Remove, $"{FactoryKey.Copy.Header} \u2014 {FactoryKey.Copy.Remove.Localized()}");
        section.Remove.Click += (_, _) => _ = key.Remove();
        Grid.SetColumn(section.Remove, 1);
        section.Stored.Children.Add(saved);
        section.Stored.Children.Add(section.Remove);

        // The pressed button keeps keyboard focus while the call runs.
        section.Save.AllowFocusWhenDisabled = true;
        section.Remove.AllowFocusWhenDisabled = true;
        SwallowKeyRepeat(section.Save);
        SwallowKeyRepeat(section.Remove);

        section.Body.Children.Add(section.Entry);
        section.Body.Children.Add(section.Malformed);
        section.Body.Children.Add(section.Stored);
        section.Body.Children.Add(section.Message);

        if (!_factorySubscribed)
        {
            // The window is hidden, never closed, so one subscription lives as
            // long as the app.
            _factorySubscribed = true;
            key.Changed += () => DispatcherQueue.TryEnqueue(() =>
            {
                if (_factory is { } current)
                {
                    FillFactoryKey(current);
                }
            });
        }

        FillFactoryKey(section);
        _ = key.Reload();
        return section.Body;
    }

    private static async void SaveFactoryKey(FactorySection section)
    {
        try
        {
            await FactoryKey.Shared.SaveTyped(section.Input.Password, () => section.Input.Password = "");
        }
        catch (Exception ex)
        {
            // async void: nothing may escape to the dispatcher. The type only.
            DevLog.Write($"factory-key: save failed: {ex.GetType().Name}");
        }
    }

    private void FillFactoryKey(FactorySection section)
    {
        var key = FactoryKey.Shared;
        var typed = section.Input.Password;
        var wellFormed = FactoryKey.IsWellFormed(typed);
        section.Save.IsEnabled = !key.Busy && wellFormed;
        section.Remove.IsEnabled = !key.Busy;

        var stored = key.Status == FactoryKey.KeyStatus.Present;
        // The row that stays is shown before focus is handed to it.
        Show(stored ? section.Stored : section.Entry, true);
        MoveFocusBeforeHiding(section.Input, !stored, section.Remove);
        MoveFocusBeforeHiding(section.Save, !stored, section.Remove);
        MoveFocusBeforeHiding(section.Remove, stored, section.Input);
        Show(stored ? section.Entry : section.Stored, false);

        ShowLine(section, section.Malformed, !stored && typed.Length > 0 && !wellFormed);
        section.Message.Text = key.Message?.Localized() ?? "";
        ShowLine(section, section.Message, key.Message is not null);
    }

    /// <summary>Factory is the page's last section, so a line that appears under
    /// its field is below the edge of the window: scroll to it. Only while the
    /// focus is in the section, so opening the page never scrolls it.</summary>
    private static void ShowLine(FactorySection section, TextBlock line, bool visible)
    {
        var appears = visible && line.Visibility != Visibility.Visible;
        Show(line, visible);
        if (appears && new Control[] { section.Input, section.Save, section.Remove }
                .Any(control => control.FocusState != FocusState.Unfocused))
        {
            line.UpdateLayout();
            line.StartBringIntoView();
        }
    }
}
