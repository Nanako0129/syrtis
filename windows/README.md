# Syrtis

The Windows app of [Syrtis](../README.md) — the
menu-bar/tray AI coding-agent token-usage monitor. Same Rust parsing core,
a native WinUI 3 shell.

Both builds are called Syrtis; the macOS one was named TokenBar until version
2.0. Solution and namespace identifiers here remain `TokenBar.*` — they are
internal, and the Velopack package id `Nyanako.Syrtis` is deliberately
independent of them so a rename cannot move an installed app.

Syrtis for Windows is released together with the macOS app, under the same version number, in the
[releases of this repository](https://github.com/Nanako0129/syrtis/releases/latest).
[`docs/release-velopack.md`](docs/release-velopack.md) is the current packaging contract, and
[`windows-release-v0.1.0.md`](../docs/knowledge/history/windows-release-v0.1.0.md) the earlier portable one.

## Features

- **Eight lenses** in the flyout: Overview, Quota, Models, Monthly, Daily, Hourly, Stats, Agents —
  each hideable except Overview and Models. A ninth, Projects, is off until you turn it on in
  Settings. Ctrl+1..9 select a tab (Overview, then the
  client tabs in row order), Ctrl+[ / Ctrl+] step through them, and holding Ctrl shows the numbers.
- **Quota lens** — overview strip, heatmap, per-client window and history cards, and an
  Agent-limits view, backed by a usage-attribution subsystem that resolves which client
  consumed which window.
- **Tray icon**, seven display modes (today/total tokens, today/total cost, tokens-per-minute,
  quota-remaining, hidden), drawn directly into the icon with bars/ring/popsicle gauge styles.
- **3D contribution graph** — a real-time D3D11-rendered activity grid with orbit/pan/zoom.
- **In-app updates** — a Sparkle-style update dialog backed by Velopack.
- **Devices** — Settings → Devices links other PCs and Macs running Syrtis and combines their
  usage totals with this PC's. Sharing is off until you turn it on.
- **Traditional and Simplified Chinese** UI, alongside English.

## Install

Download the installer for your architecture from the
[latest release](https://github.com/Nanako0129/syrtis/releases/latest). Four channels, permanent
and non-interchangeable once installed:

| Channel | .NET runtime |
|---|---|
| `win-x64` | Bundled (Full) |
| `win-x64-lite` | Acquired at install time |
| `win-arm64` | Bundled (Full) |
| `win-arm64-lite` | Acquired at install time |

Full is the safe default; Lite is smaller to download but only wins on a machine that already has
.NET 10 installed. See [`docs/lite-distribution.md`](docs/lite-distribution.md) for the full
channel/package-identity contract.

### Package managers

**Scoop**, from this repository's own bucket:

```powershell
scoop bucket add syrtis https://github.com/Nanako0129/syrtis
scoop install syrtis
```

If you added the bucket from the former Syrtis-Windows repository, run `scoop bucket rm syrtis` first.

Scoop manages the app itself, so `scoop update syrtis` is how it updates, and the bucket is
updated by the release workflow once a stable release is public.

Only the Full channel is published this way — Lite relies on the installer to fetch .NET 10, and a
Scoop install never runs that installer. Your usage data lives outside the Scoop directory, so it
survives updates and is left behind on uninstall.

**winget** is not published yet. Manifests are prepared in
[`packaging/winget/`](packaging/winget/) and validate against the real tool; what remains is the
submission pull request to `microsoft/winget-pkgs`.

## Supported providers

The app reads quota for the providers below, using credentials already written to disk by a login
you have performed. That is usually the provider's own CLI — with two exceptions worth knowing
before you go looking for a missing card: GitHub Copilot, read through opencode, and Droid, which
needs an API key you paste:

| Provider | Mechanism |
|---|---|
| Claude | OAuth via `CLAUDE_CODE_OAUTH_TOKEN` or the Claude Code login in `~/.claude/.credentials.json`. Claude Desktop's login, and each extra config folder added under Settings → Accounts → Claude, get their own card, unless Syrtis can tell that it is the same account as another card: then one card is shown. When the Claude Code login in one of these folders has expired, Syrtis sends its refresh token to `platform.claude.com` and writes the new login back to the same `.credentials.json`; Claude Desktop's login is never renewed |
| Codex | OAuth via `~/.codex/auth.json` (`$CODEX_HOME` honored) |
| GitHub Copilot | OAuth via **opencode's** sign-in: the `credential` table of its database (opencode v2, `opencode.db` in `~/.local/share/opencode`, read-only), or `auth.json` in the same folder when no database has that table — signing into the GitHub Copilot CLI alone is not enough, and the card is omitted rather than shown as an error |
| OpenCode Go | The `opencode-go` API key from the same two places (read-only, never copied; sent only to `opencode.ai`). The quota appears on the OpenCode tab |
| Grok | OAuth via `~/.grok/auth.json` |
| Grok Bot | The Grok Bot app's sign-in (`%APPDATA%\Grok Bot\sand-secrets.json`, Electron safeStorage via DPAPI). Syrtis checks that file each refresh to see whether Grok Bot is signed in, and unlocks and uses the sign-in **only after you allow it**, with Allow on the card or the "Use Grok Bot's sign-in" switch in Settings → Agent limits; Windows does not ask separately. Sent only to `api2.cursor.sh`. Turning the switch off takes effect from the next refresh; a refresh already under way may finish. When Grok Bot is signed out, the Cursor IDE sign-in (`%APPDATA%\Cursor\User\globalStorage\state.vscdb`, read-only) is used instead, if there is one, and sent only to `cursor.com`; while Grok Bot is signed in it is not used, switch off included. Syrtis keeps no copy of either, only a one-way fingerprint to tell accounts apart |
| Kiro | Bearer token from the Kiro IDE sign-in, expected at `~/.aws/sso/cache/kiro-auth-token.json` (not yet observed on a Windows device; read-only, never refreshed or copied; sent only to `codewhisperer.us-east-1.amazonaws.com`). Kiro CLI's own store is not read on Windows |
| Antigravity | The signed-in `agy` CLI. Multi-account capture is a separate switch under Settings → Accounts → Antigravity |
| Cursor | Off until you turn on "Cursor quota" under Settings → Accounts → Cursor. Uses the Cursor desktop app's sign-in (`state.vscdb`, read-only); an encrypted sign-in is opened only while Cursor sync is on and you have allowed it. Sent only to `cursor.com` |
| Droid (Factory) | A Factory API key you create at `app.factory.ai/settings/api-keys` and paste under Settings → Accounts → Factory. Syrtis keeps it in Windows Credential Manager as `com.nyanako.tokenbar.factory-api-key`, on this PC only, and sends it only to `api.factory.ai`; elsewhere it keeps only a one-way fingerprint of the key to tell accounts apart. No card without a key. Being signed in to the Droid CLI is not enough: Syrtis does not read that sign-in, or `FACTORY_API_KEY` |
| Perplexity | The signed-in [Perplexity CLI](https://github.com/perplexityai/perplexity) (`perplexity computer usage` and `perplexity account status`), run from its own install folder, `%LOCALAPPDATA%\perplexity\cli`. Shows the weekly allowance and the credit balance. Syrtis does not read the CLI's sign-in file or a browser cookie. The CLI needs a Pro, Max or Enterprise plan. No card when it is not installed |

## Claude Code usage in WSL

Claude Code running inside WSL writes transcripts to the Linux home, not to
`%USERPROFILE%\.claude`, so Syrtis may show 0 tokens today while quota still
updates. Point the scanner at the WSL directories with `TOKSCALE_EXTRA_DIRS`
(comma-separated `client:path` entries; this replaces any value you already have).

In **Windows PowerShell**, replace `<distro>` with your WSL distribution name
(see `wsl --list --quiet`) and `<user>` with your Linux username
(see `wsl -d <distro> -e whoami`). First check that the path is reachable:

```powershell
Test-Path '\\wsl.localhost\<distro>\home\<user>\.claude\projects'
```

If it prints `False`, check the names. Some older Windows 10 / WSL setups expose
the share only as `\\wsl$\<distro>\...`; use that form in both commands. Then set
the variable:

```powershell
[Environment]::SetEnvironmentVariable('TOKSCALE_EXTRA_DIRS',
  'claude:\\wsl.localhost\<distro>\home\<user>\.claude\projects,claude:\\wsl.localhost\<distro>\home\<user>\.claude\transcripts', 'User')
```

Fully quit Syrtis from the tray and relaunch it. To undo, run:
```powershell
[Environment]::SetEnvironmentVariable('TOKSCALE_EXTRA_DIRS', $null, 'User')
```

Then restart Syrtis.

## Architecture

| Layer | Path | Notes |
|---|---|---|
| Rust core | `crates/tb_core_ffi` + `vendor/tokscale-core` | Public shared engine pinned as a Git submodule; consumer provenance is recorded in `vendor/ENGINE.md`. C ABI, JSON envelope, built as `cdylib` for P/Invoke |
| C ABI contract | `include/ctb.h` | Entry points answer `{"ok":true,"data":…}` / `{"ok":false,"err":…}` — except `tb_probe`, which keeps its Phase 0 top-level shape `{"ok":true,"messages":N,"opencodeDb":{…}}`; `opencodeDb` reports the last read of the user's OpenCode DB settings (`settingsFile`, `handedToEngine`, `issues[]` of `{source,index,reason}`; fixed codes in `ctb.h`) |
| Interop | `src/TokenBar.Interop` | `net10.0`, platform-neutral — P/Invoke facade + envelope decode |
| Logic | `src/TokenBar.Core` | `net10.0`, platform-neutral — C# port of the macOS `TokenBarCore` |
| Shell | `src/TokenBar.App` | WinUI 3, unpackaged. Windows-only build (not in the slnx): `dotnet build src/TokenBar.App/TokenBar.App.csproj -c Release -p:Platform=x64 -p:RuntimeIdentifier=win-x64` |
| Windows native packaging | `src/Directory.Build.targets` | The sole `Platform`/`RuntimeIdentifier` → explicit Rust-target mapping. `BuildTbNative` produces the target-specific `tb_core_ffi.dll`; missing/conflicting tuples, wrong PE machines, and stale output/publish bytes fail fast. |

Windows native packaging is opt-in for `TokenBar.App`, `TokenBar.Smoke`, and
`TokenBar.Core.Tests`. The supported tuples are `x64`/`win-x64` →
`x86_64-pc-windows-msvc` and `ARM64`/`win-arm64` →
`aarch64-pc-windows-msvc`; Windows managed builds never select a default
`target/release` DLL.

## Build

Prereqs: Rust `1.96.1`, .NET SDK `10.0.301`, PowerShell `7.0+`; on Windows the MSVC toolchain.

Run the commands below from `windows/`. Its `global.json` pins that SDK with `rollForward: disable`, so a machine carrying only a
later 10.0.x cannot run `dotnet` from `windows/` at all. [`tools/sdkfree/`](tools/sdkfree/)
is a deliberate escape hatch for that.

On macOS and Linux the Windows native targets are inert, but the tests still load the release
dylib, which `src/Directory.Build.targets` copies only if it is already there — so build it first,
exactly as [`scripts/check.sh`](scripts/check.sh) does:

```bash
cargo build --release --locked
cd tools/sdkfree && dotnet test ../../src/TokenBar.Core.Tests/TokenBar.Core.Tests.csproj
```

**On Windows it is not sufficient on its own.** `TokenBar.Core.Tests` opts into native packaging,
so the same project also needs `-p:Platform=x64` and the `BuildTbNative` step from the Windows
commands below — without them `ValidateTbNativeConfiguration` rejects the default `AnyCPU`/empty-RID
tuple before any test runs. The escape hatch lifts the SDK pin; it does not remove the native
prerequisites.

`TokenBar.Core.Tests` points `TOKSCALE_CONFIG_DIR` at a throwaway temp directory when it is unset (`ConfigDirIsolation.cs`), so a run never touches the real `%APPDATA%\tokscale`; a value you set is kept.

Use it for tests only. Builds and packaging go through that pin, which is what makes them
reproducible.

```bash
git submodule update --init --recursive

# macOS (inner loop — no Windows needed)
scripts/check.sh

# Windows x64: restore the locked graph, build the explicit native source, then run the x64 gates
dotnet restore src/TokenBar.slnx --locked-mode
dotnet restore src/TokenBar.App/TokenBar.App.csproj --locked-mode
.\scripts\dev.ps1
dotnet msbuild src/TokenBar.Smoke/TokenBar.Smoke.csproj -t:BuildTbNative -p:Configuration=Release -p:Platform=x64 -p:RuntimeIdentifier=win-x64 -p:TbNativeCargoLocked=true -p:RestoreLockedMode=true
dotnet build src/TokenBar.Core.Tests/TokenBar.Core.Tests.csproj -c Release -p:Platform=x64 --no-restore
dotnet test src/TokenBar.Core.Tests/TokenBar.Core.Tests.csproj -c Release -p:Platform=x64 --no-build --no-restore
dotnet build src/TokenBar.App/TokenBar.App.csproj -c Release -p:Platform=x64 -p:RuntimeIdentifier=win-x64 --no-restore
dotnet build src/TokenBar.Smoke/TokenBar.Smoke.csproj -c Release -p:Platform=x64 --no-restore
dotnet run --project src/TokenBar.Smoke -c Release -p:Platform=x64 --no-build --no-restore
dotnet publish src/TokenBar.Smoke/TokenBar.Smoke.csproj -c Release -r win-x64 --self-contained -o out/smoke-win-x64 --no-restore
```

ARM64 is cross-build/package validation only on an x64 runner:

```bash
dotnet restore src/TokenBar.App/TokenBar.App.csproj --locked-mode
dotnet restore src/TokenBar.Smoke/TokenBar.Smoke.csproj --locked-mode
dotnet msbuild src/TokenBar.Smoke/TokenBar.Smoke.csproj -t:BuildTbNative -p:Configuration=Release -p:Platform=ARM64 -p:RuntimeIdentifier=win-arm64 -p:TbNativeCargoLocked=true -p:RestoreLockedMode=true
dotnet build src/TokenBar.App/TokenBar.App.csproj -c Release -p:Platform=ARM64 -p:RuntimeIdentifier=win-arm64 --no-restore
dotnet publish src/TokenBar.Smoke/TokenBar.Smoke.csproj -c Release -r win-arm64 --self-contained -o out/smoke-win-arm64 --no-restore
```

The unsigned portable App package command performs the locked restore, native
build, publish, ZIP creation, and structure/version/PE/hash checks. Use a clean
Git checkout and a new empty output root on a Windows host or CI runner:

```powershell
.\scripts\build-app-artifact.ps1 -Rid win-x64 -OutputRoot "$env:RUNNER_TEMP\tokenbar-x64"
.\scripts\build-app-artifact.ps1 -Rid win-arm64 -OutputRoot "$env:RUNNER_TEMP\tokenbar-arm64"
```

The cross-language CrossCheck stays platform-neutral and has no Platform/RID:

```bash
TZ=Asia/Taipei dotnet run \
  --project src/TokenBar.CrossCheck \
  -c Release -- \
  crosscheck/fixtures \
  crosscheck/csharp-out
```

CI publishes only short-retention Smoke test-harness artifacts and sanitized
App evidence/checksums. Hosted CI never uploads App ZIP/EXE/DLL files. The
hosted runners perform structure, version, PE, and hash checks; they do not
claim an interactive WinUI startup gate. `cargo fmt` is not currently a
repository CI gate.

See [`docs/verification-history.md`](docs/verification-history.md) for the
historical gate records (which specific runs proved which claim, and when).

Branch naming and merge conventions are in [`CONTRIBUTING.md`](../CONTRIBUTING.md).

## Known limitations

The macOS app has these and the Windows app does not:

- per-client tray items;
- SSH machines (reading usage from a remote host over SSH);
- an opt-in beta update channel;
- a way in Settings to add more Cursor profile folders.

## Credits

Shared parsing engine from [tokscale-core](https://github.com/Nanako0129/tokscale-core),
originally derived from [tokscale](https://github.com/junhoyeo/tokscale) by
junhoyeo. Original menu-bar concept by
[handlecusion's tokcat](https://github.com/handlecusion/tokcat). The spinning
cat traces back to [RunCat](https://kyome.io/runcat/) by Takuto Nakamura, and
the quota-pace cards reference [CodexBar](https://github.com/steipete/CodexBar)
by Peter Steinberger.

## License

MIT — see [`LICENSE`](LICENSE).

The shipped binary also contains third-party code, chiefly the vendored
tokscale-core engine compiled into `tb_core_ffi.dll`. Their notices are in
[`THIRD-PARTY-NOTICES.md`](THIRD-PARTY-NOTICES.md), which packaging copies into
the application payload so it ships beside `Syrtis.App.exe` in the portable ZIP,
the `.nupkg`, and the installer. That file is explicit about being incomplete,
about what it does not yet cover — most of the dependency graph by count — and
about the generator that would close it.
