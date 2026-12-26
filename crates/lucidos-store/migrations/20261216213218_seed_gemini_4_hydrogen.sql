-- Seed Gemini 4 Hydrogen as an enabled builtin model.
-- Routes: GitHub Copilot, Vertex (global), OpenRouter. 1M context window.
INSERT INTO models (id, label, routes, vision, default_effort, sort_order, source) VALUES
 ('gemini-4-hydrogen', 'Gemini 4 Hydrogen',
  '[{"provider":"github-copilot","context_window":1048576},
    {"provider":"vertex","context_window":1048576},
    {"provider":"openrouter","id":"google/gemini-4-hydrogen","context_window":1048576}]'::jsonb,
  true, 'high', 29, 'builtin')
ON CONFLICT (id) DO NOTHING;
