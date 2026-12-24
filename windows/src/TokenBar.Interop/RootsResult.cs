namespace TokenBar.Interop;

// Result of tb_set_claude_config_dirs / tb_set_extra_scan_paths. Indexes
// refer to the submitted list (for the scan paths, to that client's list, and
// Client names it); reasons are fixed codes (ctb.h). No path ever
// crosses back, so this is safe to log or show as is.

public sealed record RootsResult(
    int RegisteredCount,
    IReadOnlyList<RootRejection> Rejected,
    IReadOnlyList<RootRejection>? Unreadable = null);

public sealed record RootRejection(int Index, string Reason, string? Client = null);

public sealed record ClaudeConfigDirCheck(string? Reason);
