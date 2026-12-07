//! Root registration wiring for `lucidos-chat` (Wave D).

use lucidos_engine::LucidosEngine;

pub fn register(engine: &LucidosEngine) {
    lucidos_chat::service::ChatServiceImpl::register(engine);
}
