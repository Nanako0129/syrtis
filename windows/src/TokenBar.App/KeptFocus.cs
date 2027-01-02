namespace TokenBar.App;

/// <summary>A part of the dashboard that is drawn as a whole.</summary>
internal enum DrawnPart
{
    ClientTabs,
    Page,
}

/// <summary>Carries the keyboard focus over a draw. Drawing a part replaces all
/// of its controls, so the one that had the focus is gone; the new one with the
/// same key takes it over once it is loaded.</summary>
internal sealed class KeptFocus<TState>
    where TState : struct
{
    private (string Key, TState State)? _kept;
    private DrawnPart? _heirIn; // where the control is that will take the focus

    /// <summary>Call before a part is drawn, with the key of the control that has
    /// the focus now. While an heir is drawn but not loaded, the focus is only
    /// parked on some other control, so that one does not count.</summary>
    public void BeginDraw(DrawnPart part, (string Key, TState State)? focused)
    {
        if (_heirIn == part)
        {
            _heirIn = null; // replaced by this draw too
        }

        _kept ??= focused;
    }

    /// <summary>The state to focus the new control with, or null when it is not
    /// the one.</summary>
    public TState? Claim(DrawnPart part, string key)
    {
        if (_kept is not { } kept || kept.Key != key)
        {
            return null;
        }

        _heirIn = part;
        return kept.State;
    }

    /// <summary>Call after a part is drawn: a key that no control has is
    /// forgotten.</summary>
    public void EndDraw()
    {
        if (_heirIn is null)
        {
            _kept = null;
        }
    }

    /// <summary>The heir is loaded and takes the focus.</summary>
    public void Arrived()
    {
        _kept = null;
        _heirIn = null;
    }
}
