# Syrtis Velopack Release Contract

當前的發佈合約，涵蓋 `v0.2.2` 起的所有 Velopack 安裝版發佈。

[`windows-release-v0.1.0.md`](../../docs/knowledge/history/windows-release-v0.1.0.md) 是 `v0.1.0` 無簽章可攜版的**已封存紀錄**，不再更新；
它預告的「Phase 11 自己的 release contract」就是本文件。

## 核心原則

> **CI 綠燈不是驗收。** Hosted CI 能證明結構、版本、PE architecture 與 hash，
> 不能證明安裝包裝得起來、app 打得開、資料出得來。使用者可見的功能，驗收條件
> 是**在乾淨機器上啟動並看到它運作**。

這條原則不是慣例，是 2026-08-07 花了一整天換來的。當時九個 CI 綠燈、四輪程式碼
審查、兩個獨立審查者，全部沒有發現 `v0.2.1` 在乾淨 Windows 上**裝得起來、開得起來、
永遠不顯示任何資料**——因為每一台跑過測試的機器都被污染了：x64 測試機裝了
Visual Studio 工具鏈，GitHub 的 `windows-latest` runner 預裝 VC++ Redistributable，
`tb_core_ffi.dll` 依賴的 `vcruntime140.dll` 一直都在。

該缺陷在乾淨主機以外的地方**結構上不可見**。

## 發佈通道

四條，永久並存。安裝之後通道就烙在該安裝上，彼此不可互相更新。

| Channel | 模式 | .NET runtime | 用途 |
|---|---|---|---|
| `win-x64` | Full | 內含 | x64 預設 |
| `win-x64-lite` | Lite | 安裝時取得 | 已有 .NET 10 的機器 |
| `win-arm64` | Full | 內含 | ARM64 預設 |
| `win-arm64-lite` | Lite | 安裝時取得 | 同上 |

> Full 與 Lite 的安裝**不能互相更新**——Lite 的更新包會移除 `coreclr.dll`，
> 反之亦然。切換通道等於移除重裝。`UpdateFlow.AcceptedChannels` 只認這四個
> 字串，其餘一律 fail closed。

Lite 在乾淨機器上**不是節省**：47 MB 的下載加上它取得的 runtime，總量接近
Full 的 79 MB。它對已有 .NET 10 的機器才划算。分流政策見
[`docs/lite-distribution.md`](lite-distribution.md)。

## 如何發一版

Windows 與 Mac 用同一個版號、同一個 tag、同一個 GitHub Release，一次 run 一起發
（[`docs/knowledge/release.md`](../../docs/knowledge/release.md)）。Windows 沒有自己的 tag 或草稿。

```
1. 版本契約推進（三處，見下），並加入根目錄的 release-notes/vX.Y.Z.md 與 .txt，合併到 main
2. 彩排：gh workflow run release.yml --ref main
3. 依 docs/knowledge/release.md 建立並推送 tag vX.Y.Z
4. Release workflow 執行，Windows 的部分是 windows-release.yml：
   resolve → build-app（×4，無密鑰）＋ build-jsign（permissions: {}）
   → 於 release-windows Environment 等待維護者核准
   → sign-and-package（單一簽章步驟、驗簽並產出 SHA256SUMS.txt）
5. publish 等待核准時，下載同一次 run 的 signed-release-bundle，在乾淨 VM 上驗證（見下）
6. 核准 publish：Mac 與 Windows 的檔案一起公開
7. publish 最後一步用 scripts/publish_scoop.sh 更新根目錄的 bucket/syrtis.json 並推上 main（只有穩定版）
```

第 5 步先確認檔案就是這次 run 簽出來的：

```bash
D="$(mktemp -d)" && gh run download <run-id> -n signed-release-bundle -D "$D" && (
  cd "$D" && ls -A upload | wc -l && shasum -a 256 SHA256SUMS.txt &&
    cd upload && tail -n +4 ../SHA256SUMS.txt | shasum -a 256 -c --strict -
)
```

檔案數必須是 16；清單檔的雜湊必須等於 `sign-and-package` 的 log 印出的
`Generated SHA256SUMS.txt (sha256=…)`；16 個檔案必須全部顯示 `OK`。安裝測試用這份檔案（在 `$D/upload`）。
核准之後 `publish` 會自己再驗一次同樣的內容，並把 GitHub 回報的每個檔案雜湊和本機比對，全部相同才公開。

第 7 步只能在公開之後：Scoop bucket 記的是 `.nupkg` 的雜湊，取自剛公開的 `SHA256SUMS.txt`。

**漏掉它的後果是無聲的**：`bucket/syrtis.json` 裡的 `checkver`／`autoupdate` 是給維護者
的 `scoop checkver <app> -u` 用的，client 端的 `scoop update syrtis` 只會重讀 bucket、
看到 bucket 寫的版本。沒更新 bucket，Scoop 使用者就永遠停在上一次提交的版本，而且
不會有任何錯誤訊息。所以這一步失敗會讓 run 變紅（已公開的東西不受影響）。重跑該 job 即可；
若它說 `main` 上的檔案在 tag 之後改過，就在 `main` 手動執行
`windows/scripts/update-scoop-manifest.sh vX.Y.Z` 並提交。

驗證用 `windows/scripts/update-scoop-manifest.sh --check vX.Y.Z`，檔案過時就以非零結束。

**Tag 是建置的授權，不是發佈的授權。** 是否對外由 `publish` 的核准決定。

重跑（例如上傳中斷）用該次 run 的 **Re-run failed jobs**。不能用手動觸發指定 tag：手動觸發一律是彩排。
什麼狀態會接著做、什麼狀態會停住，見 `docs/knowledge/release.md` 的 "A publish that stops partway"。

### 彩排：簽章但不發佈

在 `main` 手動觸發就是彩排，沒有任何參數；模式由 `scripts/resolve_release.sh` 從事件推導。它以觸發當下的
`main` commit 建置，版本取自該 commit 的 `TbSemanticVersion`，走同樣的核准，用真實憑證簽章四條通道並完成
驗簽，Mac 也同時簽章與公證，然後停止。該版本的 `release-notes/` 檔案必須已在 `main`。簽好的檔案以
`rehearsal-signed-release-bundle` 保留 7 天；`publish` 不讀這個名稱，彩排也不會執行到 `publish`。
**彩排的檔案不可對外發佈**，它帶著正式的版號與簽章。

第一個簽章版發佈前、以及簽章腳本或簽章設定變更後先跑一次：正式發佈執行的是
**tag 所指 commit** 裡的簽章腳本，打了 tag 才發現腳本有錯，就只能換版本號。

彩排不涵蓋 `publish` job。它的邏輯在 `scripts/publish_release.py` 與 `scripts/publish_appcast.sh`，
由 `scripts/release_scripts_test.py` 以假的 `gh` 測試。

## 程式碼簽章管線（Route B / Option A1）

`.github/workflows/windows-release.yml` 採用四段最小權限管線，將未簽章建置、簽章工具建置與
雲端簽章／驗簽徹底隔離，公開則由 `release.yml` 的 `publish` 負責；所有 Action 皆釘選至 40 字元 commit SHA，所有
`actions/checkout` 皆設定 `persist-credentials: false`，且不於發佈流程使用建置快取。

| Job | Runner | 權限 | 簽章密鑰 | 職責 |
|---|---|---|---|---|
| `resolve` | `ubuntu-latest` | `contents: read` | 無 | 執行 `scripts/resolve_release.sh`：由事件推導發佈或彩排，固定 commit SHA，檢查 `origin/main` 祖先關係，以及 tag 等於 `TbSemanticVersion` |
| `build-app`（×4 平行） | `windows-latest` | `contents: read` | 無 | 以固定 commit 冷建置四條通道的未簽章 `publish/`、`evidence.json` 與 `Syrtis-Symbols-*.zip`，每條通道各以一個 job output 交出產物的 SHA-256 |
| `build-jsign` | `ubuntu-latest` | `{}`（零權限） | 無 | 呼叫 `.github/workflows/build-jsign.yml`：先下載釘選 SHA-256 的 Temurin JDK 21.0.7（直接取自 GitHub Releases，不經 `api.adoptium.net`），再以固定 commit 建置 `jsign` JAR，fail-closed 比對釘選的 SHA-256。`windows-ci.yml` 在該檔或 `windows-release.yml` 變動時執行同一份 |
| `sign-and-package`（單一循序） | `windows-latest` | `contents: read` | 僅 Step B 的 step `env`（見下方說明） | 綁定 `release-windows` Environment（維護者單次手動核准），以 `certum-signing` 排隊，同時只有一個；先確認密鑰與變數都有值、四個未簽章產物的 SHA-256 等於 `build-app` 的 job output，再依序執行無密鑰預先還原（`scripts/download-signing-jdk.ps1` 驗證簽章用 JDK 的 SHA-256，另驗證 `jsign` SHA-256 與隔離 `vpk` SHA-512）→ 單一步驟四通道三層簽章與封裝 → 無密鑰 `verify-signed-release.ps1` 驗簽、確認套件內的更新來源是 `https://github.com/Nanako0129/syrtis`，並產出 `SHA256SUMS.txt`（UTF-8 無 BOM、LF）與 `sums_sha256` → `if: always()` 清除簽章快取與暫存目錄 |
| `publish`（在 `release.yml`） | `ubuntu-latest` | `contents: write`、`actions: write` | Mac 的 `release` Environment，沒有 `WIN_SIGN_*` | 彩排時略過。以 `scripts/verify_windows_bundle.sh` 驗證 `SHA256SUMS.txt` 雜湊符合 `sums_sha256`、無 BOM／CR、標頭與 16 個預期檔名完全吻合並通過 `sha256sum -c --strict`，再和 Mac 的檔案一起放進草稿、逐檔比對後公開 |

「僅 Step B」指的是 step 的環境變數，不是隔離：同一個 job 的 runner 行程在整個 job 期間
都握有這些密鑰，所以 `sign-and-package` 用到的每個 Action 都在信任範圍內。

### 啟用順序

> **這條管線合併後，在 `release-windows` Environment 設定完成之前，沒有任何方法能發版，Mac 也一樣。**
> 未簽章的發佈路徑已移除，也不會自動退回：缺少任何一項必填設定，簽章步驟就會失敗，
> `publish` 不執行，不會產生草稿。
>
> 環境密鑰要進入被呼叫的 workflow，需要兩個條件：job 寫明 `environment: release-windows`，而且
> `release.yml` 逐一傳入名稱。少了任何一個，GitHub 給的是空字串而且不報錯，所以
> `sign-and-package` 的第一步就檢查每個值是否存在。

依下列順序設定，**先有核准規則，才放密鑰**：

1. 建立 `release-windows` Environment，設定 Required reviewers。只有一位維護者時不要啟用
   Prevent self-review，否則沒有人能核准。
2. 在同一個 Environment 限制部署來源：分支 `main` **與** tag `v*` 兩條都要。只設 tag 會擋掉彩排。
3. 放入下表的 secrets 與 variables。Secrets 只放在這個 Environment 底下，不放 repository
   層級，否則任何 workflow 都讀得到。
4. 建立 `refs/tags/v*` 的 tag ruleset，限制建立、更新與刪除。
5. 跑一次彩排，通過後才推第一個簽章版的 tag。

不要在第 1 步之前觸發 workflow：GitHub 遇到不存在的 Environment 會自動建立一個**沒有保護
規則**的同名 Environment，之後才補上密鑰，就會得到一個不需核准的簽章環境。

**核准期限：** 等待核准的 job 依賴前面 job 上傳的 artifact，而它們只保留 7 天。請在 7 天內
核准；逾期會在下載 artifact 時失敗，必須整個 run 重跑。

### `release-windows` Environment 審核閘門與 `WIN_SIGN_*` 契約

簽章憑證與時間戳記參數統一設定於 GitHub 儲存庫的 `Settings -> Environments -> release-windows`
（啟用 Required Reviewers 手動核准與部署分支／tag 限制）。版本庫內任何檔案皆不寫死簽章
服務商名稱、storetype 字面值或時間戳記伺服器 URL。

| 類別 | 名稱 | 必填 | 格式與用途 |
|---|---|---|---|
| Secret（`secrets.*`） | `WIN_SIGN_EMAIL` | 是 | 雲端簽章帳號電子郵件，加上遮罩。Step B 用它與 TOTP 種子組成 `WIN_SIGN_STOREPASS` 後，移除這個變數本身（見表後說明） |
| Secret（`secrets.*`） | `WIN_SIGN_TOTP_SECRET` | 是 | Base32 TOTP 種子（具私鑰等同敏感度），加上遮罩；處理方式同上 |
| Secret（`secrets.*`） | `WIN_SIGN_CARD` | 是 | 16 位 ASCII 數字識別碼（`^[0-9]{16}$`）；未設定即失敗，因為帳號有多張卡時 `jsign` 會在錯誤訊息列出全部卡號，而未知的卡號無法遮罩。傳給 `jsign` 時只寫入僅限擁有者存取（owner-only ACL）的 JDK 21 `@argfile`（於 `finally` fail-closed 刪除），絕不經由命令列參數傳遞 |
| Variable（`vars.*`） | `WIN_SIGN_CERT_SHA1` | 是 | 簽章葉憑證的 40 字元十六進位 SHA-1 指紋（`^[0-9A-Fa-f]{40}$`），用於簽章與事後驗簽強制比對 |
| Variable（`vars.*`） | `WIN_SIGN_STORETYPE` | 是 | `jsign` storetype 識別字串（`^[A-Z][A-Z0-9_]{2,31}$`） |
| Variable（`vars.*`） | `WIN_SIGN_TSA_URLS` | 是 | 1 至 4 個以逗號分隔的公開網域 RFC 3161 時間戳記伺服器 URL，逗號前後不可有任何空白（例如 `https://tsa1.example.com,https://tsa2.example.org`；`Get-ValidatedTsaUrls` 會於分割前拒絕任何空白或控制字元，僅允許 `http://` 或 `https://`、公開多段 DNS 網域與 80／443 埠，並內建 anti-SSRF 拒絕 IP 字面值、內網／本機網域、userinfo、查詢字串與片段） |

> **密鑰在 Step B 內的實際範圍：** `WIN_SIGN_STOREPASS` 同時含有電子郵件與 TOTP 種子，
> `WIN_SIGN_CARD` 是卡號。這兩個變數在整個 Step B 期間都留在環境裡，由 `java`、`vpk`、
> `vpk` 逐檔啟動的簽章腳本與 `signtool` 等子行程繼承，到 Step B 的 `finally` 才清除。`vpk` 以
> 命令樣板呼叫簽章腳本，環境變數是不把密鑰放進命令列的傳遞方式。安裝精靈的
> `dotnet restore`／`build` 子行程則會先移除所有 `WIN_SIGN_*`。

> **簽章驗證邊界：** `sign-and-package` 的無密鑰驗證步驟呼叫 `scripts/verify-signed-release.ps1`，
> 對外層 `Setup.exe`、以 `PEReader` 惰性擷取的內層 Velopack `Setup.exe`（並比對 `inner-setup.sha256`）
> 以及 `.nupkg` 內 100% 的 `.exe`／`.dll` 執行 fail-closed 檢查（`signtool verify /all /pa /tw /v`、
> `IsOSBinary -eq $false`、RFC 3161 SHA-256 時間戳記 OID 與強制葉憑證指紋比對；既有有效內嵌簽章的
> 非第一方廠商 DLL 則原樣保留）。

> **目前狀態：** Authenticode 程式碼簽章管線已接入 workflow，待首次真實簽章草稿發佈與
> 乾淨 Windows VM 驗證完成前，**尚未對外宣稱已出貨簽章版**。

## 版本契約

三處，任一不同步就建置失敗（`build-app-artifact.ps1:86` 斷言 props 與腳本常數一致）。

| 檔案 | 欄位 |
|---|---|
| `Directory.Build.props` | `TbSemanticVersion`、`TbAssemblyVersion` |
| `src/TokenBar.App/app.manifest` | `assemblyIdentity version` |
| `scripts/build-app-artifact.ps1` | `$ExpectedSemanticVersion`、`$ExpectedAssemblyVersion` |

Workflow 另外斷言 **tag 名稱等於 `TbSemanticVersion`**。在還寫著 0.2.2 的樹上打
`v0.3.0` 會被擋下，否則第一個症狀會是已安裝的客戶端拒絕更新。

## 產物

每條通道四個，共 16 個，外加 `SHA256SUMS.txt`。

| 檔案 | 用途 |
|---|---|
| `Nyanako.Syrtis-<ver>-<ch>-full.nupkg` | 更新器下載的套件 |
| `Nyanako.Syrtis-<ch>-Setup.exe` | 使用者下載的安裝器 |
| `releases.<ch>.json` | 客戶端讀的 feed，含 SHA256 |
| `RELEASES-<ch>` | 舊 Squirrel 格式 |

`vpk` 另外產出兩種**刻意不發佈**的檔案：

| 檔案 | 為什麼不發 |
|---|---|
| `<ch>-Portable.zip` | 安裝器是支援形式；兩個都發會導致裝這個更新那個 |
| `assets.<ch>.json` | 本機建置清單，`UpdateFlow` 不讀它 |

> Workflow **列舉**要發的檔名而非計數。第一次執行就是因為計數而失敗——那個
> 「16」是數 `v0.2.1` 發佈了什麼推出來的，把前一個人的挑選當成了工具的契約。

**符號封存**（`Syrtis-Symbols-<ver>-<rid>-<mode>.zip`）以 workflow artifact 保存
90 天，**不是** release 資產——它帶著 PDB，屬於診斷崩潰的人，不屬於公開下載頁。
沒有它，出貨的二進位就沒有可對應的符號。

## v0.2.2 的驗證紀錄

| 項目 | x64 | ARM64 |
|---|---|---|
| 乾淨主機（無 .NET、無 VC++ redist） | ✅ Hyper-V VM，已快照 | ✅ Fusion VM，手動移除 redist |
| 安裝 exit 0 | ✅ | ✅ |
| 版本身分（FileVersion / ARP） | ✅ 0.2.2 / Syrtis | ✅ |
| 原生 DLL 在無 redist 下載入 | ✅ | ✅ `0xAA64` 確認原生非模擬 |
| Lite runtime bootstrap | ✅ 觀察到安裝 .NET 10.0.10 | 未測 |
| 托盤與儀表板（互動式） | ✅ | ✅ |
| 解除安裝零殘留 | 未測 | ✅ |
| 從 GitHub 下載的產物雜湊 | ✅ 與 `SHA256SUMS.txt` 一致 | 未測 |

> **未驗證：** 由 CI 建置、從草稿下載的那一份 x64 產物，自動檢查全過
> （雜湊、安裝、版本、原生載入），但**互動式啟動未觀察**。同一份原始碼的本機
> 建置先前在兩個架構上都確認正常，兩者只差六個純 CI 設定的 commit。

## 已知限制

**packId 已凍結為 `Nyanako.Syrtis`。** 它決定安裝目錄、產物檔名，以及已安裝的
客戶端會接受哪個套件。改它會讓每一個既有安裝**靜默**停止更新——客戶端用
`StringComparison.Ordinal` 比對，回報「沒有可用更新」而不是失敗。

**0.2.0 / 0.2.1 無法更新到 0.2.2。** packId 在 `864aa03` 從 `Nyanako.TokenBar`
改過來，所以那兩版的安裝需要一次手動移除重裝。這是一次性的邊界，0.2.2 之後正常。

**Authenticode 程式碼簽章尚未完成首次實戰驗收。** Authenticode 程式碼簽章管線已接入
release workflow，但目前待首次真實簽章草稿發佈與乾淨 Windows VM 驗證完成前，尚未對外宣稱
已出貨簽章版；在此之前既有的公開版本仍未簽章，首次執行時 SmartScreen 會顯示警告。

**ARM64 實戰覆蓋遠少於 x64。** 一台 VM、一輪驗證。

## 非目標

winget / Scoop 上架（Phase 12，且 Scoop 交付形式未拍板）、delta update 調校、
`v0.1.0` 可攜版的任何相容性承諾，以及在首次真實簽章草稿與乾淨 Windows VM 驗收完成前
對外宣稱已出貨簽章版。
