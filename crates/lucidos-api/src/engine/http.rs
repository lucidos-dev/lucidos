//! Thin facade over `ports::agent_loop` while Wave D completes Round 3.

pub mod workspace_client {
    pub use crate::engine::ports::agent_loop::{
        post_through_gateway, ThroughGateway, WorkspaceCallCtx,
    };
}
