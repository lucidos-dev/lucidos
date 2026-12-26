import AVFAudio

/// The app's own audio session. It keeps a call alive behind the lock screen.
/// The page captures and plays the sound itself.
@MainActor
enum CallAudio {
    /// INVARIANT: the session mixes with others. WebKit plays the call from
    /// another process, and without mixing the two would interrupt each other.
    private static let options: AVAudioSession.CategoryOptions = [
        .mixWithOthers, .defaultToSpeaker, .allowBluetoothHFP,
    ]

    /// Throws while iOS keeps the audio for something else, such as a phone call.
    static func start() throws {
        let audio = AVAudioSession.sharedInstance()
        try audio.setCategory(.playAndRecord, mode: .voiceChat, options: options)
        try audio.setActive(true)
    }

    static func end() {
        try? AVAudioSession.sharedInstance().setActive(false, options: .notifyOthersOnDeactivation)
    }

    /// The notifications end too, and only their start takes the audio away.
    static func isInterruptionStart(_ notification: Notification) -> Bool {
        notification.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt
            == AVAudioSession.InterruptionType.began.rawValue
    }
}
