namespace TokenBar.Interop;

// Usage per project folder on this PC (`tb_projects_report`; Swift port:
// TokenBarCore/ProjectsReport.swift).

public sealed record ProjectModelEntry(string Model, string Provider, long Total, double Cost);

/// <param name="Kind">"project", "temporary" (folders the system clears by
/// itself) or "none" (the client recorded no folder).</param>
/// <param name="Path">Null for a project known only by a name.</param>
/// <param name="Worktrees">Linked worktrees counted into this project.</param>
/// <param name="WorktreeOf">The project's name, where the row is one worktree of it.</param>
public sealed record ProjectEntry(
    string Key,
    string Kind,
    string Name,
    string? Path,
    int Worktrees,
    IReadOnlyList<string> Clients,
    long Total,
    double Cost,
    int Messages,
    IReadOnlyList<ProjectModelEntry> Models,
    string? WorktreeOf = null)
{
    public string Title => WorktreeOf is { } project ? $"{project} / {Name}" : Name;

    public bool IsProject => Kind == "project";
}

public sealed record ProjectsReport(IReadOnlyList<ProjectEntry> Entries);
