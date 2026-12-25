using System.Text.Json;
using TokenBar.Interop;

namespace TokenBar.Core;

/// <summary>
/// Captures every Google account agy signs into, without a button press, while
/// the Settings toggle <see cref="EnabledKey"/> is on (off by default), plus
/// the manual Capture and Remove. Port of macOS <c>AntigravityAutoCapture</c>
/// (945dbcc2); Windows has no <c>"present"</c> marker, so there is no
/// "unavailable" state.
/// <para>
/// Everything here except Remove also needs the multi-account switch (Tier 3,
/// <see cref="CapturedAccountsOn"/>, macOS #605): with it off, Poll returns
/// before reading agy's marker, Capture and turning automatic capture on are
/// refused with <see cref="CapturedAccountsDisabled"/>, and
/// <see cref="IsEnabled"/> is false whatever is stored.
/// <see cref="SetCapturedAccounts"/> is that switch.
/// </para>
/// <para>
/// Trigger: before each quota fetch, <see cref="AntigravityFetch"/> awaits
/// <see cref="PrepareForFetch"/> when the toggle is on. <see cref="Poll"/>
/// reads agy's login marker (attributes only, no secret) and, when it differs
/// from the last marker attempted, runs ONE automatic capture in the core. The
/// marker is recorded before the attempt, so a failure is not retried until
/// the marker changes, the toggle is turned on again, or the user presses
/// Capture.
/// </para>
/// <para>
/// <see cref="Current"/> is the key of the account agy is signed into, bound
/// to the marker it was confirmed under; it drives <see cref="AntigravityDedup"/>
/// and is handed to the engine before every fetch (<see cref="AntigravityFetch"/>),
/// which then fills the primary card from that account's OAuth result instead
/// of running agy while the marker still holds.
/// While automatic capture is on it is cleared the moment a new marker is seen
/// (before the attempt) and on a pause, and set by a <c>captured</c> /
/// <c>unchanged</c> attempt. A successful manual Capture sets it whether or not
/// the toggle is on, when agy's marker did not change during the capture.
/// Turning the toggle off does not clear it; Remove of that account clears it.
/// Exceptions, each from work that was already running when the toggle went
/// off: a capture attempt in flight had cleared it before it started, and a
/// pre-fetch marker read in flight still clears it if it returns a new marker.
/// An attempt in flight binds only if the toggle is on when its re-read
/// returns, so turning the toggle off and on again during an attempt lets that
/// attempt bind. It is persisted (<see cref="CurrentKey"/>)
/// across relaunch.
/// </para>
/// <para>
/// One operation at a time: <see cref="Busy"/> covers the automatic attempt,
/// manual Capture and Remove, so a capture can never land between a remove's
/// Credential Manager delete and its list change. State lives under one lock;
/// native calls run on the thread pool outside it.
/// </para>
/// </summary>
public sealed class AntigravityAutoCapture
{
    /// <summary>The native calls, replaced by fakes in tests. Each throws on
    /// an error envelope (<see cref="TbCoreException"/> carrying a fixed
    /// code).</summary>
    public sealed record Io(
        Func<string> Marker,
        Func<IReadOnlyList<string>, AntigravityAutoCaptureResult> AutoCapture,
        Func<AntigravityAccount> Capture,
        Action<string> Remove,
        Func<bool> Install);

    public const string EnabledKey = "tokenbar.antigravity.autoCapture";

    /// <summary><c>{"key","marker"}</c>: a hash and a FILETIME, no secret.
    /// Safe to restore without re-reading agy's login: the engine
    /// (<c>tb_set_antigravity_binding</c>, plan E) uses the binding only while
    /// agy's live marker, read before and again after its fetch, equals the
    /// stored one, and the dedup merges only a primary that carries that same
    /// marker.</summary>
    public const string CurrentKey = "tokenbar.antigravity.currentAgy";

    /// <summary>The error code recorded for a failure that carried no core
    /// code (it maps to the generic sentence).</summary>
    public const string UnexpectedError = "unexpected";

    /// <summary><see cref="LastErrorCode"/> whenever this session's
    /// Antigravity settings do not persist (<see cref="SettingsStore.Persists"/>
    /// false: the move out of the roaming settings failed, the local file could
    /// not be read, or a save failed). While it shows, an operation that STARTS
    /// is refused: Capture, turning automatic capture on, Remove, and every
    /// automatic attempt (<see cref="IsEnabled"/> is false). Remove and an
    /// automatic attempt also check again after their own store write and stop
    /// before the irreversible call (review G1). Not covered: a save that first
    /// fails after the operation's last check and before or after its Credential
    /// Manager call. The last check is the entry check for Capture, and the
    /// re-check after the operation's own write for Remove and an automatic
    /// attempt. A save on another thread can fail in that window, for example
    /// while Capture reads agy's marker. A save can also fail after the call:
    /// the list write following a capture, or the removed-key write following a
    /// delete. Then a captured credential may have no list row after exit, or a
    /// removed key lasts only until exit.</summary>
    public const string SettingsUnavailable = "settings_unavailable";

    /// <summary>The code recorded when Remove could not take the key out of
    /// the core's registry, so the account list was not updated and nothing
    /// was deleted (review F3). A real Credential Manager delete failure
    /// records <see cref="KeychainDeleteFailed"/> instead.</summary>
    public const string AccountListUpdateFailed = "account_list_update_failed";

    /// <summary>The code recorded when the Credential Manager delete itself
    /// failed (core code <c>keychain_delete_failed</c>).</summary>
    public const string KeychainDeleteFailed = "keychain_delete_failed";

    /// <summary>The code recorded when Capture or turning automatic capture on
    /// is refused because the multi-account switch (Tier 3,
    /// <see cref="AntigravityGate.CapturedAccounts"/>) is off; the core
    /// answers the same code (ctb.h) if its own flag is off.</summary>
    public const string CapturedAccountsDisabled = "captured_accounts_disabled";

    /// <summary>The live instance for this process; set once at launch.</summary>
    public static AntigravityAutoCapture? Shared { get; set; }

    private readonly object _gate = new();
    private readonly Io _io;
    private readonly SettingsStore _store;
    private readonly Action<string> _log;
    private readonly TimeSpan _markerTimeout;
    private readonly TimeSpan _attemptWait;
    private string? _lastAttemptedMarker;
    private string? _currentKey;
    private string? _currentMarker;
    private string? _errorCode;
    private bool _busy;
    private bool _checking;
    private bool _pollAgain;
    private bool _paused;

    /// <summary>Raised after Busy, Paused or the error changes (Settings
    /// redraws). On any thread; handlers must not block.</summary>
    public event Action? StateChanged;

    /// <summary>How long a marker read may take before this poll treats it
    /// as "no marker" (macOS AGY_MARKER_TIMEOUT, 3 s). The read is one
    /// CredReadW of agy's entry and normally takes milliseconds; the bound
    /// keeps a stalled Credential Manager from holding the shared quota fetch.
    /// A timed-out read keeps its thread-pool thread until it returns.</summary>
    public static readonly TimeSpan MarkerTimeout = TimeSpan.FromSeconds(3);

    /// <summary>How long a quota fetch waits for the capture attempt before it
    /// (macOS <c>antigravityAttemptWait</c>). Longer means the attempt is asking
    /// Google, and the fetch goes on unbound.</summary>
    public static readonly TimeSpan AttemptWait = TimeSpan.FromSeconds(3);

    public AntigravityAutoCapture(
        Io io, SettingsStore store, Action<string>? log = null, TimeSpan? markerTimeout = null,
        TimeSpan? attemptWait = null)
    {
        _io = io;
        _store = store;
        _log = log ?? (_ => { });
        _markerTimeout = markerTimeout ?? MarkerTimeout;
        _attemptWait = attemptWait ?? AttemptWait;
        if (ParseBinding(store.GetString(CurrentKey)) is { } binding)
        {
            _currentKey = binding.Key;
            _currentMarker = binding.Marker;
        }

        // Only a redraw: the code is derived (LastErrorCode). Posted, not run
        // inline: the failing save can run on a thread that holds _gate
        // (review G3).
        store.PersistsLost += () => _ = Task.Run(() => Notify(false));
    }

    /// <summary>A stored <see cref="CurrentKey"/> value: its key and marker,
    /// both non-empty; null when absent or unreadable (then there is no
    /// binding, exactly as if none was stored).</summary>
    internal static (string Key, string Marker)? ParseBinding(string? raw)
    {
        if (string.IsNullOrEmpty(raw))
        {
            return null;
        }

        try
        {
            return JsonSerializer.Deserialize<Dictionary<string, string>>(raw) is { } stored
                && stored.TryGetValue("key", out var key)
                && stored.TryGetValue("marker", out var marker)
                && !string.IsNullOrEmpty(key)
                && !string.IsNullOrEmpty(marker)
                    ? (key, marker)
                    : null;
        }
        catch (JsonException)
        {
            return null;
        }
    }

    /// <summary>The multi-account switch (Tier 3), read from this object's
    /// own store (the local Antigravity store Settings writes). Off: no
    /// marker read, no capture, no binding handed to the engine, no dedup
    /// (<see cref="AntigravityFetch"/>); Remove stays available.</summary>
    public bool CapturedAccountsOn => AntigravityGate.CapturedAccounts.IsOn(_store);

    /// <summary>The automatic-capture choice as stored, whatever the
    /// multi-account switch says. It decides whether Remove lists the key
    /// (with the switch off automatic capture is only paused, and resumes
    /// when the switch comes back on) and what the Settings switch shows.</summary>
    public bool StoredChoice => _store.GetBool(EnabledKey, false);

    /// <summary>What the automatic-capture switch in Settings shows: the
    /// effective state while the multi-account switch is on, the stored
    /// choice while it is off (security review P2-4: the user can then still
    /// turn a stored "on" off, through <see cref="SetEnabled"/>, but cannot
    /// turn it on: <see cref="TurnOn"/> refuses).</summary>
    public bool ToggleShowsOn => CapturedAccountsOn ? IsEnabled : StoredChoice;

    /// <summary>Automatic capture in effect: the multi-account switch and the
    /// stored choice, read as off while the settings do not persist (review
    /// R1). Poll's commit point checks it before an attempt (Poll then checks
    /// <see cref="SettingsStore.Persists"/> once more after its binding write,
    /// G1), and the fetch checks it before <see cref="PrepareForFetch"/>.</summary>
    public bool IsEnabled => _store.Persists && CapturedAccountsOn && StoredChoice;

    public bool Busy { get { lock (_gate) { return _busy; } } }

    public bool Paused { get { lock (_gate) { return _paused; } } }

    /// <summary>The fixed code of the last manual Capture or Remove that
    /// failed, or <see cref="SettingsUnavailable"/> whenever the settings do
    /// not persist (derived, review G2); shown only through the sentence map,
    /// never raw.</summary>
    public string? LastErrorCode { get { lock (_gate) { return _store.Persists ? _errorCode : SettingsUnavailable; } } }

    public string? LastAttemptedMarker { get { lock (_gate) { return _lastAttemptedMarker; } } }

    /// <summary>agy's current account and the marker it was confirmed under.</summary>
    public (string? Key, string? Marker) Current { get { lock (_gate) { return (_currentKey, _currentMarker); } } }

    /// <summary>One check, from a quota fetch or right after the toggle turns
    /// on. It starts a capture only if automatic capture is on when it commits
    /// (checked under the lock after its marker read, before Busy is set or the
    /// core is called), and refuses to overlap and to run while paused. A poll
    /// refused because something is running is owed, and runs when that work
    /// ends.</summary>
    public async Task Poll(string? known = null)
    {
        // Security review P3-1: with the multi-account switch off nothing is
        // read, not even agy's marker (the commit point below would refuse
        // anyway, but only after the read).
        if (!CapturedAccountsOn)
        {
            return;
        }

        var marker = known;
        lock (_gate)
        {
            if (_paused)
            {
                return;
            }

            if (_busy || _checking)
            {
                _pollAgain = true;
                return;
            }

            // The marker check alone is not Busy: Settings shows "Capturing…"
            // only for an actual capture.
            if (marker is null)
            {
                _checking = true;
            }
        }

        if (marker is null)
        {
            try
            {
                marker = await TryMarker().ConfigureAwait(false);
            }
            finally
            {
                lock (_gate)
                {
                    _checking = false;
                }
            }
        }

        bool changed;
        lock (_gate)
        {
            // The commit point every capture passes (PrepareForFetch's poll,
            // SetEnabled(true), ManualCapture's resume, an owed poll): with
            // the toggle off it starts nothing, checked under the gate after
            // the marker read, so turning automatic capture off during that
            // read (up to the marker timeout) cannot let a capture run.
            if (!IsEnabled)
            {
                return;
            }

            if (marker is null || marker == _lastAttemptedMarker || _busy)
            {
                changed = false;
                marker = null;
            }
            else
            {
                _busy = true;
                // Both before the attempt: the old key may not be agy's account
                // any more, and a failed attempt must not be retried for this
                // marker.
                changed = ClearCurrentLocked();
                _lastAttemptedMarker = marker;
                // Review G1: that binding write may have been the save that
                // failed; then no attempt starts (its row could not be saved).
                if (!_store.Persists)
                {
                    _busy = false;
                    marker = null;
                }
            }
        }

        if (marker is null)
        {
            if (changed)
            {
                Notify(true);
            }

            await PollIfOwed().ConfigureAwait(false);
            return;
        }

        var cleared = changed;
        changed = false;
        try
        {
            Notify(cleared);
            var removed = AntigravityAccounts.RemovedKeys(_store);
            AntigravityAutoCaptureResult? outcome = null;
            string? code = null;
            try
            {
                outcome = await Task.Run(() => _io.AutoCapture(removed)).ConfigureAwait(false);
            }
            catch (Exception ex)
            {
                code = CodeOf(ex);
                // Only the fixed code: the message may be free text (S2 G3).
                _log($"antigravity auto-capture failed: {code}");
            }

            if (outcome is { Status: ("captured" or "unchanged") and var status, Key: { } key, Label: { } label })
            {
                AntigravityAccounts.Mutate(_store, _io.Install, accounts =>
                    // `unchanged` keeps a label already listed; only a fresh
                    // capture refreshes it.
                    status == "unchanged" && accounts.Any(a => a.Key == key)
                        ? accounts
                        : AntigravityAccounts.Adding(new AntigravityAccount(key, label), accounts));
                if (IsEnabled)
                {
                    // Bound only if agy's marker did not move during the
                    // attempt, as ManualCapture: the key is the account agy
                    // was signed into when the core read it, and a sign-in
                    // that landed meanwhile would label the next login's card
                    // with this one's email. macOS binds the same
                    // way (only when the re-read marker is unchanged).
                    // - Moved (a different marker): left unbound; the next
                    //   fetch sees the new marker and attempts again.
                    // - Unreadable (the re-read failed or timed out): left
                    //   unbound and the attempted marker is forgotten, so the
                    //   next fetch retries this marker instead of waiting for
                    //   agy's login to change. The core answers `unchanged`
                    //   with no Google request and no write while its stored
                    //   refresh token equals agy's; if Google ever rotated it
                    //   at capture, each retry is a full refresh plus a write
                    //   (rotation has not been observed).
                    var after = await TryMarker().ConfigureAwait(false);
                    lock (_gate)
                    {
                        // Checked again after the re-read (up to the marker
                        // timeout): off now, nothing is bound or persisted and
                        // the retry is not armed; the account stays listed
                        // (macOS 215df805).
                        if (IsEnabled)
                        {
                            if (after == marker)
                            {
                                changed = SetCurrentLocked(key, marker);
                            }
                            else if (after is null)
                            {
                                _lastAttemptedMarker = null;
                            }
                        }
                    }
                }
            }
            else if (code == "paused")
            {
                lock (_gate)
                {
                    _paused = true;
                    changed = ClearCurrentLocked();
                }
            }
        }
        finally
        {
            lock (_gate)
            {
                _busy = false;
            }
        }

        Notify(changed);
        await PollIfOwed().ConfigureAwait(false);
    }

    /// <summary>What the quota fetch runs before it reads <see cref="Current"/>:
    /// <see cref="PrepareForFetch"/>, then the attempt that started, up to
    /// <see cref="AttemptWait"/>. The engine learns whose quota
    /// <c>agy /usage</c> read only from the binding, so a fetch without one shows
    /// no pace for a whole cycle: at every launch, and each time agy renewed its
    /// token (which moves the marker of the same login). For the same login the
    /// attempt reads the local credential store and makes no request. Never
    /// throws.</summary>
    public async Task PrepareAndWait()
    {
        if (await PrepareForFetch().ConfigureAwait(false) is { } attempt)
        {
            await Task.WhenAny(attempt, Task.Delay(_attemptWait)).ConfigureAwait(false);
        }
    }

    /// <summary>Before a quota fetch: read agy's login marker and, when it
    /// differs from the last attempt, forget the current account NOW, so the
    /// fetch that follows a login change is never drawn as the previous
    /// account. The capture attempt is returned, not awaited here:
    /// <see cref="PrepareAndWait"/> waits for it, for a limited time. Never
    /// throws.</summary>
    public async Task<Task?> PrepareForFetch()
    {
        // Review R1: nothing to prepare while automatic capture counts as off.
        if (!IsEnabled)
        {
            return null;
        }

        lock (_gate)
        {
            if (_paused || _checking)
            {
                return null;
            }

            _checking = true;
        }

        string? marker;
        try
        {
            marker = await TryMarker().ConfigureAwait(false);
        }
        finally
        {
            lock (_gate)
            {
                _checking = false;
            }
        }

        lock (_gate)
        {
            if (marker is not null && marker != _lastAttemptedMarker)
            {
                ClearCurrentLocked();
            }
        }

        if (marker is null)
        {
            return null;
        }

        // No notification: Busy, Paused and the error did not change, so
        // Settings has nothing to redraw, and the fetch that called this is
        // itself the refresh a cleared binding needs (it applies dedup after
        // this, to a payload every consumer receives), so no poller is woken.

        var poll = Task.Run(() => Poll(marker));
        // Discarded by the fetch: observe a fault here, type only.
        _ = poll.ContinueWith(
            done => _log($"antigravity auto-capture poll failed: {done.Exception?.InnerException?.GetType().Name}"),
            CancellationToken.None,
            TaskContinuationOptions.OnlyOnFaulted | TaskContinuationOptions.ExecuteSynchronously,
            TaskScheduler.Default);
        return poll;
    }

    /// <summary>Run the poll a busy or checking moment refused. It captures
    /// nothing while the toggle is off: Poll itself refuses to start a
    /// capture then, checked under the gate at its commit point (macOS
    /// 065df148).</summary>
    private async Task PollIfOwed()
    {
        lock (_gate)
        {
            if (!_pollAgain)
            {
                return;
            }

            _pollAgain = false;
        }

        await Poll().ConfigureAwait(false);
    }

    /// <summary>The toggle. On: forget the last marker and try now. Off: stop
    /// watching agy's login; the current account stays, still bound to its
    /// marker, so a manual capture's dedup survives. Either way a pause ends.
    /// Settings turns it on only through <see cref="TurnOn"/>.</summary>
    public async Task SetEnabled(bool on)
    {
        if (on && (RefusedForSettings() || RefusedForCapturedAccounts()))
        {
            return;
        }

        lock (_gate)
        {
            // Under the gate, so the in-lock toggle checks (Poll's commit
            // point, the post-re-read bind) are ordered with this write.
            _store.SetBool(EnabledKey, on);
            _paused = false;
            if (on)
            {
                _lastAttemptedMarker = null;
            }
        }

        Notify(false);
        if (on)
        {
            await Poll().ConfigureAwait(false);
        }
    }

    /// <summary>Turning automatic capture on from Settings: the confirmation
    /// first (security review R7-1: Windows reads agy's login without any OS
    /// prompt). Cancel stores nothing and calls nothing. Returns whether it
    /// was turned on.</summary>
    public async Task<bool> TurnOn(Func<Task<bool>> confirm)
    {
        // Before the confirmation: there is nothing to confirm. With the
        // multi-account switch off it cannot be turned on (P2-4); Settings
        // shows the reason.
        if (RefusedForSettings() || RefusedForCapturedAccounts())
        {
            return false;
        }

        if (!await confirm())
        {
            return false;
        }

        await SetEnabled(true);
        return true;
    }

    /// <summary>Capture agy's current login (the Settings button). Takes the
    /// account off the removed list, ends a pause, and then tries automatic
    /// capture once more when it is on.</summary>
    public async Task ManualCapture()
    {
        // Review F1: no list row would survive exit (no card, no Remove).
        if (RefusedForSettings() || RefusedForCapturedAccounts())
        {
            return;
        }

        lock (_gate)
        {
            if (_busy)
            {
                return;
            }

            _busy = true;
            _errorCode = null;
        }

        var changed = false;
        var resume = false;
        try
        {
            Notify(false);
            // The marker before AND after: the Settings steps say to sign agy
            // back in right after pressing Capture, and a sign-in that lands
            // while the capture runs would otherwise bind this key to the NEXT
            // login's marker. Bound only if equal.
            var before = await TryMarker().ConfigureAwait(false);
            AntigravityAccount? captured = null;
            try
            {
                captured = await Task.Run(_io.Capture).ConfigureAwait(false);
            }
            catch (Exception ex)
            {
                _log($"antigravity capture failed: {ex.GetType().Name}");
                lock (_gate)
                {
                    _errorCode = CodeOf(ex);
                }
            }

            if (captured is not null)
            {
                var listed = AntigravityAccounts.PayloadJson(AntigravityAccounts.Load(_store));
                AntigravityAccounts.Mutate(_store, _io.Install, accounts => AntigravityAccounts.Adding(captured, accounts));
                // Capturing a listed account again replaces its login but not
                // the list, so the install raised nothing: ask for the refetch
                // here (macOS c0f37a90).
                var refreshed = listed == AntigravityAccounts.PayloadJson(AntigravityAccounts.Load(_store));
                AntigravityAccounts.SaveRemovedKeys(
                    _store, [.. AntigravityAccounts.RemovedKeys(_store).Where(k => k != captured.Key)]);
                // The button is the consent, whether or not automatic capture
                // is on; when agy signs in elsewhere the marker moves and
                // dedup stops.
                var after = await TryMarker().ConfigureAwait(false);
                lock (_gate)
                {
                    changed = before is not null && before == after
                        ? SetCurrentLocked(captured.Key, after)
                        : ClearCurrentLocked();
                    changed |= refreshed;
                    if (_paused)
                    {
                        _paused = false;
                        _lastAttemptedMarker = null;
                        resume = IsEnabled;
                    }
                }
            }
        }
        finally
        {
            lock (_gate)
            {
                _busy = false;
            }
        }

        Notify(changed);
        if (resume)
        {
            await Poll().ConfigureAwait(false);
        }

        await PollIfOwed().ConfigureAwait(false);
    }

    /// <summary>Drop one account from the list, then delete its Credential
    /// Manager copy. While automatic capture is on, the key also goes on the
    /// removed list so the next login change does not add it back.
    /// <para>
    /// The list change (and its install in the core) comes first (security
    /// review S10, slice W item 16b): the core's token write-back writes only
    /// while the key is registered and re-checks after writing, so a refresh in
    /// flight during this Remove cannot recreate the deleted item. A failed
    /// delete puts the row back where it was (the item is still there).
    /// </para>
    /// <para>
    /// When that install does not reach the core (the setter failed, review
    /// F3), the key is still registered there, so nothing is deleted: the row
    /// goes back where it was and <see cref="AccountListUpdateFailed"/> is
    /// recorded. The same when the drop's own save
    /// failed (review G1): nothing is deleted, the row goes back, and
    /// <see cref="SettingsUnavailable"/> shows.
    /// </para></summary>
    public async Task Remove(string key)
    {
        // Review R3: the row and removed key could not be saved after the delete.
        if (RefusedForSettings())
        {
            return;
        }

        lock (_gate)
        {
            if (_busy)
            {
                return;
            }

            _busy = true;
            _errorCode = null;
        }

        var changed = false;
        try
        {
            Notify(false);
            var position = -1;
            AntigravityAccount? row = null;
            var dropped = AntigravityAccounts.Mutate(_store, _io.Install, accounts =>
            {
                position = accounts.ToList().FindIndex(a => a.Key == key);
                row = position >= 0 ? accounts[position] : null;
                return [.. accounts.Where(a => a.Key != key)];
            });
            // The core did not take the shorter list: the key is still
            // registered, so a refresh in flight could write the item back.
            // Nothing is deleted; the row goes back below (review F3).
            // Review G1: the drop's own save may have failed; then the list
            // and removed-key change cannot outlast this session, so the
            // credential is kept and the row goes back too.
            string? code = !dropped ? AccountListUpdateFailed : !_store.Persists ? SettingsUnavailable : null;
            if (code is not null)
            {
                _log($"antigravity remove: {code}; nothing deleted");
            }
            else
            {
                try
                {
                    await Task.Run(() => _io.Remove(key)).ConfigureAwait(false);
                }
                catch (Exception ex)
                {
                    code = CodeOf(ex);
                    _log($"antigravity remove failed: {ex.GetType().Name}");
                }
            }

            // An invalid key has no Credential Manager entry and no card (the
            // core registry rejects it): dropping the row is all there was.
            if (code is null or "invalid_key")
            {
                lock (_gate)
                {
                    if (_currentKey == key)
                    {
                        changed = ClearCurrentLocked();
                    }
                }

                // The stored choice, not IsEnabled (macOS #605): with the
                // multi-account switch off automatic capture is only paused,
                // and it resumes when the switch comes back on, so a key
                // removed meanwhile must already be listed then. Turning the
                // switch off from Settings stores the choice off
                // (SetCapturedAccounts), so this lists only in the upgrade
                // state.
                if (StoredChoice)
                {
                    var removed = AntigravityAccounts.RemovedKeys(_store);
                    if (!removed.Contains(key))
                    {
                        AntigravityAccounts.SaveRemovedKeys(_store, [.. removed, key]);
                    }
                }
            }
            else
            {
                if (row is { } restored)
                {
                    AntigravityAccounts.Mutate(_store, _io.Install, accounts =>
                        accounts.Any(a => a.Key == key)
                            ? accounts
                            : [.. accounts.Take(position), restored, .. accounts.Skip(position)]);
                }

                lock (_gate)
                {
                    _errorCode = code;
                }
            }
        }
        finally
        {
            lock (_gate)
            {
                _busy = false;
            }
        }

        Notify(changed);
        await PollIfOwed().ConfigureAwait(false);
    }

    /// <summary>True, with Settings told to redraw (the code is derived),
    /// when this session's settings do not persist.</summary>
    private bool RefusedForSettings()
    {
        if (_store.Persists)
        {
            return false;
        }

        Notify(false);
        return true;
    }

    /// <summary>True, with <see cref="CapturedAccountsDisabled"/> recorded and
    /// Settings told to redraw, while the multi-account switch is off.</summary>
    private bool RefusedForCapturedAccounts()
    {
        if (CapturedAccountsOn)
        {
            return false;
        }

        lock (_gate)
        {
            _errorCode = CapturedAccountsDisabled;
        }

        Notify(false);
        return true;
    }

    /// <summary>The multi-account switch (Tier 3) from Settings, made only
    /// after the user confirmed turning it on; <paramref name="push"/> is the
    /// core setter (<see cref="AntigravityGate.Set"/> orders it with the store).
    /// <para>
    /// Off also stores automatic capture off when it was stored on (maintainer
    /// decision, as macOS #605): it does not come back by itself when the
    /// switch is turned on again.
    /// </para>
    /// <para>
    /// On: a stored automatic-capture choice resumes at once (a poll, as
    /// <see cref="SetEnabled"/> does). After the "off" above, the choice can
    /// only still be stored on in the upgrade state (stored by v1.5.0 or
    /// earlier, multi-account switch never set), and Settings' confirmation
    /// says it will resume exactly when <see cref="StoredChoice"/> is on. A
    /// leftover "turn it on first" error is cleared.
    /// </para></summary>
    public async Task SetCapturedAccounts(bool on, Action<bool> push)
    {
        AntigravityGate.CapturedAccounts.Set(_store, on, push, _log);
        if (!on)
        {
            if (StoredChoice)
            {
                await SetEnabled(false).ConfigureAwait(false);
            }

            return;
        }

        lock (_gate)
        {
            if (_errorCode == CapturedAccountsDisabled)
            {
                _errorCode = null;
            }

            _lastAttemptedMarker = null;
        }

        Notify(false);
        if (IsEnabled)
        {
            await Poll().ConfigureAwait(false);
        }
    }

    private bool SetCurrentLocked(string key, string? marker)
    {
        var changed = _currentKey != key;
        _currentMarker = marker;
        _currentKey = key;
        Persist();
        return changed;
    }

    private bool ClearCurrentLocked()
    {
        var changed = _currentKey is not null;
        _currentKey = null;
        Persist();
        return changed;
    }

    private void Persist()
    {
        if (_currentKey is { } key)
        {
            _store.SetString(CurrentKey, JsonSerializer.Serialize(
                new Dictionary<string, string> { ["key"] = key, ["marker"] = _currentMarker ?? "" }));
        }
        else
        {
            _store.Remove(CurrentKey);
        }
    }

    /// <summary>Settings redraws; when agy's current account changed, the
    /// pollers refetch so the dedup follows now, not a cycle later.
    /// A throwing subscriber is logged (type only) and does not stop the
    /// operation that notified.</summary>
    private void Notify(bool currentChanged)
    {
        try
        {
            StateChanged?.Invoke();
            if (currentChanged)
            {
                AntigravityAccounts.RaiseChanged();
            }
        }
        catch (Exception ex)
        {
            _log($"antigravity state subscriber failed: {ex.GetType().Name}");
        }
    }

    /// <summary>agy's marker, or null when the read failed or took longer than
    /// the marker timeout (this poll then does nothing, as macOS's None).</summary>
    private async Task<string?> TryMarker()
    {
        var read = Task.Run(_io.Marker);
        try
        {
            if (await Task.WhenAny(read, Task.Delay(_markerTimeout)).ConfigureAwait(false) != read)
            {
                _log("antigravity marker timed out");
                _ = read.ContinueWith(
                    static done => _ = done.Exception,
                    CancellationToken.None,
                    TaskContinuationOptions.OnlyOnFaulted | TaskContinuationOptions.ExecuteSynchronously,
                    TaskScheduler.Default);
                return null;
            }

            return await read.ConfigureAwait(false);
        }
        catch (Exception ex)
        {
            _log($"antigravity marker failed: {ex.GetType().Name}");
            return null;
        }
    }

    /// <summary>Every fixed code ctb.h lists for tb_antigravity_capture,
    /// tb_antigravity_auto_capture, tb_antigravity_remove and
    /// tb_antigravity_login_marker.</summary>
    private static readonly HashSet<string> CoreCodes =
    [
        "agy_not_signed_in", "agy_login_unreadable", "agy_login_missing_identity",
        "oauth_client_not_found", "oauth_client_rejected", "refresh_rejected",
        "refresh_unreachable", "account_mismatch", "invalid_credential_format",
        "keychain_write_failed", KeychainDeleteFailed, "invalid_key",
        "not_signed_in", "paused", "invalid_removed_keys", "marker_unavailable",
        CapturedAccountsDisabled,
    ];

    /// <summary>The core's code when the failure is a TbCoreException whose
    /// message is one of <see cref="CoreCodes"/>; <see cref="UnexpectedError"/>
    /// for everything else: any other exception type, and a TbCoreException
    /// carrying free text (a NULL return, malformed JSON or UTF-8, a missing
    /// envelope field, a caught panic).</summary>
    private static string CodeOf(Exception ex) =>
        ex is TbCoreException core && CoreCodes.Contains(core.Message) ? core.Message : UnexpectedError;
}
