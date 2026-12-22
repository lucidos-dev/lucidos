//! What travels over `/api/v1/voice`, and nothing else.
//!
//! **The client stays dumb** (the plan's decision 3). No provider name, model
//! id, endpoint or credential appears in any type here. The test below asserts
//! the full key set of every frame, so a new field has to pass it to arrive.
//!
//! Audio does not travel as JSON. A binary frame IS the audio, in the PCM the
//! opening frame names, so nothing here carries a sample.

pub use crate::engine::ports::voice::{AudioSpec, ClientControl, ServerFrame};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::thread_events::VoiceSessionEndReason;
    use crate::voice::provider::AudioFormat;

    fn keys(value: &serde_json::Value) -> Vec<String> {
        let mut keys: Vec<String> = value.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        keys
    }

    /// The client-ignorance invariant, asserted over the whole key set rather
    /// than over a guessed field name. A provider name, model id, endpoint or
    /// key could only arrive by failing this.
    #[test]
    fn client_frames_name_nothing() {
        let cases = [
            (
                ServerFrame::SessionStarted {
                    audio: AudioFormat::default().into(),
                },
                vec!["audio", "type"],
            ),
            (
                ServerFrame::UserTranscript { text: "hel".into() },
                vec!["text", "type"],
            ),
            (
                ServerFrame::UserTurnEnded {
                    transcript: "hello".into(),
                },
                vec!["transcript", "type"],
            ),
            (
                ServerFrame::TalkerTranscript {
                    text: "hi".into(),
                    at_ms: None,
                    reply_event_id: None,
                },
                vec!["text", "type"],
            ),
            (
                ServerFrame::TalkerTranscript {
                    text: "hi".into(),
                    at_ms: Some(0),
                    reply_event_id: Some(uuid::Uuid::nil()),
                },
                vec!["at_ms", "reply_event_id", "text", "type"],
            ),
            (
                ServerFrame::TalkerTurnEnded {
                    split_after_ms: None,
                },
                vec!["type"],
            ),
            (
                ServerFrame::TalkerTurnEnded {
                    split_after_ms: Some(700),
                },
                vec!["split_after_ms", "type"],
            ),
            (ServerFrame::Interrupted, vec!["type"]),
            (
                ServerFrame::SessionEnded {
                    reason: VoiceSessionEndReason::Hangup,
                },
                vec!["reason", "type"],
            ),
            (
                ServerFrame::Error {
                    message: "no voice model is configured".into(),
                },
                vec!["message", "type"],
            ),
        ];
        for (frame, expected) in cases {
            let json = serde_json::to_value(&frame).unwrap();
            assert_eq!(keys(&json), expected, "{:?}", frame);
        }
    }

    /// The audio spec is the one nested object, so its keys are checked too.
    #[test]
    fn the_audio_spec_names_only_the_pcm() {
        let json = serde_json::to_value(AudioSpec::from(AudioFormat::default())).unwrap();
        assert_eq!(keys(&json), vec!["channels", "encoding", "sample_rate_hz"]);
        assert_eq!(json["encoding"], "pcm_s16le");
        assert_eq!(json["sample_rate_hz"], 24_000);
    }

    #[test]
    fn the_client_can_cut_report_quiet_start_and_hang_up() {
        let barge: ClientControl = serde_json::from_str(r#"{"type":"barge_in"}"#).unwrap();
        assert_eq!(barge, ClientControl::BargeIn { reply: None });
        let window: ClientControl =
            serde_json::from_str(r#"{"type":"capture_window","active":true}"#).unwrap();
        assert_eq!(window, ClientControl::CaptureWindow { active: true });
        let started: ClientControl =
            serde_json::from_str(r#"{"type":"caller_started_speaking"}"#).unwrap();
        assert_eq!(
            started,
            ClientControl::CallerStartedSpeaking { over_reply: None }
        );
        let over: ClientControl =
            serde_json::from_str(r#"{"type":"caller_started_speaking","over_reply":3}"#).unwrap();
        assert_eq!(
            over,
            ClientControl::CallerStartedSpeaking {
                over_reply: Some(3)
            }
        );
        let hang: ClientControl = serde_json::from_str(r#"{"type":"hang_up"}"#).unwrap();
        assert_eq!(hang, ClientControl::HangUp);
        assert!(serde_json::from_str::<ClientControl>(r#"{"type":"open"}"#).is_err());
    }
}
