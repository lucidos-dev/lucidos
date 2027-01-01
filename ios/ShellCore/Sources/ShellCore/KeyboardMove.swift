#if canImport(CoreGraphics)
import CoreGraphics
#endif
import Foundation

/// One keyboard notification from iOS, with both frames in screen coordinates.
public struct KeyboardMove: Equatable, Sendable {
    public let keyboardFrame: CGRect
    public let pageFrame: CGRect
    public let duration: TimeInterval

    public init(keyboardFrame: CGRect, pageFrame: CGRect, duration: TimeInterval) {
        self.keyboardFrame = keyboardFrame
        self.pageFrame = pageFrame
        self.duration = duration
    }

    /// How much of the page's bottom edge the keyboard covers. A keyboard that
    /// floats above that edge covers none of it.
    public var coveredHeight: Double {
        guard !keyboardFrame.isEmpty, keyboardFrame.maxY >= pageFrame.maxY else { return 0 }
        return Double(min(max(0, pageFrame.maxY - keyboardFrame.minY), pageFrame.height))
    }

    var durationMs: Double { (max(0, duration) * 1000).rounded() }
}
