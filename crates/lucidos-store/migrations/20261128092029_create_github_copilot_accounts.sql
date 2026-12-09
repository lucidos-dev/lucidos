-- The workspace's GitHub Copilot sign-in, at most one row (ADR 0836).
--
-- Kept apart from `oauth_accounts` on purpose, as `claude_gateway_accounts` and
-- `chatgpt_plan_accounts` are: every reader of that table hands tokens out.
-- A GitHub Copilot OAuth token reaches only GitHub's token exchange endpoint
-- and never leaves the engine.
--
-- `enterprise_domain` is NULL for github.com (including SAML SSO and EMU), or
-- a GitHub Enterprise Cloud data-residency host such as `company.ghe.com`.
--
-- `oauth_token` joins core::secret_store::SECRET_COLUMNS (ADR 0509).

CREATE TABLE IF NOT EXISTS github_copilot_accounts (
    singleton BOOLEAN PRIMARY KEY DEFAULT TRUE CHECK (singleton),
    enterprise_domain TEXT,
    github_login TEXT,
    oauth_token TEXT NOT NULL,
    signed_in_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT github_copilot_accounts_oauth_token_sealed CHECK (oauth_token LIKE 'lsec1:%')
);
