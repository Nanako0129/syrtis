---
status: historical
id: kb-history-index
kind: index
scope: repository
read_when: investigating why a current rule exists or reconstructing an earlier decision
last_verified: 2026-12-23
sources: ["public project history", "sanitized project memories", "sanitized local experiment source"]
---

# History index

## 文件目的

History 文件保留已驗證、仍能影響維護決策的結論，不是完整 session transcript。每篇都把舊背景壓縮成可接手的根因、取捨與目前狀態；不把私有路徑、credential 細節或個人工具設定帶進 tracked tree。

| History | 用途 | 狀態 |
|---|---|---|
| [`native-rewrite.md`](native-rewrite.md) | Tauri 到 native SwiftUI、Rust FFI 與出貨遷移 | historical baseline |
| [`liquid-glass-experiments.md`](liquid-glass-experiments.md) | Liquid Glass 調查、否決的 spike 路線、macOS 27 玻璃 panel 的出貨設計與已知限制 | active |
| [`release-and-ui-incidents.md`](release-and-ui-incidents.md) | 發版、更新、UI lifecycle 與效能事故的根因 | historical runbook context |
| [`dashboard-load-performance.md`](dashboard-load-performance.md) | 載入延遲調查：被推翻的假設、剖析結果、四項改動的實測與已知限制 | historical |
| [`windows-release-v0.1.0.md`](windows-release-v0.1.0.md) | Windows v0.1.0 未簽章可攜版的發版契約與紀錄 | archived |
| [`windows-macos-parity-v1202.md`](windows-macos-parity-v1202.md) | Windows 對照 macOS v1.20.2 的落差調查 | superseded |
| [`windows-macos-parity-v1143.md`](windows-macos-parity-v1143.md) | Windows 對照 macOS v1.14.3 的落差調查 | superseded |

> 新程式碼的現況以 current source、workflow 與 vendor README 為準；history 只提供 rationale 與已知陷阱。
