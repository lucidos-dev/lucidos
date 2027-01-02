pub use lucidos_capabilities::Gate;

pub const READ_ARG: &str = "read";
pub const WAKE_ARG: &str = "wake";

pub const NAVIGABLE_SETTINGS_VIEWS: &[&str] = &[
    "providers",
    "models",
    "intelligence",
    "permissions",
    "mcp",
    "coding-agents",
    "accounts",
    "locale",
    "marketplaces",
    "access",
    "devices",
    "users",
    "system",
    "system-overview",
    "updates",
    "appearance",
    "keyboard-shortcuts",
    "release-notices",
    "whats-new",
    "thread-queue",
    "backup",
    "memory",
    "disk-usage",
    "environment-variables",
    "debugging",
];

#[derive(Default, Clone, Debug)]
pub struct ToolCapabilities {
    pub email_account: bool,
    pub image_provider: bool,
    pub judgment_provider: bool,
    pub context_mode: bool,
    pub memory_tree: bool,
    pub reactions: bool,
    pub coding_agents: Vec<String>,
}

impl ToolCapabilities {
    pub fn all_open() -> Self {
        Self {
            email_account: true,
            image_provider: true,
            judgment_provider: true,
            context_mode: false,
            memory_tree: true,
            reactions: true,
            coding_agents: Vec::new(),
        }
    }
}

pub fn gate_is_open(gate: Gate, caps: &ToolCapabilities) -> bool {
    match gate {
        Gate::Ungated => true,
        Gate::EmailAccount => caps.email_account,
        Gate::ImageProvider => caps.image_provider,
        Gate::JudgmentProvider => caps.judgment_provider,
        Gate::MemoryTree => caps.memory_tree,
        Gate::MemoryClassic => !caps.memory_tree,
        Gate::Reactions => caps.reactions,
    }
}
