using TokenBar.App;

namespace TokenBar.Core.Tests;

// The dashboard replaces a whole part of itself on every draw. These are the
// orders of draws in which the keyboard focus was lost or went to a control the
// user did not choose.
public class KeptFocusTests
{
    private const int Keyboard = 2;
    private const int Pointer = 1;

    /// <summary>One draw: what has the focus before it, and which keys the new
    /// controls have. Returns the key that will take the focus.</summary>
    private static string? Draw(
        KeptFocus<int> focus, DrawnPart part, string? focused, params string[] keys)
    {
        focus.BeginDraw(part, focused is null ? null : (focused, Keyboard));
        var heir = keys.Where(key => focus.Claim(part, key) is not null).ToList();
        focus.EndDraw();
        return heir.SingleOrDefault();
    }

    [Fact]
    public void TheControlWithTheSameKeyTakesTheFocusInTheSameState()
    {
        var focus = new KeptFocus<int>();
        focus.BeginDraw(DrawnPart.Page, ("chart cost", Pointer));
        Assert.Null(focus.Claim(DrawnPart.Page, "chart tokens"));
        Assert.Equal(Pointer, focus.Claim(DrawnPart.Page, "chart cost"));
    }

    [Fact]
    public void ASecondDrawBeforeTheFirstIsLoadedDoesNotTakeTheParkedFocus()
    {
        var focus = new KeptFocus<int>();
        Assert.Equal("b", Draw(focus, DrawnPart.Page, "b", "a", "b"));
        // "b" is not loaded yet; the system parked the focus on "a".
        Assert.Equal("b", Draw(focus, DrawnPart.Page, "a", "a", "b"));
    }

    [Fact]
    public void AfterTheHandoverTheNextFocusIsTheUsersChoice()
    {
        var focus = new KeptFocus<int>();
        Assert.Equal("b", Draw(focus, DrawnPart.Page, "b", "a", "b"));
        focus.Arrived();
        Assert.Equal("a", Draw(focus, DrawnPart.Page, "a", "a", "b"));
    }

    [Fact]
    public void AKeyThatIsNotDrawnAgainIsForgotten()
    {
        var focus = new KeptFocus<int>();
        Assert.Null(Draw(focus, DrawnPart.Page, "gone", "a", "b"));
        Assert.Null(Draw(focus, DrawnPart.Page, null, "a", "b", "gone"));
        Assert.Equal("a", Draw(focus, DrawnPart.Page, "a", "a", "b"));
    }

    [Fact]
    public void AClientTabKeepsTheFocusThroughThePageDrawThatFollowsIt()
    {
        var focus = new KeptFocus<int>();
        Assert.Equal("client codex", Draw(focus, DrawnPart.ClientTabs, "client codex", "client claude", "client codex"));
        // The page of that client is drawn at once; the focus is parked on a pill.
        Assert.Null(Draw(focus, DrawnPart.Page, "chart cost", "chart cost"));
        // A refresh draws it again before the tab is loaded.
        Assert.Null(Draw(focus, DrawnPart.Page, "chart cost", "chart cost"));
        // And the tabs themselves.
        Assert.Equal("client codex", Draw(focus, DrawnPart.ClientTabs, "chart cost", "client claude", "client codex"));
    }

    [Fact]
    public void TheFocusOfAPartThatIsNotDrawnIsLeftAlone()
    {
        var focus = new KeptFocus<int>();
        Assert.Null(Draw(focus, DrawnPart.Page, "client codex", "chart cost"));
        Assert.Equal("chart cost", Draw(focus, DrawnPart.Page, "chart cost", "chart cost"));
    }
}
