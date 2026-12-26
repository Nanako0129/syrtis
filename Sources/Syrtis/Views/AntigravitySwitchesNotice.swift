import SwiftUI
import TokenBarCore

/// The one-time line about the two removed switches
/// (`AntigravityRemovedSwitches`), inside the Antigravity quota card. The
/// switches are read as stored, so it is there only for someone who had one on.
struct AntigravitySwitchesNoticeView: View {
    // Optional, so that "Got it" can clear them: nil removes the key.
    @AppStorage(AntigravityRemovedSwitches.localIdeKey) private var localIde: Bool?
    @AppStorage(AntigravityRemovedSwitches.oauthDirectKey) private var oauthDirect: Bool?

    var body: some View {
        if AntigravityRemovedSwitches.visible(
            localIde: localIde == true, oauthDirect: oauthDirect == true)
        {
            VStack(alignment: .leading, spacing: 6) {
                Text(AntigravityRemovedSwitches.notice.localized)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
                HStack {
                    Spacer()
                    Button(AntigravityRemovedSwitches.dismissLabel.localized) {
                        AntigravityRemovedSwitches.dismiss()
                        // The keys hold dots, which defaults observation does
                        // not follow; clearing through the property redraws.
                        localIde = nil
                        oauthDirect = nil
                    }
                    .buttonStyle(.borderedProminent)
                    .controlSize(.small)
                }
            }
        }
    }
}
