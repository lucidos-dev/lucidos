#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProviderKind {
    Vertex,
    Anthropic,
    OpenAi,
    OpenRouter,
    XAi,
    /// INVARIANT: OpenCode's free tier on the Zen relay (`https://opencode.ai/zen/v1`),
    /// served anonymously. The only backend with no credential at all: the relay
    /// rejects an unrecognized bearer, so the request carries no `Authorization`
    /// header. Off unless the user opts in.
    OpenCodeFree,
    Local,
    /// INVARIANT: A Claude gateway: the Anthropic Messages API at an organisation's own
    /// origin, behind its device-code sign-in (`llm::claude_gateway`). Its own
    /// kind, apart from [`Self::Anthropic`], so each credential stays on its
    /// own host.
    ClaudeGateway,
    /// INVARIANT: The user's ChatGPT plan, through Sign in with ChatGPT
    /// (`llm::chatgpt_plan`). The OpenAI Responses API with a plan token in
    /// place of an API key. Its own kind, so a plan token never rides the
    /// platform key's route, and a platform key never rides this one.
    ChatGptPlan,
    /// INVARIANT: The user's GitHub Copilot subscription, through GitHub's device
    /// flow and `copilot_internal/v2/token` exchange (`llm::github_copilot`).
    /// Its own kind, so Copilot tokens stay inside the engine and never mix
    /// with pay-per-token API keys (ADR 0836).
    GitHubCopilot,
}

impl ProviderKind {
    pub const ALL: [Self; 10] = [
        Self::Vertex,
        Self::Anthropic,
        Self::OpenAi,
        Self::OpenRouter,
        Self::XAi,
        Self::OpenCodeFree,
        Self::Local,
        Self::ClaudeGateway,
        Self::ChatGptPlan,
        Self::GitHubCopilot,
    ];

    pub const NAMES: [&'static str; Self::ALL.len()] = {
        let mut names = [""; Self::ALL.len()];
        let mut i = 0;
        while i < Self::ALL.len() {
            names[i] = Self::ALL[i].as_str();
            i += 1;
        }
        names
    };

    /// INVARIANT: Parse a provider name strictly: `None` for anything that is not one.
    ///
    /// Every CHOICE goes through this, never [`Self::parse`]: a request, a
    /// trigger pin, a remembered pick. A typo there must not become a Vertex
    /// pin, since a choice is honoured or refused, never substituted.
    pub fn from_name(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == s)
    }

    pub fn names() -> String {
        Self::ALL.map(|kind| kind.as_str()).join(", ")
    }

    pub fn parse(s: &str) -> Self {
        Self::from_name(s).unwrap_or(Self::Vertex)
    }

    /// INVARIANT: The `models.provider` column string — inverse of [`Self::parse`]. Used to
    /// report configured providers over `/health` in the same vocabulary the
    /// model rows (and the frontend filter) use.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Vertex => "vertex",
            Self::Anthropic => "anthropic",
            Self::OpenAi => "openai",
            Self::OpenRouter => "openrouter",
            Self::XAi => "xai",
            Self::OpenCodeFree => "opencode-free",
            Self::Local => "local",
            Self::ClaudeGateway => "claude-gateway",
            Self::ChatGptPlan => "chatgpt-plan",
            Self::GitHubCopilot => "github-copilot",
        }
    }

    pub const fn label(&self) -> &'static str {
        match self {
            Self::Vertex => "Vertex",
            Self::Anthropic => "Anthropic",
            Self::OpenAi => "OpenAI",
            Self::OpenRouter => "OpenRouter",
            Self::XAi => "xAI",
            Self::OpenCodeFree => "OpenCode",
            Self::Local => "Local server",
            Self::ClaudeGateway => "Claude gateway",
            Self::ChatGptPlan => "ChatGPT",
            Self::GitHubCopilot => "GitHub Copilot",
        }
    }

    pub const fn is_free(self) -> bool {
        matches!(self, Self::OpenCodeFree)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_lists_every_variant_once_and_names_match() {
        let mut seen = std::collections::HashSet::new();
        for (i, kind) in ProviderKind::ALL.iter().enumerate() {
            assert!(seen.insert(*kind), "duplicate variant in ProviderKind::ALL");
            assert_eq!(ProviderKind::NAMES[i], kind.as_str());
            assert_eq!(ProviderKind::from_name(kind.as_str()), Some(*kind));
            assert_eq!(ProviderKind::parse(kind.as_str()), *kind);
        }
        // Exhaustive check: adding a ProviderKind variant without updating ALL fails here.
        let check = |k: ProviderKind| match k {
            ProviderKind::Vertex
            | ProviderKind::Anthropic
            | ProviderKind::OpenAi
            | ProviderKind::OpenRouter
            | ProviderKind::XAi
            | ProviderKind::OpenCodeFree
            | ProviderKind::Local
            | ProviderKind::ClaudeGateway
            | ProviderKind::ChatGptPlan
            | ProviderKind::GitHubCopilot => assert!(ProviderKind::ALL.contains(&k)),
        };
        for kind in ProviderKind::ALL {
            check(kind);
        }
    }
}
