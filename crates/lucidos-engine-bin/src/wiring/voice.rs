//! Root registration wiring for `lucidos-voice` (Wave C).

use std::sync::Arc;

use lucidos_engine::engine::event_bus::EventBus;
use lucidos_engine::LucidosEngine;
use sqlx::PgPool;

pub fn register(engine: &Arc<LucidosEngine>) {
    engine.register_voice_call_host(Arc::new(lucidos_voice::LiveVoiceCallHost));
    lucidos_voice::voice::recovery::watch_late_results(engine);
}

pub async fn settle_orphan_voice_sessions(pool: &PgPool, event_bus: &EventBus) {
    lucidos_voice::voice::recovery::settle_orphan_voice_sessions(pool, event_bus).await;
}
