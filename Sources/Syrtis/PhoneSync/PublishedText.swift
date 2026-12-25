import CryptoKit
import Foundation
import SyrtisSnapshot

/// What may leave this Mac as text: names other programs and people chose.
///
/// A model id is whatever a log says it is, so it can be the path of a local
/// model or the full name of a cloud resource, and a window or plan name comes
/// from a provider. Nothing here can prove a name harmless; it drops the forms
/// that carry a path, an address or an account.
enum PublishedText {
    /// The name to send, or nil when it must not leave.
    static func name(_ raw: String?) -> String? {
        guard let raw else { return nil }
        let kept = raw.unicodeScalars.filter {
            ![.control, .lineSeparator, .paragraphSeparator].contains($0.properties.generalCategory)
        }
        let text = String(String.UnicodeScalarView(kept)).trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty, !isRevealing(text) else { return nil }
        // The format also limits the bytes, for names of many combining marks.
        var short = String(text.prefix(QuotaSnapshot.Limit.text))
        while short.utf8.count > 8 * QuotaSnapshot.Limit.text { short.removeLast() }
        return short
    }

    /// A computer's name. A linked one without a name of its own arrives
    /// labelled with its address, so that is refused in every form.
    static func computer(_ raw: String?, address: String? = nil) -> String? {
        guard let raw, raw != address, let text = name(raw) else { return nil }
        if let address {
            let host = address.replacing(/:\d+$/, with: "").trimmingCharacters(in: ["[", "]"])
            if !host.isEmpty, text.localizedCaseInsensitiveContains(host) { return nil }
        }
        let isAddress = text.contains(/^\[?[0-9a-fA-F:.%]+\]?(:\d+)?$/) && text.contains(/[.:]/)
        return isAddress || text.contains(/:\d{2,5}$/) ? nil : text
    }

    private static func isRevealing(_ text: String) -> Bool {
        let lower = text.lowercased()
        // A model server without an alias calls a model by the path it was given,
        // and a private or tuned model carries the account it belongs to.
        return ["/", "~", ".", "users/", "home/", "projects/", "ft:", "sk-", "localhost"].contains(where: lower.hasPrefix)
            || ["\\", ":/", "//", "../", "arn:", "file:", "/users/", "/home/", "/volumes/"].contains(where: lower.contains)
            || [".gguf", ".ggml", ".safetensors", ".bin", ".onnx"].contains(where: lower.hasSuffix)
            || lower.hasPrefix("accounts/") && !lower.hasPrefix("accounts/fireworks/")
            || lower.contains(/(^|[^\d.])\d{1,3}(\.\d{1,3}){3}($|[^\d.])/)
            || lower.contains(/^[a-z]:/) && lower.count > 1 && lower.dropFirst(2).first == "/"
            || lower.contains(/[^\s@]+@[^\s@]+\.[a-z]{2,}/)
    }
}

/// Names for things whose own ids may not leave: stable on this Mac, and of no
/// use anywhere else without the salt.
struct PublishedID {
    let salt: Data

    /// `kind` keeps equal texts apart. The parts are separated by a byte that no
    /// text holds, so ("a", "bc") and ("ab", "c") differ.
    func callAsFunction(_ kind: String, _ parts: String...) -> String {
        var message = Data(kind.utf8)
        for part in parts {
            message.append(0xFF)
            message.append(contentsOf: part.utf8)
        }
        let code = HMAC<SHA256>.authenticationCode(for: message, using: SymmetricKey(data: salt))
        return code.prefix(16).map { String(format: "%02x", $0) }.joined()
    }
}
