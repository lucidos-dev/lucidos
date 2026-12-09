//! Root registration wiring for `lucidos-tools` (Wave D).

use lucidos_engine::LucidosEngine;

pub fn register(engine: &LucidosEngine) {
    lucidos_tools::service::ToolsServiceImpl::register(engine);
}
