using TokenBar.Interop;

namespace TokenBar.App;

/// <summary>
/// Keeps a complete snapshot on screen while a refresh of the same query is
/// assembled beside it, so costs do not read "Checking" at every refresh. Pure
/// so tests drive the same calls <c>DashboardModel</c> makes.
/// <para>
/// A request is held from <see cref="Begin"/> until one of the other three
/// calls returns what to put on screen, exactly once: as soon as an
/// authoritative graph and the request's model report are both in, or, if that
/// never happens, when both the graph pipeline and the model fetch have ended.
/// Calls for any other request change nothing. The held pieces are only the
/// graph and the report: everything else on the snapshot keeps updating in
/// place.
/// </para>
/// <para>
/// Forced requests supersede the running one. So that they cannot keep the
/// screen from ever changing, a hold survives one such takeover, not two.
/// </para>
/// </summary>
public sealed class RefreshHold
{
    /// <summary>What a held request delivered. <paramref name="Graph"/> is
    /// null when its pipeline ended without publishing one.</summary>
    public sealed record Arrived(
        GraphRequestId RequestId,
        UsagePayload? Graph,
        bool Authoritative,
        ModelReport? Models)
    {
        /// <summary>The same transitions an unheld request goes through, in one
        /// step. With no graph the shown cost authority is revoked: the figures
        /// on screen are old and nothing newer came.</summary>
        public ModelsLineage Onto(ModelsLineage shown)
        {
            var begun = shown.Begin(RequestId);
            return Graph is null ? begun : begun.Publish(RequestId, Models, Authoritative);
        }
    }

    private Arrived? _arrived;
    private bool _tookOver;
    private bool _modelEnded;
    private bool _pipelineEnded;

    public bool Holds(GraphRequestId id) => _arrived?.RequestId == id;

    /// <summary>A request of the shown query began. It is held only if what is
    /// on screen is complete; an older held request is forgotten. A second
    /// takeover in a row without a release is not held, so that request shows
    /// its graphs as they come.</summary>
    public void Begin(GraphRequestId id, bool shownComplete)
    {
        if (Holds(id))
        {
            return;
        }

        var again = _arrived is not null && _tookOver;
        _tookOver = _arrived is not null;
        _arrived = shownComplete && !again ? new Arrived(id, null, false, null) : null;
        _modelEnded = false;
        _pipelineEnded = false;
    }

    public void Drop() => _arrived = null;

    public Arrived? Graph(GraphRequestId id, UsagePayload graph, bool authoritative)
    {
        if (!Holds(id))
        {
            return null;
        }

        _arrived = _arrived! with { Graph = graph, Authoritative = authoritative };
        return Release();
    }

    /// <summary>The model fetch ended; a null report means it failed.</summary>
    public Arrived? Model(GraphRequestId id, ModelReport? report)
    {
        if (!Holds(id))
        {
            return null;
        }

        _arrived = _arrived! with { Models = report };
        _modelEnded = true;
        return Release();
    }

    /// <summary>The graph pipeline ended: no further graph will arrive.</summary>
    public Arrived? PipelineEnded(GraphRequestId id)
    {
        if (!Holds(id))
        {
            return null;
        }

        _pipelineEnded = true;
        return Release();
    }

    private Arrived? Release()
    {
        var arrived = _arrived!;
        var complete = arrived is { Graph: not null, Authoritative: true, Models: not null };
        // With no graph no model fetch was started, so there is none to wait for.
        if (!complete && !(_pipelineEnded && (arrived.Graph is null || _modelEnded)))
        {
            return null;
        }

        _arrived = null;
        return arrived;
    }
}
