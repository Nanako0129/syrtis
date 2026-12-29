// Every visible string on the landing page, in both locales. Values are
// copied verbatim from `.agent-local/syrtis/landing/copy3.json` (source of
// truth for wording) into this structurally-aligned shape; components take a
// `locale` prop (default 'en') and read their slice via t(locale).
//
// `meta.title`/`meta.description` have no copy3 equivalent (copy3 has no
// `meta.*` keys) — they are built by combining copy3 strings verbatim
// (hero.h1 + "Syrtis" for the title; hero.lede as the description) rather
// than inventing new wording, following the English title/description
// already present in the prototype's own <title>/<meta description>.

export type Locale = 'en' | 'zh-tw'

export const LENS_ORDER = ['overview', 'quota', 'models', 'monthly', 'daily', 'hourly', 'stats', 'agents'] as const
export type LensId = (typeof LENS_ORDER)[number]

// The five `.stratum` sections' depth-ruler readings (10^n tokens), in
// document order — dashboard, limits, resets, privacy, name. Not locale
// text (same figures on both pages), so it lives outside the dictionary;
// the unit and stratum name next to each figure are. `exp` renders inside
// a real <sup>, not a Unicode superscript character — the prototype
// dropped ¹⁰'s mixed-height ¹ and ⁰ for the same reason (2026-09-26).
export const DEPTH_READINGS = [
  { base: '10', exp: '3' },
  { base: '10', exp: '6' },
  { base: '10', exp: '9' },
  { base: '10', exp: '10' },
  { base: '3.86×10', exp: '10' },
] as const

const en = {
  meta: {
    title: 'Syrtis (formerly TokenBar) — Where your tokens settle',
    description:
      'Syrtis (formerly TokenBar) is a free, open-source menu-bar app for macOS, with a tray version for Windows, that shows what your AI coding tools cost.',
    ogLocale: 'en_US',
    htmlLang: 'en',
  },
  nav: {
    dash: 'Dashboard',
    limits: 'Limits',
    resets: 'Resets',
    privacy: 'Privacy',
    install: 'Install',
  },
  bar: {
    sections: 'Sections',
    language: 'Language',
  },
  hero: {
    brand: 'Syrtis',
    gloss: 'From σύρω, to drag: sand carried along until it settles into shoals.',
    h1: 'Where your tokens settle.',
    lede: 'Syrtis (formerly TokenBar) is a free, open-source macOS menu-bar app, with a tray version for Windows, that reads the session logs already on your computer to show what your AI coding tools cost. It tallies tokens and spend across 25+ agents, with no account and no telemetry. It goes online for your quotas, model prices, and updates. Sync for the iPhone app is off until you turn it on, and uses your own iCloud.',
    works: 'Reads session logs from 25+ tools, including Claude Code, Codex, Cursor, Gemini CLI, OpenCode, Copilot, Kiro, and Antigravity.',
    canvasLabel: 'Sand settling into strata and rising above the waterline, reshaped by the current',
  },
  dashboard: {
    h2: 'Tokens settling into shape',
    contributionAlt: 'A year of usage as a 3D contribution terrain',
    lede: 'One prompt barely moves the bill. Weeks of them stack up fast. Syrtis reads the local logs your coding agents already leave behind and totals what you spent.',
    figcaption: 'A year of token usage as an orbitable 3D terrain, stacked by model or agent in tokens or dollars.',
    explorerH3: 'The dashboard, one lens at a time',
    lensesLabel: 'Dashboard lenses',
  },
  lens: {
    overview: 'Contribution chart, agent limits with pace, live session activity, model breakdown, and streaks.',
    quota: 'For each subscription, the active quota window, earlier windows with allowance consumed and cost, and a weekday-by-hour usage grid.',
    models: 'Every model ranked by cost, with an In · Out · CR · CW token split.',
    monthly: 'Active months of activity, each opening into per-model spend.',
    daily: 'Active days, each opening into an itemized breakdown of per-model spend.',
    hourly: 'A 24-hour distribution showing when in the day tokens get spent.',
    stats: 'Total spend, active day counts, streaks, favorite model, and highest-volume day.',
    agents: 'Sub-agents ranked by cost, with source applications and message counts.',
  },
  lensName: {
    overview: 'Overview',
    quota: 'Quota',
    models: 'Models',
    monthly: 'Monthly',
    daily: 'Daily',
    hourly: 'Hourly',
    stats: 'Stats',
    agents: 'Agents',
  },
  limits: {
    h2: 'Shoals beneath calm water',
    lede: 'In Acts 27, sailors caught in a storm worried first about running aground on the hidden sandbanks of Syrtis. Plan quotas fail the same way: everything looks fine until a request gets cut off.',
    body: 'The menu-bar item shows what is left as signal bars, a ring, or a popsicle that melts down as you burn through the window. Under 25% it turns amber; under 10%, red. Limit cards compare your current burn rate against the window and estimate when you will hit the wall.',
    glassNote: 'On macOS 27, the dashboard opens over the wallpaper as a Liquid Glass panel.',
    figcaption: 'The menu-bar item at actual size.',
    gaugeOk: '25% or more',
    gaugeWarn: 'under 25%',
    gaugeLow: 'under 10%',
    gaugesLabel: 'Menu-bar gauge states',
    menuBar: 'Menu bar',
    menuBarAlt: 'Syrtis in the menu bar: a ring gauge and 63% quota left',
  },
  resets: {
    h2: 'Measuring the day',
    quote: "In 1659, Christiaan Huygens sketched a recurring dark patch on Mars, tracking its daily return to determine that Mars rotates in roughly 24 hours. That patch is now called Syrtis Major: the first surface feature recorded on another planet, and the first used to measure a planet's day.",
    cite: 'Christiaan Huygens, Mars observations, 1659',
    lede: 'Every provider resets on a different clock—some every few hours, others weekly. Syrtis counts down to the next reset, keeps the cost of past windows on disk, and shows which hours of the week eat the most quota.',
    figcaption: 'The Quota lens: past windows and weekly usage patterns.',
  },
  privacy: {
    h2: 'What stays, and what goes online',
    p1t: 'Logs are read on your computer',
    p1b: 'The bundled tokscale-core library parses the session logs your coding tools already write to disk. The logs themselves are never uploaded.',
    p2t: 'No account, no telemetry',
    p2b: 'No sign-in, no cloud backend, and no tracking IDs. Sync for the iPhone app is off until you turn it on, and keeps a summary in your own iCloud.',
    p3t: 'When it goes online',
    p3b: 'To check for signed updates, to fetch public model prices, and to ask a provider (such as Claude, Codex, Copilot, or Grok) for your quota when your own sign-in for it is already on the machine. Features you turn on yourself, such as iPhone sync, connect too. Each endpoint sees only its own credentials.',
  },
  name: {
    h2: 'Previously TokenBar',
    body: 'Before v2.0, the macOS app was called TokenBar. Upgrading keeps your settings, history, and login item as they are.',
    link: 'Why Syrtis: notes on renaming the app',
  },
  credit: {
    tokscale: 'by Junho Yeo — its tokscale-core parses, deduplicates, and prices usage; its terminal interface served as the model for the lenses.',
    tokcat: 'by handlecusion — where the product line began, and the source of the spinning oiiai cat in the menu bar.',
    RunCat: 'by Takuto Nakamura — the original menu-bar pet that runs faster the busier you are.',
    CodexBar: 'by Peter Steinberger — the reference for how quota pace is shown.',
  },
  install: {
    h2: 'Install Syrtis',
    lede: 'Pick your platform. Both versions are free and MIT-licensed, sharing the same Rust parsing core for on-device logs.',
    platformLabel: 'Platform',
    macDmg: 'Download DMG',
    macNote: 'Requires Apple Silicon and macOS 14 or later. Signed with a Developer ID and notarized by Apple; later updates arrive in the app. Or install with Homebrew:',
    winX64: 'Download for x64',
    winArm64: 'Download for ARM64',
    winNote: 'The installers bundle the .NET runtime and update themselves. Or install via Scoop:',
    copy: 'Copy',
    copied: 'Copied',
    selected: 'Selected. Press Ctrl+C or ⌘C to copy.',
  },
  footer: {
    text: 'Syrtis is free and open-source software released under the MIT license.',
    platforms: 'macOS 14+ on Apple Silicon · Windows on x64 and ARM64',
    linksLabel: 'Footer navigation',
    worksHeading: 'Works by Nyanako',
    works: {
      bopomola: 'BopoMola: macOS Zhuyin input method',
      syrtis: 'Syrtis: AI token & quota monitor',
      photophore: 'Photophore: Apple Watch vitals & stress',
      brew: 'Brew Notes: Pour-over coffee recipes',
    },
    siteHeading: 'Syrtis',
    home: 'Home',
    install: 'Install',
    essay: 'Why Syrtis',
    policy: 'Privacy of the iPhone app',
    mac: 'Source (macOS)',
    win: 'Source (Windows)',
    langSwitch: '繁體中文',
    aboutHeading: 'About',
    nyanako: 'Nyanako',
    brand: 'Brand',
    github: 'GitHub',
  },
  depth: {
    unit: 'tokens',
    1: 'stratum I',
    2: 'stratum II',
    3: 'stratum III',
    4: 'bedrock',
    5: 'surfaced',
  },
  pending: 'Screenshot pending: to be captured from the v2.0 build.',
  counter: (n: string) => `≈ ${n} tokens settled · 1 grain = 1,000`,
}

const zhTw: typeof en = {
  meta: {
    title: '積沙成洲｜Syrtis（原名 TokenBar）',
    description:
      'Syrtis（原名 TokenBar）是免費開源的 macOS 選單列軟體（另有 Windows 系統匣版），直接讀本機既有的 AI 寫程式工具紀錄，算累積 token 與花費。支援 25 個以上 agent，不用帳號、零遙測。查額度、模型價格與更新時會連網。只有你開啟 iPhone 同步時，才會把摘要存進你自己的 iCloud。',
    ogLocale: 'zh_TW',
    htmlLang: 'zh-Hant-TW',
  },
  nav: {
    dash: '儀表板',
    limits: '額度',
    resets: '重設',
    privacy: '隱私',
    install: '安裝',
  },
  bar: {
    sections: '分節導覽',
    language: '語言',
  },
  hero: {
    brand: 'Syrtis',
    gloss: '源自古希臘文 σύρω（拖曳）：水流帶著細沙走，水緩的地方就沉成沙洲。',
    h1: '積沙成洲',
    lede: 'Syrtis（原名 TokenBar）是免費開源的 macOS 選單列軟體，也有 Windows 系統匣版。它直接讀電腦裡既有的 AI 寫程式工具紀錄，算出累積的 token 與花費，支援 25 個以上 agent；不用帳號、沒遙測。查額度、模型價格與更新時會連網。只有你開啟 iPhone 同步時，才會把摘要存進你自己的 iCloud。',
    works: '支援 25 款以上工具的本機紀錄，包含 Claude Code、Codex、Cursor、Gemini CLI、OpenCode、Copilot、Kiro 與 Antigravity。',
    canvasLabel: '細沙層層沉積，隨水流改變形狀並漸漸浮出水面',
  },
  dashboard: {
    h2: '細沙沉積成形',
    contributionAlt: '將一整年的使用量呈現為 3D 貢獻地形',
    lede: '單一次呼叫花掉的 token 沒什麼感覺，但幾個禮拜下來數字就堆起來了。Syrtis 直接讀各個 coding agent 留在本機的紀錄檔，把零散的呼叫加總成清楚的用量與花費。',
    figcaption: '一整年的用量畫成可以旋轉的 3D 地形，按模型或 agent 堆疊，也能切換看 token 數或金額。',
    explorerH3: '儀表板的八種視圖',
    lensesLabel: '儀表板檢視分頁',
  },
  lens: {
    overview: '貢獻度圖表、agent 額度與步調推算、目前的 session、模型佔比與連續使用天數。',
    quota: '各訂閱項目的目前配額時間窗、過往週期的消耗與花費，以及一週各時段的使用分布網格。',
    models: '所有模型依花費排序，拆出 In、Out、CR 與 CW 用量。',
    monthly: '活躍月份總覽，點開能看每個月各模型的花費明細。',
    daily: '每日使用紀錄，逐日展開各模型的消耗與支出。',
    hourly: '一天 24 小時裡，token 都集中在哪幾個鐘頭花掉。',
    stats: '總支出、活躍天數、連續紀錄、最常用的模型，以及單日最高花費。',
    agents: '依花費排序子 agent，標出它來自哪個程式、送了幾則訊息。',
  },
  lensName: {
    overview: '總覽',
    quota: '額度',
    models: '模型',
    monthly: '每月',
    daily: '每日',
    hourly: '每小時',
    stats: '統計',
    agents: 'Agent',
  },
  limits: {
    h2: '平靜水面下的暗沙',
    lede: '《使徒行傳》第 27 章裡，水手碰上暴風雨最怕船擱淺在看不見的 Syrtis 沙灘上。AI 服務商的訂閱額度也是這樣：平常寫程式沒什麼感覺，等到請求突然被擋掉才發現爆了。',
    body: '選單列直接把剩餘額度掛在眼前，可以選訊號條、環形進度環，或是額度越少融得越多的冰棒圖示。剩不到 25% 變琥珀色，低於 10% 變紅色；額度卡會對照現在的消耗速度，估算照這樣用大概什麼時候會用完。',
    glassNote: '在 macOS 27 上，儀表板會以 Liquid Glass 面板浮在桌面桌布上。',
    figcaption: '選單列圖示，以實際大小呈現。',
    gaugeOk: '25% 以上',
    gaugeWarn: '低於 25%',
    gaugeLow: '低於 10%',
    gaugesLabel: '選單列量表狀態',
    menuBar: '選單列',
    menuBarAlt: '選單列上的 Syrtis：環形量表與剩餘額度 63%',
  },
  resets: {
    h2: '測量行星的一天',
    quote: '1659 年，克里斯蒂安．惠更斯在火星表面描摹出一塊暗色斑塊，見其每日重返相同位置，由此推導出火星自轉一週約為 24 小時。那塊斑塊如今被稱為 Syrtis Major，是人類在另一顆行星上記錄的第一個地表特徵，也是第一個用來度量行星晝夜的基準。',
    cite: '克里斯蒂安．惠更斯，火星觀測紀錄，1659 年',
    lede: '每家訂閱的重設週期都不一樣，短的幾小時算一輪，長的一週重設一次。Syrtis 會倒數下次重設時間、留著過往週期的用量與花費，並標出一週裡最吃額度的時段。',
    figcaption: '額度視圖：過往時間窗紀錄，以及額度在一週裡的消耗分布。',
  },
  privacy: {
    h2: '哪些留在本機，哪些會連網',
    p1t: '紀錄在本機解析',
    p1b: '內嵌 tokscale-core 程式庫，直接讀電腦上原本就有的對話紀錄來算 token 與花費；歷史檔不離開這台電腦。',
    p2t: '無帳號、零遙測',
    p2b: '不用登入、沒有雲端後端，也不追蹤。iPhone App 的同步預設關閉，開啟後只把摘要存進你自己的 iCloud。',
    p3t: '什麼時候會連網',
    p3b: '檢查有簽章的更新、取得公開的模型價格，以及電腦上已經有你自己的登入時，向該家服務商（例如 Claude、Codex、Copilot、Grok）查詢額度。你自己開啟的功能（例如 iPhone 同步）也會連網。各服務商只收到它自己的憑證，不會送到別的地方。',
  },
  name: {
    h2: '原名 TokenBar',
    body: 'macOS 版在 2.0 以前叫 TokenBar。升到 2.0 後，原本的偏好設定、歷史紀錄和開機啟動項都會照舊留著。',
    link: '〈為什麼改叫 Syrtis〉',
  },
  credit: {
    tokscale: '（作者 Junho Yeo）── tokscale-core 負責解析、去重與計價，它的終端機畫面也是各個檢視頁的原型。',
    tokcat: '（作者 handlecusion）── 這個專案的起點，選單列那隻旋轉 oiiai 貓咪也是從這裡來的。',
    RunCat: '（作者 Takuto Nakamura）── 原創的選單列寵物，電腦越忙跑越快。',
    CodexBar: '（作者 Peter Steinberger）── 配額消耗步調顯示方式的參考實作。',
  },
  install: {
    h2: '安裝 Syrtis',
    lede: '挑你的系統。兩個版本都是 MIT 授權的免費開源軟體，共用同一套 Rust 解析核心讀本機紀錄。',
    platformLabel: '作業系統平台',
    macDmg: '下載 DMG',
    macNote: '需要 Apple Silicon Mac 與 macOS 14 以上，以 Developer ID 簽署並經 Apple 公證，之後的更新直接在 app 內送達。也能用 Homebrew 裝：',
    winX64: '下載 x64 版',
    winArm64: '下載 ARM64 版',
    winNote: '安裝程式內建 .NET 執行環境，會自動更新；也能用 Scoop 裝：',
    copy: '複製',
    copied: '已複製',
    selected: '已選取，請按 Ctrl+C 或 ⌘C 複製。',
  },
  footer: {
    text: 'Syrtis 採 MIT 授權開源釋出。',
    platforms: 'macOS 14 以上（Apple Silicon）・Windows（x64 與 ARM64）',
    linksLabel: '頁尾導覽',
    worksHeading: 'Nyanako 的作品',
    works: {
      bopomola: '善解輸入法：macOS 注音輸入法',
      syrtis: 'Syrtis：AI 用量與額度監控',
      photophore: 'Photophore：Apple Watch 夜間生命徵象與壓力',
      brew: '手沖配方手帳：濾杯手沖參數與時間軸',
    },
    siteHeading: '本站導覽',
    home: '首頁',
    install: '安裝',
    essay: '命名由來',
    policy: 'iPhone App 隱私權',
    mac: '原始碼（macOS）',
    win: '原始碼（Windows）',
    langSwitch: 'English',
    aboutHeading: '關於',
    nyanako: 'Nyanako',
    brand: '品牌與標誌',
    github: 'GitHub',
  },
  depth: {
    unit: 'token',
    1: '第一層',
    2: '第二層',
    3: '第三層',
    4: '基岩',
    5: '出露',
  },
  pending: '截圖待補：將取自 2.0 正式版本。',
  counter: (n: string) => `約 ${n} token 沉積・1 粒 = 1,000`,
}

const dict: Record<Locale, typeof en> = { en, 'zh-tw': zhTw }

export const t = (locale: Locale) => dict[locale]
