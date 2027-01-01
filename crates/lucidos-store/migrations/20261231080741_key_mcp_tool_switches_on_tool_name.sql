-- Key each MCP tool's off switch on the tool's own MCP name (ADR 0980).
--
-- `disabled_tools` held wire names (`mcp__<server>__<tool>`). A wire name moves
-- when a sibling with a colliding name appears or goes, so a stored entry
-- stopped matching and the tool came back on.
--
-- No SQL can turn a wire name back into a tool name, so the old entries move to
-- `legacy_disabled_wire_names`, which nothing writes again. The engine matches
-- each one fail closed against every wire name a tool can carry.
-- `legacy_reenabled_tools` holds the names the owner switched back on over such
-- a match. The fresh `disabled_tools` holds tool names.

ALTER TABLE mcp_servers RENAME COLUMN disabled_tools TO legacy_disabled_wire_names;

ALTER TABLE mcp_servers
    ADD COLUMN disabled_tools TEXT[] NOT NULL DEFAULT '{}',
    ADD COLUMN legacy_reenabled_tools TEXT[] NOT NULL DEFAULT '{}';
