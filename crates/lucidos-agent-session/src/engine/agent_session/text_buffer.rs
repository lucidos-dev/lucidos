use lucidos_turn_markers::{
    extract_trailing_markers, streaming_holdback_index, strip_trailing_markers, TurnMarkers,
};
use uuid::Uuid;

const PARAGRAPH_BREAK: &str = "\n\n";

#[derive(Default)]
pub(crate) struct CodingAgentTextBuffer {
    text: String,
    persisted_len: usize,
}

impl CodingAgentTextBuffer {
    pub(crate) fn push(&mut self, text: &str) {
        self.text.push_str(text);
    }

    pub(crate) fn break_paragraph(&mut self) {
        if self.text.is_empty() || self.text.ends_with(PARAGRAPH_BREAK) {
            return;
        }
        let missing = if self.text.ends_with('\n') {
            "\n"
        } else {
            PARAGRAPH_BREAK
        };
        self.text.push_str(missing);
    }

    fn take_through(&mut self, end: usize) -> Option<String> {
        let tail = self.text.get(self.persisted_len..end)?;
        if tail.trim().is_empty() {
            return None;
        }
        self.persisted_len = end;
        Some(tail.to_owned())
    }

    fn take_tail(&mut self) -> Option<String> {
        self.take_through(streaming_holdback_index(&self.text))
    }

    pub(crate) fn should_flush(&self) -> bool {
        crate::engine::ports::agent_loop::should_flush(&self.text)
    }

    pub(crate) fn stream_markers(&self, visible_result: &str) -> TurnMarkers<'_> {
        // A longer Result can turn the held suffix into literal prose.
        if visible_result.trim_start().starts_with(self.text.trim()) {
            return TurnMarkers::default();
        }
        extract_trailing_markers(&self.text).1
    }

    pub(crate) async fn flush_terminal(
        &mut self,
        event_bus: &crate::engine::event_bus::EventBus,
        thread_id: Uuid,
        coding_agent: crate::runtime::CodingAgent,
        meta: &crate::engine::thread_events::EventMeta,
    ) {
        if let Some(tail) = self.take_through(self.as_str().len()) {
            emit(
                event_bus,
                thread_id,
                coding_agent,
                meta,
                "[AgentSession] CodingAgentTextStreamed (terminal)",
                tail,
                false,
            )
            .await;
        }
    }

    fn close_with_progress_note(&mut self, note: &str) -> (Option<String>, Option<String>) {
        let prose = self.take_tail();
        self.break_paragraph();
        self.push(strip_trailing_markers(note));
        let note = self.take_tail();
        self.break_paragraph();
        (prose, note)
    }

    pub(crate) async fn flush(
        &mut self,
        event_bus: &crate::engine::event_bus::EventBus,
        thread_id: Uuid,
        coding_agent: crate::runtime::CodingAgent,
        meta: &crate::engine::thread_events::EventMeta,
        label: &'static str,
    ) {
        if let Some(tail) = self.take_tail() {
            emit(event_bus, thread_id, coding_agent, meta, label, tail, false).await;
        }
    }

    pub(crate) async fn flush_progress_note(
        &mut self,
        note: &str,
        event_bus: &crate::engine::event_bus::EventBus,
        thread_id: Uuid,
        coding_agent: crate::runtime::CodingAgent,
        meta: &crate::engine::thread_events::EventMeta,
    ) {
        const LABEL: &str = "[AgentSession] CodingAgentTextStreamed (progress note)";
        let (prose, note) = self.close_with_progress_note(note);
        for (text, progress_note) in [(prose, false), (note, true)] {
            if let Some(text) = text {
                emit(
                    event_bus,
                    thread_id,
                    coding_agent,
                    meta,
                    LABEL,
                    text,
                    progress_note,
                )
                .await;
            }
        }
    }

    pub(crate) fn as_str(&self) -> &str {
        strip_trailing_markers(&self.text)
    }

    pub(crate) fn clear(&mut self) {
        self.text.clear();
        self.persisted_len = 0;
    }

    pub(crate) fn into_text(mut self) -> String {
        self.text.truncate(self.as_str().len());
        self.text
    }
}

async fn emit(
    event_bus: &crate::engine::event_bus::EventBus,
    thread_id: Uuid,
    coding_agent: crate::runtime::CodingAgent,
    meta: &crate::engine::thread_events::EventMeta,
    label: &'static str,
    text: String,
    progress_note: bool,
) {
    event_bus
        .emit_or_log(
            crate::engine::event_bus::BusEvent::Thread {
                thread_id,
                event: crate::engine::thread_events::ThreadEvent::CodingAgentTextStreamed {
                    text,
                    coding_agent,
                    parent_tool_use_id: None,
                    progress_note,
                },
                meta: meta.clone(),
            },
            label,
        )
        .await;
}

#[cfg(test)]
mod tests {
    use super::CodingAgentTextBuffer;

    #[test]
    fn trailers_never_reach_stream_or_terminal_even_one_character_at_a_time() {
        let mut buf = CodingAgentTextBuffer::default();
        let mut streamed = String::new();
        for ch in "Æble 🍏\n<!-- commit: fix: grønt -->\n<!-- read:no -->\n".chars() {
            buf.push(&ch.to_string());
            streamed.push_str(&buf.take_tail().unwrap_or_default());
            assert!("Æble 🍏".starts_with(&streamed));
        }
        assert_eq!(streamed, "Æble 🍏");
        assert_eq!(buf.as_str(), streamed);
        assert_eq!(buf.into_text(), streamed);
    }

    #[test]
    fn held_bytes_become_literal_with_more_prose_and_fences_are_verbatim() {
        use Step::*;
        let prose = "See `<!-- read:no -->`\n<!-- read:yes -->\n";
        let example = "Literally:\n```html\n<!-- commit: demo -->\n```";
        let (chunks, buf) = run(&[Block(prose), Delta(example), Delta("\n<!-- read:no -->")]);
        assert_eq!(chunks.concat(), format!("{prose}{example}"));
        assert_eq!(buf.as_str(), chunks.concat());
    }

    enum Step {
        Block(&'static str),
        Delta(&'static str),
        Tool,
        Note(&'static str),
    }

    fn run(steps: &[Step]) -> (Vec<String>, CodingAgentTextBuffer) {
        let mut buf = CodingAgentTextBuffer::default();
        let mut chunks = Vec::new();
        let flush = |buf: &mut CodingAgentTextBuffer, chunks: &mut Vec<String>| {
            chunks.extend(buf.take_tail());
        };
        for step in steps {
            match step {
                Step::Block(text) => {
                    buf.break_paragraph();
                    buf.push(text);
                    flush(&mut buf, &mut chunks);
                }
                Step::Delta(text) => {
                    buf.push(text);
                    flush(&mut buf, &mut chunks);
                }
                Step::Tool => {
                    flush(&mut buf, &mut chunks);
                    buf.break_paragraph();
                }
                Step::Note(note) => {
                    let (prose, note) = buf.close_with_progress_note(note);
                    chunks.extend(prose);
                    chunks.extend(note.map(|note| format!("*{note}")));
                }
            }
        }
        flush(&mut buf, &mut chunks);
        (chunks, buf)
    }

    fn assert_no_whitespace_only(chunks: &[String]) {
        for chunk in chunks {
            assert!(
                !chunk.trim().is_empty(),
                "stored a whitespace-only chunk: {chunk:?}"
            );
        }
    }

    #[test]
    fn a_run_of_silent_tool_calls_stores_no_bare_paragraph_breaks() {
        use Step::*;
        let (chunks, _) = run(&[Block("A"), Tool, Tool, Tool, Tool, Block("B"), Tool, Tool]);
        assert_eq!(chunks, ["A", "\n\nB"]);
    }

    #[test]
    fn the_paragraph_break_between_two_blocks_survives() {
        use Step::*;
        let (chunks, _) = run(&[Block("A"), Tool, Tool, Block("B")]);
        assert_eq!(chunks.concat(), "A\n\nB");
    }

    #[test]
    fn two_blocks_with_no_tool_call_between_are_two_paragraphs() {
        use Step::*;
        let (chunks, _) = run(&[Block("then hardening."), Block("Not done yet.")]);
        assert_eq!(chunks.concat(), "then hardening.\n\nNot done yet.");
    }

    #[test]
    fn a_block_ending_in_a_newline_is_completed_not_doubled() {
        use Step::*;
        let (chunks, _) = run(&[Block("A\n"), Block("B")]);
        assert_eq!(chunks.concat(), "A\n\nB");
    }

    #[test]
    fn the_first_block_of_a_turn_gets_no_leading_break() {
        use Step::*;
        let (chunks, _) = run(&[Block("A")]);
        assert_eq!(chunks, ["A"]);
    }

    #[test]
    fn deltas_within_one_block_join_with_no_separator() {
        use Step::*;
        let (chunks, _) = run(&[Block("Hel"), Delta("lo"), Delta(" world."), Block("Next")]);
        assert_eq!(chunks.concat(), "Hello world.\n\nNext");
    }

    #[test]
    fn prose_already_ending_in_a_break_gets_no_second_one() {
        use Step::*;
        for steps in [
            vec![Block("A\n\n"), Tool, Tool, Block("B")],
            vec![Block("A\n\n"), Block("B")],
        ] {
            let (chunks, _) = run(&steps);
            assert_eq!(chunks.concat(), "A\n\nB");
            assert_no_whitespace_only(&chunks);
        }
    }

    #[test]
    fn whitespace_alone_is_never_stored() {
        use Step::*;
        for steps in [
            vec![Tool, Tool],
            vec![Block("\n\n"), Tool, Block("  \n")],
            vec![Block("A"), Tool, Block("\n\n"), Tool],
            vec![Block("A"), Block("\n"), Block("  ")],
        ] {
            let (chunks, _) = run(&steps);
            assert_no_whitespace_only(&chunks);
        }
    }

    #[test]
    fn a_whitespace_text_chunk_leads_the_next_prose_chunk() {
        use Step::*;
        let (chunks, _) = run(&[Block("A"), Delta("\n\n"), Delta("B")]);
        assert_eq!(chunks, ["A", "\n\nB"]);
    }

    #[test]
    fn stored_chunks_join_to_the_buffer_minus_a_whitespace_tail() {
        use Step::*;
        let (chunks, buf) = run(&[
            Block("One"),
            Tool,
            Block("Two\n"),
            Tool,
            Tool,
            Block("Three"),
            Block("Four"),
            Tool,
        ]);
        let joined = chunks.concat();
        let tail = buf
            .as_str()
            .strip_prefix(joined.as_str())
            .expect("chunks are a prefix");
        assert!(tail.trim().is_empty());
        assert_eq!(joined, "One\n\nTwo\n\nThree\n\nFour");
    }

    #[test]
    fn multibyte_text_flushes_on_char_boundaries() {
        use Step::*;
        let (chunks, _) = run(&[Block("Blåbær"), Tool, Block("ørret")]);
        assert_eq!(chunks, ["Blåbær", "\n\nørret"]);
    }

    #[test]
    fn clear_starts_the_next_turn_empty() {
        let mut buf = CodingAgentTextBuffer::default();
        buf.push("A");
        assert_eq!(buf.take_tail().as_deref(), Some("A"));
        buf.clear();
        buf.break_paragraph();
        assert!(buf.as_str().is_empty());
        buf.push("B");
        assert_eq!(buf.take_tail().as_deref(), Some("B"));
    }

    #[test]
    fn a_progress_note_is_its_own_chunk_between_paragraphs() {
        use Step::*;
        let (chunks, buf) = run(&[
            Block("Reading the code."),
            Note("I mapped the flow."),
            Tool,
            Block("Done."),
        ]);
        assert_eq!(
            chunks,
            ["Reading the code.", "*\n\nI mapped the flow.", "\n\nDone."]
        );
        assert_eq!(
            buf.as_str(),
            "Reading the code.\n\nI mapped the flow.\n\nDone."
        );
    }

    #[test]
    fn a_progress_note_opening_the_turn_gets_no_leading_break() {
        use Step::*;
        let (chunks, _) = run(&[Note("Looking."), Block("Found it.")]);
        assert_eq!(chunks, ["*Looking.", "\n\nFound it."]);
    }

    #[tokio::test]
    async fn a_progress_note_is_stored_in_its_own_marked_event() {
        use crate::engine::event_bus::EventBus;
        use crate::engine::thread_events::EventMeta;
        use crate::test_support::{seed_coding_thread, setup_test_db, teardown_test_db};

        let (pool, db) = setup_test_db().await;
        let (bus, _rx) = EventBus::new(pool.clone());
        let thread = seed_coding_thread(&bus, None).await;
        let mut buf = CodingAgentTextBuffer::default();
        buf.push("Reading the code.");
        buf.flush_progress_note(
            "I mapped the flow.",
            &bus,
            thread,
            crate::runtime::CodingAgent::ClaudeCode,
            &EventMeta::NONE,
        )
        .await;
        let stored: Vec<(String, bool)> = sqlx::query_as(
            "SELECT payload->>'text', COALESCE((payload->>'progress_note')::boolean, false) \
             FROM events WHERE thread_id = $1 AND event_type = 'CodingAgentTextStreamed' \
             ORDER BY sequence",
        )
        .bind(thread)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            stored,
            [
                ("Reading the code.".to_string(), false),
                ("\n\nI mapped the flow.".to_string(), true),
            ]
        );
        pool.close().await;
        teardown_test_db(&db).await;
    }
}
