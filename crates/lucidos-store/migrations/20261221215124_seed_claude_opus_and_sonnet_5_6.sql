INSERT INTO models (id, label, routes, sort_order, source, vision, default_effort) VALUES
  ('claude-opus-5-6', 'Opus 5.6',
   '[{"provider":"vertex","context_window":1000000},
     {"provider":"anthropic","context_window":1000000},
     {"provider":"claude-gateway","context_window":1000000},
     {"provider":"openrouter","id":"anthropic/claude-opus-5.6","context_window":1000000}]'::jsonb,
   1, 'builtin', TRUE, 'medium'),
  ('claude-sonnet-5-6', 'Sonnet 5.6',
   '[{"provider":"vertex","context_window":1000000},
     {"provider":"anthropic","context_window":1000000},
     {"provider":"claude-gateway","context_window":1000000},
     {"provider":"openrouter","id":"anthropic/claude-sonnet-5.6","context_window":1000000}]'::jsonb,
   3, 'builtin', TRUE, 'medium')
ON CONFLICT (id) DO NOTHING;
