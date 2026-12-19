//! Root registration wiring for `lucidos-event-wait` (Wave C).

use std::sync::Arc;

use lucidos_engine::LucidosEngine;
use lucidos_event_wait::EventWaitServiceImpl;

pub async fn register(engine: &Arc<LucidosEngine>) -> Arc<EventWaitServiceImpl> {
    EventWaitServiceImpl::register(engine).await
}
